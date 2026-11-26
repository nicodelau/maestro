use std::fs;
use std::path::PathBuf;

use maestro_core::{AgentKind, ErrorCode};
use maestro_router::{may_fallback, ResolvedTarget, Role, RouterConfig};

fn profiles_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../profiles")
}

fn minimal_valid_router_yaml() -> &'static str {
    r#"
models:
  claude.top: opus
  agy.neon: gemini-4-neon-xhigh
roles:
  spec: [claude@claude.top, agy@agy.neon]
  implement: [agy@agy.neon, grok]
  classify: [grok]
limits:
  agy:
    max_procs: 3
  agy_forbidden_flags: ["-c", "--continue", "--dangerously-skip-permissions"]
fallback_on: [QUOTA_EXHAUSTED]
"#
}

#[test]
fn repo_router_yaml_parses_both_profiles() {
    for profile in ["work", "personal"] {
        let path = profiles_dir().join(profile).join("router.yaml");
        let raw = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let cfg = RouterConfig::from_yaml(&raw)
            .unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()));

        assert_eq!(cfg.fallback_on, vec![ErrorCode::QuotaExhausted]);
        assert!(cfg.roles.contains_key(&Role::Spec));
        assert!(cfg.roles.contains_key(&Role::Review));
        assert!(cfg.roles.contains_key(&Role::Implement));
        assert!(cfg.roles.contains_key(&Role::FanoutWorker));
        assert!(cfg.roles.contains_key(&Role::Summarize));
    }
}

#[test]
fn resolve_alias_returns_configured_slug() {
    let cfg = RouterConfig::from_yaml(minimal_valid_router_yaml()).unwrap();
    assert_eq!(cfg.resolve_model("claude.top").unwrap(), "opus");
    assert_eq!(
        cfg.resolve_model("agy.neon").unwrap(),
        "gemini-4-neon-xhigh"
    );
}

#[test]
fn resolve_unknown_alias_is_adapter_unsupported() {
    let cfg = RouterConfig::from_yaml(minimal_valid_router_yaml()).unwrap();
    let err = cfg.resolve_model("nonexistent.alias").unwrap_err();
    assert_eq!(err.code, ErrorCode::AdapterUnsupported);
}

#[test]
fn primary_is_first_candidate_and_grok_unsupported() {
    let cfg = RouterConfig::from_yaml(minimal_valid_router_yaml()).unwrap();

    let spec_target = cfg.primary(Role::Spec).unwrap();
    assert_eq!(
        spec_target,
        ResolvedTarget {
            agent: AgentKind::Claude,
            alias: "claude.top".to_owned(),
            slug: "opus".to_owned(),
        }
    );

    let impl_target = cfg.primary(Role::Implement).unwrap();
    assert_eq!(
        impl_target,
        ResolvedTarget {
            agent: AgentKind::Agy,
            alias: "agy.neon".to_owned(),
            slug: "gemini-4-neon-xhigh".to_owned(),
        }
    );

    let grok_err = cfg.primary(Role::Classify).unwrap_err();
    assert_eq!(grok_err.code, ErrorCode::AdapterUnsupported);
}

#[test]
fn may_fallback_true_only_for_quota_exhausted() {
    for &code in ErrorCode::ALL {
        assert_eq!(
            may_fallback(code),
            code == ErrorCode::QuotaExhausted,
            "unexpected may_fallback for {code}"
        );
    }
}

#[test]
fn router_rejects_fallback_on_other_than_quota_and_missing_forbidden_flags() {
    let other_fallback = r#"
models:
  claude.top: opus
roles:
  spec: [claude@claude.top]
limits:
  agy_forbidden_flags: ["-c", "--continue", "--dangerously-skip-permissions"]
fallback_on: [AUTH_REQUIRED]
"#;
    let err = RouterConfig::from_yaml(other_fallback).unwrap_err();
    assert_eq!(err.code, ErrorCode::ConfigInvalid);

    let empty_fallback = r#"
models:
  claude.top: opus
roles:
  spec: [claude@claude.top]
limits:
  agy_forbidden_flags: ["-c", "--continue", "--dangerously-skip-permissions"]
fallback_on: []
"#;
    let err = RouterConfig::from_yaml(empty_fallback).unwrap_err();
    assert_eq!(err.code, ErrorCode::ConfigInvalid);

    let missing_flag = r#"
models:
  claude.top: opus
roles:
  spec: [claude@claude.top]
limits:
  agy_forbidden_flags: ["-c", "--continue"]
fallback_on: [QUOTA_EXHAUSTED]
"#;
    let err = RouterConfig::from_yaml(missing_flag).unwrap_err();
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
}
