use std::fs;
use std::path::{Path, PathBuf};

use maestro_adapters::{Adapter, AgyAdapter};
use maestro_core::{ErrorCode, ExecutionResult, ExitStatusInfo, Outcome};

fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}

fn parse_fixture(
    rel_stdout: &str,
    rel_stderr: Option<&str>,
    requested_model: &str,
    exit: ExitStatusInfo,
) -> ExecutionResult {
    let root = fixtures_root();
    let stdout = fs::read_to_string(root.join(rel_stdout)).expect("read stdout fixture");
    let stderr = rel_stderr
        .map(|p| fs::read_to_string(root.join(p)).expect("read stderr fixture"))
        .unwrap_or_default();

    let adapter = AgyAdapter;
    let mut parser = adapter.new_parser(requested_model);
    for line in stdout.lines() {
        let _ = parser.feed_line(line);
    }
    parser.finish(exit, &stderr, 500)
}

#[test]
fn agy_neon_and_hydrogen_ok_are_success_with_usage() {
    let neon = parse_fixture(
        "agy/neon-xhigh-ok.jsonl",
        None,
        "gemini-4-neon-xhigh",
        ExitStatusInfo::exited(0),
    );
    assert_eq!(neon.outcome, Outcome::Success);
    assert_eq!(neon.model_reported.as_deref(), Some("gemini-4-neon-xhigh"));
    assert_eq!(neon.usage.input, 14590);
    assert_eq!(neon.usage.output, 217);
    assert_eq!(neon.usage.thinking, 215);
    assert_eq!(neon.usage.total, 14807);

    let hydro = parse_fixture(
        "agy/hydrogen-medium-ok.jsonl",
        None,
        "gemini-4-hydrogen-medium",
        ExitStatusInfo::exited(0),
    );
    assert_eq!(hydro.outcome, Outcome::Success);
    assert_eq!(
        hydro.model_reported.as_deref(),
        Some("gemini-4-hydrogen-medium")
    );
    assert_eq!(hydro.usage.input, 15294);
    assert_eq!(hydro.usage.output, 28);
    assert_eq!(hydro.usage.thinking, 23);
    assert_eq!(hydro.usage.total, 15322);
}

#[test]
fn agy_resume_and_concurrent_keep_and_differ_conversation_ids() {
    let resumed = parse_fixture(
        "agy/resume-conversation.jsonl",
        None,
        "gemini-4-hydrogen-medium",
        ExitStatusInfo::exited(0),
    );
    assert_eq!(resumed.outcome, Outcome::Success);
    assert_eq!(
        resumed.external_session_id.as_deref(),
        Some("00000000-0000-4000-8000-000000000001")
    );
    assert_eq!(resumed.usage.cache_read, 13245);

    let c1 = parse_fixture(
        "agy/concurrent-1.jsonl",
        None,
        "gemini-4-hydrogen-medium",
        ExitStatusInfo::exited(0),
    );
    let c2 = parse_fixture(
        "agy/concurrent-2.jsonl",
        None,
        "gemini-4-hydrogen-medium",
        ExitStatusInfo::exited(0),
    );
    let c3 = parse_fixture(
        "agy/concurrent-3.jsonl",
        None,
        "gemini-4-hydrogen-medium",
        ExitStatusInfo::exited(0),
    );
    assert_eq!(c1.outcome, Outcome::Success);
    assert_eq!(c2.outcome, Outcome::Success);
    assert_eq!(c3.outcome, Outcome::Success);
    assert_eq!(c1.response_text.as_deref(), Some("W1\n"));
    assert_eq!(c2.response_text.as_deref(), Some("W2\n"));
    assert_eq!(c3.response_text.as_deref(), Some("W3\n"));

    // Verify independent parser instances preserve distinct conversation IDs.
    let adapter = AgyAdapter;
    let mut p1 = adapter.new_parser("gemini-4-hydrogen-medium");
    let mut p2 = adapter.new_parser("gemini-4-hydrogen-medium");
    p1.feed_line(r#"{"event":"init","conversation_id":"conv-a","init":{"model":"gemini-4-hydrogen-medium"}}"#);
    p1.feed_line(r#"{"event":"result","result":{"conversation_id":"conv-a","status":"SUCCESS","response":"A"}}"#);
    p2.feed_line(r#"{"event":"init","conversation_id":"conv-b","init":{"model":"gemini-4-hydrogen-medium"}}"#);
    p2.feed_line(r#"{"event":"result","result":{"conversation_id":"conv-b","status":"SUCCESS","response":"B"}}"#);
    let r1 = p1.finish(ExitStatusInfo::exited(0), "", 10);
    let r2 = p2.finish(ExitStatusInfo::exited(0), "", 10);
    assert_ne!(r1.external_session_id, r2.external_session_id);
}

#[test]
fn agy_badmodel_is_adapter_unsupported() {
    let res = parse_fixture(
        "agy/badmodel.jsonl",
        Some("agy/badmodel.stderr.txt"),
        "gemini-4-nope",
        ExitStatusInfo::exited(1),
    );
    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::AdapterUnsupported));
    assert!(res.stderr_tail.contains("invalid model selection"));
}

#[test]
fn agy_other_error_and_exit_mismatch_are_unknown() {
    let other_err = parse_fixture(
        "synthetic/agy/error-other.jsonl",
        None,
        "gemini-4-neon-xhigh",
        ExitStatusInfo::exited(1),
    );
    assert_eq!(other_err.outcome, Outcome::Failure(ErrorCode::Unknown));

    let exit_mismatch = parse_fixture(
        "agy/neon-xhigh-ok.jsonl",
        None,
        "gemini-4-neon-xhigh",
        ExitStatusInfo::exited(1),
    );
    assert_eq!(exit_mismatch.outcome, Outcome::Failure(ErrorCode::Unknown));
}

#[test]
fn agy_model_mismatch_or_truncated_fail_closed() {
    let mismatch = parse_fixture(
        "agy/neon-xhigh-ok.jsonl",
        None,
        "gemini-4-hydrogen-medium",
        ExitStatusInfo::exited(0),
    );
    assert_eq!(
        mismatch.outcome,
        Outcome::Failure(ErrorCode::AdapterUnsupported)
    );

    let truncated = parse_fixture(
        "synthetic/agy/truncated.jsonl",
        None,
        "gemini-4-neon-xhigh",
        ExitStatusInfo::exited(1),
    );
    assert_eq!(
        truncated.outcome,
        Outcome::Failure(ErrorCode::OutputInvalid)
    );
}

#[test]
fn agy_denied_actions_is_policy_denied() {
    let res = parse_fixture(
        "agy/permission-denied-command.jsonl",
        Some("agy/permission-denied-command.stderr.txt"),
        "gemini-4-hydrogen-medium",
        ExitStatusInfo::exited(0),
    );
    assert!(!res.is_success());
    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::PolicyDenied));
    assert_eq!(res.permission_denials, vec!["command (Bash)"]);
    assert!(res.stderr_tail.contains("auto-denied"));
}
