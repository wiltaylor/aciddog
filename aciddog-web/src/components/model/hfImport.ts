// Pure helpers for the Hugging Face → registry import flow.

export interface HfFileEntry {
  path: string;
  size: number;
}

export interface HfSearchResult {
  id: string;
  downloads: number;
  likes: number;
  updated_at?: string | null;
}

/**
 * Default OCI repository for a HF repo id, under the `models/` namespace the
 * registry browser filters on: lowercased, `/` → `-`, other unsupported
 * characters folded to `-`, separator runs collapsed, and leading/trailing
 * separators trimmed.
 * `Qwen/Qwen2.5-7B-Instruct-GGUF` → `models/qwen-qwen2.5-7b-instruct-gguf`.
 */
export const defaultRepository = (hfRepo: string): string => {
  const lowered = hfRepo.toLowerCase().replace(/\//g, '-');
  const slug = lowered
    .replace(/[^a-z0-9._-]+/g, '-')
    .replace(/[._-]{2,}/g, '-')
    .replace(/^[._-]+|[._-]+$/g, '');
  return slug ? `models/${slug}` : '';
};

/** Sort files .gguf first, then alphabetically within each group. */
export const sortHfFiles = (files: HfFileEntry[]): HfFileEntry[] =>
  [...files].sort((a, b) => {
    const aGguf = a.path.toLowerCase().endsWith('.gguf') ? 0 : 1;
    const bGguf = b.path.toLowerCase().endsWith('.gguf') ? 0 : 1;
    if (aGguf !== bGguf) return aGguf - bGguf;
    return a.path.localeCompare(b.path);
  });

/** Compact count for downloads/likes: 999 → "999", 1234 → "1.2k", 3400000 → "3.4M". */
export const fmtCount = (n: number): string => {
  if (n >= 1_000_000) return `${(n / 1_000_000).toFixed(1).replace(/\.0$/, '')}M`;
  if (n >= 1_000) return `${(n / 1_000).toFixed(1).replace(/\.0$/, '')}k`;
  return String(n);
};
