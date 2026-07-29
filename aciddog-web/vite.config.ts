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
