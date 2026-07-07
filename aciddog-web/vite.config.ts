import { defineConfig } from 'vite';
import solid from 'vite-plugin-solid';

export default defineConfig({
  plugins: [solid()],
  server: {
    port: 5175,
    // The herdr socket API is a local unix socket; a backend bridge will proxy
    // it under /api. Wire the proxy here once that bridge exists.
    // proxy: { '/api': { target: 'http://127.0.0.1:8787', changeOrigin: true } },
  },
});
