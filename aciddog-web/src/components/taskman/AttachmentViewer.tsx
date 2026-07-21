// Modal viewer/editor for one task attachment. Images get a lightbox,
// markdown gets a rendered Preview with an Edit mode, other text files get a
// read-only CodeMirror view with an Edit mode, binaries get a download
// prompt. Edits save through /api/task/attachment/update (bumping
// `updated_at`, which busts the payload cache).

import { createEffect, createMemo, createSignal, Match, Show, Switch } from 'solid-js';
import { Download, Eye, Pencil, X } from 'lucide-solid';

import { Button } from '@forge/ui';
import { taskAttachmentUpdate } from '../../api/client';
import type { TaskAttachment } from '../../api/types';
import { taskman } from '../../state/taskman';
import { CodeEdit, CodeView } from '../FileBrowser';
import type { AttachmentCache } from './attachments';
import { attachmentKind, formatSize, textToBase64 } from './attachments';
import MarkdownView from './MarkdownView';
import type { Notify } from './notify';

interface Props {
  // Task id, or a message id when viewing mail attachments (readonly).
  taskId: string;
  attachment: TaskAttachment;
  // Siblings, for markdown image/link resolution and navigation.
  attachments: TaskAttachment[];
  cache: AttachmentCache;
  notify: Notify;
  onClose: () => void;
  // Open another attachment in this viewer (markdown links to siblings).
  onOpen: (att: TaskAttachment) => void;
  // Hide the Edit/Save affordances — mail attachments are immutable, and the
  // save path targets the task attachment route.
  readonly?: boolean;
}

export default function AttachmentViewer(props: Props) {
  const kind = createMemo(() => attachmentKind(props.attachment.name, props.attachment.mime));
  const [editing, setEditing] = createSignal(false);
  const [url, setUrl] = createSignal<string | null>(null);
  const [text, setText] = createSignal<string | null>(null);
  const [error, setError] = createSignal<string | null>(null);
  let draft = '';

  // (Re)load the payload when the viewed attachment changes.
  createEffect(() => {
    const att = props.attachment;
    const k = kind();
    setUrl(null);
    setText(null);
    setError(null);
    setEditing(false);
    if (k === 'image') {
      props.cache
        .urlFor(props.taskId, att)
        .then(setUrl)
        .catch((e: unknown) => setError(String(e)));
    } else if (k === 'markdown' || k === 'text') {
      props.cache
        .textFor(props.taskId, att)
        .then((t) => {
          draft = t;
          setText(t);
        })
        .catch((e: unknown) => setError(String(e)));
    }
  });

  const save = async () => {
    const att = props.attachment;
    const result = await taskman.mutate(() =>
      taskAttachmentUpdate(props.taskId, att.id, { data_base64: textToBase64(draft) }),
    );
    if (result !== undefined) {
      props.cache.invalidate(att.id);
      props.notify('success', `Saved ${att.name}`);
      setEditing(false);
      // Show the saved text immediately; the store refetch updates metadata.
      setText(draft);
    }
  };

  const download = async () => {
    try {
      const objectUrl = await props.cache.urlFor(props.taskId, props.attachment);
      const link = document.createElement('a');
      link.href = objectUrl;
      link.download = props.attachment.name;
      link.click();
    } catch (e) {
      props.notify('danger', `Download failed: ${String(e)}`);
    }
  };

  const textual = createMemo(() => kind() === 'markdown' || kind() === 'text');
  const editable = createMemo(() => textual() && !props.readonly);

  return (
    <div class="taskman-modal-backdrop" onClick={() => props.onClose()}>
      <div
        class="taskman-modal attachment-viewer-modal"
        classList={{ 'attachment-viewer-image': kind() === 'image' }}
        onClick={(e) => e.stopPropagation()}
      >
        <div class="attachment-viewer-head">
          <span class="attachment-viewer-name" title={props.attachment.name}>
            {props.attachment.name}
          </span>
          <span class="col-mono attachment-viewer-size">{formatSize(props.attachment.size)}</span>
          <Show when={editable()}>
            <div class="attachment-viewer-toolbar">
              <Button
                variant={editing() ? 'ghost' : 'secondary'}
                size="sm"
                icon={Eye}
                onClick={() => setEditing(false)}
              >
                {kind() === 'markdown' ? 'Preview' : 'View'}
              </Button>
              <Button
                variant={editing() ? 'secondary' : 'ghost'}
                size="sm"
                icon={Pencil}
                onClick={() => setEditing(true)}
              >
                Edit
              </Button>
              <Show when={editing()}>
                <Button variant="primary" size="sm" onClick={() => void save()}>
                  Save
                </Button>
              </Show>
            </div>
          </Show>
          <Button variant="ghost" size="sm" icon={Download} onClick={() => void download()}>
            Download
          </Button>
          <button
            class="main-error-x"
            title="Close"
            aria-label="Close"
            onClick={() => props.onClose()}
          >
            <X size={16} strokeWidth={1.5} />
          </button>
        </div>
        <div class="attachment-viewer-body">
          <Show when={!error()} fallback={<div class="attachment-viewer-empty">{error()}</div>}>
            <Switch>
              <Match when={kind() === 'image'}>
                <Show when={url()} fallback={<div class="attachment-viewer-empty">Loading…</div>}>
                  <img class="attachment-image" src={url()!} alt={props.attachment.name} />
                </Show>
              </Match>
              <Match when={kind() === 'binary'}>
                <div class="attachment-viewer-empty">
                  No preview for this file type.
                  <Button
                    variant="secondary"
                    size="sm"
                    icon={Download}
                    onClick={() => void download()}
                  >
                    Download
                  </Button>
                </div>
              </Match>
              <Match when={textual()}>
                <Show
                  when={text() !== null}
                  fallback={<div class="attachment-viewer-empty">Loading…</div>}
                >
                  <Show
                    when={editing()}
                    fallback={
                      <Show
                        when={kind() === 'markdown'}
                        fallback={<CodeView content={text()!} filename={props.attachment.name} />}
                      >
                        <MarkdownView
                          markdown={text()!}
                          taskId={props.taskId}
                          attachments={props.attachments}
                          cache={props.cache}
                          onOpenAttachment={(att) => props.onOpen(att)}
                        />
                      </Show>
                    }
                  >
                    {/* CodeEdit takes the INITIAL doc only — keyed remount per attachment+load. */}
                    <Show when={text()} keyed>
                      {(initial) => (
                        <CodeEdit
                          content={initial}
                          filename={props.attachment.name}
                          onChange={(t) => (draft = t)}
                          onSave={() => void save()}
                        />
                      )}
                    </Show>
                  </Show>
                </Show>
              </Match>
            </Switch>
          </Show>
        </div>
      </div>
    </div>
  );
}
