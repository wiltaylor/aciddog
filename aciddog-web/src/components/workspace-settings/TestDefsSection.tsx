import { createEffect, createSignal, For, on, onMount, Show } from 'solid-js';
import { FlaskConical, Plus, Trash2 } from 'lucide-solid';

import { Badge, Button, Input } from '@forge/ui';
import { deleteTestDef, envCall, saveTestDef } from '../../api/client';
import type { RepoDef, TestDef } from '../../api/types';
import type { Notify } from '../taskman/notify';

interface TestEditor {
  prevName: string | null;
  name: string;
  command: string;
  timeout: string;
  repo: string;
  dir: string;
  // One KEY=VALUE per line.
  env: string;
  template: string;
  ttl: string;
}

const emptyEditor = (): TestEditor => ({
  prevName: null,
  name: '',
  command: '',
  timeout: '3600',
  repo: '',
  dir: '',
  env: '',
  template: '',
  ttl: '',
});

// Long-running test suites (workspace.wcl `test` blocks), run from the Tests
// section. Defs ride on the state snapshot; save/delete responses carry the
// updated list so this section stays current without a refetch.
export default function TestDefsSection(props: {
  workspaceId: string;
  repos: RepoDef[];
  tests: TestDef[];
  notify: Notify;
}) {
  const [tests, setTests] = createSignal<TestDef[]>(props.tests);
  const [editor, setEditor] = createSignal<TestEditor | null>(null);
  const [saving, setSaving] = createSignal(false);
  // Env templates for the picker; null = env daemon unreachable (free text).
  const [templates, setTemplates] = createSignal<string[] | null>([]);

  createEffect(
    on(
      () => props.workspaceId,
      () => setEditor(null),
    ),
  );
  createEffect(() => setTests(props.tests));

  onMount(() => {
    void envCall<{ templates: { name: string }[] }>('template.list')
      .then((r) => setTemplates((r.templates ?? []).map((t) => t.name)))
      .catch(() => setTemplates(null));
  });

  const openEditor = (def?: TestDef) =>
    setEditor(
      def
        ? {
            prevName: def.name,
            name: def.name,
            command: def.command,
            timeout: String(def.timeout_secs ?? 3600),
            repo: def.repo ?? '',
            dir: def.dir ?? '',
            env: (def.env ?? []).join('\n'),
            template: def.environment?.template ?? '',
            ttl: def.environment?.ttl_minutes != null ? String(def.environment.ttl_minutes) : '',
          }
        : emptyEditor(),
    );

  const save = async () => {
    const value = editor();
    if (!value) return;
    const timeout = Number.parseInt(value.timeout, 10);
    if (!Number.isFinite(timeout) || timeout < 1 || timeout > 86_400) {
      props.notify('danger', 'Timeout must be between 1 and 86400 seconds');
      return;
    }
    const env = value.env
      .split('\n')
      .map((line) => line.trim())
      .filter((line) => line.length > 0);
    if (env.some((pair) => !/^[A-Za-z_][A-Za-z0-9_]*=/.test(pair))) {
      props.notify('danger', 'Env entries must be KEY=VALUE, one per line');
      return;
    }
    const ttl = value.ttl.trim() ? Number.parseInt(value.ttl, 10) : null;
    if (ttl != null && (!Number.isFinite(ttl) || ttl < 1)) {
      props.notify('danger', 'Environment TTL must be a positive number of minutes');
      return;
    }
    setSaving(true);
    try {
      const next = await saveTestDef(
        props.workspaceId,
        {
          name: value.name.trim(),
          command: value.command,
          timeout_secs: timeout,
          repo: value.repo || null,
          dir: value.dir.trim() || null,
          env,
          environment: value.template.trim()
            ? { template: value.template.trim(), ...(ttl != null ? { ttl_minutes: ttl } : {}) }
            : null,
        },
        value.prevName ?? undefined,
      );
      setTests(next);
      setEditor(null);
      props.notify('success', value.prevName ? 'Test saved' : 'Test created');
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setSaving(false);
    }
  };

  const remove = async (def: TestDef) => {
    if (!window.confirm(`Delete test "${def.name}"? Its run history is kept.`)) return;
    try {
      setTests(await deleteTestDef(props.workspaceId, def.name));
      props.notify('success', `Deleted ${def.name}`);
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };

  return (
    <div class="ws-settings-section test-def-section">
      <div class="ws-settings-section-head">
        <div>
          <h2>Tests</h2>
          <span class="eyebrow">long-running suites</span>
        </div>
        <Button size="sm" variant="secondary" onClick={() => openEditor()}>
          <Plus size={13} /> New test
        </Button>
      </div>
      <p class="ws-settings-hint">
        On-demand suites (think e2e UI runs) started from the Tests section, not tied to a task. The
        command runs through <code>/bin/sh</code> in the repo&apos;s main checkout — usually a
        justfile recipe like <code>just e2e</code>. Picking an environment template runs it inside a
        fresh ephemeral environment instead (the repo URL arrives as{' '}
        <code>ACIDDOG_TEST_REPO_URL</code> for the command to clone; the environment is destroyed
        after the run).
      </p>
      <div class="script-def-list">
        <For each={tests()}>
          {(def) => (
            <div class="script-def-row">
              <span class="script-def-mark" aria-hidden="true">
                <FlaskConical size={15} strokeWidth={1.5} />
              </span>
              <span class="script-def-identity">
                <strong>{def.name}</strong>
                <code title={def.command}>{def.command}</code>
              </span>
              <Badge tone="neutral">{def.timeout_secs ?? 3600}s</Badge>
              <Show when={def.repo}>
                <Badge tone="neutral">{def.repo}</Badge>
              </Show>
              <Show when={def.environment}>
                <Badge tone="info">{def.environment!.template}</Badge>
              </Show>
              <span class="ws-settings-def-actions">
                <Button size="sm" variant="ghost" onClick={() => openEditor(def)}>
                  Edit
                </Button>
                <Button size="sm" variant="ghost" onClick={() => void remove(def)}>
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
                placeholder="e2e-ui"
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
                placeholder="3600"
                value={value().timeout}
                disabled={saving()}
                onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                  setEditor({ ...value(), timeout: event.currentTarget.value })
                }
              />
            </div>
            <div class="script-def-editor-grid">
              <label class="agent-def-field">
                <span>Repository</span>
                <select
                  class="agent-def-select"
                  value={value().repo}
                  disabled={saving()}
                  onInput={(event) => setEditor({ ...value(), repo: event.currentTarget.value })}
                >
                  <option value="">workspace root</option>
                  <For each={props.repos}>{(r) => <option value={r.name}>{r.name}</option>}</For>
                </select>
              </label>
              <Input
                label="Working dir (optional, relative)"
                placeholder="web"
                value={value().dir}
                disabled={saving()}
                onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                  setEditor({ ...value(), dir: event.currentTarget.value })
                }
              />
            </div>
            <label class="agent-def-field">
              <span>Command</span>
              <textarea
                class="agent-def-prompt script-command-input"
                rows={4}
                maxlength={4096}
                spellcheck={false}
                placeholder="just e2e"
                value={value().command}
                disabled={saving()}
                onInput={(event) => setEditor({ ...value(), command: event.currentTarget.value })}
              />
            </label>
            <label class="agent-def-field">
              <span>Environment variables (KEY=VALUE, one per line)</span>
              <textarea
                class="agent-def-prompt script-command-input"
                rows={3}
                spellcheck={false}
                placeholder={'HEADLESS=1\nBASE_URL=http://localhost:3000'}
                value={value().env}
                disabled={saving()}
                onInput={(event) => setEditor({ ...value(), env: event.currentTarget.value })}
              />
            </label>
            <div class="script-def-editor-grid">
              <Show
                when={templates() !== null}
                fallback={
                  <Input
                    label="Environment template (optional; env daemon offline)"
                    placeholder="e2e-runner"
                    value={value().template}
                    disabled={saving()}
                    onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                      setEditor({ ...value(), template: event.currentTarget.value })
                    }
                  />
                }
              >
                <label class="agent-def-field">
                  <span>Ephemeral environment</span>
                  <select
                    class="agent-def-select"
                    value={value().template}
                    disabled={saving()}
                    onInput={(event) =>
                      setEditor({ ...value(), template: event.currentTarget.value })
                    }
                  >
                    <option value="">run on host</option>
                    <For each={templates() ?? []}>{(t) => <option value={t}>{t}</option>}</For>
                  </select>
                </label>
              </Show>
              <Show when={value().template.trim()}>
                <Input
                  label="Environment TTL (minutes, optional)"
                  type="number"
                  min="1"
                  placeholder="auto"
                  value={value().ttl}
                  disabled={saving()}
                  onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                    setEditor({ ...value(), ttl: event.currentTarget.value })
                  }
                />
              </Show>
            </div>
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
                {value().prevName ? 'Save test' : 'Create test'}
              </Button>
            </div>
          </form>
        )}
      </Show>
    </div>
  );
}
