import { For, Show } from 'solid-js';
import {
  File,
  FileCode2,
  FilePlus2,
  Folder,
  FolderPlus,
  Braces,
  Plus,
  Save,
  Trash2,
  X,
} from 'lucide-solid';

import { Button } from '@forge/ui';
import { CodeEdit } from '../../FileBrowser';
import { PKG_HOOK_EVENTS } from '../../../api/types';
import type { PkgDraftItemContent, PkgSkillEntry } from '../../../api/types';
import type { ItemSelection } from './types';

// The workshop's editing surface for one selected item: settings callout,
// hook event picker, the code editor and — for skills — the file tree.
export default function ItemEditor(props: {
  item: () => ItemSelection;
  itemFile: () => PkgDraftItemContent | null;
  itemDirty: () => boolean;
  saving: () => boolean;
  skillEntries: () => PkgSkillEntry[];
  skillFilePath: () => string;
  skillNewKind: () => 'file' | 'folder' | null;
  skillNewPath: () => string;
  skillMutating: () => boolean;
  onSetSkillNewKind: (kind: 'file' | 'folder' | null) => void;
  onSetSkillNewPath: (path: string) => void;
  onHookEventChange: (event: string) => void;
  onEditorChange: (text: string) => void;
  onDiscardChanges: () => void;
  onSave: () => void;
  onDelete: () => void;
  onOpenSkillFile: (path: string) => void;
  onCreateSkillEntry: () => void;
  onDeleteSkillEntry: (entry: PkgSkillEntry) => void;
}) {
  return (
    <div class="pkg-item-editor">
      <div class="pkg-item-editor-head">
        <div>
          <span class="pkg-workshop-kicker">
            {props.item().kind === 'settings'
              ? 'HARNESS SETTINGS · WCL VALUES'
              : props.item().kind === 'skill'
                ? 'SKILL WORKSPACE'
                : `${props.item().kind.toUpperCase()} FILE`}
          </span>
          <h2>{props.item().label}</h2>
          <p>
            {props.item().kind === 'settings'
              ? `Merged into ${props.item().name}'s ${props.item().scope} settings when this package is installed.`
              : props.item().kind === 'skill'
                ? 'Everything in this directory is installed with the skill. SKILL.md remains its entry point.'
                : 'This is the exact file that will be installed into the harness.'}
          </p>
        </div>
        <div class="pkg-editor-save-actions">
          <Button size="sm" variant="ghost" icon={Trash2} onClick={() => props.onDelete()}>
            Delete
          </Button>
          <Button
            size="sm"
            icon={Save}
            disabled={!props.itemDirty() || props.saving()}
            onClick={() => props.onSave()}
          >
            {props.saving() ? 'Saving…' : 'Save'}
          </Button>
        </div>
      </div>
      <Show when={props.item().kind === 'settings'}>
        <div class="pkg-settings-callout">
          <Braces size={16} />
          <span>
            Enter only the contents of <code>values {'{ … }'}</code>. Aciddog owns the surrounding
            package WCL.
          </span>
        </div>
      </Show>
      <Show when={props.item().kind === 'hook' && props.itemFile()}>
        <div class="pkg-hook-controls">
          <label>
            Run on event
            <select
              value={props.itemFile()?.event ?? 'stop'}
              onInput={(e) => props.onHookEventChange(e.currentTarget.value)}
            >
              <For each={[...PKG_HOOK_EVENTS]}>
                {(event) => <option value={event}>{event}</option>}
              </For>
            </select>
          </label>
        </div>
      </Show>
      <Show
        when={props.item().kind === 'skill'}
        fallback={
          <Show
            when={props.itemFile()}
            keyed
            fallback={<div class="pkg-workshop-empty">Loading editor…</div>}
          >
            {(file) => (
              <div class="pkg-code-shell">
                <div class="pkg-code-bar">
                  <FileCode2 size={14} />
                  <span>{file.filename}</span>
                  <Show when={props.itemDirty()}>
                    <i>modified</i>
                  </Show>
                  <button
                    title="Discard editor changes"
                    disabled={!props.itemDirty()}
                    onClick={() => props.onDiscardChanges()}
                  >
                    <X size={14} />
                  </button>
                </div>
                <CodeEdit
                  content={file.content}
                  filename={file.filename}
                  onChange={(text) => props.onEditorChange(text)}
                  onSave={() => props.onSave()}
                />
              </div>
            )}
          </Show>
        }
      >
        <div class="pkg-skill-editor-grid">
          <aside class="pkg-skill-files">
            <div class="pkg-skill-files-head">
              <span>Skill files</span>
              <div>
                <button
                  title="New file"
                  onClick={() => {
                    props.onSetSkillNewKind('file');
                    props.onSetSkillNewPath('');
                  }}
                >
                  <FilePlus2 size={14} />
                </button>
                <button
                  title="New folder"
                  onClick={() => {
                    props.onSetSkillNewKind('folder');
                    props.onSetSkillNewPath('');
                  }}
                >
                  <FolderPlus size={14} />
                </button>
              </div>
            </div>
            <Show when={props.skillNewKind()}>
              {(kind) => (
                <div class="pkg-skill-create-row">
                  <Show when={kind() === 'folder'} fallback={<File size={14} />}>
                    <Folder size={14} />
                  </Show>
                  <input
                    autofocus
                    placeholder={kind() === 'folder' ? 'references' : 'references/guide.md'}
                    value={props.skillNewPath()}
                    onInput={(event) => props.onSetSkillNewPath(event.currentTarget.value)}
                    onKeyDown={(event) => {
                      if (event.key === 'Enter') props.onCreateSkillEntry();
                      if (event.key === 'Escape') props.onSetSkillNewKind(null);
                    }}
                  />
                  <button
                    title={`Create ${kind()}`}
                    disabled={!props.skillNewPath().trim() || props.skillMutating()}
                    onClick={() => props.onCreateSkillEntry()}
                  >
                    <Plus size={14} />
                  </button>
                  <button title="Cancel" onClick={() => props.onSetSkillNewKind(null)}>
                    <X size={14} />
                  </button>
                </div>
              )}
            </Show>
            <div class="pkg-skill-tree">
              <For each={props.skillEntries()}>
                {(entry) => {
                  const depth = () => entry.path.split('/').length - 1;
                  const name = () => entry.path.split('/').pop() ?? entry.path;
                  return (
                    <div
                      class="pkg-skill-tree-row"
                      classList={{
                        'is-active': entry.kind === 'file' && entry.path === props.skillFilePath(),
                      }}
                      style={{ 'padding-left': `${8 + depth() * 13}px` }}
                    >
                      <button
                        class="pkg-skill-tree-open"
                        disabled={entry.kind === 'folder'}
                        onClick={() => props.onOpenSkillFile(entry.path)}
                      >
                        <Show when={entry.kind === 'folder'} fallback={<File size={13} />}>
                          <Folder size={13} />
                        </Show>
                        <span title={entry.path}>{name()}</span>
                      </button>
                      <Show when={entry.path !== 'SKILL.md'}>
                        <button
                          class="pkg-skill-tree-delete"
                          title={`Delete ${entry.path}`}
                          disabled={props.skillMutating()}
                          onClick={() => props.onDeleteSkillEntry(entry)}
                        >
                          <Trash2 size={12} />
                        </button>
                      </Show>
                    </div>
                  );
                }}
              </For>
            </div>
          </aside>
          <Show
            when={props.itemFile()}
            keyed
            fallback={<div class="pkg-workshop-empty">Loading file…</div>}
          >
            {(file) => (
              <div class="pkg-code-shell pkg-skill-code-shell">
                <div class="pkg-code-bar">
                  <FileCode2 size={14} />
                  <span>{props.skillFilePath()}</span>
                  <Show when={props.itemDirty()}>
                    <i>modified</i>
                  </Show>
                  <button
                    title="Discard editor changes"
                    disabled={!props.itemDirty()}
                    onClick={() => props.onDiscardChanges()}
                  >
                    <X size={14} />
                  </button>
                </div>
                <CodeEdit
                  content={file.content}
                  filename={props.skillFilePath()}
                  onChange={(text) => props.onEditorChange(text)}
                  onSave={() => props.onSave()}
                />
              </div>
            )}
          </Show>
        </div>
      </Show>
    </div>
  );
}
