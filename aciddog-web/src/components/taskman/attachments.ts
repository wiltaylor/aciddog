// Attachment helpers for the task drawer: kind detection for the viewer and
// a per-drawer cache of fetched payloads (blob object URLs are revoked on
// dispose; replace/edit bumps `updated_at`, which busts the cache entry).

import { taskAttachmentGet } from '../../api/client';
import type { TaskAttachment } from '../../api/types';
import { matchLanguage } from '../FileBrowser';

export type AttachmentKind = 'image' | 'markdown' | 'text' | 'binary';

const MD_EXT = /\.(md|markdown|mdx)$/i;

export function attachmentKind(name: string, mime: string): AttachmentKind {
  if (mime.startsWith('image/')) return 'image';
  if (MD_EXT.test(name) || mime === 'text/markdown') return 'markdown';
  if (
    mime.startsWith('text/') ||
    mime === 'application/json' ||
    mime === 'application/yaml' ||
    mime.endsWith('+json') ||
    mime.endsWith('+xml') ||
    matchLanguage(name) !== null
  ) {
    return 'text';
  }
  return 'binary';
}

export function formatSize(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}

export function base64ToBlob(data: string, mime: string): Blob {
  const bytes = Uint8Array.from(atob(data), (char) => char.charCodeAt(0));
  return new Blob([bytes], { type: mime || 'application/octet-stream' });
}

// UTF-8 text → pure base64 (btoa alone is Latin-1 only).
export function textToBase64(text: string): string {
  const bytes = new TextEncoder().encode(text);
  let binary = '';
  for (const b of bytes) binary += String.fromCharCode(b);
  return btoa(binary);
}

interface CacheEntry {
  key: string; // id + updated_at
  blob: Blob;
  url?: string;
}

export interface AttachmentCache {
  blobFor(ownerId: string, att: TaskAttachment): Promise<Blob>;
  urlFor(ownerId: string, att: TaskAttachment): Promise<string>;
  textFor(ownerId: string, att: TaskAttachment): Promise<string>;
  invalidate(attId: string): void;
  dispose(): void;
}

// The owner id is a task id by default; mail passes a message id together
// with a fetcher hitting the mailbox attachment route.
export function createAttachmentCache(
  fetch: (
    ownerId: string,
    file: string,
  ) => Promise<{ attachment: TaskAttachment; data: string }> = taskAttachmentGet,
): AttachmentCache {
  const entries = new Map<string, CacheEntry>();

  const evict = (entry: CacheEntry | undefined) => {
    if (entry?.url) URL.revokeObjectURL(entry.url);
  };

  const load = async (ownerId: string, att: TaskAttachment): Promise<CacheEntry> => {
    const key = `${att.id}:${att.updated_at}`;
    const cached = entries.get(att.id);
    if (cached && cached.key === key) return cached;
    evict(cached);
    const res = await fetch(ownerId, att.id);
    const entry: CacheEntry = { key, blob: base64ToBlob(res.data, res.attachment.mime) };
    entries.set(att.id, entry);
    return entry;
  };

  return {
    async blobFor(taskId, att) {
      return (await load(taskId, att)).blob;
    },
    async urlFor(taskId, att) {
      const entry = await load(taskId, att);
      entry.url ??= URL.createObjectURL(entry.blob);
      return entry.url;
    },
    async textFor(taskId, att) {
      return (await load(taskId, att)).blob.text();
    },
    invalidate(attId) {
      evict(entries.get(attId));
      entries.delete(attId);
    },
    dispose() {
      for (const entry of entries.values()) evict(entry);
      entries.clear();
    },
  };
}
