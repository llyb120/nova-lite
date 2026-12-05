import { fileURLToPath, URL } from "node:url";
import { defineConfig } from "vite";
import solid from "@solidjs/vite-plugin";

const devPort = 5173;
const backendPort = Number(process.env.NOVA_PORT || 18420);

const resolvePlatformWeb = (file: string) =>
  fileURLToPath(new URL(`./src/platform-web/${file}`, import.meta.url));

export default defineConfig({
  plugins: [
    {
      name: "nova-dev-cache",
      apply: "serve",
      config({ cacheDir, optimizeDeps }) {
        return {
          cacheDir: cacheDir ?? "node_modules/.vite-nova-lite",
          optimizeDeps: optimizeDeps?.entries === undefined ? { entries: ["index.html"] } : undefined,
        };
      },
    },
    solid({ refresh: false }),
  ],
  resolve: {
    alias: {
      "@tauri-apps/api/core": resolvePlatformWeb("core.ts"),
      "@tauri-apps/api/event": resolvePlatformWeb("event.ts"),
      "@tauri-apps/api/window": resolvePlatformWeb("window.ts"),
      "@tauri-apps/api/webview": resolvePlatformWeb("webview.ts"),
      "@tauri-apps/api/app": resolvePlatformWeb("app.ts"),
      "@tauri-apps/plugin-dialog": resolvePlatformWeb("dialog.ts"),
    },
  },
  clearScreen: false,
  server: {
    host: "127.0.0.1",
    port: devPort,
    strictPort: true,
    hmr: false,
    proxy: {
      "/api/events": {
        target: `ws://127.0.0.1:${backendPort}`,
        ws: true,
      },
      "/api": {
        target: `http://127.0.0.1:${backendPort}`,
      },
    },
  },
  build: {
    target: "es2022",
    outDir: "dist",
    emptyOutDir: true,
  },
});
