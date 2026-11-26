use std::fmt;
use std::sync::Arc;

use maestro_core::{ErrorCode, MaestroError, Notifier, NotifyEvent, Result};

use crate::config::{validate_server_url, NotifyConfig};
use crate::render::render;
use crate::topic::is_valid_topic;
use crate::transport::HttpTransport;

const MAX_ATTEMPTS: usize = 2;

pub fn subscribe_url(cfg: &NotifyConfig) -> String {
    format!("{}/{}", cfg.server.trim_end_matches('/'), cfg.topic)
}

pub struct NtfyNotifier {
    cfg: NotifyConfig,
    transport: Arc<dyn HttpTransport>,
}

impl NtfyNotifier {
    pub fn new(cfg: NotifyConfig, transport: Arc<dyn HttpTransport>) -> Self {
        Self { cfg, transport }
    }
}

impl fmt::Debug for NtfyNotifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NtfyNotifier")
            .field("cfg", &self.cfg)
            .finish()
    }
}

impl Notifier for NtfyNotifier {
    fn notify(&self, ev: &NotifyEvent) -> Result<()> {
        if !self.cfg.enabled {
            return Ok(());
        }

        let server = validate_server_url(&self.cfg.server)?;
        if !is_valid_topic(&self.cfg.topic) {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                "invalid ntfy topic",
            ));
        }

        let rendered = render(ev, self.cfg.detail);
        let url = format!("{server}/{}", self.cfg.topic);

        let mut headers: Vec<(String, String)> = rendered
            .headers()
            .into_iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        if let Some(token) = self.cfg.token() {
            headers.push(("Authorization".to_string(), format!("Bearer {token}")));
        }

        let mut last_err = None;
        for attempt in 0..MAX_ATTEMPTS {
            match self.transport.post(&url, &headers, &rendered.body) {
                Ok(status) if (200..300).contains(&status) => return Ok(()),
                Ok(status) if status >= 500 && attempt + 1 < MAX_ATTEMPTS => {
                    last_err = Some(MaestroError::new(
                        ErrorCode::Network,
                        format!("ntfy server returned HTTP {status}"),
                    ));
                }
                Ok(status) => {
                    return Err(MaestroError::new(
                        ErrorCode::Network,
                        format!("ntfy server returned HTTP {status}"),
                    ));
                }
                Err(err) if err.code == ErrorCode::Network && attempt + 1 < MAX_ATTEMPTS => {
                    last_err = Some(err);
                }
                Err(err) => return Err(err),
            }
        }

        Err(last_err.unwrap_or_else(|| {
            MaestroError::new(ErrorCode::Network, "ntfy delivery failed after retry")
        }))
    }
}
