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

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct FallbackNotifyConfig {
    via: String,
    topic: String,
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
    pub limits: RouterLimits,
    pub fallback_on: Vec<ErrorCode>,
}

impl<'de> Deserialize<'de> for RouterConfig {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        let raw = RawRouterConfig::deserialize(deserializer)?;
        let _ = raw.on_fallback;
        Ok(Self {
            models: raw.models,
            roles: raw.roles,
            limits: raw.limits,
            fallback_on: raw.fallback_on,
        })
    }
}

impl RouterConfig {
    /// Parses a `router.yaml` document and validates Phase 1 invariants.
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
    /// `agy_forbidden_flags` includes all mandatory safety flags, and
    /// `limits.agy.max_procs` (if set) is within `1..=MAX_AGY_PROCS_HARD_CAP`.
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

        Ok(())
    }
}
