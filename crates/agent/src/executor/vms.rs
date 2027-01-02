// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Alexander Mohr

use std::{
    future::Future,
    sync::{Arc, PoisonError},
};

use shared::{
    protocol::AgentToServer,
    task_registry::TaskRegistry,
    types::AgentConfig,
    vm::{
        DiscoveredVm, VmBuildOutcome, VmBuildRequest, VmRunAction, VmSnapshotConfig,
        VmSnapshotMode, VmSnapshotOutcome,
    },
};
use tokio::sync::{Mutex, mpsc, oneshot};
use tracing::{info, warn};

use super::{Executor, send_outbound};
use crate::{
    backup::{BackupEngine, BackupTarget},
    host_policy::{PolicyRefusal, RestoreRules},
    vm::{VmError, VmStager},
    vm_access::{BuildsByHand, VmAccess, build_refusal},
};

/// Keeps the images of a staging run as they are until borg has read them,
/// on a host whose helper took them. An agent that stages them itself holds
/// nothing.
#[derive(Debug, Default)]
pub(super) struct MachinesHold {
    // Of the same type everywhere, although only Linux has a helper.
    _images: Option<Box<dyn std::fmt::Debug + Send + Sync>>,
}

/// Stages the virtual machines a backup carries, if any, whichever way this
/// host's agent gets at them, and adds to `warnings` those that are selected
/// but gone.
///
/// # Errors
///
/// Returns why the backup must not go ahead.
pub(super) async fn stage_machines(
    target: &BackupTarget,
    schedule_id: Option<i64>,
    outbound_tx: &mpsc::Sender<AgentToServer>,
    engine: &BackupEngine,
    warnings: &mut Vec<String>,
) -> Result<MachinesHold, String> {
    match engine.vm_access() {
        VmAccess::InProcess => {
            stage_configured_machines(target, schedule_id, outbound_tx, engine).await?;
            warnings.extend(missing_machines_warning(target, engine).await?);
            Ok(MachinesHold::default())
        }
        #[cfg(target_os = "linux")]
        VmAccess::Helper(helper) => {
            let Some(config) = &target.vm_snapshot else {
                return Ok(MachinesHold::default());
            };
            info!("Asking the virtual machine helper to stage this host's virtual machines");
            let (outcomes, images) = match helper.stage_all(config).await {
                Ok(staged) => staged,
                Err(e) => {
                    report_staging(schedule_id, Vec::new(), outbound_tx).await;
                    return Err(format!("could not stage the virtual machines: {e}"));
                }
            };
            // The helper says what it did to every domain the host has.
            let missing: Vec<&str> = config
                .selected()
                .filter(|domain| !outcomes.iter().any(|outcome| outcome.name == *domain))
                .collect();
            let missing = missing_warning(&missing);
            check_outcomes(schedule_id, outcomes, outbound_tx).await?;
            warnings.extend(missing);
            Ok(MachinesHold {
                _images: Some(Box::new(images)),
            })
        }
        #[cfg(target_os = "linux")]
        VmAccess::Unavailable => {
            if target.vm_snapshot.is_none() {
                return Ok(MachinesHold::default());
            }
            report_staging(schedule_id, Vec::new(), outbound_tx).await;
            Err(crate::vm_access::NoVmHelper.to_string())
        }
    }
}

/// Stages the domains of a host whose schedule asked for them, if any. A
/// target without virtual-machine settings is not an error, it is a backup
/// that does not carry machines.
pub(super) async fn stage_configured_machines(
    target: &BackupTarget,
    schedule_id: Option<i64>,
    outbound_tx: &mpsc::Sender<AgentToServer>,
    engine: &BackupEngine,
) -> Result<(), String> {
    let Some(vm_config) = target.vm_snapshot.clone() else {
        return Ok(());
    };
    info!("Staging virtual machines into {}", vm_config.staging_dir);
    stage_virtual_machines(&engine.vm_stager(vm_config), schedule_id, outbound_tx).await
}

/// The run's warning about the virtual machines its host selects by name that
/// libvirt no longer lists, if any is gone. Nothing else would say so: there
/// is no domain to stage, and so none to fail.
pub(super) async fn missing_machines_warning(
    target: &BackupTarget,
    engine: &BackupEngine,
) -> Result<Option<String>, String> {
    let Some(config) = &target.vm_snapshot else {
        return Ok(None);
    };
    let missing = engine
        .vm_stager(config.clone())
        .missing_domains()
        .await
        .map_err(|e| list_failure(&e))?;
    let missing: Vec<&str> = missing.iter().map(String::as_str).collect();
    Ok(missing_warning(&missing))
}

/// The warning about the selected domains `missing` from the host, if any is.
fn missing_warning(missing: &[&str]) -> Option<String> {
    (!missing.is_empty()).then(|| {
        format!(
            "These virtual machines are selected on this host, but it no longer has them, so this \
             run staged no image of them: {}. Turn them off in the host's virtual machine \
             settings if they are gone for good.",
            missing.join(", ")
        )
    })
}

fn list_failure(error: &VmError) -> String {
    format!("could not list the virtual machines of this host: {error}")
}

/// Stages this host's domains and reports what happened to each. Returns the
/// reason the backup must not go ahead, when a domain failed.
async fn stage_virtual_machines(
    stager: &VmStager,
    schedule_id: Option<i64>,
    outbound_tx: &mpsc::Sender<AgentToServer>,
) -> Result<(), String> {
    let outcomes = match stager.stage_all().await {
        Ok(outcomes) => outcomes,
        Err(e) => {
            report_staging(schedule_id, Vec::new(), outbound_tx).await;
            return Err(list_failure(&e));
        }
    };
    check_outcomes(schedule_id, outcomes, outbound_tx).await
}

/// Tells the server what staging did to each domain. Told even when the
/// phase found nothing or failed as a whole: an archive that silently holds
/// no virtual machines is worse than a run the operator is told about.
async fn report_staging(
    schedule_id: Option<i64>,
    outcomes: Vec<VmSnapshotOutcome>,
    outbound_tx: &mpsc::Sender<AgentToServer>,
) {
    let msg = AgentToServer::VmSnapshotReport {
        schedule_id,
        outcomes,
    };
    send_outbound(outbound_tx, msg).await;
}

/// Reports `outcomes` to the server, and returns the reason the backup must
/// not go ahead when a domain failed.
async fn check_outcomes(
    schedule_id: Option<i64>,
    outcomes: Vec<VmSnapshotOutcome>,
    outbound_tx: &mpsc::Sender<AgentToServer>,
) -> Result<(), String> {
    let failures: Vec<String> = outcomes
        .iter()
        .filter_map(|outcome| {
            outcome
                .error
                .as_ref()
                .map(|error| format!("{}: {error}", outcome.name))
        })
        .collect();
    report_staging(schedule_id, outcomes, outbound_tx).await;

    if failures.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "could not stage {} virtual machine(s): {}",
            failures.len(),
            failures.join("; ")
        ))
    }
}

/// Runs the operator's virtual machine requests - scans, builds and manual
/// snapshots - one after another, each on a task of its own.
///
/// On their own task so the executor keeps taking commands: a build that
/// merges and copies images, or a snapshot waiting for a scheduled run to give
/// the staging directory up, can take hours, and a cancellation or a config
/// update must not wait behind it.
///
/// One after another because that is how they always ran, and running them at
/// once is not safe: two builds of the same name write the same image files
/// and race `virsh define`, two builds from the same restore commit the same
/// increments into the same base, and a build reading a domain that a manual
/// snapshot is staging would read it half-written. A queue keeps each of these
/// apart without the executor having to know which two requests touch the
/// same files, and answers the requests in the order they came.
#[derive(Default)]
pub(super) struct VmQueue {
    /// Resolves once the operation queued last has finished, or its task is
    /// gone.
    tail: std::sync::Mutex<Option<oneshot::Receiver<()>>>,
}

impl VmQueue {
    /// Runs `operation` on a task registered with `task_registry`, once every
    /// operation queued before it has finished.
    fn enqueue(
        &self,
        task_registry: &TaskRegistry,
        operation: impl Future<Output = ()> + Send + 'static,
    ) {
        let (done, finished) = oneshot::channel::<()>();
        let previous = self
            .tail
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace(finished);
        task_registry.register(tokio::spawn(async move {
            if let Some(previous) = previous {
                // An error means the previous task is gone without finishing
                // - it panicked - which leaves nothing to wait for either.
                let _ = previous.await;
            }
            operation.await;
            drop(done);
        }));
    }
}

/// What a queued virtual machine operation needs of the executor.
struct VmWork {
    current_config: Arc<Mutex<Option<AgentConfig>>>,
    engine: Arc<BackupEngine>,
}

impl VmWork {
    /// The host's staging settings as they are when the operation runs.
    async fn host_settings(&self) -> VmSnapshotConfig {
        self.current_config
            .lock()
            .await
            .as_ref()
            .map_or_else(VmSnapshotConfig::default, |config| {
                config.vm_snapshot.clone()
            })
    }

    /// Reports which domains this host has, in answer to a scan request. A
    /// host with staging switched off still answers: the operator is usually
    /// scanning precisely because they are about to switch it on.
    async fn scan(&self, request_id: Option<String>) -> AgentToServer {
        let (vms, error) = match self.scan_host().await {
            Ok(vms) => (vms, None),
            Err(e) => {
                warn!("Virtual machine scan failed: {e}");
                (Vec::new(), Some(e))
            }
        };
        AgentToServer::VmScanResult {
            request_id,
            vms,
            error,
        }
    }

    async fn scan_host(&self) -> Result<Vec<DiscoveredVm>, String> {
        let settings = self.host_settings().await;
        match self.engine.vm_access() {
            VmAccess::InProcess => self
                .engine
                .vm_stager(settings)
                .scan()
                .await
                .map_err(|e| e.to_string()),
            #[cfg(target_os = "linux")]
            VmAccess::Helper(helper) => helper.scan(&settings).await.map_err(|e| e.to_string()),
            #[cfg(target_os = "linux")]
            VmAccess::Unavailable => Err(crate::vm_access::NoVmHelper.to_string()),
        }
    }

    /// Builds a domain out of files a restore put back on disk. The host's
    /// own staging settings do not apply: the request says where to read from
    /// and where the images go.
    async fn build(&self, request_id: String, request: &VmBuildRequest) -> AgentToServer {
        info!(
            "Building virtual machine {} from {}",
            request.name, request.source_dir
        );
        let (outcome, error) = match self.build_here(request).await {
            Ok(outcome) => (Some(outcome), None),
            Err(e) => {
                warn!("Virtual machine build failed: {e}");
                (None, Some(e))
            }
        };
        AgentToServer::VmBuildResult {
            request_id,
            outcome,
            error,
        }
    }

    async fn build_here(&self, request: &VmBuildRequest) -> Result<VmBuildOutcome, String> {
        // Images and a definition with devices of the host are a restore that
        // goes anywhere, whichever folder the server names for them.
        match self.engine.host_limits().restore {
            RestoreRules::Anywhere => {}
            RestoreRules::Off => return Err(PolicyRefusal::RestoreOff.to_string()),
            RestoreRules::Staging(_) => {
                return Err(build_refusal(BuildsByHand::StagedRestores, request));
            }
        }
        match self.engine.vm_access() {
            #[cfg(target_os = "linux")]
            VmAccess::InProcess => self
                .engine
                .vm_stager(VmSnapshotConfig::default())
                .build(request)
                .await
                .map_err(|e| e.to_string()),
            // Only Linux has the checks that restored images need.
            #[cfg(not(target_os = "linux"))]
            VmAccess::InProcess => {
                let refused = format!(
                    "{} is not built: only an agent on a Linux host builds virtual machines",
                    request.name
                );
                std::future::ready(Err(refused)).await
            }
            #[cfg(target_os = "linux")]
            VmAccess::Helper(_) | VmAccess::Unavailable => {
                Err(build_refusal(BuildsByHand::NotRoot, request))
            }
        }
    }

    /// Stages one domain right now, in answer to a manual "snapshot now"
    /// request. Uses the host's own staging settings, the same as a
    /// schedule's backup would, so the domain lands wherever the operator
    /// configured.
    async fn stage(&self, request_id: Option<String>, domain: &str) -> AgentToServer {
        let outcome = self
            .stage_on_host(domain)
            .await
            .unwrap_or_else(|error| not_staged(domain, error));
        AgentToServer::VmStageResult {
            request_id,
            outcome,
        }
    }

    async fn stage_on_host(&self, domain: &str) -> Result<VmSnapshotOutcome, String> {
        let settings = self.host_settings().await;
        self.engine
            .host_limits()
            .check_vm_staging(&settings)
            .map_err(|refusal| refusal.to_string())?;
        match self.engine.vm_access() {
            VmAccess::InProcess => Ok(self.engine.vm_stager(settings).stage_one(domain).await),
            #[cfg(target_os = "linux")]
            VmAccess::Helper(helper) => helper
                .stage_one(&settings, domain)
                .await
                .map_err(|e| e.to_string()),
            #[cfg(target_os = "linux")]
            VmAccess::Unavailable => Err(crate::vm_access::NoVmHelper.to_string()),
        }
    }
}

/// The outcome of a domain that was not staged because of `error`.
fn not_staged(domain: &str, error: String) -> VmSnapshotOutcome {
    VmSnapshotOutcome {
        name: domain.to_owned(),
        action: VmRunAction::Skipped,
        mode: VmSnapshotMode::default(),
        staged_bytes: 0,
        chain_length: 0,
        error: Some(error),
    }
}

impl Executor {
    /// Why the host's policy refuses virtual machine work, when it does.
    fn vms_refused(&self) -> Option<String> {
        (!self.limits.policy.vms).then(|| crate::host_policy::PolicyRefusal::VmsOff.to_string())
    }

    /// Queues a virtual machine operation, whose answer `reply` gives, and
    /// sends that answer to the server once it has run. A refusal by the
    /// host's policy is queued too, so requests are answered in order.
    fn queue_vm_operation<Reply>(
        &self,
        outbound_tx: &mpsc::Sender<AgentToServer>,
        reply: impl FnOnce(VmWork, Option<String>) -> Reply,
    ) where
        Reply: Future<Output = AgentToServer> + Send + 'static,
    {
        let work = VmWork {
            current_config: Arc::clone(&self.current_config),
            engine: Arc::clone(&self.engine),
        };
        let reply = reply(work, self.vms_refused());
        let outbound_tx = outbound_tx.clone();
        self.vm_queue.enqueue(&self.task_registry, async move {
            send_outbound(&outbound_tx, reply.await).await;
        });
    }

    /// Queues a scan request, answered with a refusal when the host's policy
    /// turns virtual machines off.
    pub(super) fn handle_scan_vms(
        &self,
        request_id: Option<String>,
        outbound_tx: &mpsc::Sender<AgentToServer>,
    ) {
        self.queue_vm_operation(outbound_tx, |work, refused| async move {
            match refused {
                Some(error) => AgentToServer::VmScanResult {
                    request_id,
                    vms: Vec::new(),
                    error: Some(error),
                },
                None => work.scan(request_id).await,
            }
        });
    }

    /// Queues a build request, answered with a refusal when the host's policy
    /// turns virtual machines off.
    pub(super) fn handle_build_vm(
        &self,
        request_id: String,
        request: &VmBuildRequest,
        outbound_tx: &mpsc::Sender<AgentToServer>,
    ) {
        let request = request.clone();
        self.queue_vm_operation(outbound_tx, |work, refused| async move {
            match refused {
                Some(error) => AgentToServer::VmBuildResult {
                    request_id,
                    outcome: None,
                    error: Some(error),
                },
                None => work.build(request_id, &request).await,
            }
        });
    }

    /// Queues a "snapshot now" request, answered with a refusal when the
    /// host's policy turns virtual machines off.
    pub(super) fn handle_stage_vm(
        &self,
        request_id: Option<String>,
        domain: String,
        outbound_tx: &mpsc::Sender<AgentToServer>,
    ) {
        self.queue_vm_operation(outbound_tx, |work, refused| async move {
            match refused {
                Some(error) => AgentToServer::VmStageResult {
                    request_id,
                    outcome: not_staged(&domain, error),
                },
                None => work.stage(request_id, &domain).await,
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use shared::{
        database::DatabaseBackupConfig,
        protocol::AgentToServer,
        task_registry::TaskRegistry,
        types::{AgentConfig, RepoId},
        vm::{VmBuildAction, VmBuildRequest, VmSnapshotConfig},
    };
    use tokio::sync::mpsc;

    use crate::executor::{Executor, ExecutorCommand};

    const DOMAIN: &str = "assimilate-test-no-such-domain";

    /// An executor whose host stages virtual machines into `staging_dir`.
    async fn executor_staging_into(
        staging_dir: &std::path::Path,
        task_registry: TaskRegistry,
    ) -> Executor {
        let executor = Executor::new(
            crate::endpoint::test_support::endpoint("ws://127.0.0.1:9"),
            task_registry,
        );
        *executor.current_config.lock().await = Some(AgentConfig {
            agent_hostname: "hostname".to_owned(),
            vm_snapshot: VmSnapshotConfig {
                staging_dir: staging_dir.display().to_string(),
                ..VmSnapshotConfig::default()
            },
            database_backup: DatabaseBackupConfig::default(),
            skip_targets: Vec::new(),
            repos: Vec::new(),
        });
        executor
    }

    /// A build that fails at once: its source holds no staged domain.
    fn failing_build(dir: &std::path::Path) -> ExecutorCommand {
        ExecutorCommand::BuildVm {
            request_id: "build".to_owned(),
            request: VmBuildRequest {
                source_dir: dir.join("missing").display().to_string(),
                name: DOMAIN.to_owned(),
                image_dir: dir.join("images").display().to_string(),
                action: VmBuildAction::Define,
            },
        }
    }

    async fn next(rx: &mut mpsc::Receiver<AgentToServer>) -> AgentToServer {
        tokio::time::timeout(Duration::from_secs(30), rx.recv())
            .await
            .expect("the agent answers")
            .expect("the outbound channel stays open")
    }

    /// A manual snapshot waiting for the staging directory - held here as a
    /// scheduled run would hold it - does not stop the executor taking the
    /// next command, and the requests queued behind it are answered after it,
    /// in the order they came.
    #[tokio::test]
    async fn commands_are_handled_while_a_manual_snapshot_waits() {
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join("staging");
        let held = crate::vm::hold_staging_dir(&staging).await;
        let executor = executor_staging_into(&staging, TaskRegistry::default()).await;
        let (cmd_tx, cmd_rx) = mpsc::channel(16);
        let (out_tx, mut out_rx) = mpsc::channel(16);
        let running = tokio::spawn(executor.run(cmd_rx, out_tx));

        let stage = ExecutorCommand::StageVm {
            request_id: Some("stage".to_owned()),
            domain: DOMAIN.to_owned(),
        };
        cmd_tx.send(stage).await.unwrap();
        cmd_tx.send(failing_build(dir.path())).await.unwrap();
        let repo_id = RepoId(4);
        cmd_tx
            .send(ExecutorCommand::CancelBackup { repo_id })
            .await
            .unwrap();

        // The snapshot cannot have answered: the directory is still held.
        assert!(matches!(
            next(&mut out_rx).await,
            AgentToServer::BackupNotRunning { repo_id: r } if r == repo_id
        ));

        drop(held);
        assert!(matches!(
            next(&mut out_rx).await,
            AgentToServer::VmStageResult { request_id: Some(id), outcome }
                if id == "stage" && outcome.name == DOMAIN
        ));
        assert!(matches!(
            next(&mut out_rx).await,
            AgentToServer::VmBuildResult { request_id, outcome: None, error: Some(_) }
                if request_id == "build"
        ));

        drop(cmd_tx);
        running.await.unwrap();
    }

    /// A queued operation is registered with the task registry, so shutdown
    /// joins it rather than dropping it mid-run.
    #[tokio::test]
    async fn shutdown_joins_a_queued_operation() {
        let dir = tempfile::tempdir().unwrap();
        let staging = dir.path().join("staging");
        let held = crate::vm::hold_staging_dir(&staging).await;
        let task_registry = TaskRegistry::default();
        let executor = executor_staging_into(&staging, task_registry.clone()).await;
        let (tx, mut rx) = mpsc::channel(4);

        executor.handle_stage_vm(Some("stage".to_owned()), DOMAIN.to_owned(), &tx);
        assert_eq!(task_registry.pending_count(), 1);

        drop(held);
        assert_eq!(task_registry.shutdown(Duration::from_secs(30)).await, 0);
        assert!(matches!(
            rx.try_recv(),
            Ok(AgentToServer::VmStageResult { request_id: Some(id), .. }) if id == "stage"
        ));
    }

    /// An operation whose predecessor's task died still runs.
    #[tokio::test]
    async fn an_operation_runs_after_its_predecessor_panics() {
        let queue = super::VmQueue::default();
        let task_registry = TaskRegistry::default();
        let (ran_tx, ran_rx) = tokio::sync::oneshot::channel();

        queue.enqueue(&task_registry, async { panic!("the first operation dies") });
        queue.enqueue(&task_registry, async move {
            ran_tx.send(()).unwrap();
        });

        tokio::time::timeout(Duration::from_secs(30), ran_rx)
            .await
            .expect("the second operation runs")
            .unwrap();
    }

    /// A scan and a build taken from the command queue report what libvirt
    /// said, here the doubles under `tests/mock-virt`.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_scan_and_a_build_report_their_results() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let restored = dir.path().join("restored");
        for made in [&state, &restored] {
            tokio::fs::create_dir(made).await.unwrap();
        }
        let xml = "<domain>
  <name>web01</name>
  <devices>
    <disk type='file' device='disk'>
      <source file='/var/lib/libvirt/images/web01.img'/>
      <target dev='vda' bus='virtio'/>
    </disk>
  </devices>
</domain>
";
        for (path, content) in [
            (state.join("domains"), "web01\n"),
            (state.join("states"), "web01 running\n"),
            (restored.join("domain.xml"), xml),
            (restored.join("chain.txt"), "vda vda.img\n"),
            (restored.join("vda.img"), "image"),
        ] {
            tokio::fs::write(path, content).await.unwrap();
        }

        let mut executor =
            executor_staging_into(&dir.path().join("staging"), TaskRegistry::default()).await;
        executor.engine = std::sync::Arc::new(
            crate::backup::BackupEngine::new(TaskRegistry::default())
                .with_vm_tools(crate::vm::MockVmTools { state }),
        );
        let (cmd_tx, cmd_rx) = mpsc::channel(4);
        let (out_tx, mut out_rx) = mpsc::channel(4);
        cmd_tx
            .send(ExecutorCommand::ScanVms {
                request_id: Some("scan".to_owned()),
            })
            .await
            .unwrap();
        cmd_tx
            .send(ExecutorCommand::BuildVm {
                request_id: "build".to_owned(),
                request: VmBuildRequest {
                    source_dir: restored.display().to_string(),
                    name: DOMAIN.to_owned(),
                    image_dir: dir.path().join("images").display().to_string(),
                    action: VmBuildAction::FilesOnly,
                },
            })
            .await
            .unwrap();
        drop(cmd_tx);
        executor.run(cmd_rx, out_tx).await;

        assert!(matches!(
            next(&mut out_rx).await,
            AgentToServer::VmScanResult { request_id: Some(id), vms, error: None }
                if id == "scan" && matches!(vms.as_slice(), [vm] if vm.name == "web01")
        ));
        assert!(matches!(
            next(&mut out_rx).await,
            AgentToServer::VmBuildResult { request_id, outcome: Some(outcome), error: None }
                if request_id == "build" && outcome.name == DOMAIN && !outcome.defined
        ));
    }
}
