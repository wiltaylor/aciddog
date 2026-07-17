import { createSignal, For, onMount, Show } from 'solid-js';
import { RefreshCw, Trash2 } from 'lucide-solid';
import { Badge, Button } from '@forge/ui';

import { envCall } from '../../api/client';
import type { Notify } from '../taskman/notify';

interface EnvTemplate {
  name: string;
  backend: string;
  host: string;
  vnc: boolean;
  ttl_minutes?: number | null;
}
interface EnvHost {
  name: string;
  machine: string;
  docker: boolean;
  vmlab: boolean;
}
interface Environment {
  id: string;
  name: string;
  template?: string | null;
  backend: string;
  host: string;
  machine?: string | null;
  status: string;
  error?: string | null;
  owner_agent: string;
  expires_at?: number | null;
}

const statusTone = (status: string): 'success' | 'warning' | 'danger' | 'neutral' => {
  if (status === 'ready') return 'success';
  if (status === 'creating' || status === 'destroying') return 'warning';
  if (status === 'error') return 'danger';
  return 'neutral';
};

export default function EnvPanel(props: { notify: Notify }) {
  const [available, setAvailable] = createSignal(true);
  const [environments, setEnvironments] = createSignal<Environment[]>([]);
  const [templates, setTemplates] = createSignal<EnvTemplate[]>([]);
  const [hosts, setHosts] = createSignal<EnvHost[]>([]);

  const refresh = async () => {
    try {
      const [envs, tmpls, hostList] = await Promise.all([
        envCall<{ environments: Environment[] }>('env.list'),
        envCall<{ templates: EnvTemplate[] }>('template.list'),
        envCall<{ hosts: EnvHost[] }>('host.list'),
      ]);
      setEnvironments(envs.environments ?? []);
      setTemplates(tmpls.templates ?? []);
      setHosts(hostList.hosts ?? []);
      setAvailable(true);
    } catch (error) {
      setAvailable(false);
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };
  onMount(() => void refresh());

  const destroy = async (env: Environment) => {
    if (!window.confirm(`Destroy environment ${env.name}?`)) return;
    try {
      await envCall('env.destroy', { env: env.id });
      await refresh();
      props.notify('success', `Destroying ${env.name}`);
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };

  return (
    <div class="remote-settings">
      <div class="ws-settings-section-head">
        <div>
          <h2>Ephemeral environments</h2>
          <p class="ws-settings-hint">
            Docker containers and vmlab VMs spun up for agents, registered as remote-control
            machines.
          </p>
        </div>
        <Button size="sm" variant="ghost" icon={RefreshCw} onClick={() => void refresh()}>
          Refresh
        </Button>
      </div>

      <Show
        when={available()}
        fallback={<p class="ws-settings-hint">The environment daemon is not running.</p>}
      >
        <section class="remote-card">
          <h3>Live environments</h3>
          <Show
            when={environments().length}
            fallback={<p class="ws-settings-hint">No environments running.</p>}
          >
            <For each={environments()}>
              {(env) => (
                <div class="remote-machine-row">
                  <Badge tone={statusTone(env.status)} dot>
                    {env.status}
                  </Badge>
                  <strong>{env.name}</strong>
                  <Badge tone="neutral">{env.backend}</Badge>
                  <span>{env.template ?? 'custom'}</span>
                  <span>host: {env.host}</span>
                  <span>agent: {env.owner_agent}</span>
                  <span>machine: {env.machine ?? '-'}</span>
                  <Show when={env.error}>
                    <span class="ws-settings-hint">{env.error}</span>
                  </Show>
                  <Button
                    size="sm"
                    variant="ghost"
                    icon={Trash2}
                    onClick={() => void destroy(env)}
                  />
                </div>
              )}
            </For>
          </Show>
        </section>

        <section class="remote-card">
          <h3>Templates</h3>
          <Show
            when={templates().length}
            fallback={<p class="ws-settings-hint">No templates configured.</p>}
          >
            <For each={templates()}>
              {(t) => (
                <div class="remote-machine-row">
                  <strong>{t.name}</strong>
                  <Badge tone="neutral">{t.backend}</Badge>
                  <span>host: {t.host}</span>
                  <Show when={t.vnc}>
                    <Badge tone="success">vnc</Badge>
                  </Show>
                  <Show when={t.ttl_minutes}>
                    <span>ttl: {t.ttl_minutes}m</span>
                  </Show>
                </div>
              )}
            </For>
          </Show>
        </section>

        <Show when={hosts().length}>
          <section class="remote-card">
            <h3>Remote hosts</h3>
            <For each={hosts()}>
              {(h) => (
                <div class="remote-machine-row">
                  <strong>{h.name}</strong>
                  <span>machine: {h.machine}</span>
                  <Show when={h.docker}>
                    <Badge tone="neutral">docker</Badge>
                  </Show>
                  <Show when={h.vmlab}>
                    <Badge tone="neutral">vmlab</Badge>
                  </Show>
                </div>
              )}
            </For>
          </section>
        </Show>
      </Show>
    </div>
  );
}
