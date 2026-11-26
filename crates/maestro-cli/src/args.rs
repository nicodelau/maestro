use std::path::PathBuf;

use clap::{Parser, Subcommand};
use maestro_core::{JobId, Profile, ProjectId};

fn parse_profile(raw: &str) -> std::result::Result<Profile, String> {
    raw.parse::<Profile>().map_err(|err| err.to_string())
}

fn parse_project_id(raw: &str) -> std::result::Result<ProjectId, String> {
    raw.parse::<ProjectId>().map_err(|err| err.to_string())
}

fn parse_job_id(raw: &str) -> std::result::Result<JobId, String> {
    raw.parse::<JobId>().map_err(|err| err.to_string())
}

#[derive(Debug, Parser)]
#[command(
    name = "maestro",
    version,
    about = "Headless agent orchestrator with strict work/personal profile isolation"
)]
pub struct Cli {
    /// Active profile (`work` or `personal`). Mandatory and immutable per session.
    #[arg(long, value_parser = parse_profile)]
    pub profile: Profile,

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

        /// Maximum number of recent jobs to display.
        #[arg(long, default_value_t = 20)]
        limit: usize,
    },

    /// Manage and test ntfy notifications for the active profile.
    Notify {
        #[command(subcommand)]
        action: NotifyCommand,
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
    },
}

#[derive(Debug, Subcommand)]
pub enum NotifyCommand {
    /// Send a test ntfy notification and print the subscription URL to stdout.
    Test,
}
