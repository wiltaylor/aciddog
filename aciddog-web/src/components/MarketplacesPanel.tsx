import { createEffect, createSignal, For, Show } from 'solid-js';
import { Plus, RefreshCw, Trash2 } from 'lucide-solid';

import { Button, Card } from '../forge/ui';
import {
  marketplaceAdd,
  marketplaceList,
  marketplaceRemove,
  marketplaceUpdate,
  type AgentInfo,
} from '../api/client';
import { normalizeMarketplaces, type MarketplaceRow } from './plugindata';

// Settings → Marketplaces: per marketplace-capable agent (claude/omp), the
// added marketplaces with add/update/remove.
export default function MarketplacesPanel(props: {
  agents: AgentInfo[]; // marketplace-capable agents only
  notify: (tone: 'success' | 'danger', text: string) => void;
}) {
  const [agentId, setAgentId] = createSignal(props.agents[0]?.id ?? '');
  const [rows, setRows] = createSignal<MarketplaceRow[]>([]);
  const [source, setSource] = createSignal('');
  const [busy, setBusy] = createSignal<string | null>(null);

  const load = async () => {
    try {
      setRows(normalizeMarketplaces((await marketplaceList(agentId())).marketplaces) ?? []);
    } catch (e) {
      setRows([]);
      props.notify('danger', e instanceof Error ? e.message : 'marketplace list failed');
    }
  };

  createEffect(() => {
    agentId();
    void load();
  });

  const run = async (label: string, fn: () => Promise<unknown>) => {
    setBusy(label);
    try {
      await fn();
      props.notify('success', `${label} done`);
      await load();
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : `${label} failed`);
    } finally {
      setBusy(null);
    }
  };

  return (
    <div class="settings-section">
      <h2>Marketplaces</h2>
      <p class="sub">
        Plugin sources for agents that support them. Add by GitHub{' '}
        <span class="col-mono">owner/repo</span>, an https URL, or a local path.
      </p>

      <div class="plug-agent-tabs">
        <For each={props.agents}>
          {(a) => (
            <button
              classList={{ 'is-active': agentId() === a.id }}
              disabled={!a.installed}
              title={a.installed ? a.label : `${a.label} is not installed`}
              onClick={() => setAgentId(a.id)}
            >
              {a.label}
            </button>
          )}
        </For>
      </div>

      <Card
        title="Added marketplaces"
        action={
          <Button
            size="sm"
            icon={RefreshCw}
            disabled={!!busy()}
            onClick={() => void run('update all', () => marketplaceUpdate(agentId()))}
          >
            Update all
          </Button>
        }
      >
        <Show when={rows().length} fallback={<p class="sub">No marketplaces added yet.</p>}>
          <For each={rows()}>
            {(m) => (
              <div class="plug-row">
                <span class="plug-name col-mono">{m.name}</span>
                <span class="plug-desc col-mono">{m.source}</span>
                <span class="plug-actions">
                  <Button
                    size="sm"
                    icon={RefreshCw}
                    disabled={!!busy()}
                    onClick={() =>
                      void run(`update ${m.name}`, () => marketplaceUpdate(agentId(), m.name))
                    }
                  >
                    Update
                  </Button>
                  <Button
                    size="sm"
                    variant="danger"
                    icon={Trash2}
                    disabled={!!busy()}
                    onClick={() =>
                      void run(`remove ${m.name}`, () => marketplaceRemove(agentId(), m.name))
                    }
                  >
                    Remove
                  </Button>
                </span>
              </div>
            )}
          </For>
        </Show>
      </Card>

      <Card title="Add marketplace">
        <div class="plug-source-row">
          <input
            class="plug-search col-mono"
            placeholder="owner/repo · https://… · /path"
            value={source()}
            onInput={(e) => setSource(e.currentTarget.value)}
          />
          <Button
            size="sm"
            variant="primary"
            icon={Plus}
            disabled={!source().trim() || !!busy()}
            onClick={() =>
              void run(`add ${source()}`, async () => {
                await marketplaceAdd(agentId(), source().trim());
                setSource('');
              })
            }
          >
            Add
          </Button>
        </div>
      </Card>

      <Show when={busy()}>
        <p class="sub plug-busy">Running: {busy()}…</p>
      </Show>
    </div>
  );
}
