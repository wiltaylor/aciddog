import { createSignal, For, Show } from 'solid-js';
import { Bot, Crown, Pin, Plus, ScanSearch, Trash2 } from 'lucide-solid';

import { Badge, Button, Input } from '@forge/ui';
import {
  deleteAgentDef,
  health,
  memoryVaults,
  pkgDiscoverTools,
  pkgHarnesses,
  saveAgentDef,
  submanAccounts,
  workspaceAgents,
  remoteControlCall,
} from '../../api/client';
import type {
  AgentDef,
  ApiScope,
  HarnessTool,
  MemoryVault,
  SubmanAccount,
  SystemPromptMode,
  VaultGrant,
  RemoteGrant,
  RemoteMachine,
} from '../../api/types';
import { PROVIDERS_FOR_HARNESS, TASK_HARNESSES } from '../../api/types';
import { createValueEffect } from '../../state/props';
import {
  accountsNeedingEnable,
  accountsUsableBy,
  findAccount,
  qualifySubscription,
  subscriptionKey,
} from '../../state/subscriptions';
import type { Notify } from '../taskman/notify';

interface DefEditor {
  // Definition name being edited; null = creating a new one.
  prevName: string | null;
  name: string;
  harness: string;
  model: string;
  prompt: string;
  systemPrompt: string;
  systemPromptMode: SystemPromptMode;
  // subman account ref (`provider/name`, or a legacy bare name kept as-is
  // when ambiguous); '' = the globally active account.
  subscription: string;
  vaults: VaultGrant[];
  disabledTools: string[];
  remotes: RemoteGrant[];
  // aciddog API grant: '' = none.
  apiScope: ApiScope | '';
  pinned: boolean;
  taskWorktree: boolean;
  mailbox: boolean;
  leader: boolean;
}

const DEFAULT_SYSTEM_PROMPT_MODES: Record<string, SystemPromptMode[]> = Object.fromEntries(
  TASK_HARNESSES.map((harness) => [
    harness,
    harness === 'copilot' ? [] : (['append', 'replace'] satisfies SystemPromptMode[]),
  ]),
);

// Agent-definition CRUD (spawning/attaching instances lives in the Agents
// sub-page — this owns the definitions in workspace.wcl).
export default function AgentDefsSection(props: { workspaceId: string; notify: Notify }) {
  const [defs, setDefs] = createSignal<AgentDef[]>([]);
  const [editor, setEditor] = createSignal<DefEditor | null>(null);
  const [saving, setSaving] = createSignal(false);
  const [harnessOptions, setHarnessOptions] = createSignal<string[]>(TASK_HARNESSES);
  const [availableVaults, setAvailableVaults] = createSignal<MemoryVault[]>([]);
  const [availableRemotes, setAvailableRemotes] = createSignal<RemoteMachine[]>([]);
  // Open-mode bridges issue API grants but cannot enforce their scope; the
  // editor says so rather than implying a boundary that isn't there.
  const [apiGrantsEnforced, setApiGrantsEnforced] = createSignal(true);
  // harness name → toggleable-tool catalog, from /api/pkg/harnesses.
  const [harnessTools, setHarnessTools] = createSignal<Record<string, HarnessTool[]>>({});
  // harness name → when its tool list was discovered (null = static table).
  const [harnessToolsAt, setHarnessToolsAt] = createSignal<Record<string, string | null>>({});
  const [harnessPromptModes, setHarnessPromptModes] = createSignal<
    Record<string, SystemPromptMode[]>
  >(DEFAULT_SYSTEM_PROMPT_MODES);
  const [discovering, setDiscovering] = createSignal(false);
  // Subscription accounts for the picker; [] when subman is unavailable.
  const [accounts, setAccounts] = createSignal<SubmanAccount[]>([]);

  // Only a real workspace change reloads and closes the editor — a background
  // /api/state refresh must leave an open form (and its unsaved edits) alone.
  createValueEffect(
    () => props.workspaceId,
    (workspaceId) => {
      setEditor(null);
      void workspaceAgents(workspaceId)
        .then((r) => setDefs(r.defs))
        .catch((e) =>
          props.notify(
            'danger',
            `Failed to load agents: ${e instanceof Error ? e.message : String(e)}`,
          ),
        );
      void memoryVaults(workspaceId)
        .then(setAvailableVaults)
        .catch((e) => {
          setAvailableVaults([]);
          props.notify(
            'danger',
            `Failed to load memory vaults: ${e instanceof Error ? e.message : String(e)}`,
          );
        });
      void remoteControlCall<{ machines: RemoteMachine[] }>('machine.list')
        .then((result) =>
          setAvailableRemotes(result.machines.filter((machine) => machine.approved)),
        )
        .catch(() => setAvailableRemotes([]));
    },
  );
  // Detected harnesses for the editor select; fall back to the static list.
  // Re-run after tool discovery so the checkboxes reflect the new catalog.
  const refreshHarnesses = () =>
    pkgHarnesses()
      .then((hs) => {
        const detected = hs.filter((h) => h.detected).map((h) => h.harness);
        if (detected.length) setHarnessOptions(detected);
        setHarnessTools(Object.fromEntries(hs.map((h) => [h.harness, h.tools ?? []])));
        setHarnessToolsAt(
          Object.fromEntries(hs.map((h) => [h.harness, h.tools_discovered_at ?? null])),
        );
        setHarnessPromptModes(
          Object.fromEntries(
            hs.map((h) => [
              h.harness,
              h.system_prompt_modes ?? (h.harness === 'copilot' ? [] : ['append', 'replace']),
            ]),
          ),
        );
      })
      .catch(() => {});
  void refreshHarnesses();

  // Probe the live harness for its real tool list (incl. MCP tools).
  const discoverTools = async (harness: string) => {
    setDiscovering(true);
    try {
      await pkgDiscoverTools(harness);
      await refreshHarnesses();
      props.notify('success', `Detected ${harness} tools`);
    } catch (err) {
      props.notify('danger', err instanceof Error ? err.message : String(err));
    } finally {
      setDiscovering(false);
    }
  };
  void submanAccounts()
    .then(setAccounts)
    .catch(() => setAccounts([]));
  // Installation-wide, so it is fetched once rather than per workspace.
  void health()
    .then((info) => setApiGrantsEnforced(info.apiGrantsEnforced !== false))
    .catch(() => setApiGrantsEnforced(true));

  // Accounts usable by a harness (any provider that supports it, with the
  // harness enabled on the account), and the selected one.
  const accountsFor = (harness: string) => accountsUsableBy(harness, accounts());
  const selectedAccount = (e: DefEditor) => findAccount(e.subscription, e.harness, accounts());
  // The account whose model list feeds the Model dropdown: the selected
  // subscription, else — only when the harness has a single provider — the
  // provider's active account (what a spawn without --subscription runs
  // on; a multi-provider harness like pi runs its OWN global login, so an
  // active-account guess would mislead). No account at all = free text.
  const modelAccount = (e: DefEditor) => {
    if (selectedAccount(e)) return selectedAccount(e);
    return (PROVIDERS_FOR_HARNESS[e.harness] ?? []).length === 1
      ? accountsFor(e.harness).find((a) => a.active)
      : undefined;
  };
  const accountMissing = (def: AgentDef) =>
    !!def.subscription && !findAccount(def.subscription, def.harness, accounts());

  const openEditor = (def?: AgentDef) =>
    setEditor(
      def
        ? {
            prevName: def.name,
            name: def.name,
            harness: def.harness,
            model: def.model ?? '',
            prompt: def.prompt ?? '',
            systemPrompt: def.system_prompt ?? '',
            systemPromptMode: def.system_prompt_mode ?? 'append',
            // Legacy bare refs get qualified on open when unambiguous.
            subscription: qualifySubscription(def.subscription ?? '', def.harness, accounts()),
            vaults: def.vaults ?? [],
            disabledTools: def.disabled_tools ?? [],
            remotes: def.remotes ?? [],
            apiScope: def.api?.scope ?? '',
            pinned: def.pinned,
            taskWorktree: def.task_worktree ?? true,
            mailbox: def.mailbox ?? true,
            leader: def.leader ?? false,
          }
        : {
            prevName: null,
            name: '',
            harness: harnessOptions()[0] ?? 'claude',
            model: '',
            prompt: '',
            systemPrompt: '',
            systemPromptMode: 'append',
            subscription: '',
            vaults: [],
            disabledTools: [],
            remotes: [],
            apiScope: '',
            pinned: false,
            taskWorktree: true,
            mailbox: true,
            leader: false,
          },
    );

  const save = async () => {
    const e = editor();
    if (!e) return;
    setSaving(true);
    try {
      const next = await saveAgentDef(
        props.workspaceId,
        {
          name: e.name.trim(),
          harness: e.harness,
          model: e.model.trim() || null,
          prompt: e.prompt || null,
          system_prompt: e.systemPrompt || null,
          system_prompt_mode: e.systemPrompt ? e.systemPromptMode : null,
          subscription: e.subscription || null,
          vaults: e.vaults,
          disabled_tools: e.disabledTools,
          remotes: e.remotes,
          api: e.apiScope ? { scope: e.apiScope } : null,
          pinned: e.pinned,
          task_worktree: e.taskWorktree,
          mailbox: e.mailbox,
          leader: e.leader,
        },
        e.prevName ?? undefined,
      );
      setDefs(next);
      setEditor(null);
      props.notify('success', e.prevName ? 'Agent saved' : 'Agent created');
    } catch (err) {
      props.notify('danger', err instanceof Error ? err.message : String(err));
    } finally {
      setSaving(false);
    }
  };

  const remove = async (def: AgentDef) => {
    if (!window.confirm(`Delete agent "${def.name}"? Running instances keep running.`)) return;
    try {
      setDefs(await deleteAgentDef(props.workspaceId, def.name));
      props.notify('success', `Deleted ${def.name}`);
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    }
  };

  return (
    <div class="ws-settings-section">
      <div class="ws-settings-section-head">
        <h2>Agent definitions</h2>
        <Button size="sm" variant="secondary" onClick={() => openEditor()}>
          <Plus size={13} /> New agent
        </Button>
      </div>
      <p class="ws-settings-hint">
        Pin an organizer to keep one supervised instance running for the lifetime of the workspace.
      </p>
      <For each={defs()}>
        {(def) => (
          <div class="ws-settings-row ws-settings-def">
            <Bot size={13} strokeWidth={1.5} />
            <span class="ws-settings-repo-name">{def.name}</span>
            <Badge tone="neutral">{def.harness}</Badge>
            <Show when={def.pinned}>
              <Badge tone="success">
                <Pin size={10} /> Always on
              </Badge>
            </Show>
            <Show when={def.leader}>
              <Badge tone="info">
                <Crown size={10} /> Leader
              </Badge>
            </Show>
            <Show when={def.mailbox === false}>
              <Badge tone="warning">no mailbox</Badge>
            </Show>
            <Show when={def.model}>
              <code>{def.model}</code>
            </Show>
            <Show when={def.subscription}>
              <Badge tone={accountMissing(def) ? 'danger' : 'info'}>
                {def.subscription}
                {accountMissing(def) ? ' (missing)' : ''}
              </Badge>
            </Show>
            <Show when={def.disabled_tools?.length}>
              <Badge tone="warning">{def.disabled_tools!.length} tools off</Badge>
            </Show>
            <Show when={def.remotes?.length}>
              <Badge tone="info">{def.remotes!.length} remote systems</Badge>
            </Show>
            <Show when={def.api}>
              {(grant) => (
                <Badge tone={grant().scope === 'global' ? 'danger' : 'warning'}>
                  aciddog API · {grant().scope}
                </Badge>
              )}
            </Show>
            <Show when={def.system_prompt}>
              <Badge tone={def.system_prompt_mode === 'replace' ? 'warning' : 'info'}>
                system · {def.system_prompt_mode ?? 'append'}
              </Badge>
            </Show>
            <Badge tone={def.task_worktree === false ? 'warning' : 'neutral'}>
              {def.task_worktree === false ? 'main checkout' : 'task worktree'}
            </Badge>
            <span class="ws-settings-def-actions">
              <Button size="sm" variant="ghost" onClick={() => openEditor(def)}>
                Edit
              </Button>
              <Button size="sm" variant="ghost" onClick={() => void remove(def)}>
                <Trash2 size={13} />
              </Button>
            </span>
          </div>
        )}
      </For>
      <Show when={editor()}>
        {(e) => (
          <form
            class="agent-def-editor"
            onSubmit={(ev) => {
              ev.preventDefault();
              void save();
            }}
          >
            <div class="agent-def-editor-grid">
              <Input
                label="Name"
                placeholder="kebab-case-slug"
                value={e().name}
                disabled={saving()}
                onInput={(ev: InputEvent & { currentTarget: HTMLInputElement }) =>
                  setEditor({ ...e(), name: ev.currentTarget.value })
                }
              />
              <label class="agent-def-field">
                <span>Harness</span>
                <select
                  class="agent-def-select"
                  value={e().harness}
                  disabled={saving()}
                  onInput={(ev) => {
                    const harness = ev.currentTarget.value;
                    const promptModes = harnessPromptModes()[harness] ?? [];
                    if (
                      e().systemPrompt &&
                      promptModes.length === 0 &&
                      !window.confirm(
                        `${harness} does not support per-session system prompts. Clear this system prompt and switch harness?`,
                      )
                    ) {
                      ev.currentTarget.value = e().harness;
                      return;
                    }
                    const valid = new Set((harnessTools()[harness] ?? []).map((t) => t.id));
                    setEditor({
                      ...e(),
                      harness,
                      // Tool ids and accounts are harness-specific; drop
                      // ones the new harness doesn't know (mirrors server
                      // validation).
                      disabledTools: e().disabledTools.filter((t) => valid.has(t)),
                      subscription: findAccount(e().subscription, harness, accounts())
                        ? qualifySubscription(e().subscription, harness, accounts())
                        : '',
                      systemPrompt: promptModes.length ? e().systemPrompt : '',
                      systemPromptMode: promptModes.includes(e().systemPromptMode)
                        ? e().systemPromptMode
                        : (promptModes[0] ?? 'append'),
                    });
                  }}
                >
                  <For each={harnessOptions()}>{(h) => <option value={h}>{h}</option>}</For>
                </select>
              </label>
              <Show when={(PROVIDERS_FOR_HARNESS[e().harness] ?? []).length > 0}>
                <label class="agent-def-field">
                  <span>Subscription</span>
                  <select
                    class="agent-def-select"
                    value={e().subscription}
                    disabled={saving()}
                    onInput={(ev) => setEditor({ ...e(), subscription: ev.currentTarget.value })}
                  >
                    <option value="">(active account)</option>
                    <For each={accountsFor(e().harness)}>
                      {(a) => <option value={subscriptionKey(a)}>{subscriptionKey(a)}</option>}
                    </For>
                    {/* Accounts that could serve this harness but don't
                        have it enabled: visible-but-disabled, so the
                        Settings toggle step is discoverable. */}
                    <For each={accountsNeedingEnable(e().harness, accounts())}>
                      {(a) => (
                        <option value={subscriptionKey(a)} disabled>
                          {subscriptionKey(a)} (enable {e().harness} in Settings → Subscriptions)
                        </option>
                      )}
                    </For>
                    {/* A referenced account that no longer exists stays
                        selectable so the def can be inspected and fixed. */}
                    <Show when={e().subscription && !selectedAccount(e())}>
                      <option value={e().subscription}>{e().subscription} (missing)</option>
                    </Show>
                  </select>
                </label>
              </Show>
              <Show
                when={modelAccount(e())}
                fallback={
                  <Input
                    label="Model"
                    placeholder="optional, e.g. claude-sonnet-5"
                    value={e().model}
                    disabled={saving()}
                    onInput={(ev: InputEvent & { currentTarget: HTMLInputElement }) =>
                      setEditor({ ...e(), model: ev.currentTarget.value })
                    }
                  />
                }
              >
                {(account) => (
                  <label class="agent-def-field">
                    <span>Model</span>
                    <select
                      class="agent-def-select"
                      value={e().model}
                      disabled={saving()}
                      onInput={(ev) => setEditor({ ...e(), model: ev.currentTarget.value })}
                    >
                      <option value="">(harness default)</option>
                      <For each={account().models}>{(m) => <option value={m}>{m}</option>}</For>
                      {/* Keep a saved model visible even if it left the
                          account's list — never silently drop it. */}
                      <Show when={e().model && !account().models.includes(e().model)}>
                        <option value={e().model}>{e().model} (not in the account's list)</option>
                      </Show>
                    </select>
                  </label>
                )}
              </Show>
            </div>
            <label class="agent-def-field">
              <span>Initial user prompt</span>
              <textarea
                class="agent-def-prompt"
                rows={5}
                placeholder="Submitted to the harness when an instance starts (optional)"
                value={e().prompt}
                disabled={saving()}
                onInput={(ev) => setEditor({ ...e(), prompt: ev.currentTarget.value })}
              />
            </label>
            <Show
              when={(harnessPromptModes()[e().harness] ?? []).length > 0}
              fallback={
                <div class="agent-system-prompt-unsupported">
                  <strong>System prompt unavailable</strong>
                  <span>{e().harness} has no safe native per-session system prompt override.</span>
                </div>
              }
            >
              <div class="agent-system-prompt-editor">
                <div class="agent-system-prompt-head">
                  <div>
                    <span>System prompt</span>
                    <small>Applied before the initial user prompt and memory context.</small>
                  </div>
                  <label>
                    Mode
                    <select
                      class="agent-def-select"
                      value={e().systemPromptMode}
                      disabled={saving()}
                      onInput={(ev) =>
                        setEditor({
                          ...e(),
                          systemPromptMode: ev.currentTarget.value as SystemPromptMode,
                        })
                      }
                    >
                      <For each={harnessPromptModes()[e().harness] ?? []}>
                        {(mode) => <option value={mode}>{mode}</option>}
                      </For>
                    </select>
                  </label>
                </div>
                <textarea
                  class="agent-def-prompt"
                  rows={6}
                  placeholder="Role, behavior and constraints for this agent (optional)"
                  value={e().systemPrompt}
                  disabled={saving()}
                  onInput={(ev) => setEditor({ ...e(), systemPrompt: ev.currentTarget.value })}
                />
                <Show when={e().systemPromptMode === 'replace' && e().systemPrompt}>
                  <p class="agent-system-prompt-warning">
                    Replace removes the harness default and built-in system guidance. Tool behavior
                    may change.
                  </p>
                </Show>
              </div>
            </Show>
            <fieldset class="agent-def-field">
              <legend>Memory vault access</legend>
              <For each={availableVaults()}>
                {(vault) => {
                  const selector = `${vault.scope}/${vault.name}`;
                  const grant = () => e().vaults.find((item) => item.vault === selector);
                  return (
                    <div class="memory-grant-row">
                      <label>
                        <input
                          type="checkbox"
                          checked={!!grant()}
                          onChange={(ev) =>
                            setEditor({
                              ...e(),
                              vaults: ev.currentTarget.checked
                                ? [...e().vaults, { vault: selector, access: 'read' }]
                                : e().vaults.filter((item) => item.vault !== selector),
                            })
                          }
                        />
                        <span>{selector}</span>
                      </label>
                      <Show when={grant()}>
                        {(current) => (
                          <select
                            class="agent-def-select"
                            value={current().access}
                            onInput={(ev) =>
                              setEditor({
                                ...e(),
                                vaults: e().vaults.map((item) =>
                                  item.vault === selector
                                    ? {
                                        ...item,
                                        access: ev.currentTarget.value as 'read' | 'write',
                                      }
                                    : item,
                                ),
                              })
                            }
                          >
                            <option value="read">Read only</option>
                            <option value="write">Read and write</option>
                          </select>
                        )}
                      </Show>
                    </div>
                  );
                }}
              </For>
            </fieldset>
            <fieldset class="agent-def-field">
              <legend>aciddog API access</legend>
              <p class="ws-settings-hint">
                Instances are spawned with an API key and endpoint in their environment and can
                drive aciddog itself — create tasks, spawn agents, edit definitions. Global reaches
                the whole installation. The agent also has a shell here, so it can edit
                workspace.wcl directly: this is a guard-rail, not a sandbox.
              </p>
              <select
                class="agent-def-select"
                value={e().apiScope}
                onInput={(ev) =>
                  setEditor({ ...e(), apiScope: ev.currentTarget.value as ApiScope | '' })
                }
              >
                <option value="">None</option>
                <option value="workspace">This workspace</option>
                <option value="global">Global (whole installation)</option>
              </select>
              <Show when={e().apiScope && !apiGrantsEnforced()}>
                <p class="ws-settings-hint">
                  Auth is disabled on this bridge (no FORGE_JWT_SECRET), so the scope is{' '}
                  <strong>not enforced</strong> — every route is open to everyone regardless of the
                  grant.
                </p>
              </Show>
            </fieldset>
            <fieldset class="agent-def-field">
              <legend>Remote systems</legend>
              <p class="ws-settings-hint">
                Grants are scoped to this agent definition. Interactive PTY and elevation require
                separate permission.
              </p>
              <Show
                when={availableRemotes().length}
                fallback={
                  <p class="ws-settings-hint">No approved remote machines are registered.</p>
                }
              >
                <For each={availableRemotes()}>
                  {(machine) => {
                    const grant = () => e().remotes.find((item) => item.machine === machine.name);
                    const update = (change: Partial<RemoteGrant>) =>
                      setEditor({
                        ...e(),
                        remotes: e().remotes.map((item) =>
                          item.machine === machine.name ? { ...item, ...change } : item,
                        ),
                      });
                    return (
                      <div class="remote-grant-row">
                        <label>
                          <input
                            type="checkbox"
                            checked={!!grant()}
                            disabled={saving()}
                            onChange={(event) =>
                              setEditor({
                                ...e(),
                                remotes: event.currentTarget.checked
                                  ? [
                                      ...e().remotes,
                                      {
                                        machine: machine.name,
                                        elevation: false,
                                        interactive: false,
                                        blocked_commands: [],
                                      },
                                    ]
                                  : e().remotes.filter((item) => item.machine !== machine.name),
                              })
                            }
                          />
                          <strong>{machine.display_name || machine.name}</strong>
                          <Badge tone="neutral">{machine.kind}</Badge>
                        </label>
                        <Show when={grant()}>
                          {(current) => (
                            <div class="remote-grant-controls">
                              <label>
                                <input
                                  type="checkbox"
                                  checked={current().elevation}
                                  onChange={(event) =>
                                    update({ elevation: event.currentTarget.checked })
                                  }
                                />
                                Elevation
                              </label>
                              <label>
                                <input
                                  type="checkbox"
                                  checked={current().interactive}
                                  onChange={(event) =>
                                    update({ interactive: event.currentTarget.checked })
                                  }
                                />
                                Raw interactive PTY
                              </label>
                              <textarea
                                rows={2}
                                placeholder="Additional blocked regexes, one per line"
                                value={current().blocked_commands.join('\n')}
                                onInput={(event) =>
                                  update({
                                    blocked_commands: event.currentTarget.value
                                      .split('\n')
                                      .map((value) => value.trim())
                                      .filter(Boolean),
                                  })
                                }
                              />
                            </div>
                          )}
                        </Show>
                      </div>
                    );
                  }}
                </For>
              </Show>
            </fieldset>
            <fieldset class="agent-def-field">
              <legend>
                Tools
                <Button
                  size="sm"
                  variant="ghost"
                  icon={ScanSearch}
                  disabled={saving() || discovering()}
                  title="Detect this harness's real tools, including MCP ones (spawns a headless session; needs the harness to be logged in; up to ~2 min)"
                  onClick={() => void discoverTools(e().harness)}
                >
                  {discovering() ? 'Detecting…' : 'Detect tools'}
                </Button>
              </legend>
              <Show when={harnessToolsAt()[e().harness]}>
                <p class="ws-settings-hint">
                  Detected from the harness{' '}
                  {new Date(harnessToolsAt()[e().harness]!).toLocaleString()}
                </p>
              </Show>
              <Show
                when={(harnessTools()[e().harness] ?? []).length}
                fallback={
                  <p class="ws-settings-hint">
                    {Object.keys(harnessTools()).length
                      ? 'No toggleable tools known for this harness — try Detect tools.'
                      : 'Tool catalog unavailable.'}
                  </p>
                }
              >
                <For each={harnessTools()[e().harness] ?? []}>
                  {(tool) => (
                    <div class="memory-grant-row">
                      <label title={tool.description}>
                        <input
                          type="checkbox"
                          checked={!e().disabledTools.includes(tool.id)}
                          disabled={saving()}
                          onChange={(ev) =>
                            setEditor({
                              ...e(),
                              disabledTools: ev.currentTarget.checked
                                ? e().disabledTools.filter((t) => t !== tool.id)
                                : [...e().disabledTools, tool.id],
                            })
                          }
                        />
                        <span>{tool.label}</span>
                      </label>
                    </div>
                  )}
                </For>
                {/* Saved ids the catalog no longer knows stay visible so
                    they can be re-enabled rather than silently dropped. */}
                <For
                  each={e().disabledTools.filter(
                    (t) => !(harnessTools()[e().harness] ?? []).some((tool) => tool.id === t),
                  )}
                >
                  {(tool) => (
                    <div class="memory-grant-row">
                      <label>
                        <input
                          type="checkbox"
                          checked={false}
                          disabled={saving()}
                          onChange={() =>
                            setEditor({
                              ...e(),
                              disabledTools: e().disabledTools.filter((t) => t !== tool),
                            })
                          }
                        />
                        <span>{tool} (unknown)</span>
                      </label>
                    </div>
                  )}
                </For>
              </Show>
            </fieldset>
            <label class="pinned-agent-control">
              <input
                type="checkbox"
                checked={e().taskWorktree}
                disabled={saving()}
                onChange={(ev) => setEditor({ ...e(), taskWorktree: ev.currentTarget.checked })}
              />
              <span class="pinned-agent-switch" aria-hidden="true" />
              <span>
                <strong>Open task assignments in their worktree</strong>
                <small>
                  Clear this for merge agents that should start in the repository's main checkout.
                </small>
              </span>
            </label>
            <label class="pinned-agent-control">
              <input
                type="checkbox"
                checked={e().pinned}
                disabled={saving()}
                onChange={(ev) => setEditor({ ...e(), pinned: ev.currentTarget.checked })}
              />
              <span class="pinned-agent-switch" aria-hidden="true" />
              <span>
                <strong>Keep this agent running</strong>
                <small>Start it with the workspace and reopen it whenever it exits.</small>
              </span>
            </label>
            <label class="pinned-agent-control">
              <input
                type="checkbox"
                checked={e().mailbox}
                disabled={saving()}
                onChange={(ev) => setEditor({ ...e(), mailbox: ev.currentTarget.checked })}
              />
              <span class="pinned-agent-switch" aria-hidden="true" />
              <span>
                <strong>Give this agent a mailbox</strong>
                <small>
                  Mail can be addressed to it, and unread mail wakes an instance to read it. Without
                  one it cannot be a column auto-assignment target.
                </small>
              </span>
            </label>
            <label class="pinned-agent-control">
              <input
                type="checkbox"
                checked={e().leader}
                disabled={saving()}
                onChange={(ev) => setEditor({ ...e(), leader: ev.currentTarget.checked })}
              />
              <span class="pinned-agent-switch" aria-hidden="true" />
              <span>
                <strong>Leader</strong>
                <small>
                  Show this agent in the workspace sidebar; clicking it opens its running instance.
                </small>
              </span>
            </label>
            <div class="agent-def-editor-actions">
              <Button
                size="sm"
                variant="ghost"
                type="button"
                disabled={saving()}
                onClick={() => setEditor(null)}
              >
                Cancel
              </Button>
              <Button
                size="sm"
                variant="primary"
                type="submit"
                disabled={saving() || !e().name.trim()}
              >
                {e().prevName ? 'Save agent' : 'Create agent'}
              </Button>
            </div>
          </form>
        )}
      </Show>
    </div>
  );
}
