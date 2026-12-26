// @ts-check

import starlight from "@astrojs/starlight";
import { defineConfig } from "astro/config";

// Output mode: static, and only static.
// Every route is prerendered at build time and published as plain files to
// GitHub Pages (see .github/workflows/deploy-docs.yml), so this site has no
// server runtime and configures no Astro adapter. Do not add an adapter unless
// a route that renders on demand is added here first.
//
// Markdown trust model: page bodies are the local Starlight collection under
// src/content/docs, authored in this repository and reviewed through pull
// requests. No remote, user-supplied, or runtime content reaches the renderer,
// so the content is trusted and is rendered without a sanitizing pass. The
// boundary and the conditions that would change it are documented in README.md.
// https://astro.build/config
export default defineConfig({
  site: "https://southwest-ai-labs.github.io",
  base: "/xavier",
  output: "static",
  integrations: [
    starlight({
      title: "Xavier",
      description: "Cognitive Memory for AI Swarms",
      pagefind: false,
      sidebar: [
        {
          label: "Getting Started",
          items: [
            { label: "Introduction", link: "/guides/intro/" },
            { label: "Installation", link: "/guides/installation/" },
            { label: "Quick Start", link: "/guides/quick-start/" },
          ],
        },
        {
          label: "User Manual",
          items: [{ autogenerate: { directory: "manual" } }],
        },
        {
          label: "Architecture",
          items: [{ autogenerate: { directory: "architecture" } }],
        },
        {
          label: "Modules",
          items: [{ autogenerate: { directory: "modules" } }],
        },
        {
          label: "Features",
          items: [{ autogenerate: { directory: "features" } }],
        },
        {
          label: "API Reference",
          items: [{ autogenerate: { directory: "reference" } }],
        },
        {
          label: "Testing",
          items: [{ autogenerate: { directory: "testing" } }],
        },
      ],
      customCss: ["./src/styles/custom.css"],
    }),
  ],
});
