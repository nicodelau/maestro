use std::collections::HashSet;
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use maestro_adapters::{assert_no_forbidden, Adapter, AgyAdapter, CommandSpec, Invocation};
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

fn base_invocation(prompt: &str) -> Invocation<'_> {
    Invocation {
        prompt,
        model_slug: "gemini-4-hydrogen-medium",
        max_turns: None,
        timeout: Duration::from_secs(300),
        resume: None,
        mcp_config: None,
        allowed_tools: &[],
        permission_mode: None,
        cwd: Path::new("/tmp/project"),
        repos: &[],
    }
}

#[test]
fn agy_cmd_has_print_stream_json_model_and_print_timeout() {
    let adapter = AgyAdapter;
    let sessions = MemorySessions::default();
    let inv = base_invocation("Reply with exactly: OK");

    let spec = adapter
        .build_command(&inv, &sessions)
        .expect("build agy cmd");
    assert_eq!(spec.program, "agy");
    assert_eq!(spec.stdin, None);
    assert_eq!(spec.prompt_arg_index, Some(1));
    assert!(spec
        .args
        .windows(2)
        .any(|w| w == ["-p", "Reply with exactly: OK"]));
    assert!(spec
        .args
        .windows(2)
        .any(|w| w == ["--output-format", "stream-json"]));
    assert!(spec
        .args
        .windows(2)
        .any(|w| w == ["--model", "gemini-4-hydrogen-medium"]));
    assert!(spec
        .args
        .windows(2)
        .any(|w| w == ["--print-timeout", "300s"]));

    let mut short_inv = base_invocation("Reply with exactly: OK");
    short_inv.timeout = Duration::from_millis(250);
    let short_spec = adapter
        .build_command(&short_inv, &sessions)
        .expect("build short-timeout agy cmd");
    assert!(short_spec
        .args
        .windows(2)
        .any(|w| w == ["--print-timeout", "1s"]));
}

#[test]
fn agy_cmd_never_emits_continue_c_skip_permissions_effort_or_mode() {
    let adapter = AgyAdapter;
    let sessions = MemorySessions::default();
    let inv = base_invocation("Reply with exactly: OK");
    let spec = adapter
        .build_command(&inv, &sessions)
        .expect("build agy cmd");

    let forbidden = [
        "-c",
        "--continue",
        "--dangerously-skip-permissions",
        "--yolo",
        "bypassPermissions",
        "--effort",
        "--mode",
    ];
    for token in forbidden {
        assert!(
            !spec.args.iter().any(|a| a == token),
            "forbidden token '{token}' found in agy args"
        );
    }

    for bad_flag in ["--effort", "--mode", "--continue", "-c"] {
        let bad_spec = CommandSpec {
            program: "agy".to_string(),
            args: vec!["-p".to_string(), "ok".to_string(), bad_flag.to_string()],
            stdin: None,
            cwd: Path::new("/tmp").to_path_buf(),
            prompt_arg_index: Some(1),
            hard_timeout: Duration::from_secs(10),
        };
        let err = assert_no_forbidden(AgentKind::Agy, &bad_spec)
            .expect_err("assert_no_forbidden must reject forbidden agy flags");
        assert_eq!(err.code, ErrorCode::PolicyDenied);
    }
}

#[test]
fn agy_cmd_rejects_slash_model_prompt() {
    let adapter = AgyAdapter;
    let sessions = MemorySessions::default();
    let inv = base_invocation("  /model gemini-4-neon-xhigh");

    let err = adapter
        .build_command(&inv, &sessions)
        .expect_err("/model prompt must be denied");
    assert_eq!(err.code, ErrorCode::PolicyDenied);
}

#[test]
fn agy_cmd_resume_only_with_recorded_conversation() {
    let adapter = AgyAdapter;
    let sessions = MemorySessions::default();
    let mut inv = base_invocation("continue");
    inv.resume = Some("conv-unrecorded");

    let err = adapter
        .build_command(&inv, &sessions)
        .expect_err("unrecorded conversation must be denied");
    assert_eq!(err.code, ErrorCode::PolicyDenied);

    sessions.insert(AgentKind::Agy, "conv-recorded");
    inv.resume = Some("conv-recorded");
    let spec = adapter
        .build_command(&inv, &sessions)
        .expect("recorded conversation should succeed");
    assert!(spec
        .args
        .windows(2)
        .any(|w| w == ["--conversation", "conv-recorded"]));
}
