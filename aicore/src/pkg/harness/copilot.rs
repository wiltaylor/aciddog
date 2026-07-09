use std::path::Path;

use super::*;
use crate::pkg::deploy::actions::Action;

/// Copilot CLI has no extension surface — settings fragments only.
pub struct CopilotPkg;

impl PkgHarness for CopilotPkg {
    fn id(&self) -> HarnessId {
        HarnessId::Copilot
    }

    fn detect(&self, home: &Path) -> bool {
        home.join(".copilot").is_dir() || binary_on_path("copilot")
    }

    fn settings_file(&self, t: &Targets) -> (std::path::PathBuf, Fmt) {
        (t.home.join(".copilot/settings.json"), Fmt::Json)
    }

    fn plan_component(
        &self,
        _pkg: &PackageManifest,
        comp: &Component,
        _polyfills: &[AvailablePolyfill],
        _t: &Targets,
    ) -> Result<Vec<Action>, PlanError> {
        Err(unsupported(
            "copilot",
            &format!("{} components", comp.kind_str()),
        ))
    }
}
