import { defineConfig } from "vite";
import solidPlugin from "vite-plugin-solid";
import { viteSingleFile } from "vite-plugin-singlefile";

export default defineConfig({
  plugins: [solidPlugin(), viteSingleFile()],
  build: {
    outDir: "../static",
    emptyOutDir: false,
    target: "es2022",
    assetsInlineLimit: 100000000,
    cssCodeSplit: false,
  },
  server: {
    proxy: {
      "/api": "http://127.0.0.1:8080",
      "/manifest.json": "http://127.0.0.1:8080",
      "/logo.png": "http://127.0.0.1:8080",
    },
  },
});
