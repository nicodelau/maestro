use std::path::{Path, PathBuf};
use std::time::Duration;

use maestro_core::{
    AgentKind, ExecutionResult, ExitStatusInfo, QuotaSnapshot, RepoMount, Result, SessionRegistry,
    TokenUsage,
};

#[derive(Debug, Clone)]
pub struct Invocation<'a> {
    pub prompt: &'a str,
    pub model_slug: &'a str,
    pub max_turns: Option<u32>,
    pub timeout: Duration,
    pub resume: Option<&'a str>,
    pub mcp_config: Option<&'a Path>,
    pub allowed_tools: &'a [String],
    pub permission_mode: Option<&'a str>,
    pub cwd: &'a Path,
    pub repos: &'a [RepoMount],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: String,
    pub args: Vec<String>,
    pub stdin: Option<String>,
    pub cwd: PathBuf,
    pub prompt_arg_index: Option<usize>,
    pub hard_timeout: Duration,
}

pub const ACTIVITY_MAX_CHARS: usize = 120;

pub fn truncate_activity(text: &str) -> String {
    text.chars().take(ACTIVITY_MAX_CHARS).collect()
}

#[derive(Debug, Clone, PartialEq)]
pub enum AgentEvent {
    Init {
        model: String,
        external_session_id: String,
        permission_mode: Option<String>,
        api_key_source: Option<String>,
    },
    TextDelta(String),
    Usage(TokenUsage),
    Quota(QuotaSnapshot),
    Activity(String),
    Turns(u32),
    Finished,
}

pub trait Adapter: Send + Sync {
    fn kind(&self) -> AgentKind;
    fn build_command(
        &self,
        inv: &Invocation<'_>,
        sessions: &dyn SessionRegistry,
    ) -> Result<CommandSpec>;
    fn new_parser(&self, requested_model: &str) -> Box<dyn StreamParser>;

    fn new_parser_with_roots(
        &self,
        requested_model: &str,
        job_roots: &[PathBuf],
    ) -> Box<dyn StreamParser> {
        let _ = job_roots;
        self.new_parser(requested_model)
    }
}

pub trait StreamParser: Send {
    fn feed_line(&mut self, line: &str) -> Vec<AgentEvent>;
    fn finish(
        self: Box<Self>,
        exit: ExitStatusInfo,
        stderr_tail: &str,
        duration_ms: u64,
    ) -> ExecutionResult;
}
