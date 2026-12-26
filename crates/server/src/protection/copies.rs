// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The rules about the copies of what a host backs up. Each looks at the
//! backups that hold the same data, one for each repository.

use shared::{protection::ProtectionFix, provider::HostProvider};

use super::verdict::Verdict;
use crate::db::protection::TargetRow;

/// The best verdict `judge` gives on one of `copies`. A repository that holds
/// no backup yet is no copy, whatever else is true of it.
pub(super) fn any_copy(copies: &[&TargetRow], judge: impl Fn(&TargetRow) -> Verdict) -> Verdict {
    Verdict::best(copies.iter().map(|copy| {
        if copy.last_success_at.is_some() {
            judge(copy)
        } else {
            no_backup(copy)
        }
    }))
}

fn no_backup(copy: &TargetRow) -> Verdict {
    let repo = &copy.repo_name;
    if copy.awaits_first_run() {
        Verdict::Unknown(format!("The first backup to {repo} has not finished"))
    } else {
        Verdict::Missing(
            format!("{repo} holds no backup of this host"),
            ProtectionFix::Schedule {
                schedule_id: copy.schedule_id,
            },
        )
    }
}

/// Whether more than one repository holds the data.
pub(super) fn second_copy(copies: &[&TargetRow]) -> Verdict {
    if let [only] = copies {
        return Verdict::Missing(
            format!(
                "{} backs up to {} alone",
                only.schedule_name, only.repo_name
            ),
            ProtectionFix::ScheduleTargets {
                schedule_id: only.schedule_id,
            },
        );
    }
    let holding = copies.iter().filter(|c| c.last_success_at.is_some());
    if holding.count() > 1 {
        return Verdict::Met("Everything is in more than one repository".to_owned());
    }
    Verdict::best(
        copies
            .iter()
            .filter(|c| c.last_success_at.is_none())
            .map(|c| no_backup(c)),
    )
}

/// Whether a copy is in another location than its host. Only a hosting provider
/// and S3 storage say so for certain, the latter because the server refuses
/// private addresses: another machine may well stand on the same shelf.
pub(super) fn offsite(copy: &TargetRow) -> Verdict {
    let repo = &copy.repo_name;
    if copy.s3_copy_current == Some(true) {
        return Verdict::Met("S3 storage keeps a copy".to_owned());
    }
    if copy.repo_machine_id == copy.host_machine_id {
        return if copy.s3_copy_current == Some(false) {
            Verdict::Missing(
                format!("The offsite copy of {repo} failed or is behind"),
                ProtectionFix::RepositoryOffsiteCopy {
                    repo_id: copy.repo_id,
                },
            )
        } else {
            Verdict::Missing(
                format!("{repo} is on the machine it backs up"),
                ProtectionFix::ScheduleTargets {
                    schedule_id: copy.schedule_id,
                },
            )
        };
    }
    match copy.provider {
        HostProvider::Hetzner | HostProvider::RsyncNet | HostProvider::Borgbase => {
            Verdict::Met("A hosting provider keeps a copy".to_owned())
        }
        HostProvider::Generic => Verdict::Unknown(format!(
            "{repo} is on another machine, but the server cannot tell where that one is"
        )),
    }
}

/// Whether a copy is out of reach of its host. The setting only means something
/// on a host whose SSH server obeys it, which not every hosting provider
/// promises, and `BorgBase` has a setting of its own that the server does not
/// see.
pub(super) fn append_only(copy: &TargetRow) -> Verdict {
    let repo = &copy.repo_name;
    let fix = ProtectionFix::RepositoryAppendOnly {
        repo_id: copy.repo_id,
    };
    match (copy.provider, copy.append_only) {
        (HostProvider::Borgbase, _) => Verdict::Unknown(format!(
            "BorgBase decides whether {repo} is append-only, and the server cannot read that"
        )),
        (HostProvider::Hetzner | HostProvider::RsyncNet, true) => Verdict::Unknown(format!(
            "The provider of {repo} may not enforce append-only"
        )),
        // Turning it on there would not help, so the way out is another copy.
        (HostProvider::Hetzner | HostProvider::RsyncNet, false) => Verdict::Missing(
            format!("{repo} is at a provider that does not enforce append-only"),
            ProtectionFix::ScheduleTargets {
                schedule_id: copy.schedule_id,
            },
        ),
        (HostProvider::Generic, false) => {
            Verdict::Missing(format!("{repo} is not append-only"), fix)
        }
        (HostProvider::Generic, true) => match copy.restriction_in_place {
            Some(false) => Verdict::Missing(
                format!("The append-only restriction of {repo} is gone"),
                fix,
            ),
            Some(true) | None => Verdict::Met("A copy is append-only".to_owned()),
        },
    }
}
