import { createMemo, For, onMount, Show } from 'solid-js';
import { Gauge } from 'lucide-solid';

import { startUsagePolling, usageAvailable, usageReports } from '../../state/subman';

// Topbar at-a-glance subscription usage: one segment per active account with
// a usage report, showing its tightest window (usually the 5h one). Clicking
// opens Settings → Subscriptions. Hidden when subman is absent or nothing is
// configured.
export default function UsagePill(props: { onOpen: () => void }) {
  onMount(() => startUsagePolling());

  const segments = createMemo(() =>
    usageReports()
      .filter((r) => r.active && r.ok && r.windows.length > 0)
      .map((r) => {
        const w = r.windows.reduce((a, b) => (b.used_pct > a.used_pct ? b : a));
        return { provider: r.provider, name: r.name, window: w };
      }),
  );

  // Below 1200px the segments are hidden so the topbar fits the viewport
  // (t-39aca3f1ff06), so the tightest segment's tone rides on the pill itself
  // and colours the Gauge icon — without it the collapse would drop the only
  // near-cap signal, not just the digits. Same thresholds as the segments.
  const tightest = createMemo(() =>
    segments().reduce((worst, s) => Math.max(worst, s.window.used_pct), 0),
  );

  const title = createMemo(() =>
    usageReports()
      .filter((r) => r.active)
      .map((r) =>
        r.ok
          ? `${r.provider}/${r.name}: ${r.windows
              .map((w) => `${w.label} ${Math.round(w.used_pct)}% used`)
              .join(', ')}`
          : `${r.provider}/${r.name}: ${r.error ?? 'unavailable'}`,
      )
      .join('\n'),
  );

  return (
    <Show when={usageAvailable() && segments().length > 0}>
      <button
        class="conn-status usage-pill"
        classList={{
          'is-warning': tightest() >= 70 && tightest() < 90,
          'is-danger': tightest() >= 90,
        }}
        title={title()}
        onClick={() => props.onOpen()}
      >
        <Gauge size={16} strokeWidth={1.5} />
        <For each={segments()}>
          {(s) => (
            <span
              class="usage-pill-seg col-mono"
              classList={{
                'is-warning': s.window.used_pct >= 70 && s.window.used_pct < 90,
                'is-danger': s.window.used_pct >= 90,
              }}
            >
              {s.provider} {Math.round(s.window.used_pct)}%
            </span>
          )}
        </For>
      </button>
    </Show>
  );
}
