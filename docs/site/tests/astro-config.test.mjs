/**
 * Guards the docs site output mode and the Markdown trust decision.
 *
 * The site is published as plain files to GitHub Pages, so it must stay in a
 * single static output mode with no server adapter. The Markdown it renders is
 * the local, in-repo Starlight collection; if that ever stops being true, the
 * sanitization decision documented in README.md has to be revisited.
 */

import assert from "node:assert/strict";
import { readFile, readdir } from "node:fs/promises";
import path from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";

const siteDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), "..");

async function readJson(relativePath) {
	return JSON.parse(await readFile(path.join(siteDir, relativePath), "utf8"));
}

async function readConfig() {
	const { default: config } = await import(
		new URL("../astro.config.mjs", import.meta.url).href
	);
	return config;
}

test("astro config declares a single static output mode", async () => {
	const config = await readConfig();

	assert.equal(
		config.output,
		"static",
		"docs site must declare output: static explicitly",
	);
	assert.equal(
		config.adapter,
		undefined,
		"docs site is published as static files and must not configure an adapter",
	);
});

test("the site does not depend on a server adapter package", async () => {
	const pkg = await readJson("package.json");
	const deps = { ...pkg.dependencies, ...pkg.devDependencies };

	assert.equal(
		deps["@astrojs/node"],
		undefined,
		"@astrojs/node must not be a docs site dependency without an on-demand route",
	);
});

test("markdown source is the local, in-repo Starlight collection", async () => {
	const pkg = await readJson("package.json");
	assert.ok(
		pkg.dependencies?.["@astrojs/starlight"],
		"docs site renders Markdown through Starlight",
	);

	const contentConfig = await readFile(
		path.join(siteDir, "src/content.config.ts"),
		"utf8",
	);
	assert.match(
		contentConfig,
		/docsLoader\(\)/,
		"docs collection must load from the local filesystem",
	);
	assert.doesNotMatch(
		contentConfig,
		/https?:\/\//,
		"docs collection must not load Markdown from a remote source",
	);

	const docsDir = path.join(siteDir, "src/content/docs");
	const entries = await readdir(docsDir, { recursive: true });
	const markdown = entries.filter((entry) => /\.mdx?$/.test(entry));

	assert.ok(
		markdown.length > 0,
		"expected Markdown content under src/content/docs",
	);
});
