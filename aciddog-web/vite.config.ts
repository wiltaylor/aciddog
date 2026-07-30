/// <reference types="vitest/config" />
import { defineConfig } from 'vite';
import solid from 'vite-plugin-solid';

export default defineConfig({
  plugins: [solid()],
  // The @forge/* packages ship preserved-JSX source under their `solid` export
  // condition; a single Solid runtime is required.
  resolve: { dedupe: ['solid-js'] },
  test: {
    environment: 'happy-dom',
    // Off by default, which makes every CSS import resolve to an empty string —
    // including `?raw`. custom.css.test.ts asserts source order inside that
    // file, so it needs the real text. No component imports CSS (only
    // index.tsx does, and no test loads it), so this costs the suite nothing.
    css: true,
    include: ['src/**/*.test.{ts,tsx}'],
    setupFiles: ['src/test-setup.ts'],
    // Well above vitest's 5s default, because a timeout here is not a local
    // failure: vitest fails the slow test but never stops it, so the abandoned
    // body keeps running and whatever it does to a global (a stubbed `fetch`,
    // a fake timer) lands on the NEXT test's stubs — which then fails on a
    // call it never made. A too-tight timeout on a loaded machine therefore
    // turns one slow test into a false failure somewhere else entirely
    // (t-ea12003ef322: a cold-cache dynamic import inside a test body blew 5s
    // under load and broke the following test's fetch count). The cost is
    // slower detection of a genuinely hung test; the suite runs in ~40s idle,
    // so this ceiling is not what bounds the run.
    testTimeout: 20_000,
  },
  build: { target: 'esnext' },
  optimizeDeps: { esbuildOptions: { target: 'esnext' } },
  server: {
    port: 5175,
    // The forge-server app (see bridge/) serves everything under /api on one
    // port: the session API, the event stream (/api/events SSE + /api/ws), the
    // terminal WebSocket (/api/term/*) and the VNC widget (/api/desktop/vnc).
    // `ws: true` upgrades them all. /preview is the folded-in preview proxy.
    proxy: {
      '/api': { target: 'http://127.0.0.1:8787', changeOrigin: true, ws: true },
      '/preview': { target: 'http://127.0.0.1:8787', changeOrigin: true },
    },
  },
});
