import tseslint from 'typescript-eslint';
import solid from 'eslint-plugin-solid/configs/recommended';

export default tseslint.config(
  {
    ignores: [
      'dist/',
      'node_modules/',
      'bridge/',
      // Forge design system files are synced from the forge-design skill —
      // read-only here, so not ours to lint.
      'src/forge/',
    ],
  },
  ...tseslint.configs.recommended,
  {
    files: ['src/**/*.{ts,tsx}'],
    ...solid,
  },
  {
    rules: {
      // `_`-prefixed args are deliberately unused (extractor-style signatures).
      '@typescript-eslint/no-unused-vars': ['error', { argsIgnorePattern: '^_' }],
    },
  },
);
