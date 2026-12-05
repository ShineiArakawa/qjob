//! `qjob completions` and the candidates that `qjob` offers while completing.
//!
//! The printed script is a small hook: on every Tab it runs `qjob` again with [`VAR`] set, and
//! [`answer`] replies from the command-line definition, asking the daemon for job IDs.

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use clap::CommandFactory;
use clap_complete::engine::CompletionCandidate;
use clap_complete::env::{Bash, CompleteEnv, EnvCompleter, Fish, Zsh};
use qjob_api::job::{JobListQuery, JobResponse, MAX_JOB_LIST_LIMIT};
use qjob_client::{Client, ClientConfig};

use super::status::{JOB_SORT_KEYS, JOB_STATES};
use super::{Failure, Outcome};
use crate::cli::{Cli, CompletionShell};
use crate::env::Env;

/// Variable naming the shell whose completion request this run answers.
///
/// Not clap's generic `COMPLETE`: a job script that happens to export that must not turn `qjob`
/// into a completer.
pub const VAR: &str = "QJOB_COMPLETE";

/// Time allowed for each phase of the daemon request, so a dead daemon does not freeze Tab.
const TIMEOUT: Duration = Duration::from_secs(2);

/// Replies to a completion request and exits, when this run is one; returns otherwise.
pub fn answer() {
    CompleteEnv::with_factory(public).var(VAR).complete();
}

/// Writes the hook script of `shell` to stdout.
pub fn run(shell: CompletionShell) -> Outcome {
    let mut script = Vec::new();
    write(shell, &program(), &mut script).map_err(Failure::msg)?;
    super::print_out(&String::from_utf8(script).map_err(Failure::msg)?)
}

/// Writes the hook script that calls `program` for candidates into `out`.
pub fn write(shell: CompletionShell, program: &str, out: &mut dyn io::Write) -> io::Result<()> {
    let completer: &dyn EnvCompleter = match shell {
        CompletionShell::Bash => &Bash,
        CompletionShell::Zsh => &Zsh,
        CompletionShell::Fish => &Fish,
    };
    completer.write_registration(VAR, "qjob", "qjob", program, out)
}

/// How the hook runs `qjob`: as it was run now, made absolute when it names a directory.
fn program() -> String {
    let arg0 = PathBuf::from(std::env::args_os().next().unwrap_or_else(|| "qjob".into()));
    let path = if arg0.components().count() > 1 {
        std::path::absolute(&arg0).unwrap_or(arg0)
    } else {
        arg0
    };
    path.to_string_lossy().into_owned()
}

/// The command line without its hidden commands.
fn public() -> clap::Command {
    let full = Cli::command();
    let mut command = clap::Command::new("qjob")
        .args(full.get_arguments().cloned())
        .subcommands(full.get_subcommands().filter(|c| !c.is_hide_set()).cloned());
    if full.get_version().is_some() {
        command = command.version(env!("CARGO_PKG_VERSION"));
    }
    if let Some(about) = full.get_about() {
        command = command.about(about.clone());
    }
    command
}

/// The current user's jobs, newest first.
pub fn jobs() -> Vec<CompletionCandidate> {
    job_candidates(None)
}

/// The current user's queued and running jobs, newest first.
pub fn cancellable_jobs() -> Vec<CompletionCandidate> {
    job_candidates(Some("queued,running"))
}

/// The job states that can follow the comma-separated ones already in `current`.
pub fn states(current: &OsStr) -> Vec<CompletionCandidate> {
    let Some(current) = current.to_str() else {
        return Vec::new();
    };
    let (given, partial) = current.rsplit_once(',').unwrap_or(("", current));
    let given: Vec<&str> = given.split(',').map(str::trim).collect();
    let prefix = &current[..current.len() - partial.len()];
    JOB_STATES
        .into_iter()
        .filter(|state| state.starts_with(partial) && !given.contains(state))
        .map(|state| CompletionCandidate::new(format!("{prefix}{state}")))
        .collect()
}

/// The sort keys of `status`.
pub fn sort_keys() -> Vec<CompletionCandidate> {
    JOB_SORT_KEYS.map(CompletionCandidate::new).into()
}

/// Job IDs in `state`, with the name and state as their help; nothing when the daemon cannot
/// be asked.
fn job_candidates(state: Option<&str>) -> Vec<CompletionCandidate> {
    fetch_jobs(state)
        .unwrap_or_default()
        .into_iter()
        .map(|job| {
            let status = job.status.as_str();
            let help = match job.name.as_deref().filter(|n| !n.is_empty()) {
                Some(name) => format!("{name} ({status})"),
                None => status.to_owned(),
            };
            CompletionCandidate::new(job.id).help(Some(help.into()))
        })
        .collect()
}

fn fetch_jobs(state: Option<&str>) -> Option<Vec<JobResponse>> {
    let env = match env_file(std::env::args_os()) {
        Some(path) => Env::load(&path).ok()?,
        None => Env::load_default(Path::new(".env")).0,
    };
    let config = ClientConfig::from_lookup(|name| env.get(name), env.home()).ok()?;
    let client = Client::with_timeout(config, TIMEOUT).ok()?;
    let query = JobListQuery {
        user: env
            .get("USER")
            .map(|u| u.to_string_lossy().into_owned())
            .filter(|u| !u.is_empty()),
        all_users: false,
        state: state.map(str::to_owned),
        since: None,
        sort: "submitted".into(),
        limit: MAX_JOB_LIST_LIMIT,
        offset: 0,
    };
    Some(super::block_on(client.jobs(&query)).ok()?.ok()?.jobs)
}

/// The `--env-file` on the command line being completed: `args` is `qjob -- qjob <words>`.
fn env_file(args: impl IntoIterator<Item = OsString>) -> Option<PathBuf> {
    let mut words = args.into_iter().skip_while(|a| a != "--").skip(1);
    while let Some(word) = words.next() {
        if word == "--env-file" {
            return words.next().map(PathBuf::from);
        }
        if let Some(path) = word.to_str().and_then(|w| w.strip_prefix("--env-file=")) {
            return Some(path.into());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use clap_complete::engine::complete;

    use super::*;

    /// Candidates for the last of `words`, as the hook would show them.
    fn complete_line(words: &[&str]) -> Vec<String> {
        let args: Vec<OsString> = words.iter().map(Into::into).collect();
        complete(&mut public(), args, words.len() - 1, None)
            .unwrap()
            .iter()
            .map(|c| c.get_value().to_string_lossy().into_owned())
            .collect()
    }

    fn values(candidates: &[CompletionCandidate]) -> Vec<String> {
        candidates
            .iter()
            .map(|c| c.get_value().to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn hooks_call_back_into_qjob() {
        for shell in [
            CompletionShell::Bash,
            CompletionShell::Zsh,
            CompletionShell::Fish,
        ] {
            let mut out = Vec::new();
            write(shell, "/opt/bin/qjob", &mut out).unwrap();
            let script = String::from_utf8(out).unwrap();
            assert!(script.contains(VAR), "{shell:?}: {script}");
            assert!(script.contains("/opt/bin/qjob"), "{shell:?}: {script}");
        }
    }

    #[test]
    fn commands_complete_without_internal() {
        let commands = complete_line(&["qjob", ""]);
        for name in ["submit", "status", "cancel", "log", "completions", "admin"] {
            assert!(commands.contains(&name.to_owned()), "{commands:?}");
        }
        assert_eq!(complete_line(&["qjob", "int"]), Vec::<String>::new());
        assert_eq!(complete_line(&["qjob", "admin", "unin"]), ["uninstall"]);
    }

    #[test]
    fn submit_completes_paths() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("train.sh"), "").unwrap();
        let args: Vec<OsString> = ["qjob", "submit", "tr"].map(Into::into).into();
        let found = complete(&mut public(), args, 2, Some(dir.path())).unwrap();
        assert_eq!(values(&found), ["train.sh"]);
    }

    #[test]
    fn states_follow_the_given_ones() {
        assert_eq!(values(&states("r".as_ref())), ["running"]);
        assert_eq!(
            values(&states("queued,c".as_ref())),
            ["queued,cancelling", "queued,cancelled"]
        );
        assert!(!values(&states("done,".as_ref())).contains(&"done,done".to_owned()));
        assert_eq!(
            complete_line(&["qjob", "status", "--state", "fa"]),
            ["failed"]
        );
        assert_eq!(
            complete_line(&["qjob", "admin", "list-jobs", "--status", "queued,ru"]),
            ["queued,running"]
        );
    }

    #[test]
    fn sort_keys_complete() {
        assert_eq!(
            complete_line(&["qjob", "status", "--sort", "st"]),
            ["started"]
        );
    }

    #[test]
    fn env_file_is_read_from_the_words() {
        let parse = |words: &[&str]| env_file(words.iter().map(OsString::from));
        assert_eq!(
            parse(&["qjob", "--", "qjob", "--env-file", "a.env", "status", ""]),
            Some("a.env".into())
        );
        assert_eq!(
            parse(&["qjob", "--", "qjob", "log", "--env-file=b.env", ""]),
            Some("b.env".into())
        );
        assert_eq!(parse(&["qjob", "--", "qjob", "status", ""]), None);
        assert_eq!(parse(&["/x/--env-file", "--", "qjob", "status"]), None);
    }
}
