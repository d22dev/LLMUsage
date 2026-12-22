import { defineConfig } from "vite";

// The port is the one tauri.conf.json points the development window at.
export default defineConfig({
  clearScreen: false,
  server: { port: 1420, strictPort: true, watch: { ignored: ["**/src-tauri/**"] } },
});
