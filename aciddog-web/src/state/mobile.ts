// Reactive viewport-width checks for the two responsive tiers. Backed by
// matchMedia so they update on rotate/resize.
//
// THEY ARE NOT THE SAME QUERY AND MUST NOT BE COLLAPSED BACK INTO ONE:
//
//   compact (<=1024px) = THE SIDEBAR IS A DRAWER. It matches forge's own
//     console.css:811, which takes .fsidebar out of the .app-shell grid at
//     that width whether aciddog agrees or not, so this is the width at which
//     a hamburger and a backdrop have to exist (t-c5a6a6a215f9).
//   mobile (<=768px) = PHONE. One pane at a time, a pane-tab row, no split
//     dragging, and the topbar's buttons move into the drawer footer. Raising
//     this to 1024 would take side-by-side terminals off a 1024px laptop,
//     which is the product's whole point.
//
// So a 900px viewport is compact but NOT mobile.
//
// There is a THIRD tier, medium (<=1200px), and it deliberately has no query
// here: it only hides two topbar labels in CSS (.tunnel-host and
// .usage-pill-seg, t-39aca3f1ff06) so the bar's content minimum fits the
// viewport. Nothing renders differently, so a signal for it would be a third
// source of truth for a width only custom.css needs to know.
import { createSignal, onCleanup } from 'solid-js';

export const MOBILE_QUERY = '(max-width: 768px)';
export const COMPACT_QUERY = '(max-width: 1024px)';

function useMediaQuery(query: string): () => boolean {
  const mq = window.matchMedia(query);
  const [matches, setMatches] = createSignal(mq.matches);
  const onChange = () => setMatches(mq.matches);
  mq.addEventListener('change', onChange);
  onCleanup(() => mq.removeEventListener('change', onChange));
  return matches;
}

/** Phone layout: single-pane view + the topbar's actions in the drawer. */
export function useIsMobile(): () => boolean {
  return useMediaQuery(MOBILE_QUERY);
}

/** Drawer layout: the sidebar is off-canvas and needs the hamburger. */
export function useIsCompact(): () => boolean {
  return useMediaQuery(COMPACT_QUERY);
}
