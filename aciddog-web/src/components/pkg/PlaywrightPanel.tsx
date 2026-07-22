import { createSignal, For, onMount, Show } from 'solid-js';
import { Download, RefreshCw, ScanSearch, Trash2 } from 'lucide-solid';

import { Badge, Button, Card } from '@forge/ui';
import {
  playwrightBrowserInstall,
  playwrightBrowserRemove,
  playwrightCliInstall,
  playwrightStatus,
} from '../../api/client';
import type { PlaywrightStatus } from '../../api/types';

const fmtBytes = (n: number) => {
  if (n >= 1 << 30) return `${(n / (1 << 30)).toFixed(1)} GiB`;
  if (n >= 1 << 20) return `${(n / (1 << 20)).toFixed(0)} MiB`;
  if (n >= 1 << 10) return `${(n / (1 << 10)).toFixed(0)} KiB`;
  return `${n} B`;
};

// Settings → Playwright: manage the @playwright/cli package and the browser
// builds it downloads into ~/.cache/ms-playwright (persistent home volume in
// the container). Installs/updates run as bridge background jobs.
export default function PlaywrightPanel(props: {
  notify: (tone: 'success' | 'danger', text: string) => void;
}) {
  const [status, setStatus] = createSignal<PlaywrightStatus | null>(null);
  const [loading, setLoading] = createSignal(true);
  const [busy, setBusy] = createSignal<string | null>(null);

  async function load(refresh = false) {
    setLoading(true);
    try {
      setStatus(await playwrightStatus(refresh));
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
      await load(true);
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  }

  const cliDetected = () => status()?.cli.detected ?? false;

  return (
    <div class="settings-section">
      <h2>Playwright</h2>
      <p class="sub">
        Browser automation for agents (the <span class="col-mono">playwright-cli</span> skill).
        Browsers download into <span class="col-mono">~/.cache/ms-playwright</span> and persist in
        the home volume. WebKit is unsupported — the container only ships Chromium and Firefox
        runtime libraries.
      </p>

      <Card
        title="Playwright CLI"
        padded={false}
        action={
          <span class="plug-actions">
            <Button
              variant="ghost"
              size="sm"
              icon={ScanSearch}
              disabled={busy() !== null || loading()}
              title="Re-probe the installed CLI and browsers"
              onClick={() => void load(true)}
            >
              {loading() ? 'Probing…' : 'Refresh'}
            </Button>
            <Button
              size="sm"
              icon={cliDetected() ? RefreshCw : Download}
              disabled={busy() !== null || loading()}
              onClick={() =>
                void run(
                  'cli',
                  () => playwrightCliInstall(),
                  cliDetected() ? 'Playwright CLI updated' : 'Playwright CLI installed',
                )
              }
            >
              {busy() === 'cli'
                ? cliDetected()
                  ? 'Updating…'
                  : 'Installing…'
                : cliDetected()
                  ? 'Update CLI'
                  : 'Install CLI'}
            </Button>
          </span>
        }
      >
        <Show when={!loading()} fallback={<p class="sub plug-busy">Probing playwright…</p>}>
          <table class="ftable">
            <tbody>
              <tr>
                <td>Status</td>
                <td>
                  <Badge tone={cliDetected() ? 'success' : 'neutral'} dot>
                    {cliDetected() ? 'detected' : 'not installed'}
                  </Badge>
                </td>
              </tr>
              <tr>
                <td>@playwright/cli</td>
                <td class="col-mono">{status()?.cli.version ?? '—'}</td>
              </tr>
              <tr>
                <td>bundled playwright</td>
                <td class="col-mono">{status()?.playwright.version ?? '—'}</td>
              </tr>
              <tr>
                <td>Binary</td>
                <td class="col-mono">{status()?.cli.binary ?? '—'}</td>
              </tr>
            </tbody>
          </table>
        </Show>
      </Card>

      <Card
        title="Browsers"
        padded={false}
        action={
          <span class="plug-actions">
            <For each={['chromium', 'firefox']}>
              {(b) => (
                <Button
                  size="sm"
                  variant="ghost"
                  icon={Download}
                  disabled={busy() !== null || loading() || !cliDetected()}
                  title={
                    cliDetected()
                      ? `Download or refresh the ${b} build`
                      : 'Install the Playwright CLI first'
                  }
                  onClick={() =>
                    void run(`install:${b}`, () => playwrightBrowserInstall(b), `${b} installed`)
                  }
                >
                  {busy() === `install:${b}` ? `Installing ${b}…` : `Install/Update ${b}`}
                </Button>
              )}
            </For>
          </span>
        }
      >
        <Show when={!loading()} fallback={<p class="sub plug-busy">Scanning browsers…</p>}>
          <Show
            when={(status()?.browsers.length ?? 0) > 0}
            fallback={
              <p class="sub plug-busy">
                No browsers installed yet — install Chromium or Firefox above.
              </p>
            }
          >
            <table class="ftable">
              <thead>
                <tr>
                  <th>Browser</th>
                  <th>Build</th>
                  <th>Size</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                <For each={status()?.browsers ?? []}>
                  {(b) => (
                    <tr>
                      <td>{b.name}</td>
                      <td class="col-mono">{b.build}</td>
                      <td class="col-mono">{fmtBytes(b.size_bytes)}</td>
                      <td>
                        <span class="plug-actions">
                          <Button
                            size="sm"
                            variant="ghost"
                            icon={Trash2}
                            disabled={busy() !== null}
                            title={`Delete ${b.dir} from the cache`}
                            onClick={() =>
                              void run(
                                `rm:${b.dir}`,
                                () => playwrightBrowserRemove(b.dir),
                                `${b.dir} removed`,
                              )
                            }
                          >
                            {busy() === `rm:${b.dir}` ? 'Removing…' : 'Remove'}
                          </Button>
                        </span>
                      </td>
                    </tr>
                  )}
                </For>
              </tbody>
            </table>
          </Show>
        </Show>
      </Card>
    </div>
  );
}
