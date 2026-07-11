import { createEffect, createMemo, createSignal, For, onCleanup, onMount, Show } from 'solid-js';
import { Bot, ChevronDown, ChevronRight, RefreshCw, Trash2 } from 'lucide-solid';

import { chatLogAsset, chatLogDelete, chatLogRead, chatLogs } from '../api/client';
import type { ChatLogManifest, ChatLogRecord } from '../api/types';

export default function WorkspaceChatLogs(props: {
  workspaceId: string;
  initialLogId?: string | null;
  onSelected?: () => void;
}) {
  const [logs, setLogs] = createSignal<ChatLogManifest[]>([]);
  const [selected, setSelected] = createSignal<string | null>(props.initialLogId ?? null);
  const [records, setRecords] = createSignal<ChatLogRecord[]>([]);
  const [manifest, setManifest] = createSignal<ChatLogManifest | null>(null);
  const [filter, setFilter] = createSignal('all');
  const [expanded, setExpanded] = createSignal<Record<number, boolean>>({});
  const [error, setError] = createSignal('');

  const refreshList = async () => {
    try {
      const next = await chatLogs(props.workspaceId);
      setLogs(next);
      if (!selected() && next.length) setSelected(next[0].id);
    } catch (e) {
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const refreshLog = async () => {
    const id = selected();
    if (!id) return;
    try {
      const next = await chatLogRead(props.workspaceId, id);
      setManifest(next.manifest);
      setRecords(next.records.filter((record) => record.record === 'event'));
      setError('');
    } catch (e) {
      setManifest(null);
      setRecords([]);
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  createEffect(() => {
    selected();
    void refreshLog();
  });
  createEffect(() => {
    if (props.initialLogId) {
      setSelected(props.initialLogId);
      props.onSelected?.();
    }
  });
  onMount(() => void refreshList());
  const timer = window.setInterval(() => {
    void refreshList();
    if (manifest()?.status === 'active') void refreshLog();
  }, 2000);
  onCleanup(() => window.clearInterval(timer));

  const visible = createMemo(() =>
    filter() === 'all' ? records() : records().filter((record) => record.kind === filter()),
  );

  const remove = async () => {
    const log = manifest();
    if (!log || log.status === 'active' || !window.confirm('Delete this chat log permanently?'))
      return;
    await chatLogDelete(props.workspaceId, log.id);
    setSelected(null);
    setManifest(null);
    setRecords([]);
    await refreshList();
  };

  const openAsset = async (name: string) => {
    const log = manifest();
    if (!log) return;
    const asset = await chatLogAsset(props.workspaceId, log.id, name);
    const bytes = Uint8Array.from(atob(asset.data), (char) => char.charCodeAt(0));
    const url = URL.createObjectURL(new Blob([bytes]));
    window.open(url, '_blank', 'noopener,noreferrer');
    window.setTimeout(() => URL.revokeObjectURL(url), 60_000);
  };

  return (
    <div class="chatlogs-page">
      <aside class="chatlogs-index">
        <header>
          <div>
            <div class="eyebrow">Workspace archive</div>
            <h2>Chat Logs</h2>
          </div>
          <button title="Refresh logs" onClick={() => void refreshList()}>
            <RefreshCw size={14} />
          </button>
        </header>
        <Show
          when={logs().length}
          fallback={<p class="chatlogs-empty">No agent sessions logged yet.</p>}
        >
          <For each={logs()}>
            {(log) => (
              <button
                class="chatlog-row"
                classList={{ 'is-active': selected() === log.id }}
                onClick={() => setSelected(log.id)}
              >
                <span class={`chatlog-status is-${log.status}`} />
                <span>
                  <strong>{log.agent || log.harness}</strong>
                  <small>
                    {log.task ? `${log.task} · ` : ''}
                    {new Date(log.started_at).toLocaleString()}
                  </small>
                </span>
                <em>{log.events}</em>
              </button>
            )}
          </For>
        </Show>
      </aside>

      <section class="chatlogs-detail">
        <Show
          when={manifest()}
          fallback={
            <div class="chatlogs-blank">
              <Bot size={28} />
              <span>Select a session</span>
            </div>
          }
        >
          {(log) => (
            <>
              <header class="chatlog-head">
                <div>
                  <div class="eyebrow">
                    {log().harness} · {log().status}
                  </div>
                  <h2>{log().agent || log().id}</h2>
                  <p>
                    {log().task ? `${log().task} · ` : ''}
                    {log().cwd}
                  </p>
                </div>
                <button
                  disabled={log().status === 'active'}
                  title="Delete log"
                  onClick={() => void remove()}
                >
                  <Trash2 size={14} />
                </button>
              </header>
              <div class="chatlog-filters">
                <For each={['all', 'message', 'tool', 'reasoning', 'system', 'error']}>
                  {(kind) => (
                    <button
                      classList={{ 'is-active': filter() === kind }}
                      onClick={() => setFilter(kind)}
                    >
                      {kind}
                    </button>
                  )}
                </For>
              </div>
              <Show when={error()}>
                <div class="main-error">{error()}</div>
              </Show>
              <div class="chatlog-timeline">
                <For each={visible()}>
                  {(event) => {
                    const seq = event.seq ?? 0;
                    return (
                      <article class={`chatlog-event is-${event.kind ?? 'message'}`}>
                        <button
                          class="chatlog-event-toggle"
                          onClick={() => setExpanded((v) => ({ ...v, [seq]: !v[seq] }))}
                        >
                          <Show when={expanded()[seq]} fallback={<ChevronRight size={13} />}>
                            <ChevronDown size={13} />
                          </Show>
                        </button>
                        <div class="chatlog-event-meta">
                          <span>{event.role || event.kind}</span>
                          <time>{event.at ? new Date(event.at).toLocaleTimeString() : ''}</time>
                        </div>
                        <div class="chatlog-event-body">
                          {event.content || event.kind || 'event'}
                          <Show when={event.assets?.length}>
                            <div class="chatlog-assets">
                              <For each={event.assets}>
                                {(asset) => (
                                  <button onClick={() => void openAsset(asset.file)}>
                                    {asset.source.split('/').pop() || asset.file}
                                  </button>
                                )}
                              </For>
                            </div>
                          </Show>
                        </div>
                        <Show when={expanded()[seq]}>
                          <pre>{JSON.stringify(event.raw, null, 2)}</pre>
                        </Show>
                      </article>
                    );
                  }}
                </For>
              </div>
            </>
          )}
        </Show>
      </section>
    </div>
  );
}
