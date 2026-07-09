use anyhow::Result;

use crate::cli::Command;
use crate::config::Config;
use crate::dirs::Dirs;

pub fn dispatch(cmd: Command, _config: &Config, _dirs: &Dirs) -> Result<()> {
    anyhow::bail!("package command not yet implemented: {cmd:?}")
}
