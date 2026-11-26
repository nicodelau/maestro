use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::Duration;

use maestro_core::{ErrorCode, MaestroError, Result};

const UREQ_TIMEOUT_SECS: u64 = 5;

pub trait HttpTransport: Send + Sync {
    fn post(&self, url: &str, headers: &[(String, String)], body: &str) -> Result<u16>;
}

#[derive(Debug, Clone)]
pub struct UreqTransport {
    agent: ureq::Agent,
}

impl UreqTransport {
    pub fn new() -> Self {
        let agent = ureq::AgentBuilder::new()
            .timeout(Duration::from_secs(UREQ_TIMEOUT_SECS))
            .build();
        Self { agent }
    }
}

impl Default for UreqTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl HttpTransport for UreqTransport {
    fn post(&self, url: &str, headers: &[(String, String)], body: &str) -> Result<u16> {
        let mut req = self.agent.post(url);
        for (key, value) in headers {
            req = req.set(key, value);
        }

        match req.send_string(body) {
            Ok(resp) => Ok(resp.status()),
            Err(ureq::Error::Status(code, _)) => Ok(code),
            Err(ureq::Error::Transport(err)) => Err(MaestroError::new(
                ErrorCode::Network,
                format!("ntfy HTTP transport error: {:?}", err.kind()),
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecordedRequest {
    pub url: String,
    pub headers: Vec<(String, String)>,
    pub body: String,
}

#[derive(Debug, Default)]
pub struct RecordingTransport {
    requests: Mutex<Vec<RecordedRequest>>,
    responses: Mutex<VecDeque<Result<u16>>>,
}

impl RecordingTransport {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn with_responses(responses: Vec<Result<u16>>) -> Self {
        Self {
            requests: Mutex::new(Vec::new()),
            responses: Mutex::new(VecDeque::from(responses)),
        }
    }

    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.requests
            .lock()
            .map(|guard| guard.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
    }
}

impl HttpTransport for RecordingTransport {
    fn post(&self, url: &str, headers: &[(String, String)], body: &str) -> Result<u16> {
        let mut reqs = self
            .requests
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        reqs.push(RecordedRequest {
            url: url.to_string(),
            headers: headers.to_vec(),
            body: body.to_string(),
        });
        drop(reqs);

        let mut resps = self
            .responses
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        resps.pop_front().unwrap_or(Ok(200))
    }
}
