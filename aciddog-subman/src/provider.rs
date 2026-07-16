use std::fmt;

/// The subscription providers subman manages. Not the same set as the
/// harness CLIs (aciddog-pkg's HarnessId): openai is the ChatGPT
/// subscription behind the codex harness, and zai has no harness at all —
/// it is an API key subman stores itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ProviderId {
    Claude,
    Copilot,
    Openai,
    Zai,
}

impl ProviderId {
    pub const ALL: [ProviderId; 4] = [
        ProviderId::Claude,
        ProviderId::Copilot,
        ProviderId::Openai,
        ProviderId::Zai,
    ];

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "claude" => Some(ProviderId::Claude),
            "copilot" => Some(ProviderId::Copilot),
            "openai" => Some(ProviderId::Openai),
            "zai" => Some(ProviderId::Zai),
            _ => None,
        }
    }

    pub fn name(&self) -> &'static str {
        match self {
            ProviderId::Claude => "claude",
            ProviderId::Copilot => "copilot",
            ProviderId::Openai => "openai",
            ProviderId::Zai => "zai",
        }
    }

    /// The harness CLIs that can run under this provider's subscriptions.
    /// For OAuth providers the first entry is the HOME harness — the one
    /// whose native credential files the provider snapshot stores and whose
    /// CLI drives login/import. pi and omp are pi-mono-lineage CLIs with
    /// their own multi-provider credential stores; adapters in
    /// `crate::harness` translate tokens. zai has no home harness at all
    /// (its API key lives only in the snapshot) but pi/omp can consume it.
    /// Copilot stays 1:1 with its own CLI.
    pub fn harnesses(&self) -> &'static [&'static str] {
        match self {
            ProviderId::Claude => &["claude", "pi", "omp"],
            ProviderId::Copilot => &["copilot"],
            ProviderId::Openai => &["codex", "pi", "omp"],
            ProviderId::Zai => &["pi", "omp"],
        }
    }

    /// The harness CLI whose credentials this provider owns natively.
    /// None = the snapshot itself is the source of truth (zai's API key).
    pub fn home_harness(&self) -> Option<&'static str> {
        match self {
            ProviderId::Zai => None,
            _ => self.harnesses().first().copied(),
        }
    }
}

impl fmt::Display for ProviderId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// Where a harness's whole config dir can be relocated per process, for
/// per-session credential isolation (`materialize`/`collect`).
pub struct IsolationSpec {
    /// The config dir, relative to $HOME (also the snapshot layout prefix).
    pub config_rel: &'static str,
    /// The env var the harness reads to relocate that dir.
    pub env_var: &'static str,
}

/// Copilot has no config-dir env of its own (only XDG_CONFIG_HOME, which
/// would leak into every subprocess) and prefers the OS keyring — it keeps
/// the global switch-at-spawn path. Zai has no harness at all.
pub fn isolation(id: ProviderId) -> Option<IsolationSpec> {
    match id {
        ProviderId::Claude => Some(IsolationSpec {
            config_rel: ".claude",
            env_var: "CLAUDE_CONFIG_DIR",
        }),
        ProviderId::Openai => Some(IsolationSpec {
            config_rel: ".codex",
            env_var: "CODEX_HOME",
        }),
        ProviderId::Copilot | ProviderId::Zai => None,
    }
}

/// Config-root-relative settings files composed by MERGING at materialize
/// time — the global file first, then the account's package-overlay copy on
/// top (overlay wins per leaf; `_aicore`-marked hook arrays append) — instead
/// of the shadowing every other overlay path gets. Merging at materialize
/// means later edits to the global settings always reach new sessions.
pub fn overlay_merge_files(id: ProviderId) -> &'static [(&'static str, aciddog_merge::Fmt)] {
    use aciddog_merge::Fmt;
    match id {
        ProviderId::Claude => &[("settings.json", Fmt::Json)],
        ProviderId::Openai => &[("config.toml", Fmt::Toml), ("hooks.json", Fmt::Json)],
        ProviderId::Copilot | ProviderId::Zai => &[],
    }
}

/// Seed model list per provider — user-editable suggestions, not a contract
/// (accounts store their own list; this is the empty-list fallback and the
/// value new accounts start with). Current as of July 2026.
pub fn default_models(id: ProviderId) -> &'static [&'static str] {
    match id {
        ProviderId::Claude => &["fable", "opus", "sonnet", "haiku"],
        ProviderId::Openai => &["gpt-5.6-sol", "gpt-5.6-terra", "gpt-5.6-luna"],
        ProviderId::Copilot => &["claude-sonnet-4.5", "gpt-5.1", "gemini-2.5-pro"],
        ProviderId::Zai => &["glm-5.2", "glm-4.6"],
    }
}

pub fn parse_provider(s: &str) -> anyhow::Result<ProviderId> {
    ProviderId::parse(s)
        .ok_or_else(|| anyhow::anyhow!("unknown provider '{s}' (claude | copilot | openai | zai)"))
}

/// One credential path a harness owns, relative to $HOME (or, mirrored, to an
/// account's `files/` snapshot dir).
#[derive(Debug, Clone, Copy)]
pub enum CredPath {
    File {
        rel: &'static str,
        required: bool,
    },
    /// Every file directly inside `dir` whose name ends with `suffix`.
    /// Needed for copilot, whose token file is named after a host hash.
    Glob {
        dir: &'static str,
        suffix: &'static str,
        required: bool,
    },
}

impl CredPath {
    pub fn required(&self) -> bool {
        match self {
            CredPath::File { required, .. } | CredPath::Glob { required, .. } => *required,
        }
    }
}

/// The credential files to swap on switch. zai is empty: subman stores its
/// API key in the account snapshot only (`files/apikey`), nothing lives in
/// the home dir.
pub fn cred_paths(id: ProviderId) -> &'static [CredPath] {
    match id {
        ProviderId::Claude => &[CredPath::File {
            rel: ".claude/.credentials.json",
            required: true,
        }],
        ProviderId::Openai => &[CredPath::File {
            rel: ".codex/auth.json",
            required: true,
        }],
        // Keyring-less environments only (e.g. the aciddog-web container):
        // the copilot CLI prefers the OS keyring and falls back to storing
        // its token inside ~/.copilot/config.json (`copilotTokens`, next to
        // `loggedInUsers` — swapped whole so login state travels with the
        // token). Presence checks are content-aware: the file exists even
        // when logged out (see swap::has_credential_content). Older CLIs
        // wrote ~/.copilot/<host-hash>.tokens.json; still swapped when
        // present. When the keyring is in play there is nothing on disk to
        // swap — login/import detect and explain.
        ProviderId::Copilot => &[
            CredPath::File {
                rel: ".copilot/config.json",
                required: true,
            },
            CredPath::Glob {
                dir: ".copilot",
                suffix: ".tokens.json",
                required: false,
            },
        ],
        ProviderId::Zai => &[],
    }
}

/// How `subman login <provider>` authenticates a new account.
pub enum LoginFlow {
    /// Spawn the harness interactively with inherited stdio; its own
    /// first-run/login flow does the OAuth dance (credentials are stashed
    /// away first so it starts logged out).
    Command {
        bin: &'static str,
        args: &'static [&'static str],
        note: &'static str,
    },
    /// No harness: accept/prompt for an API key.
    ApiKey,
}

pub fn login_flow(id: ProviderId) -> LoginFlow {
    match id {
        ProviderId::Claude => LoginFlow::Command {
            bin: "claude",
            args: &[],
            note: "complete the login flow inside claude, then exit (Ctrl+C twice or /exit)",
        },
        // Device-auth, not the default localhost-callback flow: subman
        // logins usually run in the aciddog-web container, where the
        // browser can't reach the CLI's 127.0.0.1 callback server (same
        // failure claude had before its paste-code rewrite). The device
        // flow prints a URL + code and works anywhere.
        ProviderId::Openai => LoginFlow::Command {
            bin: "codex",
            args: &["login", "--device-auth"],
            note: "open the printed URL on any device and enter the code",
        },
        // `copilot login` is the OAuth device flow: it prints a URL + code
        // and exits when done — no TUI to drive. Keyring-less systems (the
        // aciddog-web container) get the token in ~/.copilot/config.json;
        // desktops store it in the OS keyring, which subman cannot manage
        // (login detects that and explains).
        ProviderId::Copilot => LoginFlow::Command {
            bin: "copilot",
            args: &["login"],
            note: "open the printed URL on any device and enter the code",
        },
        ProviderId::Zai => LoginFlow::ApiKey,
    }
}
