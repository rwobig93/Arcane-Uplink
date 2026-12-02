//! Test fixtures shared by the section tests.

use crate::config::UiConfig;
use crate::shell::ctx::AppCtx;

/// A detached context with default preferences. Detached contexts of one test process share a
/// config file, so the preferences are reset instead of trusting what a sibling test saved.
pub fn ctx() -> (tokio::runtime::Runtime, AppCtx) {
    let runtime = tokio::runtime::Runtime::new().unwrap();
    let mut ctx = AppCtx::detached(runtime.handle().clone());
    ctx.update_config(|c| *c = UiConfig::default());
    (runtime, ctx)
}
