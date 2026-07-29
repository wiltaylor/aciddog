import { createSignal, For } from 'solid-js';
import { Network, Plus, Trash2 } from 'lucide-solid';

import { Badge, Button } from '@forge/ui';
import { createMemoryVault, deleteMemoryVault, memoryVaults } from '../../api/client';
import type { MemoryVault } from '../../api/types';
import { createValueEffect } from '../../state/props';
import type { Notify } from '../taskman/notify';

export default function WorkspaceVaultsSection(props: {
  workspaceId: string;
  notify: Notify;
  /** Open a vault in the graph viewer (an App-level overlay above this page). */
  onOpenVault?: (vault: MemoryVault) => void;
}) {
  const [vaults, setVaults] = createSignal<MemoryVault[]>([]);
  const [name, setName] = createSignal('');
  const [busy, setBusy] = createSignal(false);
  const load = (workspaceId = props.workspaceId) =>
    memoryVaults(workspaceId).then((items) =>
      setVaults(items.filter((vault) => vault.scope === 'workspace')),
    );
  // Guarded on the id's value: one fetch per workspace, not one per background
  // /api/state refresh (see state/props.ts).
  createValueEffect(
    () => props.workspaceId,
    (workspaceId) => {
      void load(workspaceId).catch((e) => {
        setVaults([]);
        props.notify(
          'danger',
          `Failed to load memory vaults: ${e instanceof Error ? e.message : String(e)}`,
        );
      });
    },
  );
  const add = async () => {
    if (!name().trim()) return;
    setBusy(true);
    try {
      await createMemoryVault(name().trim(), 'workspace', props.workspaceId);
      setName('');
      await load();
      props.notify('success', 'Workspace vault created');
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const remove = async (vault: MemoryVault) => {
    if (!window.confirm(`Delete vault "${vault.name}" and all of its memories?`)) return;
    try {
      await deleteMemoryVault(vault.name, 'workspace', props.workspaceId);
      await load();
      props.notify('success', 'Workspace vault deleted');
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    }
  };
  return (
    <div class="ws-settings-section">
      <div class="ws-settings-section-head">
        <h2>Memory vaults</h2>
      </div>
      <p class="ws-settings-hint">
        Workspace-only graph databases. Grant access from an agent definition below.
      </p>
      <For each={vaults()}>
        {(vault) => (
          <div class="ws-settings-row">
            <span class="ws-settings-repo-name">{vault.name}</span>
            <Badge tone="neutral">workspace</Badge>
            <Button size="sm" variant="ghost" onClick={() => props.onOpenVault?.(vault)}>
              <Network size={13} /> Open
            </Button>
            <Button size="sm" variant="ghost" onClick={() => void remove(vault)}>
              <Trash2 size={13} />
            </Button>
          </div>
        )}
      </For>
      <form
        class="ws-add-form"
        onSubmit={(event) => {
          event.preventDefault();
          void add();
        }}
      >
        <input
          class="ws-add-input"
          placeholder="project-knowledge"
          value={name()}
          onInput={(event) => setName(event.currentTarget.value)}
        />
        <Button size="sm" variant="secondary" type="submit" disabled={busy() || !name().trim()}>
          <Plus size={13} /> New vault
        </Button>
      </form>
    </div>
  );
}
