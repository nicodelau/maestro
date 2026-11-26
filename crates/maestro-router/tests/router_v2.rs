use std::fs;
use std::path::PathBuf;

use maestro_core::ErrorCode;
use maestro_router::{Role, RouterConfig};

fn profiles_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../profiles")
}

#[test]
fn repo_router_yaml_v2_parses_both_profiles() {
    for profile in ["work", "personal"] {
        let path = profiles_dir().join(profile).join("router.yaml");
        let raw = fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));
        let cfg = RouterConfig::from_yaml(&raw)
            .unwrap_or_else(|e| panic!("failed to parse {}: {e}", path.display()));

        assert!(
            cfg.warnings().is_empty(),
            "{profile}/router.yaml should have no deprecation warnings, got {:?}",
            cfg.warnings()
        );
        assert!(!cfg.grok.enabled);
        assert_eq!(
            cfg.tools.get(&Role::Spec),
            Some(&vec![
                "Read".to_owned(),
                "Grep".to_owned(),
                "Glob".to_owned()
            ])
        );
        assert_eq!(
            cfg.tools.get(&Role::Review),
            Some(&vec![
                "Read".to_owned(),
                "Grep".to_owned(),
                "Glob".to_owned()
            ])
        );
        assert_eq!(cfg.tools.get(&Role::Summarize), Some(&Vec::new()));
        assert_eq!(cfg.tools.get(&Role::Classify), Some(&Vec::new()));
        assert_eq!(cfg.tools.get(&Role::CommitMsg), Some(&Vec::new()));
    }
}

#[test]
fn tools_per_role_parse_and_reject_wildcards_bash_bypass() {
    let base = |tools_yaml: &str| {
        format!(
            r#"
models:
  claude.top: opus
roles:
  spec: [claude@claude.top]
tools:
{tools_yaml}
limits:
  agy_forbidden_flags: ["-c", "--continue", "--dangerously-skip-permissions"]
fallback_on: [QUOTA_EXHAUSTED]
"#
        )
    };

    let valid = RouterConfig::from_yaml(&base(
        "  spec: [Read, Grep, \"Bash(cargo test:*)\", \"Bash(cargo test --workspace)\", \"Write(src/lib.rs)\", \"Edit(src/main.rs)\"]",
    ))
    .unwrap();
    assert_eq!(
        valid.tools.get(&Role::Spec),
        Some(&vec![
            "Read".to_owned(),
            "Grep".to_owned(),
            "Bash(cargo test:*)".to_owned(),
            "Bash(cargo test --workspace)".to_owned(),
            "Write(src/lib.rs)".to_owned(),
            "Edit(src/main.rs)".to_owned(),
        ])
    );

    for bad_tool in [
        "\"*\"",
        "Bash",
        "Write",
        "Edit",
        "MultiEdit",
        "NotebookEdit",
        "WebFetch",
        "\"Bash(*)\"",
        "\"Bash( * )\"",
        "\"Bash(*:*)\"",
        "\"Bash(:*)\"",
        "\"Bash(cargo *:*)\"",
        "\"Write(*)\"",
        "\"Edit(*)\"",
        "\"Write(src/*)\"",
        "\"Write(/etc/passwd)\"",
        "\"Write(../escape.rs)\"",
        "bypassPermissions",
        "my-bypass-tool",
    ] {
        let yaml = base(&format!("  spec: [{bad_tool}]"));
        let err = RouterConfig::from_yaml(&yaml).unwrap_err();
        assert_eq!(
            err.code,
            ErrorCode::ConfigInvalid,
            "expected CONFIG_INVALID for {bad_tool}"
        );
    }
}

#[test]
fn topic_field_is_ignored_with_warning() {
    let yaml = r#"
models:
  claude.top: opus
roles:
  spec: [claude@claude.top]
limits:
  agy_forbidden_flags: ["-c", "--continue", "--dangerously-skip-permissions"]
on_fallback:
  notify:
    via: ntfy
    topic: "${profile}-maestro"
    priority: high
fallback_on: [QUOTA_EXHAUSTED]
"#;

    let cfg = RouterConfig::from_yaml(yaml).unwrap();
    assert_eq!(cfg.warnings().len(), 1);
    assert!(
        cfg.warnings()[0].contains("topic"),
        "expected warning mentioning topic, got {:?}",
        cfg.warnings()
    );
}
