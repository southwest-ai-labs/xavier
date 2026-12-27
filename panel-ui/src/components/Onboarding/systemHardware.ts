import { getApiUrl } from "../../api/client";
import type { SystemInfo } from "./OnboardingFlow";

export function isTauriRuntime(): boolean {
	return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

/** Detect GPU availability via WebGL (browser-only). */
export function detectWebGlGpu(): boolean {
	if (typeof document === "undefined") return false;
	try {
		const canvas = document.createElement("canvas");
		return Boolean(
			canvas.getContext("webgl") || canvas.getContext("experimental-webgl"),
		);
	} catch {
		return false;
	}
}

/** Immediate synchronous browser hardware snapshot so Step 1 renders with zero stall. */
export function detectInitialSystemInfo(): SystemInfo {
	const deviceMemoryGb: number =
		typeof navigator !== "undefined"
			? ((navigator as unknown as { deviceMemory?: number }).deviceMemory ?? 0)
			: 0;
	const cpuCores: number =
		typeof navigator !== "undefined" ? (navigator.hardwareConcurrency ?? 1) : 1;

	return {
		total_ram_gb: deviceMemoryGb > 0 ? deviceMemoryGb : 0,
		cpu_cores: cpuCores,
		has_gpu: detectWebGlGpu(),
		openclaw_running: false,
		hermes_running: false,
	};
}

/** Background hardware check via Tauri `scan_system` or Xavier `/health` + WebGL. */
export async function fetchSystemHardwareInfo(): Promise<SystemInfo> {
	if (isTauriRuntime()) {
		const { invoke } = await import("@tauri-apps/api/core");
		return await invoke<SystemInfo>("scan_system");
	}

	const fallback = detectInitialSystemInfo();
	const res = await fetch(getApiUrl("/health"));
	if (!res.ok) {
		throw new Error(`Xavier /health HTTP ${res.status}`);
	}
	const data = (await res.json()) as {
		system?: {
			memory_total_mb?: number;
			ram_usage_percent?: number;
			cpus?: number;
		};
	};

	const memoryTotalMb = data?.system?.memory_total_mb;
	let totalRamGb = fallback.total_ram_gb;
	if (typeof memoryTotalMb === "number" && memoryTotalMb > 0) {
		totalRamGb = Math.round(memoryTotalMb / 1024);
	} else if (totalRamGb <= 0) {
		const ramUsagePct = data?.system?.ram_usage_percent;
		if (typeof ramUsagePct === "number" && ramUsagePct > 0) {
			totalRamGb = Math.round((100 / ramUsagePct) * 8);
		}
	}

	const cpuCores =
		typeof navigator !== "undefined" && navigator.hardwareConcurrency
			? navigator.hardwareConcurrency
			: (data?.system?.cpus ?? fallback.cpu_cores);

	return {
		total_ram_gb: totalRamGb,
		cpu_cores: cpuCores,
		has_gpu: fallback.has_gpu,
		openclaw_running: false,
		hermes_running: false,
	};
}
