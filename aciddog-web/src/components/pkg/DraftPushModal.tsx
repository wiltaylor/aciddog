import { createSignal, For, Show } from 'solid-js';
import { UploadCloud } from 'lucide-solid';

import { Badge, Button } from '@forge/ui';
import { pkgDraftPush } from '../../api/client';
import type { PkgDraftPushResult } from '../../api/types';

// Push a draft to its repo (publish: lint + bump + tag + push) and show the
// per-target deploy-update fan-out. Two-phase: form → result view.
export default function DraftPushModal(props: {
  repo: string;
  onClose: () => void;
  onPushed: () => void;
  notify: (tone: 'success' | 'danger', text: string) => void;
}) {
  const [message, setMessage] = createSignal('');
  const [bump, setBump] = createSignal('patch');
  const [busy, setBusy] = createSignal(false);
  const [result, setResult] = createSignal<PkgDraftPushResult | null>(null);

  async function submit() {
    if (!message().trim() || busy()) return;
    setBusy(true);
    try {
      const res = await pkgDraftPush(props.repo, message().trim(), bump());
      setResult(res);
      props.notify('success', `Pushed ${props.repo}`);
      props.onPushed();
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  }

  return (
    <div class="taskman-modal-backdrop" onClick={() => props.onClose()}>
      <div class="taskman-modal" onClick={(e) => e.stopPropagation()}>
        <Show
          when={result()}
          keyed
          fallback={
            <>
              <h2>Push {props.repo} upstream</h2>
              <p class="sub">
                Lints and commits the draft, pushes it to the package repo (with a version bump and
                tag when the repo is tagged), then updates every target the packages are deployed
                to.
              </p>
              <label class="pkg-promote-field">
                Commit message
                <textarea
                  rows={2}
                  placeholder="What changed?"
                  value={message()}
                  onInput={(e) => setMessage(e.currentTarget.value)}
                />
              </label>
              <label class="pkg-promote-field">
                Version bump (applied when the repo is tagged)
                <select value={bump()} onInput={(e) => setBump(e.currentTarget.value)}>
                  <option value="patch">patch</option>
                  <option value="minor">minor</option>
                  <option value="major">major</option>
                  <option value="none">none (untagged repos only)</option>
                </select>
              </label>
              <div class="taskman-modal-actions">
                <Button variant="ghost" onClick={() => props.onClose()}>
                  Cancel
                </Button>
                <Button
                  icon={UploadCloud}
                  disabled={busy() || !message().trim()}
                  onClick={() => void submit()}
                >
                  {busy() ? 'Pushing…' : 'Push + update deployments'}
                </Button>
              </div>
            </>
          }
        >
          {(res) => (
            <>
              <h2>
                Pushed {props.repo}{' '}
                <Show when={res.published.tag} keyed>
                  {(tag) => <Badge tone="success">{tag}</Badge>}
                </Show>
              </h2>
              <Show when={res.published.packages.length > 0}>
                <div class="pkg-promote-files">
                  <For each={res.published.packages}>
                    {(p) => (
                      <div class="pkg-promote-file">
                        <Badge tone="info">bumped</Badge>
                        <span class="col-mono">
                          {p.name} {p.old_version} → {p.version}
                        </span>
                      </div>
                    )}
                  </For>
                </div>
              </Show>
              <div class="pkg-promote-files">
                <Show
                  when={res.updates.length > 0}
                  fallback={<p class="sub">No deployed targets held these packages.</p>}
                >
                  <For each={res.updates}>
                    {(u) => (
                      <div class="pkg-promote-file">
                        <Badge tone={u.status === 'ok' ? 'success' : 'danger'}>{u.status}</Badge>
                        <span class="col-mono" title={u.detail}>
                          {u.target}
                        </span>
                      </div>
                    )}
                  </For>
                </Show>
              </div>
              <div class="taskman-modal-actions">
                <Button onClick={() => props.onClose()}>Done</Button>
              </div>
            </>
          )}
        </Show>
      </div>
    </div>
  );
}
