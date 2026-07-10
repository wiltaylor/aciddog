// Shared subscription-usage state: one fetch feeds both the Settings →
// Subscriptions panel and the topbar usage pill, so the providers' (rate-
// limited, unofficial) usage endpoints are hit once per refresh, not twice.

import { createSignal } from 'solid-js';

import { submanUsage } from '../api/client';
import type { SubmanUsageReport } from '../api/types';

const [reports, setReports] = createSignal<SubmanUsageReport[]>([]);
const [loading, setLoading] = createSignal(false);
const [available, setAvailable] = createSignal(true);
let fetchedAt = 0;
let timer: number | undefined;

export const usageReports = reports;
export const usageLoading = loading;
// False when the bridge has no aciddog-subman (pill and bars hide).
export const usageAvailable = available;

export async function loadUsage(force = false): Promise<void> {
  if (loading()) return;
  if (!force && Date.now() - fetchedAt < 60_000) return;
  setLoading(true);
  try {
    setReports(await submanUsage());
    setAvailable(true);
    fetchedAt = Date.now();
  } catch {
    // subman missing or bridge restarting — keep the last data, hide the pill
    // only when we never got any.
    if (reports().length === 0) setAvailable(false);
  } finally {
    setLoading(false);
  }
}

// Refresh every 5 minutes while the app is open. Idempotent; there is no
// polling infrastructure in the app, a client-side interval is the pattern.
export function startUsagePolling(): void {
  if (timer != null) return;
  void loadUsage();
  timer = window.setInterval(() => void loadUsage(true), 5 * 60_000);
}
