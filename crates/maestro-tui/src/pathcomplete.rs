use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use maestro_core::{is_sensitive_repo_path, ProjectId};

/// Maximum directory entries read during a single completion pass (§3, criterion 24).
pub const MAX_DIR_ENTRIES: usize = 2000;

/// Maximum candidates displayed simultaneously under a path input field (§3).
pub const MAX_VISIBLE_CANDIDATES: usize = 8;

/// Default timeout for background `read_dir` calls (spec 0004 E22).
pub const DEFAULT_READ_DIR_TIMEOUT: Duration = Duration::from_millis(300);

/// Metadata for a single directory entry returned by [`DirLister`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DirEntryInfo {
    pub name: String,
    pub is_dir: bool,
    pub is_git_root: bool,
    /// Canonical target when this entry is a symlink (used for sensitive-dir/allowlist checks).
    pub symlink_target: Option<PathBuf>,
}

impl DirEntryInfo {
    pub fn dir(name: impl Into<String>, is_git_root: bool) -> Self {
        Self {
            name: name.into(),
            is_dir: true,
            is_git_root,
            symlink_target: None,
        }
    }

    pub fn symlink_dir(
        name: impl Into<String>,
        is_git_root: bool,
        target: impl Into<PathBuf>,
    ) -> Self {
        Self {
            name: name.into(),
            is_dir: true,
            is_git_root,
            symlink_target: Some(target.into()),
        }
    }

    pub fn file(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            is_dir: false,
            is_git_root: false,
            symlink_target: None,
        }
    }
}

/// Result of probing a single directory path for existence and git-root metadata.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DirProbe {
    pub exists: bool,
    pub is_git_root: bool,
    pub branch: Option<String>,
    pub canonical_path: Option<PathBuf>,
}

/// Abstract directory listing interface for pure, testable path completion (§3, §11.6).
pub trait DirLister: Send + Sync {
    fn list(&self, dir: &Path) -> io::Result<Vec<DirEntryInfo>>;

    /// Lists at most `limit` entries, returning `(entries, had_more)`.
    ///
    /// Default delegates to [`Self::list`] and truncates to `limit`.
    fn list_limited(&self, dir: &Path, limit: usize) -> io::Result<(Vec<DirEntryInfo>, bool)> {
        let mut entries = self.list(dir)?;
        if entries.len() > limit {
            entries.truncate(limit);
            Ok((entries, true))
        } else {
            Ok((entries, false))
        }
    }

    /// Probes whether `dir` exists as a directory and whether it is a git root.
    fn probe_dir(&self, dir: &Path) -> DirProbe {
        default_probe_dir(self, dir)
    }
}

fn default_probe_dir<L: DirLister + ?Sized>(lister: &L, dir: &Path) -> DirProbe {
    if let (Some(parent), Some(name)) = (dir.parent(), dir.file_name().and_then(|s| s.to_str())) {
        if !parent.as_os_str().is_empty() {
            if let Ok((entries, _)) = lister.list_limited(parent, MAX_DIR_ENTRIES) {
                if let Some(hit) = entries.into_iter().find(|e| e.is_dir && e.name == name) {
                    return DirProbe {
                        exists: true,
                        is_git_root: hit.is_git_root,
                        branch: None,
                        canonical_path: hit.symlink_target,
                    };
                }
            }
        }
    }

    match lister.list_limited(dir, 1) {
        Ok((entries, _)) => {
            let has_git = entries.iter().any(|e| e.name == ".git");
            DirProbe {
                exists: true,
                is_git_root: has_git,
                branch: None,
                canonical_path: None,
            }
        }
        Err(_) => DirProbe::default(),
    }
}

/// Real filesystem [`DirLister`] executing `read_dir` on a background thread with a timeout (E22).
#[derive(Debug, Clone)]
pub struct ThreadedDirLister {
    pub timeout: Duration,
}

impl Default for ThreadedDirLister {
    fn default() -> Self {
        Self {
            timeout: DEFAULT_READ_DIR_TIMEOUT,
        }
    }
}

impl ThreadedDirLister {
    pub fn new(timeout: Duration) -> Self {
        Self { timeout }
    }
}

impl DirLister for ThreadedDirLister {
    fn list(&self, dir: &Path) -> io::Result<Vec<DirEntryInfo>> {
        let (entries, _) = self.list_limited(dir, MAX_DIR_ENTRIES)?;
        Ok(entries)
    }

    fn list_limited(&self, dir: &Path, limit: usize) -> io::Result<(Vec<DirEntryInfo>, bool)> {
        let dir_owned = dir.to_path_buf();
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("maestro-pathcomplete".to_owned())
            .spawn(move || {
                let res = read_dir_sync(&dir_owned, limit);
                let _ = tx.send(res);
            })?;

        match rx.recv_timeout(self.timeout) {
            Ok(res) => res,
            Err(RecvTimeoutError::Timeout) => {
                Err(io::Error::new(io::ErrorKind::TimedOut, "directorio lento"))
            }
            Err(RecvTimeoutError::Disconnected) => {
                Err(io::Error::other("read_dir worker disconnected"))
            }
        }
    }

    fn probe_dir(&self, dir: &Path) -> DirProbe {
        let Ok(meta) = fs::metadata(dir) else {
            return DirProbe::default();
        };
        if !meta.is_dir() {
            return DirProbe::default();
        }
        let git_marker = dir.join(".git");
        let is_git_root = git_marker.exists();
        let branch = if is_git_root {
            read_git_branch(&git_marker)
        } else {
            None
        };
        let canonical_path = fs::canonicalize(dir).ok();
        DirProbe {
            exists: true,
            is_git_root,
            branch,
            canonical_path,
        }
    }
}

fn read_dir_sync(dir: &Path, limit: usize) -> io::Result<(Vec<DirEntryInfo>, bool)> {
    let rd = fs::read_dir(dir)?;
    let mut out = Vec::new();
    let mut had_more = false;

    for entry_res in rd {
        let Ok(entry) = entry_res else {
            continue;
        };
        if out.len() >= limit {
            had_more = true;
            break;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        let path = entry.path();
        let is_dir = fs::metadata(&path).is_ok_and(|m| m.is_dir());
        let is_git_root = is_dir && path.join(".git").exists();
        let symlink_target = if entry.file_type().is_ok_and(|ft| ft.is_symlink()) {
            fs::canonicalize(&path).ok()
        } else {
            None
        };
        out.push(DirEntryInfo {
            name,
            is_dir,
            is_git_root,
            symlink_target,
        });
    }

    Ok((out, had_more))
}

fn read_git_branch(git_marker: &Path) -> Option<String> {
    let head_path = if git_marker.is_dir() {
        git_marker.join("HEAD")
    } else if git_marker.is_file() {
        let raw = fs::read_to_string(git_marker).ok()?;
        let gitdir = raw.trim().strip_prefix("gitdir:")?.trim();
        let p = PathBuf::from(gitdir);
        let resolved = if p.is_absolute() {
            p
        } else {
            git_marker.parent()?.join(p)
        };
        resolved.join("HEAD")
    } else {
        return None;
    };

    let head = fs::read_to_string(head_path).ok()?;
    let trimmed = head.trim();
    trimmed
        .strip_prefix("ref: refs/heads/")
        .map(str::to_owned)
        .filter(|b| !b.is_empty())
}

/// A single directory completion candidate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub name: String,
    pub display_path: String,
    pub is_git_root: bool,
    pub in_allowlist: bool,
}

/// Validation status displayed under a repository path field (§3).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum PathStatus {
    #[default]
    Empty,
    Sensitive,
    NotFound,
    GitRoot {
        branch: Option<String>,
    },
    InsideGitRepo {
        git_root_display: String,
    },
    NotGitRepo,
}

impl PathStatus {
    pub fn label(&self) -> Option<String> {
        match self {
            Self::Empty => None,
            Self::Sensitive => Some("✗ directorio sensible".to_owned()),
            Self::NotFound => Some("✗ no existe".to_owned()),
            Self::GitRoot { branch: Some(b) } => Some(format!("✓ raíz git (rama {b})")),
            Self::GitRoot { branch: None } => Some("✓ raíz git".to_owned()),
            Self::InsideGitRepo { git_root_display } => Some(format!(
                "✗ no es raíz git — la raíz es {git_root_display} (Tab para usarla)"
            )),
            Self::NotGitRepo => Some("✗ no es raíz git".to_owned()),
        }
    }
}

/// Stateful cycling cursor preserved across consecutive `Tab` / `Shift-Tab` presses.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CompletionState {
    candidates: Vec<Candidate>,
    selected: Option<usize>,
    last_output: Option<String>,
}

impl CompletionState {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.candidates.clear();
        self.selected = None;
        self.last_output = None;
    }

    fn is_active_for(&self, input: &str) -> bool {
        !self.candidates.is_empty() && self.last_output.as_deref() == Some(input)
    }
}

/// Output of a single path completion invocation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Completion {
    pub value: String,
    pub candidates: Vec<Candidate>,
    pub selected: Option<usize>,
    pub message: Option<String>,
    pub too_many: bool,
    pub status: PathStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CycleDirection {
    Forward,
    Backward,
}

/// Extracts the allowlist base directory prefix before the first `*` (spec 0004 E22).
pub fn allowlist_base(pattern: &str) -> String {
    let trimmed = pattern.trim();
    trimmed.split('*').next().unwrap_or(trimmed).to_owned()
}

/// Computes the display status for `input` without modifying it.
pub fn inspect_path(input: &str, fs: &dyn DirLister, home: Option<&Path>) -> PathStatus {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return PathStatus::Empty;
    }
    let used_tilde = trimmed == "~" || trimmed.starts_with("~/");
    let expanded = normalize_lexical(&expand_tilde(trimmed, home));
    if is_sensitive_repo_path(&expanded, home) {
        return PathStatus::Sensitive;
    }

    let probe = fs.probe_dir(&expanded);
    if let Some(canon) = &probe.canonical_path {
        if is_sensitive_repo_path(canon, home) {
            return PathStatus::Sensitive;
        }
    }
    if !probe.exists {
        return PathStatus::NotFound;
    }
    if probe.is_git_root {
        return PathStatus::GitRoot {
            branch: probe.branch,
        };
    }

    if let Some((root_display, _)) = find_ancestor_git_root(&expanded, fs, home, used_tilde) {
        return PathStatus::InsideGitRepo {
            git_root_display: root_display,
        };
    }

    PathStatus::NotGitRepo
}

/// Forward `Tab` path completion (spec 0004 §3, §11.6, E22).
pub fn complete(
    input: &str,
    state: &mut CompletionState,
    fs: &dyn DirLister,
    home: Option<&Path>,
    allow_bases: &[String],
) -> Completion {
    complete_with_direction(input, state, fs, home, allow_bases, CycleDirection::Forward)
}

/// Backward `Shift-Tab` path completion cycling through candidates (§2.5, §3, E16).
pub fn complete_prev(
    input: &str,
    state: &mut CompletionState,
    fs: &dyn DirLister,
    home: Option<&Path>,
    allow_bases: &[String],
) -> Completion {
    complete_with_direction(
        input,
        state,
        fs,
        home,
        allow_bases,
        CycleDirection::Backward,
    )
}

fn complete_with_direction(
    input: &str,
    state: &mut CompletionState,
    fs: &dyn DirLister,
    home: Option<&Path>,
    allow_bases: &[String],
    direction: CycleDirection,
) -> Completion {
    if state.is_active_for(input) {
        let len = state.candidates.len();
        let next_idx = match (state.selected, direction) {
            (None, CycleDirection::Forward) => 0,
            (None, CycleDirection::Backward) => len - 1,
            (Some(cur), CycleDirection::Forward) => (cur + 1) % len,
            (Some(cur), CycleDirection::Backward) => {
                if cur == 0 {
                    len - 1
                } else {
                    cur - 1
                }
            }
        };
        let cand = &state.candidates[next_idx];
        let val = cand.display_path.clone();
        let status = candidate_status(cand, fs, home);
        state.selected = Some(next_idx);
        state.last_output = Some(val.clone());
        return Completion {
            value: val,
            candidates: state.candidates.clone(),
            selected: Some(next_idx),
            message: None,
            too_many: false,
            status,
        };
    }

    state.reset();

    if input.trim().is_empty() {
        return complete_empty_from_allowlist(state, fs, home, allow_bases, direction);
    }

    if input == "~" {
        if home.is_some() {
            let val = "~/".to_owned();
            return Completion {
                value: val.clone(),
                candidates: Vec::new(),
                selected: None,
                message: None,
                too_many: false,
                status: inspect_path(&val, fs, home),
            };
        }
        return Completion {
            value: input.to_owned(),
            candidates: Vec::new(),
            selected: None,
            message: Some("sin coincidencias".to_owned()),
            too_many: false,
            status: PathStatus::NotFound,
        };
    }

    let used_tilde = input.starts_with("~/");
    let expanded_input = normalize_lexical(&expand_tilde(input, home));
    if expanded_input != Path::new("/") && is_sensitive_repo_path(&expanded_input, home) {
        return Completion {
            value: input.to_owned(),
            candidates: Vec::new(),
            selected: None,
            message: Some("directorio sensible".to_owned()),
            too_many: false,
            status: PathStatus::Sensitive,
        };
    }

    let (display_dir, prefix) = match input.rfind('/') {
        Some(idx) => (&input[..=idx], &input[idx + 1..]),
        None => ("", input),
    };
    let search_dir = if display_dir.is_empty() {
        PathBuf::from(".")
    } else {
        normalize_lexical(&expand_tilde(display_dir, home))
    };

    let (entries, had_more) = match fs.list_limited(&search_dir, MAX_DIR_ENTRIES) {
        Ok(res) => res,
        Err(err) if err.kind() == io::ErrorKind::TimedOut => {
            return Completion {
                value: input.to_owned(),
                candidates: Vec::new(),
                selected: None,
                message: Some("directorio lento".to_owned()),
                too_many: false,
                status: PathStatus::Empty,
            };
        }
        Err(_) => {
            return Completion {
                value: input.to_owned(),
                candidates: Vec::new(),
                selected: None,
                message: Some("sin coincidencias".to_owned()),
                too_many: false,
                status: PathStatus::NotFound,
            };
        }
    };

    // If not truncated and `input` is an existing directory inside a git repo, Tab adopts git root.
    if !had_more {
        let exact_non_git_dir = if prefix.is_empty() {
            let probe = probe_without_relisting(&search_dir, fs);
            probe.exists && !probe.is_git_root
        } else {
            entries
                .iter()
                .any(|e| e.is_dir && e.name == prefix && !e.is_git_root)
        };
        if exact_non_git_dir {
            if let Some((git_root_display, branch)) =
                find_ancestor_git_root(&expanded_input, fs, home, used_tilde)
            {
                return Completion {
                    value: git_root_display,
                    candidates: Vec::new(),
                    selected: None,
                    message: None,
                    too_many: false,
                    status: PathStatus::GitRoot { branch },
                };
            }
        }
    }

    let allow_hidden = prefix.starts_with('.');
    let eligible: Vec<&DirEntryInfo> = entries
        .iter()
        .filter(|e| {
            if !e.is_dir {
                return false;
            }
            if e.name.starts_with('.') && !allow_hidden {
                return false;
            }
            let full = normalize_lexical(&search_dir.join(&e.name));
            if is_sensitive_repo_path(&full, home) {
                return false;
            }
            if let Some(target) = &e.symlink_target {
                if is_sensitive_repo_path(target, home) {
                    return false;
                }
            }
            true
        })
        .collect();

    let mut matched: Vec<&DirEntryInfo> = eligible
        .iter()
        .copied()
        .filter(|e| e.name.starts_with(prefix))
        .collect();

    if matched.is_empty() && !prefix.is_empty() {
        let lower_prefix = prefix.to_lowercase();
        matched = eligible
            .into_iter()
            .filter(|e| e.name.to_lowercase().starts_with(&lower_prefix))
            .collect();
    }

    matched.sort_by(|a, b| a.name.cmp(&b.name));

    let candidates: Vec<Candidate> = matched
        .into_iter()
        .map(|e| {
            let display_path = format!("{display_dir}{}/", e.name);
            let full = normalize_lexical(&search_dir.join(&e.name));
            let in_allowlist = is_candidate_in_allowlist(
                &full,
                e.symlink_target.as_deref(),
                e.is_git_root,
                home,
                allow_bases,
            );
            Candidate {
                name: e.name.clone(),
                display_path,
                is_git_root: e.is_git_root,
                in_allowlist,
            }
        })
        .collect();

    if had_more {
        return Completion {
            value: input.to_owned(),
            candidates,
            selected: None,
            message: Some("demasiados, seguí escribiendo".to_owned()),
            too_many: true,
            status: PathStatus::NotGitRepo,
        };
    }

    apply_candidates(input, candidates, state, fs, home, direction)
}

fn complete_empty_from_allowlist(
    state: &mut CompletionState,
    fs: &dyn DirLister,
    home: Option<&Path>,
    allow_bases: &[String],
    direction: CycleDirection,
) -> Completion {
    let mut seen = Vec::new();
    let mut candidates = Vec::new();

    for raw in allow_bases {
        let base = allowlist_base(raw);
        if base.is_empty() {
            continue;
        }
        let display_path = if raw.contains('*') || base.ends_with('/') {
            base.clone()
        } else {
            format!("{base}/")
        };
        if seen.contains(&display_path) {
            continue;
        }
        let expanded = normalize_lexical(&expand_tilde(&display_path, home));
        if is_sensitive_repo_path(&expanded, home) {
            continue;
        }
        seen.push(display_path.clone());
        let probe = fs.probe_dir(&expanded);
        candidates.push(Candidate {
            name: display_path.clone(),
            display_path,
            is_git_root: probe.is_git_root,
            in_allowlist: true,
        });
    }

    candidates.sort_by(|a, b| a.display_path.cmp(&b.display_path));
    apply_candidates("", candidates, state, fs, home, direction)
}

fn apply_candidates(
    input: &str,
    candidates: Vec<Candidate>,
    state: &mut CompletionState,
    fs: &dyn DirLister,
    home: Option<&Path>,
    direction: CycleDirection,
) -> Completion {
    if candidates.is_empty() {
        return Completion {
            value: input.to_owned(),
            candidates: Vec::new(),
            selected: None,
            message: Some("sin coincidencias".to_owned()),
            too_many: false,
            status: if input.trim().is_empty() {
                PathStatus::Empty
            } else {
                PathStatus::NotFound
            },
        };
    }

    if candidates.len() == 1 {
        let val = candidates[0].display_path.clone();
        let status = candidate_status(&candidates[0], fs, home);
        return Completion {
            value: val,
            candidates,
            selected: Some(0),
            message: None,
            too_many: false,
            status,
        };
    }

    let paths: Vec<&str> = candidates.iter().map(|c| c.display_path.as_str()).collect();
    let lcp = longest_common_prefix(&paths);
    if direction == CycleDirection::Forward && lcp.chars().count() > input.chars().count() {
        state.candidates = candidates.clone();
        state.selected = None;
        state.last_output = Some(lcp.clone());
        return Completion {
            value: lcp,
            candidates,
            selected: None,
            message: None,
            too_many: false,
            status: PathStatus::NotFound,
        };
    }

    let idx = match direction {
        CycleDirection::Forward => 0,
        CycleDirection::Backward => candidates.len() - 1,
    };
    let val = candidates[idx].display_path.clone();
    let status = candidate_status(&candidates[idx], fs, home);
    state.candidates = candidates.clone();
    state.selected = Some(idx);
    state.last_output = Some(val.clone());

    Completion {
        value: val,
        candidates,
        selected: Some(idx),
        message: None,
        too_many: false,
        status,
    }
}

fn candidate_status(cand: &Candidate, fs: &dyn DirLister, home: Option<&Path>) -> PathStatus {
    if cand.is_git_root {
        let expanded = normalize_lexical(&expand_tilde(&cand.display_path, home));
        let branch = fs.probe_dir(&expanded).branch;
        return PathStatus::GitRoot { branch };
    }
    let expanded = normalize_lexical(&expand_tilde(&cand.display_path, home));
    let used_tilde = cand.display_path.starts_with("~/");
    if let Some((root_display, _)) = find_ancestor_git_root(&expanded, fs, home, used_tilde) {
        return PathStatus::InsideGitRepo {
            git_root_display: root_display,
        };
    }
    PathStatus::NotGitRepo
}

fn probe_without_relisting(dir: &Path, fs: &dyn DirLister) -> DirProbe {
    if let (Some(parent), Some(name)) = (dir.parent(), dir.file_name().and_then(|s| s.to_str())) {
        if !parent.as_os_str().is_empty() {
            if let Ok((entries, _)) = fs.list_limited(parent, MAX_DIR_ENTRIES) {
                if let Some(hit) = entries.into_iter().find(|e| e.is_dir && e.name == name) {
                    return DirProbe {
                        exists: true,
                        is_git_root: hit.is_git_root,
                        branch: None,
                        canonical_path: hit.symlink_target,
                    };
                }
            }
        }
    }
    DirProbe {
        exists: true,
        is_git_root: false,
        branch: None,
        canonical_path: None,
    }
}

fn find_ancestor_git_root(
    start: &Path,
    fs: &dyn DirLister,
    home: Option<&Path>,
    prefer_tilde: bool,
) -> Option<(String, Option<String>)> {
    let mut cur = start.parent();
    while let Some(dir) = cur {
        if dir.as_os_str().is_empty() || is_sensitive_repo_path(dir, home) {
            break;
        }
        let probe = fs.probe_dir(dir);
        if probe.exists && probe.is_git_root {
            let display = if prefer_tilde {
                contract_tilde(dir, home)
            } else {
                dir.to_string_lossy().into_owned()
            };
            return Some((display, probe.branch));
        }
        cur = dir.parent();
    }
    None
}

fn is_candidate_in_allowlist(
    cand_lexical: &Path,
    symlink_target: Option<&Path>,
    is_git_root: bool,
    home: Option<&Path>,
    allow_bases: &[String],
) -> bool {
    if allow_bases.is_empty() {
        return false;
    }
    let lex_ok = path_matches_allow_bases(cand_lexical, is_git_root, home, allow_bases);
    if !lex_ok {
        return false;
    }
    if let Some(target) = symlink_target {
        let target_norm = normalize_lexical(target);
        return path_matches_allow_bases(&target_norm, is_git_root, home, allow_bases);
    }
    true
}

fn path_matches_allow_bases(
    cand: &Path,
    is_git_root: bool,
    home: Option<&Path>,
    allow_bases: &[String],
) -> bool {
    let cand_str = cand.to_string_lossy();
    let cand_trimmed = cand_str.trim_end_matches('/');

    allow_bases.iter().any(|pattern| {
        let trimmed = pattern.trim();
        if trimmed.is_empty() {
            return false;
        }
        let has_glob = trimmed.contains('*') || trimmed.contains('?');
        if has_glob {
            let pat_norm = normalize_lexical(&expand_tilde(trimmed, home));
            let pat_str = pat_norm.to_string_lossy();
            if glob_match(&pat_str, cand_trimmed) {
                return true;
            }
            if is_git_root {
                return false;
            }
            let base_raw = allowlist_base(trimmed);
            let base_norm = normalize_lexical(&expand_tilde(&base_raw, home));
            let base_str = base_norm.to_string_lossy();
            let base_trimmed = base_str.trim_end_matches('/');
            cand_trimmed == base_trimmed
                || base_trimmed
                    .strip_prefix(cand_trimmed)
                    .is_some_and(|rest| rest.starts_with('/'))
        } else {
            let base_norm = normalize_lexical(&expand_tilde(trimmed, home));
            let base_str = base_norm.to_string_lossy();
            let base_trimmed = base_str.trim_end_matches('/');
            let under_base = cand_trimmed
                .strip_prefix(base_trimmed)
                .is_some_and(|rest| rest.starts_with('/'));
            under_base
                || (!is_git_root
                    && (cand_trimmed == base_trimmed
                        || base_trimmed
                            .strip_prefix(cand_trimmed)
                            .is_some_and(|rest| rest.starts_with('/'))))
        }
    })
}

fn longest_common_prefix(items: &[&str]) -> String {
    let Some(first) = items.first() else {
        return String::new();
    };
    let mut prefix: Vec<char> = first.chars().collect();
    for item in &items[1..] {
        let mut matched = 0usize;
        for (a, b) in prefix.iter().zip(item.chars()) {
            if *a == b {
                matched += 1;
            } else {
                break;
            }
        }
        prefix.truncate(matched);
        if prefix.is_empty() {
            break;
        }
    }
    prefix.into_iter().collect()
}

fn expand_tilde(raw: &str, home: Option<&Path>) -> PathBuf {
    if raw == "~" {
        return home.map_or_else(|| PathBuf::from("~"), Path::to_path_buf);
    }
    if let Some(rest) = raw.strip_prefix("~/") {
        return home.map_or_else(|| PathBuf::from(raw), |h| h.join(rest));
    }
    PathBuf::from(raw)
}

fn contract_tilde(path: &Path, home: Option<&Path>) -> String {
    if let Some(h) = home {
        let h_norm = normalize_lexical(h);
        if path == h_norm {
            return "~".to_owned();
        }
        if let Ok(rest) = path.strip_prefix(&h_norm) {
            return format!("~/{}", rest.to_string_lossy());
        }
    }
    path.to_string_lossy().into_owned()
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

fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let pn = p.len();
    let tn = t.len();

    let mut dp = vec![vec![false; tn + 1]; pn + 1];
    dp[pn][tn] = true;

    for i in (0..pn).rev() {
        let is_double_star = p[i] == '*' && i + 1 < pn && p[i + 1] == '*';
        for j in (0..=tn).rev() {
            dp[i][j] = if is_double_star {
                dp[i + 2][j] || (j < tn && dp[i][j + 1])
            } else if p[i] == '*' {
                dp[i + 1][j] || (j < tn && t[j] != '/' && dp[i][j + 1])
            } else if p[i] == '?' {
                j < tn && t[j] != '/' && dp[i + 1][j + 1]
            } else {
                j < tn && p[i] == t[j] && dp[i + 1][j + 1]
            };
        }
    }

    dp[0][0]
}

/// Converts a folder or repo name into a valid lowercase slug (`[a-z0-9-]`).
pub fn slugify_name(raw: &str) -> String {
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in raw.chars() {
        let lower = ch.to_ascii_lowercase();
        if lower.is_ascii_lowercase() || lower.is_ascii_digit() {
            out.push(lower);
            prev_dash = false;
        } else if !out.is_empty() && !prev_dash {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    out
}

fn folder_name_from_path(path: &str) -> Option<&str> {
    let trimmed = path.trim().trim_end_matches(['/', '\\']);
    if trimmed.is_empty() || trimmed == "~" || trimmed == "." || trimmed == ".." {
        return None;
    }
    let last = trimmed.rsplit(['/', '\\']).next()?;
    if last.is_empty() || last == "~" || last == "." || last == ".." {
        None
    } else {
        Some(last)
    }
}

const FRONT_SUFFIXES: &[&str] = &["-frontend", "-front", "-web", "-ui", "-app"];
const BACK_SUFFIXES: &[&str] = &["-backend", "-server", "-back", "-api"];

/// Suggests a repo role/name from a folder path without colliding with `existing` (§3, criterion 22).
pub fn suggest_repo_name(path: &str, existing: &[String]) -> Option<String> {
    let folder = folder_name_from_path(path)?;
    let slug = slugify_name(folder);
    if slug.is_empty() {
        return None;
    }

    let base = if FRONT_SUFFIXES
        .iter()
        .any(|sfx| slug.ends_with(sfx) && slug.len() > sfx.len())
    {
        "front".to_owned()
    } else if BACK_SUFFIXES
        .iter()
        .any(|sfx| slug.ends_with(sfx) && slug.len() > sfx.len())
    {
        "back".to_owned()
    } else {
        truncate_slug(&slug, 31)
    };

    if base.is_empty() {
        return None;
    }

    if !existing.iter().any(|e| e == &base) {
        return Some(base);
    }

    for n in 2u32..1000 {
        let suffix = format!("-{n}");
        let max_base = 31usize.saturating_sub(suffix.len());
        let prefix = truncate_slug(&base, max_base);
        let candidate = format!("{prefix}{suffix}");
        if !existing.iter().any(|e| e == &candidate) {
            return Some(candidate);
        }
    }
    None
}

/// Suggests a project id from the first repo path by stripping known role suffixes (§3, criterion 22).
pub fn suggest_project_id(first_repo_path: &str) -> Option<String> {
    let folder = folder_name_from_path(first_repo_path)?;
    let slug = slugify_name(folder);
    if slug.is_empty() {
        return None;
    }

    let mut stripped = slug.as_str();
    for sfx in FRONT_SUFFIXES.iter().chain(BACK_SUFFIXES.iter()) {
        if let Some(stem) = stripped.strip_suffix(sfx) {
            if !stem.is_empty() {
                stripped = stem;
                break;
            }
        }
    }

    let candidate = truncate_slug(stripped, 63);
    if ProjectId::new(&candidate).is_ok() {
        Some(candidate)
    } else {
        None
    }
}

fn truncate_slug(slug: &str, max_len: usize) -> String {
    let mut s: String = slug.chars().take(max_len).collect();
    while s.ends_with('-') {
        s.pop();
    }
    s
}
