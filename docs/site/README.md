# Xavier Docs Site

Published documentation site source for Xavier.

## Purpose

- Build the public documentation site from content under `src/content/docs/`
- Publish through the GitHub Pages workflow in `.github/workflows/deploy-docs.yml`
- Keep site-specific tooling isolated under `docs/site/`
- Keep public docs aligned with the current verified runtime, not with aspirational architecture alone

## Commands

This package is a member of the repository pnpm workspace, so install from the
repository root. The deploy workflow pins the pnpm and Node versions it uses.

```bash
# from the repository root
pnpm install --frozen-lockfile
pnpm --filter xavier-docs-site run dev
pnpm --filter xavier-docs-site run build
pnpm --filter xavier-docs-site run preview
pnpm --filter xavier-docs-site test
```

`pnpm run preview` serves the built `dist/` directory; it does not start an
application server.

## Output Mode

The site is `output: "static"` with no Astro adapter. Every route is
prerendered at build time and the workflow uploads `docs/site/dist` as a Pages
artifact, so there is no server runtime to adapt to. If a route that renders on
demand is ever added here, that route and the adapter both have to be added
together, and this section has to change.

`tests/astro-config.test.mjs` enforces the single static mode and the absence
of an adapter.

## Markdown Trust Model

The Markdown rendered by this site is **trusted** content:

- The only source is the local Starlight collection under `src/content/docs/`.
  `src/content.config.ts` uses Starlight's `docsLoader()`, which reads those
  files from disk at build time.
- Nothing at build time fetches Markdown from a network location, and nothing
  at runtime accepts user input: the site is static and has no forms, login,
  cookies, or server endpoints.
- Documents arrive through pull requests, so a change to a page follows the
  same review path as a change to any source file.

Because the content is trusted, the rendered Markdown is intentionally not
sanitized. A sanitizing pass here would not protect anything the site does not
already expose: `src/pages/index.astro` ships hand-authored inline scripts and a
CDN `<script>` tag, so script execution on these pages is already an accepted
property of reviewed source, and the site holds no credentials or user data to
steal.

This decision stops being valid if content ever comes from outside the
repository, for example:

- a remote or third-party content loader,
- Markdown uploaded by users or synced from an external vault,
- embedding rendered output from an API or an LLM.

In any of those cases the untrusted output must be sanitized before rendering
(for example with `rehype-sanitize` or `isomorphic-dompurify`), a test must
cover an input containing `<script>`, and this section must be rewritten.

## Content

- `src/content/docs/architecture/`
- `src/content/docs/features/`
- `src/content/docs/guides/`
- `src/content/docs/manual/`
- `src/content/docs/modules/`
- `src/content/docs/reference/`
- `src/content/docs/testing/`
