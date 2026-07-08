// Node >= 22 defines its own experimental `localStorage` global (undefined
// unless --localstorage-file is set) which shadows the DOM one, and vitest's
// happy-dom environment doesn't reliably install one either. Give tests a
// plain in-memory implementation.
function memStorage(): Storage {
  const map = new Map<string, string>();
  return {
    get length() {
      return map.size;
    },
    clear: () => map.clear(),
    getItem: (k: string) => map.get(k) ?? null,
    key: (i: number) => [...map.keys()][i] ?? null,
    removeItem: (k: string) => void map.delete(k),
    setItem: (k: string, v: string) => void map.set(k, String(v)),
  };
}

const existing = (globalThis as { localStorage?: Storage }).localStorage;
if (!existing || typeof existing.getItem !== 'function') {
  Object.defineProperty(globalThis, 'localStorage', {
    value: memStorage(),
    configurable: true,
    writable: true,
  });
}
