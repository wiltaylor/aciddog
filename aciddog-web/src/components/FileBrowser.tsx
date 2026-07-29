import {
  createEffect,
  createMemo,
  createSignal,
  For,
  on,
  onCleanup,
  onMount,
  Show,
} from 'solid-js';
import { ChevronRight, Folder, File as FileIcon, PanelLeft, Plus } from 'lucide-solid';
import { Button } from '@forge/ui';
import { EditorView, basicSetup } from 'codemirror';
import { gutter, GutterMarker, keymap } from '@codemirror/view';
import { indentWithTab } from '@codemirror/commands';
import { Compartment, EditorState } from '@codemirror/state';
import { LanguageDescription } from '@codemirror/language';
import { languages } from '@codemirror/language-data';

import { forgeTheme } from './codemirror-theme';
import { fsList, fsRead, gitDiff, gitStatus } from '../api/client';
import type { FsRead, GitStatus } from '../api/types';
import type { ReviewComment, ReviewSide } from '../state/review';
import { annotateDiffLines, type AnnotatedDiffLine } from './diffLines';
import { deviconClass, fallbackLanguageName } from './filetypes';

// A Files tab: expandable tree + read-only code viewer, with an all-files mode
// and a git-diff mode. Starts in `dir` (the workspace's directory).
// `class` is appended to the root container — a Files pane is sized by
// PaneGrid's absolute leaf, the workspace sub-page needs its own sizing.
export default function FileBrowser(props: { dir: string; class?: string }) {
  const [mode, setMode] = createSignal<'files' | 'git'>('files');
  const [selected, setSelected] = createSignal<string | null>(null);
  const [file, setFile] = createSignal<FsRead | null>(null);
  const [fileError, setFileError] = createSignal<string | null>(null);
  const [git, setGit] = createSignal<GitStatus | null>(null);
  const [diffPath, setDiffPath] = createSignal<string | null>(null);
  const [diff, setDiff] = createSignal('');
  const [diffError, setDiffError] = createSignal<string | null>(null);
  // Mobile: the tree/git list is an off-canvas drawer over the viewer. Starts
  // open (browse first); picking a file closes it so the viewer fills the screen.
  const [sideOpen, setSideOpen] = createSignal(true);

  const openFile = async (path: string) => {
    setSelected(path);
    setSideOpen(false);
    try {
      setFile(await fsRead(path));
      setFileError(null);
    } catch (e) {
      setFile(null);
      setFileError(e instanceof Error ? e.message : String(e));
    }
  };
  const loadGit = async () => {
    try {
      setGit(await gitStatus(props.dir));
    } catch {
      setGit({ is_repo: false, root: null, files: [] });
    }
  };
  const openDiff = async (relPath: string) => {
    setDiffPath(relPath);
    setSideOpen(false);
    try {
      setDiff((await gitDiff(props.dir, relPath)).diff);
      setDiffError(null);
    } catch (e) {
      setDiff('');
      setDiffError(e instanceof Error ? e.message : String(e));
    }
  };

  return (
    <div class={props.class ? `files-view ${props.class}` : 'files-view'}>
      <div class="files-bar">
        <button
          class="files-side-toggle"
          title="Browse files"
          aria-label="Browse files"
          onClick={() => setSideOpen((v) => !v)}
        >
          <PanelLeft size={16} strokeWidth={1.5} />
        </button>
        <div class="files-modes">
          <button classList={{ 'is-active': mode() === 'files' }} onClick={() => setMode('files')}>
            All files
          </button>
          <button
            classList={{ 'is-active': mode() === 'git' }}
            onClick={() => {
              setMode('git');
              void loadGit();
            }}
          >
            Git diff
          </button>
        </div>
        <span class="files-root col-mono" title={props.dir}>
          {props.dir}
        </span>
      </div>

      <div class="files-body">
        <Show when={sideOpen()}>
          <div class="files-backdrop" onClick={() => setSideOpen(false)} />
        </Show>
        <div class="files-side" classList={{ 'is-open': sideOpen() }}>
          <Show
            when={mode() === 'files'}
            fallback={<GitList git={git()} picked={diffPath} onPick={openDiff} />}
          >
            <TreeDir
              path={props.dir}
              name={basename(props.dir)}
              depth={0}
              defaultOpen
              onSelect={openFile}
              selected={selected}
            />
          </Show>
        </div>

        <div class="files-main">
          <Show
            when={mode() === 'files'}
            fallback={
              <Show
                when={!diffError()}
                fallback={<div class="files-empty">Could not load diff: {diffError()}</div>}
              >
                <DiffView text={diff()} path={diffPath()} />
              </Show>
            }
          >
            <Show
              when={!fileError()}
              fallback={<div class="files-empty">Could not open file: {fileError()}</div>}
            >
              <Show when={file()} fallback={<div class="files-empty">Select a file to view.</div>}>
                <Show
                  when={!file()!.binary}
                  fallback={<div class="files-empty">Binary file — not shown.</div>}
                >
                  <CodeView content={file()!.content ?? ''} filename={file()!.path} />
                </Show>
              </Show>
            </Show>
          </Show>
        </div>
      </div>
    </div>
  );
}

/* -------------------------------- tree ---------------------------------- */
// Exported for reuse by the Settings config editors (same fs endpoints).

export function TreeDir(props: {
  path: string;
  name: string;
  depth: number;
  defaultOpen?: boolean;
  onSelect: (p: string) => void;
  selected: () => string | null;
}) {
  const [open, setOpen] = createSignal(false);
  const [children, setChildren] = createSignal<{ name: string; type: 'dir' | 'file' }[] | null>(
    null,
  );

  const fetchChildren = async () => {
    try {
      setChildren((await fsList(props.path)).entries);
    } catch {
      setChildren([]);
    }
  };
  const load = async () => {
    if (children() !== null) return;
    await fetchChildren();
  };
  const toggle = async () => {
    const next = !open();
    setOpen(next);
    if (next) await load();
  };
  onMount(() => {
    if (props.defaultOpen) void toggle();
  });
  // A changed path means this row now shows a DIFFERENT directory (the repo
  // browser switching checkouts reuses the component): drop the cached
  // listing and reload when expanded.
  createEffect(
    on(
      () => props.path,
      (_path, prev) => {
        if (prev === undefined) return;
        setChildren(null);
        if (open()) void fetchChildren();
      },
    ),
  );

  return (
    <>
      <div
        class="tree-row"
        style={{ 'padding-left': `${props.depth * 12 + 6}px` }}
        onClick={toggle}
      >
        <ChevronRight
          size={13}
          strokeWidth={1.5}
          class="tree-chevron"
          classList={{ open: open() }}
        />
        <Folder size={14} strokeWidth={1.5} />
        <span class="tree-name">{props.name}</span>
      </div>
      <Show when={open()}>
        <For each={children() ?? []}>
          {(e) =>
            e.type === 'dir' ? (
              <TreeDir
                path={joinPath(props.path, e.name)}
                name={e.name}
                depth={props.depth + 1}
                onSelect={props.onSelect}
                selected={props.selected}
              />
            ) : (
              <div
                class="tree-row is-file"
                classList={{ 'is-selected': props.selected() === joinPath(props.path, e.name) }}
                style={{ 'padding-left': `${(props.depth + 1) * 12 + 6}px` }}
                onClick={() => props.onSelect(joinPath(props.path, e.name))}
              >
                <FileTypeIcon name={e.name} />
                <span class="tree-name">{e.name}</span>
              </div>
            )
          }
        </For>
      </Show>
    </>
  );
}

/** File-type icon: a colored devicon when we recognize the type, else the
 *  generic lucide file glyph. */
// Exported for reuse by the task attachments UI.
export function FileTypeIcon(props: { name: string }) {
  const cls = () => deviconClass(props.name);
  return (
    <Show when={cls()} fallback={<FileIcon size={14} strokeWidth={1.5} />}>
      <i class={`file-icon ${cls()}`} />
    </Show>
  );
}

/* ----------------------------- code viewer ------------------------------ */
// Exported for reuse by the workspace repo browser (RepoView).

// Optional review mode for CodeView: an extra clickable gutter. Clicking any
// line calls `onPick` (the host opens its comment editor); lines in `lines()`
// get a marker dot instead of the hover "+".
export interface CodeReviewProps {
  lines: () => Set<number>;
  onPick: (line: number, text: string) => void;
}

class ReviewGutterMarker extends GutterMarker {
  constructor(
    readonly cls: string,
    readonly glyph: string,
  ) {
    super();
  }
  override elementClass = '';
  override toDOM(): Node {
    const el = document.createElement('span');
    el.className = this.cls;
    el.textContent = this.glyph;
    return el;
  }
}

function reviewGutter(commented: Set<number>, onPick: (line: number, text: string) => void) {
  const mark = new ReviewGutterMarker('cm-review-mark', '●');
  const add = new ReviewGutterMarker('cm-review-add', '+');
  return gutter({
    class: 'cm-review-gutter',
    lineMarker: (view, block) =>
      commented.has(view.state.doc.lineAt(block.from).number) ? mark : add,
    domEventHandlers: {
      mousedown: (view, block) => {
        const line = view.state.doc.lineAt(block.from);
        onPick(line.number, line.text);
        return true;
      },
    },
  });
}

export function CodeView(props: { content: string; filename: string; review?: CodeReviewProps }) {
  let host: HTMLDivElement | undefined;
  let view: EditorView | undefined;
  const lang = new Compartment();
  const review = new Compartment();

  onMount(() => {
    if (!host) return;
    view = new EditorView({
      parent: host,
      doc: props.content,
      extensions: [
        basicSetup,
        ...forgeTheme,
        EditorView.editable.of(false),
        EditorState.readOnly.of(true),
        EditorView.lineWrapping,
        lang.of([]),
        review.of([]),
      ],
    });
  });
  onCleanup(() => view?.destroy());

  // Swap the document when a different file is selected.
  createEffect(() => {
    const content = props.content;
    if (view) view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: content } });
  });

  // Mount/refresh the review gutter. Rebuilt whenever the commented-line set
  // changes — reconfiguring the compartment forces the gutter to re-render
  // its markers (comment mutations happen outside CodeMirror's own updates).
  createEffect(() => {
    const r = props.review;
    const commented = r ? new Set(r.lines()) : null;
    if (!view) return;
    view.dispatch({
      effects: review.reconfigure(
        r && commented ? reviewGutter(commented, (line, text) => r.onPick(line, text)) : [],
      ),
    });
  });

  // Load + apply the language for the current filename (lazy, code-split).
  createEffect(() => {
    const name = props.filename;
    if (!view) return;
    const desc = matchLanguage(name);
    if (desc) {
      void desc.load().then((support) => {
        view?.dispatch({ effects: lang.reconfigure(support) });
      });
    } else {
      view.dispatch({ effects: lang.reconfigure([]) });
    }
  });

  return <div class="code-view" ref={host} />;
}

/// Filename → lazily-loadable language, filename matching first then the
/// curated extension fallback (shared by CodeView/CodeEdit and the task
/// attachment kind detection).
export function matchLanguage(name: string): LanguageDescription | null {
  const fallback = fallbackLanguageName(name);
  return (
    LanguageDescription.matchFilename(languages, name) ??
    (fallback ? LanguageDescription.matchLanguageName(languages, fallback) : null)
  );
}

/// Editable CodeMirror. `content` is the INITIAL document only — mount this
/// inside `<Show when={file} keyed>` so each file gets a fresh editor; never
/// add a content-swap effect (it would clobber in-flight edits) and never
/// feed `onChange` output back into `content`.
export function CodeEdit(props: {
  content: string;
  filename: string;
  onChange: (text: string) => void;
  onSave: () => void;
}) {
  let host: HTMLDivElement | undefined;
  let view: EditorView | undefined;
  const lang = new Compartment();

  onMount(() => {
    if (!host) return;
    view = new EditorView({
      parent: host,
      doc: props.content,
      extensions: [
        basicSetup,
        ...forgeTheme,
        EditorView.lineWrapping,
        lang.of([]),
        EditorView.updateListener.of((u) => {
          if (u.docChanged) props.onChange(u.state.doc.toString());
        }),
        // preventDefault stops the browser's own Save dialog; onSave reads
        // the parent's draft signal so it never closes over stale text.
        // indentWithTab: CodeMirror leaves Tab unbound by default (focus
        // accessibility) — in an editor pane Tab must indent (Esc then Tab
        // still moves focus).
        keymap.of([
          {
            key: 'Mod-s',
            preventDefault: true,
            run: () => {
              props.onSave();
              return true;
            },
          },
          indentWithTab,
        ]),
      ],
    });
    const desc = matchLanguage(props.filename);
    if (desc) {
      void desc.load().then((support) => {
        view?.dispatch({ effects: lang.reconfigure(support) });
      });
    }
  });
  onCleanup(() => view?.destroy());

  return <div class="code-view" ref={host} />;
}

/* ------------------------------ git views ------------------------------- */

export function GitList(props: {
  git: GitStatus | null;
  picked: () => string | null;
  onPick: (p: string) => void;
}) {
  return (
    <Show when={props.git} fallback={<div class="files-empty">Loading…</div>}>
      <Show
        when={props.git!.is_repo}
        fallback={<div class="files-empty">Not a git repository.</div>}
      >
        <Show
          when={props.git!.files.length > 0}
          fallback={<div class="files-empty">No changes.</div>}
        >
          <For each={props.git!.files}>
            {(f) => (
              <div
                class="git-row"
                classList={{ 'is-selected': props.picked() === f.path }}
                onClick={() => props.onPick(f.path)}
              >
                <span class={`git-badge git-${f.status}`}>{f.status[0].toUpperCase()}</span>
                <span class="tree-name">{f.path}</span>
              </div>
            )}
          </For>
        </Show>
      </Show>
    </Show>
  );
}

// Optional review mode for DiffView: hovering a hunk line shows a "+" that
// opens an inline comment editor under it; `comments()` marks already
// commented lines.
export interface DiffReviewProps {
  comments: () => ReviewComment[];
  onAdd: (comment: { line: number; side: ReviewSide; snippet: string; body: string }) => void;
}

// Where a comment on a rendered diff line anchors: added lines use the
// post-change numbering, removed lines the pre-change numbering, context
// lines the file itself. Hunk/meta lines aren't commentable.
export function diffAnchor(l: AnnotatedDiffLine): { line: number; side: ReviewSide } | null {
  if (l.kind === 'add' && l.newLine != null) return { line: l.newLine, side: 'add' };
  if (l.kind === 'del' && l.oldLine != null) return { line: l.oldLine, side: 'del' };
  if (l.kind === 'ctx' && l.newLine != null) return { line: l.newLine, side: 'file' };
  return null;
}

export function DiffView(props: { text: string; path: string | null; review?: DiffReviewProps }) {
  const lines = createMemo(() => annotateDiffLines(props.text));
  const [editing, setEditing] = createSignal<number | null>(null);
  const [draft, setDraft] = createSignal('');

  // A new file (or reloaded diff) invalidates the open editor's line index.
  createEffect(
    on(
      () => [props.path, props.text],
      () => {
        setEditing(null);
        setDraft('');
      },
      { defer: true },
    ),
  );

  const hasComment = (l: AnnotatedDiffLine): boolean => {
    if (!props.review) return false;
    const anchor = diffAnchor(l);
    if (!anchor) return false;
    return props.review.comments().some((c) => c.side === anchor.side && c.line === anchor.line);
  };

  const save = (l: AnnotatedDiffLine) => {
    const anchor = diffAnchor(l);
    const body = draft().trim();
    if (!anchor || !body || !props.review) return;
    // Strip the leading +/-/space diff marker — the snippet is the code line.
    props.review.onAdd({ ...anchor, snippet: l.text.slice(1), body });
    setEditing(null);
    setDraft('');
  };

  return (
    <Show when={props.path} fallback={<div class="files-empty">Select a changed file.</div>}>
      <pre class="diff-view" classList={{ 'is-reviewing': !!props.review }}>
        <For each={lines()}>
          {(l, i) => (
            <>
              <div class={`diff-line ${l.kind}`} classList={{ 'has-comment': hasComment(l) }}>
                {l.text || ' '}
                <Show when={props.review && diffAnchor(l)}>
                  <button
                    type="button"
                    class="diff-comment-btn"
                    title="Comment on this line"
                    onClick={() => {
                      setEditing(i());
                      setDraft('');
                    }}
                  >
                    <Plus size={12} strokeWidth={2} />
                  </button>
                </Show>
              </div>
              <Show when={editing() === i()}>
                <div class="diff-comment-editor">
                  <textarea
                    class="task-textarea"
                    rows={3}
                    placeholder={`Comment on line ${diffAnchor(l)?.line}…`}
                    value={draft()}
                    onInput={(e) => setDraft(e.currentTarget.value)}
                    onKeyDown={(e) => e.key === 'Escape' && setEditing(null)}
                    ref={(el) => setTimeout(() => el.focus())}
                  />
                  <div class="review-editor-actions">
                    <Button size="sm" variant="ghost" onClick={() => setEditing(null)}>
                      Cancel
                    </Button>
                    <Button
                      size="sm"
                      variant="primary"
                      disabled={!draft().trim()}
                      onClick={() => save(l)}
                    >
                      Add comment
                    </Button>
                  </div>
                </div>
              </Show>
            </>
          )}
        </For>
      </pre>
    </Show>
  );
}

/* -------------------------------- utils --------------------------------- */

export function joinPath(dir: string, name: string): string {
  return dir.endsWith('/') ? `${dir}${name}` : `${dir}/${name}`;
}
export function basename(p: string): string {
  const trimmed = p.replace(/\/+$/, '');
  return trimmed.slice(trimmed.lastIndexOf('/') + 1) || p;
}
