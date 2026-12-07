import svelte from "@astrojs/svelte";
import { defineConfig } from "astro/config";

// Output mode: static, and only static.
// Every page is prerendered to dist/ and served as a file, so there is no
// server entrypoint and no Astro adapter. An adapter here would build a server
// bundle (dist/client + dist/server) that nothing in this repo deploys and that
// a static file host cannot serve. Add one only together with a route that
// actually renders on demand.
export default defineConfig({
  integrations: [svelte()],
  output: "static",
  build: {
    format: "file",
  },
  vite: {
    ssr: {
      noExternal: ["flexsearch"],
    },
  },
});
