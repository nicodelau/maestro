use maestro_core::{AgentKind, ErrorCode, MaestroError, Result};

use crate::config::{Role, RouterConfig};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTarget {
    pub agent: AgentKind,
    pub alias: String,
    pub slug: String,
}

impl RouterConfig {
    /// Resolves a model alias (e.g. `"claude.top"`) to its configured CLI model slug.
    pub fn resolve_model(&self, alias: &str) -> Result<&str> {
        self.models.get(alias).map(String::as_str).ok_or_else(|| {
            MaestroError::new(
                ErrorCode::AdapterUnsupported,
                format!("unknown model alias '{alias}'"),
            )
        })
    }

    /// Resolves the primary candidate for the given role.
    ///
    /// In Phase 1, Grok candidates return `ADAPTER_UNSUPPORTED`.
    pub fn primary(&self, role: Role) -> Result<ResolvedTarget> {
        let candidates = self.roles.get(&role).ok_or_else(|| {
            MaestroError::new(
                ErrorCode::AdapterUnsupported,
                format!("no candidates configured for role '{role}'"),
            )
        })?;

        let first = candidates.first().ok_or_else(|| {
            MaestroError::new(
                ErrorCode::AdapterUnsupported,
                format!("empty candidate list for role '{role}'"),
            )
        })?;

        if first.agent == AgentKind::Grok {
            return Err(MaestroError::new(
                ErrorCode::AdapterUnsupported,
                "grok adapter is not supported in Phase 1",
            ));
        }

        let alias = first.alias.as_deref().ok_or_else(|| {
            MaestroError::new(
                ErrorCode::AdapterUnsupported,
                format!("candidate for {} is missing a model alias", first.agent),
            )
        })?;

        let slug = self.resolve_model(alias)?;
        Ok(ResolvedTarget {
            agent: first.agent,
            alias: alias.to_owned(),
            slug: slug.to_owned(),
        })
    }
}

/// Returns `true` only when the error code is eligible for fallback (`QUOTA_EXHAUSTED`).
pub fn may_fallback(code: ErrorCode) -> bool {
    code.is_fallback_eligible()
}
