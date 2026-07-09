/// <reference types="vitest/config" />
import { defineConfig } from 'vite';
import solid from 'vite-plugin-solid';

export default defineConfig({
  plugins: [solid()],
  test: {
    environment: 'happy-dom',
    include: ['src/**/*.test.{ts,tsx}'],
    setupFiles: ['src/test-setup.ts'],
  },
  // @novnc/novnc uses top-level await (WebCodecs feature check); target a
  // baseline that supports it. All current browsers do.
  build: { target: 'esnext' },
  optimizeDeps: { esbuildOptions: { target: 'esnext' } },
  server: {
    port: 5175,
    // The Rust bridge (see bridge/) serves the session API under /api. The
    // terminal byte streams are WebSockets (matched first — key order), while
    // SSE (/api/events) rides plain HTTP with buffering disabled so the event
    // stream flows promptly.
    proxy: {
      '/api/term': { target: 'http://127.0.0.1:8787', changeOrigin: true, ws: true },
      '/api': {
        target: 'http://127.0.0.1:8787',
        changeOrigin: true,
        configure: (proxy) => {
          proxy.on('proxyReq', (proxyReq) => proxyReq.setHeader('X-Accel-Buffering', 'no'));
        },
      },
      // The preview proxy and noVNC websocket only run in the demo container;
      // proxying them here lets the same UI work in local dev if they're up.
      '/preview': { target: 'http://127.0.0.1:8788', changeOrigin: true },
      '/websockify': { target: 'http://127.0.0.1:6080', changeOrigin: true, ws: true },
    },
  },
});
