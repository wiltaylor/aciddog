//! Settings merging now lives in the shared `aciddog-merge` crate (subman
//! composes per-subscription overlays with the same engine). Re-exported
//! here so existing `pkg::deploy::merge::*` paths keep working.

pub use aciddog_merge::*;
