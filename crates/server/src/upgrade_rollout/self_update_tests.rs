// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

//! One agent's update of itself, against a registry the test connects agents
//! to and answers for, on paused time.

use std::{sync::Mutex, time::Duration};

use shared::protocol::ServerToAgent;
use tokio::{sync::mpsc, task::JoinHandle};

use super::{
    Progress, SelfUpdateReply,
    self_update::{Agent, AgentVersions, SelfUpdateError, Timeouts, update},
};
use crate::{AgentRegistry, PendingAgentUpdates, pending::Claim};

const AGENT: i64 = 3;
const TARGET: &str = "2.0.0";

#[derive(Default)]
struct Versions(Mutex<Option<String>>);

impl AgentVersions for Versions {
    fn version(&self, agent_id: i64) -> impl Future<Output = Option<String>> + Send {
        std::future::ready(self.0.lock().unwrap().clone().filter(|_| agent_id == AGENT))
    }
}

struct World {
    registry: AgentRegistry,
    pending: PendingAgentUpdates,
    versions: std::sync::Arc<Versions>,
}

impl World {
    fn new() -> Self {
        Self {
            registry: AgentRegistry::new(),
            pending: PendingAgentUpdates::default(),
            versions: std::sync::Arc::default(),
        }
    }

    async fn connect(&self, instance: &str, version: &str) -> mpsc::Receiver<ServerToAgent> {
        let (sender, receiver) = mpsc::channel(4);
        self.registry
            .register(AGENT, sender, false, None, Some(instance.to_owned()))
            .await;
        *self.versions.0.lock().unwrap() = Some(version.to_owned());
        receiver
    }

    fn update(&self) -> JoinHandle<Result<(), SelfUpdateError>> {
        let registry = self.registry.clone();
        let pending = self.pending.clone();
        let versions = std::sync::Arc::clone(&self.versions);
        tokio::spawn(async move {
            let agent = Agent {
                registry: &registry,
                pending: &pending,
                versions: versions.as_ref(),
                id: AGENT,
            };
            update(&agent, TARGET, Timeouts::default(), &Progress::detached()).await
        })
    }

    async fn answer(&self, receiver: &mut mpsc::Receiver<ServerToAgent>, reply: SelfUpdateReply) {
        let Some(ServerToAgent::UpdateAgent {
            request_id,
            version,
        }) = receiver.recv().await
        else {
            panic!("the agent is asked to update");
        };
        assert_eq!(version, TARGET);
        let Claim::Claimed(tx) = self.pending.claim(&request_id, AGENT).await else {
            panic!("the request waits for this agent's answer");
        };
        tx.send(reply).unwrap();
    }
}

fn staged() -> SelfUpdateReply {
    SelfUpdateReply::Staged {
        version: TARGET.to_owned(),
    }
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_comes_back_on_the_target_version_is_updated() {
    let world = World::new();
    let mut old = world.connect("old", "1.0.0").await;
    let update = world.update();

    world.answer(&mut old, staged()).await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    assert!(!update.is_finished(), "the old process is still connected");
    let _new = world.connect("new", TARGET).await;

    assert_eq!(update.await.unwrap(), Ok(()));
}

#[tokio::test(start_paused = true)]
async fn a_build_suffix_on_the_reported_version_still_counts_as_the_target() {
    let world = World::new();
    let mut old = world.connect("old", "1.0.0").await;
    let update = world.update();

    world.answer(&mut old, staged()).await;
    let _new = world.connect("new", &format!("{TARGET}+abc1234")).await;

    assert_eq!(update.await.unwrap(), Ok(()));
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_is_not_connected_is_not_asked() {
    let world = World::new();

    assert_eq!(
        world.update().await.unwrap(),
        Err(SelfUpdateError::NotConnected)
    );
}

#[tokio::test(start_paused = true)]
async fn the_agents_refusal_is_the_hosts_error() {
    let world = World::new();
    let mut old = world.connect("old", "1.0.0").await;
    let update = world.update();

    world
        .answer(
            &mut old,
            SelfUpdateReply::Failed("the build's signature does not match".to_owned()),
        )
        .await;

    let error = update.await.unwrap().unwrap_err();
    assert_eq!(error.to_string(), "the build's signature does not match");
}

#[tokio::test(start_paused = true)]
async fn an_agent_too_old_to_update_itself_is_told_to_go_over_ssh() {
    let world = World::new();
    let mut old = world.connect("old", "1.0.0").await;
    let update = world.update();

    world.answer(&mut old, SelfUpdateReply::Unsupported).await;

    let error = update.await.unwrap().unwrap_err();
    assert_eq!(
        error.to_string(),
        "this agent is too old to update itself; upgrade it over SSH once"
    );
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_never_stages_the_build_times_out() {
    let world = World::new();
    let _old = world.connect("old", "1.0.0").await;

    let error = world.update().await.unwrap().unwrap_err();

    assert_eq!(error, SelfUpdateError::NotStaged(Timeouts::default().stage));
    assert!(error.to_string().contains("within 5 minutes"), "{error}");
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_never_comes_back_times_out() {
    let world = World::new();
    let mut old = world.connect("old", "1.0.0").await;
    let update = world.update();

    world.answer(&mut old, staged()).await;
    world.registry.unregister(AGENT).await;

    let error = update.await.unwrap().unwrap_err();
    assert_eq!(
        error,
        SelfUpdateError::NotReconnected(Timeouts::default().reconnect)
    );
    assert!(error.to_string().contains("within 3 minutes"), "{error}");
}

#[tokio::test(start_paused = true)]
async fn an_agent_that_comes_back_on_its_old_version_failed_to_update() {
    let world = World::new();
    let mut old = world.connect("old", "1.0.0").await;
    let update = world.update();

    world.answer(&mut old, staged()).await;
    let _new = world.connect("new", "1.0.0").await;

    let error = update.await.unwrap().unwrap_err();
    assert_eq!(
        error,
        SelfUpdateError::WrongVersion {
            running: "1.0.0".to_owned(),
            target: TARGET.to_owned(),
        }
    );
}

/// A new process on the wrong version ends the wait at once instead of after
/// the whole reconnect timeout.
#[tokio::test(start_paused = true)]
async fn an_agent_back_on_the_wrong_version_fails_without_waiting_out_the_timeout() {
    let world = World::new();
    let mut old = world.connect("old", "1.0.0").await;
    let update = world.update();

    world.answer(&mut old, staged()).await;
    let staged_at = tokio::time::Instant::now();
    let _new = world.connect("new", "1.5.0").await;

    assert!(update.await.unwrap().is_err());
    assert!(
        staged_at.elapsed() < Duration::from_secs(10),
        "failed after {:?}",
        staged_at.elapsed()
    );
}

/// A new process whose version the server does not know yet is waited for:
/// only a version it reported can be wrong.
#[tokio::test(start_paused = true)]
async fn an_agent_back_without_a_known_version_is_waited_for() {
    let world = World::new();
    let mut old = world.connect("old", "1.0.0").await;
    let update = world.update();

    world.answer(&mut old, staged()).await;
    let _new = world.connect("new", "1.0.0").await;
    *world.versions.0.lock().unwrap() = None;
    tokio::time::sleep(Duration::from_secs(30)).await;
    assert!(
        !update.is_finished(),
        "an unknown version is not a wrong one"
    );
    *world.versions.0.lock().unwrap() = Some(TARGET.to_owned());

    assert_eq!(update.await.unwrap(), Ok(()));
}

/// An agent whose connection closed before the server could ask it is not
/// connected, however the registry still lists it.
#[tokio::test(start_paused = true)]
async fn an_agent_whose_connection_closed_is_not_asked() {
    let world = World::new();
    drop(world.connect("old", "1.0.0").await);

    assert_eq!(
        world.update().await.unwrap(),
        Err(SelfUpdateError::NotConnected)
    );
}

/// The database says which version an agent runs: the one it last
/// reported, none for an agent that never did or does not exist.
#[ignore = "requires DATABASE_URL"]
#[sqlx::test(migrations = "./migrations")]
async fn the_database_says_which_version_an_agent_runs(pool: sqlx::PgPool) {
    let agent = crate::db::insert_agent(&pool, "versioned-host", None, "hash", None, None)
        .await
        .unwrap();
    assert_eq!(pool.version(agent.id).await, None);

    crate::db::update_last_seen_and_version(&pool, agent.id, TARGET, None, None, None)
        .await
        .unwrap();

    assert_eq!(pool.version(agent.id).await.as_deref(), Some(TARGET));
    assert_eq!(pool.version(agent.id.saturating_add(1000)).await, None);
}
