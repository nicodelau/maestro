use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};

use maestro_adapters::fixtures::load_manifest;

fn fixtures_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures")
}

fn collect_files(dir: &Path, root: &Path, out: &mut BTreeSet<String>) {
    let entries = fs::read_dir(dir).expect("read_dir fixtures");
    for entry in entries {
        let entry = entry.expect("dir entry");
        let path = entry.path();
        if path.is_dir() {
            collect_files(&path, root, out);
        } else {
            let rel = path
                .strip_prefix(root)
                .expect("strip prefix")
                .to_string_lossy()
                .replace('\\', "/");
            if rel != "manifest.toml" {
                out.insert(rel);
            }
        }
    }
}

#[test]
fn manifest_lists_every_fixture_file_and_marks_synthetic() {
    let root = fixtures_root();
    let manifest = load_manifest(&root).expect("load_manifest should succeed");
    assert!(
        !manifest.entries().is_empty(),
        "manifest must contain fixtures"
    );

    let mut referenced = BTreeSet::new();
    for entry in manifest.entries() {
        let stdout_path = root.join(&entry.stdout);
        assert!(
            stdout_path.is_file(),
            "missing stdout fixture '{}'",
            stdout_path.display()
        );
        referenced.insert(entry.stdout.clone());

        if let Some(stderr_rel) = &entry.stderr {
            let stderr_path = root.join(stderr_rel);
            assert!(
                stderr_path.is_file(),
                "missing stderr fixture '{}'",
                stderr_path.display()
            );
            referenced.insert(stderr_rel.clone());
        }

        let is_synthetic_path = entry.stdout.starts_with("synthetic/");
        assert_eq!(
            entry.synthetic, is_synthetic_path,
            "fixture '{}' synthetic flag mismatch with path '{}'",
            entry.id, entry.stdout
        );
    }

    let mut on_disk = BTreeSet::new();
    collect_files(&root, &root, &mut on_disk);

    assert_eq!(
        referenced, on_disk,
        "manifest.toml must list every fixture file on disk and no extras"
    );
}
