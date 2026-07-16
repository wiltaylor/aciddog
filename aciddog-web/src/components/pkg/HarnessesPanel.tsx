import { createSignal, For, onMount, Show } from 'solid-js';
import { Download, MessageSquareText, RefreshCw, ScanSearch, Trash2 } from 'lucide-solid';

import { Badge, Button, Card } from '@forge/ui';
import {
  pkgHarnesses,
  pkgHarnessInstall,
  pkgHarnessUpdate,
  runnerHarnessDefaults,
  saveRunnerHarnessDefault,
} from '../../api/client';
import type { HarnessPromptDefault, HarnessStatus, SystemPromptMode } from '../../api/types';

// Settings → Packages → Harnesses: install/update the agent CLIs themselves
// via aciddog-pkg. One op at a time (the bridge serializes them anyway).
export default function HarnessesPanel(props: {
  notify: (tone: 'success' | 'danger', text: string) => void;
}) {
  const [rows, setRows] = createSignal<HarnessStatus[]>([]);
  const [loading, setLoading] = createSignal(true);
  const [busy, setBusy] = createSignal<string | null>(null);
  const [defaults, setDefaults] = createSignal<HarnessPromptDefault[]>([]);
  const [editing, setEditing] = createSignal<HarnessPromptDefault | null>(null);

  async function load(refresh = false) {
    setLoading(true);
    try {
      const [harnesses, promptDefaults] = await Promise.all([
        pkgHarnesses(refresh),
        runnerHarnessDefaults(),
      ]);
      setRows(harnesses);
      setDefaults(promptDefaults);
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
  }

  const defaultFor = (harness: string) => defaults().find((value) => value.harness === harness);
  const modesFor = (row: HarnessStatus): SystemPromptMode[] =>
    row.system_prompt_modes ?? (row.harness === 'copilot' ? [] : ['append', 'replace']);

  function editDefault(row: HarnessStatus) {
    const current = defaultFor(row.harness);
    setEditing({
      harness: row.harness,
      prompt: current?.prompt ?? '',
      mode: current?.mode ?? 'append',
    });
  }

  async function saveDefault(value: HarnessPromptDefault) {
    setBusy(`prompt:${value.harness}`);
    try {
      setDefaults(await saveRunnerHarnessDefault(value.harness, value.prompt, value.mode));
      setEditing(null);
      props.notify('success', `Saved ${value.harness} system prompt default`);
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(null);
    }
  }
  onMount(() => void load());

  async function run(label: string, fn: () => Promise<unknown>, ok: string) {
    setBusy(label);
    try {
      await fn();
      props.notify('success', ok);
      await load();
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  }

  return (
    <div class="settings-section">
      <h2>Harnesses</h2>
      <p class="sub">
        Agent CLIs managed by aciddog-pkg. Installs run in the container and land in{' '}
        <span class="col-mono">~/.local</span>.
      </p>
      <Card
        title="Installed harnesses"
        padded={false}
        action={
          <span class="plug-actions">
            <Button
              variant="ghost"
              size="sm"
              icon={ScanSearch}
              disabled={busy() !== null || loading()}
              title="Re-probe the installed CLIs (the list is cached; use after installing a harness from a terminal)"
              onClick={() => void load(true)}
            >
              {loading() ? 'Probing…' : 'Refresh'}
            </Button>
            <Button
              variant="ghost"
              size="sm"
              icon={RefreshCw}
              disabled={busy() !== null || loading()}
              onClick={() => void run('update-all', () => pkgHarnessUpdate(), 'Harnesses updated')}
            >
              Update all
            </Button>
          </span>
        }
      >
        <Show when={!loading()} fallback={<p class="sub plug-busy">Probing harnesses…</p>}>
          <table class="ftable">
            <thead>
              <tr>
                <th>Harness</th>
                <th>Status</th>
                <th>Version</th>
                <th>Binary</th>
                <th />
              </tr>
            </thead>
            <tbody>
              <For each={rows()}>
                {(h) => (
                  <tr>
                    <td>{h.harness}</td>
                    <td>
                      <Badge tone={h.detected ? 'success' : 'neutral'} dot>
                        {h.detected ? 'detected' : 'not installed'}
                      </Badge>
                    </td>
                    <td class="col-mono">{h.version ?? '—'}</td>
                    <td class="col-mono">
                      {h.binary ?? '—'}
                      <Show when={h.system_managed}>
                        {' '}
                        <Badge tone="warning">system</Badge>
                      </Show>
                    </td>
                    <td>
                      <span class="plug-actions">
                        <Show
                          when={h.detected}
                          fallback={
                            <Button
                              size="sm"
                              icon={Download}
                              disabled={busy() !== null || h.system_managed}
                              title={
                                h.system_managed
                                  ? 'Managed by the OS package manager'
                                  : `Install ${h.harness}`
                              }
                              onClick={() =>
                                void run(
                                  h.harness,
                                  () => pkgHarnessInstall(h.harness),
                                  `${h.harness} installed`,
                                )
                              }
                            >
                              {busy() === h.harness ? 'Installing…' : 'Install'}
                            </Button>
                          }
                        >
                          <Button
                            size="sm"
                            variant="ghost"
                            icon={RefreshCw}
                            disabled={busy() !== null || h.system_managed}
                            title={
                              h.system_managed
                                ? 'Managed by the OS package manager'
                                : `Update ${h.harness}`
                            }
                            onClick={() =>
                              void run(
                                h.harness,
                                () => pkgHarnessUpdate([h.harness]),
                                `${h.harness} updated`,
                              )
                            }
                          >
                            {busy() === h.harness ? 'Updating…' : 'Update'}
                          </Button>
                        </Show>
                      </span>
                    </td>
                  </tr>
                )}
              </For>
            </tbody>
          </table>
        </Show>
      </Card>
      <Card title="System prompt defaults" padded={false}>
        <div class="harness-prompt-intro">
          <MessageSquareText size={16} />
          <span>
            Applied to every new session for that harness. Existing sessions keep their current
            prompt.
          </span>
        </div>
        <table class="ftable harness-prompt-table">
          <thead>
            <tr>
              <th>Harness</th>
              <th>Mode</th>
              <th>Default</th>
              <th />
            </tr>
          </thead>
          <tbody>
            <For each={rows()}>
              {(row) => {
                const current = () => defaultFor(row.harness);
                const supported = () => modesFor(row).length > 0;
                return (
                  <tr>
                    <td>{row.harness}</td>
                    <td>
                      <Show when={supported()} fallback={<Badge tone="neutral">unsupported</Badge>}>
                        <Badge tone={current()?.mode === 'replace' ? 'warning' : 'info'}>
                          {current()?.mode ?? 'append'}
                        </Badge>
                      </Show>
                    </td>
                    <td class="harness-prompt-summary">
                      {supported()
                        ? (current()?.prompt ?? 'No default configured')
                        : 'Copilot has no native per-session override'}
                    </td>
                    <td>
                      <span class="plug-actions">
                        <Show when={supported()}>
                          <Button
                            size="sm"
                            variant="ghost"
                            disabled={busy() !== null}
                            onClick={() => editDefault(row)}
                          >
                            Configure
                          </Button>
                          <Show when={current()}>
                            <Button
                              size="sm"
                              variant="ghost"
                              icon={Trash2}
                              disabled={busy() !== null}
                              onClick={() =>
                                void saveDefault({
                                  harness: row.harness,
                                  prompt: '',
                                  mode: 'append',
                                })
                              }
                            >
                              Clear
                            </Button>
                          </Show>
                        </Show>
                      </span>
                    </td>
                  </tr>
                );
              }}
            </For>
          </tbody>
        </table>
        <Show when={editing()}>
          {(value) => (
            <form
              class="harness-prompt-editor"
              onSubmit={(event) => {
                event.preventDefault();
                void saveDefault(value());
              }}
            >
              <div class="harness-prompt-editor-head">
                <div>
                  <span class="eyebrow">{value().harness}</span>
                  <strong>Default system prompt</strong>
                </div>
                <label>
                  Mode
                  <select
                    value={value().mode}
                    disabled={busy() !== null}
                    onInput={(event) =>
                      setEditing({
                        ...value(),
                        mode: event.currentTarget.value as SystemPromptMode,
                      })
                    }
                  >
                    <For each={modesFor(rows().find((row) => row.harness === value().harness)!)}>
                      {(mode) => <option value={mode}>{mode}</option>}
                    </For>
                  </select>
                </label>
              </div>
              <textarea
                rows={7}
                value={value().prompt}
                disabled={busy() !== null}
                placeholder="Instructions applied whenever this harness starts…"
                onInput={(event) => setEditing({ ...value(), prompt: event.currentTarget.value })}
              />
              <Show when={value().mode === 'replace'}>
                <p class="harness-prompt-warning">
                  Replace removes the harness's built-in system guidance. Tool behavior may change.
                </p>
              </Show>
              <div class="harness-prompt-editor-actions">
                <Button
                  type="button"
                  size="sm"
                  variant="ghost"
                  disabled={busy() !== null}
                  onClick={() => setEditing(null)}
                >
                  Cancel
                </Button>
                <Button
                  type="submit"
                  size="sm"
                  disabled={busy() !== null || !value().prompt.trim()}
                >
                  {busy() === `prompt:${value().harness}` ? 'Saving…' : 'Save default'}
                </Button>
              </div>
            </form>
          )}
        </Show>
      </Card>
    </div>
  );
}
