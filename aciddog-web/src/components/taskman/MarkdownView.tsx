// Rendered-markdown view for task attachments. Relative image/link refs that
// match a sibling attachment name are emitted as src-less placeholders
// (data-attachment attributes), the HTML is sanitized with DOMPurify, and a
// post-pass resolves the placeholders to blob object URLs / click handlers —
// blob URLs never travel through the sanitizer config that way. marked and
// dompurify are lazy-loaded (code-split like the CodeMirror languages).

import { createEffect, onCleanup } from 'solid-js';

import type { TaskAttachment } from '../../api/types';
import type { AttachmentCache } from './attachments';

interface Props {
  markdown: string;
  taskId: string;
  attachments: TaskAttachment[];
  cache: AttachmentCache;
  onOpenAttachment?: (att: TaskAttachment) => void;
}

const SCHEME = /^[a-z][a-z0-9+.-]*:/i;

// A ref counts as an attachment lookup when it's relative (no scheme, not
// absolute) and names a sibling attachment (case-insensitive).
export function matchAttachment(
  href: string | null | undefined,
  attachments: TaskAttachment[],
): TaskAttachment | undefined {
  if (!href || SCHEME.test(href) || href.startsWith('/') || href.startsWith('#')) return undefined;
  let name = href.replace(/^\.\//, '');
  try {
    name = decodeURIComponent(name);
  } catch {
    // A malformed escape sequence is fine — match the raw string instead.
  }
  return attachments.find((a) => a.name.toLowerCase() === name.toLowerCase());
}

function escapeHtml(s: string): string {
  return s
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;');
}

export async function renderMarkdown(
  markdown: string,
  attachments: TaskAttachment[],
): Promise<string> {
  const [{ Marked }, { default: DOMPurify }] = await Promise.all([
    import('marked'),
    import('dompurify'),
  ]);
  const marked = new Marked({
    renderer: {
      image({ href, text }) {
        const att = matchAttachment(href, attachments);
        if (!att) return false;
        return `<img data-attachment="${escapeHtml(att.name)}" alt="${escapeHtml(text ?? '')}">`;
      },
      link({ href, tokens }) {
        const att = matchAttachment(href, attachments);
        if (!att) return false;
        const inner = this.parser.parseInline(tokens);
        return `<a data-attachment-link="${escapeHtml(att.name)}">${inner}</a>`;
      },
    },
  });
  const html = await marked.parse(markdown);
  return DOMPurify.sanitize(html);
}

export default function MarkdownView(props: Props) {
  let container!: HTMLDivElement;
  let generation = 0;

  createEffect(() => {
    const markdown = props.markdown;
    const attachments = props.attachments;
    const mine = ++generation;
    void (async () => {
      const html = await renderMarkdown(markdown, attachments);
      if (mine !== generation || !container) return;
      container.innerHTML = html;
      // Resolve placeholders: blob URLs are assigned as DOM properties, so
      // they never pass through the sanitizer.
      for (const img of Array.from(
        container.querySelectorAll<HTMLImageElement>('[data-attachment]'),
      )) {
        const att = attachments.find((a) => a.name === img.dataset.attachment);
        if (!att) continue;
        void props.cache.urlFor(props.taskId, att).then((url) => {
          if (mine === generation) img.src = url;
        });
      }
      for (const link of Array.from(
        container.querySelectorAll<HTMLAnchorElement>('[data-attachment-link]'),
      )) {
        const att = attachments.find((a) => a.name === link.dataset.attachmentLink);
        if (!att) continue;
        link.addEventListener('click', (e) => {
          e.preventDefault();
          props.onOpenAttachment?.(att);
        });
      }
    })();
  });

  onCleanup(() => {
    generation++;
  });

  return <div class="markdown-body" ref={container} />;
}
