use std::fs;
use std::path::PathBuf;

use maestro_core::{Allowlist, Profile, ProfileConfig, Theme};

fn profiles_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../profiles")
}

#[test]
fn profile_allowlist_theme_toml_parse_both_profiles() {
    for (dir_name, expected_profile) in [("work", Profile::Work), ("personal", Profile::Personal)] {
        let base = profiles_dir().join(dir_name);

        let profile_raw = fs::read_to_string(base.join("profile.toml")).unwrap();
        let profile_cfg = ProfileConfig::from_toml(&profile_raw).unwrap();
        assert_eq!(profile_cfg.name, expected_profile);

        let allowlist_raw = fs::read_to_string(base.join("allowlist.toml")).unwrap();
        let allowlist = Allowlist::from_toml(&allowlist_raw).unwrap();
        assert_eq!(allowlist.profile, expected_profile);
        assert!(!allowlist.binaries.is_empty());

        let theme_raw = fs::read_to_string(base.join("theme.toml")).unwrap();
        let theme = Theme::from_toml(&theme_raw).unwrap();
        assert!(!theme.accent.is_empty());
    }
}

#[test]
fn profile_assets_contain_no_secret_patterns() {
    let case_sensitive_patterns = [
        "sk-ant-",
        "sk-proj-",
        "ghp_",
        "gho_",
        "github_pat_",
        "AIza",
        "xoxb-",
        "xoxp-",
        "AKIA",
        "-----BEGIN",
    ];
    let case_insensitive_patterns = ["bearer ", "api_key", "apikey", "password", "secret"];

    for profile in ["work", "personal"] {
        let base = profiles_dir().join(profile);
        for file in [
            "profile.toml",
            "allowlist.toml",
            "theme.toml",
            "router.yaml",
        ] {
            let path = base.join(file);
            let content = fs::read_to_string(&path)
                .unwrap_or_else(|e| panic!("failed to read {}: {e}", path.display()));

            for pat in case_sensitive_patterns {
                assert!(
                    !content.contains(pat),
                    "{} matched secret pattern '{pat}'",
                    path.display()
                );
            }

            let lower = content.to_lowercase();
            for pat in case_insensitive_patterns {
                assert!(
                    !lower.contains(pat),
                    "{} matched secret pattern '{pat}'",
                    path.display()
                );
            }
        }
    }
}
