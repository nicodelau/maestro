use std::fs;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use maestro_core::{ErrorCode, Profile};
use maestro_notify::{load_or_init, validate_server_url, Detail, DEFAULT_SERVER};
use tempfile::tempdir;

#[test]
fn topic_generated_on_first_use_128_bit_hex() {
    let dir = tempdir().unwrap();
    let work_dir = dir.path().join("work");

    let cfg = load_or_init(&work_dir, Profile::Work).unwrap();
    let hex = cfg
        .topic
        .strip_prefix("mae-")
        .expect("topic must start with mae-");
    assert_eq!(hex.len(), 32, "128-bit topic must have 32 hex chars");
    assert!(
        hex.chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()),
        "topic hex must be lowercase hex: {}",
        cfg.topic
    );
    assert_eq!(cfg.detail, Detail::Minimal);

    let second_dir = dir.path().join("work2");
    let cfg2 = load_or_init(&second_dir, Profile::Work).unwrap();
    assert_ne!(cfg.topic, cfg2.topic, "topics must be random per init");
}

#[test]
fn notify_toml_written_0600_in_0700_dir() {
    let dir = tempdir().unwrap();
    let profile_dir = dir.path().join("personal");

    let cfg = load_or_init(&profile_dir, Profile::Personal).unwrap();
    assert_eq!(cfg.detail, Detail::Names);

    #[cfg(unix)]
    {
        let dir_mode = fs::metadata(&profile_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);

        let file_mode = fs::metadata(profile_dir.join("notify.toml"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(file_mode, 0o600);
    }
}

#[test]
fn existing_topic_is_reused() {
    let dir = tempdir().unwrap();
    let profile_dir = dir.path().join("work");

    let first = load_or_init(&profile_dir, Profile::Work).unwrap();
    let second = load_or_init(&profile_dir, Profile::Work).unwrap();

    assert_eq!(first.topic, second.topic);
    assert_eq!(first.server, second.server);
    assert_eq!(first.detail, second.detail);
}

#[test]
fn group_or_world_readable_notify_toml_is_config_invalid() {
    let dir = tempdir().unwrap();
    let profile_dir = dir.path().join("work");
    load_or_init(&profile_dir, Profile::Work).unwrap();

    let path = profile_dir.join("notify.toml");
    #[cfg(unix)]
    {
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        let err = load_or_init(&profile_dir, Profile::Work).unwrap_err();
        assert_eq!(err.code, ErrorCode::ConfigInvalid);
        assert!(
            err.message.contains("chmod 600"),
            "error should instruct chmod 600, got: {}",
            err.message
        );

        fs::set_permissions(&path, fs::Permissions::from_mode(0o640)).unwrap();
        let err = load_or_init(&profile_dir, Profile::Work).unwrap_err();
        assert_eq!(err.code, ErrorCode::ConfigInvalid);
    }
}

#[test]
fn work_never_reads_personal_notify_toml() {
    let dir = tempdir().unwrap();
    let work_dir = dir.path().join("work");
    let personal_dir = dir.path().join("personal");

    let personal_cfg = load_or_init(&personal_dir, Profile::Personal).unwrap();
    let work_cfg = load_or_init(&work_dir, Profile::Work).unwrap();

    assert_ne!(work_cfg.topic, personal_cfg.topic);
    assert_eq!(work_cfg.detail, Detail::Minimal);
    assert_eq!(personal_cfg.detail, Detail::Names);
}

#[test]
fn server_default_ntfy_sh_https_only_except_loopback() {
    let dir = tempdir().unwrap();
    let cfg = load_or_init(&dir.path().join("work"), Profile::Work).unwrap();
    assert_eq!(cfg.server, DEFAULT_SERVER);

    assert!(validate_server_url("https://ntfy.sh").is_ok());
    assert!(validate_server_url("https://ntfy.example.com/").is_ok());
    assert!(validate_server_url("http://127.0.0.1:8080").is_ok());
    assert!(validate_server_url("http://localhost:8080").is_ok());
    assert!(validate_server_url("http://127.0.0.1").is_ok());
    assert!(validate_server_url("http://localhost").is_ok());

    let err_http = validate_server_url("http://ntfy.sh").unwrap_err();
    assert_eq!(err_http.code, ErrorCode::ConfigInvalid);

    let err_spoof = validate_server_url("http://127.0.0.1.evil.com").unwrap_err();
    assert_eq!(err_spoof.code, ErrorCode::ConfigInvalid);

    let err_empty = validate_server_url("https://").unwrap_err();
    assert_eq!(err_empty.code, ErrorCode::ConfigInvalid);
}

#[test]
fn notify_invalid_toml_never_leaks_topic() {
    let dir = tempdir().unwrap();
    let profile_dir = dir.path().join("work");
    fs::create_dir_all(&profile_dir).unwrap();

    let secret_topic = "mae-deadbeef0123456789abcdef01234567";
    let secret_token = "tk_super_secret_token_98765";
    let notify_path = profile_dir.join("notify.toml");

    // Unterminated string on the topic line (line 3) must not leak the topic.
    let bad_topic_toml = format!(
        "enabled = true\nserver = \"https://ntfy.sh\"\ntopic = \"{secret_topic}\ndetail = \"minimal\"\n"
    );
    fs::write(&notify_path, bad_topic_toml).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&notify_path, fs::Permissions::from_mode(0o600)).unwrap();

    let err = load_or_init(&profile_dir, Profile::Work).unwrap_err();
    assert_eq!(err.code, ErrorCode::ConfigInvalid);
    assert_eq!(err.message, "invalid TOML in notify.toml (line 3)");
    assert!(!err.message.contains(secret_topic));
    assert!(!err.to_string().contains(secret_topic));

    // Unterminated string on the token line (line 4) must not leak either token or topic.
    let bad_token_toml = format!(
        "enabled = true\nserver = \"https://ntfy.sh\"\ntopic = \"{secret_topic}\"\ntoken = \"{secret_token}\n"
    );
    fs::write(&notify_path, bad_token_toml).unwrap();
    #[cfg(unix)]
    fs::set_permissions(&notify_path, fs::Permissions::from_mode(0o600)).unwrap();

    let err_tok = load_or_init(&profile_dir, Profile::Work).unwrap_err();
    assert_eq!(err_tok.code, ErrorCode::ConfigInvalid);
    assert_eq!(err_tok.message, "invalid TOML in notify.toml (line 4)");
    assert!(!err_tok.message.contains(secret_token));
    assert!(!err_tok.message.contains(secret_topic));
}
