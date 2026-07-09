use anyhow::Result;

use super::adapter::{HarnessAdapter, LaunchCtx, LaunchPlan, materialize_asset};
use crate::runner::session::Capabilities;

/// pi and omp (pi-mono lineage): per-run TypeScript extension injected with
/// `-e <path>` (pi) or `--hook <path>` (omp). The extension reports
/// working/idle on agent lifecycle events via `state.report`.
pub struct Pi {
    pub flag: &'static str,
}

const EXT: &str = include_str!("../../../assets/pi-state.ts");

impl HarnessAdapter for Pi {
    fn name(&self) -> &'static str {
        "pi"
    }

    fn prepare_launch(&self, ctx: &LaunchCtx) -> Result<LaunchPlan> {
        let ext = materialize_asset(ctx.cache_dir, "pi-state.ts", EXT)?;
        let mut args = vec![self.flag.to_string(), ext.display().to_string()];
        args.extend(ctx.user_args.iter().cloned());
        Ok(LaunchPlan {
            args,
            extra_env: vec![],
            capabilities: Capabilities { hooks: true, waiting_subagents: false },
            // The extension has no permission-dialog event; the heuristic
            // blocked override stays active.
            trust_blocked_from_hooks: false,
        })
    }
}
