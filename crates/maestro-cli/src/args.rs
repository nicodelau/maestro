use std::path::PathBuf;

use clap::{Parser, Subcommand};
use maestro_core::{ErrorCode, JobId, MaestroError, Profile, ProjectId, Result};

fn parse_profile(raw: &str) -> std::result::Result<Profile, String> {
    raw.parse::<Profile>().map_err(|err| err.to_string())
}

fn parse_project_id(raw: &str) -> std::result::Result<ProjectId, String> {
    raw.parse::<ProjectId>().map_err(|err| err.to_string())
}

fn parse_job_id(raw: &str) -> std::result::Result<JobId, String> {
    raw.parse::<JobId>().map_err(|err| err.to_string())
}

/// Resolves the active profile from `--profile` or `MAESTRO_PROFILE`, failing with a clear
/// Spanish error when neither is set or when `MAESTRO_PROFILE` is invalid.
pub fn resolve_profile_from(flag: Option<Profile>, env_profile: Option<&str>) -> Result<Profile> {
    if let Some(p) = flag {
        return Ok(p);
    }
    if let Some(raw) = env_profile.map(str::trim).filter(|s| !s.is_empty()) {
        return raw.parse::<Profile>().map_err(|_| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("MAESTRO_PROFILE inválido '{raw}': debe ser 'work' o 'personal'"),
            )
        });
    }
    Err(MaestroError::new(
        ErrorCode::ConfigInvalid,
        "falta --profile work|personal (o MAESTRO_PROFILE)",
    ))
}

#[derive(Debug, Parser)]
#[command(
    name = "maestro",
    version,
    about = "Headless agent orchestrator with strict work/personal profile isolation"
)]
pub struct Cli {
    /// Active profile (`work` or `personal`). Falls back to `MAESTRO_PROFILE`.
    #[arg(long, global = true, value_parser = parse_profile)]
    pub profile: Option<Profile>,

    /// Path to the Maestro repository root (overrides `MAESTRO_HOME`).
    #[arg(long, value_name = "PATH")]
    pub repo: Option<PathBuf>,

    /// Focus this project tab when launching the TUI.
    #[arg(long, value_parser = parse_project_id)]
    pub project: Option<ProjectId>,

    /// Launch the TUI with deterministic demo data without spawning external CLIs.
    #[arg(long)]
    pub demo: bool,

    #[command(subcommand)]
    pub command: Option<Command>,
}

impl Cli {
    /// Resolves the active profile from `--profile` or the `MAESTRO_PROFILE` environment variable.
    pub fn resolve_profile(&self) -> Result<Profile> {
        let env_val = std::env::var("MAESTRO_PROFILE").ok();
        resolve_profile_from(self.profile, env_val.as_deref())
    }
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Parse and validate a workflow YAML against schema, profile, and allowlist.
    Validate {
        /// Path to the workflow YAML file.
        workflow: PathBuf,

        /// Emit validation report as JSON.
        #[arg(long)]
        json: bool,
    },

    /// Manage projects registered for the active profile.
    Project {
        #[command(subcommand)]
        action: ProjectCommand,
    },

    /// Execute a validated workflow in the foreground.
    Run {
        /// Workflow name (resolved in profile workflow_dirs) or path to YAML.
        workflow: String,

        /// Target project id (defaults to the project matching the git root of cwd).
        #[arg(long, value_parser = parse_project_id)]
        project: Option<ProjectId>,

        /// Optional Jira ticket key (`^[A-Z][A-Z0-9]+-[0-9]+$`).
        #[arg(long, value_name = "KEY")]
        ticket: Option<String>,

        /// Comma-separated subset of project repo names to include in the job.
        #[arg(long, value_name = "REPO[,REPO...]")]
        repos: Option<String>,

        /// Read workflow input `request` from a file without logging it in argv or events.
        #[arg(long, value_name = "PATH")]
        request_file: Option<PathBuf>,

        /// Workflow inputs as `key=value` pairs (never pass secrets as inputs).
        #[arg(value_name = "KEY=VALUE")]
        inputs: Vec<String>,
    },

    /// Approve a pending approval request for the active profile.
    Approve {
        /// Approval identifier (`<job>.<step>.<n>`).
        approval_id: String,
    },

    /// Reject a pending approval request for the active profile.
    Reject {
        /// Approval identifier (`<job>.<step>.<n>`).
        approval_id: String,
    },

    /// Request cancellation of a live job in the active profile.
    Cancel {
        /// Job identifier to cancel.
        #[arg(value_parser = parse_job_id)]
        job_id: JobId,
    },

    /// List recent jobs and pending approvals for the active profile.
    Jobs {
        /// Filter jobs and pending approvals to a single project.
        #[arg(long, value_parser = parse_project_id)]
        project: Option<ProjectId>,

        /// Filter jobs by Jira ticket key.
        #[arg(long, value_name = "KEY")]
        ticket: Option<String>,

        /// Maximum number of recent jobs to display.
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },

    /// Manage and test ntfy notifications for the active profile.
    Notify {
        #[command(subcommand)]
        action: NotifyCommand,
    },

    /// Query Jira tickets and configure Jira credentials (work profile only).
    Jira {
        #[command(subcommand)]
        action: JiraCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProjectCommand {
    /// List projects configured under the active profile.
    List,

    /// Register a new project in ~/.config/maestro/<profile>/projects/<id>.yaml.
    New {
        /// Project identifier (`^[a-z0-9][a-z0-9-]{0,62}$`).
        #[arg(value_parser = parse_project_id)]
        id: ProjectId,

        /// Repository path (must match profile allowlist.repos).
        #[arg(long)]
        repo: String,

        /// Optional display name (defaults to `<id>`).
        #[arg(long)]
        name: Option<String>,

        /// Optional check command (space-separated argv, validated against profile allowlist).
        #[arg(long)]
        check: Option<String>,
    },

    /// Register a new project using either legacy positional `<path>` or repeatable `--repo [name=]path`.
    Add {
        /// Project identifier (`^[a-z0-9][a-z0-9-]{0,62}$`).
        #[arg(value_parser = parse_project_id)]
        id: ProjectId,

        /// Legacy positional repository path (mutually exclusive with `--repo`).
        path: Option<String>,

        /// Repeatable repository entry: `--repo name=path` or `--repo path`.
        #[arg(long = "repo", value_name = "[NAME=]PATH")]
        repos: Vec<String>,

        /// Name of the primary repo (defaults to the first repo).
        #[arg(long, value_name = "NAME")]
        primary: Option<String>,

        /// Optional display name (defaults to `<id>`).
        #[arg(long)]
        name: Option<String>,

        /// Optional check command (space-separated argv, validated against profile allowlist).
        #[arg(long)]
        check: Option<String>,
    },

    /// Manage repositories of an existing project (`add`, `rm`, `list`).
    Repo {
        #[command(subcommand)]
        action: ProjectRepoCommand,
    },
}

#[derive(Debug, Subcommand)]
pub enum ProjectRepoCommand {
    /// Add a repository to an existing project.
    Add {
        /// Project identifier.
        #[arg(value_parser = parse_project_id)]
        id: ProjectId,

        /// Repo name (`^[a-z0-9][a-z0-9-]{0,30}$`).
        name: String,

        /// Repository path.
        path: String,

        /// Designate this repo as the project's primary repo.
        #[arg(long)]
        primary: bool,

        /// Optional check command (space-separated argv, validated against profile allowlist).
        #[arg(long)]
        check: Option<String>,
    },

    /// Remove a repository from an existing project.
    Rm {
        /// Project identifier.
        #[arg(value_parser = parse_project_id)]
        id: ProjectId,

        /// Repo name to remove.
        name: String,
    },

    /// List repositories configured for a project.
    List {
        /// Project identifier.
        #[arg(value_parser = parse_project_id)]
        id: ProjectId,
    },
}

#[derive(Debug, Subcommand)]
pub enum NotifyCommand {
    /// Send a test ntfy notification and print the subscription URL to stdout.
    Test,
}

#[derive(Debug, Subcommand)]
pub enum JiraCommand {
    /// Configure Jira credentials (reads token from tty without echo into a 0600 file).
    Login {
        /// Atlassian account email.
        #[arg(long)]
        email: Option<String>,

        /// Jira site host (e.g. `example.atlassian.net`).
        #[arg(long)]
        site: Option<String>,

        /// Use a scoped API token via `api.atlassian.com` (default).
        #[arg(long, conflicts_with = "classic")]
        scoped: bool,

        /// Use a classic API token directly against `<site>`.
        #[arg(long, conflicts_with = "scoped")]
        classic: bool,

        /// Overwrite existing `jira.token` and `jira.toml`.
        #[arg(long)]
        force: bool,
    },

    /// List Jira issues matching a JQL query.
    List {
        /// Optional JQL query (defaults to configured or assigned issues).
        #[arg(long)]
        jql: Option<String>,
    },

    /// Display a single Jira issue (summary, description, acceptance criteria).
    Show {
        /// Jira issue key (e.g. `PROJ-123`).
        key: String,
    },

    /// List Jira fields matching `criterio` or `acceptance` to discover `acceptance_field`.
    Fields,
}
