import { createEffect, createSignal, For, on, onMount, Show } from 'solid-js';
import { Gauge, Plus, Trash2 } from 'lucide-solid';

import { Badge, Button, Input } from '@forge/ui';
import { deleteBenchmarkDef, envCall, saveBenchmarkDef } from '../../api/client';
import type { BenchCaseDef, BenchmarkDef, RepoDef } from '../../api/types';
import type { Notify } from '../taskman/notify';

type CaseMode = 'baseline' | 'model' | 'subscription';

interface CaseEditor {
  name: string;
  mode: CaseMode;
  // Model mode.
  target: string;
  model: string;
  runner: string;
  port: string;
  // One KEY=VALUE per line.
  options: string;
  // Subscription mode: "provider/name".
  subscription: string;
  // Per-case env overrides, one KEY=VALUE per line.
  env: string;
}

interface BenchEditor {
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
  cases: CaseEditor[];
}

const emptyCase = (): CaseEditor => ({
  name: '',
  mode: 'baseline',
  target: '',
  model: '',
  runner: '',
  port: '',
  options: '',
  subscription: '',
  env: '',
});

const emptyEditor = (): BenchEditor => ({
  prevName: null,
  name: '',
  command: '',
  timeout: '600',
  repo: '',
  dir: '',
  env: '',
  template: '',
  ttl: '',
  cases: [emptyCase()],
});

const caseToEditor = (c: BenchCaseDef): CaseEditor => ({
  name: c.name,
  mode: c.model ? 'model' : c.subscription ? 'subscription' : 'baseline',
  target: c.model?.target ?? '',
  model: c.model?.model ?? '',
  runner: c.model?.runner ?? '',
  port: c.model?.port != null ? String(c.model.port) : '',
  options: (c.model?.options ?? []).join('\n'),
  subscription: c.subscription ?? '',
  env: (c.env ?? []).join('\n'),
});

const envLines = (value: string): string[] =>
  value
    .split('\n')
    .map((line) => line.trim())
    .filter((line) => line.length > 0);

const validEnvLines = (pairs: string[]) =>
  pairs.every((pair) => /^[A-Za-z_][A-Za-z0-9_]*=/.test(pair));

// Model benchmarks (workspace.wcl `benchmark` blocks), run from the
// Benchmarks section. Each case optionally binds a local-model deployment or
// a subscription account; cases run sequentially per run.
export default function BenchmarkDefsSection(props: {
  workspaceId: string;
  repos: RepoDef[];
  benchmarks: BenchmarkDef[];
  notify: Notify;
}) {
  const [benchmarks, setBenchmarks] = createSignal<BenchmarkDef[]>(props.benchmarks);
  const [editor, setEditor] = createSignal<BenchEditor | null>(null);
  const [saving, setSaving] = createSignal(false);
  // Env templates for the picker; null = env daemon unreachable (free text).
  const [templates, setTemplates] = createSignal<string[] | null>([]);

  createEffect(
    on(
      () => props.workspaceId,
      () => setEditor(null),
    ),
  );
  createEffect(() => setBenchmarks(props.benchmarks));

  onMount(() => {
    void envCall<{ templates: { name: string }[] }>('template.list')
      .then((r) => setTemplates((r.templates ?? []).map((t) => t.name)))
      .catch(() => setTemplates(null));
  });

  const openEditor = (def?: BenchmarkDef) =>
    setEditor(
      def
        ? {
            prevName: def.name,
            name: def.name,
            command: def.command,
            timeout: String(def.timeout_secs ?? 600),
            repo: def.repo ?? '',
            dir: def.dir ?? '',
            env: (def.env ?? []).join('\n'),
            template: def.environment?.template ?? '',
            ttl: def.environment?.ttl_minutes != null ? String(def.environment.ttl_minutes) : '',
            cases: def.cases.map(caseToEditor),
          }
        : emptyEditor(),
    );

  const patchCase = (index: number, patch: Partial<CaseEditor>) => {
    const value = editor();
    if (!value) return;
    setEditor({
      ...value,
      cases: value.cases.map((c, i) => (i === index ? { ...c, ...patch } : c)),
    });
  };

  const save = async () => {
    const value = editor();
    if (!value) return;
    const timeout = Number.parseInt(value.timeout, 10);
    if (!Number.isFinite(timeout) || timeout < 1 || timeout > 86_400) {
      props.notify('danger', 'Timeout must be between 1 and 86400 seconds');
      return;
    }
    const env = envLines(value.env);
    if (!validEnvLines(env)) {
      props.notify('danger', 'Env entries must be KEY=VALUE, one per line');
      return;
    }
    const ttl = value.ttl.trim() ? Number.parseInt(value.ttl, 10) : null;
    if (ttl != null && (!Number.isFinite(ttl) || ttl < 1)) {
      props.notify('danger', 'Environment TTL must be a positive number of minutes');
      return;
    }
    if (value.cases.length === 0) {
      props.notify('danger', 'A benchmark needs at least one case');
      return;
    }
    const cases: BenchCaseDef[] = [];
    for (const c of value.cases) {
      const caseEnv = envLines(c.env);
      if (!validEnvLines(caseEnv)) {
        props.notify('danger', `Case "${c.name}": env entries must be KEY=VALUE, one per line`);
        return;
      }
      const out: BenchCaseDef = { name: c.name.trim(), env: caseEnv };
      if (c.mode === 'model') {
        const options = envLines(c.options);
        if (!validEnvLines(options)) {
          props.notify('danger', `Case "${c.name}": options must be KEY=VALUE, one per line`);
          return;
        }
        const port = c.port.trim() ? Number.parseInt(c.port, 10) : null;
        if (port != null && (!Number.isFinite(port) || port < 1 || port > 65_535)) {
          props.notify('danger', `Case "${c.name}": port must be 1-65535`);
          return;
        }
        if (!c.target.trim() || !c.model.trim() || !c.runner.trim()) {
          props.notify('danger', `Case "${c.name}": model cases need target, model and runner`);
          return;
        }
        out.model = {
          target: c.target.trim(),
          model: c.model.trim(),
          runner: c.runner.trim(),
          options,
          ...(port != null ? { port } : {}),
        };
      } else if (c.mode === 'subscription') {
        if (!c.subscription.trim()) {
          props.notify('danger', `Case "${c.name}": subscription cases need an account ref`);
          return;
        }
        out.subscription = c.subscription.trim();
      }
      cases.push(out);
    }
    setSaving(true);
    try {
      const next = await saveBenchmarkDef(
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
          cases,
        },
        value.prevName ?? undefined,
      );
      setBenchmarks(next);
      setEditor(null);
      props.notify('success', value.prevName ? 'Benchmark saved' : 'Benchmark created');
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setSaving(false);
    }
  };

  const remove = async (def: BenchmarkDef) => {
    if (!window.confirm(`Delete benchmark "${def.name}"? Its run history is kept.`)) return;
    try {
      setBenchmarks(await deleteBenchmarkDef(props.workspaceId, def.name));
      props.notify('success', `Deleted ${def.name}`);
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };

  return (
    <div class="ws-settings-section bench-def-section">
      <div class="ws-settings-section-head">
        <div>
          <h2>Benchmarks</h2>
          <span class="eyebrow">model comparisons</span>
        </div>
        <Button size="sm" variant="secondary" onClick={() => openEditor()}>
          <Plus size={13} /> New benchmark
        </Button>
      </div>
      <p class="ws-settings-hint">
        Benchmarks run their command once per case, sequentially, from the Benchmarks section. A
        case with a <em>model</em> deploys that configuration on the local-models daemon first
        (context arrives as <code>ACIDDOG_BENCH_MODEL*</code> env vars, the deployment is destroyed
        after); a case with a <em>subscription</em> passes the account ref through as{' '}
        <code>ACIDDOG_BENCH_SUBSCRIPTION</code>. Picking an environment template runs each case in a
        fresh ephemeral environment. The command reports metrics by printing{' '}
        <code>
          ACIDDOG_BENCH_RESULT {'{'}...json...{'}'}
        </code>{' '}
        lines.
      </p>
      <div class="script-def-list">
        <For each={benchmarks()}>
          {(def) => (
            <div class="script-def-row">
              <span class="script-def-mark" aria-hidden="true">
                <Gauge size={15} strokeWidth={1.5} />
              </span>
              <span class="script-def-identity">
                <strong>{def.name}</strong>
                <code title={def.command}>{def.command}</code>
              </span>
              <Badge tone="neutral">
                {def.cases.length} case{def.cases.length === 1 ? '' : 's'}
              </Badge>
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
                placeholder="local-vs-cloud"
                value={value().name}
                disabled={saving()}
                onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                  setEditor({ ...value(), name: event.currentTarget.value })
                }
              />
              <Input
                label="Per-case timeout (seconds)"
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
                placeholder="bench"
                value={value().dir}
                disabled={saving()}
                onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                  setEditor({ ...value(), dir: event.currentTarget.value })
                }
              />
            </div>
            <label class="agent-def-field">
              <span>Command (runs once per case)</span>
              <textarea
                class="agent-def-prompt script-command-input"
                rows={4}
                maxlength={4096}
                spellcheck={false}
                placeholder="python bench.py"
                value={value().command}
                disabled={saving()}
                onInput={(event) => setEditor({ ...value(), command: event.currentTarget.value })}
              />
            </label>
            <label class="agent-def-field">
              <span>Environment variables (KEY=VALUE, one per line; every case)</span>
              <textarea
                class="agent-def-prompt script-command-input"
                rows={2}
                spellcheck={false}
                placeholder={'DATASET=smoke'}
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
                    placeholder="bench-runner"
                    value={value().template}
                    disabled={saving()}
                    onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                      setEditor({ ...value(), template: event.currentTarget.value })
                    }
                  />
                }
              >
                <label class="agent-def-field">
                  <span>Ephemeral environment (per case)</span>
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

            <div class="bench-case-editors">
              <div class="bench-case-editors-head">
                <span>Cases (run in order)</span>
                <Button
                  size="sm"
                  variant="ghost"
                  type="button"
                  disabled={saving()}
                  onClick={() => setEditor({ ...value(), cases: [...value().cases, emptyCase()] })}
                >
                  <Plus size={12} /> Add case
                </Button>
              </div>
              <For each={value().cases}>
                {(c, index) => (
                  <div class="bench-case-editor">
                    <div class="script-def-editor-grid">
                      <Input
                        label={`Case ${index() + 1} name`}
                        placeholder="qwen-7b"
                        value={c.name}
                        disabled={saving()}
                        onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                          patchCase(index(), { name: event.currentTarget.value })
                        }
                      />
                      <label class="agent-def-field">
                        <span>Mode</span>
                        <select
                          class="agent-def-select"
                          value={c.mode}
                          disabled={saving()}
                          onInput={(event) =>
                            patchCase(index(), { mode: event.currentTarget.value as CaseMode })
                          }
                        >
                          <option value="baseline">baseline (no binding)</option>
                          <option value="model">local model</option>
                          <option value="subscription">subscription</option>
                        </select>
                      </label>
                    </div>
                    <Show when={c.mode === 'model'}>
                      <div class="script-def-editor-grid">
                        <Input
                          label="Target"
                          placeholder="dgx"
                          value={c.target}
                          disabled={saving()}
                          onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                            patchCase(index(), { target: event.currentTarget.value })
                          }
                        />
                        <Input
                          label="Model"
                          placeholder="qwen2.5-7b"
                          value={c.model}
                          disabled={saving()}
                          onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                            patchCase(index(), { model: event.currentTarget.value })
                          }
                        />
                      </div>
                      <div class="script-def-editor-grid">
                        <Input
                          label="Runner"
                          placeholder="vllm"
                          value={c.runner}
                          disabled={saving()}
                          onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                            patchCase(index(), { runner: event.currentTarget.value })
                          }
                        />
                        <Input
                          label="Port (optional)"
                          type="number"
                          min="1"
                          max="65535"
                          placeholder="auto"
                          value={c.port}
                          disabled={saving()}
                          onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                            patchCase(index(), { port: event.currentTarget.value })
                          }
                        />
                      </div>
                      <label class="agent-def-field">
                        <span>Runner options (KEY=VALUE, one per line)</span>
                        <textarea
                          class="agent-def-prompt script-command-input"
                          rows={2}
                          spellcheck={false}
                          placeholder={'CTX=8192'}
                          value={c.options}
                          disabled={saving()}
                          onInput={(event) =>
                            patchCase(index(), { options: event.currentTarget.value })
                          }
                        />
                      </label>
                    </Show>
                    <Show when={c.mode === 'subscription'}>
                      <Input
                        label="Subscription (provider/name)"
                        placeholder="claude/work"
                        value={c.subscription}
                        disabled={saving()}
                        onInput={(event: InputEvent & { currentTarget: HTMLInputElement }) =>
                          patchCase(index(), { subscription: event.currentTarget.value })
                        }
                      />
                    </Show>
                    <label class="agent-def-field">
                      <span>Case env overrides (KEY=VALUE, one per line)</span>
                      <textarea
                        class="agent-def-prompt script-command-input"
                        rows={2}
                        spellcheck={false}
                        placeholder={'MODE=local'}
                        value={c.env}
                        disabled={saving()}
                        onInput={(event) => patchCase(index(), { env: event.currentTarget.value })}
                      />
                    </label>
                    <div class="bench-case-editor-actions">
                      <Button
                        size="sm"
                        variant="ghost"
                        type="button"
                        disabled={saving() || value().cases.length <= 1}
                        onClick={() =>
                          setEditor({
                            ...value(),
                            cases: value().cases.filter((_, i) => i !== index()),
                          })
                        }
                      >
                        <Trash2 size={12} /> Remove case
                      </Button>
                    </div>
                  </div>
                )}
              </For>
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
                disabled={
                  saving() ||
                  !value().name.trim() ||
                  !value().command.trim() ||
                  value().cases.some((c) => !c.name.trim())
                }
              >
                {value().prevName ? 'Save benchmark' : 'Create benchmark'}
              </Button>
            </div>
          </form>
        )}
      </Show>
    </div>
  );
}
