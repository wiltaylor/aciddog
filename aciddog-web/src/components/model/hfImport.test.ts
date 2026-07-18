import { describe, expect, it } from 'vitest';

import { defaultRepository, fmtCount, sortHfFiles } from './hfImport';

describe('defaultRepository', () => {
  it('lowercases and maps slashes to dashes', () => {
    expect(defaultRepository('Qwen/Qwen2.5-7B-Instruct-GGUF')).toBe(
      'models/qwen-qwen2.5-7b-instruct-gguf',
    );
    expect(defaultRepository('hf-internal-testing/tiny-random-gpt2')).toBe(
      'models/hf-internal-testing-tiny-random-gpt2',
    );
  });

  it('folds unsupported characters and collapses separator runs', () => {
    expect(defaultRepository('Org/Model v2!')).toBe('models/org-model-v2');
    expect(defaultRepository('a//b')).toBe('models/a-b');
    expect(defaultRepository('a__b..c')).toBe('models/a-b-c');
  });

  it('trims leading and trailing separators', () => {
    expect(defaultRepository('_Weird/Name_')).toBe('models/weird-name');
    expect(defaultRepository('---')).toBe('');
  });
});

describe('sortHfFiles', () => {
  it('sorts .gguf first, then alphabetically', () => {
    const sorted = sortHfFiles([
      { path: 'README.md', size: 1 },
      { path: 'model.q8.gguf', size: 3 },
      { path: 'config.json', size: 2 },
      { path: 'model.q4.GGUF', size: 3 },
    ]);
    expect(sorted.map((f) => f.path)).toEqual([
      'model.q4.GGUF',
      'model.q8.gguf',
      'config.json',
      'README.md',
    ]);
  });

  it('does not mutate the input', () => {
    const input = [
      { path: 'b.txt', size: 1 },
      { path: 'a.gguf', size: 2 },
    ];
    sortHfFiles(input);
    expect(input[0].path).toBe('b.txt');
  });
});

describe('fmtCount', () => {
  it('formats compact counts', () => {
    expect(fmtCount(999)).toBe('999');
    expect(fmtCount(1234)).toBe('1.2k');
    expect(fmtCount(1000)).toBe('1k');
    expect(fmtCount(3_400_000)).toBe('3.4M');
    expect(fmtCount(0)).toBe('0');
  });
});
