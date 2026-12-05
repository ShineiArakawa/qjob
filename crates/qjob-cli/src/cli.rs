//! Command-line syntax.
//!
//! Help texts are explicit attributes: clap would strip the final period of a doc comment.

use std::path::PathBuf;
use std::time::Duration;

use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum, ValueHint};
use clap_complete::engine::{ArgValueCandidates, ArgValueCompleter};

use crate::cmd::completions;

/// Jobs listed by `status` when `--limit` is not given.
pub const DEFAULT_STATUS_LIMIT: i64 = 20;
/// Largest `--limit` accepted by `status`.
pub const MAX_STATUS_LIMIT: i64 = 1000;

/// A lightweight job scheduler designed for single-node lab-scale GPU servers.
#[derive(Debug, Parser)]
#[command(
    name = "qjob",
    version,
    styles = crate::style::STYLES,
    arg_required_else_help = true,
    about = "A lightweight job scheduler designed for single-node lab-scale GPU servers."
)]
pub struct Cli {
    /// Environment file; settings it gives never override the process environment.
    #[arg(
        long,
        global = true,
        help = "Path to .env file (loaded if it exists) [default: .env]."
    )]
    pub env_file: Option<PathBuf>,
    /// The command to run.
    #[command(subcommand)]
    pub command: Command,
}

/// Top-level commands.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Submit a shell script to the job queue.
    #[command(
        about = "Submit a shell script to the job queue.",
        long_about = "Submit a shell script to the job queue.\n\n\
                      The script may contain #QJOB directives in its leading comment block.\n\
                      Options given on the command line override the corresponding directives."
    )]
    Submit(SubmitArgs),
    /// Show job status.
    #[command(
        about = "Show job status.",
        long_about = "Show job status.\n\nWithout arguments, lists jobs submitted by the current user."
    )]
    Status(StatusArgs),
    /// Cancel one or more queued or running jobs.
    #[command(about = "Cancel one or more queued or running jobs.")]
    Cancel(CancelArgs),
    /// Print the stdout (or stderr) log of a job.
    #[command(about = "Print the stdout (or stderr) log of a job.")]
    Log(LogArgs),
    /// Show current resource availability.
    #[command(about = "Show current resource availability.")]
    Resources,
    /// Reservations of GPUs, CPUs and memory.
    #[command(
        subcommand,
        about = "Reserve GPUs, CPUs and memory for some users until a deadline.",
        long_about = "Reserve GPUs, CPUs and memory for some users until a deadline.\n\n\
                      The jobs of the members run in the reservation and those of other users \
                      stay out. A reservation is pending until the jobs of others that hold its \
                      GPUs or CPUs end. Commands that take a NAME act, without it, on the \
                      reservation you are a member of."
    )]
    Reservation(ReservationCommand),
    /// Open the live TUI dashboard.
    #[command(about = "Open the live TUI dashboard showing job status and resource usage.")]
    Dash(DashArgs),
    /// Print a shell completion script.
    #[command(
        about = "Print a shell completion script.",
        long_about = "Print a shell completion script.\n\n\
                      The script asks qjob for candidates on every Tab, so it also completes \
                      the IDs of your jobs. Load it when the shell starts, so that it always \
                      matches the installed qjob:\n\n  \
                      bash: eval \"$(qjob completions bash)\"   in ~/.bashrc\n  \
                      zsh:  eval \"$(qjob completions zsh)\"    in ~/.zshrc\n  \
                      fish: qjob completions fish | source    in ~/.config/fish/config.fish"
    )]
    Completions {
        /// Shell to generate the script for.
        #[arg(help = "Shell to generate the script for.")]
        shell: CompletionShell,
    },
    /// Administrative commands.
    #[command(subcommand, about = "Administrative commands.")]
    Admin(AdminCommand),
    /// Commands that qjob runs itself.
    #[command(subcommand, hide = true)]
    Internal(InternalCommand),
}

/// Shells that `qjob completions` supports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum CompletionShell {
    /// Bash.
    Bash,
    /// Zsh.
    Zsh,
    /// Fish.
    Fish,
}

/// Arguments of `qjob submit`.
#[derive(Debug, Args)]
pub struct SubmitArgs {
    /// Script to submit.
    #[arg(
        value_name = "SCRIPT",
        value_hint = ValueHint::FilePath,
        help = "Path to the shell script to submit."
    )]
    pub script: String,
    /// `--name` override.
    #[arg(long, allow_hyphen_values = true, help = "Job name.")]
    pub name: Option<String>,
    /// `--cpus` override.
    #[arg(long, allow_hyphen_values = true, help = "Number of CPU cores.")]
    pub cpus: Option<String>,
    /// `--gpus` override.
    #[arg(long, allow_hyphen_values = true, help = "Number of GPUs.")]
    pub gpus: Option<String>,
    /// `--mem` override.
    #[arg(long, allow_hyphen_values = true, help = "Memory, e.g. 16G or 512M.")]
    pub mem: Option<String>,
    /// `--walltime` override.
    #[arg(
        long,
        allow_hyphen_values = true,
        help = "Walltime as HH:MM:SS or MM:SS."
    )]
    pub walltime: Option<String>,
    /// `--priority` override.
    #[arg(
        long,
        allow_hyphen_values = true,
        help = "low, normal, high, or 0\u{2013}100."
    )]
    pub priority: Option<String>,
    /// `--env` override.
    #[arg(
        long,
        allow_hyphen_values = true,
        help = "Comma-separated environment variable names."
    )]
    pub env: Option<String>,
}

/// Arguments of `qjob status`.
#[derive(Debug, Args)]
pub struct StatusArgs {
    /// Job to inspect.
    #[arg(
        value_name = "JOB_ID",
        add = ArgValueCandidates::new(completions::jobs),
        help = "Job ID to inspect. Omit to list all jobs."
    )]
    pub job_id: Option<String>,
    /// Only this user's jobs.
    #[arg(short, long, allow_hyphen_values = true, help = "Filter by username.")]
    pub user: Option<String>,
    /// No limit on the number of jobs.
    #[arg(
        short = 'a',
        long = "all",
        help = "Show all matching jobs instead of the latest 20."
    )]
    pub show_all: bool,
    /// Jobs of every user.
    #[arg(long, help = "Show jobs from all users instead of the current user.")]
    pub all_users: bool,
    /// Number of jobs to show.
    #[arg(
        short = 'n',
        long,
        allow_negative_numbers = true,
        help = "Show the latest N matching jobs. Defaults to 20."
    )]
    pub limit: Option<i64>,
    /// Comma-separated states.
    #[arg(
        short = 's',
        long = "state",
        allow_hyphen_values = true,
        value_name = "STATE_FILTER",
        add = ArgValueCompleter::new(completions::states),
        help = "Filter by state. Comma-separated values are accepted."
    )]
    pub state_filter: Option<String>,
    /// Lower bound of the submission time.
    #[arg(
        long = "since",
        allow_hyphen_values = true,
        value_name = "SINCE_FILTER",
        help = "Show jobs submitted since a duration or ISO date/time, e.g. 24h or 2026-05-01."
    )]
    pub since_filter: Option<String>,
    /// Sort key.
    #[arg(
        long = "sort",
        allow_hyphen_values = true,
        value_name = "SORT_KEY",
        default_value = "submitted",
        add = ArgValueCandidates::new(completions::sort_keys),
        help = "Sort by submitted, started, finished, priority, or user."
    )]
    pub sort_key: String,
}

/// Arguments of `qjob cancel`.
#[derive(Debug, Args)]
pub struct CancelArgs {
    /// Jobs to cancel.
    #[arg(
        value_name = "JOB_IDS",
        add = ArgValueCandidates::new(completions::cancellable_jobs),
        help = "IDs of the jobs to cancel."
    )]
    pub job_ids: Vec<String>,
    /// Cancel every queued and running job of the current user.
    #[arg(
        short = 'a',
        long = "all",
        help = "Cancel all your queued and running jobs."
    )]
    pub all_jobs: bool,
}

/// Arguments of `qjob log`.
#[derive(Debug, Args)]
pub struct LogArgs {
    /// Job whose log to print.
    #[arg(
        value_name = "JOB_ID",
        add = ArgValueCandidates::new(completions::jobs),
        help = "ID of the job whose log to display."
    )]
    pub job_id: String,
    /// Print stderr instead of stdout.
    #[arg(short = 'e', long, help = "Show stderr instead of stdout.")]
    pub stderr: bool,
}

/// `qjob reservation` commands.
#[derive(Debug, Subcommand)]
pub enum ReservationCommand {
    /// Create a reservation.
    #[command(
        about = "Create a reservation.",
        long_about = "Create a reservation.\n\n\
                      Name the GPUs with --gpu-ids or let qjob pick them with --gpus, and give \
                      exactly one of --until, --for and --forever. The CPUs and the memory \
                      default to the GPUs' share of the node."
    )]
    Create(ReservationCreateArgs),
    /// List every reservation.
    #[command(about = "List all reservations and what the pending ones wait for.")]
    List,
    /// Show one reservation.
    #[command(about = "Show one reservation in detail.")]
    Show {
        /// Reservation to show.
        #[arg(
            value_name = "NAME",
            help = "Reservation to show [default: the one you are a member of]."
        )]
        name: Option<String>,
    },
    /// Change a reservation.
    #[command(about = "Change the GPUs, CPUs, memory, end or members of a reservation.")]
    Update(ReservationUpdateArgs),
    /// Leave one's reservation.
    #[command(about = "Leave the reservation you are a member of.")]
    Leave {
        /// Skip the confirmation.
        #[arg(short, long, help = "Do not ask for confirmation.")]
        yes: bool,
    },
    /// Release a reservation.
    #[command(about = "Release a reservation; its running jobs keep running.")]
    Release {
        /// Reservation to release.
        #[arg(
            value_name = "NAME",
            help = "Reservation to release [default: the one you are a member of]."
        )]
        name: Option<String>,
        /// Skip the confirmation.
        #[arg(short, long, help = "Do not ask for confirmation.")]
        yes: bool,
    },
}

/// When a reservation ends; at most one of the three.
#[derive(Debug, Args)]
pub struct DeadlineArgs {
    /// Fixed end.
    #[arg(
        long,
        value_name = "TIME",
        allow_hyphen_values = true,
        help = "End at this date or date-time, e.g. 2026-12-12T18:00; local time unless it has an offset."
    )]
    pub until: Option<String>,
    /// Length.
    #[arg(
        long = "for",
        value_name = "DURATION",
        allow_hyphen_values = true,
        help = "Last this long from activation, or from now when already active, e.g. 3d or 1d12h."
    )]
    pub for_duration: Option<String>,
    /// No end.
    #[arg(long, help = "Never end (admins only).")]
    pub forever: bool,
}

/// Arguments of `qjob reservation create`.
#[derive(Debug, Args)]
#[command(
    group(ArgGroup::new("gpu_choice").required(true).args(["gpu_ids", "gpus"])),
    group(ArgGroup::new("deadline").required(true).args(["until", "for_duration", "forever"]))
)]
pub struct ReservationCreateArgs {
    /// Exact GPU IDs.
    #[arg(
        long,
        value_name = "IDS",
        allow_hyphen_values = true,
        help = "Comma-separated GPU IDs to reserve, e.g. 2,3."
    )]
    pub gpu_ids: Option<String>,
    /// Number of GPUs to pick.
    #[arg(
        long,
        value_name = "N",
        help = "Number of GPUs; qjob picks consecutive IDs that are free soonest."
    )]
    pub gpus: Option<u32>,
    /// CPU cores.
    #[arg(
        long,
        value_name = "N",
        help = "Number of CPU cores [default: the GPUs' share]."
    )]
    pub cpus: Option<u32>,
    /// Memory.
    #[arg(
        long,
        value_name = "SIZE",
        allow_hyphen_values = true,
        help = "Memory, e.g. 250G; a bare number is megabytes [default: the GPUs' share]."
    )]
    pub mem: Option<String>,
    /// The end.
    #[command(flatten)]
    pub deadline: DeadlineArgs,
    /// Name.
    #[arg(
        long,
        help = "Name of the reservation [default: the owner's username]."
    )]
    pub name: Option<String>,
    /// Owner.
    #[arg(
        long,
        value_name = "USER",
        help = "Owner of the reservation (admins only) [default: you]."
    )]
    pub owner: Option<String>,
    /// Members besides the owner.
    #[arg(
        long = "member",
        value_name = "USER",
        help = "A user who may run jobs in it besides the owner; repeat for more."
    )]
    pub members: Vec<String>,
}

/// Arguments of `qjob reservation update`.
#[derive(Debug, Args)]
#[command(group(ArgGroup::new("deadline").args(["until", "for_duration", "forever"])))]
pub struct ReservationUpdateArgs {
    /// Reservation to change.
    #[arg(
        value_name = "NAME",
        help = "Reservation to change [default: the one you are a member of]."
    )]
    pub name: Option<String>,
    /// New GPU IDs.
    #[arg(
        long,
        value_name = "IDS",
        allow_hyphen_values = true,
        help = "New comma-separated GPU IDs; --cpus and --mem left out are reset to the new GPUs' share."
    )]
    pub gpu_ids: Option<String>,
    /// New CPU core count.
    #[arg(long, value_name = "N", help = "New number of CPU cores.")]
    pub cpus: Option<u32>,
    /// New memory.
    #[arg(
        long,
        value_name = "SIZE",
        allow_hyphen_values = true,
        help = "New memory, e.g. 250G; a bare number is megabytes."
    )]
    pub mem: Option<String>,
    /// New end.
    #[command(flatten)]
    pub deadline: DeadlineArgs,
    /// Users to add.
    #[arg(
        long = "add-member",
        value_name = "USER",
        help = "Add a member; repeat for more."
    )]
    pub add_members: Vec<String>,
    /// Users to remove.
    #[arg(
        long = "remove-member",
        value_name = "USER",
        help = "Remove a member; repeat for more."
    )]
    pub remove_members: Vec<String>,
}

/// Arguments of `qjob dash`.
#[derive(Debug, Args)]
pub struct DashArgs {
    /// Seconds between refreshes.
    #[arg(
        short,
        long,
        default_value_t = 2.0,
        help = "Seconds between screen refreshes."
    )]
    pub refresh: f64,
}

/// Administrative commands.
#[derive(Debug, Subcommand)]
pub enum AdminCommand {
    /// Apply the database migrations.
    #[command(
        about = "Apply the database migrations.",
        long_about = "Apply the database migrations.\n\n\
                      Shows the database and the pending migrations, asks for confirmation \
                      and applies them while holding the scheduler lock, so it refuses to run \
                      while a scheduler is up. With --check nothing is changed and no lock is taken."
    )]
    Migrate(MigrateArgs),
    /// Create an API token directly in the database.
    #[command(
        name = "create-token",
        about = "Create an API token directly in the database (no HTTP required).",
        long_about = "Create an API token directly in the database (no HTTP required).\n\n\
                      Use this command to bootstrap the admin token before the server is running, \
                      or when the API server is unavailable. The token is saved to the target \
                      user's ~/.config/qjob/token (or to QJOB_TOKEN_PATH when set) and also \
                      printed to stdout. Root is needed only to create a token for another \
                      user; QJOB_TOKEN_PATH applies only to your own."
    )]
    CreateToken {
        /// OS user to create a token for.
        #[arg(value_name = "USERNAME", help = "OS username to create a token for.")]
        username: String,
    },
    /// Create an API token via the API server.
    #[command(
        name = "init-token",
        about = "Create an API token via the API server (admin privileges required).",
        long_about = "Create an API token via the API server (admin privileges required).\n\n\
                      When --username is omitted the token is for the current OS user and is \
                      saved to the token file (~/.config/qjob/token) automatically. When \
                      --username names another user the token is printed \u{2014} distribute it \
                      to that user manually."
    )]
    InitToken {
        /// OS user to create a token for.
        #[arg(
            short,
            long,
            help = "OS username to create a token for (default: current user)."
        )]
        username: Option<String>,
    },
    /// Update the resource limits.
    #[command(
        name = "set-resources",
        about = "Update the available resource limits."
    )]
    SetResources(SetResourcesArgs),
    /// List the jobs of all users.
    #[command(
        name = "list-jobs",
        about = "List all jobs from all users (admin view)."
    )]
    ListJobs {
        /// Only jobs in this state.
        #[arg(
            short = 's',
            long = "status",
            allow_hyphen_values = true,
            add = ArgValueCompleter::new(completions::states),
            help = "Filter by status."
        )]
        status: Option<String>,
    },
    /// Run the qjob daemon: API server and scheduler.
    #[command(
        about = "Run the qjob daemon (API server and scheduler).",
        long_about = "Run the qjob daemon (API server and scheduler).\n\n\
                      Only one daemon may run per database. Stop it with SIGTERM or Ctrl+C; \
                      running jobs are not touched."
    )]
    Daemon(DaemonArgs),
    /// Install the systemd units.
    #[command(
        about = "Install the systemd units of the qjob daemon (root).",
        long_about = "Install the systemd units of the qjob daemon (root).\n\n\
                      Writes qjob.service and qjob-jobs.service, makes systemd-logind keep the \
                      files of users who log out (RemoveIPC=no, unless --no-logind-config), \
                      reloads systemd and enables qjob.service. A given --env-file is written into the unit. Run `qjob admin up` to start it. \
                      Refuses to run while the units of the Python version exist."
    )]
    Install(InstallArgs),
    /// Remove the systemd units.
    #[command(about = "Stop and remove the systemd units, new and old (root).")]
    Uninstall {
        /// Skip the confirmation.
        #[arg(short, long, help = "Do not ask for confirmation.")]
        yes: bool,
    },
    /// Start the daemon.
    #[command(about = "Start the qjob daemon via systemd (root).")]
    Up,
    /// Stop the daemon.
    #[command(
        about = "Stop the qjob daemon via systemd (root); running jobs keep running.",
        long_about = "Stop the qjob daemon via systemd (root); running jobs keep running.\n\n\
                      Waiting jobs stay queued until the next start."
    )]
    Down {
        /// Also stop the jobs unit.
        #[arg(
            long,
            help = "Also stop the jobs unit, which terminates ALL running jobs."
        )]
        kill_jobs: bool,
    },
}

/// Arguments of `qjob admin install`; they become the options of `admin daemon` in the unit.
///
/// The `--env-file` of the unit is the global one, when given.
#[derive(Debug, Args)]
pub struct InstallArgs {
    /// Listen address.
    #[arg(
        short = 'H',
        long,
        default_value = "127.0.0.1",
        help = "Network interface the daemon binds."
    )]
    pub host: String,
    /// Listen port.
    #[arg(
        short,
        long,
        default_value_t = 8000,
        help = "TCP port the daemon listens on."
    )]
    pub port: u16,
    /// Log level.
    #[arg(
        long,
        default_value = "info",
        value_parser = clap::builder::PossibleValuesParser::new(LOG_LEVELS),
        help = "Log level of the daemon: debug/info/warning/error."
    )]
    pub log_level: String,
    /// Seconds between scheduling passes.
    #[arg(
        long,
        default_value_t = 30.0,
        allow_negative_numbers = true,
        value_parser = parse_poll_interval,
        help = "Seconds between scheduling passes."
    )]
    pub poll_interval: f64,
    /// Most jobs running at once.
    #[arg(
        long,
        default_value_t = 64,
        value_parser = parse_max_workers,
        help = "Maximum number of concurrently running jobs."
    )]
    pub max_workers: usize,
    /// TLS certificate.
    #[arg(
        long,
        value_name = "FILE",
        requires = "tls_key",
        help = "PEM certificate chain; serves HTTPS together with --tls-key."
    )]
    pub tls_cert: Option<PathBuf>,
    /// TLS private key.
    #[arg(
        long,
        value_name = "FILE",
        requires = "tls_cert",
        help = "PEM private key for --tls-cert."
    )]
    pub tls_key: Option<PathBuf>,
    /// Leave logind alone.
    #[arg(
        long,
        help = "Do not write the systemd-logind drop-in (RemoveIPC=no) or reload logind."
    )]
    pub no_logind_config: bool,
}

/// Arguments of `qjob admin migrate`.
#[derive(Debug, Args)]
pub struct MigrateArgs {
    /// Report only.
    #[arg(
        long,
        help = "Only report the connection, the privilege and the pending migrations."
    )]
    pub check: bool,
    /// Skip the confirmation.
    #[arg(short, long, help = "Apply without asking for confirmation.")]
    pub yes: bool,
}

/// A switch given as `on` or `off`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum OnOff {
    /// Enabled.
    On,
    /// Disabled.
    Off,
}

/// Arguments of `qjob admin set-resources`.
#[derive(Debug, Args)]
pub struct SetResourcesArgs {
    /// Total CPU cores.
    #[arg(long, help = "Total number of CPU cores.")]
    pub cpus: Option<u32>,
    /// Total GPUs.
    #[arg(long, help = "Total number of GPU devices.")]
    pub gpus: Option<u32>,
    /// Managed GPU IDs.
    #[arg(
        long,
        allow_hyphen_values = true,
        help = "Comma-separated managed GPU device IDs, e.g. 0,2,5."
    )]
    pub gpu_ids: Option<String>,
    /// Total memory.
    #[arg(
        long,
        allow_hyphen_values = true,
        help = "Total memory (e.g. 64G, 512M, 65536)."
    )]
    pub mem: Option<String>,
    /// Walltime ceiling.
    #[arg(
        long,
        allow_hyphen_values = true,
        help = "Maximum allowed walltime per job (HH:MM:SS or MM:SS)."
    )]
    pub max_walltime: Option<String>,
    /// Memory enforcement switch.
    #[arg(
        long,
        value_enum,
        value_name = "on|off",
        help = "Enforce the memory limit of jobs (on) or not (off)."
    )]
    pub enforce_mem: Option<OnOff>,
    /// Who may create reservations.
    #[arg(
        long,
        value_enum,
        value_name = "admin|self",
        help = "Who may create reservations: admins only (admin) or every user for themselves (self)."
    )]
    pub reservation_mode: Option<ReservationModeArg>,
    /// GPU limit of a reservation.
    #[arg(
        long,
        value_name = "N|none",
        allow_hyphen_values = true,
        help = "Most GPUs the reservation of a non-admin may hold; none removes the limit."
    )]
    pub reservation_max_gpus: Option<String>,
    /// Length limit of a reservation.
    #[arg(
        long,
        value_name = "DURATION|none",
        allow_hyphen_values = true,
        help = "Longest reservation a non-admin may make, e.g. 7d; none removes the limit."
    )]
    pub reservation_max_time: Option<String>,
}

/// Who may create reservations, as `--reservation-mode` takes it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum ReservationModeArg {
    /// Administrators only.
    Admin,
    /// Every user, for a reservation they own.
    #[value(name = "self")]
    SelfService,
}

/// Log levels of the daemon, as Python's server accepted them.
const LOG_LEVELS: [&str; 4] = ["debug", "info", "warning", "error"];

/// Arguments of `qjob admin daemon`; options left out fall back to the environment, then to defaults.
#[derive(Debug, Args)]
pub struct DaemonArgs {
    /// Listen address.
    #[arg(
        short = 'H',
        long,
        default_value = "127.0.0.1",
        help = "Network interface to bind."
    )]
    pub host: String,
    /// Listen port.
    #[arg(short, long, default_value_t = 8000, help = "TCP port to listen on.")]
    pub port: u16,
    /// Log level.
    #[arg(
        long,
        default_value = "info",
        value_parser = clap::builder::PossibleValuesParser::new(LOG_LEVELS),
        help = "Log level: debug/info/warning/error."
    )]
    pub log_level: String,
    /// Seconds between scheduling passes.
    #[arg(
        long,
        default_value_t = 30.0,
        allow_negative_numbers = true,
        value_parser = parse_poll_interval,
        help = "Seconds between scheduling passes."
    )]
    pub poll_interval: f64,
    /// Most jobs running at once.
    #[arg(
        long,
        default_value_t = 64,
        value_parser = parse_max_workers,
        help = "Maximum number of concurrently running jobs."
    )]
    pub max_workers: usize,
    /// Directory of the per-job state.
    #[arg(
        long,
        value_name = "DIR",
        help = "Directory for the job state [env: QJOB_STATE_DIR; default: /var/lib/qjob for root, else $XDG_STATE_HOME/qjob]."
    )]
    pub state_dir: Option<PathBuf>,
    /// Delegated cgroup for jobs.
    #[arg(
        long,
        value_name = "DIR",
        help = "Delegated cgroup v2 directory in which jobs run [env: QJOB_JOB_CGROUP]."
    )]
    pub job_cgroup: Option<PathBuf>,
    /// TLS certificate.
    #[arg(
        long,
        value_name = "FILE",
        help = "PEM certificate chain; serves HTTPS together with --tls-key [env: QJOB_TLS_CERT]."
    )]
    pub tls_cert: Option<PathBuf>,
    /// TLS private key.
    #[arg(
        long,
        value_name = "FILE",
        help = "PEM private key for --tls-cert [env: QJOB_TLS_KEY]."
    )]
    pub tls_key: Option<PathBuf>,
}

/// Accepts a number of seconds that makes a non-zero duration.
fn parse_poll_interval(text: &str) -> Result<f64, String> {
    match text.trim().parse::<f64>() {
        Ok(seconds)
            if Duration::try_from_secs_f64(seconds).is_ok_and(|interval| !interval.is_zero()) =>
        {
            Ok(seconds)
        }
        Ok(_) => Err("must be a positive duration".into()),
        Err(_) => Err("not a number of seconds".into()),
    }
}

/// Accepts a whole number of workers, at least one.
fn parse_max_workers(text: &str) -> Result<usize, String> {
    match text.trim().parse::<usize>() {
        Ok(0) => Err("must be at least 1".into()),
        Ok(workers) => Ok(workers),
        Err(_) => Err("not a whole number".into()),
    }
}

/// Commands that qjob runs itself.
#[derive(Debug, Subcommand)]
pub enum InternalCommand {
    /// Run one job and record its result in the job directory.
    Supervise {
        /// The job's state directory, holding `spec.json`.
        job_dir: PathBuf,
    },
    /// Keep the jobs unit alive.
    Hold,
    /// Print what a submission's files look like to the user running this.
    Inspect {
        /// The script to read.
        #[arg(long)]
        script: PathBuf,
        /// The working directory to resolve.
        #[arg(long)]
        workdir: Option<PathBuf>,
    },
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn internal_is_hidden() {
        let internal = Cli::command()
            .find_subcommand("internal")
            .expect("internal exists")
            .is_hide_set();
        assert!(internal);
    }
}
