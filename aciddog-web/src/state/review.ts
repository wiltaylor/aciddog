// Code-review state: at most one active review per workspace, held
// client-side while the user annotates files and diffs in RepoView.
// Finishing a review serializes it with `reviewToMarkdown` and attaches the
// markdown to a ticket (existing or new) so an agent can pick the ticket up
// and resolve the comments. Module-level store, precedent: subman.ts.

import { createStore, produce } from 'solid-js/store';

import type { RepoCheckout } from '../api/types';

// Which numbering a comment's `line` refers to:
//   'file' — the checkout's current file content (All-files view, or a
//            context line of a diff);
//   'add'  — an added diff line (post-change / new-file numbering);
//   'del'  — a removed diff line (pre-change / old-file numbering).
export type ReviewSide = 'file' | 'add' | 'del';

export interface ReviewComment {
  id: string;
  // Path relative to the checkout root.
  path: string;
  line: number;
  // Optional inclusive range end (same numbering as `line`).
  endLine?: number;
  side: ReviewSide;
  // The commented code line's text, truncated — anchors the comment even if
  // line numbers drift.
  snippet: string;
  body: string;
}

// The checkout captured when the review starts (its head may advance while
// the review is open — comments anchor to this snapshot).
export interface ReviewCheckout {
  name: string;
  kind: 'main' | 'worktree';
  branch: string | null;
  head: string;
}

export interface Review {
  repo: string;
  checkout: ReviewCheckout;
  // ISO timestamp of when the review was started.
  startedAt: string;
  comments: ReviewComment[];
}

const [reviews, setReviews] = createStore<Record<string, Review>>({});

let nextId = 1;

export const activeReview = (workspace: string): Review | null => reviews[workspace] ?? null;

export function startReview(workspace: string, repo: string, checkout: RepoCheckout): void {
  setReviews(workspace, {
    repo,
    checkout: {
      name: checkout.name,
      kind: checkout.kind,
      branch: checkout.branch,
      head: checkout.head,
    },
    startedAt: new Date().toISOString(),
    comments: [],
  });
}

export function cancelReview(workspace: string): void {
  setReviews(
    produce((all) => {
      delete all[workspace];
    }),
  );
}

// Snippets are single code lines kept short — they anchor, they don't quote.
export const SNIPPET_MAX = 200;
export const truncateSnippet = (text: string): string =>
  text.length > SNIPPET_MAX ? `${text.slice(0, SNIPPET_MAX - 1)}…` : text;

export function addComment(
  workspace: string,
  comment: Omit<ReviewComment, 'id'>,
): ReviewComment | null {
  const review = reviews[workspace];
  if (!review) return null;
  const added: ReviewComment = {
    ...comment,
    snippet: truncateSnippet(comment.snippet),
    id: `rc-${nextId++}`,
  };
  setReviews(workspace, 'comments', review.comments.length, added);
  return added;
}

export function updateComment(workspace: string, id: string, body: string): void {
  const idx = reviews[workspace]?.comments.findIndex((c) => c.id === id) ?? -1;
  if (idx >= 0) setReviews(workspace, 'comments', idx, 'body', body);
}

export function removeComment(workspace: string, id: string): void {
  if (!reviews[workspace]) return;
  setReviews(workspace, 'comments', (comments) => comments.filter((c) => c.id !== id));
}

/* --------------------------- markdown export ----------------------------- */

// A code fence longer than any backtick run inside the snippet, so the
// snippet can never break out of it.
const fenceFor = (snippet: string): string => {
  const longest = (snippet.match(/`+/g) ?? []).reduce((max, run) => Math.max(max, run.length), 0);
  return '`'.repeat(Math.max(3, longest + 1));
};

const sideNote = (side: ReviewSide): string => {
  if (side === 'add') return ' (added line)';
  if (side === 'del') return ' (removed line — pre-change numbering)';
  return '';
};

// Serialize a review to the markdown that gets attached to a ticket. Agents
// read this to resolve the comments, so it spells out exactly which checkout
// and which numbering every comment refers to.
export function reviewToMarkdown(review: Review): string {
  const c = review.checkout;
  const checkoutLabel = c.kind === 'main' ? 'main checkout' : `worktree ${c.name}`;
  const lines: string[] = [
    `# Code review: ${review.repo} (${c.branch ?? c.name})`,
    '',
    `- Repository: ${review.repo}`,
    `- Checkout: ${checkoutLabel}`,
    `- Branch: ${c.branch ?? '(detached)'}`,
    `- Head at review start: ${c.head}`,
    `- Started: ${review.startedAt}`,
    `- Comments: ${review.comments.length}`,
    '',
    'Line numbers refer to the files as of the head commit above. Comments',
    'marked "removed line" use the pre-change (old-file) numbering of the',
    'reviewed diff; all other comments use the current file contents. Each',
    'fenced block quotes the exact line the comment is anchored to.',
  ];

  // Group by path in first-commented order; sort by line within a file.
  const paths: string[] = [];
  for (const comment of review.comments) {
    if (!paths.includes(comment.path)) paths.push(comment.path);
  }
  for (const path of paths) {
    lines.push('', `## ${path}`);
    const inFile = review.comments
      .filter((comment) => comment.path === path)
      .sort((a, b) => a.line - b.line);
    for (const comment of inFile) {
      const range =
        comment.endLine != null && comment.endLine !== comment.line
          ? `${comment.line}-${comment.endLine}`
          : `${comment.line}`;
      const fence = fenceFor(comment.snippet);
      lines.push(
        '',
        `### ${path}:${range}${sideNote(comment.side)}`,
        '',
        fence,
        comment.snippet,
        fence,
        '',
        comment.body,
      );
    }
  }
  return `${lines.join('\n')}\n`;
}
