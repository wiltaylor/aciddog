import { createEffect, createSignal, onCleanup, onMount, Show } from 'solid-js';
import { Save } from 'lucide-solid';
import { EditorView, basicSetup } from 'codemirror';
import { Compartment } from '@codemirror/state';
import { LanguageDescription } from '@codemirror/language';
import { languages } from '@codemirror/language-data';

import { Button, Toast } from '../forge/ui';
import { forgeTheme } from './codemirror-theme';
import { fsList, fsRead, fsWrite } from '../api/client';
import { fallbackLanguageName } from './filetypes';
import { TreeDir, basename, joinPath } from './FileBrowser';

// Settings: an editable file browser rooted at one agent's config folder.
// Same layout classes as the Files tab (tree drawer works on mobile), plus a
// save bar and an editable CodeMirror.
export default function ConfigEditor(props: {
  dir: string;
  // Offered when the config folder doesn't exist yet, e.g. "settings.json".
  starterFile: string;
  starterContent: string;
}) {
  const [selected, setSelected] = createSignal<string | null>(null);
  const [doc, setDoc] = createSignal<string | null>(null);
  const [error, setError] = createSignal<string | null>(null);
  const [dirty, setDirty] = createSignal(false);
  const [saving, setSaving] = createSignal(false);
  const [toast, setToast] = createSignal<{ tone: 'success' | 'danger'; text: string } | null>(null);
  const [dirMissing, setDirMissing] = createSignal(false);
  // Bumped to remount the tree (it caches loaded children).
  const [treeKey, setTreeKey] = createSignal(0);

  let getValue: (() => string) | undefined;
  let toastTimer: number | undefined;

  const showToast = (tone: 'success' | 'danger', text: string) => {
    setToast({ tone, text });
    if (toastTimer != null) clearTimeout(toastTimer);
    toastTimer = window.setTimeout(() => setToast(null), 2500);
  };
  onCleanup(() => toastTimer != null && clearTimeout(toastTimer));

  onMount(() => {
    // Probe the root: agents that never ran have no config dir yet.
    fsList(props.dir).catch(() => setDirMissing(true));
  });

  const openFile = async (path: string) => {
    if (dirty() && !window.confirm('Discard unsaved changes?')) return;
    setSelected(path);
    setDirty(false);
    try {
      const f = await fsRead(path);
      if (f.binary) {
        setDoc(null);
        setError('Binary file — not editable.');
      } else {
        setDoc(f.content ?? '');
        setError(null);
      }
    } catch (e) {
      setDoc(null);
      setError(e instanceof Error ? e.message : String(e));
    }
  };

  const save = async () => {
    const path = selected();
    if (!path || !getValue) return;
    setSaving(true);
    try {
      await fsWrite(path, getValue());
      setDirty(false);
      showToast('success', 'Saved');
    } catch (e) {
      showToast('danger', e instanceof Error ? e.message : 'Save failed');
    } finally {
      setSaving(false);
    }
  };

  const createStarter = async () => {
    const path = joinPath(props.dir, props.starterFile);
    try {
      await fsWrite(path, props.starterContent);
      setDirMissing(false);
      setTreeKey((k) => k + 1);
      await openFile(path);
    } catch (e) {
      showToast('danger', e instanceof Error ? e.message : 'Create failed');
    }
  };

  return (
    <div class="files-view cfg-editor">
      <div class="files-bar">
        <span class="files-root col-mono" title={props.dir}>
          {props.dir}
        </span>
        <Show when={selected()}>
          <span class="cfg-file col-mono" classList={{ 'is-dirty': dirty() }}>
            {basename(selected()!)}
            {dirty() ? ' •' : ''}
          </span>
          <Button
            size="sm"
            variant="primary"
            icon={Save}
            disabled={!dirty() || saving()}
            onClick={() => void save()}
          >
            {saving() ? 'Saving…' : 'Save'}
          </Button>
        </Show>
      </div>

      <div class="files-body">
        <div class="files-side is-open">
          <Show
            when={!dirMissing()}
            fallback={
              <div class="files-empty">
                <p>
                  <span class="col-mono">{props.dir}</span> doesn't exist yet — the agent creates it
                  on first run.
                </p>
                <Button size="sm" onClick={() => void createStarter()}>
                  Create {props.starterFile}
                </Button>
              </div>
            }
          >
            <Show when={treeKey() + 1} keyed>
              {(_k) => (
                <TreeDir
                  path={props.dir}
                  name={basename(props.dir)}
                  depth={0}
                  defaultOpen
                  onSelect={(p) => void openFile(p)}
                  selected={selected}
                />
              )}
            </Show>
          </Show>
        </div>

        <div class="files-main">
          <Show
            when={!error()}
            fallback={<div class="files-empty">Could not open file: {error()}</div>}
          >
            <Show
              when={doc() !== null}
              fallback={<div class="files-empty">Select a file to edit.</div>}
            >
              <EditableCode
                content={doc()!}
                filename={selected() ?? ''}
                onDirty={() => setDirty(true)}
                api={(get) => (getValue = get)}
              />
            </Show>
          </Show>
        </div>
      </div>

      <Show when={toast()}>
        <div class="cfg-toast">
          <Toast tone={toast()!.tone}>{toast()!.text}</Toast>
        </div>
      </Show>
    </div>
  );
}

/* --------------------------- editable code view -------------------------- */

function EditableCode(props: {
  content: string;
  filename: string;
  onDirty: () => void;
  api: (get: () => string) => void;
}) {
  let host: HTMLDivElement | undefined;
  let view: EditorView | undefined;
  const lang = new Compartment();
  // Doc swaps (file switches) must not count as user edits.
  let swapping = false;

  onMount(() => {
    if (!host) return;
    view = new EditorView({
      parent: host,
      doc: props.content,
      extensions: [
        basicSetup,
        ...forgeTheme,
        EditorView.lineWrapping,
        EditorView.updateListener.of((u) => {
          if (u.docChanged && !swapping) props.onDirty();
        }),
        lang.of([]),
      ],
    });
    props.api(() => view?.state.doc.toString() ?? '');
  });
  onCleanup(() => view?.destroy());

  createEffect(() => {
    const content = props.content;
    if (!view || view.state.doc.toString() === content) return;
    swapping = true;
    view.dispatch({ changes: { from: 0, to: view.state.doc.length, insert: content } });
    swapping = false;
  });

  createEffect(() => {
    const name = props.filename;
    if (!view) return;
    const fallback = fallbackLanguageName(name);
    const desc =
      LanguageDescription.matchFilename(languages, name) ??
      (fallback ? LanguageDescription.matchLanguageName(languages, fallback) : null);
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
