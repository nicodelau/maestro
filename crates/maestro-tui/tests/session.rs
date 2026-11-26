use std::fs;

use maestro_core::{ErrorCode, Profile, ProjectId};
use maestro_tui::{load_session, save_session, Session, SESSION_VERSION};
use tempfile::tempdir;

#[test]
fn session_roundtrip_preserves_tabs_order_active_last() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("session.json");

    let t1 = ProjectId::new("maestro").unwrap();
    let t2 = ProjectId::new("blog").unwrap();
    let t3 = ProjectId::new("api").unwrap();
    let known = vec![t1.clone(), t2.clone(), t3.clone()];

    let session = Session {
        version: SESSION_VERSION,
        profile: Profile::Personal,
        tabs: vec![t3.clone(), t1.clone(), t2.clone()],
        active: Some(t1.clone()),
        last: Some(t3.clone()),
        zoom: true,
    };

    save_session(&path, &session).unwrap();
    let (loaded, warnings) = load_session(&path, Profile::Personal, &known).unwrap();
    assert!(warnings.is_empty());
    assert_eq!(loaded, session);
}

#[test]
fn session_missing_or_corrupt_defaults_and_backs_up() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("session.json");

    let t1 = ProjectId::new("maestro").unwrap();
    let t2 = ProjectId::new("blog").unwrap();
    let known = vec![t1.clone(), t2.clone()];

    let (missing_loaded, missing_warnings) =
        load_session(&path, Profile::Personal, &known).unwrap();
    assert!(missing_warnings.is_empty());
    assert_eq!(missing_loaded.tabs, known);
    assert_eq!(missing_loaded.active, Some(t1.clone()));

    fs::write(&path, "{not valid json!!!").unwrap();
    let (corrupt_loaded, corrupt_warnings) =
        load_session(&path, Profile::Personal, &known).unwrap();
    assert_eq!(corrupt_warnings.len(), 1);
    assert_eq!(corrupt_loaded.tabs, known);
    assert!(!path.exists());

    let backups: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.file_name()
                .to_string_lossy()
                .starts_with("session.json.corrupt-")
        })
        .collect();
    assert_eq!(backups.len(), 1);
}

#[test]
fn session_of_other_profile_is_profile_mismatch() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("session.json");

    let t1 = ProjectId::new("maestro").unwrap();
    let session = Session {
        version: SESSION_VERSION,
        profile: Profile::Work,
        tabs: vec![t1.clone()],
        active: Some(t1.clone()),
        last: None,
        zoom: false,
    };
    save_session(&path, &session).unwrap();

    let err = load_session(&path, Profile::Personal, &[t1]).unwrap_err();
    assert_eq!(err.code, ErrorCode::ProfileMismatch);
}

#[test]
fn session_drops_unknown_tabs_and_writes_atomically() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("session.json");

    let t1 = ProjectId::new("maestro").unwrap();
    let t2 = ProjectId::new("blog").unwrap();
    let gone = ProjectId::new("deleted-proj").unwrap();

    let session = Session {
        version: SESSION_VERSION,
        profile: Profile::Personal,
        tabs: vec![gone.clone(), t1.clone(), t2.clone()],
        active: Some(gone),
        last: Some(t2.clone()),
        zoom: false,
    };
    save_session(&path, &session).unwrap();

    let left_tmp: Vec<_> = fs::read_dir(dir.path())
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.file_name().to_string_lossy().contains(".tmp-"))
        .collect();
    assert!(left_tmp.is_empty());

    let (loaded, warnings) =
        load_session(&path, Profile::Personal, &[t1.clone(), t2.clone()]).unwrap();
    assert_eq!(loaded.tabs, vec![t1.clone(), t2.clone()]);
    assert_eq!(loaded.active, Some(t1));
    assert!(warnings.iter().any(|w| w.contains("deleted-proj")));
}
