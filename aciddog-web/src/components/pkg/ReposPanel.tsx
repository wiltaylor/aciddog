import { createSignal, For, onMount, Show } from 'solid-js';
import { Plus, RefreshCw, Trash2 } from 'lucide-solid';

import { Badge, Button, Card } from '@forge/ui';
import { gitCreds, pkgRepoAdd, pkgRepoRefresh, pkgRepoRemove, pkgRepos } from '../../api/client';
import type { GitCredential, PkgRepo } from '../../api/types';

// Settings → Packages → Repositories: the git repos packages come from.
// Private https repos take a stored git credential (Settings → Accounts →
// Git credentials); the bridge remembers it for every later fetch.
export default function ReposPanel(props: {
  notify: (tone: 'success' | 'danger', text: string) => void;
}) {
  const [repos, setRepos] = createSignal<PkgRepo[]>([]);
  const [creds, setCreds] = createSignal<GitCredential[]>([]);
  const [loading, setLoading] = createSignal(true);
  const [busy, setBusy] = createSignal(false);
  const [url, setUrl] = createSignal('');
  const [name, setName] = createSignal('');
  const [credential, setCredential] = createSignal('');

  async function load() {
    setLoading(true);
    try {
      setRepos(await pkgRepos());
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setLoading(false);
    }
    gitCreds()
      .then(setCreds)
      .catch(() => setCreds([]));
  }
  onMount(() => void load());

  async function run(fn: () => Promise<unknown>, ok: string): Promise<boolean> {
    setBusy(true);
    try {
      await fn();
      props.notify('success', ok);
      await load();
      return true;
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
      return false;
    } finally {
      setBusy(false);
    }
  }

  const add = () => {
    const u = url().trim();
    if (!u) return;
    const n = name().trim();
    // Keep the form (incl. the credential choice) on failure — a retry must
    // not silently go out credential-less.
    void run(
      () => pkgRepoAdd(u, n || undefined, credential() || undefined),
      'Repository added',
    ).then((ok) => {
      if (!ok) return;
      setUrl('');
      setName('');
      setCredential('');
    });
  };

  return (
    <div class="settings-section">
      <h2>Repositories</h2>
      <p class="sub">Git repositories that publish aciddog packages (repo.wcl manifests).</p>

      <Card
        title="Configured repositories"
        padded={false}
        action={
          <Button
            variant="ghost"
            size="sm"
            icon={RefreshCw}
            disabled={busy() || loading()}
            onClick={() => void run(() => pkgRepoRefresh(), 'Repositories refreshed')}
          >
            Refresh all
          </Button>
        }
      >
        <Show when={!loading()} fallback={<p class="sub plug-busy">Loading…</p>}>
          <Show
            when={repos().length > 0}
            fallback={<p class="sub plug-busy">No repositories configured.</p>}
          >
            <table class="ftable">
              <thead>
                <tr>
                  <th>Name</th>
                  <th>URL</th>
                  <th>Credential</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                <For each={repos()}>
                  {(r) => (
                    <tr>
                      <td>{r.name}</td>
                      <td class="col-mono">{r.url}</td>
                      <td>
                        <Show when={r.credential} keyed>
                          {(c) => <Badge tone="info">{c}</Badge>}
                        </Show>
                      </td>
                      <td>
                        <span class="plug-actions">
                          <Button
                            size="sm"
                            variant="ghost"
                            icon={Trash2}
                            disabled={busy()}
                            onClick={() =>
                              void run(() => pkgRepoRemove(r.name), `Removed ${r.name}`)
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
        </Show>
      </Card>

      <Card title="Add repository">
        <form
          class="plug-source-row"
          onSubmit={(e) => {
            e.preventDefault();
            add();
          }}
        >
          <input
            class="plug-dir-input"
            placeholder="https://github.com/you/core-packages"
            value={url()}
            onInput={(e) => setUrl(e.currentTarget.value)}
          />
          <input
            class="plug-dir-input"
            style={{ 'max-width': '160px', flex: '0 1 auto' }}
            placeholder="Name (optional)"
            value={name()}
            onInput={(e) => setName(e.currentTarget.value)}
          />
          <select
            style={{ 'max-width': '200px', flex: '0 1 auto' }}
            value={credential()}
            onInput={(e) => setCredential(e.currentTarget.value)}
          >
            <option value="">no credential (public)</option>
            <For each={creds()}>{(c) => <option value={c.name}>{c.name}</option>}</For>
          </select>
          <Button size="sm" icon={Plus} type="submit" disabled={busy() || !url().trim()}>
            {busy() ? 'Adding…' : 'Add'}
          </Button>
        </form>
      </Card>
    </div>
  );
}
