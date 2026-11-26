pub mod config;
pub mod resolve;

pub use config::{AgyRouterLimits, Candidate, Role, RouterConfig, RouterLimits};
pub use resolve::{may_fallback, ResolvedTarget};
