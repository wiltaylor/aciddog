import { describe, expect, it } from 'vitest';

import { presetNameFor, quantFromTag } from './registryPick';

describe('presetNameFor', () => {
  it('strips the namespace and appends informative tags', () => {
    expect(presetNameFor('models/qwen3', 'q4_k_m')).toBe('qwen3-q4-k-m');
    expect(presetNameFor('runners/vllm', 'latest')).toBe('vllm');
  });
  it('avoids duplicating a tag already in the name', () => {
    expect(presetNameFor('models/qwen3-q4', 'q4')).toBe('qwen3-q4');
  });
  it('slugs awkward characters', () => {
    expect(presetNameFor('models/My_Model', 'V1.2')).toBe('my-model-v1-2');
  });
});

describe('quantFromTag', () => {
  it('recognises quant-shaped tags', () => {
    expect(quantFromTag('q4_k_m')).toBe('Q4_K_M');
    expect(quantFromTag('IQ2_XS')).toBe('IQ2_XS');
  });
  it('rejects non-quant tags', () => {
    expect(quantFromTag('latest')).toBeNull();
    expect(quantFromTag('v2')).toBeNull();
  });
});
