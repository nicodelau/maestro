pub mod agy;
pub mod claude;
pub mod contract;
pub mod fixtures;
pub mod forbidden;

pub use agy::AgyAdapter;
pub use claude::ClaudeAdapter;
pub use contract::{Adapter, AgentEvent, CommandSpec, Invocation, StreamParser};
pub use forbidden::assert_no_forbidden;
