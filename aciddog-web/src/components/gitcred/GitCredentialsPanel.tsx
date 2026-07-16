import { createSignal, For, Show } from 'solid-js';
import { Plus, Trash2 } from 'lucide-solid';

import { Badge, Button, Card } from '@forge/ui';
import { gitCredDelete, gitCreds, gitCredSave } from '../../api/client';
import type { GitCredential, GitCredentialKind } from '../../api/types';
import { createResourceList } from '../../state/resourceList';

const KIND_LABEL: Record<GitCredentialKind, string> = {
  ssh_key: 'SSH key',
  user_pass: 'User / password',
  github_token: 'GitHub token',
};

// Settings → Accounts → Git credentials: named credentials that workspace
// repos reference by name. Secrets go up in the save body and are never
// listed back — replacing one means pasting a new secret.
export default function GitCredentialsPanel(props: {
  notify: (tone: 'success' | 'danger', text: string) => void;
}) {
  const creds = createResourceList<GitCredential>(gitCreds);
  const [busy, setBusy] = createSignal(false);
  const [name, setName] = createSignal('');
  const [kind, setKind] = createSignal<GitCredentialKind>('github_token');
  const [username, setUsername] = createSignal('');
  const [label, setLabel] = createSignal('');
  const [secret, setSecret] = createSignal('');

  // Kick the fetch off during setup so the first render sees loading().
  void creds.reload();

  const save = async () => {
    setBusy(true);
    try {
      creds.set(
        await gitCredSave({
          name: name().trim(),
          kind: kind(),
          ...(kind() === 'user_pass' ? { username: username().trim() } : {}),
          ...(label().trim() ? { label: label().trim() } : {}),
          secret: secret(),
        }),
      );
      props.notify('success', `Saved ${name().trim()}`);
      setName('');
      setUsername('');
      setLabel('');
      setSecret('');
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const remove = async (credName: string) => {
    setBusy(true);
    try {
      creds.set(await gitCredDelete(credName));
      props.notify('success', `Removed ${credName}`);
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };

  const canSave = () =>
    !busy() && !!name().trim() && !!secret() && (kind() !== 'user_pass' || !!username().trim());

  return (
    <div class="settings-section">
      <h2>Git credentials</h2>
      <p class="sub">
        Named credentials for workspace repositories. A repo picks one when it is added; repos
        without one use the ambient ssh-agent or git credential helpers.
      </p>

      <Card title="Stored credentials" padded={false}>
        <Show when={!creds.loading()} fallback={<p class="sub plug-busy">Loading…</p>}>
          <Show
            when={creds.items().length > 0}
            fallback={
              <p class="sub plug-busy">
                {creds.error()
                  ? `Failed to load git credentials: ${creds.error()}`
                  : 'No git credentials stored.'}
              </p>
            }
          >
            <table class="ftable">
              <thead>
                <tr>
                  <th>Name</th>
                  <th>Type</th>
                  <th>Username</th>
                  <th>Label</th>
                  <th />
                </tr>
              </thead>
              <tbody>
                <For each={creds.items()}>
                  {(c) => (
                    <tr>
                      <td>{c.name}</td>
                      <td>
                        <Badge tone="neutral">{KIND_LABEL[c.kind] ?? c.kind}</Badge>
                      </td>
                      <td class="col-mono">
                        {c.kind === 'github_token' ? 'x-access-token' : (c.username ?? '—')}
                      </td>
                      <td>{c.label ?? '—'}</td>
                      <td>
                        <span class="plug-actions">
                          <Button
                            size="sm"
                            variant="ghost"
                            disabled={busy()}
                            onClick={() => {
                              // Prefill for a secret replacement.
                              setName(c.name);
                              setKind(c.kind);
                              setUsername(c.username ?? '');
                              setLabel(c.label ?? '');
                              setSecret('');
                            }}
                          >
                            Replace
                          </Button>
                          <Button
                            size="sm"
                            variant="ghost"
                            icon={Trash2}
                            disabled={busy()}
                            onClick={() => void remove(c.name)}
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

      <Card title="Add or replace credential">
        <form
          class="gitcred-form"
          onSubmit={(e) => {
            e.preventDefault();
            if (canSave()) void save();
          }}
        >
          <div class="gitcred-row">
            <input
              class="plug-dir-input"
              placeholder="Name (kebab-case, e.g. gh-work)"
              value={name()}
              onInput={(e) => setName(e.currentTarget.value)}
            />
            <select
              class="plug-dir-input gitcred-kind"
              value={kind()}
              onInput={(e) => setKind(e.currentTarget.value as GitCredentialKind)}
            >
              <option value="github_token">GitHub token</option>
              <option value="user_pass">User / password</option>
              <option value="ssh_key">SSH key</option>
            </select>
            <input
              class="plug-dir-input"
              placeholder="Label (optional)"
              value={label()}
              onInput={(e) => setLabel(e.currentTarget.value)}
            />
          </div>
          <Show when={kind() === 'user_pass'}>
            <div class="gitcred-row">
              <input
                class="plug-dir-input"
                placeholder="Username"
                autocomplete="off"
                value={username()}
                onInput={(e) => setUsername(e.currentTarget.value)}
              />
              <input
                class="plug-dir-input"
                type="password"
                placeholder="Password"
                autocomplete="off"
                data-1p-ignore
                value={secret()}
                onInput={(e) => setSecret(e.currentTarget.value)}
              />
            </div>
          </Show>
          <Show when={kind() === 'github_token'}>
            <div class="gitcred-row">
              <input
                class="plug-dir-input"
                type="password"
                placeholder="Token (ghp_… or github_pat_…)"
                autocomplete="off"
                data-1p-ignore
                value={secret()}
                onInput={(e) => setSecret(e.currentTarget.value)}
              />
            </div>
          </Show>
          <Show when={kind() === 'ssh_key'}>
            <textarea
              class="plug-dir-input gitcred-key"
              placeholder={'-----BEGIN OPENSSH PRIVATE KEY-----\n…'}
              autocomplete="off"
              data-1p-ignore
              spellcheck={false}
              rows={6}
              value={secret()}
              onInput={(e) => setSecret(e.currentTarget.value)}
            />
          </Show>
          <div class="gitcred-row">
            <Button size="sm" icon={Plus} type="submit" disabled={!canSave()}>
              {busy() ? 'Saving…' : 'Save credential'}
            </Button>
          </div>
        </form>
      </Card>
    </div>
  );
}
