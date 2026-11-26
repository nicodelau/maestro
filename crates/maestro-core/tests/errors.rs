use maestro_core::{ErrorCode, MaestroError};

#[test]
fn error_code_serializes_screaming_snake() {
    let cases = [
        (ErrorCode::QuotaExhausted, "\"QUOTA_EXHAUSTED\""),
        (ErrorCode::AuthRequired, "\"AUTH_REQUIRED\""),
        (ErrorCode::PolicyDenied, "\"POLICY_DENIED\""),
        (ErrorCode::Network, "\"NETWORK\""),
        (ErrorCode::AdapterUnsupported, "\"ADAPTER_UNSUPPORTED\""),
        (ErrorCode::OutputInvalid, "\"OUTPUT_INVALID\""),
        (ErrorCode::PaidApiRequired, "\"PAID_API_REQUIRED\""),
        (ErrorCode::Unknown, "\"UNKNOWN\""),
        (ErrorCode::WorkflowInvalid, "\"WORKFLOW_INVALID\""),
        (ErrorCode::ProfileMismatch, "\"PROFILE_MISMATCH\""),
        (ErrorCode::ConfigInvalid, "\"CONFIG_INVALID\""),
        (ErrorCode::Timeout, "\"TIMEOUT\""),
        (ErrorCode::Cancelled, "\"CANCELLED\""),
        (ErrorCode::BudgetExceeded, "\"BUDGET_EXCEEDED\""),
        (ErrorCode::StoreError, "\"STORE_ERROR\""),
    ];

    assert_eq!(cases.len(), ErrorCode::ALL.len());
    for (code, expected) in cases {
        let serialized = serde_json::to_string(&code).expect("serialize ErrorCode");
        assert_eq!(serialized, expected);
    }
}

#[test]
fn error_code_roundtrip_all_variants() {
    for &code in ErrorCode::ALL {
        let json = serde_json::to_string(&code).expect("serialize ErrorCode");
        let parsed: ErrorCode = serde_json::from_str(&json).expect("deserialize ErrorCode");
        assert_eq!(parsed, code);
        assert_eq!(format!("\"{code}\""), json);
    }

    let err = MaestroError::with_detail(
        ErrorCode::PolicyDenied,
        "denied by guard",
        serde_json::json!({"binary": "tmux"}),
    );
    assert_eq!(err.code, ErrorCode::PolicyDenied);
    assert_eq!(err.to_string(), "POLICY_DENIED: denied by guard");
    assert!(err.detail.is_some());
}

#[test]
fn only_quota_exhausted_is_fallback_eligible() {
    for &code in ErrorCode::ALL {
        assert_eq!(
            code.is_fallback_eligible(),
            code == ErrorCode::QuotaExhausted,
            "unexpected fallback eligibility for {code}"
        );
    }
}
