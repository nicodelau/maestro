use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use maestro_tui::pathcomplete::{
    allowlist_base, complete, complete_prev, inspect_path, suggest_project_id, suggest_repo_name,
    CompletionState, DirEntryInfo, DirLister, PathStatus, ThreadedDirLister, MAX_DIR_ENTRIES,
};
use tempfile::tempdir;

#[derive(Default)]
struct MockFs {
    dirs: BTreeMap<PathBuf, Vec<DirEntryInfo>>,
    list_calls: AtomicUsize,
    entries_returned: AtomicUsize,
}

impl MockFs {
    fn with_dir(mut self, path: &str, entries: Vec<DirEntryInfo>) -> Self {
        self.dirs.insert(PathBuf::from(path), entries);
        self
    }
}

impl DirLister for MockFs {
    fn list(&self, dir: &Path) -> io::Result<Vec<DirEntryInfo>> {
        self.list_calls.fetch_add(1, Ordering::SeqCst);
        match self.dirs.get(dir) {
            Some(entries) => {
                self.entries_returned
                    .fetch_add(entries.len(), Ordering::SeqCst);
                Ok(entries.clone())
            }
            None => Err(io::Error::new(io::ErrorKind::NotFound, "not found")),
        }
    }
}

struct CountingLimitedFs {
    total: usize,
    read_count: AtomicUsize,
}

impl DirLister for CountingLimitedFs {
    fn list(&self, _dir: &Path) -> io::Result<Vec<DirEntryInfo>> {
        let mut out = Vec::with_capacity(self.total);
        for i in 0..self.total {
            self.read_count.fetch_add(1, Ordering::SeqCst);
            out.push(DirEntryInfo::dir(format!("dir-{i:04}"), false));
        }
        Ok(out)
    }

    fn list_limited(&self, _dir: &Path, limit: usize) -> io::Result<(Vec<DirEntryInfo>, bool)> {
        let mut out = Vec::with_capacity(limit.min(self.total));
        let mut had_more = false;
        for i in 0..self.total {
            if out.len() == limit {
                had_more = true;
                break;
            }
            self.read_count.fetch_add(1, Ordering::SeqCst);
            out.push(DirEntryInfo::dir(format!("dir-{i:04}"), false));
        }
        Ok((out, had_more))
    }
}

struct SlowFs;

impl DirLister for SlowFs {
    fn list(&self, _dir: &Path) -> io::Result<Vec<DirEntryInfo>> {
        Err(io::Error::new(io::ErrorKind::TimedOut, "directorio lento"))
    }
}

/// Criterion 17: `~/Doc` + Tab completes to `~/Documents/`, keeping `~` visible.
#[test]
fn criterion_17_tilde_preserved_on_completion() {
    let fs = MockFs::default()
        .with_dir(
            "/home/user",
            vec![
                DirEntryInfo::dir("Documents", false),
                DirEntryInfo::dir("Downloads", false),
                DirEntryInfo::file("Doctor.txt"),
            ],
        )
        .with_dir(
            "/home/user/Documents",
            vec![DirEntryInfo::dir("Github", false)],
        );
    let home = Path::new("/home/user");
    let allow = vec!["~/code/*".to_owned()];
    let mut state = CompletionState::new();

    let comp = complete("~/Doc", &mut state, &fs, Some(home), &allow);
    assert_eq!(comp.value, "~/Documents/");
    assert!(comp.value.starts_with("~/"));
    assert_eq!(comp.candidates.len(), 1);
    assert_eq!(comp.candidates[0].display_path, "~/Documents/");

    // Case-insensitive fallback when case-sensitive finds nothing.
    let mut state2 = CompletionState::new();
    let comp_ci = complete("~/doc", &mut state2, &fs, Some(home), &allow);
    assert_eq!(comp_ci.value, "~/Documents/");
}

/// Criterion 18: multiple candidates -> first Tab extends common prefix, next Tabs cycle,
/// Shift-Tab cycles backwards.
#[test]
fn criterion_18_common_prefix_then_cycle_and_shift_tab() {
    let fs = MockFs::default().with_dir(
        "~/code",
        vec![
            DirEntryInfo::dir("tienda-web", true),
            DirEntryInfo::dir("tienda-api", true),
            DirEntryInfo::dir("tienda-docs", false),
            DirEntryInfo::dir("other-repo", true),
        ],
    );
    let home = Path::new("/home/user");
    let allow = vec!["~/code/*".to_owned()];
    let mut state = CompletionState::new();

    // First Tab extends to longest common prefix `~/code/tienda-`.
    let c1 = complete("~/code/ti", &mut state, &fs, Some(home), &allow);
    assert_eq!(c1.value, "~/code/tienda-");
    assert_eq!(c1.candidates.len(), 3);
    assert_eq!(c1.selected, None);

    // Next Tabs cycle alphabetically: tienda-api, tienda-docs, tienda-web, wrap.
    let c2 = complete(&c1.value, &mut state, &fs, Some(home), &allow);
    assert_eq!(c2.value, "~/code/tienda-api/");
    assert_eq!(c2.selected, Some(0));

    let c3 = complete(&c2.value, &mut state, &fs, Some(home), &allow);
    assert_eq!(c3.value, "~/code/tienda-docs/");
    assert_eq!(c3.selected, Some(1));

    let c4 = complete(&c3.value, &mut state, &fs, Some(home), &allow);
    assert_eq!(c4.value, "~/code/tienda-web/");
    assert_eq!(c4.selected, Some(2));

    // Shift-Tab cycles backwards.
    let b1 = complete_prev(&c4.value, &mut state, &fs, Some(home), &allow);
    assert_eq!(b1.value, "~/code/tienda-docs/");
    assert_eq!(b1.selected, Some(1));

    let b2 = complete_prev(&b1.value, &mut state, &fs, Some(home), &allow);
    assert_eq!(b2.value, "~/code/tienda-api/");
    assert_eq!(b2.selected, Some(0));

    // Zero candidates keeps input unchanged and reports "sin coincidencias".
    let mut empty_state = CompletionState::new();
    let none = complete(
        "~/code/zzz",
        &mut empty_state,
        &fs,
        Some(home),
        &allow,
    );
    assert_eq!(none.value, "~/code/zzz");
    assert!(none.candidates.is_empty());
    assert_eq!(none.message.as_deref(), Some("sin coincidencias"));
}

/// Criterion 19: directories only, hidden dirs only when prefix starts with `.`,
/// sensitive directories (and symlinks to them) never offered.
#[test]
fn criterion_19_dirs_only_hidden_only_with_dot_and_never_sensitive() {
    let fs = MockFs::default()
        .with_dir(
            "/home/user",
            vec![
                DirEntryInfo::dir(".ssh", false),
                DirEntryInfo::dir(".gnupg", false),
                DirEntryInfo::dir(".aws", false),
                DirEntryInfo::dir(".config", false),
                DirEntryInfo::dir("Projects", false),
                DirEntryInfo::symlink_dir("link-to-ssh", false, "/home/user/.ssh"),
                DirEntryInfo::symlink_dir("link-to-etc", false, "/etc"),
                DirEntryInfo::symlink_dir("link-to-proj", true, "/home/user/Projects/app"),
                DirEntryInfo::file("notes.md"),
            ],
        )
        .with_dir(
            "/",
            vec![
                DirEntryInfo::dir("etc", false),
                DirEntryInfo::dir("home", false),
                DirEntryInfo::dir("tmp", false),
            ],
        );
    let home = Path::new("/home/user");
    let allow = vec!["~/Projects/*".to_owned()];

    // Empty prefix in `~/`: excludes files, excludes hidden, excludes symlinks to sensitive dirs.
    let mut state = CompletionState::new();
    let c = complete("~/", &mut state, &fs, Some(home), &allow);
    let names: Vec<&str> = c.candidates.iter().map(|x| x.name.as_str()).collect();
    assert!(names.contains(&"Projects"));
    assert!(names.contains(&"link-to-proj"));
    assert!(!names.contains(&"notes.md"));
    assert!(!names.contains(&".config"));
    assert!(!names.contains(&".ssh"));
    assert!(!names.contains(&"link-to-ssh"));
    assert!(!names.contains(&"link-to-etc"));

    // Dot prefix `~/.`: shows `.config`, still NEVER shows `.ssh`, `.gnupg`, `.aws`.
    let mut dot_state = CompletionState::new();
    let dot = complete("~/.", &mut dot_state, &fs, Some(home), &allow);
    let dot_names: Vec<&str> = dot.candidates.iter().map(|x| x.name.as_str()).collect();
    assert_eq!(dot_names, vec![".config"]);
    assert_eq!(dot.value, "~/.config/");

    // Root `/`: never offers `/etc`.
    let mut root_state = CompletionState::new();
    let root = complete("/", &mut root_state, &fs, Some(home), &allow);
    let root_names: Vec<&str> = root.candidates.iter().map(|x| x.name.as_str()).collect();
    assert!(root_names.contains(&"home"));
    assert!(root_names.contains(&"tmp"));
    assert!(!root_names.contains(&"etc"));
}

/// Criterion 20: candidates carry `is_git_root` (`● git`) and `in_allowlist` (`fuera de allowlist`).
#[test]
fn criterion_20_git_root_and_allowlist_marks() {
    let fs = MockFs::default()
        .with_dir(
            "~/code",
            vec![
                DirEntryInfo::dir("tienda-api", true),
                DirEntryInfo::dir("plain-folder", false),
            ],
        )
        .with_dir(
            "/home/user/Other",
            vec![DirEntryInfo::dir("rogue-repo", true)],
        );
    let home = Path::new("/home/user");
    let allow = vec!["~/code/*".to_owned()];

    let mut st1 = CompletionState::new();
    let c1 = complete("~/code/", &mut st1, &fs, Some(home), &allow);
    assert_eq!(c1.candidates.len(), 2);
    let plain = c1
        .candidates
        .iter()
        .find(|x| x.name == "plain-folder")
        .unwrap();
    let api = c1
        .candidates
        .iter()
        .find(|x| x.name == "tienda-api")
        .unwrap();
    assert!(!plain.is_git_root);
    assert!(plain.in_allowlist);
    assert!(api.is_git_root);
    assert!(api.in_allowlist);

    let mut st2 = CompletionState::new();
    let c2 = complete("~/Other/", &mut st2, &fs, Some(home), &allow);
    assert_eq!(c2.candidates.len(), 1);
    assert!(c2.candidates[0].is_git_root);
    assert!(!c2.candidates[0].in_allowlist);
}

/// Criterion 21: a path inside a git repo offers its git root and Tab adopts it.
#[test]
fn criterion_21_inside_git_repo_suggests_git_root_and_tab_applies_it() {
    let fs = MockFs::default()
        .with_dir(
            "~/code",
            vec![DirEntryInfo::dir("tienda-api", true)],
        )
        .with_dir(
            "~/code/tienda-api",
            vec![DirEntryInfo::dir("src", false)],
        )
        .with_dir(
            "~/code/tienda-api/src",
            vec![DirEntryInfo::dir("handlers", false)],
        );
    let home = Path::new("/home/user");
    let allow = vec!["~/code/*".to_owned()];

    let status = inspect_path("~/code/tienda-api/src", &fs, Some(home));
    assert_eq!(
        status,
        PathStatus::InsideGitRepo {
            git_root_display: "~/code/tienda-api".to_owned(),
        }
    );
    let label = status.label().unwrap();
    assert!(label.contains("~/code/tienda-api"));
    assert!(label.contains("Tab para usarla"));

    let mut state = CompletionState::new();
    let comp = complete(
        "~/code/tienda-api/src",
        &mut state,
        &fs,
        Some(home),
        &allow,
    );
    assert_eq!(comp.value, "~/code/tienda-api");
    assert!(matches!(comp.status, PathStatus::GitRoot { .. }));

    assert_eq!(
        inspect_path("~/.ssh", &fs, Some(home)),
        PathStatus::Sensitive
    );
    assert_eq!(
        inspect_path("~/code/does-not-exist", &fs, Some(home)),
        PathStatus::NotFound
    );
}

/// Criterion 22: role/name and project id suggestions from folder name, with collision suffix.
#[test]
fn criterion_22_repo_name_and_project_id_suggestions() {
    assert_eq!(
        suggest_repo_name("~/code/tienda-api", &[]),
        Some("back".to_owned())
    );
    assert_eq!(
        suggest_repo_name("~/code/tienda-backend/", &[]),
        Some("back".to_owned())
    );
    assert_eq!(
        suggest_repo_name("~/code/tienda-server", &[]),
        Some("back".to_owned())
    );
    assert_eq!(
        suggest_repo_name("~/code/tienda-web", &["back".to_owned()]),
        Some("front".to_owned())
    );
    assert_eq!(
        suggest_repo_name("~/code/tienda-frontend", &[]),
        Some("front".to_owned())
    );
    assert_eq!(
        suggest_repo_name("~/code/tienda-ui", &[]),
        Some("front".to_owned())
    );
    assert_eq!(
        suggest_repo_name("~/code/tienda-app", &[]),
        Some("front".to_owned())
    );
    assert_eq!(
        suggest_repo_name("~/code/contratos", &[]),
        Some("contratos".to_owned())
    );
    // Collision appends -2, then -3.
    assert_eq!(
        suggest_repo_name("~/code/other-api", &["back".to_owned()]),
        Some("back-2".to_owned())
    );
    assert_eq!(
        suggest_repo_name(
            "~/code/third-api",
            &["back".to_owned(), "back-2".to_owned()]
        ),
        Some("back-3".to_owned())
    );

    assert_eq!(
        suggest_project_id("~/code/tienda-api"),
        Some("tienda".to_owned())
    );
    assert_eq!(
        suggest_project_id("~/code/mi-portal-frontend/"),
        Some("mi-portal".to_owned())
    );
    assert_eq!(
        suggest_project_id("~/Projects/maestro"),
        Some("maestro".to_owned())
    );
}

/// Criterion 23 + E22: empty field Tab offers allowlist bases (prefix before first `*`).
#[test]
fn criterion_23_empty_field_offers_allowlist_bases() {
    assert_eq!(
        allowlist_base("~/code/*"),
        "~/code/"
    );
    assert_eq!(
        allowlist_base("~/code/**"),
        "~/code/"
    );
    assert_eq!(allowlist_base("~/Projects/foo*"), "~/Projects/foo");

    let fs = MockFs::default();
    let home = Path::new("/home/user");

    // Single allowlist base completes immediately.
    let mut st1 = CompletionState::new();
    let c1 = complete(
        "",
        &mut st1,
        &fs,
        Some(home),
        &["~/code/*".to_owned()],
    );
    assert_eq!(c1.value, "~/code/");
    assert_eq!(c1.candidates.len(), 1);
    assert!(c1.candidates[0].in_allowlist);

    // Multiple allowlist bases extend common prefix then cycle.
    let mut st2 = CompletionState::new();
    let bases = vec!["~/Projects/*".to_owned(), "~/Work/*".to_owned()];
    let m1 = complete("", &mut st2, &fs, Some(home), &bases);
    assert_eq!(m1.value, "~/");
    assert_eq!(m1.candidates.len(), 2);
}

/// Criterion 24: `complete()` reads at most 2000 entries and shows "demasiados" if there are more.
#[test]
fn criterion_24_caps_at_2000_entries_and_shows_demasiados() {
    let fs = CountingLimitedFs {
        total: 2500,
        read_count: AtomicUsize::new(0),
    };
    let home = Path::new("/home/user");
    let allow = vec!["~/Big/*".to_owned()];
    let mut state = CompletionState::new();

    let comp = complete("~/Big/dir-0000", &mut state, &fs, Some(home), &allow);
    assert!(
        fs.read_count.load(Ordering::SeqCst) <= MAX_DIR_ENTRIES,
        "read_count exceeded 2000: {}",
        fs.read_count.load(Ordering::SeqCst)
    );
    assert!(comp.too_many);
    assert!(
        comp.message
            .as_deref()
            .is_some_and(|m| m.contains("demasiados")),
        "expected 'demasiados' message, got: {:?}",
        comp.message
    );
    // Must not falsely auto-complete when truncated.
    assert_eq!(comp.value, "~/Big/dir-0000");

    // Also verify default `list()` fallback truncates >2000 entries.
    let mut many = Vec::with_capacity(2005);
    for i in 0..2005 {
        many.push(DirEntryInfo::dir(format!("d{i:04}"), false));
    }
    let mock = MockFs::default().with_dir("/home/user/Huge", many);
    let mut st2 = CompletionState::new();
    let comp2 = complete("~/Huge/", &mut st2, &mock, Some(home), &allow);
    assert!(comp2.too_many);
    assert!(comp2
        .message
        .as_deref()
        .is_some_and(|m| m.contains("demasiados")));
}

/// E22: timeout returns "directorio lento" and ThreadedDirLister lists real directories.
#[test]
fn e22_slow_directory_timeout_and_threaded_lister() {
    let home = Path::new("/home/user");
    let mut state = CompletionState::new();
    let comp = complete("~/Slow/", &mut state, &SlowFs, Some(home), &[]);
    assert_eq!(comp.value, "~/Slow/");
    assert_eq!(comp.message.as_deref(), Some("directorio lento"));

    let tmp = tempdir().unwrap();
    let repo = tmp.path().join("tienda-api");
    fs::create_dir_all(repo.join(".git")).unwrap();
    fs::write(repo.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::create_dir_all(tmp.path().join("plain-dir")).unwrap();
    fs::write(tmp.path().join("readme.txt"), "hi").unwrap();

    let lister = ThreadedDirLister::new(Duration::from_millis(300));
    let (entries, had_more) = lister.list_limited(tmp.path(), MAX_DIR_ENTRIES).unwrap();
    assert!(!had_more);
    assert!(entries
        .iter()
        .any(|e| e.name == "tienda-api" && e.is_dir && e.is_git_root));
    assert!(entries
        .iter()
        .any(|e| e.name == "plain-dir" && e.is_dir && !e.is_git_root));
    assert!(entries.iter().any(|e| e.name == "readme.txt" && !e.is_dir));

    let status = inspect_path(repo.to_str().unwrap(), &lister, None);
    assert_eq!(
        status,
        PathStatus::GitRoot {
            branch: Some("main".to_owned()),
        }
    );
}
