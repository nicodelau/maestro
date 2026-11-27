use std::io::{Read as _, Write as _};
use std::net::TcpListener;
use std::sync::Arc;
use std::thread;

use maestro_core::{
    ErrorCode, JobId, MaestroError, Notifier, NotifyEvent, NotifyKind, Profile, ProjectId, StepId,
};
use maestro_notify::{
    subscribe_url, Detail, NotifyConfig, NtfyNotifier, RecordingTransport, UreqTransport,
};

fn sample_event(kind: NotifyKind) -> NotifyEvent {
    NotifyEvent {
        kind,
        profile: Profile::Personal,
        project: ProjectId::new("maestro").unwrap(),
        workflow: "hello-e2e".to_string(),
        job: JobId::new("j20261126-081500-3fa9").unwrap(),
        step: Some(StepId::new("summarize").unwrap()),
        code: Some(ErrorCode::QuotaExhausted),
        approval_id: None,
        tokens_total: Some(4200),
        ticket: None,
    }
}

fn sample_config(server: &str) -> NotifyConfig {
    NotifyConfig::new(
        true,
        server,
        "mae-0123456789abcdef0123456789abcdef",
        Detail::Minimal,
        None,
    )
}

#[test]
fn ntfy_posts_server_topic_with_title_priority_headers() {
    let transport = Arc::new(RecordingTransport::new());
    let cfg = sample_config("https://ntfy.sh");
    let notifier = NtfyNotifier::new(cfg.clone(), transport.clone());

    let ev = sample_event(NotifyKind::Fallback);
    notifier.notify(&ev).unwrap();

    let reqs = transport.requests();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].url, subscribe_url(&cfg));
    assert!(reqs[0]
        .headers
        .contains(&("Title".to_string(), "maestro - personal".to_string())));
    assert!(reqs[0]
        .headers
        .contains(&("Priority".to_string(), "high".to_string())));
    assert!(reqs[0]
        .headers
        .iter()
        .any(|(k, v)| k == "Tags" && !v.is_empty()));
    assert!(reqs[0].body.contains("fallback claude→agy en summarize"));
}

#[test]
fn transport_error_is_network_after_one_retry() {
    let transport = Arc::new(RecordingTransport::with_responses(vec![
        Err(MaestroError::new(ErrorCode::Network, "connection reset")),
        Err(MaestroError::new(ErrorCode::Network, "still down")),
    ]));
    let notifier = NtfyNotifier::new(sample_config("https://ntfy.sh"), transport.clone());

    let err = notifier
        .notify(&sample_event(NotifyKind::Test))
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Network);
    assert_eq!(transport.requests().len(), 2, "must retry exactly once");
}

#[test]
fn token_sent_as_bearer_never_in_debug() {
    let secret_token = "tk_super_secret_value_12345";
    let cfg = sample_config("https://ntfy.sh").with_token(secret_token);

    let cfg_debug = format!("{cfg:?}");
    assert!(!cfg_debug.contains(secret_token));
    assert!(!cfg_debug.contains(&cfg.topic));
    assert!(cfg_debug.contains("***"));

    let transport = Arc::new(RecordingTransport::new());
    let notifier = NtfyNotifier::new(cfg, transport.clone());
    let notifier_debug = format!("{notifier:?}");
    assert!(!notifier_debug.contains(secret_token));

    notifier.notify(&sample_event(NotifyKind::Test)).unwrap();
    let reqs = transport.requests();
    assert_eq!(reqs.len(), 1);
    assert!(reqs[0].headers.contains(&(
        "Authorization".to_string(),
        format!("Bearer {secret_token}")
    )));
}

#[test]
fn ureq_transport_against_loopback_sink() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = listener.local_addr().unwrap();

    let handle = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .unwrap();
        let mut raw = Vec::new();
        let mut buf = [0u8; 1024];
        let mut expected_total: Option<usize> = None;
        loop {
            let n = stream.read(&mut buf).unwrap();
            if n == 0 {
                break;
            }
            raw.extend_from_slice(&buf[..n]);
            if expected_total.is_none() {
                if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                    let header_end = pos + 4;
                    let headers_str = String::from_utf8_lossy(&raw[..header_end]);
                    let content_len = headers_str
                        .lines()
                        .find_map(|line| {
                            let (k, v) = line.split_once(':')?;
                            if k.eq_ignore_ascii_case("content-length") {
                                v.trim().parse::<usize>().ok()
                            } else {
                                None
                            }
                        })
                        .unwrap_or(0);
                    expected_total = Some(header_end + content_len);
                }
            }
            if let Some(total) = expected_total {
                if raw.len() >= total {
                    break;
                }
            }
        }
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
            .unwrap();
        String::from_utf8_lossy(&raw).to_string()
    });

    let cfg = sample_config(&format!("http://{addr}"));
    let notifier = NtfyNotifier::new(cfg, Arc::new(UreqTransport::new()));
    notifier.notify(&sample_event(NotifyKind::Test)).unwrap();

    let raw_req = handle.join().unwrap();
    assert!(raw_req.starts_with("POST /mae-0123456789abcdef0123456789abcdef "));
    let lower = raw_req.to_ascii_lowercase();
    assert!(lower.contains("title: maestro - personal"));
    assert!(lower.contains("priority: default"));
    assert!(raw_req.contains("maestro personal: prueba ok"));
}

#[test]
fn disabled_config_sends_nothing() {
    let mut cfg = sample_config("https://ntfy.sh");
    cfg.enabled = false;
    let transport = Arc::new(RecordingTransport::new());
    let notifier = NtfyNotifier::new(cfg, transport.clone());

    notifier.notify(&sample_event(NotifyKind::JobDone)).unwrap();
    assert!(transport.requests().is_empty());
}
