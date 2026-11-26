use std::time::Duration;

use async_trait::async_trait;
use maestro_adapters::CommandSpec;
use maestro_core::{ExitStatusInfo, Result};

/// Spawns a child process according to a validated [`CommandSpec`].
#[async_trait]
pub trait Executor: Send + Sync {
    async fn spawn(&self, spec: &CommandSpec) -> Result<Box<dyn RunningProcess>>;
}

/// Handle to a running child process (real or fake).
#[async_trait]
pub trait RunningProcess: Send {
    fn pid(&self) -> u32;
    fn pgid(&self) -> i32;
    async fn next_stdout_line(&mut self) -> Option<String>;
    async fn wait(&mut self) -> ExitStatusInfo;
    async fn terminate(&mut self, grace: Duration) -> ExitStatusInfo;
    fn stderr_tail(&self) -> String;
}
