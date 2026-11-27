mod approve_cmd;
mod args;
mod cancel_cmd;
mod config_loader;
mod jira_cmd;
mod jobs_cmd;
mod notify_cmd;
mod paths;
mod project_cmd;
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

use crate::args::{Cli, Command, NotifyCommand, ProjectCommand, ProjectRepoCommand};
use crate::paths::ConfigPaths;

fn parse_check_flag(check: Option<String>) -> Option<Vec<String>> {
    check.and_then(|raw| {
        let tokens: Vec<String> = raw.split_whitespace().map(str::to_owned).collect();
        (!tokens.is_empty()).then_some(tokens)
    })
}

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
                ErrorCode::WorkflowInvalid
                | ErrorCode::ConfigInvalid
                | ErrorCode::RepoLocked
                | ErrorCode::TicketBusy => ExitCode::from(2),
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
            } => {
                let repo_inputs = vec![project_cmd::RepoInput {
                    name: None,
                    path: repo,
                    primary: true,
                    check: parse_check_flag(check),
                }];
                match project_cmd::create_project(&loaded, &paths, id, name.as_deref(), repo_inputs)
                {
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
            ProjectCommand::Add {
                id,
                path,
                repos,
                primary,
                name,
                check,
            } => {
                let check_argv = parse_check_flag(check);
                let repo_inputs = match (path, repos.is_empty()) {
                    (Some(_), false) => {
                        eprintln!(
                            "error: CONFIG_INVALID: no se puede combinar <path> posicional con --repo"
                        );
                        return Ok(ExitCode::from(2));
                    }
                    (None, true) => {
                        eprintln!(
                            "error: CONFIG_INVALID: falta <path> o al menos un --repo [name=]path"
                        );
                        return Ok(ExitCode::from(2));
                    }
                    (Some(single_path), true) => {
                        if let Some(ref primary_name) = primary {
                            let expected = maestro_core::slugify_repo_name(&single_path);
                            if primary_name.trim() != expected {
                                eprintln!(
                                    "error: CONFIG_INVALID: --primary '{primary_name}' no coincide con el repo '{expected}'"
                                );
                                return Ok(ExitCode::from(2));
                            }
                        }
                        vec![project_cmd::RepoInput {
                            name: None,
                            path: single_path,
                            primary: true,
                            check: check_argv,
                        }]
                    }
                    (None, false) => {
                        let mut parsed = Vec::with_capacity(repos.len());
                        for raw in &repos {
                            match project_cmd::parse_repo_flag(raw) {
                                Ok(input) => parsed.push(input),
                                Err(err) => {
                                    eprintln!("error: {err}");
                                    return Ok(ExitCode::from(2));
                                }
                            }
                        }
                        if let Some(argv) = check_argv {
                            if parsed.len() == 1 {
                                parsed[0].check = Some(argv);
                            } else {
                                eprintln!(
                                    "error: CONFIG_INVALID: --check con múltiples --repo es ambiguo; usá 'project repo add <id> <name> <path> --check ...'"
                                );
                                return Ok(ExitCode::from(2));
                            }
                        }
                        if let Some(primary_name) =
                            primary.as_deref().map(str::trim).filter(|s| !s.is_empty())
                        {
                            let mut matched = false;
                            for entry in &mut parsed {
                                let resolved_name =
                                    entry.name.as_deref().map(str::to_owned).unwrap_or_else(|| {
                                        maestro_core::slugify_repo_name(&entry.path)
                                    });
                                if resolved_name == primary_name {
                                    entry.primary = true;
                                    matched = true;
                                }
                            }
                            if !matched {
                                eprintln!(
                                    "error: CONFIG_INVALID: --primary '{primary_name}' no coincide con ningún --repo"
                                );
                                return Ok(ExitCode::from(2));
                            }
                        }
                        parsed
                    }
                };
                match project_cmd::create_project(&loaded, &paths, id, name.as_deref(), repo_inputs)
                {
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
            ProjectCommand::Repo { action } => match action {
                ProjectRepoCommand::Add {
                    id,
                    name,
                    path,
                    primary,
                    check,
                } => {
                    let input = project_cmd::RepoInput {
                        name: Some(name),
                        path,
                        primary,
                        check: parse_check_flag(check),
                    };
                    match project_cmd::project_repo_add(&loaded, &paths, &id, input) {
                        Ok(updated) => {
                            println!("updated {}", updated.display());
                            Ok(ExitCode::SUCCESS)
                        }
                        Err(err) => {
                            eprintln!("error: {err}");
                            Ok(ExitCode::from(2))
                        }
                    }
                }
                ProjectRepoCommand::Rm { id, name } => {
                    match project_cmd::project_repo_rm(&loaded, &paths, &id, &name) {
                        Ok(updated) => {
                            println!("updated {}", updated.display());
                            Ok(ExitCode::SUCCESS)
                        }
                        Err(err) => {
                            eprintln!("error: {err}");
                            Ok(ExitCode::from(2))
                        }
                    }
                }
                ProjectRepoCommand::List { id } => {
                    match project_cmd::project_repo_list(&loaded, &paths, &id) {
                        Ok(output) => {
                            if !output.stdout.is_empty() {
                                print!("{}", output.stdout);
                            }
                            if !output.stderr.is_empty() {
                                eprint!("{}", output.stderr);
                            }
                            Ok(ExitCode::SUCCESS)
                        }
                        Err(err) => {
                            eprintln!("error: {err}");
                            Ok(ExitCode::from(2))
                        }
                    }
                }
            },
        },
        Some(Command::Run {
            workflow,
            project,
            ticket,
            repos,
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
                ticket.as_deref(),
                repos.as_deref(),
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
        Some(Command::Jobs {
            project,
            ticket,
            limit,
        }) => {
            if let Some(ref tk) = ticket {
                maestro_core::validate_ticket_key(tk)?;
            }
            let target_project = project.or(cli.project);
            let store = Store::open(&paths.sqlite_db(), profile)?;
            let output = jobs_cmd::run_jobs_filtered(
                &store,
                target_project.as_ref(),
                ticket.as_deref(),
                limit,
            )?;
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
        Some(Command::Jira { action }) => {
            let output = jira_cmd::run_jira(action, profile, &paths);
            if !output.stdout.is_empty() {
                print!("{}", output.stdout);
            }
            if !output.stderr.is_empty() {
                eprint!("{}", output.stderr);
            }
            Ok(ExitCode::from(output.exit_code))
        }
        None => {
            tui_runner::run_tui(&loaded, &paths, cli.project.as_ref(), cli.demo)?;
            Ok(ExitCode::SUCCESS)
        }
    }
}
