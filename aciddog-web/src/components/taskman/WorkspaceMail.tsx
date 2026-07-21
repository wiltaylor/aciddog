import { createEffect, createMemo, createSignal, For, onCleanup, onMount, Show } from 'solid-js';
import { Archive, ArchiveRestore, Bot, Paperclip, PenLine, Send, User, X } from 'lucide-solid';

import { Badge, Button, Input } from '@forge/ui';
import { fileToBase64, taskMailAttachmentGet, taskMailSend } from '../../api/client';
import type { TaskAttachment, TaskMessage } from '../../api/types';
import { mailGroupsFor, taskman } from '../../state/taskman';
import { FileTypeIcon } from '../FileBrowser';
import type { MailSendOpts } from '../../api/client';
import { createAttachmentCache, formatSize } from './attachments';
import AttachmentViewer from './AttachmentViewer';
import { OfflineHint, ToastHost, createToast } from './notify';

// The active workspace's mail as an email client: mailbox rail (You + one
// row per agent *group* — a definition mailbox bundled with its session
// agents), a message list with Inbox/Archived tabs under the user's own box,
// and a reading pane. A message is acked when opened, not on viewing the
// list. Compose (user → agent) is a modal with subject, an optional task
// link and file attachments.

const MAX_ATTACHMENT_BYTES = 10 * 1024 * 1024;
const MAX_MAIL_ATTACHMENTS = 8;

// List-row title: the subject, else the body's first line.
export function mailSubject(m: TaskMessage): string {
  const s = m.subject?.trim() || m.body.trim().split('\n')[0];
  return s.length > 80 ? `${s.slice(0, 79)}…` : s;
}

// Second list-row line: a single-line body preview.
export function mailSnippet(m: TaskMessage): string {
  const s = m.body.trim().replace(/\s+/g, ' ');
  return s.length > 100 ? `${s.slice(0, 99)}…` : s;
}

// "2026-07-18T09:30:00Z" → "2026-07-18 09:30" for list rows.
function shortDate(iso: string): string {
  return iso.slice(0, 16).replace('T', ' ');
}

type ComposeFile = { name: string; mime: string; size: number; data_base64: string };

export default function WorkspaceMail(props: { onOpenTask: (id: string) => void }) {
  const state = taskman.state;
  const { notify, toast } = createToast();

  onMount(() => void taskman.recheck());

  const cache = createAttachmentCache((msgId, file) => taskMailAttachmentGet(msgId, file));
  onCleanup(() => cache.dispose());

  const wsAgents = createMemo(() => (state.workspace ? taskman.agentsFor(state.workspace) : []));
  const wsAgentIds = createMemo(() => new Set(wsAgents().map((a) => a.id)));

  // The user inbox restricted to this workspace's agents (+ system notices).
  const inboxMessages = createMemo(() =>
    state.userInbox.filter((m) => m.from === 'system' || wsAgentIds().has(m.from)),
  );
  const inboxUnread = createMemo(() =>
    inboxMessages().filter((m) => !m.acked_at && !m.archived_at),
  );

  // One rail row per agent group; the daemon merges the group's thread.
  const groups = createMemo(() => mailGroupsFor(wsAgents(), state.unread));
  const activeGroups = createMemo(() => groups().filter((g) => !g.archived));
  const archivedGroups = createMemo(() => groups().filter((g) => g.archived));

  const selected = () => state.selectedBox;
  const selectedGroup = () => groups().find((g) => g.id === selected());
  const selectedName = () => (selected() === 'user' ? 'You' : (selectedGroup()?.name ?? ''));
  const selectedArchived = () => selectedGroup()?.archived ?? false;

  const [tab, setTab] = createSignal<'inbox' | 'archived'>('inbox');
  const [openId, setOpenId] = createSignal<string | null>(null);
  const [viewing, setViewing] = createSignal<TaskAttachment | null>(null);

  // Switching mailboxes resets the open message and the tab.
  createEffect(() => {
    selected();
    setTab('inbox');
    setOpenId(null);
    setViewing(null);
  });

  const actorName = (actor: string) => {
    if (actor === 'user') return 'you';
    if (actor === 'system') return 'system';
    return state.allAgents.find((a) => a.id === actor)?.name ?? actor;
  };

  // Newest first; the daemon returns oldest first.
  const listMessages = createMemo(() => {
    const source =
      selected() === 'user'
        ? inboxMessages().filter((m) => (tab() === 'archived' ? m.archived_at : !m.archived_at))
        : state.thread;
    return [...source].sort((a, b) => b.sent_at.localeCompare(a.sent_at));
  });
  const openMsg = createMemo(() => listMessages().find((m) => m.id === openId()) ?? null);

  // Opening a message is the ack.
  const openMessage = (m: TaskMessage) => {
    setViewing(null);
    setOpenId(m.id);
    if (m.to === 'user' && !m.acked_at) void taskman.ackUser([m.id]);
  };

  const archive = async (m: TaskMessage) => {
    await taskman.archiveUser([m.id]);
    if (tab() === 'inbox') setOpenId(null);
  };
  const unarchive = async (m: TaskMessage) => {
    await taskman.unarchiveUser([m.id]);
    if (tab() === 'archived') setOpenId(null);
  };

  const download = async (msg: TaskMessage, att: TaskAttachment) => {
    try {
      const url = await cache.urlFor(msg.id, att);
      const link = document.createElement('a');
      link.href = url;
      link.download = att.name;
      link.click();
    } catch (e) {
      notify('danger', `Download failed: ${String(e)}`);
    }
  };

  // --- compose --------------------------------------------------------------

  const [composeOpen, setComposeOpen] = createSignal(false);
  const [subject, setSubject] = createSignal('');
  const [body, setBody] = createSignal('');
  const [taskRef, setTaskRef] = createSignal('');
  const [files, setFiles] = createSignal<ComposeFile[]>([]);
  const [sending, setSending] = createSignal(false);
  let picker: HTMLInputElement | undefined;

  const openCompose = () => {
    setSubject('');
    setBody('');
    setTaskRef('');
    setFiles([]);
    setComposeOpen(true);
  };

  const handlePicked = async (picked: FileList | null) => {
    if (!picked) return;
    for (const file of Array.from(picked)) {
      if (files().length >= MAX_MAIL_ATTACHMENTS) {
        notify('danger', `A message carries at most ${MAX_MAIL_ATTACHMENTS} attachments`);
        break;
      }
      if (file.size > MAX_ATTACHMENT_BYTES) {
        notify('danger', `${file.name} exceeds the 10 MB attachment limit`);
        continue;
      }
      if (files().some((f) => f.name.toLowerCase() === file.name.toLowerCase())) {
        notify('danger', `${file.name} is already attached`);
        continue;
      }
      const data = await fileToBase64(file);
      setFiles((prev) => [
        ...prev,
        {
          name: file.name,
          mime: file.type || 'application/octet-stream',
          size: file.size,
          data_base64: data,
        },
      ]);
    }
  };

  const send = async () => {
    const to = selected();
    const text = body().trim();
    if (!to || to === 'user' || !text || sending()) return;
    const opts: MailSendOpts = {};
    if (subject().trim()) opts.subject = subject().trim();
    if (taskRef()) opts.task = taskRef();
    if (files().length > 0) {
      opts.attachments = files().map((f) => ({
        name: f.name,
        mime: f.mime,
        data_base64: f.data_base64,
      }));
    }
    setSending(true);
    try {
      const sent = await taskman.mutate(() => taskMailSend(to, text, opts));
      if (sent) {
        setComposeOpen(false);
        notify('success', `Sent to ${selectedName()}`);
      }
    } finally {
      setSending(false);
    }
  };

  return (
    <div class="mail-page">
      <Show when={state.error}>
        <div class="main-error taskman-error">
          <span>{state.error}</span>
          <button
            class="main-error-x"
            title="Dismiss"
            aria-label="Dismiss error"
            onClick={() => taskman.clearError()}
          >
            <X size={14} strokeWidth={1.5} />
          </button>
        </div>
      </Show>
      <Show when={state.available} fallback={<OfflineHint />}>
        <div class="mail-layout">
          <div class="mail-list">
            <div class="eyebrow">Mailboxes</div>
            <MailboxRows
              boxes={[
                {
                  id: 'user',
                  name: 'You',
                  unread: inboxUnread().length,
                  archived: false,
                  online: true,
                },
              ]}
              selected={selected()}
              onSelect={(id) => void taskman.openBox(id)}
              user
            />
            <Show when={activeGroups().length > 0}>
              <div class="mail-list-section">
                <Bot size={11} /> Agents
              </div>
              <MailboxRows
                boxes={activeGroups()}
                selected={selected()}
                onSelect={(id) => void taskman.openBox(id)}
              />
            </Show>
            <Show when={archivedGroups().length > 0}>
              <div class="mail-list-section">
                <Archive size={11} /> Archived agents
              </div>
              <MailboxRows
                boxes={archivedGroups()}
                selected={selected()}
                onSelect={(id) => void taskman.openBox(id)}
              />
            </Show>
          </div>

          <Show when={selected()} fallback={<div class="empty">Select a mailbox.</div>}>
            <div class="mail-msglist">
              <div class="mail-msglist-head">
                <Show
                  when={selected() === 'user'}
                  fallback={<span class="mail-msglist-title">{selectedName()}</span>}
                >
                  <div class="mail-tabs">
                    <button
                      class="mail-tab"
                      classList={{ 'is-active': tab() === 'inbox' }}
                      onClick={() => setTab('inbox')}
                    >
                      Inbox
                    </button>
                    <button
                      class="mail-tab"
                      classList={{ 'is-active': tab() === 'archived' }}
                      onClick={() => setTab('archived')}
                    >
                      Archived
                    </button>
                  </div>
                </Show>
                <Show when={selected() !== 'user' && !selectedArchived()}>
                  <Button variant="secondary" size="sm" icon={PenLine} onClick={openCompose}>
                    Compose
                  </Button>
                </Show>
              </div>
              <Show when={listMessages().length === 0}>
                <div class="empty">No messages.</div>
              </Show>
              <For each={listMessages()}>
                {(m) => (
                  <a
                    class="mail-msglist-item"
                    classList={{
                      'is-unread': m.to === 'user' && !m.acked_at,
                      'is-active': openId() === m.id,
                    }}
                    onClick={() => openMessage(m)}
                  >
                    <div class="mail-msglist-top">
                      <span class="mail-msglist-from">{actorName(m.from)}</span>
                      <span class="col-mono mail-msglist-date">{shortDate(m.sent_at)}</span>
                    </div>
                    <div class="mail-msglist-subject">{mailSubject(m)}</div>
                    <div class="mail-msglist-bottom">
                      <span class="mail-msglist-snippet">{mailSnippet(m)}</span>
                      <Show when={(m.attachments?.length ?? 0) > 0}>
                        <Paperclip size={12} strokeWidth={1.5} />
                      </Show>
                      <Show when={m.task}>
                        <span class="col-mono mail-msglist-task">{m.task}</span>
                      </Show>
                    </div>
                  </a>
                )}
              </For>
            </div>

            <div class="mail-read">
              <Show when={openMsg()} fallback={<div class="empty">Select a message.</div>}>
                {(msg) => (
                  <>
                    <div class="mail-read-head">
                      <div class="mail-read-subject">{mailSubject(msg())}</div>
                      <div class="mail-read-meta">
                        <span class="mail-read-actors">
                          {actorName(msg().from)} → {actorName(msg().to)}
                        </span>
                        <span class="col-mono">{msg().sent_at}</span>
                        <Show when={msg().task}>
                          <button
                            class="mail-read-taskchip col-mono"
                            title="Open task"
                            onClick={() => props.onOpenTask(msg().task!)}
                          >
                            re {msg().task}
                          </button>
                        </Show>
                        <span class="mail-read-spacer" />
                        <Show when={msg().to === 'user'}>
                          <Show
                            when={!msg().archived_at}
                            fallback={
                              <Button
                                variant="ghost"
                                size="sm"
                                icon={ArchiveRestore}
                                onClick={() => void unarchive(msg())}
                              >
                                Unarchive
                              </Button>
                            }
                          >
                            <Button
                              variant="ghost"
                              size="sm"
                              icon={Archive}
                              onClick={() => void archive(msg())}
                            >
                              Archive
                            </Button>
                          </Show>
                        </Show>
                      </div>
                    </div>
                    <div class="mail-read-body">{msg().body}</div>
                    <Show when={(msg().attachments?.length ?? 0) > 0}>
                      <div class="mail-read-attachments">
                        <div class="eyebrow">Attachments</div>
                        <For each={msg().attachments}>
                          {(att) => (
                            <div class="task-attachment-row">
                              <FileTypeIcon name={att.name} />
                              <button
                                class="task-attachment-name"
                                title={`${att.name} · ${att.mime}`}
                                onClick={() => setViewing(att)}
                              >
                                {att.name}
                              </button>
                              <span class="col-mono task-attachment-size">
                                {formatSize(att.size)}
                              </span>
                              <div class="task-attachment-actions">
                                <button
                                  title="Download"
                                  aria-label="Download"
                                  onClick={() => void download(msg(), att)}
                                >
                                  <Paperclip size={14} strokeWidth={1.5} />
                                </button>
                              </div>
                            </div>
                          )}
                        </For>
                      </div>
                    </Show>
                    <Show when={viewing()}>
                      {(att) => (
                        <AttachmentViewer
                          taskId={msg().id}
                          attachment={att()}
                          attachments={msg().attachments ?? []}
                          cache={cache}
                          notify={notify}
                          readonly
                          onClose={() => setViewing(null)}
                          onOpen={(next) => setViewing(next)}
                        />
                      )}
                    </Show>
                  </>
                )}
              </Show>
            </div>
          </Show>
        </div>
      </Show>

      <Show when={composeOpen()}>
        <div class="taskman-modal-backdrop" onClick={() => setComposeOpen(false)}>
          <div class="taskman-modal mail-compose-modal" onClick={(e) => e.stopPropagation()}>
            <h2>Message {selectedName()}</h2>
            <div class="taskman-field">
              <Input
                label="Subject"
                placeholder="(optional)"
                value={subject()}
                onInput={(e: InputEvent) => setSubject((e.currentTarget as HTMLInputElement).value)}
              />
            </div>
            <div class="taskman-field">
              <span class="eyebrow">Task</span>
              {/* Active-board tasks only; sibling boards aren't offered. */}
              <select
                class="finput"
                value={taskRef()}
                onInput={(e) => setTaskRef(e.currentTarget.value)}
              >
                <option value="">(none)</option>
                <For each={state.tasks}>
                  {(t) => (
                    <option value={t.id}>
                      {t.id} — {t.title}
                    </option>
                  )}
                </For>
              </select>
            </div>
            <div class="taskman-field">
              <span class="eyebrow">Message</span>
              <textarea
                class="finput mail-compose-body"
                rows={6}
                placeholder="Write your message… (Ctrl+Enter to send)"
                value={body()}
                onInput={(e) => setBody(e.currentTarget.value)}
                onKeyDown={(e) => {
                  if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) void send();
                }}
              />
            </div>
            <Show when={files().length > 0}>
              <div class="mail-compose-files">
                <For each={files()}>
                  {(f) => (
                    <span class="mail-compose-file">
                      <FileTypeIcon name={f.name} />
                      {f.name}
                      <span class="col-mono">{formatSize(f.size)}</span>
                      <button
                        title="Remove"
                        aria-label={`Remove ${f.name}`}
                        onClick={() => setFiles((prev) => prev.filter((x) => x.name !== f.name))}
                      >
                        <X size={12} strokeWidth={1.5} />
                      </button>
                    </span>
                  )}
                </For>
              </div>
            </Show>
            <div class="taskman-modal-actions">
              <Button variant="ghost" size="sm" icon={Paperclip} onClick={() => picker?.click()}>
                Attach
              </Button>
              <span class="taskman-modal-spacer" />
              <Button variant="ghost" size="sm" onClick={() => setComposeOpen(false)}>
                Cancel
              </Button>
              <Button
                variant="primary"
                size="sm"
                icon={Send}
                disabled={!body().trim() || sending()}
                onClick={() => void send()}
              >
                {sending() ? 'Sending…' : 'Send'}
              </Button>
            </div>
            <input
              type="file"
              multiple
              hidden
              ref={picker}
              onChange={(e) => {
                void handlePicked(e.currentTarget.files);
                // Reset so the same file can be picked again.
                e.currentTarget.value = '';
              }}
            />
          </div>
        </div>
      </Show>
      <ToastHost toast={toast} />
    </div>
  );
}

type MailBoxRow = {
  id: string;
  name: string;
  unread: number;
  archived: boolean;
  online: boolean;
};

function MailboxRows(props: {
  boxes: MailBoxRow[];
  selected: string | null;
  onSelect: (id: string) => void;
  user?: boolean;
}) {
  return (
    <For each={props.boxes}>
      {(box) => (
        <a
          class="mail-box"
          classList={{ 'is-active': props.selected === box.id, 'is-archived': box.archived }}
          onClick={() => props.onSelect(box.id)}
        >
          <Show when={props.user}>
            <User size={14} strokeWidth={1.5} />
          </Show>
          <span class="mail-box-name">{box.name}</span>
          <Show when={!props.user && !box.archived}>
            <span class="mail-box-presence" classList={{ 'is-online': box.online }} />
          </Show>
          <Show when={box.unread > 0}>
            <Badge tone="accent">{box.unread}</Badge>
          </Show>
        </a>
      )}
    </For>
  );
}
