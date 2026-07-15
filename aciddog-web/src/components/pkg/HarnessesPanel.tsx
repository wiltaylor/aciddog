import { createSignal, For, onMount, Show } from 'solid-js';
import { Download, RefreshCw, ScanSearch } from 'lucide-solid';

import { Badge, Button, Card } from '@forge/ui';
import { pkgHarnesses, pkgHarnessInstall, pkgHarnessUpdate } from '../../api/client';
import type { HarnessStatus } from '../../api/types';

// Settings → Packages → Harnesses: install/update the agent CLIs themselves
// via aciddog-pkg. One op at a time (the bridge serializes them anyway).
export default function HarnessesPanel(props: {
  notify: (tone: 'success' | 'danger', text: string) => void;
}) {
  const [rows, setRows] = createSignal<HarnessStatus[]>([]);
  const [loading, setLoading] = createSignal(true);
  const [busy, setBusy] = createSignal<string | null>(null);

  async function load(refresh = false) {
    setLoading(true);
    try {
      setRows(await pkgHarnesses(refresh));
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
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
    </div>
  );
}
