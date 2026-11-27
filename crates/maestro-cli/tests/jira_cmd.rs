#[allow(dead_code)]
#[path = "../src/args.rs"]
mod args;

#[allow(dead_code)]
#[path = "../src/paths.rs"]
mod paths;

#[allow(dead_code)]
#[path = "../src/jira_cmd.rs"]
mod jira_cmd;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::Arc;

use clap::Parser;
use maestro_core::Profile;
use maestro_jira::{HttpResponse, MockTransport, JIRA_CONFIG_FILE, JIRA_TOKEN_FILE};
use tempfile::tempdir;

use crate::args::{Cli, Command as CliCommand, JiraCommand};
use crate::jira_cmd::{
    run_jira_fields_with, run_jira_list_with, run_jira_login_with, run_jira_show_with,
    JiraLoginInput,
};
use crate::paths::ConfigPaths;

fn isolated_paths(root: &Path, profile: Profile) -> ConfigPaths {
    ConfigPaths::from_xdg(
        Some(&root.join("xdg-config")),
        Some(&root.join("xdg-state")),
        Some(&root.join("home")),
        profile,
    )
    .expect("isolated XDG paths should resolve")
}

fn fixture(name: &str) -> String {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../maestro-jira/tests/fixtures")
        .join(name);
    fs::read_to_string(&path).expect("jira fixture should exist")
}

fn setup_work_jira(paths: &ConfigPaths, token: &str) {
    fs::create_dir_all(&paths.config_root).unwrap();
    let tok_path = paths.config_root.join(JIRA_TOKEN_FILE);
    fs::write(&tok_path, format!("{token}\n")).unwrap();
    fs::set_permissions(&tok_path, fs::Permissions::from_mode(0o600)).unwrap();

    let cfg_path = paths.config_root.join(JIRA_CONFIG_FILE);
    let toml = format!(
        "site = \"example.atlassian.net\"\nemail = \"nico@example.com\"\nprojects = [\"PROJ\", \"DEMO\", \"TASK\"]\ntoken_file = \"{}\"\nauth = \"classic\"\nacceptance_field = \"customfield_10042\"\n",
        tok_path.display()
    );
    fs::write(&cfg_path, toml).unwrap();
    fs::set_permissions(&cfg_path, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn cli_parses_jira_subcommands_and_forbids_token_in_argv() {
    let login = Cli::try_parse_from([
        "maestro",
        "--profile",
        "work",
        "jira",
        "login",
        "--email",
        "nico@example.com",
        "--site",
        "example.atlassian.net",
        "--scoped",
        "--force",
    ])
    .unwrap();
    assert!(matches!(
        login.command,
        Some(CliCommand::Jira {
            action: JiraCommand::Login {
                scoped: true,
                classic: false,
                force: true,
                ..
            }
        })
    ));

    // --scoped and --classic conflict.
    assert!(Cli::try_parse_from([
        "maestro",
        "--profile",
        "work",
        "jira",
        "login",
        "--scoped",
        "--classic",
    ])
    .is_err());

    // Passing a token in argv must be impossible.
    assert!(Cli::try_parse_from([
        "maestro",
        "--profile",
        "work",
        "jira",
        "login",
        "--token",
        "secret",
    ])
    .is_err());

    let list = Cli::try_parse_from([
        "maestro",
        "--profile",
        "work",
        "jira",
        "list",
        "--jql",
        "project = PROJ",
    ])
    .unwrap();
    assert!(matches!(
        list.command,
        Some(CliCommand::Jira {
            action: JiraCommand::List { jql: Some(_) }
        })
    ));

    let show =
        Cli::try_parse_from(["maestro", "--profile", "work", "jira", "show", "PROJ-123"]).unwrap();
    assert!(matches!(
        show.command,
        Some(CliCommand::Jira {
            action: JiraCommand::Show { .. }
        })
    ));

    let fields = Cli::try_parse_from(["maestro", "--profile", "work", "jira", "fields"]).unwrap();
    assert!(matches!(
        fields.command,
        Some(CliCommand::Jira {
            action: JiraCommand::Fields
        })
    ));
}

#[test]
fn personal_profile_exits_2_without_requests_on_all_jira_subcommands() {
    let dir = tempdir().unwrap();
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let transport = Arc::new(MockTransport::new());

    let out_login = run_jira_login_with(
        Profile::Personal,
        &paths,
        JiraLoginInput {
            email: Some("nico@example.com"),
            site: Some("example.atlassian.net"),
            scoped: true,
            classic: false,
            force: false,
        },
        transport.clone(),
        || Ok("never-read".into()),
    );
    assert_eq!(out_login.exit_code, 2);
    assert!(out_login.stderr.contains("Jira solo en perfil work"));

    let out_list = run_jira_list_with(Profile::Personal, &paths, None, transport.clone());
    assert_eq!(out_list.exit_code, 2);
    assert!(out_list.stderr.contains("Jira solo en perfil work"));

    let out_show = run_jira_show_with(Profile::Personal, &paths, "PROJ-123", transport.clone());
    assert_eq!(out_show.exit_code, 2);
    assert!(out_show.stderr.contains("Jira solo en perfil work"));

    let out_fields = run_jira_fields_with(Profile::Personal, &paths, transport.clone());
    assert_eq!(out_fields.exit_code, 2);
    assert!(out_fields.stderr.contains("Jira solo en perfil work"));

    assert!(transport.requests().is_empty());
}

#[test]
fn jira_login_cli_writes_0600_files_and_never_prints_token() {
    let dir = tempdir().unwrap();
    let paths = isolated_paths(dir.path(), Profile::Work);
    let transport = Arc::new(MockTransport::with_responses(vec![Ok(HttpResponse {
        status: 200,
        body: fixture("tenant_info.json"),
    })]));

    let secret = "ATATT3x-very-secret-token";
    let out = run_jira_login_with(
        Profile::Work,
        &paths,
        JiraLoginInput {
            email: Some("nico@example.com"),
            site: Some("example.atlassian.net"),
            scoped: true,
            classic: false,
            force: false,
        },
        transport.clone(),
        || Ok(secret.to_string()),
    );
    assert_eq!(out.exit_code, 0, "stderr: {}", out.stderr);
    assert!(!out.stdout.contains(secret));
    assert!(!out.stderr.contains(secret));
    assert!(out.stdout.contains("scoped"));

    let tok_path = paths.config_root.join(JIRA_TOKEN_FILE);
    assert_eq!(
        fs::metadata(&tok_path).unwrap().permissions().mode() & 0o777,
        0o600
    );
}

#[test]
fn jira_list_show_and_fields_work_and_sanitize_display() {
    let dir = tempdir().unwrap();
    let paths = isolated_paths(dir.path(), Profile::Work);
    let secret = "tok-never-printed";
    setup_work_jira(&paths, secret);

    let search_transport = Arc::new(MockTransport::with_responses(vec![Ok(HttpResponse {
        status: 200,
        body: fixture("search_response.json"),
    })]));
    let list_out = run_jira_list_with(Profile::Work, &paths, None, search_transport.clone());
    assert_eq!(list_out.exit_code, 0, "stderr: {}", list_out.stderr);
    assert!(list_out.stdout.contains("PROJ-123"));
    assert!(list_out.stdout.contains("Fix checkout timeout"));
    assert!(list_out.stdout.contains("DEMO-42"));
    assert!(!list_out.stdout.contains(secret));

    // Show sanitizes ANSI sequences from summary/description.
    let ansi_issue = r#"{
        "key": "PROJ-123",
        "fields": {
            "summary": "Fix \u001b[31mANSI\u001b[0m bug",
            "description": {
                "type": "doc",
                "version": 1,
                "content": [
                    {"type": "paragraph", "content": [{"type": "text", "text": "Body \u001b]0;title\u0007ok"}]}
                ]
            },
            "customfield_10042": "Criterio 1"
        }
    }"#;
    let show_transport = Arc::new(MockTransport::with_responses(vec![Ok(HttpResponse {
        status: 200,
        body: ansi_issue.to_string(),
    })]));
    let show_out = run_jira_show_with(Profile::Work, &paths, "PROJ-123", show_transport);
    assert_eq!(show_out.exit_code, 0, "stderr: {}", show_out.stderr);
    assert!(show_out.stdout.contains("PROJ-123: Fix ANSI bug"));
    assert!(show_out.stdout.contains("Body ok"));
    assert!(show_out.stdout.contains("Criterio 1"));
    assert!(!show_out.stdout.contains('\x1b'));
    assert!(!show_out.stdout.contains(secret));

    // Fields filters criterio|acceptance.
    let fields_transport = Arc::new(MockTransport::with_responses(vec![Ok(HttpResponse {
        status: 200,
        body: fixture("fields_response.json"),
    })]));
    let fields_out = run_jira_fields_with(Profile::Work, &paths, fields_transport);
    assert_eq!(fields_out.exit_code, 0, "stderr: {}", fields_out.stderr);
    assert!(fields_out
        .stdout
        .contains("customfield_10042\tCriterios de aceptación"));
    assert!(fields_out
        .stdout
        .contains("customfield_10099\tAcceptance Criteria"));
    assert!(!fields_out.stdout.contains("Story Points"));
    assert!(!fields_out.stdout.contains(secret));
}

#[test]
fn maestro_binary_jira_on_personal_exits_2() {
    let dir = tempdir().unwrap();
    let out = Command::new(env!("CARGO_BIN_EXE_maestro"))
        .env("HOME", dir.path().join("home"))
        .env("XDG_CONFIG_HOME", dir.path().join("xdg-config"))
        .env("XDG_STATE_HOME", dir.path().join("xdg-state"))
        .args(["--profile", "personal", "jira", "list"])
        .output()
        .expect("maestro binary should execute");
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(
        stderr.contains("Jira solo en perfil work"),
        "unexpected stderr: {stderr}"
    );
}
