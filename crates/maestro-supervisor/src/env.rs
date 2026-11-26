use std::env;
use std::fs;
use std::path::{Component, Path, PathBuf};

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
        self.apply_with_cwd(cmd, None);
    }

    /// Applies this policy to a [`tokio::process::Command`], also stripping `PATH` entries inside `cwd`.
    pub fn apply_with_cwd(&self, cmd: &mut Command, cwd: Option<&Path>) {
        match self {
            Self::Inherit => {}
            Self::Minimal { extra } => {
                cmd.env_clear();

                let raw_path = env::var("PATH").unwrap_or_default();
                cmd.env("PATH", sanitize_path_excluding(&raw_path, cwd));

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
    sanitize_path_excluding(raw, None)
}

/// Strips empty, relative, and in-repo (`excluded_root`) `PATH` entries, falling back safely if empty.
pub fn sanitize_path_excluding(raw: &str, excluded_root: Option<&Path>) -> String {
    let canon_root = excluded_root
        .filter(|p| !p.as_os_str().is_empty())
        .map(|p| fs::canonicalize(p).unwrap_or_else(|_| normalize_lexical(p)))
        .filter(|p| p.parent().is_some());

    let entries: Vec<&str> = raw
        .split(':')
        .filter(|entry| {
            if entry.is_empty() {
                return false;
            }
            let dir = Path::new(entry);
            if !dir.is_absolute() {
                return false;
            }
            if let Some(root) = &canon_root {
                let resolved = fs::canonicalize(dir).unwrap_or_else(|_| normalize_lexical(dir));
                if resolved.starts_with(root) {
                    return false;
                }
            }
            true
        })
        .collect();
    if entries.is_empty() {
        DEFAULT_SAFE_PATH.to_owned()
    } else {
        entries.join(":")
    }
}

fn normalize_lexical(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(_)) => {
                    out.pop();
                }
                Some(Component::RootDir | Component::Prefix(_)) => {}
                _ => out.push(comp),
            },
            other => out.push(other),
        }
    }
    out
}
