use maestro_core::{AgentKind, ErrorCode, MaestroError, Result};

use crate::config::{Role, RouterConfig};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedTarget {
    pub agent: AgentKind,
    pub alias: String,
    pub slug: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedCandidate {
    pub agent: AgentKind,
    pub alias: Option<String>,
    pub slug: Option<String>,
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

/// Resolves all configured candidates for `role` into [`ResolvedCandidate`]s.
pub fn candidates(cfg: &RouterConfig, role: Role) -> Result<Vec<ResolvedCandidate>> {
    let raw = cfg.roles.get(&role).ok_or_else(|| {
        MaestroError::new(
            ErrorCode::AdapterUnsupported,
            format!("no candidates configured for role '{role}'"),
        )
    })?;

    if raw.is_empty() {
        return Err(MaestroError::new(
            ErrorCode::AdapterUnsupported,
            format!("empty candidate list for role '{role}'"),
        ));
    }

    let mut resolved = Vec::with_capacity(raw.len());
    for cand in raw {
        let slug = match cand.agent {
            AgentKind::Grok => match cand.alias.as_deref() {
                Some(alias) => Some(cfg.resolve_model(alias)?.to_owned()),
                None => None,
            },
            AgentKind::Claude | AgentKind::Agy => {
                let alias = cand.alias.as_deref().ok_or_else(|| {
                    MaestroError::new(
                        ErrorCode::AdapterUnsupported,
                        format!("candidate for {} is missing a model alias", cand.agent),
                    )
                })?;
                Some(cfg.resolve_model(alias)?.to_owned())
            }
        };

        resolved.push(ResolvedCandidate {
            agent: cand.agent,
            alias: cand.alias.clone(),
            slug,
        });
    }

    Ok(resolved)
}

/// Returns the next candidate index for `role` after `idx` when `prev` is `QUOTA_EXHAUSTED`
/// and a subsequent candidate uses a different [`AgentKind`].
pub fn next_candidate(
    cfg: &RouterConfig,
    role: Role,
    idx: usize,
    prev: ErrorCode,
) -> Option<usize> {
    if !may_fallback(prev) || !cfg.fallback_on.contains(&prev) {
        return None;
    }

    let list = cfg.roles.get(&role)?;
    let current = list.get(idx)?;

    list.iter()
        .enumerate()
        .skip(idx + 1)
        .find(|(_, cand)| cand.agent != current.agent)
        .map(|(next_idx, _)| next_idx)
}

/// Returns `true` only when the error code is eligible for fallback (`QUOTA_EXHAUSTED`).
pub fn may_fallback(code: ErrorCode) -> bool {
    code.is_fallback_eligible()
}
