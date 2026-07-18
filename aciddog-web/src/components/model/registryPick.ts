// Pure helpers for the registry-driven preset pickers.

/**
 * Default preset name for a picked artifact: the repository's basename
 * (namespace stripped), slugged, with the tag appended when informative.
 * `models/qwen3` + `q4` → `qwen3-q4`; `runners/vllm` + `latest` → `vllm`.
 */
export const presetNameFor = (repository: string, tag: string): string => {
  const base = repository.split('/').pop() ?? repository;
  const slug = (value: string) =>
    value
      .toLowerCase()
      .replace(/[^a-z0-9-]+/g, '-')
      .replace(/-{2,}/g, '-')
      .replace(/^-+|-+$/g, '');
  const name = slug(base);
  const tagSlug = slug(tag);
  if (!tagSlug || tagSlug === 'latest' || name.endsWith(tagSlug)) return name;
  return `${name}-${tagSlug}`;
};

/** Quant string implied by a tag like `q4_k_m` / `IQ2_XS`; null otherwise. */
export const quantFromTag = (tag: string): string | null =>
  /^i?q\d[\w.]*$/i.test(tag) ? tag.toUpperCase() : null;
