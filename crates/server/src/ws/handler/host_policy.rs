// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The host policy an agent reports right after its Hello. The report comes
//! from the host, so nothing in it is trusted: it is cut down to what the UI
//! can show before it is kept.

use shared::{
    host_policy::{HostPolicyReport, MAX_REPORTED_HOOK_SCRIPTS, is_hook_script_name},
    protocol::ServerToUi,
};

use crate::{AppState, db};

/// The longest user name a report may carry.
const MAX_USER_LEN: usize = 64;
/// The longest release key fingerprint a report may carry.
const MAX_RELEASE_KEY_LEN: usize = 128;

/// `report` with whatever the UI cannot safely show left out: hook script
/// names that could not name a script, the ones past
/// [`MAX_REPORTED_HOOK_SCRIPTS`], and a user or release key that is too long
/// or holds anything but plain printable characters. Returns whether anything
/// was left out.
pub(super) fn sanitize(report: HostPolicyReport) -> (HostPolicyReport, bool) {
    let reported = report.hook_scripts.len();
    let had_user = report.user.is_some();
    let had_key = report.release_key.is_some();
    let hook_scripts: Vec<String> = report
        .hook_scripts
        .into_iter()
        .filter(|name| is_hook_script_name(name))
        .take(MAX_REPORTED_HOOK_SCRIPTS)
        .collect();
    let user = report.user.filter(|user| {
        is_short_plain(user, MAX_USER_LEN)
            && user
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.' | '$'))
    });
    let release_key = report
        .release_key
        .filter(|key| is_short_plain(key, MAX_RELEASE_KEY_LEN));
    let trimmed = hook_scripts.len() != reported
        || user.is_some() != had_user
        || release_key.is_some() != had_key;
    (
        HostPolicyReport {
            hook_scripts,
            user,
            release_key,
            ..report
        },
        trimmed,
    )
}

/// Whether `value` is non-empty, at most `max` bytes, and printable ASCII
/// without whitespace.
fn is_short_plain(value: &str, max: usize) -> bool {
    !value.is_empty() && value.len() <= max && value.chars().all(|c| c.is_ascii_graphic())
}

/// Keeps the policy `agent_id` reported, for the registry while it is
/// connected and in the database for while it is not, and tells the UI.
pub(super) async fn handle_host_policy(
    hostname: &str,
    agent_id: i64,
    state: &AppState,
    report: HostPolicyReport,
) {
    let (report, trimmed) = sanitize(report);
    if trimmed {
        tracing::warn!(
            hostname = %hostname,
            "the agent's host policy report held names that were too long or not plain; they \
             were left out"
        );
    }
    if let Err(e) = db::set_agent_host_policy(&state.pool, agent_id, &report).await {
        tracing::error!(hostname = %hostname, error = %e, "failed to record the host policy");
    }
    state.registry.set_host_policy(agent_id, report).await;
    state.ui_broadcast.send(ServerToUi::DataChanged);
}

#[cfg(test)]
mod tests {
    use shared::host_policy::{HostPolicy, PolicySource, SelfUpdateStatus};

    use super::*;

    fn report() -> HostPolicyReport {
        HostPolicyReport {
            policy: HostPolicy::default(),
            source: PolicySource::File,
            hook_scripts: vec!["pre.sh".to_owned()],
            runs_as_root: false,
            user: Some("assimilate".to_owned()),
            self_update: SelfUpdateStatus::Ready,
            release_key: Some("RWQ3f9a2".to_owned()),
            vm_helper: Some(shared::host_policy::VmHelperStatus::Ready),
        }
    }

    #[test]
    fn a_plain_report_is_kept_whole() {
        let (kept, trimmed) = sanitize(report());

        assert_eq!(kept, report());
        assert!(!trimmed);
    }

    #[test]
    fn hook_scripts_that_name_no_script_are_left_out() {
        let (kept, trimmed) = sanitize(HostPolicyReport {
            hook_scripts: vec![
                "pre.sh".to_owned(),
                "../../etc/shadow".to_owned(),
                "<script>".to_owned(),
                ".hidden".to_owned(),
            ],
            ..report()
        });

        assert_eq!(kept.hook_scripts, ["pre.sh"]);
        assert!(trimmed);
    }

    #[test]
    fn no_more_hook_scripts_are_kept_than_an_agent_may_report() {
        let many = MAX_REPORTED_HOOK_SCRIPTS.saturating_mul(4);
        let (kept, trimmed) = sanitize(HostPolicyReport {
            hook_scripts: (0..many).map(|n| format!("hook-{n}")).collect(),
            ..report()
        });

        assert_eq!(kept.hook_scripts.len(), MAX_REPORTED_HOOK_SCRIPTS);
        assert_eq!(
            kept.hook_scripts.first().map(String::as_str),
            Some("hook-0")
        );
        assert!(trimmed);
    }

    #[test]
    fn an_oversized_or_odd_user_or_key_is_dropped() {
        for (user, key) in [
            ("a".repeat(MAX_USER_LEN.saturating_add(1)), "RWQ".to_owned()),
            ("bad user".to_owned(), "RWQ".to_owned()),
            ("root\n".to_owned(), "RWQ".to_owned()),
            (
                "borg".to_owned(),
                "k".repeat(MAX_RELEASE_KEY_LEN.saturating_add(1)),
            ),
            ("borg".to_owned(), "key\u{1b}[31m".to_owned()),
        ] {
            let (kept, trimmed) = sanitize(HostPolicyReport {
                user: Some(user.clone()),
                release_key: Some(key.clone()),
                ..report()
            });

            assert!(trimmed, "{user:?} {key:?}");
            assert!(
                kept.user.as_deref() != Some(user.as_str())
                    || kept.release_key.as_deref() != Some(key.as_str()),
                "{user:?} {key:?}"
            );
        }
    }

    #[test]
    fn a_policy_without_names_is_not_trimmed() {
        let (kept, trimmed) = sanitize(HostPolicyReport {
            hook_scripts: Vec::new(),
            user: None,
            release_key: None,
            ..report()
        });

        assert!(!trimmed);
        assert_eq!(kept.user, None);
    }

    /// The policy is kept in the database, cut down, so the UI shows it while
    /// the agent is offline.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_reported_policy_is_kept_for_while_the_agent_is_offline(pool: sqlx::PgPool) {
        let state = crate::test_support::build_test_state(pool.clone(), b"host-policy-test-key");
        let agent = db::insert_agent(&pool, "policy-host", None, "hash", None, None)
            .await
            .expect("insert agent");
        let mut ui = state.ui_broadcast.subscribe();

        handle_host_policy(
            "policy-host",
            agent.id,
            &state,
            HostPolicyReport {
                hook_scripts: vec!["pre.sh".to_owned(), "../evil".to_owned()],
                ..report()
            },
        )
        .await;

        let stored = db::get_agent_by_id(&pool, agent.id)
            .await
            .expect("agent")
            .host_policy
            .expect("a policy")
            .0;
        assert_eq!(stored.hook_scripts, ["pre.sh"]);
        assert_eq!(stored.user.as_deref(), Some("assimilate"));
        assert!(matches!(ui.try_recv(), Ok(ServerToUi::DataChanged)));
    }

    /// A policy the database cannot take is still kept for the connected
    /// agent and shown: the agent reports it again when it reconnects.
    #[ignore = "requires DATABASE_URL"]
    #[sqlx::test(migrations = "./migrations")]
    async fn a_policy_the_database_cannot_take_is_still_kept_while_connected(pool: sqlx::PgPool) {
        let state = crate::test_support::build_test_state(pool.clone(), b"host-policy-test-key");
        let agent = db::insert_agent(&pool, "policy-host", None, "hash", None, None)
            .await
            .expect("insert agent");
        let (sender, _receiver) = tokio::sync::mpsc::channel(1);
        state
            .registry
            .register(agent.id, sender, false, None, None)
            .await;
        let mut ui = state.ui_broadcast.subscribe();
        pool.close().await;

        handle_host_policy("policy-host", agent.id, &state, report()).await;

        assert_eq!(state.registry.host_policy(agent.id).await, Some(report()));
        assert!(matches!(ui.try_recv(), Ok(ServerToUi::DataChanged)));
    }
}
