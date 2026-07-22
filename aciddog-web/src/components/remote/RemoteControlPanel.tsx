import { createSignal, For, onMount, Show } from 'solid-js';
import { Check, Copy, Download, Eye, Plus, RefreshCw, Trash2 } from 'lucide-solid';
import { Badge, Button, Input } from '@forge/ui';

import { installEndpointSsh, remoteControlCall } from '../../api/client';
import type { RemoteMachine } from '../../api/types';
import type { Notify } from '../taskman/notify';
import TranscriptViewer, { type TranscriptListItem } from './TranscriptViewer';

interface Info {
  locked: boolean;
  /** Why the daemon runs locked despite a configured master key. */
  key_error?: string | null;
  fingerprint?: string | null;
  public_key?: string;
}
export default function RemoteControlPanel(props: { notify: Notify }) {
  const [info, setInfo] = createSignal<Info | null>(null);
  const [machines, setMachines] = createSignal<RemoteMachine[]>([]);
  const [transcripts, setTranscripts] = createSignal<TranscriptListItem[]>([]);
  const [transcriptView, setTranscriptView] = createSignal<{
    item: TranscriptListItem;
    content: string;
  } | null>(null);
  const [transcriptLoading, setTranscriptLoading] = createSignal<string | null>(null);
  const [pairCode, setPairCode] = createSignal('');
  const [approveName, setApproveName] = createSignal('');
  const [busy, setBusy] = createSignal(false);
  const [ssh, setSsh] = createSignal({
    name: '',
    host: '',
    port: '22',
    username: '',
    hostKey: '',
    authKind: 'key',
    privateKey: '',
    password: '',
    passphrase: '',
    elevationProfile: '',
    elevationSecret: '',
    enableCommand: 'enable',
    enablePrompt: '(?i)password[: ]',
    enableSuccess: '',
    blocked: '',
  });
  const [sshInstall, setSshInstall] = createSignal({
    name: '',
    host: '',
    port: '22',
    username: '',
    password: '',
    hostKey: '',
  });
  const [installBusy, setInstallBusy] = createSignal(false);
  const [installOutput, setInstallOutput] = createSignal('');

  const refresh = async () => {
    try {
      setInfo(await remoteControlCall<Info>('info'));
      setMachines(
        (await remoteControlCall<{ machines: RemoteMachine[] }>('machine.list')).machines,
      );
      setTranscripts(
        (await remoteControlCall<{ transcripts: TranscriptListItem[] }>('transcript.list'))
          .transcripts,
      );
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };
  onMount(() => void refresh());

  const createPairing = async () => {
    setBusy(true);
    try {
      const url = new URL('/api/remote-control/connect', window.location.href);
      url.protocol = url.protocol === 'https:' ? 'wss:' : 'ws:';
      const result = await remoteControlCall<{ code: string }>('pair.create', {
        url: url.toString(),
      });
      setPairCode(result.code);
      await navigator.clipboard.writeText(result.code).catch(() => {});
      props.notify('success', 'Pairing code created and copied');
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  };
  const approve = async () => {
    await remoteControlCall('pair.approve', { machine: approveName().trim() });
    setApproveName('');
    await refresh();
    props.notify('success', 'Endpoint approved');
  };
  const addSsh = async () => {
    const value = ssh();
    // No approved host key yet: probe and confirm the fingerprint inline
    // so the form works without the separate probe step.
    let hostKey = value.hostKey.trim();
    if (!hostKey) {
      const key = await probeHostKey(value.host.trim(), Number(value.port));
      if (!key) return;
      hostKey = key;
      setSsh({ ...ssh(), hostKey: key });
    }
    setBusy(true);
    try {
      await remoteControlCall('machine.add_ssh', {
        name: value.name.trim(),
        display_name: value.name.trim(),
        ssh: {
          host: value.host.trim(),
          port: Number(value.port),
          username: value.username.trim(),
          host_key: hostKey,
          auth_kind: value.authKind,
          elevation_profile: value.elevationProfile || null,
          enable_command: value.enableCommand || null,
          enable_prompt: value.enablePrompt || null,
          enable_success: value.enableSuccess || null,
        },
        private_key: value.privateKey,
        password: value.password,
        passphrase: value.passphrase,
        elevation_secret: value.elevationSecret,
        blocked_commands: value.blocked
          .split('\n')
          .map((v) => v.trim())
          .filter(Boolean),
      });
      setSsh({
        name: '',
        host: '',
        port: '22',
        username: '',
        hostKey: '',
        authKind: 'key',
        privateKey: '',
        password: '',
        passphrase: '',
        elevationProfile: '',
        elevationSecret: '',
        enableCommand: 'enable',
        enablePrompt: '(?i)password[: ]',
        enableSuccess: '',
        blocked: '',
      });
      await refresh();
      props.notify('success', 'SSH machine registered');
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setBusy(false);
    }
  };
  const probeHostKey = async (host: string, port: number): Promise<string | null> => {
    const result = await remoteControlCall<{ keys: { key: string; fingerprint: string }[] }>(
      'machine.probe_ssh',
      { host, port },
    );
    if (!result.keys.length) throw new Error('The host returned no SSH host keys');
    const selected = result.keys[0];
    return window.confirm(`Trust SSH host key ${selected.fingerprint}?`) ? selected.key : null;
  };
  const probeSsh = async () => {
    const value = ssh();
    try {
      const key = await probeHostKey(value.host.trim(), Number(value.port));
      if (key) setSsh({ ...ssh(), hostKey: key });
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };
  const probeInstallSsh = async () => {
    const value = sshInstall();
    try {
      const key = await probeHostKey(value.host.trim(), Number(value.port));
      if (key) setSshInstall({ ...sshInstall(), hostKey: key });
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };
  const runInstall = async () => {
    const value = sshInstall();
    let hostKey = value.hostKey.trim();
    if (!hostKey) {
      const key = await probeHostKey(value.host.trim(), Number(value.port));
      if (!key) return;
      hostKey = key;
      setSshInstall({ ...sshInstall(), hostKey: key });
    }
    setInstallBusy(true);
    setInstallOutput('');
    try {
      const result = await installEndpointSsh({
        name: value.name.trim(),
        host: value.host.trim(),
        port: Number(value.port),
        username: value.username.trim(),
        password: value.password,
        host_key: hostKey,
      });
      setInstallOutput(result.output_tail);
      if (result.paired) {
        setSshInstall({ ...sshInstall(), password: '' });
        await refresh();
        props.notify('success', 'Endpoint installed and approved');
      } else {
        props.notify('danger', 'Install finished but the endpoint did not pair');
      }
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setInstallBusy(false);
    }
  };
  const installCommand = () =>
    `sh -c 'curl -fsSL "${window.location.origin}/api/remote-control/endpoint-binary/$(uname -m)?code=${pairCode()}" -o aciddog-remote-control && chmod +x aciddog-remote-control && ./aciddog-remote-control endpoint pair "${pairCode()}" --name "$(hostname)" && sudo ./aciddog-remote-control endpoint install-service'`;
  const readTranscript = (id: string) =>
    remoteControlCall<{ content: string }>('transcript.read', { id });
  const saveTranscript = (item: TranscriptListItem, content: string) => {
    const blob = new Blob([content], { type: 'application/x-ndjson' });
    const url = URL.createObjectURL(blob);
    const link = document.createElement('a');
    link.href = url;
    link.download = `aciddog-transcript-${item.id}.jsonl`;
    document.body.append(link);
    link.click();
    link.remove();
    window.setTimeout(() => URL.revokeObjectURL(url), 0);
  };
  const viewTranscript = async (item: TranscriptListItem) => {
    setTranscriptLoading(item.id);
    try {
      const result = await readTranscript(item.id);
      setTranscriptView({ item, content: result.content });
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    } finally {
      setTranscriptLoading(null);
    }
  };
  const downloadTranscript = async (item: TranscriptListItem) => {
    try {
      const loaded = transcriptView();
      const content =
        loaded?.item.id === item.id ? loaded.content : (await readTranscript(item.id)).content;
      saveTranscript(item, content);
    } catch (error) {
      props.notify('danger', error instanceof Error ? error.message : String(error));
    }
  };

  return (
    <div class="remote-settings">
      <div class="ws-settings-section-head">
        <div>
          <h2>Remote control</h2>
          <p class="ws-settings-hint">Encrypted native endpoints and daemon-owned SSH sessions.</p>
        </div>
        <Button size="sm" variant="ghost" icon={RefreshCw} onClick={() => void refresh()}>
          Refresh
        </Button>
      </div>
      <Show when={info()}>
        {(current) => (
          <div class="remote-status">
            <Badge tone={current().locked ? 'danger' : 'success'} dot>
              {current().locked ? 'Locked' : 'Ready'}
            </Badge>
            <code>
              {current().fingerprint ||
                (current().key_error
                  ? `Invalid ACIDDOG_REMOTE_MASTER_KEY: ${current().key_error}`
                  : 'Configure ACIDDOG_REMOTE_MASTER_KEY_FILE')}
            </code>
          </div>
        )}
      </Show>

      <section class="remote-card">
        <h3>Native endpoint pairing</h3>
        <div class="remote-actions">
          <Button
            size="sm"
            disabled={busy() || info()?.locked}
            onClick={() => void createPairing()}
          >
            <Plus size={13} /> Create pairing code
          </Button>
          <Input
            label="Approve pending machine"
            value={approveName()}
            onInput={(e: InputEvent & { currentTarget: HTMLInputElement }) =>
              setApproveName(e.currentTarget.value)
            }
          />
          <Button
            size="sm"
            variant="secondary"
            disabled={!approveName().trim()}
            onClick={() => void approve()}
          >
            <Check size={13} /> Approve
          </Button>
        </div>
        <Show when={pairCode()}>
          <div class="remote-pair-code">
            <code>{pairCode()}</code>
            <Button
              size="sm"
              variant="ghost"
              icon={Copy}
              onClick={() => void navigator.clipboard.writeText(pairCode())}
            >
              Copy
            </Button>
          </div>
          <div class="remote-pair-code">
            <code>{installCommand()}</code>
            <Button
              size="sm"
              variant="ghost"
              icon={Copy}
              onClick={() => void navigator.clipboard.writeText(installCommand())}
            >
              Copy
            </Button>
          </div>
          <p class="ws-settings-hint">
            Run on the new machine: downloads the endpoint for its architecture, pairs it, and
            installs a systemd service that reconnects on boot. Drop the `sudo` for a user-scope
            service.
          </p>
        </Show>
      </section>

      <section class="remote-card">
        <h3>Registered machines</h3>
        <Show
          when={machines().length}
          fallback={<p class="ws-settings-hint">No machines registered.</p>}
        >
          <For each={machines()}>
            {(machine) => (
              <div class="remote-machine-row">
                <Badge
                  tone={machine.online ? 'success' : machine.approved ? 'neutral' : 'warning'}
                  dot
                >
                  {machine.online ? 'online' : machine.approved ? 'offline' : 'pending'}
                </Badge>
                <strong>{machine.name}</strong>
                <Badge tone="neutral">{machine.kind}</Badge>
                <Show when={machine.elevation_online}>
                  <Badge tone="success">elevation ready</Badge>
                </Show>
                <span>
                  {machine.last_seen_at
                    ? new Date(machine.last_seen_at).toLocaleString()
                    : 'never connected'}
                </span>
                <Show when={machine.kind === 'native' && machine.approved && !machine.online}>
                  <Button
                    size="sm"
                    variant="secondary"
                    onClick={() => {
                      const url = window.prompt(
                        'Listening endpoint WebSocket URL',
                        'ws://host:8791',
                      );
                      if (url)
                        void remoteControlCall('machine.connect', {
                          machine: machine.name,
                          url,
                        }).then(refresh);
                    }}
                  >
                    Connect out
                  </Button>
                </Show>
                <Button
                  size="sm"
                  variant="ghost"
                  icon={Trash2}
                  onClick={() => {
                    if (window.confirm(`Delete ${machine.name}?`))
                      void remoteControlCall('machine.delete', { machine: machine.name }).then(
                        refresh,
                      );
                  }}
                />
              </div>
            )}
          </For>
        </Show>
      </section>

      <section class="remote-card">
        <h3>Add SSH machine</h3>
        <div class="remote-form-grid">
          <Input
            label="Machine slug"
            value={ssh().name}
            onInput={(e: InputEvent & { currentTarget: HTMLInputElement }) =>
              setSsh({ ...ssh(), name: e.currentTarget.value })
            }
          />
          <Input
            label="Host"
            value={ssh().host}
            onInput={(e: InputEvent & { currentTarget: HTMLInputElement }) =>
              setSsh({ ...ssh(), host: e.currentTarget.value })
            }
          />
          <Input
            label="Port"
            value={ssh().port}
            onInput={(e: InputEvent & { currentTarget: HTMLInputElement }) =>
              setSsh({ ...ssh(), port: e.currentTarget.value })
            }
          />
          <Input
            label="Username"
            value={ssh().username}
            onInput={(e: InputEvent & { currentTarget: HTMLInputElement }) =>
              setSsh({ ...ssh(), username: e.currentTarget.value })
            }
          />
          <label class="agent-def-field">
            <span>Authentication</span>
            <select
              class="agent-def-select"
              value={ssh().authKind}
              onInput={(e) => setSsh({ ...ssh(), authKind: e.currentTarget.value })}
            >
              <option value="key">Private key</option>
              <option value="password">Password</option>
            </select>
          </label>
          <label class="agent-def-field">
            <span>Elevation</span>
            <select
              class="agent-def-select"
              value={ssh().elevationProfile}
              onInput={(e) => setSsh({ ...ssh(), elevationProfile: e.currentTarget.value })}
            >
              <option value="">None</option>
              <option value="sudo">sudo</option>
              <option value="enable">enable</option>
            </select>
          </label>
        </div>
        <div class="remote-actions">
          <label class="agent-def-field">
            <span>Approved host key — leave empty to probe &amp; approve on save</span>
            <textarea
              rows={2}
              value={ssh().hostKey}
              onInput={(e) => setSsh({ ...ssh(), hostKey: e.currentTarget.value })}
            />
          </label>
          <Button
            size="sm"
            variant="secondary"
            disabled={!ssh().host}
            onClick={() => void probeSsh()}
          >
            Probe & approve fingerprint
          </Button>
        </div>
        <Show when={ssh().authKind === 'key'}>
          <label class="agent-def-field">
            <span>Private key</span>
            <textarea
              rows={5}
              value={ssh().privateKey}
              onInput={(e) => setSsh({ ...ssh(), privateKey: e.currentTarget.value })}
            />
          </label>
          <Input
            label="Private-key passphrase (optional)"
            type="password"
            value={ssh().passphrase}
            onInput={(e: InputEvent & { currentTarget: HTMLInputElement }) =>
              setSsh({ ...ssh(), passphrase: e.currentTarget.value })
            }
          />
        </Show>
        <Show when={ssh().authKind === 'password'}>
          <Input
            label="SSH password"
            type="password"
            value={ssh().password}
            onInput={(e: InputEvent & { currentTarget: HTMLInputElement }) =>
              setSsh({ ...ssh(), password: e.currentTarget.value })
            }
          />
        </Show>
        <Show when={ssh().elevationProfile}>
          <Input
            label={ssh().elevationProfile === 'sudo' ? 'sudo password' : 'enable password'}
            type="password"
            value={ssh().elevationSecret}
            onInput={(e: InputEvent & { currentTarget: HTMLInputElement }) =>
              setSsh({ ...ssh(), elevationSecret: e.currentTarget.value })
            }
          />
        </Show>
        <Show when={ssh().elevationProfile === 'enable'}>
          <div class="remote-form-grid">
            <Input
              label="Enable command"
              value={ssh().enableCommand}
              onInput={(e: InputEvent & { currentTarget: HTMLInputElement }) =>
                setSsh({ ...ssh(), enableCommand: e.currentTarget.value })
              }
            />
            <Input
              label="Password prompt regex"
              value={ssh().enablePrompt}
              onInput={(e: InputEvent & { currentTarget: HTMLInputElement }) =>
                setSsh({ ...ssh(), enablePrompt: e.currentTarget.value })
              }
            />
            <Input
              label="Success prompt regex (optional)"
              value={ssh().enableSuccess}
              onInput={(e: InputEvent & { currentTarget: HTMLInputElement }) =>
                setSsh({ ...ssh(), enableSuccess: e.currentTarget.value })
              }
            />
          </div>
        </Show>
        <label class="agent-def-field">
          <span>Machine-wide blocked regexes (one per line)</span>
          <textarea
            rows={3}
            value={ssh().blocked}
            onInput={(e) => setSsh({ ...ssh(), blocked: e.currentTarget.value })}
          />
        </label>
        <Button disabled={busy() || !ssh().name || !ssh().host} onClick={() => void addSsh()}>
          Save SSH machine
        </Button>
      </section>

      <section class="remote-card">
        <h3>Install endpoint over SSH</h3>
        <p class="ws-settings-hint">
          Push-install a native endpoint onto a Linux machine (x86_64 or aarch64) you can reach over
          SSH with a password: it downloads the binary, pairs, installs the systemd service, and
          approves the machine. The password is used once and never stored.
        </p>
        <div class="remote-form-grid">
          <Input
            label="Machine slug"
            value={sshInstall().name}
            onInput={(e: InputEvent & { currentTarget: HTMLInputElement }) =>
              setSshInstall({ ...sshInstall(), name: e.currentTarget.value })
            }
          />
          <Input
            label="Host"
            value={sshInstall().host}
            onInput={(e: InputEvent & { currentTarget: HTMLInputElement }) =>
              setSshInstall({ ...sshInstall(), host: e.currentTarget.value })
            }
          />
          <Input
            label="Port"
            value={sshInstall().port}
            onInput={(e: InputEvent & { currentTarget: HTMLInputElement }) =>
              setSshInstall({ ...sshInstall(), port: e.currentTarget.value })
            }
          />
          <Input
            label="Username"
            value={sshInstall().username}
            onInput={(e: InputEvent & { currentTarget: HTMLInputElement }) =>
              setSshInstall({ ...sshInstall(), username: e.currentTarget.value })
            }
          />
          <Input
            label="SSH password"
            type="password"
            value={sshInstall().password}
            onInput={(e: InputEvent & { currentTarget: HTMLInputElement }) =>
              setSshInstall({ ...sshInstall(), password: e.currentTarget.value })
            }
          />
        </div>
        <div class="remote-actions">
          <label class="agent-def-field">
            <span>Approved host key — leave empty to probe &amp; approve on save</span>
            <textarea
              rows={2}
              value={sshInstall().hostKey}
              onInput={(e) => setSshInstall({ ...sshInstall(), hostKey: e.currentTarget.value })}
            />
          </label>
          <Button
            size="sm"
            variant="secondary"
            disabled={!sshInstall().host}
            onClick={() => void probeInstallSsh()}
          >
            Probe & approve fingerprint
          </Button>
        </div>
        <Button
          disabled={
            installBusy() ||
            info()?.locked ||
            !sshInstall().name ||
            !sshInstall().host ||
            !sshInstall().username ||
            !sshInstall().password
          }
          onClick={() => void runInstall()}
        >
          {installBusy() ? 'Installing…' : 'Install endpoint'}
        </Button>
        <Show when={installOutput()}>
          <pre class="remote-install-output">{installOutput()}</pre>
        </Show>
      </section>

      <section class="remote-card">
        <h3>Transcripts</h3>
        <Show
          when={transcripts().length}
          fallback={<p class="ws-settings-hint">No completed or active shell transcripts.</p>}
        >
          <For each={transcripts()}>
            {(item) => (
              <div class="remote-machine-row">
                <code>{item.id}</code>
                <span>{item.bytes.toLocaleString()} bytes</span>
                <Button
                  size="sm"
                  variant="secondary"
                  icon={Eye}
                  disabled={transcriptLoading() === item.id}
                  onClick={() => void viewTranscript(item)}
                >
                  View
                </Button>
                <Button
                  size="sm"
                  variant="ghost"
                  icon={Download}
                  onClick={() => void downloadTranscript(item)}
                >
                  Download
                </Button>
                <Button
                  size="sm"
                  variant="ghost"
                  icon={Trash2}
                  onClick={() => {
                    if (window.confirm(`Delete transcript ${item.id}?`)) {
                      void remoteControlCall('transcript.delete', { id: item.id }).then(refresh);
                    }
                  }}
                />
              </div>
            )}
          </For>
        </Show>
      </section>
      <Show when={transcriptView()}>
        {(loaded) => (
          <TranscriptViewer
            item={loaded().item}
            content={loaded().content}
            onClose={() => setTranscriptView(null)}
            onDownload={() => saveTranscript(loaded().item, loaded().content)}
          />
        )}
      </Show>
    </div>
  );
}
