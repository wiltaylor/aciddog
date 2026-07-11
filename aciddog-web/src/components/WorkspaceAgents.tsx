import { createEffect, createSignal, For, onCleanup, Show } from 'solid-js';
import { Bot, Cable, RefreshCw } from 'lucide-solid';
import { Badge, Button } from '@forge/ui';

import { attachWorkspaceAgent, workspaceAgents } from '../api/client';
import type { RunnerSession } from '../api/types';
import type { SessionStore } from '../state/session';
import { agentBadge } from '../state/session';

export default function WorkspaceAgents(props: { session: SessionStore; onOpen: () => void }) {
  const state = props.session.state;
  const [agents, setAgents] = createSignal<RunnerSession[]>([]);
  const [loading, setLoading] = createSignal(false);
  const [error, setError] = createSignal('');
  let timer: number | undefined;
  const relativeCwd = (cwd: string) => {
    const root = state.workspaces.find((w) => w.id === state.activeWorkspaceId)?.root ?? '';
    return cwd === root ? '.' : cwd.startsWith(`${root}/`) ? cwd.slice(root.length + 1) : cwd;
  };
  const attachedPane = (pid: number) => state.panes.find((pane) =>
    pane.workspace_id === state.activeWorkspaceId && pane.agent_session_pid === pid,
  );

  const load = async () => {
    const workspace = state.activeWorkspaceId;
    if (!workspace) return;
    setLoading(true);
    try { setAgents((await workspaceAgents(workspace)).agents); setError(''); }
    catch (e) { setError(e instanceof Error ? e.message : String(e)); }
    finally { setLoading(false); }
  };
  createEffect(() => {
    state.activeWorkspaceId;
    void load();
    window.clearInterval(timer);
    timer = window.setInterval(() => void load(), 2000);
  });
  onCleanup(() => window.clearInterval(timer));

  const attach = async (agent: RunnerSession) => {
    const workspace = state.activeWorkspaceId;
    if (!workspace) return;
    const existing = attachedPane(agent.pid);
    if (existing) {
      props.session.selectTab(existing.tab_id);
      props.session.setActivePane(existing.id);
      props.onOpen();
      return;
    }
    try {
      const pane = await attachWorkspaceAgent(workspace, agent.pid, state.activeTabId ?? undefined);
      await props.session.refresh();
      props.session.selectTab(pane.tab_id);
      props.session.setActivePane(pane.id);
      props.onOpen();
    } catch (e) { setError(e instanceof Error ? e.message : String(e)); }
  };

  return <section class="workspace-index">
    <header class="workspace-index-head">
      <div><span class="eyebrow">Daemon registry</span><h1>Agents</h1><p>Running aciddog-run sessions rooted anywhere inside this workspace.</p></div>
      <Button size="sm" variant="secondary" disabled={loading()} onClick={() => void load()}><RefreshCw size={13} /> Refresh</Button>
    </header>
    <Show when={error()}><div class="workspace-inline-error">{error()}</div></Show>
    <div class="agent-runtime-grid">
      <Show when={agents().length} fallback={<div class="workspace-empty"><Bot size={28} /><strong>No running agents</strong><span>Launch one from the workspace tab bar or a terminal.</span></div>}>
        <For each={agents()}>{(agent) => {
          const badge = () => agent.state ? agentBadge(agent.state) : { label: 'online', tone: 'neutral' as const };
          return <article class="agent-runtime-card">
            <div class="agent-runtime-mark"><Bot size={20} /></div>
            <div class="agent-runtime-main"><div><strong>{agent.harness}</strong><span>PID {agent.pid}</span></div><code>{relativeCwd(agent.cwd)}</code></div>
            <div class="agent-runtime-meta"><Badge tone={badge().tone} dot>{badge().label}</Badge><span>{agent.attachments ?? 0} attached</span><time>{new Date(agent.started_at).toLocaleString()}</time></div>
            <Button size="sm" onClick={() => void attach(agent)}><Cable size={13} /> {attachedPane(agent.pid) ? 'Open' : 'Attach'}</Button>
          </article>;
        }}</For>
      </Show>
    </div>
  </section>;
}
