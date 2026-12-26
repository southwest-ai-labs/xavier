import { useSyncExternalStore } from "react";
import { getApiUrl } from "../api/client";

/** Cargo features the panel gates UI on. Names must match `Cargo.toml`. */
export type BuildFeature =
	| "experimental-training"
	| "experimental-humanchallenge"
	| "experimental-telecom"
	| "telegram";

let features: ReadonlySet<string> = new Set();
let inFlight: Promise<void> | null = null;
let generation = 0;
const listeners = new Set<() => void>();

function publish(next: ReadonlySet<string>) {
	features = next;
	for (const listener of listeners) listener();
}

async function fetchFeatures(): Promise<ReadonlySet<string>> {
	try {
		const response = await fetch(getApiUrl("/build"));
		if (!response.ok) return new Set();
		const body = (await response.json()) as { features?: unknown } | null;
		if (!Array.isArray(body?.features)) return new Set();
		return new Set(body.features.filter((f) => typeof f === "string"));
	} catch {
		// Unreachable daemon or non-JSON body: nothing is known to be available.
		return new Set();
	}
}

/** Reads `GET /build` once; repeated calls share the same request. */
export function loadBuildFeatures(): Promise<void> {
	if (!inFlight) {
		const current = generation;
		inFlight = fetchFeatures().then((next) => {
			// Drop answers from a server the panel no longer points at.
			if (current === generation) publish(next);
		});
	}
	return inFlight;
}

/** Forgets the current answer, hiding every gated view until the next load. */
export function resetBuildFeatures(): void {
	generation += 1;
	inFlight = null;
	publish(new Set());
}

/** True only when the running binary reported `name` as compiled in. */
export function hasFeature(name: BuildFeature): boolean {
	return features.has(name);
}

function subscribe(listener: () => void) {
	listeners.add(listener);
	return () => {
		listeners.delete(listener);
	};
}

/** Reactive `hasFeature`. */
export function useFeature(name: BuildFeature): boolean {
	return useSyncExternalStore(subscribe, () => hasFeature(name));
}

if (typeof window !== "undefined") {
	// A different server may be a different build.
	window.addEventListener("xavier-api-origin-changed", () => {
		resetBuildFeatures();
		void loadBuildFeatures();
	});
}
