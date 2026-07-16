// The task drawer's Attachments section: one row per file (open / download /
// replace / delete) plus an Add-file picker. Uploads travel as pure base64
// through /api/task/attachment/*; the daemon enforces the 10 MiB cap, names
// and duplicates — the size guard here just fails fast before encoding.

import { createSignal, For } from 'solid-js';
import { Download, Paperclip, RefreshCw, Trash2 } from 'lucide-solid';

import { Button } from '@forge/ui';
import {
  fileToBase64,
  taskAttachmentAdd,
  taskAttachmentRemove,
  taskAttachmentUpdate,
} from '../../api/client';
import type { TaskAttachment, TaskItem } from '../../api/types';
import { FileTypeIcon } from '../FileBrowser';
import type { AttachmentCache } from './attachments';
import { formatSize } from './attachments';
import type { Notify } from './notify';

const MAX_ATTACHMENT_BYTES = 10 * 1024 * 1024;

interface Props {
  task: TaskItem;
  cache: AttachmentCache;
  notify: Notify;
  run: (fn: () => Promise<unknown>, okMsg?: string) => Promise<unknown>;
  onOpen: (att: TaskAttachment) => void;
}

export default function AttachmentsSection(props: Props) {
  let picker: HTMLInputElement | undefined;
  const [replaceTarget, setReplaceTarget] = createSignal<TaskAttachment | null>(null);
  const [busy, setBusy] = createSignal(false);

  const attachments = () => props.task.attachments ?? [];

  const pick = (target: TaskAttachment | null) => {
    setReplaceTarget(target);
    picker?.click();
  };

  const handlePicked = async (files: FileList | null) => {
    const file = files?.[0];
    if (!file) return;
    if (file.size > MAX_ATTACHMENT_BYTES) {
      props.notify('danger', `${file.name} exceeds the 10 MB attachment limit`);
      return;
    }
    setBusy(true);
    try {
      const data = await fileToBase64(file);
      const mime = file.type || 'application/octet-stream';
      const target = replaceTarget();
      if (target) {
        await props.run(
          () => taskAttachmentUpdate(props.task.id, target.id, { mime, data_base64: data }),
          `Replaced ${target.name}`,
        );
        props.cache.invalidate(target.id);
        return;
      }
      // Adding a file whose name is already taken becomes a replace (the
      // daemon treats names as unique per task).
      const existing = attachments().find((a) => a.name.toLowerCase() === file.name.toLowerCase());
      if (existing) {
        if (!window.confirm(`Replace existing "${existing.name}"?`)) return;
        await props.run(
          () => taskAttachmentUpdate(props.task.id, existing.id, { mime, data_base64: data }),
          `Replaced ${existing.name}`,
        );
        props.cache.invalidate(existing.id);
        return;
      }
      await props.run(
        () => taskAttachmentAdd(props.task.id, file.name, mime, data),
        `Attached ${file.name}`,
      );
    } finally {
      setBusy(false);
      setReplaceTarget(null);
    }
  };

  const download = async (att: TaskAttachment) => {
    try {
      const url = await props.cache.urlFor(props.task.id, att);
      const link = document.createElement('a');
      link.href = url;
      link.download = att.name;
      link.click();
    } catch (e) {
      props.notify('danger', `Download failed: ${String(e)}`);
    }
  };

  const remove = async (att: TaskAttachment) => {
    if (!window.confirm(`Delete attachment "${att.name}"?`)) return;
    await props.run(() => taskAttachmentRemove(props.task.id, att.id), `Deleted ${att.name}`);
    props.cache.invalidate(att.id);
  };

  return (
    <div class="task-detail-section">
      <div class="eyebrow">Attachments</div>
      <div class="task-attachments">
        <For each={attachments()}>
          {(att) => (
            <div class="task-attachment-row">
              <FileTypeIcon name={att.name} />
              <button
                class="task-attachment-name"
                title={`${att.name} · ${att.mime}`}
                onClick={() => props.onOpen(att)}
              >
                {att.name}
              </button>
              <span class="col-mono task-attachment-size">{formatSize(att.size)}</span>
              <div class="task-attachment-actions">
                <button title="Download" aria-label="Download" onClick={() => void download(att)}>
                  <Download size={14} strokeWidth={1.5} />
                </button>
                <button title="Replace" aria-label="Replace" onClick={() => pick(att)}>
                  <RefreshCw size={14} strokeWidth={1.5} />
                </button>
                <button
                  class="task-attachment-delete"
                  title="Delete"
                  aria-label="Delete"
                  onClick={() => void remove(att)}
                >
                  <Trash2 size={14} strokeWidth={1.5} />
                </button>
              </div>
            </div>
          )}
        </For>
      </div>
      <div class="task-assign-row">
        <Button
          variant="ghost"
          size="sm"
          icon={Paperclip}
          disabled={busy()}
          onClick={() => pick(null)}
        >
          {busy() ? 'Uploading…' : 'Add file'}
        </Button>
      </div>
      <input
        type="file"
        hidden
        ref={picker}
        onChange={(e) => {
          void handlePicked(e.currentTarget.files);
          // Reset so the same file can be picked again.
          e.currentTarget.value = '';
        }}
      />
    </div>
  );
}
