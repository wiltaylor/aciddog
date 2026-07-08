// Reactive viewport-width check for the mobile layout (hamburger drawer +
// single-pane view). Backed by matchMedia so it updates on rotate/resize.
import { createSignal, onCleanup } from 'solid-js';

export const MOBILE_QUERY = '(max-width: 768px)';

export function useIsMobile(): () => boolean {
  const mq = window.matchMedia(MOBILE_QUERY);
  const [matches, setMatches] = createSignal(mq.matches);
  const onChange = () => setMatches(mq.matches);
  mq.addEventListener('change', onChange);
  onCleanup(() => mq.removeEventListener('change', onChange));
  return matches;
}
