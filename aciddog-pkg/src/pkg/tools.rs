//! Static per-harness tool catalog — the FALLBACK tools an agent definition
//! can toggle off, used until runtime discovery has run for a harness
//! (`harness tools --discover`, see `tool_discovery`). Maintained by hand,
//! verified against the installed CLIs (mid-2026). Ids are what each
//! harness's own disable mechanism accepts: claude `--disallowedTools`,
//! codex `-c tools.<id>=false`, copilot `--excluded-tools`, opencode
//! `tools:{<id>:false}` config, pi `--exclude-tools`, omp `--tools`
//! (allowlist complement). Unknown ids are harmless everywhere (ignored or
//! warn-only), so a stale catalog degrades safely.

use serde::Serialize;

use super::capability::HarnessId;

#[derive(Debug, Clone, Copy, Serialize)]
pub struct ToolInfo {
    pub id: &'static str,
    pub label: &'static str,
    pub description: &'static str,
}

const fn tool(id: &'static str, label: &'static str, description: &'static str) -> ToolInfo {
    ToolInfo {
        id,
        label,
        description,
    }
}

const CLAUDE: &[ToolInfo] = &[
    tool("Bash", "Bash", "Run shell commands"),
    tool("Read", "Read", "Read files"),
    tool("Edit", "Edit", "Edit files in place"),
    tool("Write", "Write", "Create or overwrite files"),
    tool("Glob", "Glob", "Find files by pattern"),
    tool("Grep", "Grep", "Search file contents"),
    tool("WebFetch", "Web fetch", "Fetch a URL"),
    tool("WebSearch", "Web search", "Search the web"),
    tool("Task", "Subagents", "Spawn subagents"),
    tool("TodoWrite", "Todo list", "Track a task list"),
    tool("NotebookEdit", "Notebook edit", "Edit Jupyter notebooks"),
    tool("Skill", "Skills", "Invoke installed skills"),
    tool(
        "AskUserQuestion",
        "Ask user question",
        "Interactive question dialog (auto-disabled for task sessions)",
    ),
    tool("ExitPlanMode", "Plan approval", "Plan-mode approval dialog"),
];

const CODEX: &[ToolInfo] = &[tool("web_search", "Web search", "Search the web")];

const COPILOT: &[ToolInfo] = &[
    tool("shell", "Shell", "Run shell commands"),
    tool("view", "View", "Read files"),
    tool("create", "Create", "Create files"),
    tool("edit", "Edit", "Edit files"),
    tool("str_replace_editor", "Editor", "String-replace file editor"),
    tool("fetch", "Fetch", "Fetch a URL"),
    tool("task", "Task", "Run tracked subtasks"),
    tool("explore", "Explore", "Explore the codebase"),
    tool("plan", "Plan", "Produce a plan"),
    tool("ask_user", "Ask user", "Interactive question prompt"),
];

const OPENCODE: &[ToolInfo] = &[
    tool("bash", "Bash", "Run shell commands"),
    tool(
        "edit",
        "Edit / Write / Patch",
        "File mutations (edit, write and patch collapse)",
    ),
    tool("read", "Read", "Read files"),
    tool("grep", "Grep", "Search file contents"),
    tool("glob", "Glob", "Find files by pattern"),
    tool("list", "List", "List directories"),
    tool("webfetch", "Web fetch", "Fetch a URL"),
    tool("websearch", "Web search", "Search the web"),
    tool("todowrite", "Todo list", "Track a task list"),
    tool("task", "Subagents", "Spawn subagents"),
    tool("skill", "Skills", "Invoke installed skills"),
    tool("question", "Ask user", "Interactive question prompt"),
];

const PI: &[ToolInfo] = &[
    tool("bash", "Bash", "Run shell commands"),
    tool("read", "Read", "Read files"),
    tool("edit", "Edit", "Edit files"),
    tool("write", "Write", "Create or overwrite files"),
    tool("ask_question", "Ask user", "Interactive question prompt"),
];

const OMP: &[ToolInfo] = &[
    tool("read", "Read", "Read files"),
    tool("bash", "Bash", "Run shell commands"),
    tool("edit", "Edit", "Edit files"),
    tool("write", "Write", "Create or overwrite files"),
    tool("grep", "Grep", "Search file contents"),
    tool("glob", "Glob", "Find files by pattern"),
    tool("lsp", "LSP", "Language-server queries"),
    tool("python", "Python", "Run Python snippets"),
    tool("notebook", "Notebook", "Edit Jupyter notebooks"),
    tool("inspect_image", "Inspect image", "Look at image files"),
    tool("browser", "Browser", "Drive a browser"),
    tool("task", "Subagents", "Spawn subagents"),
    tool("todo", "Todo list", "Track a task list"),
    tool("web_search", "Web search", "Search the web"),
    tool("ask", "Ask user", "Interactive question prompt"),
];

/// Toggleable tools for a harness. Empty slice = the harness has no
/// enforceable disable surface (none today, but the contract allows it).
pub fn tools(h: HarnessId) -> &'static [ToolInfo] {
    match h {
        HarnessId::Claude => CLAUDE,
        HarnessId::Codex => CODEX,
        HarnessId::Copilot => COPILOT,
        HarnessId::Opencode => OPENCODE,
        HarnessId::Pi => PI,
        HarnessId::Omp => OMP,
    }
}

/// The static entry for one tool id — label/description backfill for
/// runtime-discovered lists.
pub fn static_info(h: HarnessId, id: &str) -> Option<&'static ToolInfo> {
    tools(h).iter().find(|t| t.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_is_total_and_ids_are_clean() {
        for h in HarnessId::ALL {
            let list = tools(h);
            let mut seen = std::collections::HashSet::new();
            for t in list {
                assert!(
                    t.id.chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '-')),
                    "{}: bad id {:?}",
                    h.name(),
                    t.id
                );
                assert!(seen.insert(t.id), "{}: duplicate id {:?}", h.name(), t.id);
                assert!(!t.label.is_empty());
            }
        }
    }

    #[test]
    fn spot_checks() {
        assert!(tools(HarnessId::Claude).iter().any(|t| t.id == "Bash"));
        assert!(
            tools(HarnessId::Claude)
                .iter()
                .any(|t| t.id == "AskUserQuestion")
        );
        assert_eq!(tools(HarnessId::Codex).len(), 1);
        assert!(tools(HarnessId::Omp).iter().any(|t| t.id == "web_search"));
    }
}
