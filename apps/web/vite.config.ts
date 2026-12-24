import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  // Extra dev servers can use a separate dependency cache: sharing it with a running
  // `tauri dev` server rewrites the pre-bundled chunks under it (504 "Outdated Optimize Dep").
  cacheDir: process.env.VIBE_VITE_CACHE_DIR || undefined,
  optimizeDeps: { include: ["react-markdown", "remark-gfm"] },
  server: {
    strictPort: true,
  },
  test: {
    include: ["src/**/*.test.ts", "src/**/*.test.tsx"],
  },
});
