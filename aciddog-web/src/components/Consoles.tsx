import { createSignal, For, Show } from 'solid-js';
import { Globe, Monitor, Plus, SquareTerminal, ExternalLink, X } from 'lucide-solid';
import { Badge, Button } from '@forge/ui';

import type { Pane, PaneKind } from '../api/types';
import type { SessionStore } from '../state/session';
import InlineEdit from './InlineEdit';

export default function Consoles(props: { session: SessionStore; onOpen: () => void }) {
  const state = props.session.state;
  const [webUrl, setWebUrl] = createSignal(state.previewDefaultUrl || 'http://localhost:3000');
  const consoles = () =>
    state.panes.filter((p) => p.workspace_id === state.activeWorkspaceId && p.kind !== 'files');

  const open = (pane: Pane) => {
    props.session.selectTab(pane.tab_id);
    props.session.setActivePane(pane.id);
    props.onOpen();
  };
  const create = async (kind: PaneKind, url?: string) => {
    await props.session.addPane(kind, { url });
    props.onOpen();
  };

  return (
    <section class="workspace-index">
      <header class="workspace-index-head">
        <div>
          <span class="eyebrow">Workspace inventory</span>
          <h1>Consoles</h1>
          <p>Every live surface in this workspace, gathered across tabs.</p>
        </div>
        <div class="console-create">
          <Button size="sm" onClick={() => void create('terminal')}>
            <Plus size={13} /> Terminal
          </Button>
          <Show when={state.features.desktop}>
            <Button size="sm" variant="secondary" onClick={() => void create('desktop')}>
              <Monitor size={13} /> VNC
            </Button>
          </Show>
          <Show when={state.features.preview}>
            <div class="console-web-create">
              <input
                value={webUrl()}
                onInput={(e) => setWebUrl(e.currentTarget.value)}
                aria-label="Web page URL"
              />
              <Button size="sm" variant="secondary" onClick={() => void create('web', webUrl())}>
                <Globe size={13} /> Web
              </Button>
            </div>
          </Show>
        </div>
      </header>
      <div class="console-list">
        <Show
          when={consoles().length}
          fallback={
            <div class="workspace-empty">
              <SquareTerminal size={28} />
              <strong>No consoles yet</strong>
              <span>Create a terminal to begin working.</span>
            </div>
          }
        >
          <For each={consoles()}>
            {(pane) => (
              <article class="console-row">
                <div class={`console-kind kind-${pane.kind}`}>
                  <ConsoleIcon kind={pane.kind} />
                </div>
                <div class="console-copy">
                  <InlineEdit
                    value={pane.title}
                    onRename={(name) => void props.session.renamePane(pane.id, name)}
                  />
                  <span>{pane.cwd ?? pane.url ?? 'workspace desktop'}</span>
                </div>
                <Badge tone={pane.agent ? 'info' : 'neutral'}>
                  {pane.agent ? `${pane.agent} agent` : pane.kind}
                </Badge>
                <span class="console-tab">
                  {state.tabs.find((t) => t.id === pane.tab_id)?.name ?? 'tab'}
                </span>
                <button class="console-open" onClick={() => open(pane)} title="Open console">
                  <ExternalLink size={15} />
                </button>
                <button
                  class="console-close"
                  onClick={() => void props.session.removePane(pane.id)}
                  title="Close console"
                >
                  <X size={15} />
                </button>
              </article>
            )}
          </For>
        </Show>
      </div>
    </section>
  );
}

function ConsoleIcon(props: { kind: PaneKind }) {
  if (props.kind === 'desktop') return <Monitor size={18} />;
  if (props.kind === 'web') return <Globe size={18} />;
  return <SquareTerminal size={18} />;
}
