use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use maestro_adapters::{assert_no_forbidden, Adapter, ClaudeAdapter, CommandSpec, Invocation};
use maestro_core::{AgentKind, ErrorCode, JobId, ProjectId, Result, SessionRegistry, StepId};

#[derive(Default)]
struct MemorySessions {
    recorded: Mutex<HashSet<(AgentKind, String)>>,
}

impl MemorySessions {
    fn insert(&self, agent: AgentKind, id: &str) {
        self.recorded
            .lock()
            .expect("lock")
            .insert((agent, id.to_string()));
    }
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
        self.insert(agent, external_id);
        Ok(())
    }
}

fn base_invocation<'a>(mcp_config: Option<&'a Path>) -> Invocation<'a> {
    Invocation {
        prompt: "Reply with exactly: OK",
        model_slug: "claude-opus-5-5",
        max_turns: Some(3),
        timeout: Duration::from_secs(120),
        resume: None,
        mcp_config,
        allowed_tools: &[],
        permission_mode: Some("default"),
        cwd: Path::new("/tmp/project"),
        repos: &[],
    }
}

#[test]
fn claude_cmd_always_has_strict_mcp_config_and_mcp_config() {
    let adapter = ClaudeAdapter;
    let sessions = MemorySessions::default();
    let mcp = Path::new("/tmp/state/mcp/job-step.json");
    let inv = base_invocation(Some(mcp));

    let spec = adapter
        .build_command(&inv, &sessions)
        .expect("build command");
    assert!(spec.args.contains(&"--strict-mcp-config".to_string()));
    let pos = spec
        .args
        .iter()
        .position(|a| a == "--mcp-config")
        .expect("--mcp-config flag present");
    assert_eq!(
        spec.args.get(pos + 1).map(String::as_str),
        Some(mcp.to_str().unwrap())
    );
}

#[test]
fn claude_cmd_without_mcp_config_is_policy_denied() {
    let adapter = ClaudeAdapter;
    let sessions = MemorySessions::default();
    let inv = base_invocation(None);

    let err = adapter
        .build_command(&inv, &sessions)
        .expect_err("missing mcp_config must fail");
    assert_eq!(err.code, ErrorCode::PolicyDenied);
}

#[test]
fn claude_cmd_is_print_stream_json_verbose_with_prompt_on_stdin() {
    let adapter = ClaudeAdapter;
    let sessions = MemorySessions::default();
    let mcp = Path::new("/tmp/state/mcp/job-step.json");
    let inv = base_invocation(Some(mcp));

    let spec = adapter
        .build_command(&inv, &sessions)
        .expect("build command");
    assert_eq!(spec.program, "claude");
    assert!(spec.args.contains(&"-p".to_string()));
    assert!(spec
        .args
        .windows(2)
        .any(|w| w == ["--output-format", "stream-json"]));
    assert!(spec.args.contains(&"--verbose".to_string()));
    assert_eq!(spec.stdin.as_deref(), Some("Reply with exactly: OK"));
    assert_eq!(spec.prompt_arg_index, None);
}

#[test]
fn claude_cmd_resume_only_with_recorded_session() {
    let adapter = ClaudeAdapter;
    let sessions = MemorySessions::default();
    let mcp = Path::new("/tmp/state/mcp/job-step.json");
    let mut inv = base_invocation(Some(mcp));
    inv.resume = Some("sess-unknown");

    let err = adapter
        .build_command(&inv, &sessions)
        .expect_err("unrecorded session must be denied");
    assert_eq!(err.code, ErrorCode::PolicyDenied);

    sessions.insert(AgentKind::Claude, "sess-known");
    inv.resume = Some("sess-known");
    let spec = adapter
        .build_command(&inv, &sessions)
        .expect("recorded session should succeed");
    assert!(spec
        .args
        .windows(2)
        .any(|w| w == ["--resume", "sess-known"]));
}

#[test]
fn claude_cmd_rejects_bypass_permission_mode() {
    let adapter = ClaudeAdapter;
    let sessions = MemorySessions::default();
    let mcp = Path::new("/tmp/state/mcp/job-step.json");
    let mut inv = base_invocation(Some(mcp));
    inv.permission_mode = Some("bypassPermissions");

    let err = adapter
        .build_command(&inv, &sessions)
        .expect_err("bypassPermissions must be denied");
    assert_eq!(err.code, ErrorCode::PolicyDenied);
}

#[test]
fn forbidden_tokens_never_appear_in_any_built_command() {
    let adapter = ClaudeAdapter;
    let sessions = MemorySessions::default();
    let mcp = Path::new("/tmp/state/mcp/job-step.json");
    let inv = base_invocation(Some(mcp));
    let spec = adapter
        .build_command(&inv, &sessions)
        .expect("build command");

    let forbidden = [
        "-c",
        "--continue",
        "--dangerously-skip-permissions",
        "--yolo",
        "bypassPermissions",
    ];
    for token in forbidden {
        assert!(
            !spec.args.iter().any(|a| a == token),
            "forbidden token '{token}' found in args"
        );
    }

    for bad_flag in forbidden {
        let bad_spec = CommandSpec {
            program: "claude".to_string(),
            args: vec!["-p".to_string(), bad_flag.to_string()],
            stdin: Some("hi".to_string()),
            cwd: Path::new("/tmp").to_path_buf(),
            prompt_arg_index: None,
            hard_timeout: Duration::from_secs(10),
        };
        let err = assert_no_forbidden(AgentKind::Claude, &bad_spec)
            .expect_err("assert_no_forbidden must reject forbidden token");
        assert_eq!(err.code, ErrorCode::PolicyDenied);
    }
}
