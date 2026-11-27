use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use maestro_adapters::{Adapter, AgentEvent, AgyAdapter, ClaudeAdapter, Invocation};
use maestro_core::{
    AgentKind, ErrorCode, ExecutionResult, ExitStatusInfo, JobId, Outcome, ProjectId, Result,
    SessionRegistry, StepId,
};

fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}

fn feed_fixture(
    adapter: &dyn Adapter,
    requested_model: &str,
    rel_stdout: &str,
    exit: ExitStatusInfo,
) -> (Vec<AgentEvent>, ExecutionResult) {
    let raw = fs::read_to_string(fixtures_root().join(rel_stdout)).expect("read fixture stdout");
    let mut parser = adapter.new_parser(requested_model);
    let mut events = Vec::new();
    for line in raw.lines() {
        events.extend(parser.feed_line(line));
    }
    let result = parser.finish(exit, "", 250);
    (events, result)
}

#[derive(Default)]
struct MemorySessions {
    recorded: Mutex<HashSet<(AgentKind, String)>>,
}

impl SessionRegistry for MemorySessions {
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
fn claude_success_with_permission_denials_is_policy_denied() {
    let (_events, res) = feed_fixture(
        &ClaudeAdapter,
        "claude-opus-5-5",
        "synthetic/claude/permission-denied.jsonl",
        ExitStatusInfo::exited(0),
    );
    assert!(!res.is_success());
    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::PolicyDenied));
}

#[test]
fn claude_permission_denials_keep_only_tool_names() {
    let (_events, res) = feed_fixture(
        &ClaudeAdapter,
        "claude-opus-5-5",
        "synthetic/claude/permission-denied.jsonl",
        ExitStatusInfo::exited(0),
    );
    assert_eq!(res.permission_denials, vec!["Bash", "Write"]);

    for entry in &res.permission_denials {
        assert!(!entry.contains("NEVER_LEAK_INPUT"));
        assert!(!entry.contains("tool_input"));
        assert!(!entry.contains("toolu_"));
        assert!(!entry.contains('{'));
    }
    if let Some(detail) = &res.error_detail {
        assert!(!detail.contains("NEVER_LEAK_INPUT"));
    }

    // Object without tool_name fails closed without serializing tool_input.
    let mut parser = ClaudeAdapter.new_parser("claude-opus-5-5");
    parser.feed_line(
        r#"{"type":"system","subtype":"init","model":"claude-opus-5-5","session_id":"s1","apiKeySource":"none"}"#,
    );
    parser.feed_line(
        r#"{"type":"result","is_error":false,"permission_denials":[{"tool_input":{"secret":"do-not-expose"}}]}"#,
    );
    let fallback_res = parser.finish(ExitStatusInfo::exited(0), "", 10);
    assert_eq!(
        fallback_res.outcome,
        Outcome::Failure(ErrorCode::PolicyDenied)
    );
    assert_eq!(fallback_res.permission_denials, vec!["unknown"]);
    assert!(!fallback_res.permission_denials[0].contains("do-not-expose"));
}

#[test]
fn agy_denied_actions_become_display_names() {
    let (_events, res) = feed_fixture(
        &AgyAdapter,
        "gemini-4-hydrogen-medium",
        "agy/permission-denied-command.jsonl",
        ExitStatusInfo::exited(0),
    );
    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::PolicyDenied));
    assert_eq!(res.permission_denials.len(), 1);
    assert!(
        res.permission_denials[0].contains("Bash"),
        "expected display_name 'Bash', got {:?}",
        res.permission_denials
    );
    assert!(!res.permission_denials[0].contains("cargo --version"));
    assert!(!res.permission_denials[0].contains('{'));

    // Item carrying only display_name keeps the exact display_name and never leaks raw JSON.
    let mut parser = AgyAdapter.new_parser("gemini-4-hydrogen-medium");
    parser.feed_line(
        r#"{"event":"init","conversation_id":"c1","init":{"model":"gemini-4-hydrogen-medium"}}"#,
    );
    parser.feed_line(
        r#"{"event":"result","result":{"conversation_id":"c1","status":"SUCCESS","response":"","denied_actions":[{"display_name":"WriteFile","parameters":{"secret":"nope"}}]}}"#,
    );
    let synthetic_res = parser.finish(ExitStatusInfo::exited(0), "", 10);
    assert_eq!(
        synthetic_res.outcome,
        Outcome::Failure(ErrorCode::PolicyDenied)
    );
    assert_eq!(synthetic_res.permission_denials, vec!["WriteFile"]);
}

#[test]
fn claude_tool_use_emits_activity_without_arguments() {
    let (events, res) = feed_fixture(
        &ClaudeAdapter,
        "claude-opus-5-5",
        "synthetic/claude/tool-activity.jsonl",
        ExitStatusInfo::exited(0),
    );
    assert!(res.is_success());

    let activities: Vec<&str> = events
        .iter()
        .filter_map(|ev| match ev {
            AgentEvent::Activity(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(activities.len(), 210);
    assert_eq!(activities[0], "tool Read");
    assert_eq!(activities[1], "tool Grep");
    assert_eq!(activities[2], "tool Glob");

    for activity in &activities {
        assert!(activity.chars().count() <= 120);
        assert!(!activity.contains("arg_never_leak"));
        assert!(!activity.contains("file_path"));
        assert!(!activity.contains('{'));
    }

    // Long tool names are capped at 120 chars.
    let long_name = "X".repeat(200);
    let line = format!(
        r#"{{"type":"assistant","message":{{"content":[{{"type":"tool_use","name":"{long_name}","input":{{"arg":"hidden"}}}}]}}}}"#
    );
    let mut parser = ClaudeAdapter.new_parser("claude-opus-5-5");
    let emitted = parser.feed_line(&line);
    let cap_activities: Vec<&str> = emitted
        .iter()
        .filter_map(|ev| match ev {
            AgentEvent::Activity(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(cap_activities.len(), 1);
    assert_eq!(cap_activities[0].chars().count(), 120);
    assert!(!cap_activities[0].contains("hidden"));
}

#[test]
fn agy_tool_step_update_emits_activity() {
    let (events, res) = feed_fixture(
        &AgyAdapter,
        "gemini-4-hydrogen-medium",
        "agy/permission-denied-command.jsonl",
        ExitStatusInfo::exited(0),
    );
    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::PolicyDenied));

    let activities: Vec<&str> = events
        .iter()
        .filter_map(|ev| match ev {
            AgentEvent::Activity(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(activities, vec!["run_command ACTIVE", "run_command ERROR"]);
    for activity in &activities {
        assert!(activity.chars().count() <= 120);
        assert!(!activity.contains("cargo --version"));
        assert!(!activity.contains("CommandLine"));
    }
}

#[test]
fn claude_and_agy_emit_turns() {
    let (claude_events, claude_res) = feed_fixture(
        &ClaudeAdapter,
        "claude-opus-5-5",
        "claude/ok.jsonl",
        ExitStatusInfo::exited(0),
    );
    assert!(claude_res.is_success());
    let claude_turns: Vec<u32> = claude_events
        .iter()
        .filter_map(|ev| match ev {
            AgentEvent::Turns(n) => Some(*n),
            _ => None,
        })
        .collect();
    assert_eq!(claude_turns, vec![1]);

    let (agy_events, agy_res) = feed_fixture(
        &AgyAdapter,
        "gemini-4-hydrogen-medium",
        "agy/resume-conversation.jsonl",
        ExitStatusInfo::exited(0),
    );
    assert!(agy_res.is_success());
    let agy_turns: Vec<u32> = agy_events
        .iter()
        .filter_map(|ev| match ev {
            AgentEvent::Turns(n) => Some(*n),
            _ => None,
        })
        .collect();
    assert_eq!(agy_turns, vec![2]);
}

#[test]
fn claude_cmd_has_permission_mode_default_allowed_tools_and_max_turns() {
    let adapter = ClaudeAdapter;
    let sessions = MemorySessions::default();
    let mcp = Path::new("/tmp/state/mcp/job-step.json");
    let tools = vec!["Read".to_string(), "Grep".to_string(), "Glob".to_string()];

    // permission_mode = None defaults to `--permission-mode default`.
    let inv = Invocation {
        prompt: "Summarize repo status",
        model_slug: "claude-haiku-4-5",
        max_turns: Some(4),
        timeout: Duration::from_secs(120),
        resume: None,
        mcp_config: Some(mcp),
        allowed_tools: &tools,
        permission_mode: None,
        cwd: Path::new("/tmp/project"),
        repos: &[],
    };
    let spec = adapter
        .build_command(&inv, &sessions)
        .expect("build command with default mode");
    assert!(spec
        .args
        .windows(2)
        .any(|w| w == ["--permission-mode", "default"]));
    assert!(spec
        .args
        .windows(2)
        .any(|w| w == ["--allowedTools", "Read,Grep,Glob"]));
    assert!(spec.args.windows(2).any(|w| w == ["--max-turns", "4"]));

    // Scoped Bash tool like `Bash(cargo test:*)` is allowed; wildcards/bare Bash/bypass are denied.
    let scoped = vec!["Bash(cargo test:*)".to_string()];
    let mut inv_scoped = inv.clone();
    inv_scoped.allowed_tools = &scoped;
    inv_scoped.permission_mode = Some("plan");
    let scoped_spec = adapter
        .build_command(&inv_scoped, &sessions)
        .expect("scoped Bash tool and plan mode should succeed");
    assert!(scoped_spec
        .args
        .windows(2)
        .any(|w| w == ["--permission-mode", "plan"]));
    assert!(scoped_spec
        .args
        .windows(2)
        .any(|w| w == ["--allowedTools", "Bash(cargo test:*)"]));

    for forbidden_tool in ["*", "Bash", "Bash(*)", "bypassPermissions", "custom_bypass"] {
        let bad_tools = vec![forbidden_tool.to_string()];
        let mut bad_inv = inv.clone();
        bad_inv.allowed_tools = &bad_tools;
        let err = adapter
            .build_command(&bad_inv, &sessions)
            .expect_err("forbidden tool must be denied");
        assert_eq!(err.code, ErrorCode::PolicyDenied);
    }

    for forbidden_mode in ["acceptEdits", "bypassPermissions"] {
        let mut bad_inv = inv.clone();
        bad_inv.permission_mode = Some(forbidden_mode);
        let err = adapter
            .build_command(&bad_inv, &sessions)
            .expect_err("forbidden permission mode must be denied");
        assert_eq!(err.code, ErrorCode::PolicyDenied);
    }
}

#[test]
fn claude_denials_derive_exact_rules_from_tool_input() {
    let mut parser = ClaudeAdapter.new_parser("claude-opus-5-5");
    parser.feed_line(
        r#"{"type":"system","subtype":"init","cwd":"/repo","model":"claude-opus-5-5","session_id":"sess-b3","permissionMode":"default","apiKeySource":"none"}"#,
    );
    parser.feed_line(
        r#"{"type":"result","is_error":false,"session_id":"sess-b3","num_turns":1,"result":"denied","usage":{"input_tokens":20,"output_tokens":10},"permission_denials":[{"tool_name":"Bash","tool_input":{"command":"cargo test --workspace"}},{"tool_name":"Bash","tool_input":{"command":"cargo clippy --tests,all"}},{"tool_name":"Write","tool_input":{"file_path":"/repo/src/lib.rs","content":"SECRET_CONTENT_NEVER_SERIALIZED"}},{"tool_name":"Edit","tool_input":{"file_path":"src/main.rs","old_string":"a","new_string":"b"}},{"tool_name":"Write","tool_input":{"file_path":"/etc/passwd","content":"nope"}},{"tool_name":"Edit","tool_input":{"file_path":"../escape.rs"}},{"tool_name":"Bash","tool_input":{"command":"cargo test && rm -rf /"}}]}"#,
    );

    let res = parser.finish(ExitStatusInfo::exited(0), "", 50);
    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::PolicyDenied));

    // Safe tool names only in permission_denials (for events / approval summary).
    assert_eq!(
        res.permission_denials,
        vec!["Bash", "Bash", "Write", "Edit", "Write", "Edit", "Bash"]
    );
    for entry in &res.permission_denials {
        assert!(!entry.contains("cargo"));
        assert!(!entry.contains("SECRET_CONTENT"));
        assert!(!entry.contains("/etc/passwd"));
    }

    // Exact in-memory rules derived from tool_input; out-of-repo, comma & metachar denials omitted.
    // Per 0004 §11.5 / F6, Write and Edit both derive exact `Edit(//<canonical>)` rules.
    assert_eq!(
        res.denied_tool_rules,
        vec![
            "Bash(cargo test --workspace)",
            "Edit(//repo/src/lib.rs)",
            "Edit(//repo/src/main.rs)",
        ]
    );

    // denied_tool_rules must NOT be serialized into JSON.
    let serialized = serde_json::to_string(&res).expect("serialize ExecutionResult");
    assert!(!serialized.contains("denied_tool_rules"));
    assert!(!serialized.contains("cargo test --workspace"));
    assert!(!serialized.contains("src/lib.rs"));
    assert!(!serialized.contains("SECRET_CONTENT_NEVER_SERIALIZED"));

    // Command builder accepts every derived rule and rejects bare non-read tools and bad wildcards.
    let adapter = ClaudeAdapter;
    let sessions = MemorySessions::default();
    let mcp = Path::new("/tmp/state/mcp/job-step.json");
    let inv = Invocation {
        prompt: "permission granted; continue",
        model_slug: "claude-opus-5-5",
        max_turns: Some(3),
        timeout: Duration::from_secs(60),
        resume: None,
        mcp_config: Some(mcp),
        allowed_tools: &res.denied_tool_rules,
        permission_mode: Some("default"),
        cwd: Path::new("/repo"),
        repos: &[],
    };
    let spec = adapter
        .build_command(&inv, &sessions)
        .expect("derived exact rules must pass allowedTools validation");
    assert!(spec.args.windows(2).any(|w| {
        w == [
            "--allowedTools",
            "Bash(cargo test --workspace),Edit(//repo/src/lib.rs),Edit(//repo/src/main.rs)",
        ]
    }));

    for forbidden in [
        "Bash",
        "Write",
        "Edit",
        "MultiEdit",
        "NotebookEdit",
        "WebFetch",
        "Bash(*)",
        "Bash(*:*)",
        "Bash(:*)",
        "Write(*)",
        "Edit(*)",
        "Write(src/*)",
        "Write(/etc/passwd)",
        "Write(../escape.rs)",
        "Edit(~/secret.rs)",
    ] {
        let bad_tools = vec![forbidden.to_string()];
        let mut bad_inv = inv.clone();
        bad_inv.allowed_tools = &bad_tools;
        let err = adapter
            .build_command(&bad_inv, &sessions)
            .expect_err("bare or wildcard tool must be denied");
        assert_eq!(
            err.code,
            ErrorCode::PolicyDenied,
            "expected PolicyDenied for '{forbidden}'"
        );
    }
}
