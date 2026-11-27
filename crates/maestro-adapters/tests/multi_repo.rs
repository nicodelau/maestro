use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use maestro_adapters::claude::command::{convert_legacy_write_rule, validate_allowed_tool_for};
use maestro_adapters::claude::parse::derive_denied_tool_rule;
use maestro_adapters::{Adapter, AgyAdapter, ClaudeAdapter, Invocation};
use maestro_core::{
    AgentKind, ErrorCode, ExitStatusInfo, JobId, Outcome, ProjectId, RepoMount, Result,
    SessionRegistry, StepId,
};
use serde_json::json;
use tempfile::TempDir;

#[derive(Default)]
struct DummySessions {
    recorded: Mutex<HashSet<(AgentKind, String)>>,
}

impl SessionRegistry for DummySessions {
    fn is_recorded(&self, agent: AgentKind, external_id: &str) -> Result<bool> {
        Ok(self
            .recorded
            .lock()
            .expect("lock")
            .contains(&(agent, external_id.to_string())))
    }

    fn record(
        &self,
        agent: AgentKind,
        external_id: &str,
        _project: &ProjectId,
        _job: &JobId,
        _step: &StepId,
        _model: &str,
    ) -> Result<()> {
        self.recorded
            .lock()
            .expect("lock")
            .insert((agent, external_id.to_string()));
        Ok(())
    }
}

#[test]
fn claude_adds_in_job_dirs_and_disallows_out_of_job_repos() {
    let dir = TempDir::new().expect("tempdir");
    let back = dir.path().join("tienda-api");
    let front = dir.path().join("tienda-web");
    let shared = dir.path().join("tienda-shared");
    fs::create_dir_all(&back).expect("back");
    fs::create_dir_all(&front).expect("front");
    fs::create_dir_all(&shared).expect("shared");

    let back_canon = fs::canonicalize(&back).expect("canon back");
    let front_canon = fs::canonicalize(&front).expect("canon front");
    let shared_canon = fs::canonicalize(&shared).expect("canon shared");

    let repos = vec![
        RepoMount {
            name: "back".to_owned(),
            path: back_canon.clone(),
            in_job: true,
        },
        RepoMount {
            name: "front".to_owned(),
            path: front_canon.clone(),
            in_job: true,
        },
        RepoMount {
            name: "shared".to_owned(),
            path: shared_canon.clone(),
            in_job: false,
        },
    ];

    let mcp = dir.path().join("mcp.json");
    let inv = Invocation {
        prompt: "implement change",
        model_slug: "opus",
        max_turns: Some(3),
        timeout: Duration::from_secs(120),
        resume: None,
        mcp_config: Some(&mcp),
        allowed_tools: &[],
        permission_mode: Some("default"),
        cwd: &back_canon,
        repos: &repos,
    };

    let spec = ClaudeAdapter
        .build_command(&inv, &DummySessions::default())
        .expect("build claude command");

    // Criterion 54: --add-dir for in_job != cwd, NOT for cwd, NOT for !in_job
    let add_dirs: Vec<&str> = spec
        .args
        .windows(2)
        .filter(|w| w[0] == "--add-dir")
        .map(|w| w[1].as_str())
        .collect();
    assert_eq!(add_dirs, vec![front_canon.to_string_lossy().as_ref()]);

    // Criterion 56: --disallowedTools blocks Edit/Write/MultiEdit/NotebookEdit on !in_job with //
    let shared_stripped = shared_canon
        .to_string_lossy()
        .trim_start_matches('/')
        .to_owned();
    assert!(spec.args.contains(&"--disallowedTools".to_owned()));
    for tool in ["Edit", "Write", "MultiEdit", "NotebookEdit"] {
        let expected = format!("{tool}(//{shared_stripped}/**)");
        assert!(
            spec.args.contains(&expected),
            "missing disallowed rule {expected} in {:?}",
            spec.args
        );
    }
    assert!(spec
        .args
        .windows(2)
        .any(|w| w == ["--permission-mode", "default"]));
}

#[test]
fn agy_adds_in_job_dirs_only_excluding_cwd_and_out_of_job() {
    let dir = TempDir::new().expect("tempdir");
    let back = dir.path().join("back");
    let front = dir.path().join("front");
    let other = dir.path().join("other");
    fs::create_dir_all(&back).expect("back");
    fs::create_dir_all(&front).expect("front");
    fs::create_dir_all(&other).expect("other");

    let back_canon = fs::canonicalize(&back).expect("canon back");
    let front_canon = fs::canonicalize(&front).expect("canon front");
    let other_canon = fs::canonicalize(&other).expect("canon other");

    let repos = vec![
        RepoMount {
            name: "back".to_owned(),
            path: back_canon.clone(),
            in_job: true,
        },
        RepoMount {
            name: "front".to_owned(),
            path: front_canon.clone(),
            in_job: true,
        },
        RepoMount {
            name: "other".to_owned(),
            path: other_canon.clone(),
            in_job: false,
        },
    ];

    let inv = Invocation {
        prompt: "edit back and front",
        model_slug: "gemini-4-neon-xhigh",
        max_turns: None,
        timeout: Duration::from_secs(300),
        resume: None,
        mcp_config: None,
        allowed_tools: &[],
        permission_mode: None,
        cwd: &back_canon,
        repos: &repos,
    };

    let spec = AgyAdapter
        .build_command(&inv, &DummySessions::default())
        .expect("build agy command");

    assert_eq!(spec.prompt_arg_index, Some(1));
    let add_dirs: Vec<&str> = spec
        .args
        .windows(2)
        .filter(|w| w[0] == "--add-dir")
        .map(|w| w[1].as_str())
        .collect();
    assert_eq!(add_dirs, vec![front_canon.to_string_lossy().as_ref()]);
    assert!(!spec
        .args
        .iter()
        .any(|a| a.contains(other_canon.to_string_lossy().as_ref())));
}

#[test]
fn criterion_55_derive_and_validate_edit_abs_rules_with_permission_mode_default() {
    let dir = TempDir::new().expect("tempdir");
    let back = dir.path().join("back");
    let front = dir.path().join("front");
    let excluded = dir.path().join("excluded");
    fs::create_dir_all(back.join("src")).expect("back/src");
    fs::create_dir_all(front.join("src")).expect("front/src");
    fs::create_dir_all(&excluded).expect("excluded");

    let back_canon = fs::canonicalize(&back).expect("canon back");
    let front_canon = fs::canonicalize(&front).expect("canon front");
    let excluded_canon = fs::canonicalize(&excluded).expect("canon excluded");
    let job_roots = vec![back_canon.clone(), front_canon.clone()];

    // Write in non-primary job repo derives Edit(//canonical)
    let front_file = front_canon.join("src/app.ts");
    let item_front = json!({
        "tool_name": "Write",
        "tool_input": { "file_path": front_file.to_string_lossy() }
    });
    let expected_front_rule = format!(
        "Edit(//{})",
        front_file.to_string_lossy().trim_start_matches('/')
    );
    assert_eq!(
        derive_denied_tool_rule(&item_front, &job_roots),
        Some(expected_front_rule.clone())
    );

    // Relative Edit resolves against job_roots[0] (cwd = back)
    let item_rel = json!({
        "tool_name": "Edit",
        "tool_input": { "file_path": "src/lib.rs" }
    });
    let expected_back_rule = format!(
        "Edit(//{})",
        back_canon
            .join("src/lib.rs")
            .to_string_lossy()
            .trim_start_matches('/')
    );
    assert_eq!(
        derive_denied_tool_rule(&item_rel, &job_roots),
        Some(expected_back_rule.clone())
    );

    // Write outside job_roots derives None
    let item_excluded = json!({
        "tool_name": "Write",
        "tool_input": { "file_path": excluded_canon.join("secret.txt").to_string_lossy() }
    });
    assert_eq!(derive_denied_tool_rule(&item_excluded, &job_roots), None);

    // Write to .git derives None
    let item_git = json!({
        "tool_name": "Write",
        "tool_input": { "file_path": back_canon.join(".git/config").to_string_lossy() }
    });
    assert_eq!(derive_denied_tool_rule(&item_git, &job_roots), None);

    // validate_allowed_tool_for accepts Edit(//...) in job_roots, rejects outside, wildcards, .., ~
    validate_allowed_tool_for(&expected_front_rule, &job_roots).expect("front Edit(//) allowed");
    validate_allowed_tool_for(&expected_back_rule, &job_roots).expect("back Edit(//) allowed");

    let bad_outside = format!(
        "Edit(//{}/secret.txt)",
        excluded_canon.to_string_lossy().trim_start_matches('/')
    );
    let bad_glob = format!(
        "Edit(//{}/src/*)",
        front_canon.to_string_lossy().trim_start_matches('/')
    );
    let bad_traversal = format!(
        "Edit(//{}/../excluded/a.txt)",
        front_canon.to_string_lossy().trim_start_matches('/')
    );
    let bad_write_abs = format!(
        "Write(//{})",
        front_file.to_string_lossy().trim_start_matches('/')
    );
    for bad in [
        bad_outside.as_str(),
        bad_glob.as_str(),
        bad_traversal.as_str(),
        bad_write_abs.as_str(),
        "Edit(~/secret.txt)",
        "Edit(/etc/passwd)",
        "Edit(//etc/passwd)",
    ] {
        assert_eq!(
            validate_allowed_tool_for(bad, &job_roots)
                .expect_err("must reject")
                .code,
            ErrorCode::PolicyDenied,
            "expected PolicyDenied for {bad}"
        );
    }

    // StreamParser with job_roots derives multi-repo Edit(//...) rules and command uses --permission-mode default
    let mut parser = ClaudeAdapter.new_parser_with_roots("opus", &job_roots);
    parser.feed_line(&format!(
        r#"{{"type":"system","subtype":"init","cwd":"{}","model":"opus","session_id":"s-55","permissionMode":"default","apiKeySource":"none"}}"#,
        back_canon.display()
    ));
    parser.feed_line(&format!(
        r#"{{"type":"result","is_error":false,"session_id":"s-55","num_turns":1,"result":"denied","usage":{{"input_tokens":10,"output_tokens":5}},"permission_denials":[{{"tool_name":"Write","tool_input":{{"file_path":"{}"}}}}]}}"#,
        front_file.display()
    ));
    let res = parser.finish(ExitStatusInfo::exited(0), "", 20);
    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::PolicyDenied));
    assert_eq!(res.denied_tool_rules, vec![expected_front_rule.clone()]);

    let repos = vec![
        RepoMount {
            name: "back".to_owned(),
            path: back_canon.clone(),
            in_job: true,
        },
        RepoMount {
            name: "front".to_owned(),
            path: front_canon,
            in_job: true,
        },
    ];
    let mcp = dir.path().join("mcp.json");
    let inv = Invocation {
        prompt: "continue",
        model_slug: "opus",
        max_turns: Some(3),
        timeout: Duration::from_secs(60),
        resume: None,
        mcp_config: Some(&mcp),
        allowed_tools: &res.denied_tool_rules,
        permission_mode: Some("default"),
        cwd: &back_canon,
        repos: &repos,
    };
    let spec = ClaudeAdapter
        .build_command(&inv, &DummySessions::default())
        .expect("build command with derived Edit(//) rule");
    assert!(spec
        .args
        .windows(2)
        .any(|w| w == ["--permission-mode", "default"]));
    assert!(spec
        .args
        .windows(2)
        .any(|w| w == ["--allowedTools", expected_front_rule.as_str()]));

    // Legacy checkpoint rule conversion (F6)
    let converted = convert_legacy_write_rule("Write(src/lib.rs)", &back_canon);
    assert_eq!(converted, expected_back_rule);
    let converted_edit = convert_legacy_write_rule("Edit(src/lib.rs)", &back_canon);
    assert_eq!(converted_edit, expected_back_rule);
    assert_eq!(
        convert_legacy_write_rule("Bash(cargo test)", Path::new("/repo")),
        "Bash(cargo test)"
    );
}
