import { createEffect, createSignal, For, on, onCleanup, onMount, Show } from 'solid-js';
import { ChevronRight, Folder, File as FileIcon, PanelLeft } from 'lucide-solid';
import { EditorView, basicSetup } from 'codemirror';
import { keymap } from '@codemirror/view';
import { indentWithTab } from '@codemirror/commands';
import { Compartment, EditorState } from '@codemirror/state';
import { LanguageDescription } from '@codemirror/language';
import { languages } from '@codemirror/language-data';

import { forgeTheme } from './codemirror-theme';
import { fsList, fsRead, gitDiff, gitStatus } from '../api/client';
import type { FsRead, GitStatus } from '../api/types';
import { deviconClass, fallbackLanguageName } from './filetypes';

// A Files tab: expandable tree + read-only code viewer, with an all-files mode
// and a git-diff mode. Starts in `dir` (the workspace's directory).
export default function FileBrowser(props: { dir: string }) {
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
    <div class="files-view">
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

export function CodeView(props: { content: string; filename: string }) {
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
        EditorView.editable.of(false),
        EditorState.readOnly.of(true),
        EditorView.lineWrapping,
        lang.of([]),
      ],
    });
  });
  onCleanup(() => view?.destroy());

  // Swap the document when a different file is selected.
  createEffect(() => {
    const content = props.content;
    if (view) view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: content } });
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

export function DiffView(props: { text: string; path: string | null }) {
  const lines = () => (props.text ? props.text.split('\n') : []);
  return (
    <Show when={props.path} fallback={<div class="files-empty">Select a changed file.</div>}>
      <pre class="diff-view">
        <For each={lines()}>{(l) => <div class={`diff-line ${diffClass(l)}`}>{l || ' '}</div>}</For>
      </pre>
    </Show>
  );
}

function diffClass(l: string): string {
  if (l.startsWith('@@')) return 'hunk';
  if (l.startsWith('+++') || l.startsWith('---')) return 'meta';
  if (l.startsWith('+')) return 'add';
  if (l.startsWith('-')) return 'del';
  if (
    l.startsWith('diff ') ||
    l.startsWith('index ') ||
    l.startsWith('new file') ||
    l.startsWith('deleted file') ||
    l.startsWith('rename ') ||
    l.startsWith('similarity ')
  ) {
    return 'meta';
  }
  return 'ctx';
}

/* -------------------------------- utils --------------------------------- */

export function joinPath(dir: string, name: string): string {
  return dir.endsWith('/') ? `${dir}${name}` : `${dir}/${name}`;
}
export function basename(p: string): string {
  const trimmed = p.replace(/\/+$/, '');
  return trimmed.slice(trimmed.lastIndexOf('/') + 1) || p;
}
