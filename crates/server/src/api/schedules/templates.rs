// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The workload templates the new-schedule wizard offers.
//!
//! A backup whose source does not exist on a host fails there, so a template
//! names few paths, and `/etc` first: the canary file goes into the first one.
//! Its excludes stay close to known locations rather than matching names like
//! `cache` or `*.log` anywhere, which would also drop code and user uploads.

use std::future::{Ready, ready};

use axum::Json;
use shared::schedule_template::{ScheduleTemplate, ScheduleTemplateId};

use crate::api::auth::AuthUser;

/// Patterns left out for one reason, which becomes a comment above them.
struct ExcludeGroup {
    reason: &'static str,
    patterns: &'static [&'static str],
}

/// What a template is written as. The live database files a template leaves
/// out are part of `dumps`, so none can exclude them without taking dumps.
struct Definition {
    id: ScheduleTemplateId,
    name: &'static str,
    description: &'static str,
    paths: &'static [&'static str],
    excludes: &'static [ExcludeGroup],
    dumps: Option<ExcludeGroup>,
    cron_expression: &'static str,
    missed_backup_threshold: i32,
    keep_daily: i32,
    keep_weekly: i32,
    keep_monthly: i32,
    notes: &'static [&'static str],
}

const ETC_SECRETS: &str = "/etc also holds secrets: private keys, such as TLS keys under \
                           /etc/letsencrypt and /etc/ssl/private, and password hashes. Anyone who \
                           can restore from the repository can read them, so keep it encrypted, \
                           or exclude those folders.";

const DEFINITIONS: [Definition; 4] = [
    Definition {
        id: ScheduleTemplateId::WebServer,
        name: "Web server",
        description: "System configuration, including TLS certificates and their private keys, \
                      and the websites under /var/www and /srv.",
        paths: &["/etc", "/var/www", "/srv"],
        excludes: &[
            ExcludeGroup {
                reason: "Caches the web applications build again",
                patterns: &[
                    "*/wp-content/cache",
                    "*/storage/framework/cache",
                    "*/storage/framework/views",
                    "sh:/var/www/*/var/cache",
                    "sh:/srv/*/var/cache",
                    "sh:/srv/www/*/var/cache",
                ],
            },
            ExcludeGroup {
                reason: "Log folders of each site",
                patterns: &[
                    "*/storage/logs",
                    "sh:/var/www/*/logs",
                    "sh:/srv/*/logs",
                    "sh:/srv/www/*/logs",
                ],
            },
        ],
        dumps: None,
        cron_expression: "0 1 * * *",
        missed_backup_threshold: 3,
        keep_daily: 7,
        keep_weekly: 4,
        keep_monthly: 6,
        notes: &[
            ETC_SECRETS,
            "A database the websites use is not included. To dump it, set it up on the Sources \
             tab of the host's page and turn on Databases for this schedule.",
        ],
    },
    Definition {
        id: ScheduleTemplateId::DatabaseHost,
        name: "Database host",
        description: "System configuration and a dump of every database the host includes, \
                      instead of the live database files.",
        paths: &["/etc"],
        excludes: &[],
        dumps: Some(ExcludeGroup {
            reason: "Live database files: the archive holds dumps instead, so remove these lines \
                     if you turn Databases off",
            patterns: &[
                "/var/lib/postgresql",
                "/var/lib/pgsql",
                "/var/lib/mysql",
                "/var/lib/mongodb",
                "/var/lib/mongo",
            ],
        }),
        cron_expression: "30 1 * * *",
        missed_backup_threshold: 3,
        keep_daily: 14,
        keep_weekly: 8,
        keep_monthly: 12,
        notes: &[ETC_SECRETS],
    },
    Definition {
        id: ScheduleTemplateId::Workstation,
        name: "Workstation",
        description: "The home directories of a Linux desktop or laptop, without caches and \
                      trash. Runs at noon, when it is likely to be on.",
        paths: &["/home"],
        excludes: &[
            ExcludeGroup {
                reason: "Caches and downloaded packages",
                patterns: &[
                    "sh:/home/*/.cache",
                    "sh:/home/*/.var/app/*/cache",
                    "sh:/home/*/snap/*/*/.cache",
                    "sh:/home/*/.npm/_cacache",
                    "sh:/home/*/.gradle/caches",
                    "sh:/home/*/.cargo/registry",
                ],
            },
            ExcludeGroup {
                reason: "Browser caches kept next to the profile",
                patterns: &[
                    "sh:/home/*/.config/**/Cache",
                    "sh:/home/*/.config/**/Code Cache",
                    "sh:/home/*/.config/**/GPUCache",
                    "sh:/home/*/.config/**/CacheStorage",
                ],
            },
            ExcludeGroup {
                reason: "Trash",
                patterns: &["sh:/home/*/.local/share/Trash", "sh:/home/.Trash-*"],
            },
        ],
        dumps: None,
        cron_expression: "0 12 * * *",
        missed_backup_threshold: 14,
        keep_daily: 14,
        keep_weekly: 8,
        keep_monthly: 6,
        notes: &[
            "A laptop that is off at noon misses that run. To run it once the laptop is back, \
             turn on Host is not always online under Power & dependencies on the host's page.",
            "Home directories hold private keys and saved passwords. Anyone who can restore from \
             the repository can read them, so keep it encrypted.",
        ],
    },
    Definition {
        id: ScheduleTemplateId::DockerHost,
        name: "Docker host",
        description: "Docker's named volumes, system configuration, and the compose files under \
                      /opt and /srv, without image layers.",
        paths: &["/etc", "/var/lib/docker/volumes", "/opt", "/srv"],
        excludes: &[ExcludeGroup {
            reason: "Image layers and build cache, which Docker pulls or builds again",
            patterns: &[
                "/var/lib/docker/overlay2",
                "/var/lib/docker/image",
                "/var/lib/docker/buildkit",
                "/var/lib/containerd",
            ],
        }],
        dumps: None,
        cron_expression: "0 4 * * *",
        missed_backup_threshold: 3,
        keep_daily: 7,
        keep_weekly: 4,
        keep_monthly: 6,
        notes: &[
            "Volumes are read while the containers run, and a database copied that way may not \
             start again. Label its container for database dumps and turn on Databases for this \
             schedule.",
            "Add the folder of any compose file or bind mount kept elsewhere. Data a container \
             writes outside a volume or bind mount is not backed up.",
            ETC_SECRETS,
        ],
    },
];

fn owned(texts: &[&str]) -> Vec<String> {
    texts.iter().map(|&text| text.to_owned()).collect()
}

impl From<&Definition> for ScheduleTemplate {
    fn from(definition: &Definition) -> Self {
        let exclude_patterns_raw = definition
            .excludes
            .iter()
            .chain(&definition.dumps)
            .map(|group| format!("# {}\n{}", group.reason, group.patterns.join("\n")))
            .collect::<Vec<_>>()
            .join("\n\n");
        Self {
            id: definition.id,
            name: definition.name.to_owned(),
            description: definition.description.to_owned(),
            backup_sources: owned(definition.paths),
            exclude_patterns_raw,
            live_database_excludes: definition
                .dumps
                .as_ref()
                .map_or_else(Vec::new, |group| owned(group.patterns)),
            database_backup_enabled: definition.dumps.is_some(),
            cron_expression: definition.cron_expression.to_owned(),
            missed_backup_threshold: definition.missed_backup_threshold,
            // Each runs once a day, so the daily count is the finest one.
            keep_hourly: 0,
            keep_daily: definition.keep_daily,
            keep_weekly: definition.keep_weekly,
            keep_monthly: definition.keep_monthly,
            keep_yearly: 0,
            notes: owned(definition.notes),
        }
    }
}

fn templates() -> Vec<ScheduleTemplate> {
    DEFINITIONS.iter().map(ScheduleTemplate::from).collect()
}

#[utoipa::path(
    get,
    path = "/api/schedules/templates",
    tag = "Schedules",
    operation_id = "listScheduleTemplates",
    responses(
        (status = 200, description = "Workload templates", body = Vec<ScheduleTemplate>),
        (status = 401, description = "Unauthorized"),
    )
)]
/// List the workload templates a new backup schedule can start from.
pub fn list_schedule_templates(_auth: AuthUser) -> Ready<Json<Vec<ScheduleTemplate>>> {
    ready(Json(templates()))
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use serde_json::json;
    use shared::types::ScheduleFilesMode;

    use super::{ScheduleTemplate, templates};
    use crate::{
        api::schedules::{
            CreateScheduleRequest, backup_sources_problem, check_cron_expression,
            retention::KeepCounts, text_limits::ScheduleTextFields,
            validate_missed_backup_threshold,
        },
        config_assembler::parse_raw_pattern_lines,
    };

    /// The request the wizard sends for a template nobody edited.
    fn request(template: &ScheduleTemplate) -> CreateScheduleRequest {
        serde_json::from_value(json!({
            "agent_ids": [1],
            "repo_id": 1,
            "name": template.name,
            "cron_expression": template.cron_expression,
            "files_mode": "own",
            "backup_sources": template.backup_sources,
            "exclude_patterns_raw": template.exclude_patterns_raw,
            "database_backup_enabled": template.database_backup_enabled,
            "missed_backup_threshold": template.missed_backup_threshold,
            "keep_hourly": template.keep_hourly,
            "keep_daily": template.keep_daily,
            "keep_weekly": template.keep_weekly,
            "keep_monthly": template.keep_monthly,
            "keep_yearly": template.keep_yearly,
        }))
        .unwrap()
    }

    #[test]
    fn every_template_passes_the_checks_creating_a_schedule_makes() {
        for template in templates() {
            let request = request(&template);
            ScheduleTextFields::from(&request).validate().unwrap();
            KeepCounts::from(&request.settings).validate("").unwrap();
            check_cron_expression(&request.cron_expression).unwrap();
            validate_missed_backup_threshold(template.missed_backup_threshold).unwrap();
            assert_eq!(
                backup_sources_problem(
                    ScheduleFilesMode::Own,
                    !template.backup_sources.is_empty(),
                    template.database_backup_enabled,
                    || false,
                ),
                None,
                "{}",
                template.name
            );
        }
    }

    #[test]
    fn no_template_prunes_everything_or_keeps_nothing_recent() {
        for template in templates() {
            assert!(template.keep_daily >= 7, "{}", template.name);
            assert!(template.keep_weekly >= 4, "{}", template.name);
            assert!(template.keep_monthly >= 6, "{}", template.name);
        }
    }

    #[test]
    fn templates_have_distinct_ids_and_names() {
        let all = templates();
        let ids: HashSet<_> = all.iter().map(|t| t.id).collect();
        let names: HashSet<_> = all.iter().map(|t| t.name.as_str()).collect();
        assert_eq!((ids.len(), names.len()), (all.len(), all.len()));
    }

    #[test]
    fn paths_are_absolute_plain_and_named_once() {
        for template in templates() {
            for path in &template.backup_sources {
                assert!(path.starts_with('/') && path.len() > 1, "{path}");
                assert!(!path.ends_with('/') && !path.contains(['*', ' ']), "{path}");
            }
            let unique: HashSet<_> = template.backup_sources.iter().collect();
            assert_eq!(unique.len(), template.backup_sources.len());
        }
    }

    /// Reads the text with the parser that builds the agent's configuration:
    /// a reason that lost its `#` would reach borg as a pattern.
    #[test]
    fn excludes_are_anchored_patterns_that_leave_every_source_in() {
        for template in templates() {
            let patterns = parse_raw_pattern_lines(&template.exclude_patterns_raw);
            assert!(!patterns.is_empty(), "{}", template.name);
            for pattern in &patterns {
                let anchored = pattern.strip_prefix("sh:").unwrap_or(pattern);
                assert!(
                    anchored.starts_with('/') || anchored.starts_with("*/"),
                    "{pattern} only matches at the top of the backup"
                );
                assert!(
                    !template
                        .backup_sources
                        .iter()
                        .any(|source| source == anchored
                            || source.starts_with(&format!("{anchored}/"))),
                    "{pattern} drops a whole source of {}",
                    template.name
                );
            }
        }
    }

    #[test]
    fn live_database_files_are_only_left_out_together_with_dumps() {
        let all = templates();
        let dumping: Vec<_> = all.iter().filter(|t| t.database_backup_enabled).collect();
        assert_eq!(dumping.len(), 1);
        for template in &all {
            assert_eq!(
                template.live_database_excludes.is_empty(),
                !template.database_backup_enabled
            );
            let patterns = parse_raw_pattern_lines(&template.exclude_patterns_raw);
            assert!(
                template
                    .live_database_excludes
                    .iter()
                    .all(|live| patterns.contains(live))
            );
            assert_eq!(
                patterns.iter().any(|p| p.contains("/var/lib/postgresql")),
                template.database_backup_enabled
            );
        }
    }

    #[test]
    fn a_template_that_takes_etc_says_it_holds_private_keys() {
        for template in templates() {
            let takes_etc = template.backup_sources.iter().any(|path| path == "/etc");
            let says_so = template
                .notes
                .iter()
                .any(|note| note.contains("TLS keys") && note.contains("/etc/letsencrypt"));
            assert_eq!(says_so, takes_etc, "{}", template.name);
        }
    }
}
