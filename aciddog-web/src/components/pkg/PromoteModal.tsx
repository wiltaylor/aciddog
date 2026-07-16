import { createSignal, For, onMount, Show } from 'solid-js';
import { GitBranch } from 'lucide-solid';

import { Badge, Button } from '@forge/ui';
import { gitCreds, pkgPromote } from '../../api/client';
import type { GitCredential, PkgStatusEntry, PkgTarget } from '../../api/types';
import { createResourceList } from '../../state/resourceList';

// "Push upstream" dialog: shows the drifted files of one package and
// promotes them to the package's source repo (commit + version bump + tag +
// push) via POST /api/pkg/promote.
export default function PromoteModal(props: {
  target: PkgTarget;
  status: PkgStatusEntry;
  onClose: () => void;
  onPromoted: () => void;
  notify: (tone: 'success' | 'danger', text: string) => void;
}) {
  const [message, setMessage] = createSignal('');
  const [bump, setBump] = createSignal('patch');
  const [credential, setCredential] = createSignal('');
  const creds = createResourceList<GitCredential>(gitCreds);
  const [busy, setBusy] = createSignal(false);

  onMount(() => void creds.reload());

  const promotable = () => props.status.changes.filter((c) => c.src !== null);
  const excluded = () => props.status.changes.filter((c) => c.src === null);
  const blocked = () => props.status.conflicts.length > 0 || promotable().length === 0;

  async function submit() {
    setBusy(true);
    try {
      await pkgPromote(props.target, props.status.name, {
        bump: bump(),
        message: message().trim() || undefined,
        credential: credential() || undefined,
      });
      props.notify('success', `Promoted ${props.status.name} upstream`);
      props.onPromoted();
      props.onClose();
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div class="taskman-modal-backdrop" onClick={() => props.onClose()}>
      <div class="taskman-modal" onClick={(e) => e.stopPropagation()}>
        <h2>
          Push {props.status.name} upstream <Badge tone="neutral">v{props.status.version}</Badge>
        </h2>
        <p class="sub">
          Commits the workspace edits back to the package's source repo, bumps the version, tags and
          pushes. The local install re-locks to the new revision.
        </p>

        <div class="pkg-promote-files">
          <For each={promotable()}>
            {(c) => (
              <div class="pkg-promote-file">
                <Badge
                  tone={c.kind === 'deleted' ? 'danger' : c.kind === 'added' ? 'info' : 'warning'}
                >
                  {c.kind}
                </Badge>
                <span class="col-mono">{c.src}</span>
              </div>
            )}
          </For>
          <For each={excluded()}>
            {(c) => (
              <div class="pkg-promote-file is-excluded">
                <Badge tone="neutral">{c.kind}</Badge>
                <span class="col-mono">{c.dest}</span>
                <span class="sub">excluded: generated or merged content</span>
              </div>
            )}
          </For>
        </div>

        <Show when={props.status.conflicts.length > 0}>
          <p class="pkg-promote-conflict">
            Deployed copies of {props.status.conflicts.join(', ')} diverged from each other — make
            them identical before promoting.
          </p>
        </Show>

        <label class="pkg-promote-field">
          Commit message
          <textarea
            rows={2}
            placeholder={`promote ${props.status.name} (workspace edits)`}
            value={message()}
            onInput={(e) => setMessage(e.currentTarget.value)}
          />
        </label>

        <div class="pkg-promote-row">
          <label class="pkg-promote-field">
            Version bump
            <select value={bump()} onInput={(e) => setBump(e.currentTarget.value)}>
              <option value="patch">patch</option>
              <option value="minor">minor</option>
              <option value="major">major</option>
              <option value="none">none (no tag)</option>
            </select>
          </label>
          <label class="pkg-promote-field">
            Push credential
            <select value={credential()} onInput={(e) => setCredential(e.currentTarget.value)}>
              <option value="">ambient (ssh agent / helpers)</option>
              <For each={creds.items()}>{(c) => <option value={c.name}>{c.name}</option>}</For>
            </select>
          </label>
        </div>

        <Show when={creds.error()}>
          <p class="pkg-promote-conflict">Failed to load git credentials: {creds.error()}</p>
        </Show>

        <div class="taskman-modal-actions">
          <Button variant="ghost" onClick={() => props.onClose()}>
            Cancel
          </Button>
          <Button icon={GitBranch} disabled={busy() || blocked()} onClick={() => void submit()}>
            {busy() ? 'Pushing…' : 'Push upstream'}
          </Button>
        </div>
      </div>
    </div>
  );
}
