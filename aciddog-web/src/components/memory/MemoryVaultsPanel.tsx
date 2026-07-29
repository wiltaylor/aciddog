import { createSignal, For, onMount, Show } from 'solid-js';
import { Brain, Network, Plus, Trash2 } from 'lucide-solid';
import { Badge, Button, Card, Input } from '@forge/ui';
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
    <div class="settings-section">
      <h2>Global memory vaults</h2>
      <p class="sub">Independent graph databases that can be granted to agents in any workspace.</p>

      <Card title="Vaults" padded={false}>
        <Show
          when={vaults().length > 0}
          fallback={<p class="sub plug-busy">No global vaults yet.</p>}
        >
          <table class="ftable">
            <thead>
              <tr>
                <th>Name</th>
                <th>Scope</th>
                <th />
              </tr>
            </thead>
            <tbody>
              <For each={vaults()}>
                {(v) => (
                  <tr>
                    <td>
                      <Brain size={14} /> {v.name}
                    </td>
                    <td>
                      <Badge tone="neutral">global</Badge>
                    </td>
                    <td>
                      <span class="plug-actions">
                        <Button
                          size="sm"
                          variant="ghost"
                          icon={Network}
                          onClick={() => props.onOpenVault?.(v)}
                        >
                          Open
                        </Button>
                        <Button
                          size="sm"
                          variant="ghost"
                          icon={Trash2}
                          onClick={() => void remove(v)}
                        >
                          Delete
                        </Button>
                      </span>
                    </td>
                  </tr>
                )}
              </For>
            </tbody>
          </table>
        </Show>
      </Card>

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
    </div>
  );
}
