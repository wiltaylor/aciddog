import { createSignal } from 'solid-js';

export interface ResourceList<T> {
  /** The last successfully fetched rows ([] until then, and after a failure). */
  items: () => T[];
  /** The last fetch's error message, cleared by the next successful load. */
  error: () => string | null;
  /** True while a reload is in flight. */
  loading: () => boolean;
  /** Fetch (again). Never rejects — failures land in `error()`. */
  reload: () => Promise<void>;
  /** Replace the rows without fetching (e.g. from a mutation response). */
  set: (rows: T[]) => void;
}

// Shared state for the panels' "fetch a list" pattern. The copy-pasted
// `load(); .catch(() => setX([]))` idiom collapsed failures into an empty
// list; this keeps the message so callers can render it next to their
// existing empty state. Overlapping reloads are sequenced — only the most
// recently started one may write results.
export function createResourceList<T>(fetcher: () => Promise<T[]>): ResourceList<T> {
  const [items, setItems] = createSignal<T[]>([]);
  const [error, setError] = createSignal<string | null>(null);
  const [loading, setLoading] = createSignal(false);
  let seq = 0;

  const reload = async () => {
    const id = ++seq;
    setLoading(true);
    try {
      const rows = await fetcher();
      if (id !== seq) return; // a newer reload owns the state now
      setItems(() => rows);
      setError(null);
    } catch (e) {
      if (id !== seq) return;
      setItems(() => []);
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (id === seq) setLoading(false);
    }
  };

  const set = (rows: T[]) => {
    seq++; // outrank any in-flight reload — the caller's rows are newer
    setItems(() => rows);
    setError(null);
    setLoading(false);
  };

  return { items, error, loading, reload, set };
}
