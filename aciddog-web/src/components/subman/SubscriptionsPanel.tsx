import { createEffect, createMemo, createSignal, For, onCleanup, onMount, Show } from 'solid-js';
import { Download, Plus, RefreshCw, ScanSearch, Trash2, X } from 'lucide-solid';

import { Badge, Button, Card, Input } from '@forge/ui';
import {
  submanAccounts,
  submanDiscoverModels,
  submanImport,
  submanLoginKey,
  submanRemove,
  submanSetHarnesses,
  submanSetModels,
  submanSwitch,
} from '../../api/client';
import {
  HARNESSES_FOR_PROVIDER,
  HOME_HARNESS,
  SUBMAN_PROVIDERS,
  SUBMAN_LOGIN_PROVIDERS,
  SUBMAN_DISCOVER_PROVIDERS,
  accountHarnesses,
} from '../../api/types';
import type { SubmanAccount, SubmanProvider, SubmanUsageReport } from '../../api/types';
import {
  agentCountDetail,
  agentCountLabel,
  agentCountsBySubscription,
  overviewStore,
} from '../../state/overview';
import { loadUsage, usageLoading, usageReports } from '../../state/subman';
import type { createSessionStore } from '../../state/session';

type Session = ReturnType<typeof createSessionStore>;

const sessions = (count: number) => `${count} running session${count === 1 ? '' : 's'}`;

const PROVIDER_LABELS: Record<SubmanProvider, string> = {
  claude: 'Claude',
  copilot: 'GitHub Copilot',
  openai: 'OpenAI (Codex)',
  zai: 'Z.ai GLM',
};

// Settings → Accounts → Subscriptions: multiple named accounts per provider,
// backed by aciddog-subman through the bridge. Switching swaps the harness's
// credential files; interactive logins open a terminal pane running
// `aciddog-subman login <provider>` (zai takes an API key inline instead).
export default function SubscriptionsPanel(props: {
  session: Session;
  notify: (tone: 'success' | 'danger', text: string) => void;
  onClose: () => void;
}) {
  const [accounts, setAccounts] = createSignal<SubmanAccount[]>([]);
  const [loading, setLoading] = createSignal(true);
  const [busy, setBusy] = createSignal<string | null>(null);
  // Which provider's add-account form is open.
  const [adding, setAdding] = createSignal<SubmanProvider | null>(null);

  async function load() {
    setLoading(true);
    try {
      setAccounts(await submanAccounts());
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  }
  onMount(() => {
    void load();
    void loadUsage();
    // The cross-workspace session snapshot behind the per-account agent
    // counts. Refcounted, so this does not disturb the Dashboard's polling.
    overviewStore.start();
  });
  onCleanup(() => overviewStore.stop());

  // Live sessions per account, refreshed by overview.ts's bus-driven refetch
  // (500 ms debounce) with its 30 s interval as the backstop — no second
  // socket, no second timer.
  const agentCounts = createMemo(() =>
    agentCountsBySubscription(overviewStore.state.agents, accounts()),
  );
  const countFor = (provider: SubmanProvider, name: string) =>
    agentCounts().byKey.get(`${provider}/${name}`);
  const totalFor = (provider: SubmanProvider, name: string) => countFor(provider, name)?.total ?? 0;

  // The ticket's "indicate this near the delete/switch actions". Neither
  // button is ever disabled: an account with a wedged session must stay
  // switchable and removable.
  //
  // The two actions endanger different sessions, so they count different rows.
  // Removing this account's snapshot matters to the sessions on *it*; making it
  // active swaps credential files under the sessions on the account that is
  // active *now* (ref-less ones especially — they silently continue on the new
  // account's credentials).
  const removeTitle = (provider: SubmanProvider, name: string) => {
    const running = totalFor(provider, name);
    return running > 0
      ? `Delete the stored account snapshot — ${sessions(running)} still using it`
      : 'Delete the stored account snapshot';
  };
  const switchTitle = (provider: SubmanProvider, name: string) => {
    const current = accounts().find((a) => a.provider === provider && a.active);
    const running = current ? totalFor(provider, current.name) : 0;
    const base = `Make '${name}' the active ${PROVIDER_LABELS[provider]} account`;
    return current && running > 0
      ? `${base} — switching swaps credential files under ${sessions(running)} on '${current.name}'`
      : base;
  };

  // A finished login pane (title "login: <provider>") means new credentials:
  // reload accounts + usage when one disappears.
  const loginPaneCount = createMemo(
    () => props.session.state.panes.filter((p) => p.title.startsWith('login: ')).length,
  );
  let prevLoginPanes = 0;
  createEffect(() => {
    const count = loginPaneCount();
    if (count < prevLoginPanes) {
      void load();
      void loadUsage(true);
    }
    prevLoginPanes = count;
  });

  async function run(label: string, fn: () => Promise<unknown>, ok: string) {
    setBusy(label);
    try {
      await fn();
      props.notify('success', ok);
      await load();
      void loadUsage(true);
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  }

  // Open a terminal pane running the interactive login and leave Settings so
  // the user lands on it.
  async function openLoginPane(provider: SubmanProvider, name: string) {
    await props.session.addPane('terminal', { submanLogin: { provider, name } });
    props.onClose();
  }

  const byProvider = (provider: SubmanProvider) =>
    accounts().filter((a) => a.provider === provider);
  const usageFor = (provider: SubmanProvider, name: string): SubmanUsageReport | undefined =>
    usageReports().find((r) => r.provider === provider && r.name === name);

  return (
    <div class="settings-section">
      <h2>Subscriptions</h2>
      <p class="sub">
        AI subscriptions managed by aciddog-subman. Switching an account swaps the harness's
        credential files in place; agents launched afterwards use the active account. The badge on
        an account counts the agent sessions running on it right now — including sessions launched
        with no subscription, which spend whatever account is active for their harness.
      </p>
      {/* Sessions no card can honestly claim: pi/omp with no subscription (three
          candidate providers), or a ref naming an account that is no longer
          stored. Stated rather than dropped, so silence never implies zero.
          Gated on the same load as the rows: until the accounts fetch lands
          `accounts()` is empty, so EVERY live session fails both attribution
          paths and this line would name sessions unidentifiable that it is
          about to attribute correctly a moment later. */}
      <Show when={!loading() && agentCounts().unattributable > 0}>
        <p class="sub">
          {sessions(agentCounts().unattributable)} on an unidentified account — launched with no
          subscription on a multi-provider harness (pi/omp), or on an account that is no longer
          stored.
        </p>
      </Show>
      <div class="sub-toolbar">
        <Button
          variant="ghost"
          size="sm"
          icon={RefreshCw}
          disabled={usageLoading()}
          onClick={() => void loadUsage(true)}
        >
          {usageLoading() ? 'Refreshing usage…' : 'Refresh usage'}
        </Button>
      </div>
      <Show when={!loading()} fallback={<p class="sub plug-busy">Loading accounts…</p>}>
        <For each={SUBMAN_PROVIDERS}>
          {(provider) => (
            <Card
              title={PROVIDER_LABELS[provider]}
              padded={byProvider(provider).length === 0}
              action={
                <Button
                  variant="ghost"
                  size="sm"
                  icon={Plus}
                  disabled={busy() !== null}
                  onClick={() => setAdding(adding() === provider ? null : provider)}
                >
                  Add subscription
                </Button>
              }
            >
              <Show when={adding() === provider}>
                <AddAccountForm
                  provider={provider}
                  busy={busy() !== null}
                  onLogin={(name) => void openLoginPane(provider, name)}
                  onSaveKey={(name, key) =>
                    void run(
                      `key-${provider}`,
                      () => submanLoginKey(name, key),
                      `${PROVIDER_LABELS[provider]} key stored as '${name}'`,
                    ).then(() => setAdding(null))
                  }
                  onImport={(name) =>
                    void run(
                      `import-${provider}`,
                      () => submanImport(provider, name),
                      `Imported current login as '${name}'`,
                    ).then(() => setAdding(null))
                  }
                />
              </Show>
              <Show
                when={byProvider(provider).length > 0}
                fallback={
                  <div class="empty">
                    <span>No accounts yet.</span>
                    <Show when={SUBMAN_LOGIN_PROVIDERS.includes(provider)}>
                      <Button
                        size="sm"
                        icon={Download}
                        disabled={busy() !== null}
                        title="Adopt the harness's current login as an account"
                        onClick={() =>
                          void run(
                            `import-${provider}`,
                            () => submanImport(provider, 'main'),
                            "Imported current login as 'main'",
                          )
                        }
                      >
                        Import current login
                      </Button>
                    </Show>
                  </div>
                }
              >
                <table class="ftable">
                  <thead>
                    <tr>
                      <th>Account</th>
                      <th>Plan</th>
                      <Show when={HARNESSES_FOR_PROVIDER[provider].length > 0}>
                        <th>Harnesses</th>
                      </Show>
                      <th>Models</th>
                      <th>Usage</th>
                      <th />
                    </tr>
                  </thead>
                  <tbody>
                    <For each={byProvider(provider)}>
                      {(a) => (
                        <tr>
                          <td>
                            <div class="sub-account">
                              <span>{a.name}</span>
                              <Show when={a.active}>
                                <Badge tone="success" dot>
                                  active
                                </Badge>
                              </Show>
                              {/* Omitted at 0: a row of grey zeros would bury
                                  the signal this badge exists for. */}
                              <Show when={countFor(provider, a.name)}>
                                {(count) => (
                                  <span title={agentCountDetail(count())}>
                                    <Badge tone="info">{agentCountLabel(count())}</Badge>
                                  </span>
                                )}
                              </Show>
                            </div>
                            <Show when={a.label}>
                              <div class="sub-label col-mono">{a.label}</div>
                            </Show>
                          </td>
                          <td>{a.plan ?? '—'}</td>
                          <Show when={HARNESSES_FOR_PROVIDER[provider].length > 0}>
                            <td>
                              <HarnessToggles
                                busy={busy() !== null}
                                supported={HARNESSES_FOR_PROVIDER[provider]}
                                home={HOME_HARNESS[provider]}
                                enabled={accountHarnesses(a)}
                                onChange={(harnesses) =>
                                  void run(
                                    `harnesses-${provider}-${a.name}`,
                                    () => submanSetHarnesses(provider, a.name, harnesses),
                                    `Updated ${provider}/${a.name} harnesses`,
                                  )
                                }
                              />
                            </td>
                          </Show>
                          <td>
                            <ModelsEditor
                              busy={busy() !== null}
                              models={a.models ?? []}
                              onChange={(models) =>
                                void run(
                                  `models-${provider}-${a.name}`,
                                  () => submanSetModels(provider, a.name, models),
                                  `Updated ${provider}/${a.name} models`,
                                )
                              }
                            />
                            <Show when={SUBMAN_DISCOVER_PROVIDERS.includes(provider)}>
                              <Button
                                size="sm"
                                variant="ghost"
                                icon={ScanSearch}
                                disabled={busy() !== null || (provider === 'copilot' && !a.active)}
                                title={
                                  provider === 'copilot' && !a.active
                                    ? 'Copilot discovery reads the live login — make the account active first'
                                    : 'Scrape the model list from the harness (spawns a headless session; can take a couple of minutes)'
                                }
                                onClick={() =>
                                  void run(
                                    `discover-${provider}-${a.name}`,
                                    () => submanDiscoverModels(provider, a.name),
                                    `Discovered ${provider}/${a.name} models`,
                                  )
                                }
                              >
                                {busy() === `discover-${provider}-${a.name}`
                                  ? 'Discovering…'
                                  : 'Discover'}
                              </Button>
                            </Show>
                          </td>
                          <td class="sub-usage-cell">
                            <UsageBars report={usageFor(provider, a.name)} />
                          </td>
                          <td>
                            <span class="plug-actions">
                              <Show when={!a.active}>
                                <Button
                                  size="sm"
                                  disabled={busy() !== null}
                                  title={switchTitle(provider, a.name)}
                                  onClick={() =>
                                    void run(
                                      `switch-${provider}-${a.name}`,
                                      () => submanSwitch(provider, a.name),
                                      `Switched ${provider} to '${a.name}'`,
                                    )
                                  }
                                >
                                  Make active
                                </Button>
                              </Show>
                              <Button
                                size="sm"
                                variant="ghost"
                                icon={Trash2}
                                disabled={busy() !== null}
                                title={removeTitle(provider, a.name)}
                                onClick={() =>
                                  void run(
                                    `remove-${provider}-${a.name}`,
                                    () => submanRemove(provider, a.name),
                                    `Removed ${provider}/${a.name}`,
                                  )
                                }
                              >
                                Remove
                              </Button>
                            </span>
                          </td>
                        </tr>
                      )}
                    </For>
                  </tbody>
                </table>
              </Show>
            </Card>
          )}
        </For>
      </Show>
    </div>
  );
}

// Per-window usage bars for the account's usage report. Every account gets
// one (parked accounts are fetched from their snapshots server-side; a
// stale token shows as "unavailable" with the reason in the tooltip).
function UsageBars(props: { report?: SubmanUsageReport }) {
  return (
    <Show when={props.report} fallback={<span class="sub-muted">…</span>}>
      {(report) => (
        <Show
          when={report().ok}
          fallback={
            <span class="sub-usage-error" title={report().error ?? undefined}>
              unavailable
            </span>
          }
        >
          <div class="sub-usage">
            <For each={report().windows}>
              {(w) => (
                <div
                  class="sub-usage-row"
                  title={
                    w.resets_at ? `Resets ${new Date(w.resets_at).toLocaleString()}` : undefined
                  }
                >
                  <span class="sub-usage-label">{w.label}</span>
                  <div class="sub-usage-bar">
                    <div
                      class="sub-usage-fill"
                      classList={{
                        'is-warning': w.used_pct >= 70 && w.used_pct < 90,
                        'is-danger': w.used_pct >= 90,
                      }}
                      style={{ width: `${Math.min(100, Math.max(0, w.used_pct))}%` }}
                    />
                  </div>
                  <span class="sub-usage-pct col-mono">{Math.round(w.used_pct)} %</span>
                </div>
              )}
            </For>
          </div>
        </Show>
      )}
    </Show>
  );
}

// Toggle chips for the harnesses a subscription is enabled for — "add the
// same subscription to multiple harnesses". The provider's home harness
// owns the credential snapshot and is locked on; the rest toggle freely
// (zai has no home harness — nothing is locked). Enabled harnesses share
// the account's credentials with live token sync between running sessions.
function HarnessToggles(props: {
  busy: boolean;
  supported: string[];
  home: string | undefined;
  enabled: string[];
  onChange: (harnesses: string[]) => void;
}) {
  const home = () => props.home;
  const toggle = (harness: string) => {
    const next = props.enabled.includes(harness)
      ? props.enabled.filter((h) => h !== harness)
      : [...props.enabled, harness];
    // Keep the supported-list order stable regardless of click order.
    props.onChange(props.supported.filter((h) => next.includes(h)));
  };
  return (
    <div class="sub-harnesses">
      <For each={props.supported}>
        {(harness) => {
          const on = () => props.enabled.includes(harness);
          const locked = () => harness === home();
          return (
            <button
              type="button"
              class="sub-harness-chip col-mono"
              classList={{ 'is-on': on(), 'is-locked': locked() }}
              disabled={props.busy || locked()}
              title={
                locked()
                  ? `${harness} owns this provider's credentials and is always enabled`
                  : on()
                    ? `Disable this subscription for ${harness}`
                    : `Let ${harness} run on this subscription (credentials stay in sync across harnesses)`
              }
              onClick={() => toggle(harness)}
            >
              {harness}
            </button>
          );
        }}
      </For>
    </div>
  );
}

// Chip editor for the account's model list. Removing the last chip resets
// the account to the provider's default models (server-side --clear).
function ModelsEditor(props: {
  busy: boolean;
  models: string[];
  onChange: (models: string[]) => void;
}) {
  const [draft, setDraft] = createSignal('');
  const draftOk = () => {
    const m = draft().trim();
    return m.length > 0 && m.length <= 128 && !m.startsWith('-') && !/[\s\p{Cc}]/u.test(m);
  };
  const add = () => {
    if (!draftOk()) return;
    const m = draft().trim();
    if (!props.models.includes(m)) props.onChange([...props.models, m]);
    setDraft('');
  };
  return (
    <div class="sub-models">
      <div class="sub-models-chips">
        <For each={props.models}>
          {(m) => (
            <span class="sub-model-chip col-mono">
              {m}
              <button
                type="button"
                class="sub-model-remove"
                title={`Remove ${m}`}
                disabled={props.busy}
                onClick={() => props.onChange(props.models.filter((x) => x !== m))}
              >
                <X size={10} />
              </button>
            </span>
          )}
        </For>
      </div>
      <form
        class="sub-models-add"
        onSubmit={(ev) => {
          ev.preventDefault();
          add();
        }}
      >
        <input
          class="finput sub-models-input"
          placeholder="add model…"
          value={draft()}
          disabled={props.busy}
          onInput={(ev) => setDraft(ev.currentTarget.value)}
        />
        <Button size="sm" variant="ghost" type="submit" disabled={props.busy || !draftOk()}>
          <Plus size={12} />
        </Button>
      </form>
    </div>
  );
}

// Inline add-account form: name (+ API key for zai), then either an
// interactive login pane or the key mutation.
function AddAccountForm(props: {
  provider: SubmanProvider;
  busy: boolean;
  onLogin: (name: string) => void;
  onSaveKey: (name: string, key: string) => void;
  onImport: (name: string) => void;
}) {
  const [name, setName] = createSignal('default');
  const [key, setKey] = createSignal('');
  const interactive = () => SUBMAN_LOGIN_PROVIDERS.includes(props.provider);
  const nameOk = () => /^[a-z0-9]+(-[a-z0-9]+)*$/.test(name()) && name().length <= 64;

  return (
    <div class="sub-add-form">
      <Input
        label="Account name"
        value={name()}
        error={!nameOk()}
        help={nameOk() ? undefined : 'lowercase kebab-case, e.g. work or personal-2'}
        onInput={(e: InputEvent) => setName((e.currentTarget as HTMLInputElement).value)}
      />
      <Show
        when={interactive()}
        fallback={
          <>
            <Input
              label="API key"
              name="zai-api-key"
              type="password"
              autocomplete="off"
              data-1p-ignore=""
              value={key()}
              onInput={(e: InputEvent) => setKey((e.currentTarget as HTMLInputElement).value)}
            />
            <Button
              disabled={props.busy || !nameOk() || !key().trim()}
              onClick={() => props.onSaveKey(name(), key().trim())}
            >
              Save key
            </Button>
          </>
        }
      >
        <span class="plug-actions">
          <Button disabled={props.busy || !nameOk()} onClick={() => props.onLogin(name())}>
            Log in
          </Button>
          <Button
            variant="ghost"
            disabled={props.busy || !nameOk()}
            title="Adopt the harness's current login instead of a fresh one"
            onClick={() => props.onImport(name())}
          >
            Import current login
          </Button>
        </span>
      </Show>
    </div>
  );
}
