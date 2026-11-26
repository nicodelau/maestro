use std::collections::BTreeMap;
use std::fmt;
use std::str::FromStr;

use maestro_core::{AgentKind, ErrorCode, MaestroError, Result, MAX_AGY_PROCS_HARD_CAP};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

const REQUIRED_AGY_FORBIDDEN_FLAGS: &[&str] =
    &["-c", "--continue", "--dangerously-skip-permissions"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    Spec,
    Review,
    Implement,
    FanoutWorker,
    Summarize,
    Classify,
    CommitMsg,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Spec => "spec",
            Self::Review => "review",
            Self::Implement => "implement",
            Self::FanoutWorker => "fanout-worker",
            Self::Summarize => "summarize",
            Self::Classify => "classify",
            Self::CommitMsg => "commit-msg",
        }
    }
}

impl fmt::Display for Role {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Role {
    type Err = MaestroError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        match s {
            "spec" => Ok(Self::Spec),
            "review" => Ok(Self::Review),
            "implement" => Ok(Self::Implement),
            "fanout-worker" => Ok(Self::FanoutWorker),
            "summarize" => Ok(Self::Summarize),
            "classify" => Ok(Self::Classify),
            "commit-msg" => Ok(Self::CommitMsg),
            _ => Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("unknown role '{s}'"),
            )),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub agent: AgentKind,
    pub alias: Option<String>,
}

impl fmt::Display for Candidate {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.alias {
            Some(alias) => write!(f, "{}@{alias}", self.agent),
            None => f.write_str(self.agent.as_str()),
        }
    }
}

impl FromStr for Candidate {
    type Err = MaestroError;

    fn from_str(s: &str) -> std::result::Result<Self, Self::Err> {
        let trimmed = s.trim();
        if let Some((agent_raw, alias_raw)) = trimmed.split_once('@') {
            let agent = AgentKind::from_str(agent_raw).map_err(|_| {
                MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!("unknown agent '{agent_raw}' in candidate '{s}'"),
                )
            })?;
            if alias_raw.trim().is_empty() {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!("candidate '{s}' has an empty model alias"),
                ));
            }
            Ok(Self {
                agent,
                alias: Some(alias_raw.to_owned()),
            })
        } else {
            let agent = AgentKind::from_str(trimmed).map_err(|_| {
                MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!("unknown agent '{trimmed}' in candidate '{s}'"),
                )
            })?;
            Ok(Self { agent, alias: None })
        }
    }
}

impl Serialize for Candidate {
    fn serialize<S: Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for Candidate {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = String::deserialize(deserializer)?;
        Self::from_str(&raw).map_err(serde::de::Error::custom)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AgyRouterLimits {
    pub max_procs: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RouterLimits {
    #[serde(default)]
    pub agy: Option<AgyRouterLimits>,
    #[serde(default)]
    pub never_touch: Vec<String>,
    #[serde(default)]
    pub agy_forbidden_flags: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrokConfig {
    #[serde(default)]
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FallbackNotifyConfig {
    via: String,
    #[serde(default)]
    topic: Option<String>,
    #[serde(default)]
    priority: Option<String>,
    #[serde(default)]
    message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OnFallbackConfig {
    #[serde(default)]
    notify: Option<FallbackNotifyConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawRouterConfig {
    #[serde(default)]
    models: BTreeMap<String, String>,
    #[serde(default)]
    roles: BTreeMap<Role, Vec<Candidate>>,
    #[serde(default)]
    tools: BTreeMap<Role, Vec<String>>,
    #[serde(default)]
    grok: GrokConfig,
    #[serde(default)]
    limits: RouterLimits,
    #[serde(default)]
    on_fallback: Option<OnFallbackConfig>,
    #[serde(default)]
    fallback_on: Vec<ErrorCode>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RouterConfig {
    pub models: BTreeMap<String, String>,
    pub roles: BTreeMap<Role, Vec<Candidate>>,
    pub tools: BTreeMap<Role, Vec<String>>,
    pub grok: GrokConfig,
    pub limits: RouterLimits,
    pub fallback_on: Vec<ErrorCode>,
    #[serde(skip)]
    warnings: Vec<String>,
}

impl<'de> Deserialize<'de> for RouterConfig {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = RawRouterConfig::deserialize(deserializer)?;
        let mut warnings = Vec::new();
        if raw
            .on_fallback
            .as_ref()
            .and_then(|on| on.notify.as_ref())
            .and_then(|n| n.topic.as_ref())
            .is_some()
        {
            warnings.push("on_fallback.notify.topic ignorado".to_owned());
        }
        Ok(Self {
            models: raw.models,
            roles: raw.roles,
            tools: raw.tools,
            grok: raw.grok,
            limits: raw.limits,
            fallback_on: raw.fallback_on,
            warnings,
        })
    }
}

const ALLOWED_BARE_TOOLS: &[&str] = &["Read", "Grep", "Glob"];

/// Validates a single `--allowedTools` entry according to §5.1 / §6.2 / criterion 39.
///
/// Rejects empty values, bare tools outside the closed read-only allowlist (`Read`, `Grep`, `Glob`),
/// `*` outside a non-empty trailing `:*` suffix, wildcards/out-of-repo paths in file-editing tools,
/// commas, newlines, and `bypass`.
pub fn validate_allowed_tool(tool: &str) -> Result<()> {
    let trimmed = tool.trim();
    let deny = || {
        MaestroError::new(
            ErrorCode::ConfigInvalid,
            format!("forbidden allowed tool '{tool}'"),
        )
    };

    if trimmed.is_empty()
        || trimmed.contains(',')
        || trimmed.contains('\n')
        || trimmed.contains('\r')
        || trimmed.contains('\0')
        || trimmed.to_ascii_lowercase().contains("bypass")
    {
        return Err(deny());
    }

    if !trimmed.contains('(') && !trimmed.contains(')') {
        if ALLOWED_BARE_TOOLS.contains(&trimmed) {
            return Ok(());
        }
        return Err(deny());
    }

    let Some((name_raw, rest)) = trimmed.split_once('(') else {
        return Err(deny());
    };
    let Some(spec_raw) = rest.strip_suffix(')') else {
        return Err(deny());
    };

    let name = name_raw.trim();
    let spec = spec_raw.trim();
    if name.is_empty()
        || name.contains('*')
        || name.chars().any(char::is_whitespace)
        || spec.is_empty()
        || spec.contains('(')
        || spec.contains(')')
    {
        return Err(deny());
    }

    if let Some(prefix) = spec.strip_suffix(":*") {
        let prefix_trimmed = prefix.trim();
        if prefix_trimmed.is_empty() || prefix_trimmed.contains('*') {
            return Err(deny());
        }
    } else if spec.contains('*') {
        return Err(deny());
    }

    if (name.eq_ignore_ascii_case("write")
        || name.eq_ignore_ascii_case("edit")
        || name.eq_ignore_ascii_case("multiedit")
        || name.eq_ignore_ascii_case("notebookedit"))
        && (spec.contains('*')
            || spec.starts_with('/')
            || spec.starts_with('~')
            || spec.split('/').any(|seg| seg == ".."))
    {
        return Err(deny());
    }

    Ok(())
}

impl RouterConfig {
    /// Returns non-fatal configuration warnings collected during parsing (e.g. deprecated `topic`).
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Parses a `router.yaml` document and validates Phase 1 + Phase 2 invariants.
    pub fn from_yaml(s: &str) -> Result<Self> {
        let cfg: Self = serde_yaml::from_str(s).map_err(|err| {
            MaestroError::new(
                ErrorCode::ConfigInvalid,
                format!("failed to parse router.yaml: {err}"),
            )
        })?;
        cfg.validate()?;
        Ok(cfg)
    }

    /// Validates that `fallback_on` is strictly `[QUOTA_EXHAUSTED]`,
    /// `agy_forbidden_flags` includes all mandatory safety flags,
    /// `limits.agy.max_procs` (if set) is within `1..=MAX_AGY_PROCS_HARD_CAP`,
    /// and `tools` contains no wildcards, `Bash`, `Bash(*)`, or `bypass`.
    pub fn validate(&self) -> Result<()> {
        if self.fallback_on != [ErrorCode::QuotaExhausted] {
            return Err(MaestroError::new(
                ErrorCode::ConfigInvalid,
                "router.fallback_on must be exactly [QUOTA_EXHAUSTED]",
            ));
        }

        for required in REQUIRED_AGY_FORBIDDEN_FLAGS {
            if !self
                .limits
                .agy_forbidden_flags
                .iter()
                .any(|f| f == required)
            {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!("router.limits.agy_forbidden_flags must include '{required}'"),
                ));
            }
        }

        if let Some(agy) = &self.limits.agy {
            if !(1..=MAX_AGY_PROCS_HARD_CAP).contains(&agy.max_procs) {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    format!(
                        "router.limits.agy.max_procs must be between 1 and {MAX_AGY_PROCS_HARD_CAP}, got {}",
                        agy.max_procs
                    ),
                ));
            }
        }

        for (alias, slug) in &self.models {
            if alias.trim().is_empty() || slug.trim().is_empty() {
                return Err(MaestroError::new(
                    ErrorCode::ConfigInvalid,
                    "router.models entries must have non-empty alias and slug",
                ));
            }
        }

        for tools in self.tools.values() {
            for tool in tools {
                validate_allowed_tool(tool)?;
            }
        }

        Ok(())
    }
}
