import { createSignal, For, Show } from 'solid-js';
import { Plus } from 'lucide-solid';

import { Button } from '@forge/ui';
import { pkgDraftItemAdd, pkgDraftPackageNew } from '../../api/client';
import {
  PKG_DRAFT_ITEM_KINDS,
  PKG_HOOK_EVENTS,
  PKG_SETTINGS_SCOPES,
  TASK_HARNESSES,
  type PkgDraftItemKind,
} from '../../api/types';

const KEBAB = /^[a-z0-9]+(-[a-z0-9]+)*$/;

// "New package" (no pkg prop) / "Add item" (pkg present) — scaffolds via the
// draft endpoints and hands the created thing back so the parent can open it.
export default function DraftNewModal(props: {
  repo: string;
  pkg?: string;
  onClose: () => void;
  onCreated: (created: {
    name: string;
    kind?: PkgDraftItemKind;
    scope?: string;
    event?: string;
  }) => void;
  notify: (tone: 'success' | 'danger', text: string) => void;
}) {
  const [name, setName] = createSignal('');
  const [kind, setKind] = createSignal<PkgDraftItemKind>('skill');
  const [event, setEvent] = createSignal('stop');
  const [harness, setHarness] = createSignal('claude');
  const [scope, setScope] = createSignal('any');
  const [busy, setBusy] = createSignal(false);

  const isItem = () => !!props.pkg;
  const isSettings = () => isItem() && kind() === 'settings';
  // Settings items are named after the harness they configure.
  const effectiveName = () => (isSettings() ? harness() : name().trim());
  const valid = () => isSettings() || (KEBAB.test(name().trim()) && name().trim().length <= 64);

  async function submit() {
    if (!valid() || busy()) return;
    setBusy(true);
    const n = effectiveName();
    try {
      if (isItem()) {
        await pkgDraftItemAdd(props.repo, props.pkg!, kind(), n, {
          event: kind() === 'hook' ? event() : undefined,
          scope: isSettings() ? scope() : undefined,
        });
        props.notify('success', `Added ${kind()} ${n}`);
        props.onCreated({
          name: n,
          kind: kind(),
          scope: isSettings() ? scope() : undefined,
          event: kind() === 'hook' ? event() : undefined,
        });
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
              <Show when={isSettings()}>
                <label class="pkg-promote-field">
                  Harness
                  <select value={harness()} onInput={(e) => setHarness(e.currentTarget.value)}>
                    <For each={TASK_HARNESSES}>{(h) => <option value={h}>{h}</option>}</For>
                  </select>
                </label>
                <label class="pkg-promote-field">
                  Scope
                  <select value={scope()} onInput={(e) => setScope(e.currentTarget.value)}>
                    <For each={[...PKG_SETTINGS_SCOPES]}>
                      {(s) => <option value={s}>{s}</option>}
                    </For>
                  </select>
                </label>
              </Show>
            </div>
          </Show>
          <Show
            when={!isSettings()}
            fallback={
              <p class="sub">
                Adds a settings block for {harness()} — the harness-native config fragment in its
                values block is merged into {harness()}'s real settings file on deploy (your
                existing settings are kept; package fragments merge together).
              </p>
            }
          >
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
