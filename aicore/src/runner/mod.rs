pub mod client;
pub mod integrate;

use anyhow::Result;

use crate::config::Config;
use crate::dirs::Dirs;

pub fn run_session(harness: &str, args: &[String], _config: &Config, _dirs: &Dirs) -> Result<i32> {
    anyhow::bail!("`aicore run {harness}` not yet implemented (args: {args:?})")
}
