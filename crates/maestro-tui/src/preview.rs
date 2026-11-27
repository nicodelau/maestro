use std::collections::BTreeMap;
use std::fs;
use std::path::{Component, Path, PathBuf};

use maestro_core::{JobId, ProjectId};

/// Provides sanitized artifact previews for the TUI approval panel.
pub trait ArtifactPreview: Send + Sync {
    fn preview(&self, job: &JobId, rel_path: &str, max_lines: usize) -> Option<Vec<String>>;
}

/// Filesystem-backed [`ArtifactPreview`] reading from `<repo_root>/.maestro/<job>/<rel_path>`.
#[derive(Debug, Clone, Default)]
pub struct RepoArtifactPreview {
    repo_roots: BTreeMap<ProjectId, PathBuf>,
    extra_roots: Vec<PathBuf>,
    fallback_root: Option<PathBuf>,
}

impl RepoArtifactPreview {
    pub fn new(repo_roots: BTreeMap<ProjectId, PathBuf>) -> Self {
        Self {
            repo_roots,
            extra_roots: Vec::new(),
            fallback_root: None,
        }
    }

    /// Registers additional repository roots (for non-primary repos of multi-repo projects, F5).
    pub fn with_extra_roots(mut self, extra_roots: Vec<PathBuf>) -> Self {
        self.extra_roots = extra_roots;
        self
    }

    pub fn for_single_repo(repo_root: impl Into<PathBuf>) -> Self {
        Self {
            repo_roots: BTreeMap::new(),
            extra_roots: Vec::new(),
            fallback_root: Some(repo_root.into()),
        }
    }

    fn candidate_roots(&self) -> Vec<&Path> {
        let mut roots: Vec<&Path> = self.repo_roots.values().map(PathBuf::as_path).collect();
        roots.extend(self.extra_roots.iter().map(PathBuf::as_path));
        if let Some(root) = &self.fallback_root {
            roots.push(root.as_path());
        }
        roots
    }
}

impl ArtifactPreview for RepoArtifactPreview {
    fn preview(&self, job: &JobId, rel_path: &str, max_lines: usize) -> Option<Vec<String>> {
        if !is_safe_rel_path(rel_path) {
            return None;
        }
        for root in self.candidate_roots() {
            let job_dir = root.join(".maestro").join(job.as_str());
            let Ok(canon_job_dir) = fs::canonicalize(&job_dir) else {
                continue;
            };
            let target = canon_job_dir.join(rel_path);
            let Ok(canon_target) = fs::canonicalize(&target) else {
                continue;
            };
            if !canon_target.starts_with(&canon_job_dir) {
                continue;
            }
            if let Ok(raw) = fs::read_to_string(&canon_target) {
                return Some(sanitize_preview_lines(&raw, max_lines));
            }
        }
        None
    }
}

fn is_safe_rel_path(rel_path: &str) -> bool {
    if rel_path.is_empty() {
        return false;
    }
    let path = Path::new(rel_path);
    !path.is_absolute() && path.components().all(|c| matches!(c, Component::Normal(_)))
}

/// Strips ANSI escape sequences and control characters, then caps to `max_lines`.
pub fn sanitize_preview_lines(raw: &str, max_lines: usize) -> Vec<String> {
    if max_lines == 0 {
        return Vec::new();
    }
    let stripped = strip_ansi(raw);
    stripped
        .lines()
        .take(max_lines)
        .map(sanitize_line_chars)
        .collect()
}

fn sanitize_line_chars(line: &str) -> String {
    line.chars()
        .filter(|&c| c == '\t' || (!c.is_control() && c != '\r'))
        .collect()
}

/// Strips ANSI CSI, OSC, and 2-byte ESC sequences from `input`.
pub fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();

    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                // CSI sequence: ESC [ ... <0x40..=0x7E>
                Some('[') => {
                    chars.next();
                    for next in chars.by_ref() {
                        if ('@'..='~').contains(&next) {
                            break;
                        }
                    }
                }
                // OSC sequence: ESC ] ... (BEL | ESC \)
                Some(']') => {
                    chars.next();
                    while let Some(next) = chars.next() {
                        if next == '\x07' {
                            break;
                        }
                        if next == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                // 2-byte ESC sequence
                Some(next) if ('@'..='_').contains(&next) => {
                    chars.next();
                }
                _ => {}
            }
        } else {
            out.push(c);
        }
    }

    out
}
