import { createSignal, For, Show } from 'solid-js';
import { FileCode2, Plus, Trash2 } from 'lucide-solid';

import { Badge, Button, Input } from '@forge/ui';
import { deleteScriptDef, saveScriptDef, workspaceAgents } from '../../api/client';
import type { ScriptDef } from '../../api/types';
import { createValueEffect } from '../../state/props';
import type { Notify } from '../taskman/notify';

interface ScriptEditor {
  prevName: string | null;
  name: string;
  command: string;
  timeout: string;
  mailbox: boolean;
}

export default function ScriptDefsSection(props: { workspaceId: string; notify: Notify }) {
  const [scripts, setScripts] = createSignal<ScriptDef[]>([]);
  const [editor, setEditor] = createSignal<ScriptEditor | null>(null);
  const [saving, setSaving] = createSignal(false);

  // Guarded on the id's value: background /api/state refreshes must not close
  // an open editor (see state/props.ts).
  createValueEffect(
    () => props.workspaceId,
    (workspaceId) => {
      setEditor(null);
      void workspaceAgents(workspaceId)
        .then((response) => setScripts(response.scripts ?? []))
        .catch((e) => {
          setScripts([]);
          props.notify(
            'danger',
            `Failed to load scripts: ${e instanceof Error ? e.message : String(e)}`,
          );
        });
    },
  );

  const openEditor = (script?: ScriptDef) =>
    setEditor(
      script
        ? {
            prevName: script.name,
            name: script.name,
            command: script.command,
            timeout: String(script.timeout_secs ?? 600),
            mailbox: script.mailbox ?? false,
          }
        : { prevName: null, name: '', command: '', timeout: '600', mailbox: false },
    );

  const save = async () => {
    const value = editor();
    if (!value) return;
    const timeout = Number.parseInt(value.timeout, 10);
    if (!Number.isFinite(timeout) || timeout < 1 || timeout > 86_400) {
      props.notify('danger', 'Timeout must be between 1 and 86400 seconds');
      return;
    }
    setSaving(true);
    try {
      const next = await saveScriptDef(
        props.workspaceId,
        {
          name: value.name.trim(),
          command: value.command,
          timeout_secs: timeout,
          mailbox: value.mailbox,
        },
        value.prevName ?? undefined,
      );
      setScripts(next);
      setEditor(null);
      props.notify('success', value.prevName ? 'Script saved' : 'Script created');
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setSaving(false);
    }
  };

  const remove = async (script: ScriptDef) => {
    if (
      !window.confirm(
        `Delete script "${script.name}"? Columns still referencing it will block entering cards.`,
      )
    )
      return;
    try {
      setScripts(await deleteScriptDef(props.workspaceId, script.name));
      props.notify('success', `Deleted ${script.name}`);
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };

  return (
    <div class="ws-settings-section script-def-section">
      <div class="ws-settings-section-head">
        <div>
          <h2>Column scripts</h2>
          <span class="eyebrow">deterministic gates</span>
        </div>
        <Button size="sm" variant="secondary" onClick={() => openEditor()}>
          <Plus size={13} /> New script
        </Button>
      </div>
      <p class="ws-settings-hint">
        Scripts run through <code>/bin/sh</code> in the ticket worktree with{' '}
        <code>ACIDDOG_TASK_TASK</code> set. A successful script must move the card with{' '}
        <code>aciddog-task</code> or block it; otherwise the bridge blocks it and records the
        output. Unblocking does not rerun a gate—move the card out and back in.
      </p>
      <div class="script-def-list">
        <For each={scripts()}>
          {(script) => (
            <div class="script-def-row">
              <span class="script-def-mark" aria-hidden="true">
                <FileCode2 size={15} strokeWidth={1.5} />
              </span>
              <span class="script-def-identity">
                <strong>{script.name}</strong>
                <code title={script.command}>{script.command}</code>
              </span>
              <Badge tone="neutral">{script.timeout_secs ?? 600}s</Badge>
              <Show when={script.mailbox}>
                <Badge tone="info">mailbox</Badge>
              </Show>
              <span class="ws-settings-def-actions">
                <Button size="sm" variant="ghost" onClick={() => openEditor(script)}>
                  Edit
                </Button>
                <Button size="sm" variant="ghost" onClick={() => void remove(script)}>
                  <Trash2 size={13} />
                </Button>
              </span>
            </div>
          )}
        </For>
      </div>
      <Show when={editor()}>
        {(value) => (
          <form
            class="agent-def-editor script-def-editor"
            onSubmit={(event) => {
              event.preventDefault();
              void save();
            }}
          >
            <div class="script-def-editor-grid">
              <Input
                label="Name"
                placeholder="lint"
                value={value().name}
                disabled={saving()}
                onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                  setEditor({ ...value(), name: event.currentTarget.value })
                }
              />
              <Input
                label="Timeout (seconds)"
                type="number"
                min="1"
                max="86400"
                placeholder="600"
                value={value().timeout}
                disabled={saving()}
                onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                  setEditor({ ...value(), timeout: event.currentTarget.value })
                }
              />
            </div>
            <label class="agent-def-field">
              <span>Command</span>
              <textarea
                class="agent-def-prompt script-command-input"
                rows={5}
                maxlength={4096}
                spellcheck={false}
                placeholder={
                  'cargo clippy && aciddog-task task move $ACIDDOG_TASK_TASK <next-column>'
                }
                value={value().command}
                disabled={saving()}
                onInput={(event) => setEditor({ ...value(), command: event.currentTarget.value })}
              />
            </label>
            <label class="pinned-agent-control">
              <input
                type="checkbox"
                checked={value().mailbox}
                disabled={saving()}
                onChange={(event) =>
                  setEditor({ ...value(), mailbox: event.currentTarget.checked })
                }
              />
              <span class="pinned-agent-switch" aria-hidden="true" />
              <span>
                <strong>Give this script a mailbox</strong>
                <small>
                  Mail addressed to it runs the command once per message (in the workspace root,
                  with <code>ACIDDOG_MAIL_FROM</code>/<code>BODY</code>/<code>ID</code> set); exit 0
                  marks the message read.
                </small>
              </span>
            </label>
            <div class="agent-def-editor-actions">
              <Button
                size="sm"
                variant="ghost"
                type="button"
                disabled={saving()}
                onClick={() => setEditor(null)}
              >
                Cancel
              </Button>
              <Button
                size="sm"
                variant="primary"
                type="submit"
                disabled={saving() || !value().name.trim() || !value().command.trim()}
              >
                {value().prevName ? 'Save script' : 'Create script'}
              </Button>
            </div>
          </form>
        )}
      </Show>
    </div>
  );
}
