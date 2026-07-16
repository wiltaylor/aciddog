import { createSignal, For, Show } from 'solid-js';
import { GitBranch, Trash2 } from 'lucide-solid';

import { Badge, Button } from '@forge/ui';
import { gitCreds, repoAdd, repoRemove } from '../../api/client';
import type { GitCredential } from '../../api/types';
import type { SessionStore } from '../../state/session';
import type { Notify } from '../taskman/notify';

export default function ReposSection(props: {
  session: SessionStore;
  workspaceId: string;
  repos: { name: string; url: string; credential?: string | null }[];
  notify: Notify;
}) {
  const [url, setUrl] = createSignal('');
  const [name, setName] = createSignal('');
  const [cred, setCred] = createSignal('');
  const [creds, setCreds] = createSignal<GitCredential[]>([]);
  const [cloning, setCloning] = createSignal(false);

  void gitCreds()
    .then(setCreds)
    .catch((e) =>
      props.notify(
        'danger',
        `Failed to load git credentials: ${e instanceof Error ? e.message : String(e)}`,
      ),
    );

  const add = async () => {
    const u = url().trim();
    if (!u || cloning()) return;
    setCloning(true);
    try {
      const r = await repoAdd(
        props.workspaceId,
        u,
        name().trim() || undefined,
        cred() || undefined,
      );
      props.notify('success', `Cloned ${r.repo.name}`);
      setUrl('');
      setName('');
      setCred('');
      await props.session.refresh();
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setCloning(false);
    }
  };

  const remove = async (repoName: string) => {
    if (!window.confirm(`Remove repo "${repoName}" from this workspace?`)) return;
    const deleteFiles = window.confirm(
      `Also delete the checkout directory for "${repoName}"? Cancel keeps the files on disk.`,
    );
    try {
      await repoRemove(props.workspaceId, repoName, deleteFiles);
      props.notify('success', `Removed ${repoName}`);
      await props.session.refresh();
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    }
  };

  return (
    <div class="ws-settings-section">
      <h2>Repos</h2>
      <For each={props.repos}>
        {(r) => (
          <div class="ws-settings-row ws-settings-repo">
            <GitBranch size={13} strokeWidth={1.5} />
            <span class="ws-settings-repo-name">{r.name}</span>
            <span class="ws-settings-repo-url col-mono" title={r.url}>
              {r.url}
            </span>
            <Show when={r.credential}>
              <Badge tone="neutral">{r.credential}</Badge>
            </Show>
            <button
              class="column-row-btn"
              title="Remove repo"
              aria-label={`Remove ${r.name}`}
              onClick={() => void remove(r.name)}
            >
              <Trash2 size={13} strokeWidth={1.5} />
            </button>
          </div>
        )}
      </For>
      <form
        class="ws-settings-row"
        onSubmit={(e) => {
          e.preventDefault();
          void add();
        }}
      >
        <input
          class="ws-add-input"
          placeholder="Git URL (https or ssh)"
          value={url()}
          disabled={cloning()}
          onInput={(e) => setUrl(e.currentTarget.value)}
        />
        <input
          class="ws-add-input"
          placeholder="Name (optional)"
          value={name()}
          disabled={cloning()}
          onInput={(e) => setName(e.currentTarget.value)}
        />
        <select
          class="ws-add-input"
          value={cred()}
          disabled={cloning()}
          onInput={(e) => setCred(e.currentTarget.value)}
        >
          <option value="">Ambient auth (ssh-agent / helpers)</option>
          <For each={creds()}>{(c) => <option value={c.name}>{c.name}</option>}</For>
        </select>
        <Button size="sm" variant="secondary" type="submit" disabled={cloning() || !url().trim()}>
          {cloning() ? 'Cloning…' : 'Clone'}
        </Button>
      </form>
    </div>
  );
}
