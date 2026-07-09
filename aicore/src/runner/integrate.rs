use anyhow::Result;

use crate::dirs::Dirs;

pub fn integrate(harness: &str, _remove: bool, _dirs: &Dirs) -> Result<()> {
    anyhow::bail!("`aicore integrate {harness}` not yet implemented")
}
