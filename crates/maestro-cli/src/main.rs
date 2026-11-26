mod args;
mod config_loader;
mod paths;
mod project_cmd;
mod tui_runner;
mod validate_cmd;

use std::process::ExitCode;

use clap::Parser;
use maestro_core::{ErrorCode, Result};

use crate::args::{Cli, Command, ProjectCommand};
use crate::paths::ConfigPaths;

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(err) => {
            eprintln!("error: {err}");
            match err.code {
                ErrorCode::WorkflowInvalid => ExitCode::from(2),
                _ => ExitCode::FAILURE,
            }
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    let home = paths::resolve_maestro_home(cli.repo.as_deref())?;
    let paths = ConfigPaths::from_env(cli.profile)?.with_maestro_home(home);
    let loaded = config_loader::load_profile(cli.profile, &paths)?;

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
            ProjectCommand::New { id, repo, name } => {
                let created =
                    project_cmd::create_project(&loaded, &paths, id, &repo, name.as_deref())?;
                println!("created {}", created.display());
                Ok(ExitCode::SUCCESS)
            }
        },
        None => {
            tui_runner::run_tui(&loaded, &paths, cli.project.as_ref(), cli.demo)?;
            Ok(ExitCode::SUCCESS)
        }
    }
}
