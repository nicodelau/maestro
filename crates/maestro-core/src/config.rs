use std::collections::HashSet;
use std::fmt;
use std::path::{Path, PathBuf};

use serde::de::{self, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};

use crate::error::{ErrorCode, MaestroError, Result};
use crate::guard::normalize_lexical;
use crate::ids::ProjectId;
use crate::profile::Profile;

pub const MAX_AGY_PROCS_HARD_CAP: u8 = 3;
pub const MAX_PROJECT_REPOS: usize = 8;

const ALL_REPOS_EDITABLE_ERR: &str = "todos los repos son editables (0004 §11)";

#[allow(clippy::trivially_copy_pass_by_ref)]
fn is_false(b: &bool) -> bool {
    !*b
}

fn default_agy_max_procs() -> u8 {
    MAX_AGY_PROCS_HARD_CAP
}

fn default_max_agy_per_project() -> u8 {
    2
}

fn default_print_timeout_grace_secs() -> u32 {
    10
}

fn default_claude_max_procs() -> u8 {
    1
}

fn default_branch() -> String {
    "main".to_owned()
}

fn default_layout() -> String {
    "default".to_owned()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgyLimits {
    #[serde(default = "default_agy_max_procs")]
    pub max_procs: u8,
    #[serde(default = "default_max_agy_per_project")]
    pub max_agy_per_project: u8,
    #[serde(default = "default_print_timeout_grace_secs")]
    pub print_timeout_grace_secs: u32,
}

impl Default for AgyLimits {
    fn default() -> Self {
        Self {
            max_procs: default_agy_max_procs(),
            max_agy_per_project: default_max_agy_per_project(),
            print_timeout_grace_secs: default_print_timeout_grace_secs(),
        }
    }
}

impl AgyLimits {
    pub fn validate(&self) -> Result<()> {
        if !(1..=MAX_AGY_PROCS_HARD_CAP).contains(&self.max_procs) {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "agy.max_procs must be between 1 and {MAX_AGY_PROCS_HARD_CAP}, got {}",
                    self.max_procs
                ),
            ));
        }
        if !(1..=self.max_procs).contains(&self.max_agy_per_project) {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!(
                    "agy.max_agy_per_project ({}) must be between 1 and agy.max_procs ({})",
                    self.max_agy_per_project, self.max_procs
                ),
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaudeLimits {
    #[serde(default = "default_claude_max_procs")]
    pub max_procs: u8,
}

impl Default for ClaudeLimits {
    fn default() -> Self {
        Self {
            max_procs: default_claude_max_procs(),
        }
    }
}

impl ClaudeLimits {
    pub fn validate(&self) -> Result<()> {
        if self.max_procs == 0 {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                "claude.max_procs must be at least 1",
            ));
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProfileConfig {
    pub name: Profile,
    pub accent: String,
    #[serde(default)]
    pub agy: AgyLimits,
    #[serde(default)]
    pub claude: ClaudeLimits,
    pub ntfy_topic_prefix: String,
}

impl ProfileConfig {
    pub fn from_toml(raw: &str) -> Result<Self> {
        let cfg: Self = toml::from_str(raw).map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("failed to parse profile.toml: {err}"),
            )
        })?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn validate(&self) -> Result<()> {
        if self.accent.trim().is_empty() {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                "profile accent must not be empty",
            ));
        }
        if self.ntfy_topic_prefix.trim().is_empty() {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                "profile ntfy_topic_prefix must not be empty",
            ));
        }
        self.agy.validate()?;
        self.claude.validate()?;
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Allowlist {
    pub profile: Profile,
    #[serde(default)]
    pub binaries: Vec<String>,
    #[serde(default)]
    pub mcp: Vec<String>,
    #[serde(default)]
    pub repos: Vec<String>,
    #[serde(default)]
    pub workflow_dirs: Vec<String>,
}

impl Allowlist {
    pub fn from_toml(raw: &str) -> Result<Self> {
        toml::from_str(raw).map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("failed to parse allowlist.toml: {err}"),
            )
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ThemeIcons {
    pub running: String,
    pub approval: String,
    pub failed: String,
    pub done: String,
    pub idle: String,
}

impl Default for ThemeIcons {
    fn default() -> Self {
        Self {
            running: "◉".to_owned(),
            approval: "⚑".to_owned(),
            failed: "✖".to_owned(),
            done: "✔".to_owned(),
            idle: "○".to_owned(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Theme {
    pub accent: String,
    pub frame: String,
    pub muted: String,
    pub ok: String,
    pub warn: String,
    pub err: String,
    #[serde(default)]
    pub icons: ThemeIcons,
}

impl Theme {
    pub fn from_toml(raw: &str) -> Result<Self> {
        let theme: Self = toml::from_str(raw).map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("failed to parse theme.toml: {err}"),
            )
        })?;
        theme.validate()?;
        Ok(theme)
    }

    pub fn validate(&self) -> Result<()> {
        for (field, value) in [
            ("accent", &self.accent),
            ("frame", &self.frame),
            ("muted", &self.muted),
            ("ok", &self.ok),
            ("warn", &self.warn),
            ("err", &self.err),
        ] {
            if value.trim().is_empty() {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!("theme.{field} must not be empty"),
                ));
            }
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectBudget {
    #[serde(default)]
    pub tokens_per_day: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectMemory {
    #[serde(default)]
    pub notion_topic: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectNotify {
    #[serde(default)]
    pub ntfy_topic: Option<String>,
}

pub fn validate_repo_name(name: &str) -> Result<()> {
    let bytes = name.as_bytes();
    let valid = !bytes.is_empty()
        && bytes.len() <= 31
        && (bytes[0].is_ascii_lowercase() || bytes[0].is_ascii_digit())
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-');
    if !valid {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("invalid repo name '{name}': must match ^[a-z0-9][a-z0-9-]{{0,30}}$"),
        ));
    }
    Ok(())
}

pub fn slugify_repo_name(path: &str) -> String {
    let trimmed = path.trim().trim_end_matches('/');
    let base = Path::new(trimmed)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("repo");
    let mut out = String::new();
    let mut prev_dash = false;
    for ch in base.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_lowercase());
            prev_dash = false;
        } else if !prev_dash && !out.is_empty() {
            out.push('-');
            prev_dash = true;
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.len() > 31 {
        out.truncate(31);
        while out.ends_with('-') {
            out.pop();
        }
    }
    if out.is_empty() {
        "repo".to_owned()
    } else {
        out
    }
}

pub fn validate_ticket_key(key: &str) -> Result<()> {
    let valid = key.split_once('-').is_some_and(|(proj, num)| {
        !num.contains('-')
            && proj.len() >= 2
            && proj.as_bytes()[0].is_ascii_uppercase()
            && proj
                .as_bytes()
                .iter()
                .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            && !num.is_empty()
            && num.as_bytes().iter().all(u8::is_ascii_digit)
    });
    if !valid {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("invalid Jira ticket key '{key}': must match ^[A-Z][A-Z0-9]+-[0-9]+$"),
        ));
    }
    Ok(())
}

fn validate_check_argv(check_argv: &[String], label: &str) -> Result<()> {
    if check_argv.is_empty() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("{label} must not be empty when specified"),
        ));
    }
    if check_argv[0].trim().is_empty() {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("{label}[0] (binary) must not be empty"),
        ));
    }
    if check_argv
        .iter()
        .any(|tok| tok.contains('\0') || tok.contains('\n') || tok.contains('\r'))
    {
        return Err(MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("{label} tokens must not contain newlines or NUL bytes"),
        ));
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RepoConfig {
    pub name: String,
    pub path: String,
    #[serde(skip_serializing_if = "is_false")]
    pub primary: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<Vec<String>>,
}

impl<'de> Deserialize<'de> for RepoConfig {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        struct RepoConfigVisitor;

        impl<'de> Visitor<'de> for RepoConfigVisitor {
            type Value = RepoConfig;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a repo mapping with fields name, path, optional primary and check")
            }

            fn visit_map<A>(self, mut map: A) -> std::result::Result<Self::Value, A::Error>
            where
                A: MapAccess<'de>,
            {
                let mut name: Option<String> = None;
                let mut path: Option<String> = None;
                let mut primary: Option<bool> = None;
                let mut check: Option<Option<Vec<String>>> = None;

                while let Some(key) = map.next_key::<String>()? {
                    match key.as_str() {
                        "name" => {
                            if name.is_some() {
                                return Err(de::Error::duplicate_field("name"));
                            }
                            name = Some(map.next_value()?);
                        }
                        "path" => {
                            if path.is_some() {
                                return Err(de::Error::duplicate_field("path"));
                            }
                            path = Some(map.next_value()?);
                        }
                        "primary" => {
                            if primary.is_some() {
                                return Err(de::Error::duplicate_field("primary"));
                            }
                            primary = Some(map.next_value()?);
                        }
                        "check" => {
                            if check.is_some() {
                                return Err(de::Error::duplicate_field("check"));
                            }
                            check = Some(map.next_value()?);
                        }
                        "mode" | "include" => {
                            let _: serde_yaml::Value = map.next_value()?;
                            return Err(de::Error::custom(ALL_REPOS_EDITABLE_ERR));
                        }
                        other => {
                            return Err(de::Error::unknown_field(
                                other,
                                &["name", "path", "primary", "check"],
                            ));
                        }
                    }
                }

                let name = name.ok_or_else(|| de::Error::missing_field("name"))?;
                let path = path.ok_or_else(|| de::Error::missing_field("path"))?;
                Ok(RepoConfig {
                    name,
                    path,
                    primary: primary.unwrap_or(false),
                    check: check.flatten(),
                })
            }
        }

        deserializer.deserialize_map(RepoConfigVisitor)
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProjectConfig {
    pub id: ProjectId,
    pub name: String,
    pub profile: Profile,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repo: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repos: Option<Vec<RepoConfig>>,
    #[serde(default = "default_branch")]
    pub default_branch: String,
    #[serde(default)]
    pub workflows: Vec<String>,
    #[serde(default)]
    pub router: Option<serde_yaml::Value>,
    #[serde(default)]
    pub mcp: Vec<String>,
    #[serde(default)]
    pub budget: Option<ProjectBudget>,
    #[serde(default = "default_layout")]
    pub layout: String,
    #[serde(default)]
    pub memory: Option<ProjectMemory>,
    #[serde(default)]
    pub notify: Option<ProjectNotify>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub check: Option<Vec<String>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProjectConfig {
    id: ProjectId,
    name: String,
    profile: Profile,
    #[serde(default)]
    repo: Option<String>,
    #[serde(default)]
    repos: Option<Vec<RepoConfig>>,
    #[serde(default = "default_branch")]
    default_branch: String,
    #[serde(default)]
    workflows: Vec<String>,
    #[serde(default)]
    router: Option<serde_yaml::Value>,
    #[serde(default)]
    mcp: Vec<String>,
    #[serde(default)]
    budget: Option<ProjectBudget>,
    #[serde(default = "default_layout")]
    layout: String,
    #[serde(default)]
    memory: Option<ProjectMemory>,
    #[serde(default)]
    notify: Option<ProjectNotify>,
    #[serde(default)]
    check: Option<Vec<String>>,
}

impl<'de> Deserialize<'de> for ProjectConfig {
    fn deserialize<D>(deserializer: D) -> std::result::Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let raw = RawProjectConfig::deserialize(deserializer)?;
        if raw.repo.is_some() && raw.repos.is_some() {
            return Err(de::Error::custom(
                "project cannot specify both 'repo' and 'repos'",
            ));
        }
        if raw.repo.is_none() && raw.repos.is_none() {
            return Err(de::Error::custom(
                "project must specify either 'repo' or 'repos'",
            ));
        }
        Ok(Self {
            id: raw.id,
            name: raw.name,
            profile: raw.profile,
            repo: raw.repo,
            repos: raw.repos,
            default_branch: raw.default_branch,
            workflows: raw.workflows,
            router: raw.router,
            mcp: raw.mcp,
            budget: raw.budget,
            layout: raw.layout,
            memory: raw.memory,
            notify: raw.notify,
            check: raw.check,
        })
    }
}

impl Default for ProjectConfig {
    fn default() -> Self {
        Self {
            id: ProjectId::placeholder(),
            name: String::new(),
            profile: Profile::Personal,
            repo: None,
            repos: None,
            default_branch: default_branch(),
            workflows: Vec::new(),
            router: None,
            mcp: Vec::new(),
            budget: None,
            layout: default_layout(),
            memory: None,
            notify: None,
            check: None,
        }
    }
}

impl ProjectConfig {
    pub fn from_yaml(raw: &str) -> Result<Self> {
        let cfg: Self = serde_yaml::from_str(raw).map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("failed to parse project yaml: {err}"),
            )
        })?;
        cfg.validate()?;
        Ok(cfg)
    }

    pub fn repos(&self) -> Vec<RepoConfig> {
        if let Some(repos) = &self.repos {
            let mut out = repos.clone();
            if !out.is_empty() && !out.iter().any(|r| r.primary) {
                out[0].primary = true;
            }
            return out;
        }
        if let Some(repo) = &self.repo {
            return vec![RepoConfig {
                name: slugify_repo_name(repo),
                path: repo.clone(),
                primary: true,
                check: self.check.clone(),
            }];
        }
        Vec::new()
    }

    pub fn primary_repo(&self) -> RepoConfig {
        let repos = self.repos();
        if let Some(primary) = repos.iter().find(|r| r.primary) {
            return primary.clone();
        }
        repos.into_iter().next().unwrap_or_else(|| RepoConfig {
            name: "repo".to_owned(),
            path: String::new(),
            primary: true,
            check: None,
        })
    }

    pub fn router_max_agy_per_project(&self) -> Result<Option<u8>> {
        let Some(router_val) = &self.router else {
            return Ok(None);
        };
        let router_map = match router_val {
            serde_yaml::Value::Null => return Ok(None),
            serde_yaml::Value::Mapping(map) => map,
            _ => {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    "project.router must be a YAML mapping",
                ));
            }
        };

        let limits_val = router_map
            .iter()
            .find_map(|(k, v)| (k.as_str() == Some("limits")).then_some(v));
        let Some(limits_val) = limits_val else {
            return Ok(None);
        };

        let limits_map = match limits_val {
            serde_yaml::Value::Null => return Ok(None),
            serde_yaml::Value::Mapping(map) => map,
            _ => {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    "project.router.limits must be a YAML mapping",
                ));
            }
        };

        let max_val = limits_map
            .iter()
            .find_map(|(k, v)| (k.as_str() == Some("max_agy_per_project")).then_some(v));
        let Some(max_val) = max_val else {
            return Ok(None);
        };

        let Some(raw_num) = max_val.as_u64() else {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                "project.router.limits.max_agy_per_project must be a positive integer",
            ));
        };
        let parsed = u8::try_from(raw_num).map_err(|_| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("project.router.limits.max_agy_per_project ({raw_num}) exceeds u8 maximum"),
            )
        })?;
        Ok(Some(parsed))
    }

    pub fn validate(&self) -> Result<()> {
        if self.name.trim().is_empty() {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                "project.name must not be empty",
            ));
        }
        match (&self.repo, &self.repos) {
            (Some(_), Some(_)) => {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    "project cannot specify both 'repo' and 'repos'",
                ));
            }
            (None, None) => {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    "project must specify either 'repo' or 'repos'",
                ));
            }
            (Some(repo), None) => {
                if repo.trim().is_empty() {
                    return Err(MaestroError::new(
                        ErrorCode::ConfigInvalid,
                        "project.repo must not be empty",
                    ));
                }
                if let Some(check_argv) = &self.check {
                    validate_check_argv(check_argv, "project.check")?;
                }
            }
            (None, Some(list)) => {
                if self.check.is_some() {
                    return Err(MaestroError::new(
                        ErrorCode::ConfigInvalid,
                        "project.check cannot be used together with 'repos'; set check per repo",
                    ));
                }
                if list.is_empty() {
                    return Err(MaestroError::new(
                        ErrorCode::ConfigInvalid,
                        format!("project '{}' must contain at least 1 repo", self.id),
                    ));
                }
                if list.len() > MAX_PROJECT_REPOS {
                    let offender = &list[MAX_PROJECT_REPOS].name;
                    return Err(MaestroError::new(
                        ErrorCode::ConfigInvalid,
                        format!(
                            "project '{}' has {} repos (max {MAX_PROJECT_REPOS}; exceeded at repo '{offender}')",
                            self.id,
                            list.len()
                        ),
                    ));
                }

                let mut seen_names: HashSet<&str> = HashSet::with_capacity(list.len());
                let mut seen_paths: Vec<(&str, PathBuf)> = Vec::with_capacity(list.len());
                let mut primary_name: Option<&str> = None;

                for repo in list {
                    validate_repo_name(&repo.name).map_err(|err| {
                        MaestroError::new(
                            err.code,
                            format!(
                                "project '{}' repo '{}': {}",
                                self.id, repo.name, err.message
                            ),
                        )
                    })?;
                    if !seen_names.insert(repo.name.as_str()) {
                        return Err(MaestroError::new(
                            ErrorCode::ConfigInvalid,
                            format!(
                                "project '{}' has duplicate repo name '{}'",
                                self.id, repo.name
                            ),
                        ));
                    }
                    if repo.path.trim().is_empty() {
                        return Err(MaestroError::new(
                            ErrorCode::ConfigInvalid,
                            format!(
                                "project '{}' repo '{}' path must not be empty",
                                self.id, repo.name
                            ),
                        ));
                    }
                    if repo.primary {
                        if let Some(first_primary) = primary_name {
                            return Err(MaestroError::new(
                                ErrorCode::ConfigInvalid,
                                format!(
                                    "project '{}' has multiple primary repos: '{}' and '{}'",
                                    self.id, first_primary, repo.name
                                ),
                            ));
                        }
                        primary_name = Some(repo.name.as_str());
                    }
                    if let Some(check_argv) = &repo.check {
                        let label = format!("project '{}' repo '{}' check", self.id, repo.name);
                        validate_check_argv(check_argv, &label)?;
                    }

                    let norm = normalize_lexical(Path::new(repo.path.trim()));
                    for (other_name, other_norm) in &seen_paths {
                        if &norm == other_norm {
                            return Err(MaestroError::new(
                                ErrorCode::ConfigInvalid,
                                format!(
                                    "project '{}' repo '{}' duplicates path of repo '{}'",
                                    self.id, repo.name, other_name
                                ),
                            ));
                        }
                        if norm.starts_with(other_norm) {
                            return Err(MaestroError::new(
                                ErrorCode::ConfigInvalid,
                                format!(
                                    "project '{}' repo '{}' is nested inside repo '{}'",
                                    self.id, repo.name, other_name
                                ),
                            ));
                        }
                        if other_norm.starts_with(&norm) {
                            return Err(MaestroError::new(
                                ErrorCode::ConfigInvalid,
                                format!(
                                    "project '{}' repo '{}' is nested inside repo '{}'",
                                    self.id, other_name, repo.name
                                ),
                            ));
                        }
                    }
                    seen_paths.push((repo.name.as_str(), norm));
                }
            }
        }
        if self.default_branch.trim().is_empty() {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                "project.default_branch must not be empty",
            ));
        }
        if self.budget.as_ref().and_then(|b| b.tokens_per_day) == Some(0) {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                "project.budget.tokens_per_day must be at least 1",
            ));
        }
        if let Some(max_per_project) = self.router_max_agy_per_project()? {
            if !(1..=MAX_AGY_PROCS_HARD_CAP).contains(&max_per_project) {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!(
                        "project.router.limits.max_agy_per_project ({max_per_project}) \
                         must be between 1 and {MAX_AGY_PROCS_HARD_CAP}"
                    ),
                ));
            }
        }
        Ok(())
    }

    pub fn validate_against_profile(&self, profile_cfg: &ProfileConfig) -> Result<()> {
        if self.profile != profile_cfg.name {
            return Err(MaestroError::new(
                ErrorCode::ProfileMismatch,
                format!(
                    "project '{}' belongs to profile '{}' but active profile is '{}'",
                    self.id, self.profile, profile_cfg.name
                ),
            ));
        }
        profile_cfg.validate()?;
        self.validate()?;
        if let Some(max_per_project) = self.router_max_agy_per_project()? {
            if max_per_project > profile_cfg.agy.max_procs {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!(
                        "project '{}' max_agy_per_project ({max_per_project}) \
                         exceeds profile agy.max_procs ({})",
                        self.id, profile_cfg.agy.max_procs
                    ),
                ));
            }
        }
        Ok(())
    }
}
