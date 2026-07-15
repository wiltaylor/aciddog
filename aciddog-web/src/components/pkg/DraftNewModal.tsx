import { createSignal, For, Show } from 'solid-js';
import { Plus } from 'lucide-solid';

import { Button } from '@forge/ui';
import { pkgDraftItemAdd, pkgDraftPackageNew } from '../../api/client';
import { PKG_DRAFT_ITEM_KINDS, PKG_HOOK_EVENTS, type PkgDraftItemKind } from '../../api/types';

const KEBAB = /^[a-z0-9]+(-[a-z0-9]+)*$/;

// "New package" (no pkg prop) / "Add item" (pkg present) — scaffolds via the
// draft endpoints and hands the created thing back so the parent can open it.
export default function DraftNewModal(props: {
  repo: string;
  pkg?: string;
  onClose: () => void;
  onCreated: (created: { name: string; kind?: PkgDraftItemKind }) => void;
  notify: (tone: 'success' | 'danger', text: string) => void;
}) {
  const [name, setName] = createSignal('');
  const [kind, setKind] = createSignal<PkgDraftItemKind>('skill');
  const [event, setEvent] = createSignal('stop');
  const [busy, setBusy] = createSignal(false);

  const isItem = () => !!props.pkg;
  const valid = () => KEBAB.test(name().trim()) && name().trim().length <= 64;

  async function submit() {
    if (!valid() || busy()) return;
    setBusy(true);
    const n = name().trim();
    try {
      if (isItem()) {
        await pkgDraftItemAdd(
          props.repo,
          props.pkg!,
          kind(),
          n,
          kind() === 'hook' ? event() : undefined,
        );
        props.notify('success', `Added ${kind()} ${n}`);
        props.onCreated({ name: n, kind: kind() });
      } else {
        await pkgDraftPackageNew(props.repo, n);
        props.notify('success', `Created package ${n}`);
        props.onCreated({ name: n });
      }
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
        <h2>{isItem() ? `Add item to ${props.pkg}` : `New package in ${props.repo}`}</h2>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void submit();
          }}
        >
          <Show when={isItem()}>
            <div class="pkg-promote-row">
              <label class="pkg-promote-field">
                Kind
                <select
                  value={kind()}
                  onInput={(e) => setKind(e.currentTarget.value as PkgDraftItemKind)}
                >
                  <For each={PKG_DRAFT_ITEM_KINDS}>{(k) => <option value={k}>{k}</option>}</For>
                </select>
              </label>
              <Show when={kind() === 'hook'}>
                <label class="pkg-promote-field">
                  Event
                  <select value={event()} onInput={(e) => setEvent(e.currentTarget.value)}>
                    <For each={[...PKG_HOOK_EVENTS]}>
                      {(ev) => <option value={ev}>{ev}</option>}
                    </For>
                  </select>
                </label>
              </Show>
            </div>
          </Show>
          <label class="pkg-promote-field">
            Name
            <input
              placeholder="kebab-case-name"
              value={name()}
              onInput={(e) => setName(e.currentTarget.value)}
            />
          </label>
          <Show when={name().trim() && !valid()}>
            <p class="pkg-promote-conflict">Names are kebab-case: a-z, 0-9, dashes.</p>
          </Show>
          <div class="taskman-modal-actions">
            <Button variant="ghost" type="button" onClick={() => props.onClose()}>
              Cancel
            </Button>
            <Button icon={Plus} type="submit" disabled={!valid() || busy()}>
              {busy() ? 'Creating…' : 'Create'}
            </Button>
          </div>
        </form>
      </div>
    </div>
  );
}
