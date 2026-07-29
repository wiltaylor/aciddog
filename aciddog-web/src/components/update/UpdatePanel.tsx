import { createEffect, createSignal, For, on, onCleanup, onMount, Show } from 'solid-js';
import { CircleCheck, History, PackageCheck, RefreshCw, Undo2, Upload } from 'lucide-solid';

import { Badge, Button, Card, Input } from '@forge/ui';
import {
  updateConfirm,
  updateOutput,
  updateRollback,
  updateRun,
  updateStage,
  updateStatus,
} from '../../api/client';
import { stripAnsi } from '../../state/tests';
import type { BadgeTone } from '../../state/tests';
import type { UpdateRun as Run, UpdateStatusPayload } from '../../api/types';

// Poll cadence while a run is live. Deliberately polling rather than riding
// the event socket: this panel's whole subject is the bridge restarting, and
// a socket that reconnects on its own schedule would show a gap exactly where
// the interesting part is.
const LIVE_POLL_MS = 1500;
const IDLE_POLL_MS = 10_000;

function runBadge(run: Run): { label: string; tone: BadgeTone } {
  switch (run.status) {
    case 'running':
      return { label: run.phase, tone: 'info' };
    case 'succeeded':
      return { label: 'succeeded', tone: 'success' };
    case 'failed':
      return { label: 'failed', tone: 'danger' };
    case 'rolled_back':
      return { label: 'rolled back', tone: 'warning' };
  }
}

const when = (unix?: number | null) => (unix ? new Date(unix * 1000).toLocaleString() : '—');

// Settings → Update: aciddog updating itself.
//
// Two mechanisms behind one panel. "Rebuild binaries" hot-swaps aciddog's own
// binaries and restarts the bridge in place — the common case, no host
// involvement. "Container" swaps the whole image through the host-side
// updater sidecar, which is the only way to change anything the image itself
// provides (OS packages, toolchains).
//
// The panel has to stay useful across its own subject's restart: the poll
// treats a failed request as "the bridge is coming back", not as an error, and
// the run record on the server is what reports the outcome afterwards.
export default function UpdatePanel(props: {
  notify: (tone: 'success' | 'danger', text: string) => void;
}) {
  const [status, setStatus] = createSignal<UpdateStatusPayload | null>(null);
  const [loading, setLoading] = createSignal(true);
  const [busy, setBusy] = createSignal<string | null>(null);
  const [reconnecting, setReconnecting] = createSignal(false);
  const [imageRef, setImageRef] = createSignal('');
  const [log, setLog] = createSignal('');
  const [cursor, setCursor] = createSignal(0);
  const [followed, setFollowed] = createSignal<string | null>(null);

  let timer: ReturnType<typeof setTimeout> | undefined;

  // The log box is height-capped, so it has to follow the tail on its own or a
  // ten-minute build would show its first twenty lines forever. Same rule as
  // the tests page: follow while the reader is already at the bottom, and stop
  // the moment they scroll up to read something.
  let logEl: HTMLPreElement | undefined;
  let pinned = true;
  const onLogScroll = () => {
    if (!logEl) return;
    pinned = logEl.scrollTop + logEl.clientHeight >= logEl.scrollHeight - 24;
  };
  createEffect(
    on(log, () => {
      if (logEl && pinned) logEl.scrollTop = logEl.scrollHeight;
    }),
  );

  const active = () => status()?.active ?? null;
  const source = () => status()?.source;
  const updater = () => status()?.updater;
  const staged = () => updater()?.staged ?? null;

  async function refresh() {
    try {
      const next = await updateStatus();
      setStatus(next);
      setReconnecting(false);
      // Follow whatever is running; a run started from the CLI or by an agent
      // shows up here the same way one started from this panel does.
      const run = next.active;
      if (run && followed() !== run.id) {
        setFollowed(run.id);
        setLog('');
        setCursor(0);
      }
      if (followed()) await pumpOutput(followed()!);
    } catch {
      // Expected during a hot-swap: the bridge serving this request is the
      // process being replaced.
      setReconnecting(true);
    } finally {
      setLoading(false);
    }
  }

  async function pumpOutput(run: string) {
    try {
      const chunk = await updateOutput(run, cursor());
      if (chunk.done) {
        setLog(stripAnsi(chunk.data));
      } else if (chunk.data) {
        setLog((prev) => prev + stripAnsi(chunk.data));
      }
      setCursor(chunk.cursor);
    } catch {
      /* same restart window as above */
    }
  }

  function schedule() {
    clearTimeout(timer);
    timer = setTimeout(
      () => {
        void refresh().then(schedule);
      },
      active() || reconnecting() ? LIVE_POLL_MS : IDLE_POLL_MS,
    );
  }

  onMount(() => {
    void refresh().then(schedule);
  });
  onCleanup(() => clearTimeout(timer));

  async function act(label: string, fn: () => Promise<unknown>, ok: string) {
    setBusy(label);
    try {
      await fn();
      props.notify('success', ok);
      await refresh();
      schedule();
    } catch (e) {
      props.notify('danger', e instanceof Error ? e.message : String(e));
    } finally {
      setBusy(null);
    }
  }

  const dirty = () => source()?.dirty === true;
  const canBuild = () => !busy() && !active() && (source()?.available ?? false) && !dirty();

  return (
    <div class="settings-section">
      <h2>Update</h2>
      <p class="sub">
        aciddog updating itself. <b>Rebuild binaries</b> builds this instance's own binaries from
        the source checkout below and restarts the bridge and task daemon in place — the container
        keeps running and nothing on the host changes. <b>Container</b> replaces the whole image,
        which is the only way to pick up OS or toolchain changes. Either way the update is
        attributed and audited, and either way there is an automatic way back if the new build does
        not come up.
      </p>

      <Show when={status()?.draining}>
        <p class="sub">
          <Badge tone="warning" dot>
            draining
          </Badge>{' '}
          Ticket pickup is paused while the update completes. Dispatches that arrive now are
          replayed afterwards.
        </p>
      </Show>
      <Show when={reconnecting()}>
        <p class="sub">
          <Badge tone="info" dot>
            reconnecting
          </Badge>{' '}
          The bridge is restarting. This panel reconnects on its own and reports the outcome.
        </p>
      </Show>

      <Card
        title="Binaries"
        padded={false}
        action={
          <span class="plug-actions">
            <Button
              size="sm"
              variant="ghost"
              icon={RefreshCw}
              disabled={busy() !== null || loading()}
              onClick={() => void refresh()}
            >
              Refresh
            </Button>
            <Show when={status()?.binaries.previous}>
              <Button
                size="sm"
                variant="ghost"
                icon={Undo2}
                disabled={busy() !== null || active() !== null}
                title="Flip back to the previously installed binary set and restart"
                onClick={() =>
                  void act(
                    'rollback-binaries',
                    () => updateRollback('binaries'),
                    'Rolling back to the previous binaries',
                  )
                }
              >
                {busy() === 'rollback-binaries' ? 'Rolling back…' : 'Roll back'}
              </Button>
            </Show>
            <Button
              size="sm"
              icon={PackageCheck}
              disabled={!canBuild()}
              title={
                dirty()
                  ? 'The source checkout has uncommitted changes — commit or clean them first'
                  : 'Build and hot-swap this instance’s binaries'
              }
              onClick={() =>
                void act(
                  'run-binaries',
                  () => updateRun('binaries'),
                  'Build started — the bridge will restart when it finishes',
                )
              }
            >
              {busy() === 'run-binaries' ? 'Starting…' : 'Rebuild binaries'}
            </Button>
          </span>
        }
      >
        <Show when={!loading()} fallback={<p class="sub plug-busy">Reading update status…</p>}>
          <table class="ftable">
            <tbody>
              <tr>
                <td>Source checkout</td>
                <td class="col-mono">{source()?.path}</td>
              </tr>
              <Show
                when={source()?.available}
                fallback={
                  <tr>
                    <td>Status</td>
                    <td>
                      <Badge tone="danger" dot>
                        unavailable
                      </Badge>{' '}
                      {source()?.error}
                    </td>
                  </tr>
                }
              >
                <tr>
                  <td>Commit</td>
                  <td class="col-mono">
                    {source()?.commit} {source()?.commit_subject}
                  </td>
                </tr>
                <tr>
                  <td>Branch</td>
                  <td class="col-mono">
                    {source()?.branch}
                    <Show when={dirty()}>
                      {' '}
                      <Badge tone="warning" dot>
                        uncommitted changes — a build is refused
                      </Badge>
                    </Show>
                  </td>
                </tr>
              </Show>
              <tr>
                <td>Installed set</td>
                <td class="col-mono">
                  <Show
                    when={status()?.binaries.current}
                    fallback="none — the image’s own binaries are running"
                  >
                    {status()?.binaries.current?.manifest?.commit ?? 'no manifest'}{' '}
                    {status()?.binaries.current?.manifest?.commit_subject ?? ''}
                  </Show>
                </td>
              </tr>
              <tr>
                <td>Previous set</td>
                <td class="col-mono">{status()?.binaries.previous?.manifest?.commit ?? '—'}</td>
              </tr>
              <Show when={status() && !status()!.binaries.helper_installed}>
                <tr>
                  <td>Restart helper</td>
                  <td>
                    <Badge tone="danger" dot>
                      missing
                    </Badge>{' '}
                    A hot-swap has no safe way back without it — it is shipped by the image, so this
                    instance needs a container update first.
                  </td>
                </tr>
              </Show>
            </tbody>
          </table>
        </Show>
      </Card>

      <Card title="Container">
        <Show
          when={updater()?.installed}
          fallback={
            <p class="sub">
              The updater sidecar is not installed, so the container cannot be swapped from here. It
              holds the host docker socket and therefore cannot install itself — run this on the
              host:
              <br />
              <span class="col-mono">{updater()?.bootstrap}</span>
            </p>
          }
        >
          <Show when={updater()?.error}>
            <p class="sub">
              <Badge tone="danger" dot>
                updater error
              </Badge>{' '}
              {updater()?.error}
            </p>
          </Show>
          <table class="ftable">
            <tbody>
              <tr>
                <td>Running image</td>
                <td class="col-mono">{updater()?.running?.reference ?? updater()?.pin}</td>
              </tr>
              <tr>
                <td>Previous pin</td>
                <td class="col-mono">{updater()?.previous_pin ?? '—'}</td>
              </tr>
              <tr>
                <td>Allowed repositories</td>
                <td class="col-mono">{(updater()?.allowlist ?? []).join(', ')}</td>
              </tr>
              <tr>
                <td>Staged candidate</td>
                <td class="col-mono">
                  <Show when={staged()} fallback="nothing staged">
                    {staged()?.image_ref}{' '}
                    <Badge tone={staged()?.preflight_ok ? 'success' : 'danger'} dot>
                      {staged()?.preflight_ok ? 'preflight passed' : 'preflight failed'}
                    </Badge>
                  </Show>
                </td>
              </tr>
              <Show when={updater()?.pending}>
                <tr>
                  <td>Awaiting confirmation</td>
                  <td>
                    <Badge tone="warning" dot>
                      {updater()?.pending?.pin}
                    </Badge>{' '}
                    reverts automatically at {when(updater()?.pending?.deadline)} unless confirmed.
                  </td>
                </tr>
              </Show>
            </tbody>
          </table>

          <Show when={staged()?.preflight_report}>
            <pre class="update-log">{staged()?.preflight_report}</pre>
          </Show>

          <div class="plug-actions" style={{ 'margin-top': '0.75rem' }}>
            <Input
              placeholder="ghcr.io/wiltaylor/aciddog-web:abc1234"
              value={imageRef()}
              onInput={(e) => setImageRef(e.currentTarget.value)}
            />
            <Button
              size="sm"
              variant="ghost"
              icon={Upload}
              disabled={busy() !== null || !imageRef().trim()}
              title="Boot this image in the inner docker daemon, check it, and stage it"
              onClick={() => {
                // Read the signal in the handler, not inside the async body:
                // the value staged must be the one the operator saw.
                const candidate = imageRef().trim();
                void act(
                  'stage',
                  () => updateStage(candidate),
                  'Preflight started — its result appears below',
                );
              }}
            >
              {busy() === 'stage' ? 'Starting…' : 'Preflight & stage'}
            </Button>
            <Button
              size="sm"
              disabled={busy() !== null || active() !== null || !staged()?.preflight_ok}
              title={
                staged()?.preflight_ok
                  ? 'Drain ticket pickup and recreate the container on the staged image'
                  : 'Stage a candidate that passes preflight first'
              }
              onClick={() =>
                void act(
                  'run-image',
                  () => updateRun('image'),
                  'Update started — the container will be replaced',
                )
              }
            >
              {busy() === 'run-image' ? 'Starting…' : 'Update now'}
            </Button>
            <Show when={updater()?.pending}>
              <Button
                size="sm"
                variant="ghost"
                icon={CircleCheck}
                disabled={busy() !== null}
                title="Keep the running image (the new bridge normally confirms itself on boot)"
                onClick={() => void act('confirm', () => updateConfirm(), 'Image confirmed')}
              >
                Confirm
              </Button>
            </Show>
            <Show when={updater()?.previous_pin}>
              <Button
                size="sm"
                variant="ghost"
                icon={Undo2}
                disabled={busy() !== null || active() !== null}
                onClick={() =>
                  void act(
                    'rollback-image',
                    () => updateRollback('image'),
                    'Rolling back to the previous image',
                  )
                }
              >
                {busy() === 'rollback-image' ? 'Rolling back…' : 'Roll back'}
              </Button>
            </Show>
          </div>
        </Show>
      </Card>

      <Show when={followed()}>
        <Card title={`Run ${followed()}`}>
          <pre class="update-log" ref={logEl} onScroll={onLogScroll}>
            {log() || 'waiting for output…'}
          </pre>
        </Card>
      </Show>

      <Card title="History" padded={false} action={<History size={14} strokeWidth={1.5} />}>
        <Show
          when={(status()?.runs.length ?? 0) > 0}
          fallback={<p class="sub plug-busy">No updates have been run on this instance yet.</p>}
        >
          <table class="ftable">
            <thead>
              <tr>
                <th>Run</th>
                <th>Kind</th>
                <th>Status</th>
                <th>Requested by</th>
                <th>Target</th>
                <th>Started</th>
              </tr>
            </thead>
            <tbody>
              <For each={status()?.runs ?? []}>
                {(run) => (
                  <tr>
                    <td class="col-mono">
                      <a onClick={() => (setFollowed(run.id), setLog(''), setCursor(0))}>
                        {run.id}
                      </a>
                    </td>
                    <td>
                      {run.kind}
                      {run.rollback ? ' (rollback)' : ''}
                    </td>
                    <td>
                      <Badge tone={runBadge(run).tone} dot>
                        {runBadge(run).label}
                      </Badge>
                    </td>
                    <td class="col-mono">
                      {run.actor.kind === 'agent' ? `agent ${run.actor.id}` : 'user'}
                    </td>
                    <td class="col-mono">{run.commit ?? run.to_ref ?? '—'}</td>
                    <td>{when(run.started_at)}</td>
                  </tr>
                )}
              </For>
            </tbody>
          </table>
        </Show>
      </Card>
    </div>
  );
}
