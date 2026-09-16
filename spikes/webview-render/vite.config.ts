import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// Spike app config, deliberately mirrors ui/vite.config.ts's Tauri-dev
// conventions (fixed port, strict port, ignore src-tauri) but is otherwise
// independent - see spikes/webview-render/README.md.
const host = process.env.TAURI_DEV_HOST;

export default defineConfig(async () => ({
  plugins: [react()],
  clearScreen: false,
  server: {
    port: 1430,
    strictPort: true,
    host: host || false,
    watch: {
      ignored: ["**/src-tauri/**", "**/results/**"],
    },
  },
}));
