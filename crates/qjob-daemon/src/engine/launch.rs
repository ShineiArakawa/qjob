//! Starting a job's supervisor.

use std::collections::BTreeMap;
use std::fs::{self, DirBuilder};
use std::os::fd::OwnedFd;
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Child;

use anyhow::Context;
use jiff::Timestamp;
use qjob_core::job::{FailReason, JobId, JobStatus};
use qjob_db::{
    Finalization, JobRow, finalize_job, get_resources, lock_job, requeue_job, set_log_paths,
};
use qjob_spawn::{Credentials, Output, SpawnSpec, pidfd_open, spawn};
use qjob_supervisor::cgroup::SUPERVISOR_GROUP;
use qjob_supervisor::protocol::{
    CgroupSpec, JobSpec, LOG_FILE, SPEC_FILE, TERM_GRACE_SEC, write_atomic,
};
use tracing::{error, info, warn};

use super::{Engine, PassError};
use crate::jobenv::{FALLBACK_PATH, log_paths, lookup_user};

/// Why a job's supervisor was not started.
enum StartError {
    /// The job itself cannot run: its user does not exist, or its spec cannot be encoded.
    Job(anyhow::Error),
    /// The host failed: database, state directory, job cgroup or supervisor executable.
    Host(anyhow::Error),
    /// The start broke off where a supervisor may already run; reconciliation settles the job.
    Unknown(anyhow::Error),
}

impl Engine {
    /// Records the log paths of `job`, which the database already marks running, and starts
    /// its supervisor. Nothing of a job that does not start is left in the state directory.
    ///
    /// A job that cannot run is recorded as failed (`spawn`), or as cancelled once it is
    /// cancelling. When the host fails, no supervisor exists: the job goes back to the queue
    /// (a cancelling one is recorded as cancelled) and the failure is fatal.
    ///
    /// # Errors
    ///
    /// [`PassError::Fatal`] when the host fails, or when the start breaks off and a supervisor
    /// may run (the job is then left to [`Engine::reconcile`]); [`PassError::Transient`] when
    /// the end of a job that cannot run cannot be recorded.
    pub async fn launch(&mut self, job: &JobRow) -> Result<(), PassError> {
        match self.start(job).await {
            Ok((child, pidfd)) => {
                info!(job = %job.id, pid = child.id(), "started the supervisor");
                self.watch(&job.id, pidfd, Some(child));
                Ok(())
            }
            Err(StartError::Job(error)) => {
                warn!(job = %job.id, "cannot start the job: {error:#}");
                self.end_unstarted(&job.id)
                    .await
                    .with_context(|| format!("recording that job {} could not start", job.id))?;
                self.handle.wake();
                Ok(())
            }
            Err(StartError::Host(error)) => {
                self.unstart(job).await;
                Err(PassError::Fatal(error.context(format!(
                    "cannot start a supervisor for job {}",
                    job.id
                ))))
            }
            Err(StartError::Unknown(error)) => Err(PassError::Fatal(error.context(format!(
                "starting the supervisor of job {} broke off",
                job.id
            )))),
        }
    }

    /// Records a job that cannot run as failed (`spawn`), or as cancelled if it is cancelling.
    async fn end_unstarted(&self, id: &JobId) -> anyhow::Result<()> {
        let mut tx = self.deps.pool.begin().await?;
        let Some(row) = lock_job(&mut tx, id).await? else {
            return Ok(());
        };
        let (status, fail_reason) = if row.status == JobStatus::Cancelling {
            (JobStatus::Cancelled, None)
        } else {
            (JobStatus::Failed, Some(FailReason::Spawn))
        };
        finalize_job(&mut *tx, id, &unstarted(status, fail_reason)).await?;
        tx.commit().await?;
        Ok(())
    }

    /// Returns `job`, marked running by this pass but given no supervisor, to the queue; ends
    /// it as cancelled if it is cancelling. Failures are logged.
    pub(super) async fn unstart(&self, job: &JobRow) {
        let id = &job.id;
        let (stdout, stderr) = (job.log_stdout.as_deref(), job.log_stderr.as_deref());
        let undone = async {
            if requeue_job(&self.deps.pool, id, stdout, stderr).await? {
                return Ok("returned the job to the queue");
            }
            let cancelled = unstarted(JobStatus::Cancelled, None);
            if finalize_job(&self.deps.pool, id, &cancelled).await? {
                return Ok("the job was cancelled before it could start");
            }
            anyhow::Ok("the job is no longer active")
        };
        match undone.await {
            Ok(what) => info!(job = %id, "{what}"),
            Err(error) => error!(
                job = %id,
                "cannot return the job to the queue; the next start records it as lost: {error:#}"
            ),
        }
    }

    async fn start(&self, job: &JobRow) -> Result<(Child, OwnedFd), StartError> {
        let (spec, json) = self.job_spec(job).await?;
        set_log_paths(
            &self.deps.pool,
            &job.id,
            &spec.log_stdout.to_string_lossy(),
            &spec.log_stderr.to_string_lossy(),
        )
        .await
        .context("recording the log paths")
        .map_err(StartError::Host)?;
        let dir = self.job_dir(&job.id);
        let command = self.supervisor_command(&dir).map_err(StartError::Host)?;
        let jobs = self.deps.state_dir.join("jobs");
        tokio::task::spawn_blocking(move || start_supervisor(&jobs, &dir, &json, &command))
            .await
            .map_err(|error| StartError::Unknown(error.into()))?
            .map_err(StartError::Host)
    }

    /// The job's spec and its JSON. Its account and its values are the job's own: their faults
    /// are [`StartError::Job`].
    async fn job_spec(&self, job: &JobRow) -> Result<(JobSpec, Vec<u8>), StartError> {
        let mem_limit_mb = self
            .memory_limited()
            .await
            .map_err(StartError::Host)?
            .then_some(job.req_mem_mb);
        let (user, workdir, (log_stdout, log_stderr)) = {
            let job = job.clone();
            tokio::task::spawn_blocking(move || -> Result<_, StartError> {
                let user = lookup_user(&job.username).map_err(StartError::Job)?;
                Ok((user, workdir(&job), logs(&job)))
            })
            .await
            .map_err(|error| StartError::Host(error.into()))??
        };
        let path = self.deps.env.path_for(&user).await;
        let env = self.deps.env.build(
            daemon_env(),
            &user,
            &path,
            job.id.as_str(),
            job.name.as_deref(),
            &job.assigned_gpus,
        );
        let spec = JobSpec {
            job_id: job.id.to_string(),
            credentials: self.deps.drop_privileges.then(|| Credentials {
                uid: user.uid,
                gid: user.gid,
                groups: user.groups.clone(),
            }),
            script_path: PathBuf::from(&job.script_path),
            workdir,
            env,
            cpus: job.assigned_cpus.clone(),
            mem_limit_mb,
            walltime_sec: job.walltime_sec,
            log_stdout,
            log_stderr,
            cgroup: self.deps.cgroup.as_ref().map(|root| CgroupSpec {
                root: root.path.clone(),
                cpuset: root.controllers.cpuset,
                memory: root.controllers.memory,
            }),
            term_grace_sec: TERM_GRACE_SEC,
        };
        // Here, not when writing: a path resolved at launch may not be UTF-8.
        let json = serde_json::to_vec(&spec)
            .context("encoding the job's spec")
            .map_err(StartError::Job)?;
        Ok((spec, json))
    }

    /// Whether jobs get a memory limit: the controller is there and memory is enforced.
    async fn memory_limited(&self) -> anyhow::Result<bool> {
        if !self
            .deps
            .cgroup
            .as_ref()
            .is_some_and(|root| root.controllers.memory)
        {
            return Ok(false);
        }
        let resources = get_resources(&self.deps.pool)
            .await
            .context("reading the resource settings")?;
        Ok(resources.enforce_mem)
    }

    /// The supervisor's command line, with `PATH` as its only environment variable.
    fn supervisor_command(&self, dir: &Path) -> anyhow::Result<SpawnSpec> {
        let (program, args) = self
            .deps
            .supervisor_cmd
            .split_first()
            .context("the supervisor command is empty")?;
        let mut args = args.to_vec();
        args.push(dir.as_os_str().to_owned());
        let path = std::env::var_os("PATH").unwrap_or_else(|| FALLBACK_PATH.into());
        Ok(SpawnSpec {
            program: program.clone(),
            args,
            env: BTreeMap::from([("PATH".into(), path)]),
            cwd: Some(PathBuf::from("/")),
            cgroup_procs: self
                .deps
                .cgroup
                .as_ref()
                .map(|root| root.path.join(SUPERVISOR_GROUP).join("cgroup.procs")),
            new_session: true,
            cpu_affinity: None,
            credentials: None,
            stdout: Output::Null,
            stderr: Output::File(dir.join(LOG_FILE)),
        })
    }
}

/// The end of a job that never got a supervisor.
fn unstarted(status: JobStatus, fail_reason: Option<FailReason>) -> Finalization {
    Finalization {
        status,
        fail_reason,
        exit_code: None,
        finished_at: Timestamp::now(),
        peak_mem_mb: None,
    }
}

/// The daemon's environment, without the variables that are not UTF-8.
fn daemon_env() -> impl Iterator<Item = (String, String)> {
    std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value.into_string().ok()?)))
}

/// The submitted working directory, or else the directory of the resolved script.
fn workdir(job: &JobRow) -> PathBuf {
    if let Some(dir) = job.workdir.as_deref().filter(|dir| !dir.is_empty()) {
        return dir.into();
    }
    let script = Path::new(&job.script_path);
    let resolved = script.canonicalize();
    let parent = resolved.as_deref().unwrap_or(script).parent();
    parent.map_or_else(
        || PathBuf::from("/"),
        |dir| dir.canonicalize().unwrap_or_else(|_| dir.to_path_buf()),
    )
}

/// The log files named in the row, or else the ones next to the script.
fn logs(job: &JobRow) -> (PathBuf, PathBuf) {
    let (stdout, stderr) = log_paths(Path::new(&job.script_path), job.id.as_str());
    (
        job.log_stdout.as_ref().map_or(stdout, PathBuf::from),
        job.log_stderr.as_ref().map_or(stderr, PathBuf::from),
    )
}

/// Creates the job directory, writes `json` to `spec.json` and starts the supervisor. Blocking.
///
/// Only I/O and process creation can fail here. On failure, a job directory created here is
/// removed again.
fn start_supervisor(
    jobs: &Path,
    dir: &Path,
    json: &[u8],
    command: &SpawnSpec,
) -> anyhow::Result<(Child, OwnedFd)> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(jobs)
        .with_context(|| format!("creating {}", jobs.display()))?;
    DirBuilder::new()
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("creating {}", dir.display()))?;
    let started = write_atomic(dir, SPEC_FILE, json)
        .with_context(|| format!("writing {}", dir.join(SPEC_FILE).display()))
        .and_then(|()| spawn(command).context("starting the supervisor"))
        .and_then(with_pidfd);
    if started.is_err() {
        let _ = fs::remove_dir_all(dir);
    }
    started
}

/// Pairs a just-started supervisor with its pidfd, or kills and reaps it.
fn with_pidfd(mut child: Child) -> anyhow::Result<(Child, OwnedFd)> {
    match pidfd_open(child.id()) {
        Ok(pidfd) => Ok((child, pidfd)),
        Err(error) => {
            // Unreaped, so the PID is still this child's.
            let _ = child.kill();
            let _ = child.wait();
            Err(error).context("opening a pidfd for the supervisor")
        }
    }
}
