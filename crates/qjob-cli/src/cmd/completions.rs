//! `qjob completions`.

use std::io;

use clap::CommandFactory;

use super::{Failure, Outcome};
use crate::cli::{Cli, CompletionShell};

/// Writes the completion script of `shell` to stdout; hidden commands are left out.
pub fn run(shell: CompletionShell) -> Outcome {
    let mut script = Vec::new();
    write(shell, &mut script);
    super::print_out(&String::from_utf8(script).map_err(Failure::msg)?)
}

/// Generates the script for the whole command line into `out`.
pub fn write(shell: CompletionShell, out: &mut dyn io::Write) {
    clap_complete::generate(
        clap_complete::Shell::from(shell),
        &mut public(),
        "qjob",
        out,
    );
}

/// The command line without its hidden commands, which some generators would list.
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scripts_know_the_commands_and_hide_internal() {
        for shell in [
            CompletionShell::Bash,
            CompletionShell::Zsh,
            CompletionShell::Fish,
        ] {
            let mut out = Vec::new();
            write(shell, &mut out);
            let script = String::from_utf8(out).unwrap();
            assert!(!script.is_empty(), "{shell:?}");
            assert!(script.contains("submit"), "{shell:?}");
            assert!(script.contains("env-file"), "{shell:?}");
            assert!(script.contains("uninstall"), "{shell:?}");
            assert!(script.contains("version"), "{shell:?}");
            assert!(!script.contains("internal"), "{shell:?}");
        }
    }
}
