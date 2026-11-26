pub mod command;
pub mod parse;

use maestro_core::{AgentKind, Result, SessionRegistry};

use crate::contract::{Adapter, CommandSpec, Invocation, StreamParser};

#[derive(Debug, Default, Clone, Copy)]
pub struct ClaudeAdapter;

impl Adapter for ClaudeAdapter {
    fn kind(&self) -> AgentKind {
        AgentKind::Claude
    }

    fn build_command(
        &self,
        inv: &Invocation<'_>,
        sessions: &dyn SessionRegistry,
    ) -> Result<CommandSpec> {
        command::build_claude_command(inv, sessions)
    }

    fn new_parser(&self, requested_model: &str) -> Box<dyn StreamParser> {
        Box::new(parse::ClaudeStreamParser::new(requested_model))
    }
}
