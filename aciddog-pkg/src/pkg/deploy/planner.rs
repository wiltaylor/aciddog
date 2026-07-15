//! Plan-then-apply: `plan` is pure (drives --dry-run and aborts before any
//! write on `on_unsupported = "error"` / --strict), `apply` in apply.rs
//! executes and records state.

use anyhow::{Result, bail};

use super::actions::{Action, Scope};
use crate::pkg::capability::{HarnessId, Support, support};
use crate::pkg::harness::{AvailablePolyfill, Component, PlanError, Targets, harness_impl};
use crate::pkg::model::types::{OnUnsupported, PackageManifest};

#[derive(Debug)]
pub struct Plan {
    /// (harness, component description, action)
    pub actions: Vec<PlannedAction>,
    pub skips: Vec<SkipNote>,
}

#[derive(Debug)]
pub struct PlannedAction {
    pub harness: HarnessId,
    /// e.g. "skill cargo-expert", "settings", used in reports and state.
    pub what: String,
    pub action: Action,
}

#[derive(Debug)]
pub struct SkipNote {
    pub harness: HarnessId,
    pub what: String,
    pub reason: String,
}

pub struct PlanRequest<'a> {
    pub manifest: &'a PackageManifest,
    pub harnesses: &'a [HarnessId],
    pub scope: Scope,
    pub targets: &'a Targets<'a>,
    pub polyfills: &'a [AvailablePolyfill<'a>],
    /// Promote every skip into an error.
    pub strict: bool,
}

pub fn plan(req: &PlanRequest) -> Result<Plan> {
    let mut plan = Plan {
        actions: vec![],
        skips: vec![],
    };

    for comp in Component::all_of(req.manifest) {
        for &harness in req.harnesses {
            if comp
                .harnesses()
                .is_some_and(|hs| !hs.iter().any(|h| h == harness.name()))
            {
                continue; // explicitly not targeted — not a skip
            }
            let what = format!("{} {}", comp.kind_str(), comp.name());
            let outcome = match support(harness, comp.capability()) {
                Support::Unsupported => Err(PlanError::Unsupported {
                    reason: format!(
                        "{} does not support {}",
                        harness.name(),
                        comp.capability().name()
                    ),
                }),
                Support::Native | Support::Polyfill => harness_impl(harness).plan_component(
                    req.manifest,
                    &comp,
                    req.polyfills,
                    req.targets,
                ),
            };
            match outcome {
                Ok(actions) => {
                    plan.actions
                        .extend(actions.into_iter().map(|action| PlannedAction {
                            harness,
                            what: what.clone(),
                            action,
                        }))
                }
                Err(PlanError::Unsupported { reason }) => {
                    if req.strict || comp.on_unsupported() == OnUnsupported::Error {
                        bail!(
                            "cannot deploy {what} to {}: {reason}{}",
                            harness.name(),
                            if req.strict {
                                " (--strict)"
                            } else {
                                " (on_unsupported = \"error\")"
                            }
                        );
                    }
                    plan.skips.push(SkipNote {
                        harness,
                        what: what.clone(),
                        reason,
                    });
                }
                Err(PlanError::Other(e)) => return Err(e),
            }
        }
    }

    // Settings fragments.
    for decl in &req.manifest.settings {
        let Some(harness) = HarnessId::parse(&decl.harness) else {
            bail!(
                "settings block references unknown harness '{}'",
                decl.harness
            );
        };
        if !req.harnesses.contains(&harness) {
            continue;
        }
        let scope_ok = match decl.scope.as_str() {
            "any" => true,
            // A "user"-scoped settings block also applies to a subscription
            // overlay — the overlay plays the user-config role at spawn time.
            "user" => matches!(req.scope, Scope::User | Scope::Sub),
            "project" => req.scope == Scope::Project,
            "sub" => req.scope == Scope::Sub,
            other => bail!("settings {}: unknown scope '{other}'", decl.harness),
        };
        if !scope_ok {
            plan.skips.push(SkipNote {
                harness,
                what: "settings".to_string(),
                reason: format!("declared for {} scope only", decl.scope),
            });
            continue;
        }
        let (file, fmt) = harness_impl(harness).settings_file(req.targets);
        plan.actions.push(PlannedAction {
            harness,
            what: "settings".to_string(),
            action: Action::MergeSettings {
                file,
                fmt,
                fragment: decl.values.clone(),
            },
        });
    }

    Ok(plan)
}
