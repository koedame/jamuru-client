/// <reference types="vitest" />
import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

export default defineConfig({
  plugins: [react()],
  test: {
    globals: true,
    environment: "jsdom",
    setupFiles: ["./src/setupTests.ts"],
    // Vitest leaves CSS empty; the token catalog's test reads tokens.css itself, and the
    // connection indicator's, the recording card's and the meters' tests look at the colours their rules end up giving.
    css: {
      include: [
        /tokens\.css/,
        /ConnectionIndicator\.css/,
        /RecordingPanel\.css/,
        /StereoMeter\.css/,
        /MasterSection\.css/,
      ],
    },
  },
  // Vite options tailored for Tauri development
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    // The tests read `../docs/terms.md`, the text the app bundles.
    fs: { allow: [".."] },
    watch: {
      // Workaround for WSL/Docker
      usePolling: true,
    },
  },
  // Env prefix for Tauri
  envPrefix: ["VITE_", "TAURI_"],
  build: {
    // Tauri uses Chromium on Windows and WebKit on macOS and Linux
    target:
      process.env.TAURI_ENV_PLATFORM === "windows" ? "chrome105" : "es2020",
    // Don't minify for debug builds
    minify: !process.env.TAURI_ENV_DEBUG ? "esbuild" : false,
    // Produce sourcemaps for debug builds
    sourcemap: !!process.env.TAURI_ENV_DEBUG,
  },
  // A beta keeps function names so the element picker's report can name the
  // React components (a release build is minified as usual).
  esbuild: { keepNames: process.env.VITE_ELEMENT_GRAB === "true" },
});
