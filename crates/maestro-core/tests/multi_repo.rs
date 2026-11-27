use std::fs;
#[cfg(unix)]
use std::os::unix::fs::symlink;

use maestro_core::{
    slugify_repo_name, validate_ticket_key, Allowlist, ErrorCode, Event, Profile, ProfileGuard,
    ProjectConfig, ProjectId, RepoConfig, RepoMount,
};
use tempfile::TempDir;

fn work_allowlist() -> Allowlist {
    Allowlist {
        profile: Profile::Work,
        binaries: vec![
            "claude".to_owned(),
            "agy".to_owned(),
            "git".to_owned(),
            "cargo".to_owned(),
            "make".to_owned(),
        ],
        mcp: vec!["context7".to_owned()],
        repos: vec!["~/code/*".to_owned()],
        workflow_dirs: vec!["workflows/work".to_owned()],
    }
}

#[test]
fn legacy_repo_and_check_normalize_and_roundtrip() {
    let raw = r#"
id: tienda
name: Tienda
profile: work
repo: ~/code/tienda-api
check: ["cargo", "test"]
"#;
    let cfg = ProjectConfig::from_yaml(raw).expect("legacy project yaml must load");
    assert_eq!(cfg.repo.as_deref(), Some("~/code/tienda-api"));
    assert!(cfg.repos.is_none());

    let repos = cfg.repos();
    assert_eq!(repos.len(), 1);
    assert_eq!(repos[0].name, "tienda-api");
    assert_eq!(repos[0].path, "~/code/tienda-api");
    assert!(repos[0].primary);
    assert_eq!(
        repos[0].check,
        Some(vec!["cargo".to_owned(), "test".to_owned()])
    );

    let primary = cfg.primary_repo();
    assert_eq!(primary, repos[0]);

    let yaml = serde_yaml::to_string(&cfg).expect("serialize legacy project");
    assert!(yaml.contains("repo:"));
    assert!(!yaml.contains("repos:"));
    let reparsed = ProjectConfig::from_yaml(&yaml).expect("reparse legacy project");
    assert_eq!(reparsed, cfg);
}

#[test]
fn repo_and_repos_together_or_both_missing_are_rejected() {
    let both = r#"
id: tienda
name: Tienda
profile: work
repo: ~/code/tienda-api
repos:
  - { name: back, path: ~/code/tienda-api }
"#;
    let err = ProjectConfig::from_yaml(both).expect_err("repo + repos must fail");
    assert_eq!(err.code, ErrorCode::ConfigInvalid);

    let neither = r#"
id: tienda
name: Tienda
profile: work
"#;
    let err = ProjectConfig::from_yaml(neither).expect_err("missing repo and repos must fail");
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
}

#[test]
fn mode_and_include_rejected_with_section_11_message() {
    let with_mode_context = r#"
id: tienda
name: Tienda
profile: work
repos:
  - { name: back, path: ~/code/tienda-api, mode: context }
"#;
    let err = ProjectConfig::from_yaml(with_mode_context).expect_err("mode: context must fail");
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
    assert!(
        err.message
            .contains("todos los repos son editables (0004 §11)"),
        "unexpected error: {}",
        err.message
    );

    let with_mode_edit = r#"
id: tienda
name: Tienda
profile: work
repos:
  - { name: back, path: ~/code/tienda-api, mode: edit }
"#;
    let err = ProjectConfig::from_yaml(with_mode_edit).expect_err("mode: edit must fail");
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
    assert!(
        err.message
            .contains("todos los repos son editables (0004 §11)"),
        "unexpected error: {}",
        err.message
    );

    let with_include = r#"
id: tienda
name: Tienda
profile: work
repos:
  - { name: back, path: ~/code/tienda-api, include: ["docs/**"] }
"#;
    let err = ProjectConfig::from_yaml(with_include).expect_err("include must fail");
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
    assert!(
        err.message
            .contains("todos los repos son editables (0004 §11)"),
        "unexpected error: {}",
        err.message
    );

    let with_unknown = r#"
id: tienda
name: Tienda
profile: work
repos:
  - { name: back, path: ~/code/tienda-api, bogus: 123 }
"#;
    let err = ProjectConfig::from_yaml(with_unknown).expect_err("unknown field must fail");
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
}

#[test]
fn primary_defaults_to_first_and_rejects_multiple_primaries() {
    let no_primary = r#"
id: tienda
name: Tienda
profile: work
repos:
  - { name: back, path: ~/code/tienda-api, check: ["cargo", "test"] }
  - { name: front, path: ~/code/tienda-web, check: ["make", "test"] }
"#;
    let cfg = ProjectConfig::from_yaml(no_primary).expect("valid multi-repo yaml");
    let repos = cfg.repos();
    assert_eq!(repos.len(), 2);
    assert!(repos[0].primary);
    assert!(!repos[1].primary);
    assert_eq!(cfg.primary_repo().name, "back");

    let second_primary = r#"
id: tienda
name: Tienda
profile: work
repos:
  - { name: back, path: ~/code/tienda-api }
  - { name: front, path: ~/code/tienda-web, primary: true }
"#;
    let cfg2 = ProjectConfig::from_yaml(second_primary).expect("explicit second primary");
    assert_eq!(cfg2.primary_repo().name, "front");

    let two_primaries = r#"
id: tienda
name: Tienda
profile: work
repos:
  - { name: back, path: ~/code/tienda-api, primary: true }
  - { name: front, path: ~/code/tienda-web, primary: true }
"#;
    let err = ProjectConfig::from_yaml(two_primaries).expect_err("two primaries must fail");
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
    assert!(
        err.message.contains("front"),
        "error should name conflicting repo: {}",
        err.message
    );
}

#[test]
fn empty_more_than_8_duplicate_and_nested_repos_rejected_naming_repo() {
    let empty = r#"
id: tienda
name: Tienda
profile: work
repos: []
"#;
    assert_eq!(
        ProjectConfig::from_yaml(empty).expect_err("0 repos").code,
        ErrorCode::ConfigInvalid
    );

    let mut nine = String::from("id: tienda\nname: Tienda\nprofile: work\nrepos:\n");
    for i in 1..=9 {
        nine.push_str(&format!(
            "  - {{ name: r{i}, path: ~/code/repo-{i} }}\n"
        ));
    }
    let err = ProjectConfig::from_yaml(&nine).expect_err("9 repos must fail");
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
    assert!(err.message.contains("r9"), "err: {}", err.message);

    let dup_name = r#"
id: tienda
name: Tienda
profile: work
repos:
  - { name: back, path: ~/code/a }
  - { name: back, path: ~/code/b }
"#;
    let err = ProjectConfig::from_yaml(dup_name).expect_err("dup name");
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
    assert!(err.message.contains("back"), "err: {}", err.message);

    let dup_path = r#"
id: tienda
name: Tienda
profile: work
repos:
  - { name: back, path: ~/code/a }
  - { name: front, path: ~/code/a }
"#;
    let err = ProjectConfig::from_yaml(dup_path).expect_err("dup path");
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
    assert!(err.message.contains("front"), "err: {}", err.message);

    let nested = r#"
id: tienda
name: Tienda
profile: work
repos:
  - { name: mono, path: ~/code/mono }
  - { name: sub, path: ~/code/mono/packages/sub }
"#;
    let err = ProjectConfig::from_yaml(nested).expect_err("nested path");
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
    assert!(err.message.contains("sub"), "err: {}", err.message);

    let bad_name = r#"
id: tienda
name: Tienda
profile: work
repos:
  - { name: Bad_Name, path: ~/code/a }
"#;
    let err = ProjectConfig::from_yaml(bad_name).expect_err("bad repo name");
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
    assert!(err.message.contains("Bad_Name"), "err: {}", err.message);
}

#[test]
fn guard_validates_every_repo_allowlist_sensitive_symlink_nested_and_check() {
    let fake_home = TempDir::new().expect("temp home");
    let gh_dir = fake_home.path().join("Documents").join("Github");
    let back_dir = gh_dir.join("tienda-api");
    let front_dir = gh_dir.join("tienda-web");
    let outside_dir = fake_home.path().join("OutsideRepo");
    let ssh_dir = fake_home.path().join(".ssh");
    fs::create_dir_all(&back_dir).expect("create back");
    fs::create_dir_all(&front_dir).expect("create front");
    fs::create_dir_all(&outside_dir).expect("create outside");
    fs::create_dir_all(&ssh_dir).expect("create ssh");

    let guard = ProfileGuard::new(Profile::Work, work_allowlist())
        .expect("work guard")
        .with_home(fake_home.path());

    let valid = ProjectConfig {
        id: ProjectId::new("tienda").expect("id"),
        name: "Tienda".to_owned(),
        profile: Profile::Work,
        repo: None,
        repos: Some(vec![
            RepoConfig {
                name: "back".to_owned(),
                path: "~/code/tienda-api".to_owned(),
                primary: true,
                check: Some(vec!["cargo".to_owned(), "test".to_owned()]),
            },
            RepoConfig {
                name: "front".to_owned(),
                path: "~/code/tienda-web".to_owned(),
                primary: false,
                check: Some(vec!["make".to_owned(), "test".to_owned()]),
            },
        ]),
        ..ProjectConfig::default()
    };
    guard
        .check_project(&valid)
        .expect("valid multi-repo passes");

    let mut bad_allowlist = valid.clone();
    bad_allowlist.repos.as_mut().expect("repos")[1].path = "~/OutsideRepo".to_owned();
    let err = guard
        .check_project(&bad_allowlist)
        .expect_err("outside allowlist must fail");
    assert_eq!(err.code, ErrorCode::PolicyDenied);
    assert!(err.message.contains("front"), "err: {}", err.message);

    let mut bad_check = valid.clone();
    bad_check.repos.as_mut().expect("repos")[1].check =
        Some(vec!["curl".to_owned(), "https://example.com".to_owned()]);
    let err = guard
        .check_project(&bad_check)
        .expect_err("disallowed check binary must fail");
    assert_eq!(err.code, ErrorCode::PolicyDenied);
    assert!(err.message.contains("front"), "err: {}", err.message);

    #[cfg(unix)]
    {
        let sym_ssh = gh_dir.join("sneaky-ssh");
        symlink(&ssh_dir, &sym_ssh).expect("symlink to ssh");
        let mut proj_sym_ssh = valid.clone();
        proj_sym_ssh.repos.as_mut().expect("repos")[1].path =
            "~/code/sneaky-ssh".to_owned();
        let err = guard
            .check_project(&proj_sym_ssh)
            .expect_err("symlink to ~/.ssh must fail");
        assert_eq!(err.code, ErrorCode::PolicyDenied);
        assert!(err.message.contains("front"), "err: {}", err.message);

        let sym_outside = gh_dir.join("sneaky-out");
        symlink(&outside_dir, &sym_outside).expect("symlink outside");
        let mut proj_sym_out = valid.clone();
        proj_sym_out.repos.as_mut().expect("repos")[1].path =
            "~/code/sneaky-out".to_owned();
        let err = guard
            .check_project(&proj_sym_out)
            .expect_err("symlink outside allowlist must fail");
        assert_eq!(err.code, ErrorCode::PolicyDenied);
        assert!(err.message.contains("front"), "err: {}", err.message);

        let sym_dup = gh_dir.join("tienda-api-link");
        symlink(&back_dir, &sym_dup).expect("symlink duplicate");
        let mut proj_sym_dup = valid.clone();
        proj_sym_dup.repos.as_mut().expect("repos")[1].path =
            "~/code/tienda-api-link".to_owned();
        let err = guard
            .check_project(&proj_sym_dup)
            .expect_err("symlink pointing to same canonical repo must fail");
        assert_eq!(err.code, ErrorCode::ConfigInvalid);
        assert!(err.message.contains("front"), "err: {}", err.message);
    }
}

#[test]
fn job_created_defaults_and_new_error_codes_and_ticket_validation() {
    let legacy_json = r#"{"kind":"job_created","workflow":"ask"}"#;
    let ev: Event = serde_json::from_str(legacy_json).expect("legacy JobCreated deserializes");
    assert_eq!(
        ev,
        Event::JobCreated {
            workflow: "ask".to_owned(),
            ticket: None,
            repos: Vec::new(),
            cwd_repo: None,
        }
    );

    let full = Event::JobCreated {
        workflow: "ask".to_owned(),
        ticket: Some("PROJ-123".to_owned()),
        repos: vec!["back".to_owned(), "front".to_owned()],
        cwd_repo: Some("back".to_owned()),
    };
    let encoded = serde_json::to_string(&full).expect("encode full JobCreated");
    let decoded: Event = serde_json::from_str(&encoded).expect("decode full JobCreated");
    assert_eq!(decoded, full);

    assert_eq!(ErrorCode::OutOfScopeWrite.as_str(), "OUT_OF_SCOPE_WRITE");
    assert_eq!(ErrorCode::RepoLocked.as_str(), "REPO_LOCKED");
    assert_eq!(ErrorCode::TicketBusy.as_str(), "TICKET_BUSY");
    assert!(!ErrorCode::OutOfScopeWrite.is_fallback_eligible());
    assert!(!ErrorCode::RepoLocked.is_fallback_eligible());
    assert!(!ErrorCode::TicketBusy.is_fallback_eligible());

    validate_ticket_key("PROJ-123").expect("valid ticket");
    validate_ticket_key("TASK-1").expect("valid short ticket");
    for bad in [
        "proj-123",
        "A-1",
        "PROJ-",
        "-123",
        "PROJ-12-3",
        "PROJ_12",
        "",
    ] {
        assert_eq!(
            validate_ticket_key(bad)
                .expect_err("invalid ticket must fail")
                .code,
            ErrorCode::ConfigInvalid,
            "expected ConfigInvalid for '{bad}'"
        );
    }

    assert_eq!(
        slugify_repo_name("~/code/Tienda_API/"),
        "tienda-api"
    );
    let mount = RepoMount {
        name: "back".to_owned(),
        path: "/tmp/back".into(),
        in_job: true,
    };
    assert!(mount.in_job);
}
