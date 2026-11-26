use std::fs;
use std::path::{Path, PathBuf};

use maestro_adapters::{Adapter, ClaudeAdapter};
use maestro_core::{ErrorCode, ExecutionResult, ExitStatusInfo, Outcome};

fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}

fn parse_fixture(
    rel_stdout: &str,
    rel_stderr: Option<&str>,
    exit: ExitStatusInfo,
) -> ExecutionResult {
    let root = fixtures_root();
    let stdout = fs::read_to_string(root.join(rel_stdout)).expect("read stdout fixture");
    let stderr = rel_stderr
        .map(|p| fs::read_to_string(root.join(p)).expect("read stderr fixture"))
        .unwrap_or_default();

    let adapter = ClaudeAdapter;
    let mut parser = adapter.new_parser("claude-opus-5-5");
    for line in stdout.lines() {
        let _ = parser.feed_line(line);
    }
    parser.finish(exit, &stderr, 500)
}

#[test]
fn claude_ok_is_success_with_model_session_usage() {
    let res = parse_fixture("claude/ok.jsonl", None, ExitStatusInfo::exited(0));
    assert_eq!(res.outcome, Outcome::Success);
    assert_eq!(res.model_reported.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(
        res.external_session_id.as_deref(),
        Some("00000000-0000-4000-8000-000000000001")
    );
    assert_eq!(res.response_text.as_deref(), Some("OK"));
    assert_eq!(res.usage.input, 2);
    assert_eq!(res.usage.output, 106);
    assert_eq!(res.usage.cache_read, 12328);
    assert_eq!(res.usage.cache_creation, 33520);
    assert_eq!(res.usage.thinking, 102);
    assert_eq!(res.usage.total, 2 + 106 + 12328 + 33520);
}

#[test]
fn claude_ok_strict_mcp_is_success() {
    let res = parse_fixture(
        "claude/ok-strict-mcp.jsonl",
        None,
        ExitStatusInfo::exited(0),
    );
    assert_eq!(res.outcome, Outcome::Success);
    assert_eq!(res.model_reported.as_deref(), Some("claude-opus-5-5"));
    assert_eq!(res.response_text.as_deref(), Some("OK"));
}

#[test]
fn claude_resume_keeps_session_id() {
    let res = parse_fixture("claude/resume.jsonl", None, ExitStatusInfo::exited(0));
    assert_eq!(res.outcome, Outcome::Success);
    assert_eq!(
        res.external_session_id.as_deref(),
        Some("00000000-0000-4000-8000-000000000001")
    );
    assert_eq!(res.response_text.as_deref(), Some("OK2"));
    assert_eq!(res.usage.cache_read, 45848);
}

#[test]
fn claude_rate_limit_event_becomes_quota_snapshot() {
    let res = parse_fixture("claude/ok.jsonl", None, ExitStatusInfo::exited(0));
    let quota = res.quota.expect("quota snapshot must be present");
    assert_eq!(quota.status, "allowed");
    assert_eq!(quota.rate_limit_type.as_deref(), Some("five_hour"));
    assert_eq!(quota.resets_at, Some(1795710600));
    assert_eq!(quota.five_hour, Some(0.05));
    assert_eq!(quota.seven_day, Some(0.32));
}

#[test]
fn claude_total_cost_is_list_price_equivalent() {
    let res = parse_fixture("claude/ok.jsonl", None, ExitStatusInfo::exited(0));
    let usd = res
        .list_price_equivalent_usd
        .expect("list_price_equivalent_usd must be populated");
    assert!((usd - 0.2727536).abs() < 1e-9);
}

#[test]
fn claude_badmodel_with_subtype_success_is_adapter_unsupported() {
    let res = parse_fixture(
        "claude/badmodel.jsonl",
        Some("claude/badmodel.stderr.txt"),
        ExitStatusInfo::exited(1),
    );
    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::AdapterUnsupported));
    assert!(res.stderr_tail.contains("unrecognized_model"));
}

#[test]
fn claude_exit0_with_is_error_is_failure() {
    let res = parse_fixture(
        "synthetic/claude/exit0-is-error.jsonl",
        None,
        ExitStatusInfo::exited(0),
    );
    assert!(!res.is_success());
    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::Unknown));
}

#[test]
fn claude_429_is_quota_exhausted() {
    let res = parse_fixture(
        "synthetic/claude/quota-429.jsonl",
        None,
        ExitStatusInfo::exited(1),
    );
    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::QuotaExhausted));
}

#[test]
fn claude_rate_limit_status_not_allowed_is_quota_exhausted() {
    let res = parse_fixture(
        "synthetic/claude/rate-limit-rejected.jsonl",
        None,
        ExitStatusInfo::exited(1),
    );
    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::QuotaExhausted));
}

#[test]
fn claude_401_is_auth_required() {
    let res = parse_fixture(
        "synthetic/claude/auth-401.jsonl",
        None,
        ExitStatusInfo::exited(1),
    );
    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::AuthRequired));
}

#[test]
fn claude_403_is_auth_required() {
    let res = parse_fixture(
        "synthetic/claude/auth-403.jsonl",
        None,
        ExitStatusInfo::exited(1),
    );
    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::AuthRequired));
}

#[test]
fn claude_api_key_source_not_none_is_paid_api_required() {
    let res = parse_fixture(
        "synthetic/claude/api-key-source.jsonl",
        None,
        ExitStatusInfo::exited(0),
    );
    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::PaidApiRequired));
}

#[test]
fn claude_truncated_stream_is_output_invalid() {
    let res = parse_fixture(
        "synthetic/claude/truncated.jsonl",
        None,
        ExitStatusInfo::exited(1),
    );
    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::OutputInvalid));
}

#[test]
fn claude_invalid_json_line_is_output_invalid() {
    let res = parse_fixture(
        "synthetic/claude/invalid-json.jsonl",
        None,
        ExitStatusInfo::exited(1),
    );
    assert_eq!(res.outcome, Outcome::Failure(ErrorCode::OutputInvalid));
}
