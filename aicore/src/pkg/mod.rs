pub mod capability;
pub mod deploy;
pub mod harness;
pub mod model;
pub mod vocab;
pub mod wclout;

use anyhow::Result;

use crate::cli::Command;
use crate::config::Config;
use crate::dirs::Dirs;

pub fn dispatch(cmd: Command, _config: &Config, _dirs: &Dirs) -> Result<()> {
    anyhow::bail!("package command not yet implemented: {cmd:?}")
}
