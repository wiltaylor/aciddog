use anyhow::Result;

use crate::dirs::Dirs;

pub fn rpc(
    _dirs: &Dirs,
    _session: Option<u32>,
    method: &str,
    _params: Option<&str>,
    _follow: bool,
) -> Result<()> {
    anyhow::bail!("`aicore rpc {method}` not yet implemented")
}

pub fn list_sessions(_dirs: &Dirs) -> Result<()> {
    anyhow::bail!("`aicore sessions` not yet implemented")
}
