#[allow(dead_code)]
#[path = "../src/paths.rs"]
mod paths;

#[allow(dead_code)]
#[path = "../src/notify_cmd.rs"]
mod notify_cmd;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::sync::Arc;

use maestro_core::{ErrorCode, MaestroError, Profile};
use maestro_notify::{load_or_init, subscribe_url, RecordingTransport};
use tempfile::tempdir;

use crate::notify_cmd::run_notify_test;
use crate::paths::ConfigPaths;

fn isolated_paths(root: &Path, profile: Profile) -> ConfigPaths {
    ConfigPaths::from_xdg(
        Some(&root.join("xdg-config")),
        Some(&root.join("xdg-state")),
        Some(&root.join("home")),
        profile,
    )
    .expect("isolated XDG paths should resolve")
}

#[test]
fn notify_test_sends_one_and_prints_subscribe_url_to_stdout_only() {
    let dir = tempdir().unwrap();
    let paths = isolated_paths(dir.path(), Profile::Personal);
    let transport = Arc::new(RecordingTransport::new());

    let out = run_notify_test(&paths, Profile::Personal, transport.clone());
    assert_eq!(out.exit_code, 0, "stderr: {}", out.stderr);

    let cfg = load_or_init(&paths.config_root, Profile::Personal).unwrap();
    let expected_url = subscribe_url(&cfg);

    let requests = transport.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].url, expected_url);
    assert!(requests[0].body.contains("maestro personal: prueba ok"));
    assert!(!requests[0].body.contains(&cfg.topic));
    let headers = &requests[0].headers;
    assert!(headers
        .iter()
        .any(|(k, v)| k == "Title" && v == "maestro - personal"));
    assert!(headers
        .iter()
        .any(|(k, v)| k == "Priority" && v == "default"));

    // Subscribe URL goes exclusively to stdout, never stderr or the SQLite event log.
    assert!(out.stdout.contains(&expected_url));
    assert!(out.stderr.is_empty());
    assert!(!out.stderr.contains(&cfg.topic));
    assert!(!paths.sqlite_db().exists());

    // Transport error exits with 1 and redacts topic from stderr.
    let err_transport = Arc::new(RecordingTransport::with_responses(vec![
        Err(MaestroError::new(
            ErrorCode::Network,
            format!("post failed for {expected_url}"),
        )),
        Err(MaestroError::new(
            ErrorCode::Network,
            format!("post failed for {expected_url}"),
        )),
    ]));
    let fail_out = run_notify_test(&paths, Profile::Personal, err_transport);
    assert_eq!(fail_out.exit_code, 1);
    assert!(fail_out.stdout.is_empty());
    assert!(!fail_out.stderr.contains(&cfg.topic));

    // Overly open permissions (0644) on notify.toml fail with CONFIG_INVALID (exit 1) and send nothing.
    let notify_file = paths.config_root.join("notify.toml");
    fs::set_permissions(&notify_file, fs::Permissions::from_mode(0o644)).unwrap();

    let open_transport = Arc::new(RecordingTransport::new());
    let open_out = run_notify_test(&paths, Profile::Personal, open_transport.clone());
    assert_eq!(open_out.exit_code, 1);
    assert!(open_out.stdout.is_empty());
    assert!(open_out.stderr.contains("chmod 600"));
    assert!(!open_out.stderr.contains(&cfg.topic));
    assert!(open_transport.requests().is_empty());
}
