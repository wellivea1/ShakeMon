import { defineConfig } from "vite";
import { svelte } from "@sveltejs/vite-plugin-svelte";

export default defineConfig({
  plugins: [svelte()],
  server: { port: 5183, strictPort: true },
  build: { target: "es2022", outDir: "dist" },
  // Svelte ships separate server and client builds. Without the browser
  // condition a component test resolves the server build, where `mount` does
  // not exist, and fails for a reason unrelated to the component.
  resolve: { conditions: ["browser"] },
  test: { environment: "jsdom" },
});
