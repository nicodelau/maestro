use std::fs;
use std::path::Path;

use maestro_core::{
    AgyLimits, ClaudeLimits, ErrorCode, Profile, ProfileConfig, ProjectBudget, ProjectConfig,
    ProjectMemory, ProjectNotify,
};

#[test]
fn profile_from_str_accepts_only_work_and_personal() {
    assert_eq!("work".parse::<Profile>().expect("work"), Profile::Work);
    assert_eq!(
        "personal".parse::<Profile>().expect("personal"),
        Profile::Personal
    );

    for invalid in [
        "",
        "WORK",
        "Work",
        "Personal",
        "PERSONAL",
        " work",
        "personal ",
        "prod",
        "default",
        "work-personal",
    ] {
        let err = invalid
            .parse::<Profile>()
            .expect_err("must reject invalid profile");
        assert_eq!(err.code, ErrorCode::ConfigInvalid);
    }
}

#[test]
fn profile_config_rejects_agy_max_procs_above_3() {
    let valid_toml = r#"
name = "personal"
accent = "teal"
ntfy_topic_prefix = "personal-"

[agy]
max_procs = 3
max_agy_per_project = 2
print_timeout_grace_secs = 10

[claude]
max_procs = 1
"#;
    let parsed = ProfileConfig::from_toml(valid_toml).expect("valid profile.toml");
    assert_eq!(parsed.name, Profile::Personal);
    assert_eq!(parsed.agy.max_procs, 3);
    assert_eq!(parsed.agy.max_agy_per_project, 2);
    assert_eq!(parsed.claude.max_procs, 1);

    let above_cap_toml = r#"
name = "personal"
accent = "teal"
ntfy_topic_prefix = "personal-"

[agy]
max_procs = 4
max_agy_per_project = 2
print_timeout_grace_secs = 10

[claude]
max_procs = 1
"#;
    let err = ProfileConfig::from_toml(above_cap_toml).expect_err("max_procs > 3 must fail");
    assert_eq!(err.code, ErrorCode::ConfigInvalid);

    let zero_cap = ProfileConfig {
        name: Profile::Work,
        accent: "amber".to_owned(),
        agy: AgyLimits {
            max_procs: 0,
            max_agy_per_project: 1,
            print_timeout_grace_secs: 10,
        },
        claude: ClaudeLimits::default(),
        ntfy_topic_prefix: "work-".to_owned(),
    };
    assert_eq!(
        zero_cap.validate().expect_err("max_procs == 0").code,
        ErrorCode::ConfigInvalid
    );
}

#[test]
fn project_config_rejects_max_agy_per_project_above_max_procs() {
    let invalid_profile = ProfileConfig {
        name: Profile::Personal,
        accent: "teal".to_owned(),
        agy: AgyLimits {
            max_procs: 2,
            max_agy_per_project: 3,
            print_timeout_grace_secs: 10,
        },
        claude: ClaudeLimits::default(),
        ntfy_topic_prefix: "personal-".to_owned(),
    };
    assert_eq!(
        invalid_profile
            .validate()
            .expect_err("profile max_agy_per_project > max_procs")
            .code,
        ErrorCode::ConfigInvalid
    );

    let profile_max_two = ProfileConfig {
        name: Profile::Personal,
        accent: "teal".to_owned(),
        agy: AgyLimits {
            max_procs: 2,
            max_agy_per_project: 2,
            print_timeout_grace_secs: 10,
        },
        claude: ClaudeLimits::default(),
        ntfy_topic_prefix: "personal-".to_owned(),
    };
    profile_max_two.validate().expect("valid profile");

    let project_yaml_3 = r#"
id: maestro
name: maestro
profile: personal
repo: ~/Projects/maestro
router:
  limits: { max_agy_per_project: 3 }
"#;
    let project_3 = ProjectConfig::from_yaml(project_yaml_3).expect("valid standalone <= 3");
    let err = project_3
        .validate_against_profile(&profile_max_two)
        .expect_err("project max_agy_per_project (3) > profile max_procs (2)");
    assert_eq!(err.code, ErrorCode::ConfigInvalid);

    let project_yaml_4 = r#"
id: maestro
name: maestro
profile: personal
repo: ~/Projects/maestro
router:
  limits: { max_agy_per_project: 4 }
"#;
    let err_cap = ProjectConfig::from_yaml(project_yaml_4)
        .expect_err("project max_agy_per_project > hard cap 3");
    assert_eq!(err_cap.code, ErrorCode::ConfigInvalid);

    let project_yaml_2 = r#"
id: maestro
name: maestro
profile: personal
repo: ~/Projects/maestro
router:
  limits: { max_agy_per_project: 2 }
"#;
    let project_2 = ProjectConfig::from_yaml(project_yaml_2).expect("valid project yaml");
    project_2
        .validate_against_profile(&profile_max_two)
        .expect("2 <= 2 should pass");
}

#[test]
fn project_config_parses_repo_example() {
    let example_path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("projects")
        .join("examples")
        .join("maestro.yaml");
    let raw = fs::read_to_string(&example_path).expect("read projects/examples/maestro.yaml");
    let project = ProjectConfig::from_yaml(&raw).expect("parse projects/examples/maestro.yaml");

    assert_eq!(project.id.as_str(), "maestro");
    assert_eq!(project.name, "maestro");
    assert_eq!(project.profile, Profile::Personal);
    assert_eq!(project.repo.as_deref(), Some("~/Projects/maestro"));
    assert_eq!(project.default_branch, "main");
    assert_eq!(project.workflows, ["ticket-to-pr"]);
    assert_eq!(
        project.router_max_agy_per_project().expect("router limit"),
        Some(2)
    );
    assert_eq!(project.mcp, ["context7"]);
    assert_eq!(
        project.budget,
        Some(ProjectBudget {
            tokens_per_day: Some(200_000),
        })
    );
    assert_eq!(
        project.memory,
        Some(ProjectMemory {
            notion_topic: Some("maestro".to_owned()),
        })
    );
    assert_eq!(
        project.notify,
        Some(ProjectNotify {
            ntfy_topic: Some("personal-maestro".to_owned()),
        })
    );
    assert_eq!(project.layout, "default");
}
