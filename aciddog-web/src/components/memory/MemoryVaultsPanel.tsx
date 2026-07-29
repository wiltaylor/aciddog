import { createSignal, For, onMount } from 'solid-js';
import { Brain, Network, Plus, Trash2 } from 'lucide-solid';
import { Badge, Button, Input } from '@forge/ui';
import { createMemoryVault, deleteMemoryVault, memoryVaults } from '../../api/client';
import type { MemoryVault } from '../../api/types';

export default function MemoryVaultsPanel(props: {
  notify: (tone: 'success' | 'danger', text: string) => void;
  /** Open a vault in the graph viewer (an App-level overlay above Settings). */
  onOpenVault?: (vault: MemoryVault) => void;
}) {
  const [vaults, setVaults] = createSignal<MemoryVault[]>([]);
  const [name, setName] = createSignal('');
  const [busy, setBusy] = createSignal(false);
  const load = () => memoryVaults().then((v) => setVaults(v.filter((x) => x.scope === 'global')));
  onMount(async () => {
    try {
      await load();
    } catch (error) {
      props.notify('danger', String(error));
    }
  });
  const create = async () => {
    if (!name().trim()) return;
    setBusy(true);
    try {
      await createMemoryVault(name().trim(), 'global');
      setName('');
      await load();
      props.notify('success', 'Global vault created');
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(false);
    }
  };
  const remove = async (v: MemoryVault) => {
    if (!window.confirm(`Delete global vault "${v.name}" and all memories?`)) return;
    try {
      await deleteMemoryVault(v.name, 'global');
      await load();
      props.notify('success', 'Global vault deleted');
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    }
  };
  return (
    <section class="settings-panel">
      <div class="settings-panel-head">
        <div>
          <h2>
            <Brain size={18} /> Global memory vaults
          </h2>
          <p>Independent graph databases that can be granted to agents in any workspace.</p>
        </div>
      </div>
      <div class="settings-list">
        <For each={vaults()}>
          {(v) => (
            <div class="settings-list-row">
              <Brain size={14} />
              <strong>{v.name}</strong>
              <Badge tone="neutral">global</Badge>
              <Button size="sm" variant="ghost" onClick={() => props.onOpenVault?.(v)}>
                <Network size={13} /> Open
              </Button>
              <Button size="sm" variant="ghost" onClick={() => void remove(v)}>
                <Trash2 size={13} /> Delete
              </Button>
            </div>
          )}
        </For>
      </div>
      <form
        class="ws-add-form"
        onSubmit={(e) => {
          e.preventDefault();
          void create();
        }}
      >
        <Input
          label="Vault name"
          placeholder="shared-knowledge"
          value={name()}
          onInput={(e: InputEvent & { currentTarget: HTMLInputElement }) =>
            setName(e.currentTarget.value)
          }
        />
        <Button type="submit" size="sm" variant="secondary" disabled={busy() || !name().trim()}>
          <Plus size={13} /> Create
        </Button>
      </form>
    </section>
  );
}
