mod approve_cmd;
mod args;
mod cancel_cmd;
mod config_loader;
mod jobs_cmd;
mod notify_cmd;
mod paths;
mod project_cmd;
mod retry_cmd;
mod run_cmd;
mod signals;
mod tui_runner;
mod validate_cmd;
mod wiring;

use std::process::ExitCode;
use std::sync::Arc;

use clap::Parser;
use maestro_core::{ErrorCode, MaestroError, Result};
use maestro_notify::UreqTransport;
use maestro_store::Store;

use crate::args::{Cli, Command, NotifyCommand, ProjectCommand};
use crate::paths::ConfigPaths;

fn main() -> ExitCode {
    let cli = Cli::parse();
    let profile = match cli.resolve_profile() {
        Ok(p) => p,
        Err(err) => {
            eprintln!("error: {err}");
            return ExitCode::from(2);
        }
    };
    match run(cli, profile) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err}");
            match err.code {
                ErrorCode::WorkflowInvalid | ErrorCode::ConfigInvalid => ExitCode::from(2),
                _ => ExitCode::FAILURE,
            }
        }
    }
}

fn run(cli: Cli, profile: maestro_core::Profile) -> Result<ExitCode> {
    let home = paths::resolve_maestro_home(cli.repo.as_deref())?;
    let paths = ConfigPaths::from_env(profile)?.with_maestro_home(home);
    let loaded = config_loader::load_profile(profile, &paths)?;

    match cli.command {
        Some(Command::Validate { workflow, json }) => {
            let base = paths.maestro_home.as_deref();
            let output = validate_cmd::run_validate(&workflow, &loaded, &paths, base, json);
            if !output.stdout.is_empty() {
                print!("{}", output.stdout);
            }
            if !output.stderr.is_empty() {
                eprint!("{}", output.stderr);
            }
            Ok(ExitCode::from(output.exit_code))
        }
        Some(Command::Project { action }) => match action {
            ProjectCommand::List => {
                let output = project_cmd::list_projects(&loaded, &paths);
                if !output.stdout.is_empty() {
                    print!("{}", output.stdout);
                }
                if !output.stderr.is_empty() {
                    eprint!("{}", output.stderr);
                }
                Ok(ExitCode::SUCCESS)
            }
            ProjectCommand::New {
                id,
                repo,
                name,
                check,
            }
            | ProjectCommand::Add {
                id,
                path: repo,
                name,
                check,
            } => {
                let check_argv = check.and_then(|raw| {
                    let tokens: Vec<String> = raw.split_whitespace().map(str::to_owned).collect();
                    (!tokens.is_empty()).then_some(tokens)
                });
                match project_cmd::create_project(
                    &loaded,
                    &paths,
                    id,
                    &repo,
                    name.as_deref(),
                    check_argv,
                ) {
                    Ok(created) => {
                        println!("created {}", created.display());
                        Ok(ExitCode::SUCCESS)
                    }
                    Err(err) => {
                        eprintln!("error: {err}");
                        Ok(ExitCode::from(2))
                    }
                }
            }
        },
        Some(Command::Run {
            workflow,
            project,
            request_file,
            inputs,
        }) => {
            let target_project = project.or(cli.project);
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|err| {
                    MaestroError::new(
                        ErrorCode::Unknown,
                        format!("failed to start tokio runtime: {err}"),
                    )
                })?;
            let output = rt.block_on(run_cmd::run_foreground(
                &workflow,
                target_project.as_ref(),
                request_file.as_deref(),
                &inputs,
                &loaded,
                &paths,
            ))?;
            if !output.stdout.is_empty() {
                print!("{}", output.stdout);
            }
            if !output.stderr.is_empty() {
                eprint!("{}", output.stderr);
            }
            Ok(ExitCode::from(output.exit_code))
        }
        Some(Command::Approve { approval_id }) => {
            let store = Store::open(&paths.sqlite_db(), profile)?;
            let output = approve_cmd::run_approval_decision(&store, &approval_id, true);
            if !output.stdout.is_empty() {
                print!("{}", output.stdout);
            }
            if !output.stderr.is_empty() {
                eprint!("{}", output.stderr);
            }
            Ok(ExitCode::from(output.exit_code))
        }
        Some(Command::Reject { approval_id }) => {
            let store = Store::open(&paths.sqlite_db(), profile)?;
            let output = approve_cmd::run_approval_decision(&store, &approval_id, false);
            if !output.stdout.is_empty() {
                print!("{}", output.stdout);
            }
            if !output.stderr.is_empty() {
                eprint!("{}", output.stderr);
            }
            Ok(ExitCode::from(output.exit_code))
        }
        Some(Command::Cancel { job_id }) => {
            let store = Store::open(&paths.sqlite_db(), profile)?;
            let output = cancel_cmd::run_cancel(&store, &job_id);
            if !output.stdout.is_empty() {
                print!("{}", output.stdout);
            }
            if !output.stderr.is_empty() {
                eprint!("{}", output.stderr);
            }
            Ok(ExitCode::from(output.exit_code))
        }
        Some(Command::Retry { job_id }) => {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .map_err(|err| {
                    MaestroError::new(
                        ErrorCode::Unknown,
                        format!("failed to start tokio runtime: {err}"),
                    )
                })?;
            let output = rt.block_on(retry_cmd::run_retry_foreground(&job_id, &loaded, &paths))?;
            if !output.stdout.is_empty() {
                print!("{}", output.stdout);
            }
            if !output.stderr.is_empty() {
                eprint!("{}", output.stderr);
            }
            Ok(ExitCode::from(output.exit_code))
        }
        Some(Command::Jobs { project, limit }) => {
            let target_project = project.or(cli.project);
            let store = Store::open(&paths.sqlite_db(), profile)?;
            let output = jobs_cmd::run_jobs(&store, target_project.as_ref(), limit)?;
            if !output.stdout.is_empty() {
                print!("{}", output.stdout);
            }
            if !output.stderr.is_empty() {
                eprint!("{}", output.stderr);
            }
            Ok(ExitCode::SUCCESS)
        }
        Some(Command::Notify { action }) => match action {
            NotifyCommand::Test => {
                let transport = Arc::new(UreqTransport::new());
                let output = notify_cmd::run_notify_test(&paths, profile, transport);
                if !output.stdout.is_empty() {
                    print!("{}", output.stdout);
                }
                if !output.stderr.is_empty() {
                    eprint!("{}", output.stderr);
                }
                Ok(ExitCode::from(output.exit_code))
            }
        },
        None => {
            tui_runner::run_tui(&loaded, &paths, cli.project.as_ref(), cli.demo)?;
            Ok(ExitCode::SUCCESS)
        }
    }
}
