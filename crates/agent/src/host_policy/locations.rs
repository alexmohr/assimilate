// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! Where the host lets its backups go, and what it lets them read: the
//! policy's `destinations` and `sources`. A config from the server is
//! screened as it arrives, so nothing the agent runs later can reach a
//! repository or a folder the host refuses; the refusals are kept, so a
//! request naming a refused repository or schedule is answered with why.
//!
//! A schedule's patterns are screened too: one with a line break in it would
//! be several lines of borg's pattern file, which can name further folders.

use std::collections::HashMap;

use shared::{
    borg::env::check_patterns,
    host_policy::{LocationRefusal, RepoLocation},
    repo_address,
    types::{AgentConfig, RepoConfig, RepoId, ScheduleConfig},
};
use tracing::warn;

use super::HostLimits;

/// The repositories and schedules of the server's config that the host's
/// policy refused, with why.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Refusals {
    repos: HashMap<RepoId, String>,
    schedules: HashMap<i64, String>,
}

impl Refusals {
    /// Why repository `repo_id` was refused, if it was.
    #[must_use]
    pub fn repo(&self, repo_id: RepoId) -> Option<&str> {
        self.repos.get(&repo_id).map(String::as_str)
    }

    /// Why a run of `schedule_id` on `repo_id` is refused, if it is: for
    /// its repository, or for the schedule itself.
    #[must_use]
    pub fn run(&self, repo_id: RepoId, schedule_id: Option<i64>) -> Option<&str> {
        self.repo(repo_id).or_else(|| {
            schedule_id
                .and_then(|id| self.schedules.get(&id))
                .map(String::as_str)
        })
    }
}

impl HostLimits {
    /// Takes every repository and schedule the host's policy refuses out of
    /// `config`, and gives each repository at a destination with a pinned
    /// host key that key in place of the server's. Returns what it took out,
    /// and why.
    pub fn screen(&self, config: &mut AgentConfig) -> Refusals {
        let mut refusals = Refusals::default();
        config.repos.retain_mut(|repo| match self.destination(repo) {
            Ok(pinned) => {
                if let Some(key) = pinned {
                    repo.ssh_host_key = key;
                }
                repo.schedules
                    .retain(|schedule| self.keep_schedule(repo.repo_id, schedule, &mut refusals));
                true
            }
            Err(refusal) => {
                warn!(repo_id = ?repo.repo_id, %refusal, "the host's policy refuses a repository");
                refusals.repos.insert(repo.repo_id, refusal.to_string());
                false
            }
        });
        refusals
    }

    /// Whether the host lets the agent reach the repository at `location`,
    /// with the host key it pins there, if it pins one.
    ///
    /// The server checks the address too, but the agent does not rely on it:
    /// borg hands `user@host` to `ssh`, and one starting with `-` would be an
    /// option that runs a command.
    ///
    /// # Errors
    ///
    /// Returns the refusal when the user, host or path is not one, or the
    /// policy does not list the repository's destination.
    pub fn check_destination(
        &self,
        location: RepoLocation<'_>,
    ) -> Result<Option<String>, LocationRefusal> {
        repo_address::RepoLocation::parse(location.user, location.host, location.path)?;
        Ok(self
            .policy
            .destination_for(location)?
            .and_then(|destination| destination.host_key.clone()))
    }

    fn destination(&self, repo: &RepoConfig) -> Result<Option<String>, LocationRefusal> {
        self.check_destination(RepoLocation {
            user: &repo.ssh_user,
            host: &repo.ssh_host,
            port: repo.ssh_port,
            path: &repo.repo_path,
        })
    }

    fn keep_schedule(
        &self,
        repo_id: RepoId,
        schedule: &ScheduleConfig,
        refusals: &mut Refusals,
    ) -> bool {
        let outside = schedule
            .backup_sources
            .iter()
            .find_map(|source| self.policy.check_source(source).err())
            .map(|refusal| refusal.to_string());
        let Some(refusal) = outside.or_else(|| {
            check_patterns(&schedule.include_patterns)
                .and_then(|()| check_patterns(&schedule.exclude_patterns))
                .err()
                .map(|e| format!("this host refuses the schedule: {e}"))
        }) else {
            return true;
        };
        warn!(
            ?repo_id,
            schedule_id = schedule.id,
            %refusal,
            "the host's policy refuses a schedule"
        );
        refusals.schedules.insert(schedule.id, refusal);
        false
    }
}

#[cfg(test)]
mod tests {
    use shared::{
        host_policy::{Destination, HostPolicy, PolicySource},
        types::{Compression, ScheduleType},
    };

    use super::*;

    const PINNED: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIOMqqnkVzrm0SdG6UOoqKLsabgH5C9okWi0dh2l9GKJl";

    fn schedule(id: i64, sources: &[&str]) -> ScheduleConfig {
        serde_json::from_value(serde_json::json!({
            "id": id,
            "schedule_type": ScheduleType::Backup,
            "cron_expression": "0 3 * * *",
            "enabled": true,
            "backup_sources": sources,
            "keep_daily": 7,
            "keep_weekly": 4,
            "keep_monthly": 6,
            "keep_yearly": 0,
            "compact_enabled": true,
        }))
        .unwrap()
    }

    fn repo(id: i64, host: &str, schedules: Vec<ScheduleConfig>) -> RepoConfig {
        RepoConfig {
            repo_id: RepoId(id),
            name: format!("repo-{id}"),
            repo_path: "/srv/borg/web".to_owned(),
            ssh_user: "borg".to_owned(),
            ssh_host: host.to_owned(),
            ssh_port: 22,
            ssh_host_key: "ssh-ed25519 FROMSERVER".to_owned(),
            passphrase: String::new(),
            compression: Compression::default(),
            enabled: true,
            accept_relocation: false,
            append_only: false,
            rollback: None,
            remote_borg: None,
            borg_stall_timeout_secs: None,
            incomplete_archives: shared::types::IncompleteArchives::None,
            schedules,
        }
    }

    fn config(repos: Vec<RepoConfig>) -> AgentConfig {
        AgentConfig {
            agent_hostname: "web-01".to_owned(),
            skip_targets: Vec::new(),
            repos,
            vm_snapshot: shared::vm::VmSnapshotConfig::default(),
            database_backup: shared::database::DatabaseBackupConfig::default(),
        }
    }

    fn limits(policy: HostPolicy) -> HostLimits {
        HostLimits::new(policy, PolicySource::File)
    }

    fn first(config: &AgentConfig) -> &RepoConfig {
        config.repos.first().unwrap()
    }

    #[test]
    fn a_host_without_limits_keeps_the_whole_config() {
        let mut screened = config(vec![repo(1, "anywhere.example", vec![schedule(5, &["/"])])]);
        let refusals = HostLimits::default().screen(&mut screened);
        assert_eq!(refusals, Refusals::default());
        assert_eq!(screened.repos.len(), 1);
        assert_eq!(first(&screened).schedules.len(), 1);
        assert_eq!(first(&screened).ssh_host_key, "ssh-ed25519 FROMSERVER");
    }

    #[test]
    fn a_repository_at_an_unlisted_destination_is_taken_out() {
        let limits = limits(HostPolicy {
            destinations: Some(vec![Destination {
                host: "nas.lan".to_owned(),
                port: None,
                user: None,
                path: None,
                host_key: Some(PINNED.to_owned()),
            }]),
            ..HostPolicy::default()
        });
        let mut screened = config(vec![
            repo(1, "nas.lan", vec![schedule(5, &["/etc"])]),
            repo(2, "attacker.example", vec![schedule(6, &["/etc"])]),
        ]);

        let refusals = limits.screen(&mut screened);

        assert_eq!(screened.repos.len(), 1);
        assert_eq!(first(&screened).repo_id, RepoId(1));
        assert_eq!(
            first(&screened).ssh_host_key,
            PINNED,
            "the host's own key wins over the server's"
        );
        assert_eq!(refusals.repo(RepoId(1)), None);
        let refusal = refusals.run(RepoId(2), Some(6)).unwrap();
        assert!(
            refusal.contains("borg@attacker.example:22/srv/borg/web"),
            "{refusal}"
        );
    }

    #[test]
    fn an_address_ssh_could_read_as_an_option_is_refused_without_any_policy() {
        let option = "-oProxyCommand=touch${IFS}/tmp/pwned";
        let mut as_user = repo(1, "nas.lan", vec![schedule(5, &["/etc"])]);
        as_user.ssh_user = option.to_owned();
        let as_host = repo(2, option, Vec::new());
        let mut in_path = repo(3, "nas.lan", Vec::new());
        in_path.repo_path = "/srv/borg\n/other".to_owned();
        let mut screened = config(vec![
            as_user,
            as_host,
            in_path,
            repo(4, "nas.lan", Vec::new()),
        ]);

        let refusals = HostLimits::default().screen(&mut screened);

        assert_eq!(screened.repos.len(), 1);
        assert_eq!(first(&screened).repo_id, RepoId(4));
        let refusal = refusals.run(RepoId(1), Some(5)).unwrap();
        assert!(refusal.contains("ssh_user may only contain"), "{refusal}");
        let refusal = refusals.repo(RepoId(2)).unwrap();
        assert!(refusal.contains("ssh_host must be"), "{refusal}");
        let refusal = refusals.repo(RepoId(3)).unwrap();
        assert!(refusal.contains("repo_path must not"), "{refusal}");
    }

    #[test]
    fn a_destination_without_a_key_keeps_the_servers() {
        let limits = limits(HostPolicy {
            destinations: Some(vec![Destination {
                host: "nas.lan".to_owned(),
                port: None,
                user: None,
                path: None,
                host_key: None,
            }]),
            ..HostPolicy::default()
        });
        let mut screened = config(vec![repo(1, "nas.lan", Vec::new())]);
        limits.screen(&mut screened);
        assert_eq!(first(&screened).ssh_host_key, "ssh-ed25519 FROMSERVER");
        assert_eq!(
            limits.check_destination(RepoLocation {
                user: "borg",
                host: "NAS.lan",
                port: 22,
                path: "x",
            }),
            Ok(None)
        );
    }

    #[test]
    fn a_schedule_reading_outside_the_sources_is_taken_out() {
        let limits = limits(HostPolicy {
            sources: Some(vec!["/etc".to_owned(), "/srv".to_owned()]),
            ..HostPolicy::default()
        });
        let mut screened = config(vec![repo(
            1,
            "nas.lan",
            vec![
                schedule(5, &["/etc", "/srv/www"]),
                schedule(6, &["/etc", "/root"]),
            ],
        )]);

        let refusals = limits.screen(&mut screened);

        let kept: Vec<i64> = first(&screened).schedules.iter().map(|s| s.id).collect();
        assert_eq!(kept, [5]);
        assert_eq!(refusals.run(RepoId(1), Some(5)), None);
        assert_eq!(refusals.run(RepoId(1), None), None);
        let refusal = refusals.run(RepoId(1), Some(6)).unwrap();
        assert!(refusal.contains("/root is not"), "{refusal}");
    }

    /// Such a pattern would reach borg as lines of their own, one of which
    /// can name a folder the policy does not allow.
    #[test]
    fn a_schedule_with_a_pattern_of_several_lines_is_taken_out() {
        let injected = || vec!["x\nR /etc\nR /root".to_owned()];
        let mut screened = config(vec![repo(
            1,
            "nas.lan",
            vec![
                ScheduleConfig {
                    include_patterns: vec!["/srv/keep".to_owned()],
                    ..schedule(5, &["/srv"])
                },
                ScheduleConfig {
                    include_patterns: injected(),
                    ..schedule(6, &["/srv"])
                },
                ScheduleConfig {
                    exclude_patterns: injected(),
                    ..schedule(7, &["/srv"])
                },
            ],
        )]);

        let refusals = HostLimits::default().screen(&mut screened);

        let kept: Vec<i64> = first(&screened).schedules.iter().map(|s| s.id).collect();
        assert_eq!(kept, [5]);
        for id in [6, 7] {
            let refusal = refusals.run(RepoId(1), Some(id)).unwrap();
            assert!(refusal.contains("holds a line break"), "{refusal}");
        }
    }
}
