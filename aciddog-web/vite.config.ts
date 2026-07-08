import { defineConfig } from 'vite';
import solid from 'vite-plugin-solid';

export default defineConfig({
  plugins: [solid()],
  server: {
    port: 5175,
    // The herdr socket API is a local unix socket; the Rust bridge (see bridge/)
    // proxies it under /api. SSE (/api/events) rides plain HTTP, so no ws flag is
    // needed; disabling proxy buffering keeps the event stream flowing promptly.
    proxy: {
      '/api': {
        target: 'http://127.0.0.1:8787',
        changeOrigin: true,
        configure: (proxy) => {
          proxy.on('proxyReq', (proxyReq) => proxyReq.setHeader('X-Accel-Buffering', 'no'));
        },
      },
    },
  },
});
