import { createSignal, For, onCleanup, onMount, Show } from 'solid-js';
import { ArrowLeft, Cpu, Pencil, Play, RefreshCw, ScrollText, Search, Trash2 } from 'lucide-solid';
import { Badge, Button } from '@forge/ui';

import { modelCall, remoteControlCall } from '../../api/client';
import RegistryRefPicker from './RegistryRefPicker';
import type { PickedRef } from './RegistryRefPicker';
import { presetNameFor, quantFromTag } from './registryPick';
import type { RemoteMachine } from '../../api/types';
import type { Notify } from '../taskman/notify';
import {
  defaultRepository,
  fmtCount,
  sortHfFiles,
  type HfFileEntry,
  type HfSearchResult,
} from './hfImport';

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
  description?: string | null;
}
// registry.runner_manifest response: the dev.aciddog.runner label parsed into
// RunnerPreset-shaped fields (schema 1).
interface RunnerManifestInfo {
  schema: number;
  name?: string | null;
  description?: string | null;
  port: number;
  args?: string[];
  env?: string[];
  gpus?: boolean;
  shm_size?: string | null;
  devices?: string[];
  ipc?: string | null;
  security_opt?: string[];
  options?: RunnerOption[];
  model_input?: string | null;
  model_formats?: string[];
}
interface RunnerPreset {
  name: string;
  image: string;
  image_aarch64?: string | null;
  port: number;
  gpus: boolean;
  args?: string[];
  env?: string[];
  shm_size?: string | null;
  source?: 'config' | 'api';
  options: RunnerOption[];
}
interface ModelPreset {
  name: string;
  reference: string;
  file: string;
  context?: number | null;
  quant?: string | null;
  family?: string | null;
  source?: 'config' | 'api';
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
interface DeployDefEntry {
  name: string;
  target: string;
  model: string;
  runner: string;
  options: Record<string, string> | null;
  api_port?: number | null;
  // Live deployment info attached by deploydef.list (absent when inactive).
  active?: { id: string; status: string; api_port: number } | null;
}
interface ModelRegistry {
  name: string;
  host: string;
  insecure: boolean;
  created_at: string;
}
interface ImportJob {
  id: string;
  hf_repo: string;
  files: string[];
  registry: string;
  repository: string;
  tag: string;
  status: string;
  total_bytes: number;
  done_bytes: number;
  error?: string | null;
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
const importTone = (status: string): 'success' | 'warning' | 'danger' | 'neutral' => {
  if (status === 'ready') return 'success';
  if (status === 'error') return 'danger';
  if (status === 'canceled') return 'neutral';
  return 'warning';
};
const importActive = (status: string) => !['ready', 'error', 'canceled'].includes(status);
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
  const [imports, setImports] = createSignal<ImportJob[]>([]);
  const [deployDefs, setDeployDefs] = createSignal<DeployDefEntry[]>([]);
  const [defModal, setDefModal] = createSignal<{ def: DeployDefEntry | null } | null>(null);
  const [modelModalOpen, setModelModalOpen] = createSignal(false);
  const [runnerModalOpen, setRunnerModalOpen] = createSignal(false);
  const [logsFor, setLogsFor] = createSignal<Deployment | null>(null);
  const [logs, setLogs] = createSignal('');

  const refresh = async () => {
    try {
      const [t, r, m, p, d, c, reg, imp, defs] = await Promise.all([
        modelCall<{ targets: ModelTarget[] }>('target.list'),
        modelCall<{ runners: RunnerPreset[] }>('runner.list'),
        modelCall<{ models: ModelPreset[] }>('model.list'),
        modelCall<{ pulls: PullJob[] }>('pull.list'),
        modelCall<{ deployments: Deployment[] }>('deploy.list'),
        modelCall<{ credentials: RegCred[]; assignments: RegAssignment[] }>('regcred.list'),
        modelCall<{ registries: ModelRegistry[] }>('registry.list'),
        modelCall<{ imports: ImportJob[] }>('import.list'),
        modelCall<{ defs: DeployDefEntry[] }>('deploydef.list'),
      ]);
      setTargets(t.targets ?? []);
      setRunners(r.runners ?? []);
      setModels(m.models ?? []);
      setPulls(p.pulls ?? []);
      setDeployments(d.deployments ?? []);
      setCreds(c.credentials ?? []);
      setAssignments(c.assignments ?? []);
      setRegistries(reg.registries ?? []);
      setImports(imp.imports ?? []);
      setDeployDefs(defs.defs ?? []);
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
    imports().some((i) => importActive(i.status)) ||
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

  // Live deployment carrying a definition's name (activation names match).
  const liveFor = (def: DeployDefEntry) =>
    deployments().find(
      (d) => d.name === def.name && d.status !== 'stopped' && d.status !== 'error',
    );
  const activateDef = async (def: DeployDefEntry) => {
    await act(`Activating ${def.name}`, 'deploydef.activate', { name: def.name });
  };
  const deactivateDef = async (def: DeployDefEntry) => {
    if (!window.confirm(`Deactivate ${def.name}? Its docker compose is stopped and removed.`))
      return;
    await act(`Deactivating ${def.name}`, 'deploydef.deactivate', { name: def.name });
  };
  const removeDef = async (def: DeployDefEntry) => {
    if (!window.confirm(`Delete deployment ${def.name}?`)) return;
    await act(`Deleted ${def.name}`, 'deploydef.delete', { name: def.name });
  };

  const removeModelPreset = async (preset: ModelPreset) => {
    if (!window.confirm(`Remove model preset ${preset.name}?`)) return;
    await act(`Removed ${preset.name}`, 'model.delete', { name: preset.name });
  };
  const removeRunnerPreset = async (preset: RunnerPreset) => {
    if (!window.confirm(`Remove runner preset ${preset.name}?`)) return;
    await act(`Removed ${preset.name}`, 'runner.delete', { name: preset.name });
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
              title={
                !targets().length || !models().length || !runners().length
                  ? 'Needs at least one target, one model and one runner (see the Targets and Models & runners pages)'
                  : undefined
              }
              onClick={() => setDefModal({ def: null })}
              disabled={!targets().length || !models().length || !runners().length}
            >
              Add deployment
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
            <p class="ws-settings-hint">
              Saved target + model + runner combos. Activate one to pull the weights, write the
              compose file and start the container; deactivate to stop and remove it.
            </p>
            <Show
              when={deployDefs().length}
              fallback={<p class="ws-settings-hint">No deployments yet — add one above.</p>}
            >
              <For each={deployDefs()}>
                {(def) => {
                  const live = () => liveFor(def);
                  return (
                    <div class="remote-machine-row">
                      <Badge tone={live() ? deployTone(live()!.status) : 'neutral'} dot>
                        {live()?.status ?? 'inactive'}
                      </Badge>
                      <strong>{def.name}</strong>
                      <span>
                        {def.model} · {def.runner} → {def.target}
                      </span>
                      <span class="col-mono">
                        :{live()?.api_port ?? def.api_port ?? 'auto'}
                        <Show when={def.options && Object.keys(def.options).length}>
                          {' '}
                          ·{' '}
                          {Object.entries(def.options ?? {})
                            .map(([k, v]) => `${k}=${v}`)
                            .join(' ')}
                        </Show>
                      </span>
                      <Show
                        when={live()}
                        fallback={
                          <Button
                            size="sm"
                            variant="secondary"
                            icon={Play}
                            onClick={() => void activateDef(def)}
                          >
                            Activate
                          </Button>
                        }
                      >
                        <Button
                          size="sm"
                          variant="ghost"
                          icon={ScrollText}
                          onClick={() => void openLogs(live()!)}
                        >
                          Logs
                        </Button>
                        <Button
                          size="sm"
                          variant="secondary"
                          onClick={() => void deactivateDef(def)}
                        >
                          Deactivate
                        </Button>
                      </Show>
                      <Button
                        size="sm"
                        variant="ghost"
                        icon={Pencil}
                        disabled={!!live()}
                        onClick={() => setDefModal({ def })}
                      />
                      <Button
                        size="sm"
                        variant="ghost"
                        icon={Trash2}
                        disabled={!!live()}
                        onClick={() => void removeDef(def)}
                      />
                    </div>
                  );
                }}
              </For>
            </Show>
          </section>

          <section class="remote-card">
            <h3>Running containers</h3>
            <p class="ws-settings-hint">
              Every live compose deployment on the targets — activated deployments, ad-hoc API
              deploys and benchmark cases.
            </p>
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
            <div class="model-registry-head">
              <h3>Models</h3>
              <Button size="sm" variant="secondary" onClick={() => setModelModalOpen(true)}>
                Add model
              </Button>
            </div>
            <Show
              when={models().length}
              fallback={
                <p class="ws-settings-hint">
                  No models yet — add one (paste a reference from the registry browser below, or
                  import from Hugging Face first).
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
                    <Show when={m.source === 'config'}>
                      <Badge tone="neutral">config</Badge>
                    </Show>
                    <Show when={m.source === 'api'}>
                      <Button
                        size="sm"
                        variant="ghost"
                        icon={Trash2}
                        onClick={() => void removeModelPreset(m)}
                      />
                    </Show>
                  </div>
                )}
              </For>
            </Show>
          </section>

          <section class="remote-card">
            <div class="model-registry-head">
              <h3>Runners</h3>
              <Button size="sm" variant="secondary" onClick={() => setRunnerModalOpen(true)}>
                Add runner
              </Button>
            </div>
            <Show
              when={runners().length}
              fallback={
                <p class="ws-settings-hint">
                  No runners yet — add one pointing at a runner image (e.g. from the registry
                  browser's runners/ namespace below).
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
                    <Show when={r.source === 'config'}>
                      <Badge tone="neutral">config</Badge>
                    </Show>
                    <Show when={r.source === 'api'}>
                      <Button
                        size="sm"
                        variant="ghost"
                        icon={Trash2}
                        onClick={() => void removeRunnerPreset(r)}
                      />
                    </Show>
                  </div>
                )}
              </For>
            </Show>
          </section>

          <RegistryModelsSection
            registries={registries()}
            imports={imports()}
            kind="models"
            notify={props.notify}
            onChanged={() => void refresh()}
          />
          <RegistryModelsSection
            registries={registries()}
            imports={[]}
            kind="runners"
            notify={props.notify}
            onChanged={() => void refresh()}
          />
        </Show>

        <Show when={props.page === 'registries'}>
          <LocalRegistriesSection
            registries={registries()}
            assignments={assignments()}
            creds={creds()}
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

      <Show when={modelModalOpen()}>
        <ModelPresetModal
          registries={registries()}
          notify={props.notify}
          onClose={() => setModelModalOpen(false)}
          onSaved={() => {
            setModelModalOpen(false);
            void refresh();
          }}
        />
      </Show>
      <Show when={runnerModalOpen()}>
        <RunnerPresetModal
          registries={registries()}
          notify={props.notify}
          onClose={() => setRunnerModalOpen(false)}
          onSaved={() => {
            setRunnerModalOpen(false);
            void refresh();
          }}
        />
      </Show>
      <Show when={defModal()}>
        {(m) => (
          <DeployDefModal
            targets={targets()}
            models={models()}
            runners={runners()}
            def={m().def}
            notify={props.notify}
            onClose={() => setDefModal(null)}
            onSaved={() => {
              setDefModal(null);
              void refresh();
            }}
          />
        )}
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

/// Add an API-managed model preset by picking an artifact from a registered
/// registry's models/ namespace; the entry file comes from its manifest.
function ModelPresetModal(props: {
  registries: ModelRegistry[];
  notify: Notify;
  onClose: () => void;
  onSaved: () => void;
}) {
  const [picked, setPicked] = createSignal<PickedRef | null>(null);
  const [files, setFiles] = createSignal<{ filename: string; size: number }[] | null>(null);
  const [file, setFile] = createSignal('');
  const [name, setName] = createSignal('');
  const [nameTouched, setNameTouched] = createSignal(false);
  const [context, setContext] = createSignal('');
  const [quant, setQuant] = createSignal('');
  const [quantTouched, setQuantTouched] = createSignal(false);
  const [busy, setBusy] = createSignal(false);

  const onPicked = async (ref: PickedRef | null) => {
    setPicked(ref);
    setFiles(null);
    setFile('');
    if (!ref) return;
    if (!nameTouched()) setName(presetNameFor(ref.repository, ref.tag));
    if (!quantTouched()) setQuant(quantFromTag(ref.tag) ?? '');
    try {
      const v = await modelCall<{ files: { filename: string; size: number }[] }>('registry.files', {
        registry: pickedRegistryName(ref),
        repository: ref.repository,
        tag: ref.tag,
      });
      const sorted = [...(v.files ?? [])].sort((a, b) => {
        const aGguf = a.filename.toLowerCase().endsWith('.gguf') ? 0 : 1;
        const bGguf = b.filename.toLowerCase().endsWith('.gguf') ? 0 : 1;
        if (aGguf !== bGguf) return aGguf - bGguf;
        return a.filename.localeCompare(b.filename);
      });
      setFiles(sorted);
      if (sorted.length) setFile(sorted[0].filename);
    } catch (error) {
      setFiles([]);
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };

  const pickedRegistryName = (ref: PickedRef) =>
    props.registries.find((r) => r.host === ref.host)?.name ?? '';

  const save = async () => {
    const ref = picked();
    if (!ref) return;
    setBusy(true);
    try {
      const params: Record<string, unknown> = {
        name: name().trim(),
        reference: `${ref.host}/${ref.repository}:${ref.tag}`,
        file: file(),
      };
      if (context().trim()) params.context = Number(context().trim());
      if (quant().trim()) params.quant = quant().trim();
      await modelCall('model.save', params);
      props.notify('success', `Saved model ${name().trim()}`);
      props.onSaved();
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div class="taskman-modal-backdrop" onClick={() => !busy() && props.onClose()}>
      <div class="taskman-modal" onClick={(e) => e.stopPropagation()}>
        <h2>Add model</h2>
        <p class="sub">
          Pick a model artifact from a registered registry's models/ namespace; the entry file is
          read from its manifest.
        </p>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void save();
          }}
        >
          <RegistryRefPicker
            registries={props.registries}
            prefix="models/"
            notify={props.notify}
            onChange={(ref) => void onPicked(ref)}
          />
          <div class="pkg-form-grid">
            <label class="pkg-promote-field">
              Entry file
              <select
                value={file()}
                disabled={!files()?.length}
                onInput={(e) => setFile(e.currentTarget.value)}
              >
                <option value="">
                  {!picked()
                    ? 'pick an artifact first'
                    : files() === null
                      ? 'loading…'
                      : 'no files'}
                </option>
                <For each={files() ?? []}>
                  {(f) => (
                    <option value={f.filename}>
                      {f.filename} ({fmtBytes(f.size)})
                    </option>
                  )}
                </For>
              </select>
            </label>
            <label class="pkg-promote-field">
              Name
              <input
                placeholder="qwen3-q4"
                value={name()}
                onInput={(e) => {
                  setNameTouched(true);
                  setName(e.currentTarget.value);
                }}
              />
            </label>
            <label class="pkg-promote-field">
              Context <span class="pkg-field-optional">optional</span>
              <input
                inputmode="numeric"
                placeholder="32768"
                value={context()}
                onInput={(e) => setContext(e.currentTarget.value)}
              />
            </label>
            <label class="pkg-promote-field">
              Quant <span class="pkg-field-optional">optional</span>
              <input
                placeholder="Q4_K_M"
                value={quant()}
                onInput={(e) => {
                  setQuantTouched(true);
                  setQuant(e.currentTarget.value);
                }}
              />
            </label>
          </div>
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
            <Button
              size="sm"
              variant="primary"
              type="submit"
              disabled={busy() || !picked() || !name().trim() || !file()}
            >
              {busy() ? 'Saving…' : 'Save model'}
            </Button>
          </div>
        </form>
      </div>
    </div>
  );
}

/// Add an API-managed runner preset: the container image serving an
/// OpenAI-compatible API, plus its launch args and tunable options.
function RunnerPresetModal(props: {
  registries: ModelRegistry[];
  notify: Notify;
  onClose: () => void;
  onSaved: () => void;
}) {
  const [name, setName] = createSignal('');
  const [nameTouched, setNameTouched] = createSignal(false);
  const [image, setImage] = createSignal<PickedRef | null>(null);
  const [port, setPort] = createSignal('8080');
  const [gpus, setGpus] = createSignal(true);
  const [shm, setShm] = createSignal('');
  const [args, setArgs] = createSignal('');
  const [env, setEnv] = createSignal('');
  const [options, setOptions] = createSignal<
    { name: string; flag: string; env: string; default: string; description: string }[]
  >([]);
  // Manifest-only fields carried through to runner.save (no form inputs).
  const [manifestExtras, setManifestExtras] = createSignal<{
    description: string | null;
    devices: string[];
    ipc: string | null;
    security_opt: string[];
  } | null>(null);
  const [manifestState, setManifestState] = createSignal<'loaded' | 'missing' | null>(null);
  const [busy, setBusy] = createSignal(false);

  const lines = (value: string) =>
    value
      .split('\n')
      .map((l) => l.trim())
      .filter(Boolean);

  // A complete runners/ ref may carry a dev.aciddog.runner manifest label:
  // read it and prefill the form (everything stays editable).
  const onImagePicked = async (ref: PickedRef | null) => {
    setImage(ref);
    setManifestState(null);
    setManifestExtras(null);
    if (!ref) return;
    if (!nameTouched()) setName(presetNameFor(ref.repository, ref.tag));
    const registryName = props.registries.find((r) => r.host === ref.host)?.name ?? '';
    try {
      const v = await modelCall<{ manifest: RunnerManifestInfo }>('registry.runner_manifest', {
        registry: registryName,
        repository: ref.repository,
        tag: ref.tag,
      });
      const m = v.manifest;
      if (!nameTouched() && m.name) setName(m.name);
      setPort(String(m.port));
      setArgs((m.args ?? []).join('\n'));
      setEnv((m.env ?? []).join('\n'));
      setGpus(!!m.gpus);
      setShm(m.shm_size ?? '');
      setOptions(
        (m.options ?? []).map((o) => ({
          name: o.name ?? '',
          flag: o.flag ?? '',
          env: o.env ?? '',
          default: o.default ?? '',
          description: o.description ?? '',
        })),
      );
      setManifestExtras({
        description: m.description ?? null,
        devices: m.devices ?? [],
        ipc: m.ipc ?? null,
        security_opt: m.security_opt ?? [],
      });
      setManifestState('loaded');
    } catch (error) {
      // No label: the manual fields keep working. Other failures (network,
      // schema) also fall back to manual entry, but are worth a toast.
      const message = error instanceof Error ? error.message : String(error);
      if (!message.includes('dev.aciddog.runner')) props.notify('danger', message);
      setManifestState('missing');
    }
  };

  const save = async () => {
    setBusy(true);
    try {
      const refString = (ref: PickedRef) => `${ref.host}/${ref.repository}:${ref.tag}`;
      const extras = manifestExtras();
      await modelCall('runner.save', {
        name: name().trim(),
        image: refString(image()!),
        // Arch is resolved per deployment from the target's probed arch;
        // multi-arch images cover both. Per-arch images remain available
        // via WCL config or the CLI.
        image_aarch64: null,
        port: Number(port().trim() || '8080'),
        args: lines(args()),
        env: lines(env()),
        gpus: gpus(),
        shm_size: shm().trim() || null,
        description: extras?.description ?? null,
        devices: extras?.devices ?? [],
        ipc: extras?.ipc ?? null,
        security_opt: extras?.security_opt ?? [],
        options: options()
          .filter((o) => o.name.trim())
          .map((o) => ({
            name: o.name.trim(),
            flag: o.flag.trim() || null,
            env: o.env.trim() || null,
            default: o.default.trim() || null,
            description: o.description.trim() || null,
          })),
      });
      props.notify('success', `Saved runner ${name().trim()}`);
      props.onSaved();
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div class="taskman-modal-backdrop" onClick={() => !busy() && props.onClose()}>
      <div class="taskman-modal model-runner-modal" onClick={(e) => e.stopPropagation()}>
        <h2>Add runner</h2>
        <p class="sub">
          Pick the runner image from a registered registry's runners/ namespace. Args support
          {' {port}'}, {'{model_path}'} and {'{model_file}'} templates.
        </p>
        <form
          onSubmit={(e) => {
            e.preventDefault();
            void save();
          }}
        >
          <RegistryRefPicker
            registries={props.registries}
            prefix="runners/"
            notify={props.notify}
            onChange={(ref) => void onImagePicked(ref)}
          />
          <Show when={manifestState() === 'loaded'}>
            <p class="ws-settings-hint">
              Manifest loaded from the image — fields prefilled, still editable.
              <Show when={manifestExtras()?.devices.length || manifestExtras()?.ipc}>
                {' '}
                Device/ipc settings (
                {[
                  ...(manifestExtras()?.devices ?? []),
                  ...(manifestExtras()?.ipc ? [`ipc: ${manifestExtras()!.ipc}`] : []),
                ].join(', ')}
                ) are saved with the preset.
              </Show>
            </p>
          </Show>
          <Show when={manifestState() === 'missing'}>
            <p class="ws-settings-hint">
              Image has no runner manifest — fill in the fields manually.
            </p>
          </Show>
          <div class="pkg-form-grid">
            <label class="pkg-promote-field">
              Name
              <input
                placeholder="llama-server"
                value={name()}
                onInput={(e) => {
                  setNameTouched(true);
                  setName(e.currentTarget.value);
                }}
              />
            </label>
            <label class="pkg-promote-field">
              API port (in container)
              <input
                inputmode="numeric"
                value={port()}
                onInput={(e) => setPort(e.currentTarget.value)}
              />
            </label>
            <label class="pkg-promote-field">
              Shared memory <span class="pkg-field-optional">optional</span>
              <input
                placeholder="16g"
                value={shm()}
                onInput={(e) => setShm(e.currentTarget.value)}
              />
            </label>
            <label class="model-insecure-toggle">
              <input
                type="checkbox"
                checked={gpus()}
                onInput={(e) => setGpus(e.currentTarget.checked)}
              />
              GPUs
            </label>
          </div>
          <label class="pkg-promote-field">
            Args <span class="pkg-field-optional">one per line</span>
            <textarea
              class="task-textarea model-key-input"
              rows={4}
              placeholder={'--port\n{port}\n-m\n{model_path}/{model_file}'}
              value={args()}
              onInput={(e) => setArgs(e.currentTarget.value)}
            />
          </label>
          <label class="pkg-promote-field">
            Env <span class="pkg-field-optional">KEY=VALUE, one per line</span>
            <textarea
              class="task-textarea model-key-input"
              rows={2}
              value={env()}
              onInput={(e) => setEnv(e.currentTarget.value)}
            />
          </label>
          <label class="pkg-promote-field">
            Options <span class="pkg-field-optional">tunables surfaced in deployments</span>
          </label>
          <For each={options()}>
            {(o, i) => (
              <div class="model-option-row">
                <input
                  placeholder="name (ctx)"
                  value={o.name}
                  onInput={(e) =>
                    setOptions(
                      options().map((x, j) =>
                        j === i() ? { ...x, name: e.currentTarget.value } : x,
                      ),
                    )
                  }
                />
                <input
                  placeholder="flag (--ctx-size)"
                  value={o.flag}
                  onInput={(e) =>
                    setOptions(
                      options().map((x, j) =>
                        j === i() ? { ...x, flag: e.currentTarget.value } : x,
                      ),
                    )
                  }
                />
                <input
                  placeholder="env var"
                  value={o.env}
                  onInput={(e) =>
                    setOptions(
                      options().map((x, j) =>
                        j === i() ? { ...x, env: e.currentTarget.value } : x,
                      ),
                    )
                  }
                />
                <input
                  placeholder="default"
                  value={o.default}
                  onInput={(e) =>
                    setOptions(
                      options().map((x, j) =>
                        j === i() ? { ...x, default: e.currentTarget.value } : x,
                      ),
                    )
                  }
                />
                <input
                  placeholder="description"
                  value={o.description}
                  onInput={(e) =>
                    setOptions(
                      options().map((x, j) =>
                        j === i() ? { ...x, description: e.currentTarget.value } : x,
                      ),
                    )
                  }
                />
                <Button
                  size="sm"
                  variant="ghost"
                  type="button"
                  icon={Trash2}
                  onClick={() => setOptions(options().filter((_, j) => j !== i()))}
                />
              </div>
            )}
          </For>
          <Button
            size="sm"
            variant="ghost"
            type="button"
            onClick={() =>
              setOptions([
                ...options(),
                { name: '', flag: '', env: '', default: '', description: '' },
              ])
            }
          >
            Add option
          </Button>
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
            <Button
              size="sm"
              variant="primary"
              type="submit"
              disabled={busy() || !name().trim() || !image()}
            >
              {busy() ? 'Saving…' : 'Save runner'}
            </Button>
          </div>
        </form>
      </div>
    </div>
  );
}

function DeployDefModal(props: {
  targets: ModelTarget[];
  models: ModelPreset[];
  runners: RunnerPreset[];
  // Existing definition when editing; null = new.
  def: DeployDefEntry | null;
  notify: Notify;
  onClose: () => void;
  onSaved: () => void;
}) {
  const [target, setTarget] = createSignal(props.def?.target ?? props.targets[0]?.name ?? '');
  const [model, setModel] = createSignal(props.def?.model ?? props.models[0]?.name ?? '');
  const [runnerName, setRunnerName] = createSignal(
    props.def?.runner ?? props.runners[0]?.name ?? '',
  );
  const [name, setName] = createSignal(props.def?.name ?? '');
  const [port, setPort] = createSignal(props.def?.api_port ? String(props.def.api_port) : '');
  const [options, setOptions] = createSignal<Record<string, string>>({
    ...(props.def?.options ?? {}),
  });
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
        name: name().trim(),
        target: target(),
        model: model(),
        runner: runnerName(),
        options: set,
      };
      if (port().trim()) params.port = Number(port().trim());
      await modelCall('deploydef.save', params);
      props.notify('success', `Saved deployment ${name().trim()}`);
      props.onSaved();
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div class="taskman-modal-backdrop" onClick={() => !busy() && props.onClose()}>
      <div class="taskman-modal" onClick={(e) => e.stopPropagation()}>
        <h2>{props.def ? 'Edit deployment' : 'Add deployment'}</h2>
        <p class="sub">
          A saved target + model + runner combo. Activating it pulls the weights if needed and
          starts the runner in docker compose.
        </p>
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
            Name
            <input
              placeholder="qwen3-spark"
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
            <Button size="sm" variant="primary" type="submit" disabled={busy() || !name().trim()}>
              {busy() ? 'Saving…' : 'Save deployment'}
            </Button>
          </div>
        </form>
      </div>
    </div>
  );
}

/// Browse registered registries (catalog + tags) and import models from
/// Hugging Face into them.
function RegistryModelsSection(props: {
  registries: ModelRegistry[];
  imports: ImportJob[];
  // Namespace convention: models live under models/, runner images under
  // runners/ — each section browses one prefix.
  kind: 'models' | 'runners';
  notify: Notify;
  onChanged: () => void;
}) {
  const [registryName, setRegistryName] = createSignal('');
  const [q, setQ] = createSignal('');
  const [repos, setRepos] = createSignal<string[] | null>(null);
  const [searching, setSearching] = createSignal(false);
  const [expandedRepo, setExpandedRepo] = createSignal<string | null>(null);
  const [tags, setTags] = createSignal<string[]>([]);
  const [tagsLoading, setTagsLoading] = createSignal(false);
  const [importOpen, setImportOpen] = createSignal(false);

  const selected = () => registryName() || props.registries[0]?.name || '';
  const selectedHost = () => props.registries.find((r) => r.name === selected())?.host ?? '';
  const prefix = () => `${props.kind}/`;

  const search = async (all: boolean) => {
    setSearching(true);
    setExpandedRepo(null);
    try {
      const params: Record<string, unknown> = { registry: selected(), prefix: prefix() };
      if (!all && q().trim()) params.q = q().trim();
      const v = await modelCall<{ repositories: string[] }>('registry.catalog', params);
      setRepos(v.repositories ?? []);
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setSearching(false);
    }
  };

  const loadTags = async (repo: string) => {
    if (expandedRepo() === repo) {
      setExpandedRepo(null);
      return;
    }
    setExpandedRepo(repo);
    setTags([]);
    setTagsLoading(true);
    try {
      const v = await modelCall<{ tags: string[] }>('registry.tags', {
        registry: selected(),
        repository: repo,
      });
      setTags(v.tags ?? []);
    } catch (error) {
      setExpandedRepo(null);
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setTagsLoading(false);
    }
  };

  const copyReference = async (repo: string, tag: string) => {
    const reference = `${selectedHost()}/${repo}:${tag}`;
    try {
      await navigator.clipboard.writeText(reference);
      props.notify(
        'success',
        props.kind === 'models'
          ? 'Reference copied — use it in a model preset'
          : 'Reference copied — use it as a runner image',
      );
    } catch {
      props.notify('danger', `Could not copy ${reference}`);
    }
  };

  const cancelImport = async (job: ImportJob) => {
    try {
      await modelCall('import.cancel', { import: job.id });
      props.notify('success', `Canceling import ${job.hf_repo}`);
      props.onChanged();
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };

  return (
    <section class="remote-card">
      <div class="model-registry-head">
        <h3>{props.kind === 'models' ? 'Registry models' : 'Registry runners'}</h3>
        <Show when={props.kind === 'models'}>
          <Button
            size="sm"
            variant="primary"
            onClick={() => setImportOpen(true)}
            disabled={!selected()}
          >
            Import from Hugging Face
          </Button>
        </Show>
      </div>
      <Show
        when={props.registries.length}
        fallback={
          <p class="ws-settings-hint">No registries registered — register one under Registries.</p>
        }
      >
        <form
          class="model-registry-toolbar"
          onSubmit={(e) => {
            e.preventDefault();
            void search(false);
          }}
        >
          <select value={selected()} onInput={(e) => setRegistryName(e.currentTarget.value)}>
            <For each={props.registries}>
              {(r) => (
                <option value={r.name}>
                  {r.name} ({r.host})
                </option>
              )}
            </For>
          </select>
          <input
            placeholder={`search ${prefix()} repositories`}
            value={q()}
            onInput={(e) => setQ(e.currentTarget.value)}
          />
          <Button size="sm" variant="secondary" icon={Search} type="submit" disabled={searching()}>
            Search
          </Button>
          <Button
            size="sm"
            variant="ghost"
            type="button"
            disabled={searching()}
            onClick={() => void search(true)}
          >
            Show all
          </Button>
        </form>
        <Show when={repos()}>
          {(list) => (
            <Show
              when={list().length}
              fallback={<p class="ws-settings-hint">No matching repositories.</p>}
            >
              <For each={list()}>
                {(repo) => (
                  <div class="model-repo-row">
                    <button
                      type="button"
                      class="model-repo-name col-mono"
                      onClick={() => void loadTags(repo)}
                    >
                      {repo}
                    </button>
                    <Show when={expandedRepo() === repo}>
                      <div class="model-tag-chips">
                        <Show when={!tagsLoading()} fallback={<span>loading tags…</span>}>
                          <Show
                            when={tags().length}
                            fallback={<span class="ws-settings-hint">no tags</span>}
                          >
                            <For each={tags()}>
                              {(tag) => (
                                <button
                                  type="button"
                                  class="model-tag-chip"
                                  title={`Copy ${selectedHost()}/${repo}:${tag}`}
                                  onClick={() => void copyReference(repo, tag)}
                                >
                                  {tag}
                                </button>
                              )}
                            </For>
                          </Show>
                        </Show>
                      </div>
                    </Show>
                  </div>
                )}
              </For>
            </Show>
          )}
        </Show>
      </Show>

      <Show when={props.imports.length}>
        <div class="model-imports">
          <h4>Imports</h4>
          <For each={props.imports}>
            {(job) => (
              <div class="model-pull-row">
                <div class="remote-machine-row">
                  <Badge tone={importTone(job.status)} dot>
                    {job.status}
                  </Badge>
                  <span class="col-mono">{job.hf_repo}</span>
                  <span class="col-mono">
                    → {props.registries.find((r) => r.name === job.registry)?.host ?? job.registry}/
                    {job.repository}:{job.tag}
                  </span>
                  <Show when={job.total_bytes > 0}>
                    <span class="col-mono">
                      {fmtBytes(job.done_bytes)} / {fmtBytes(job.total_bytes)}
                    </span>
                  </Show>
                  <Show when={importActive(job.status)}>
                    <Button size="sm" variant="ghost" onClick={() => void cancelImport(job)}>
                      Cancel
                    </Button>
                  </Show>
                </div>
                <Show when={['downloading', 'pushing'].includes(job.status) && job.total_bytes > 0}>
                  <div class="model-progress">
                    <div
                      class="model-progress-fill"
                      style={{
                        width: `${Math.min(100, (job.done_bytes / job.total_bytes) * 100).toFixed(1)}%`,
                      }}
                    />
                  </div>
                </Show>
                <Show when={job.error}>
                  <p class="ws-settings-hint model-error">{job.error}</p>
                </Show>
              </div>
            )}
          </For>
        </div>
      </Show>

      <Show when={importOpen()}>
        <HfImportModal
          registries={props.registries}
          initialRegistry={selected()}
          notify={props.notify}
          onClose={() => setImportOpen(false)}
          onStarted={() => {
            setImportOpen(false);
            props.onChanged();
          }}
        />
      </Show>
    </section>
  );
}

/// Two-step Hugging Face import modal: search the hub (or enter a repo id
/// directly), then pick files (the quant lives here) and the registry target.
function HfImportModal(props: {
  registries: ModelRegistry[];
  initialRegistry: string;
  notify: Notify;
  onClose: () => void;
  onStarted: () => void;
}) {
  const [step, setStep] = createSignal<'search' | 'files'>('search');
  const [q, setQ] = createSignal('');
  const [results, setResults] = createSignal<HfSearchResult[] | null>(null);
  const [searching, setSearching] = createSignal(false);
  const [hfRepo, setHfRepo] = createSignal('');
  const [files, setFiles] = createSignal<HfFileEntry[]>([]);
  const [filesLoading, setFilesLoading] = createSignal(false);
  const [checked, setChecked] = createSignal<Record<string, boolean>>({});
  const [filter, setFilter] = createSignal('');
  const [registryName, setRegistryName] = createSignal(props.initialRegistry);
  const [repository, setRepository] = createSignal('');
  const [tag, setTag] = createSignal('latest');
  const [busy, setBusy] = createSignal(false);

  const doSearch = async () => {
    if (!q().trim()) return;
    setSearching(true);
    try {
      const v = await modelCall<{ models: HfSearchResult[] }>('import.hf_search', {
        q: q().trim(),
      });
      setResults(v.models ?? []);
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setSearching(false);
    }
  };

  const pickRepo = async (id: string) => {
    setHfRepo(id);
    setRepository(defaultRepository(id));
    setChecked({});
    setFilter('');
    setFilesLoading(true);
    setStep('files');
    try {
      const v = await modelCall<{ files: HfFileEntry[] }>('import.hf_files', { repo: id });
      setFiles(sortHfFiles(v.files ?? []));
    } catch (error) {
      setStep('search');
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setFilesLoading(false);
    }
  };

  const visibleFiles = () => {
    const needle = filter().trim().toLowerCase();
    if (!needle) return files();
    return files().filter((f) => f.path.toLowerCase().includes(needle));
  };
  const selectedFiles = () =>
    files()
      .map((f) => f.path)
      .filter((path) => checked()[path]);

  const start = async () => {
    setBusy(true);
    try {
      await modelCall('import.start', {
        registry: registryName(),
        hf_repo: hfRepo(),
        files: selectedFiles(),
        repository: repository().trim(),
        tag: tag().trim() || 'latest',
      });
      props.notify('success', `Importing ${hfRepo()} into ${registryName()}`);
      props.onStarted();
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  };

  return (
    <div class="taskman-modal-backdrop" onClick={() => !busy() && props.onClose()}>
      <div class="taskman-modal model-hf-modal" onClick={(e) => e.stopPropagation()}>
        <h2>Import from Hugging Face</h2>
        <Show when={step() === 'search'}>
          <p class="sub">Search the hub, or enter a repo id directly.</p>
          <form
            class="model-registry-toolbar"
            onSubmit={(e) => {
              e.preventDefault();
              void doSearch();
            }}
          >
            <input
              class="model-hf-search-input"
              placeholder="search models (e.g. qwen2.5 gguf) or org/repo"
              value={q()}
              onInput={(e) => setQ(e.currentTarget.value)}
            />
            <Button
              size="sm"
              variant="secondary"
              icon={Search}
              type="submit"
              disabled={searching() || !q().trim()}
            >
              Search
            </Button>
          </form>
          <div class="model-hf-results">
            <Show when={q().includes('/')}>
              <button
                type="button"
                class="model-hf-result"
                onClick={() => void pickRepo(q().trim())}
              >
                <span class="col-mono">{q().trim()}</span>
                <span class="ws-settings-hint">use as repo id — load files</span>
              </button>
            </Show>
            <Show when={results()}>
              {(list) => (
                <Show
                  when={list().length}
                  fallback={<p class="ws-settings-hint">No models found.</p>}
                >
                  <For each={list()}>
                    {(m) => (
                      <button
                        type="button"
                        class="model-hf-result"
                        onClick={() => void pickRepo(m.id)}
                      >
                        <span class="col-mono">{m.id}</span>
                        <span class="model-hf-result-stats">
                          {fmtCount(m.downloads)} downloads · {fmtCount(m.likes)} likes
                        </span>
                      </button>
                    )}
                  </For>
                </Show>
              )}
            </Show>
          </div>
          <div class="taskman-modal-actions">
            <Button size="sm" variant="ghost" onClick={() => props.onClose()}>
              Cancel
            </Button>
          </div>
        </Show>

        <Show when={step() === 'files'}>
          <div class="model-hf-picked">
            <span class="col-mono">{hfRepo()}</span>
            <Button
              size="sm"
              variant="ghost"
              icon={ArrowLeft}
              onClick={() => setStep('search')}
              disabled={busy()}
            >
              Change
            </Button>
          </div>
          <Show when={!filesLoading()} fallback={<p class="ws-settings-hint">Loading files…</p>}>
            <input
              class="model-hf-filter"
              placeholder="filter files"
              value={filter()}
              onInput={(e) => setFilter(e.currentTarget.value)}
            />
            <div class="model-hf-files">
              <Show
                when={visibleFiles().length}
                fallback={<p class="ws-settings-hint">No matching files.</p>}
              >
                <For each={visibleFiles()}>
                  {(f) => (
                    <label class="model-hf-file-row">
                      <input
                        type="checkbox"
                        checked={!!checked()[f.path]}
                        onInput={(e) =>
                          setChecked({ ...checked(), [f.path]: e.currentTarget.checked })
                        }
                      />
                      <span class="col-mono">{f.path}</span>
                      <Show when={f.size > 0}>
                        <span class="model-hf-file-size">{fmtBytes(f.size)}</span>
                      </Show>
                    </label>
                  )}
                </For>
              </Show>
            </div>
          </Show>
          <form
            onSubmit={(e) => {
              e.preventDefault();
              void start();
            }}
          >
            <div class="pkg-form-grid">
              <label class="pkg-promote-field">
                Registry
                <select
                  value={registryName()}
                  onInput={(e) => setRegistryName(e.currentTarget.value)}
                >
                  <For each={props.registries}>
                    {(r) => (
                      <option value={r.name}>
                        {r.name} ({r.host})
                      </option>
                    )}
                  </For>
                </select>
              </label>
              <label class="pkg-promote-field">
                Repository
                <input value={repository()} onInput={(e) => setRepository(e.currentTarget.value)} />
              </label>
              <label class="pkg-promote-field">
                Tag
                <input value={tag()} onInput={(e) => setTag(e.currentTarget.value)} />
              </label>
            </div>
            <div class="taskman-modal-actions">
              <Button size="sm" variant="ghost" onClick={() => props.onClose()} disabled={busy()}>
                Cancel
              </Button>
              <Button
                size="sm"
                variant="primary"
                type="submit"
                disabled={
                  busy() || !selectedFiles().length || !repository().trim() || !registryName()
                }
              >
                {busy() ? 'Starting…' : `Start import (${selectedFiles().length})`}
              </Button>
            </div>
          </form>
        </Show>
      </div>
    </div>
  );
}

function LocalRegistriesSection(props: {
  registries: ModelRegistry[];
  assignments: RegAssignment[];
  creds: RegCred[];
  notify: Notify;
  onChanged: () => void;
}) {
  const [name, setName] = createSignal('');
  const [host, setHost] = createSignal('');
  const [insecure, setInsecure] = createSignal(false);

  const credFor = (host: string) =>
    props.assignments.find((a) => a.host === host)?.credential ?? null;

  const assignCred = async (registry: ModelRegistry, credential: string) => {
    try {
      await modelCall('regcred.assign', {
        host: registry.host,
        credential: credential || undefined,
      });
      props.notify(
        'success',
        credential
          ? `${registry.name} now authenticates with ${credential}`
          : `${registry.name} set to anonymous`,
      );
      props.onChanged();
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };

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
              <select
                class="model-row-cred"
                title="Credential used for this registry's host"
                value={credFor(registry.host) ?? ''}
                onInput={(e) => void assignCred(registry, e.currentTarget.value)}
              >
                <option value="">anonymous</option>
                <For each={props.creds}>{(c) => <option value={c.name}>{c.name}</option>}</For>
              </select>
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
