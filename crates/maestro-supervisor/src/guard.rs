use maestro_adapters::{assert_no_forbidden, CommandSpec};
use maestro_core::{AgentKind, ProfileGuard, Result};

/// Validates a built [`CommandSpec`] against profile binary allowlist and forbidden tokens before spawning.
pub fn pre_spawn_check(guard: &ProfileGuard, agent: AgentKind, spec: &CommandSpec) -> Result<()> {
    guard.check_binary(&spec.program)?;
    assert_no_forbidden(agent, spec)?;
    Ok(())
}
