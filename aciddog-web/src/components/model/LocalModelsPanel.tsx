import { createSignal, For, onCleanup, onMount, Show } from 'solid-js';
import { Cpu, Play, RefreshCw, ScrollText, Trash2 } from 'lucide-solid';
import { Badge, Button } from '@forge/ui';

import { modelCall, remoteControlCall } from '../../api/client';
import type { RemoteMachine } from '../../api/types';
import type { Notify } from '../taskman/notify';

interface GpuInfo {
  index: number;
  name: string;
  vram_mb: number;
}
interface HardwareInfo {
  arch: 'x86_64' | 'aarch64';
  cpu_model?: string | null;
  cpus: number;
  ram_mb: number;
  gpus: GpuInfo[];
  unified_memory: boolean;
  disk_total_mb: number;
  disk_free_mb: number;
  probed_at: string;
}
interface ModelTarget {
  name: string;
  machine: string;
  model_dir: string;
  deploy_dir: string;
  // 'config' targets live in the daemon's WCL file; 'api' ones are managed here.
  source?: 'config' | 'api';
  hardware?: HardwareInfo | null;
  probing: boolean;
  probe_error?: string | null;
}
interface RunnerOption {
  name: string;
  flag?: string | null;
  env?: string | null;
  default?: string | null;
}
interface RunnerPreset {
  name: string;
  image: string;
  image_aarch64?: string | null;
  port: number;
  gpus: boolean;
  options: RunnerOption[];
}
interface ModelPreset {
  name: string;
  reference: string;
  file: string;
  context?: number | null;
  quant?: string | null;
  family?: string | null;
  installed_on: string[];
}
interface PullJob {
  id: string;
  reference: string;
  target: string;
  model: string;
  status: string;
  layers_total: number;
  layers_done: number;
  total_bytes: number;
  done_bytes: number;
  error?: string | null;
  resumable: boolean;
}
interface Deployment {
  id: string;
  name: string;
  target: string;
  model: string;
  runner: string;
  api_port: number;
  status: string;
  error?: string | null;
}
interface RegCred {
  name: string;
  kind: string;
  username?: string | null;
}
interface RegAssignment {
  host: string;
  credential: string;
}
interface ModelRegistry {
  name: string;
  host: string;
  insecure: boolean;
  created_at: string;
}

// The Settings nav splits the panel into per-topic pages under one
// "Local models" group; one component keeps the shared load/poll loop.
export type LocalModelsPage = 'targets' | 'deployments' | 'catalog' | 'registries';

const PAGE_HEADS: Record<LocalModelsPage, { title: string; hint: string }> = {
  targets: {
    title: 'Targets',
    hint: 'Machines that run models, with their probed hardware.',
  },
  deployments: {
    title: 'Deployments',
    hint: 'Docker-compose model runners exposing OpenAI-compatible APIs, and weight pulls in flight.',
  },
  catalog: {
    title: 'Models & runners',
    hint: 'The model and runner presets deployments are built from.',
  },
  registries: {
    title: 'Registries',
    hint: 'OCI registries runner images and model weights are stored in, and the credentials used to reach them.',
  },
};

const deployTone = (status: string): 'success' | 'warning' | 'danger' | 'neutral' => {
  if (status === 'running') return 'success';
  if (['pending', 'pulling', 'starting', 'stopping'].includes(status)) return 'warning';
  if (status === 'unhealthy' || status === 'error') return 'danger';
  return 'neutral';
};
const pullTone = (status: string): 'success' | 'warning' | 'danger' | 'neutral' => {
  if (status === 'ready') return 'success';
  if (status === 'error') return 'danger';
  if (status === 'canceled') return 'neutral';
  return 'warning';
};
const pullActive = (status: string) => !['ready', 'error', 'canceled'].includes(status);
const deployBusy = (status: string) =>
  ['pending', 'pulling', 'starting', 'stopping'].includes(status);

const gib = (mb: number) => `${(mb / 1024).toFixed(mb >= 10240 ? 0 : 1)} GiB`;
const fmtBytes = (bytes: number) => {
  if (bytes >= 1024 ** 3) return `${(bytes / 1024 ** 3).toFixed(2)} GiB`;
  if (bytes >= 1024 ** 2) return `${(bytes / 1024 ** 2).toFixed(1)} MiB`;
  return `${(bytes / 1024).toFixed(1)} KiB`;
};

export default function LocalModelsPanel(props: { notify: Notify; page: LocalModelsPage }) {
  const [available, setAvailable] = createSignal(true);
  const [targets, setTargets] = createSignal<ModelTarget[]>([]);
  const [runners, setRunners] = createSignal<RunnerPreset[]>([]);
  const [models, setModels] = createSignal<ModelPreset[]>([]);
  const [pulls, setPulls] = createSignal<PullJob[]>([]);
  const [deployments, setDeployments] = createSignal<Deployment[]>([]);
  const [creds, setCreds] = createSignal<RegCred[]>([]);
  const [assignments, setAssignments] = createSignal<RegAssignment[]>([]);
  const [registries, setRegistries] = createSignal<ModelRegistry[]>([]);
  const [deployOpen, setDeployOpen] = createSignal(false);
  const [logsFor, setLogsFor] = createSignal<Deployment | null>(null);
  const [logs, setLogs] = createSignal('');

  const refresh = async () => {
    try {
      const [t, r, m, p, d, c, reg] = await Promise.all([
        modelCall<{ targets: ModelTarget[] }>('target.list'),
        modelCall<{ runners: RunnerPreset[] }>('runner.list'),
        modelCall<{ models: ModelPreset[] }>('model.list'),
        modelCall<{ pulls: PullJob[] }>('pull.list'),
        modelCall<{ deployments: Deployment[] }>('deploy.list'),
        modelCall<{ credentials: RegCred[]; assignments: RegAssignment[] }>('regcred.list'),
        modelCall<{ registries: ModelRegistry[] }>('registry.list'),
      ]);
      setTargets(t.targets ?? []);
      setRunners(r.runners ?? []);
      setModels(m.models ?? []);
      setPulls(p.pulls ?? []);
      setDeployments(d.deployments ?? []);
      setCreds(c.credentials ?? []);
      setAssignments(c.assignments ?? []);
      setRegistries(reg.registries ?? []);
      setAvailable(true);
    } catch (error) {
      setAvailable(false);
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };

  // Poll while anything is in flight (probes, pulls, deploy transitions).
  const busy = () =>
    targets().some((t) => t.probing) ||
    pulls().some((p) => pullActive(p.status)) ||
    deployments().some((d) => deployBusy(d.status));
  onMount(() => void refresh());
  const timer = setInterval(() => {
    if (available() && busy()) void refresh();
  }, 3000);
  onCleanup(() => clearInterval(timer));

  const act = async (label: string, method: string, params: unknown) => {
    try {
      await modelCall(method, params);
      await refresh();
      if (label) props.notify('success', label);
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };

  const openLogs = async (deploy: Deployment) => {
    setLogsFor(deploy);
    setLogs('Loading…');
    try {
      const v = await modelCall<{ logs: string }>('deploy.logs', {
        deploy: deploy.id,
        tail: 200,
      });
      setLogs(v.logs || '(no output)');
    } catch (error) {
      setLogs(error instanceof Error ? error.message : String(error));
    }
  };

  const destroy = async (deploy: Deployment) => {
    if (!window.confirm(`Stop and remove deployment ${deploy.name}?`)) return;
    await act(`Stopping ${deploy.name}`, 'deploy.destroy', { deploy: deploy.id });
  };

  const removeTarget = async (target: ModelTarget) => {
    if (!window.confirm(`Remove target ${target.name}? Installed weights stay on the machine.`))
      return;
    await act(`Removed ${target.name}`, 'target.delete', { name: target.name });
  };

  return (
    <div class="remote-settings">
      <div class="ws-settings-section-head">
        <div>
          <h2>{PAGE_HEADS[props.page].title}</h2>
          <p class="ws-settings-hint">{PAGE_HEADS[props.page].hint}</p>
        </div>
        <div class="model-head-actions">
          <Button size="sm" variant="ghost" icon={RefreshCw} onClick={() => void refresh()}>
            Refresh
          </Button>
          <Show when={props.page === 'deployments'}>
            <Button
              size="sm"
              variant="primary"
              icon={Play}
              onClick={() => setDeployOpen(true)}
              disabled={!targets().length || !models().length || !runners().length}
            >
              Deploy model
            </Button>
          </Show>
        </div>
      </div>

      <Show
        when={available()}
        fallback={<p class="ws-settings-hint">The model daemon is not running.</p>}
      >
        <Show when={props.page === 'targets'}>
          <section class="remote-card">
            <h3>Targets</h3>
            <Show
              when={targets().length}
              fallback={<p class="ws-settings-hint">No targets yet — add one below.</p>}
            >
              <For each={targets()}>
                {(t) => (
                  <div class="model-target-row">
                    <div class="model-target-main">
                      <strong>{t.name}</strong>
                      <span>machine: {t.machine}</span>
                      <Show when={t.hardware}>
                        {(hw) => (
                          <>
                            <Badge tone="info">{hw().arch}</Badge>
                            <Show when={hw().unified_memory}>
                              <Badge tone="accent">unified memory</Badge>
                            </Show>
                            <span>
                              {hw().cpus} cpus · {gib(hw().ram_mb)} ram
                            </span>
                            <span>
                              disk {gib(hw().disk_free_mb)} free / {gib(hw().disk_total_mb)}
                            </span>
                          </>
                        )}
                      </Show>
                      <Show when={t.probing}>
                        <Badge tone="warning">probing…</Badge>
                      </Show>
                      <Show when={!t.probing && !t.hardware}>
                        <span class="ws-settings-hint">not probed yet</span>
                      </Show>
                      <Show when={t.source === 'config'}>
                        <Badge tone="neutral">config</Badge>
                      </Show>
                      <Button
                        size="sm"
                        variant="ghost"
                        icon={Cpu}
                        disabled={t.probing}
                        onClick={() => void act('', 'target.probe', { target: t.name })}
                      >
                        Probe
                      </Button>
                      <Show when={t.source === 'api'}>
                        <Button
                          size="sm"
                          variant="ghost"
                          icon={Trash2}
                          onClick={() => void removeTarget(t)}
                        />
                      </Show>
                    </div>
                    <Show when={t.hardware?.gpus.length}>
                      <div class="model-gpu-chips">
                        <For each={t.hardware?.gpus ?? []}>
                          {(gpu) => (
                            <span class="model-gpu-chip">
                              {gpu.name}
                              <Show when={gpu.vram_mb > 0}> · {gib(gpu.vram_mb)}</Show>
                            </span>
                          )}
                        </For>
                      </div>
                    </Show>
                    <Show when={t.probe_error}>
                      <p class="ws-settings-hint model-error">{t.probe_error}</p>
                    </Show>
                  </div>
                )}
              </For>
            </Show>
          </section>
          <TargetAddSection notify={props.notify} onChanged={() => void refresh()} />
        </Show>

        <Show when={props.page === 'deployments'}>
          <section class="remote-card">
            <h3>Deployments</h3>
            <Show
              when={deployments().length}
              fallback={<p class="ws-settings-hint">Nothing deployed.</p>}
            >
              <For each={deployments()}>
                {(d) => (
                  <div class="remote-machine-row">
                    <Badge tone={deployTone(d.status)} dot>
                      {d.status}
                    </Badge>
                    <strong>{d.name}</strong>
                    <span>
                      {d.model} · {d.runner}
                    </span>
                    <span>
                      {targets().find((t) => t.name === d.target)?.machine ?? d.target}:{d.api_port}
                    </span>
                    <Show when={d.error}>
                      <span class="ws-settings-hint model-error">{d.error}</span>
                    </Show>
                    <Button
                      size="sm"
                      variant="ghost"
                      icon={ScrollText}
                      onClick={() => void openLogs(d)}
                    >
                      Logs
                    </Button>
                    <Show when={d.status !== 'stopped'}>
                      <Button
                        size="sm"
                        variant="ghost"
                        icon={Trash2}
                        onClick={() => void destroy(d)}
                      />
                    </Show>
                  </div>
                )}
              </For>
            </Show>
          </section>

          <Show when={pulls().length}>
            <section class="remote-card">
              <h3>Weight pulls</h3>
              <For each={pulls()}>
                {(p) => (
                  <div class="model-pull-row">
                    <div class="remote-machine-row">
                      <Badge tone={pullTone(p.status)} dot>
                        {p.status}
                      </Badge>
                      <strong>{p.model}</strong>
                      <span>→ {p.target}</span>
                      <Show when={p.total_bytes > 0}>
                        <span class="col-mono">
                          {fmtBytes(p.done_bytes)} / {fmtBytes(p.total_bytes)}
                        </span>
                      </Show>
                      <Show when={pullActive(p.status)}>
                        <Button
                          size="sm"
                          variant="ghost"
                          onClick={() => void act('Canceling pull', 'pull.cancel', { pull: p.id })}
                        >
                          Cancel
                        </Button>
                      </Show>
                      <Show when={p.status === 'error' && p.resumable}>
                        <Button
                          size="sm"
                          variant="ghost"
                          onClick={() => void act('Resuming pull', 'pull.retry', { pull: p.id })}
                        >
                          Retry
                        </Button>
                      </Show>
                    </div>
                    <Show when={pullActive(p.status) && p.total_bytes > 0}>
                      <div class="model-progress">
                        <div
                          class="model-progress-fill"
                          style={{
                            width: `${Math.min(100, (p.done_bytes / p.total_bytes) * 100).toFixed(1)}%`,
                          }}
                        />
                      </div>
                    </Show>
                    <Show when={p.error}>
                      <p class="ws-settings-hint model-error">{p.error}</p>
                    </Show>
                  </div>
                )}
              </For>
            </section>
          </Show>
        </Show>

        <Show when={props.page === 'catalog'}>
          <section class="remote-card">
            <h3>Models</h3>
            <Show
              when={models().length}
              fallback={
                <p class="ws-settings-hint">
                  No model presets configured. Add model blocks to the aciddog-model config.
                </p>
              }
            >
              <For each={models()}>
                {(m) => (
                  <div class="remote-machine-row">
                    <strong>{m.name}</strong>
                    <span class="col-mono">{m.reference}</span>
                    <Show when={m.quant}>
                      <Badge tone="neutral">{m.quant}</Badge>
                    </Show>
                    <Show when={m.context}>
                      <span>{m.context} ctx</span>
                    </Show>
                    <Show when={m.installed_on.length}>
                      <span>on: {m.installed_on.join(', ')}</span>
                    </Show>
                  </div>
                )}
              </For>
            </Show>
          </section>

          <section class="remote-card">
            <h3>Runners</h3>
            <Show
              when={runners().length}
              fallback={
                <p class="ws-settings-hint">
                  No runner presets configured. Add runner blocks to the aciddog-model config.
                </p>
              }
            >
              <For each={runners()}>
                {(r) => (
                  <div class="remote-machine-row">
                    <strong>{r.name}</strong>
                    <span class="col-mono">{r.image}</span>
                    <span>port {r.port}</span>
                    <Show when={r.gpus}>
                      <Badge tone="neutral">gpu</Badge>
                    </Show>
                    <Show when={r.options.length}>
                      <span>{r.options.map((o) => o.name).join(', ')}</span>
                    </Show>
                  </div>
                )}
              </For>
            </Show>
          </section>
        </Show>

        <Show when={props.page === 'registries'}>
          <LocalRegistriesSection
            registries={registries()}
            assignments={assignments()}
            notify={props.notify}
            onChanged={() => void refresh()}
          />
          <RegistryCredsSection
            creds={creds()}
            assignments={assignments()}
            notify={props.notify}
            onChanged={() => void refresh()}
          />
        </Show>
      </Show>

      <Show when={deployOpen()}>
        <DeployModal
          targets={targets()}
          models={models()}
          runners={runners()}
          notify={props.notify}
          onClose={() => setDeployOpen(false)}
          onDeployed={() => {
            setDeployOpen(false);
            void refresh();
          }}
        />
      </Show>

      <Show when={logsFor()}>
        {(deploy) => (
          <div class="taskman-modal-backdrop" onClick={() => setLogsFor(null)}>
            <div class="taskman-modal model-logs-modal" onClick={(e) => e.stopPropagation()}>
              <h2>{deploy().name} logs</h2>
              <pre class="model-logs">{logs()}</pre>
              <div class="taskman-modal-actions">
                <Button size="sm" variant="ghost" onClick={() => void openLogs(deploy())}>
                  Refresh
                </Button>
                <Button size="sm" variant="secondary" onClick={() => setLogsFor(null)}>
                  Close
                </Button>
              </div>
            </div>
          </div>
        )}
      </Show>
    </div>
  );
}

function DeployModal(props: {
  targets: ModelTarget[];
  models: ModelPreset[];
  runners: RunnerPreset[];
  notify: Notify;
  onClose: () => void;
  onDeployed: () => void;
}) {
  const [target, setTarget] = createSignal(props.targets[0]?.name ?? '');
  const [model, setModel] = createSignal(props.models[0]?.name ?? '');
  const [runnerName, setRunnerName] = createSignal(props.runners[0]?.name ?? '');
  const [name, setName] = createSignal('');
  const [port, setPort] = createSignal('');
  const [options, setOptions] = createSignal<Record<string, string>>({});
  const [busy, setBusy] = createSignal(false);

  const runner = () => props.runners.find((r) => r.name === runnerName());
  const modelPreset = () => props.models.find((m) => m.name === model());
  const optionValue = (o: RunnerOption) => options()[o.name] ?? o.default ?? '';

  const submit = async () => {
    setBusy(true);
    try {
      const set: Record<string, string> = {};
      for (const o of runner()?.options ?? []) {
        const value = options()[o.name];
        if (value !== undefined && value !== '' && value !== (o.default ?? '')) {
          set[o.name] = value;
        }
      }
      const params: Record<string, unknown> = {
        target: target(),
        model: model(),
        runner: runnerName(),
        options: set,
      };
      if (name().trim()) params.name = name().trim();
      if (port().trim()) params.port = Number(port().trim());
      await modelCall('deploy.create', params);
      props.notify('success', `Deploying ${model()} on ${target()}`);
      props.onDeployed();
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div class="taskman-modal-backdrop" onClick={() => !busy() && props.onClose()}>
      <div class="taskman-modal" onClick={(e) => e.stopPropagation()}>
        <h2>Deploy model</h2>
        <p class="sub">Pulls the weights to the target if needed, then starts the runner.</p>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void submit();
          }}
        >
          <div class="pkg-form-grid">
            <label class="pkg-promote-field">
              Target
              <select value={target()} onInput={(e) => setTarget(e.currentTarget.value)}>
                <For each={props.targets}>
                  {(t) => (
                    <option value={t.name}>
                      {t.name}
                      {t.hardware ? ` (${t.hardware.arch})` : ''}
                    </option>
                  )}
                </For>
              </select>
            </label>
            <label class="pkg-promote-field">
              Model
              <select value={model()} onInput={(e) => setModel(e.currentTarget.value)}>
                <For each={props.models}>{(m) => <option value={m.name}>{m.name}</option>}</For>
              </select>
            </label>
            <label class="pkg-promote-field">
              Runner
              <select
                value={runnerName()}
                onInput={(e) => {
                  setRunnerName(e.currentTarget.value);
                  setOptions({});
                }}
              >
                <For each={props.runners}>{(r) => <option value={r.name}>{r.name}</option>}</For>
              </select>
            </label>
            <label class="pkg-promote-field">
              API port <span class="pkg-field-optional">default {runner()?.port ?? 8080}</span>
              <input
                placeholder={String(runner()?.port ?? 8080)}
                inputmode="numeric"
                value={port()}
                onInput={(e) => setPort(e.currentTarget.value)}
              />
            </label>
          </div>
          <Show when={modelPreset()}>
            {(m) => (
              <p class="ws-settings-hint">
                {m().reference}
                <Show when={m().quant}> · {m().quant}</Show>
                <Show when={m().context}> · {m().context} ctx</Show>
                <Show when={m().installed_on.includes(target())}> · already on {target()}</Show>
              </p>
            )}
          </Show>
          <label class="pkg-promote-field">
            Name <span class="pkg-field-optional">optional</span>
            <input
              placeholder="qwen3-llama-auto"
              value={name()}
              onInput={(e) => setName(e.currentTarget.value)}
            />
          </label>
          <Show when={runner()?.options.length}>
            <div class="pkg-form-grid">
              <For each={runner()?.options ?? []}>
                {(o) => (
                  <label class="pkg-promote-field">
                    {o.name}
                    <Show when={o.default}>
                      <span class="pkg-field-optional">default {o.default}</span>
                    </Show>
                    <input
                      value={optionValue(o)}
                      onInput={(e) => setOptions({ ...options(), [o.name]: e.currentTarget.value })}
                    />
                  </label>
                )}
              </For>
            </div>
          </Show>
          <div class="taskman-modal-actions">
            <Button size="sm" variant="ghost" onClick={() => props.onClose()} disabled={busy()}>
              Cancel
            </Button>
            <Button size="sm" variant="primary" type="submit" disabled={busy()}>
              {busy() ? 'Deploying…' : 'Deploy'}
            </Button>
          </div>
        </form>
      </div>
    </div>
  );
}

function LocalRegistriesSection(props: {
  registries: ModelRegistry[];
  assignments: RegAssignment[];
  notify: Notify;
  onChanged: () => void;
}) {
  const [name, setName] = createSignal('');
  const [host, setHost] = createSignal('');
  const [insecure, setInsecure] = createSignal(false);

  const credFor = (host: string) =>
    props.assignments.find((a) => a.host === host)?.credential ?? null;

  const save = async () => {
    try {
      await modelCall('registry.save', {
        name: name().trim(),
        host: host().trim(),
        insecure: insecure(),
      });
      props.notify('success', `Saved registry ${name().trim()}`);
      setName('');
      setHost('');
      setInsecure(false);
      props.onChanged();
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };

  const remove = async (registry: ModelRegistry) => {
    if (!window.confirm(`Remove registry ${registry.name}?`)) return;
    try {
      await modelCall('registry.delete', { name: registry.name });
      props.onChanged();
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };

  return (
    <section class="remote-card">
      <h3>Local registries</h3>
      <p class="ws-settings-hint">
        Registered OCI registries where runner images and model weights are stored. Attach a
        credential to a registry's host below to authenticate pulls.
      </p>
      <Show
        when={props.registries.length}
        fallback={<p class="ws-settings-hint">No registries registered yet.</p>}
      >
        <For each={props.registries}>
          {(registry) => (
            <div class="remote-machine-row">
              <strong>{registry.name}</strong>
              <span class="col-mono">{registry.host}</span>
              <Show when={registry.insecure}>
                <Badge tone="warning">plain http</Badge>
              </Show>
              <Show
                when={credFor(registry.host)}
                fallback={<span class="ws-settings-hint">anonymous</span>}
              >
                {(cred) => <span>credential: {cred()}</span>}
              </Show>
              <Button
                size="sm"
                variant="ghost"
                icon={Trash2}
                onClick={() => void remove(registry)}
              />
            </div>
          )}
        </For>
      </Show>
      <form
        class="model-cred-form"
        onSubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        <input
          placeholder="registry-name"
          value={name()}
          onInput={(e) => setName(e.currentTarget.value)}
        />
        <input
          placeholder="host (registry.local:5000)"
          value={host()}
          onInput={(e) => setHost(e.currentTarget.value)}
        />
        <label class="model-insecure-toggle">
          <input
            type="checkbox"
            checked={insecure()}
            onInput={(e) => setInsecure(e.currentTarget.checked)}
          />
          plain http
        </label>
        <Button
          size="sm"
          variant="secondary"
          type="submit"
          disabled={!name().trim() || !host().trim()}
        >
          Save
        </Button>
      </form>
    </section>
  );
}

/// Add an API-managed target: pick (or create) the remote-control machine
/// that hosts it, plus the on-target model/deploy dirs.
function TargetAddSection(props: { notify: Notify; onChanged: () => void }) {
  const [machines, setMachines] = createSignal<RemoteMachine[]>([]);
  const [name, setName] = createSignal('');
  const [machine, setMachine] = createSignal('local');
  const [modelDir, setModelDir] = createSignal('');
  const [deployDir, setDeployDir] = createSignal('');
  const [unified, setUnified] = createSignal('auto');
  const [sshOpen, setSshOpen] = createSignal(false);
  const [busy, setBusy] = createSignal(false);

  const loadMachines = async () => {
    try {
      const v = await remoteControlCall<{ machines: RemoteMachine[] }>('machine.list');
      setMachines(v.machines ?? []);
    } catch {
      // Remote-control daemon down: "local" still works.
      setMachines([]);
    }
  };
  onMount(() => void loadMachines());

  const save = async () => {
    setBusy(true);
    try {
      const params: Record<string, unknown> = {
        name: name().trim(),
        machine: machine(),
        model_dir: modelDir().trim(),
        deploy_dir: deployDir().trim(),
      };
      if (unified() !== 'auto') params.unified_memory = unified() === 'yes';
      await modelCall('target.save', params);
      props.notify('success', `Saved target ${name().trim()}`);
      setName('');
      setModelDir('');
      setDeployDir('');
      setUnified('auto');
      props.onChanged();
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  };

  return (
    <section class="remote-card">
      <h3>Add target</h3>
      <p class="ws-settings-hint">
        A machine that runs models: "local" or a remote-control machine (create one with SSH
        credentials below). Paths are absolute, on the target.
      </p>
      <form
        class="pkg-form-grid model-target-form"
        onSubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        <label class="pkg-promote-field">
          Name
          <input
            placeholder="spark"
            value={name()}
            onInput={(e) => setName(e.currentTarget.value)}
          />
        </label>
        <label class="pkg-promote-field">
          Machine
          <select value={machine()} onInput={(e) => setMachine(e.currentTarget.value)}>
            <option value="local">local</option>
            <For each={machines()}>{(m) => <option value={m.name}>{m.name}</option>}</For>
          </select>
        </label>
        <label class="pkg-promote-field">
          Model dir
          <input
            placeholder="/srv/models"
            value={modelDir()}
            onInput={(e) => setModelDir(e.currentTarget.value)}
          />
        </label>
        <label class="pkg-promote-field">
          Deploy dir
          <input
            placeholder="/srv/aciddog-deploys"
            value={deployDir()}
            onInput={(e) => setDeployDir(e.currentTarget.value)}
          />
        </label>
        <label class="pkg-promote-field">
          Unified memory
          <select value={unified()} onInput={(e) => setUnified(e.currentTarget.value)}>
            <option value="auto">auto (probe)</option>
            <option value="yes">yes</option>
            <option value="no">no</option>
          </select>
        </label>
        <div class="model-target-form-actions">
          <Button size="sm" variant="ghost" type="button" onClick={() => setSshOpen(true)}>
            New SSH machine…
          </Button>
          <Button
            size="sm"
            variant="secondary"
            type="submit"
            disabled={busy() || !name().trim() || !modelDir().trim() || !deployDir().trim()}
          >
            Save target
          </Button>
        </div>
      </form>
      <Show when={sshOpen()}>
        <SshMachineModal
          notify={props.notify}
          onClose={() => setSshOpen(false)}
          onCreated={(created) => {
            setSshOpen(false);
            void loadMachines().then(() => setMachine(created));
          }}
        />
      </Show>
    </section>
  );
}

/// Compact SSH machine registration (host-key probe + key/password
/// credentials, stored by the remote-control daemon). Advanced options —
/// elevation, blocked commands — live in Settings → Remote control.
function SshMachineModal(props: {
  notify: Notify;
  onClose: () => void;
  onCreated: (name: string) => void;
}) {
  const [name, setName] = createSignal('');
  const [host, setHost] = createSignal('');
  const [port, setPort] = createSignal('22');
  const [username, setUsername] = createSignal('');
  const [hostKey, setHostKey] = createSignal('');
  const [authKind, setAuthKind] = createSignal<'key' | 'password'>('key');
  const [privateKey, setPrivateKey] = createSignal('');
  const [passphrase, setPassphrase] = createSignal('');
  const [password, setPassword] = createSignal('');
  const [busy, setBusy] = createSignal(false);

  const probe = async () => {
    try {
      const result = await remoteControlCall<{ keys: { key: string; fingerprint: string }[] }>(
        'machine.probe_ssh',
        { host: host().trim(), port: Number(port()) },
      );
      if (!result.keys.length) throw new Error('The host returned no SSH host keys');
      const selected = result.keys[0];
      if (window.confirm(`Trust SSH host key ${selected.fingerprint}?`)) {
        setHostKey(selected.key);
      }
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };

  const create = async () => {
    setBusy(true);
    try {
      await remoteControlCall('machine.add_ssh', {
        name: name().trim(),
        display_name: name().trim(),
        ssh: {
          host: host().trim(),
          port: Number(port()),
          username: username().trim(),
          host_key: hostKey().trim(),
          auth_kind: authKind(),
        },
        private_key: authKind() === 'key' ? privateKey() : '',
        passphrase: authKind() === 'key' ? passphrase() : '',
        password: authKind() === 'password' ? password() : '',
      });
      props.notify('success', `SSH machine ${name().trim()} registered`);
      props.onCreated(name().trim());
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  };

  const ready = () =>
    name().trim() &&
    host().trim() &&
    username().trim() &&
    hostKey().trim() &&
    (authKind() === 'key' ? privateKey().trim() : password());

  return (
    <div class="taskman-modal-backdrop" onClick={() => !busy() && props.onClose()}>
      <div class="taskman-modal" onClick={(e) => e.stopPropagation()}>
        <h2>New SSH machine</h2>
        <p class="sub">
          Registered with the remote-control daemon; credentials are stored encrypted there and
          never shown again.
        </p>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void create();
          }}
        >
          <div class="pkg-form-grid">
            <label class="pkg-promote-field">
              Name
              <input
                placeholder="dgx"
                value={name()}
                onInput={(e) => setName(e.currentTarget.value)}
              />
            </label>
            <label class="pkg-promote-field">
              Host
              <input
                placeholder="10.0.0.42"
                value={host()}
                onInput={(e) => setHost(e.currentTarget.value)}
              />
            </label>
            <label class="pkg-promote-field">
              Port
              <input
                inputmode="numeric"
                value={port()}
                onInput={(e) => setPort(e.currentTarget.value)}
              />
            </label>
            <label class="pkg-promote-field">
              Username
              <input
                placeholder="ubuntu"
                value={username()}
                onInput={(e) => setUsername(e.currentTarget.value)}
              />
            </label>
          </div>
          <label class="pkg-promote-field">
            Host key
            <div class="model-hostkey-row">
              <input
                placeholder="probe fills this in"
                value={hostKey()}
                onInput={(e) => setHostKey(e.currentTarget.value)}
              />
              <Button
                size="sm"
                variant="ghost"
                type="button"
                disabled={!host().trim()}
                onClick={() => void probe()}
              >
                Probe
              </Button>
            </div>
          </label>
          <label class="pkg-promote-field">
            Authentication
            <select
              value={authKind()}
              onInput={(e) => setAuthKind(e.currentTarget.value as 'key' | 'password')}
            >
              <option value="key">Private key</option>
              <option value="password">Password</option>
            </select>
          </label>
          <Show
            when={authKind() === 'key'}
            fallback={
              <label class="pkg-promote-field">
                Password
                <input
                  type="password"
                  value={password()}
                  onInput={(e) => setPassword(e.currentTarget.value)}
                />
              </label>
            }
          >
            <label class="pkg-promote-field">
              Private key (PEM)
              <textarea
                class="task-textarea model-key-input"
                rows={5}
                placeholder="-----BEGIN OPENSSH PRIVATE KEY-----"
                value={privateKey()}
                onInput={(e) => setPrivateKey(e.currentTarget.value)}
              />
            </label>
            <label class="pkg-promote-field">
              Passphrase <span class="pkg-field-optional">optional</span>
              <input
                type="password"
                value={passphrase()}
                onInput={(e) => setPassphrase(e.currentTarget.value)}
              />
            </label>
          </Show>
          <div class="taskman-modal-actions">
            <Button
              size="sm"
              variant="ghost"
              type="button"
              onClick={() => props.onClose()}
              disabled={busy()}
            >
              Cancel
            </Button>
            <Button size="sm" variant="primary" type="submit" disabled={busy() || !ready()}>
              {busy() ? 'Registering…' : 'Register machine'}
            </Button>
          </div>
        </form>
      </div>
    </div>
  );
}

function RegistryCredsSection(props: {
  creds: RegCred[];
  assignments: RegAssignment[];
  notify: Notify;
  onChanged: () => void;
}) {
  const [name, setName] = createSignal('');
  const [kind, setKind] = createSignal<'token' | 'user_pass'>('token');
  const [username, setUsername] = createSignal('');
  const [secret, setSecret] = createSignal('');
  const [host, setHost] = createSignal('');
  const [assignCred, setAssignCred] = createSignal('');

  const save = async () => {
    try {
      await modelCall('regcred.save', {
        name: name().trim(),
        kind: kind(),
        username: kind() === 'user_pass' ? username().trim() : undefined,
        secret: secret(),
      });
      props.notify('success', `Saved credential ${name().trim()}`);
      setName('');
      setUsername('');
      setSecret('');
      props.onChanged();
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };

  const assign = async () => {
    try {
      await modelCall('regcred.assign', {
        host: host().trim(),
        credential: assignCred() || undefined,
      });
      props.notify(
        'success',
        assignCred() ? `Assigned ${host().trim()}` : `Cleared ${host().trim()}`,
      );
      setHost('');
      props.onChanged();
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };

  const remove = async (cred: RegCred) => {
    if (!window.confirm(`Delete registry credential ${cred.name}?`)) return;
    try {
      await modelCall('regcred.delete', { name: cred.name });
      props.onChanged();
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };

  return (
    <section class="remote-card">
      <h3>Registry credentials</h3>
      <p class="ws-settings-hint">
        Used by the daemon to pull weights from private OCI registries. Secrets never reach the
        targets.
      </p>
      <For each={props.creds}>
        {(cred) => (
          <div class="remote-machine-row">
            <strong>{cred.name}</strong>
            <Badge tone="neutral">{cred.kind}</Badge>
            <Show when={cred.username}>
              <span>{cred.username}</span>
            </Show>
            <Show when={props.assignments.filter((a) => a.credential === cred.name).length}>
              <span>
                hosts:{' '}
                {props.assignments
                  .filter((a) => a.credential === cred.name)
                  .map((a) => a.host)
                  .join(', ')}
              </span>
            </Show>
            <Button size="sm" variant="ghost" icon={Trash2} onClick={() => void remove(cred)} />
          </div>
        )}
      </For>
      <form
        class="model-cred-form"
        onSubmit={(e) => {
          e.preventDefault();
          void save();
        }}
      >
        <input
          placeholder="credential-name"
          value={name()}
          onInput={(e) => setName(e.currentTarget.value)}
        />
        <select
          value={kind()}
          onInput={(e) => setKind(e.currentTarget.value as 'token' | 'user_pass')}
        >
          <option value="token">Token</option>
          <option value="user_pass">User + password</option>
        </select>
        <Show when={kind() === 'user_pass'}>
          <input
            placeholder="username"
            value={username()}
            onInput={(e) => setUsername(e.currentTarget.value)}
          />
        </Show>
        <input
          placeholder="secret"
          type="password"
          value={secret()}
          onInput={(e) => setSecret(e.currentTarget.value)}
        />
        <Button size="sm" variant="secondary" type="submit" disabled={!name().trim() || !secret()}>
          Save
        </Button>
      </form>
      <form
        class="model-cred-form"
        onSubmit={(e) => {
          e.preventDefault();
          void assign();
        }}
      >
        <input
          placeholder="registry host (ghcr.io)"
          value={host()}
          onInput={(e) => setHost(e.currentTarget.value)}
        />
        <select value={assignCred()} onInput={(e) => setAssignCred(e.currentTarget.value)}>
          <option value="">anonymous</option>
          <For each={props.creds}>{(c) => <option value={c.name}>{c.name}</option>}</For>
        </select>
        <Button size="sm" variant="secondary" type="submit" disabled={!host().trim()}>
          Assign
        </Button>
      </form>
    </section>
  );
}
