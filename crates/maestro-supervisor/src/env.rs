use std::env;
use std::path::Path;

use tokio::process::Command;

const DEFAULT_SAFE_PATH: &str = "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin";

/// Controls environment variables exposed to child processes spawned by [`crate::RealExecutor`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum EnvPolicy {
    /// Inherit the parent environment (used for LLM agents that require local login state).
    #[default]
    Inherit,
    /// Clear the environment and expose only a minimal safe baseline plus `extra` entries.
    Minimal { extra: Vec<(String, String)> },
}

impl EnvPolicy {
    /// Applies this policy to a [`tokio::process::Command`] before spawning.
    pub fn apply(&self, cmd: &mut Command) {
        match self {
            Self::Inherit => {}
            Self::Minimal { extra } => {
                cmd.env_clear();

                let raw_path = env::var("PATH").unwrap_or_default();
                cmd.env("PATH", sanitize_path(&raw_path));

                if let Ok(home) = env::var("HOME") {
                    if !home.is_empty() {
                        cmd.env("HOME", home);
                    }
                }
                if let Ok(lang) = env::var("LANG") {
                    if !lang.is_empty() {
                        cmd.env("LANG", lang);
                    }
                }

                cmd.env("TERM", "dumb");
                cmd.env("GIT_TERMINAL_PROMPT", "0");

                for (key, value) in extra {
                    cmd.env(key, value);
                }
            }
        }
    }
}

/// Strips empty and relative `PATH` entries, falling back to standard system directories if empty.
pub fn sanitize_path(raw: &str) -> String {
    let entries: Vec<&str> = raw
        .split(':')
        .filter(|entry| !entry.is_empty() && Path::new(entry).is_absolute())
        .collect();
    if entries.is_empty() {
        DEFAULT_SAFE_PATH.to_owned()
    } else {
        entries.join(":")
    }
}
