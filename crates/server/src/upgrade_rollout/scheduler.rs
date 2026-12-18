// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! The task that drives a rollout: it looks at the waiting hosts, starts as
//! many as there are free slots, and ends once every host is settled.

use std::{sync::Arc, time::Duration};

use futures_util::future::join_all;
use tokio::time::Instant;

use super::{
    UpgradeDriver,
    store::{Observation, UpgradeRollouts},
};

/// How often waiting hosts are looked at again when nothing else happens.
pub(super) const POLL: Duration = Duration::from_secs(2);

/// Drives rollout `id` until it has finished or is gone.
pub(super) async fn run<D: UpgradeDriver>(rollouts: UpgradeRollouts, id: u64, driver: Arc<D>) {
    loop {
        let Some(waiting) = rollouts.waiting(id) else {
            return;
        };
        let observed = join_all(waiting.into_iter().map(|(index, agent_id)| {
            let driver = Arc::clone(&driver);
            async move {
                let connected = driver.is_connected(agent_id).await;
                let busy = connected && driver.is_busy(agent_id).await;
                (index, Observation { connected, busy })
            }
        }))
        .await;
        let advance = rollouts.advance(id, &observed, Instant::now());
        advance.starts.into_iter().for_each(|(job, progress)| {
            let driver = Arc::clone(&driver);
            let rollouts = rollouts.clone();
            tokio::spawn(async move {
                let result = driver.upgrade(job, progress.clone()).await;
                rollouts.finish_host(&progress, result);
                driver.changed();
            });
        });
        if advance.changed {
            driver.changed();
        }
        if advance.exit {
            return;
        }
        rollouts.wait(POLL).await;
    }
}
