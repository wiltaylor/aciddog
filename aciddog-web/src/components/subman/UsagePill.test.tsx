/* The near-cap tone on the pill itself (t-39aca3f1ff06).
 *
 * Below 1200px the topbar hides `.usage-pill-seg` so the bar's content minimum
 * fits the viewport, and the digits are where the is-warning / is-danger colour
 * used to live — so the pill has to carry that tone for the CSS to paint the
 * surviving Gauge icon with it. That is a behaviour of this component, not of
 * the stylesheet: `src/css-cascade.test.tsx` proves `.usage-pill.is-danger`
 * still wins `color` inside the band, and this proves the class gets emitted in
 * the first place. Neither gate can see the other's half.
 */

import { render } from 'solid-js/web';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { SubmanUsageReport, SubmanUsageWindow } from '../../api/types';

// The pill reads the shared usage store and starts its 5-minute interval in
// onMount; stub both so the test states the reports outright and no timer or
// bridge call outlives it.
const { store } = vi.hoisted(() => ({
  store: { reports: [] as SubmanUsageReport[], startUsagePolling: vi.fn() },
}));

vi.mock('../../state/subman', () => ({
  startUsagePolling: store.startUsagePolling,
  usageAvailable: () => true,
  usageReports: () => store.reports,
}));

import UsagePill from './UsagePill';

let dispose: (() => void) | undefined;

const window_ = (label: string, used_pct: number): SubmanUsageWindow => ({
  label,
  used_pct,
  resets_at: null,
});

const report = (over: Partial<SubmanUsageReport> = {}): SubmanUsageReport => ({
  provider: 'claude',
  name: 'work',
  active: true,
  ok: true,
  plan: null,
  windows: [window_('5h', 10)],
  error: null,
  fetched_at: '',
  ...over,
});

function mount(reports: SubmanUsageReport[]) {
  store.reports = reports;
  const host = document.createElement('div');
  document.body.append(host);
  dispose = render(() => <UsagePill onOpen={vi.fn()} />, host);
  return host;
}

const pill = (host: HTMLElement) => host.querySelector<HTMLElement>('button.usage-pill');

afterEach(() => {
  dispose?.();
  dispose = undefined;
  document.body.replaceChildren();
  store.reports = [];
  vi.clearAllMocks();
});

describe('UsagePill near-cap tone', () => {
  it('leaves the pill untoned below the warning threshold', () => {
    const host = mount([report({ windows: [window_('5h', 69)] })]);
    expect(pill(host)!.className).toBe('conn-status usage-pill');
  });

  it('tones the pill from the tightest window of the tightest account', () => {
    const host = mount([
      report({ name: 'work', windows: [window_('5h', 12), window_('7d', 71)] }),
      report({ provider: 'openai', name: 'alt', windows: [window_('5h', 40)] }),
    ]);
    expect(pill(host)!.classList.contains('is-warning')).toBe(true);
    expect(pill(host)!.classList.contains('is-danger')).toBe(false);
  });

  it('escalates to danger at 90% and keeps the digits toned too', () => {
    const host = mount([
      report({ name: 'work', windows: [window_('5h', 75)] }),
      report({ provider: 'openai', name: 'alt', windows: [window_('5h', 90)] }),
    ]);
    expect(pill(host)!.classList.contains('is-danger')).toBe(true);
    expect(pill(host)!.classList.contains('is-warning')).toBe(false);
    // Above 1200px the segments are visible and carry their own tone — the
    // pill's class is additional signal, not a replacement for theirs.
    expect([...host.querySelectorAll('.usage-pill-seg')].map((s) => s.className)).toEqual([
      'usage-pill-seg col-mono is-warning',
      'usage-pill-seg col-mono is-danger',
    ]);
  });

  it('ignores accounts the pill does not show when choosing the tone', () => {
    // Segments come from active && ok reports with windows; an inactive account
    // at 99% is not on screen, so it must not colour the icon either.
    const host = mount([
      report({ name: 'work', windows: [window_('5h', 20)] }),
      report({ provider: 'openai', name: 'idle', active: false, windows: [window_('5h', 99)] }),
      report({ provider: 'zai', name: 'broken', ok: false, windows: [window_('5h', 99)] }),
    ]);
    expect(pill(host)!.className).toBe('conn-status usage-pill');
  });
});
