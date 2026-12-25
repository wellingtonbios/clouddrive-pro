import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// Configuração padrão Tauri 2: porta fixa, HMR restrito e target alinhado
// ao WebView2/Chromium embutido.
export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    watch: {
      ignored: ["**/src-tauri/**"],
    },
  },
  build: {
    target: "es2021",
    minify: "esbuild",
    sourcemap: false,
  },
});
