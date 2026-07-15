//! The harness × capability support matrix — the single source of truth for
//! what deploys where. Rendered by `aicore doctor --matrix`.

use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum HarnessId {
    Claude,
    Codex,
    Copilot,
    Opencode,
    Pi,
    Omp,
}

impl HarnessId {
    pub const ALL: [HarnessId; 6] = [
        HarnessId::Claude,
        HarnessId::Codex,
        HarnessId::Copilot,
        HarnessId::Opencode,
        HarnessId::Pi,
        HarnessId::Omp,
    ];

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "claude" => Some(HarnessId::Claude),
            "codex" => Some(HarnessId::Codex),
            "copilot" => Some(HarnessId::Copilot),
            "opencode" => Some(HarnessId::Opencode),
            "pi" => Some(HarnessId::Pi),
            "omp" => Some(HarnessId::Omp),
            _ => None,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            HarnessId::Claude => "claude",
            HarnessId::Codex => "codex",
            HarnessId::Copilot => "copilot",
            HarnessId::Opencode => "opencode",
            HarnessId::Pi => "pi",
            HarnessId::Omp => "omp",
        }
    }
}

/// Harnesses that can host per-subscription package overlays: exactly the
/// ones aciddog-subman isolates via a config-dir env var (claude ->
/// CLAUDE_CONFIG_DIR, codex -> CODEX_HOME). Mirrors subman's
/// `provider::isolation()`; keep the two in sync.
pub const fn sub_capable(h: HarnessId) -> bool {
    matches!(h, HarnessId::Claude | HarnessId::Codex)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Capability {
    Skills,
    Subagents,
    Commands,
    Mcp,
    Hooks,
    Settings,
}

impl Capability {
    pub const ALL: [Capability; 6] = [
        Capability::Skills,
        Capability::Subagents,
        Capability::Commands,
        Capability::Mcp,
        Capability::Hooks,
        Capability::Settings,
    ];

    #[allow(dead_code)]
    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "skills" => Some(Capability::Skills),
            "subagents" => Some(Capability::Subagents),
            "commands" => Some(Capability::Commands),
            "mcp" => Some(Capability::Mcp),
            "hooks" => Some(Capability::Hooks),
            "settings" => Some(Capability::Settings),
            _ => None,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            Capability::Skills => "skills",
            Capability::Subagents => "subagents",
            Capability::Commands => "commands",
            Capability::Mcp => "mcp",
            Capability::Hooks => "hooks",
            Capability::Settings => "settings",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Support {
    Native,
    /// Deployable only if a package provides a polyfill for this harness.
    Polyfill,
    Unsupported,
}

/// Verified against the harnesses installed on this machine (mid-2026):
/// - copilot has no extension surface beyond settings.json
/// - pi is deliberately minimal: subagents/mcp/hooks only via extensions
/// - opencode/omp hook systems are JS/TS plugins, not shell hooks (v1: skip)
pub const fn support(h: HarnessId, c: Capability) -> Support {
    use Capability as C;
    use HarnessId as H;
    use Support::*;
    match (h, c) {
        (_, C::Settings) => Native,
        (H::Copilot, _) => Unsupported,
        (H::Pi, C::Subagents | C::Mcp | C::Hooks) => Polyfill,
        (H::Opencode | H::Omp, C::Hooks) => Unsupported,
        _ => Native,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matrix_is_total() {
        // Every pair answers without panicking, and settings is universal.
        for h in HarnessId::ALL {
            for c in Capability::ALL {
                let _ = support(h, c);
            }
            assert_eq!(support(h, Capability::Settings), Support::Native);
        }
    }

    #[test]
    fn spot_checks() {
        assert_eq!(
            support(HarnessId::Copilot, Capability::Skills),
            Support::Unsupported
        );
        assert_eq!(
            support(HarnessId::Pi, Capability::Subagents),
            Support::Polyfill
        );
        assert_eq!(support(HarnessId::Pi, Capability::Skills), Support::Native);
        assert_eq!(support(HarnessId::Omp, Capability::Mcp), Support::Native);
        assert_eq!(
            support(HarnessId::Claude, Capability::Hooks),
            Support::Native
        );
    }
}
