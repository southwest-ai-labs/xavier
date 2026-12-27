import { useEffect } from "react";
import { create } from "zustand";
import { authorizedFetch, getApiUrl } from "../api/client";
import { getApiTokenSync } from "../hooks/useApiToken";

export interface SystemMetrics {
  cpu_percent: number;
  ram_used_gb: number;
  ram_total_gb: number;
}

export interface HealthTelemetryData {
  status?: string;
  version?: string;
  mode?: string;
  system?: {
    cpu_usage?: number;
    ram_usage_percent?: number;
  };
  llm?: {
    provider?: string;
    model?: string;
    reachable?: boolean;
  };
  [key: string]: unknown;
}

export type NodeConnectionStatus = "connected" | "disconnected" | "retrying";

export interface HeaderTelemetryState {
  healthData: HealthTelemetryData | null;
  healthRevision: number;
  metrics: SystemMetrics;
  memoryCount: number;
  nodeStatus: NodeConnectionStatus;
  retryCount: number;
  liveVersion: string | null;
  isLoading: boolean;
}

const POLL_INTERVAL_MS = 3000;

const INITIAL_STATE: HeaderTelemetryState = {
  healthData: null,
  healthRevision: 0,
  metrics: {
    cpu_percent: 0,
    ram_used_gb: 0,
    ram_total_gb: 0,
  },
  memoryCount: 0,
  nodeStatus: "connected",
  retryCount: 0,
  liveVersion: null,
  isLoading: true,
};

export const useHeaderTelemetryStore = create<HeaderTelemetryState>(() => ({
  ...INITIAL_STATE,
}));

let subscriberCount = 0;
let sessionEpoch = 0;
let pollTimer: ReturnType<typeof setTimeout> | null = null;
let inFlightRefresh: Promise<void> | null = null;
let visibilityListenerAttached = false;

function isDocumentHidden(): boolean {
  return typeof document !== "undefined" && document.visibilityState === "hidden";
}

function getSafeToken(): string {
  try {
    return getApiTokenSync();
  } catch {
    return "";
  }
}

function clearPollTimer(): void {
  if (pollTimer !== null) {
    clearTimeout(pollTimer);
    pollTimer = null;
  }
}

function scheduleNextPoll(epoch: number): void {
  clearPollTimer();
  if (epoch !== sessionEpoch || subscriberCount <= 0 || isDocumentHidden()) {
    return;
  }
  pollTimer = setTimeout(() => {
    pollTimer = null;
    if (epoch !== sessionEpoch || subscriberCount <= 0 || isDocumentHidden()) {
      return;
    }
    void refreshHeaderTelemetry();
  }, POLL_INTERVAL_MS);
}

/**
 * Triggers a single guarded telemetry refresh (`/health`, optional Tauri realtime metrics,
 * and `/v1/memories?limit=1`). Concurrent callers share the in-flight promise so slow
 * daemon responses never trigger overlapping requests.
 */
export function refreshHeaderTelemetry(): Promise<void> {
  if (subscriberCount <= 0 || isDocumentHidden()) {
    return Promise.resolve();
  }

  if (inFlightRefresh) {
    return inFlightRefresh;
  }

  clearPollTimer();
  const epoch = sessionEpoch;

  const run = (async () => {
    try {
      let nextHealthData: HealthTelemetryData | null = null;
      let nextNodeStatus: NodeConnectionStatus = "disconnected";
      let nextLiveVersion = useHeaderTelemetryStore.getState().liveVersion;
      let nextMetrics = useHeaderTelemetryStore.getState().metrics;
      let nextRetryCount = useHeaderTelemetryStore.getState().retryCount;

      try {
        const res = await fetch(getApiUrl("/health"));
        if (epoch !== sessionEpoch) return;

        if (res.ok) {
          nextNodeStatus = "connected";
          nextRetryCount = 0;
          const data = (await res.json().catch(() => null)) as HealthTelemetryData | null;
          if (epoch !== sessionEpoch) return;

          nextHealthData = data;
          if (data?.version) {
            nextLiveVersion = data.version;
          }
          if (data?.system) {
            const cpu_percent = data.system.cpu_usage ?? 0;
            const ram_percent = data.system.ram_usage_percent ?? 0;
            const deviceMemory =
              (navigator as unknown as { deviceMemory?: number }).deviceMemory || 8;
            const ram_used_gb = (ram_percent / 100) * deviceMemory;
            nextMetrics = { cpu_percent, ram_used_gb, ram_total_gb: deviceMemory };
          }
        } else {
          nextNodeStatus = "disconnected";
          nextRetryCount += 1;
        }
      } catch (err) {
        if (epoch !== sessionEpoch) return;
        console.debug("Error fetching metrics from /health:", err);
        nextNodeStatus = "disconnected";
        nextRetryCount += 1;
      }

      if (typeof window !== "undefined" && "__TAURI_INTERNALS__" in window) {
        try {
          const { invoke } = await import("@tauri-apps/api/core");
          const met = await invoke<SystemMetrics>("get_realtime_metrics");
          if (epoch !== sessionEpoch) return;
          if (met) {
            nextMetrics = met;
          }
        } catch (err) {
          console.debug("Error fetching realtime metrics via Tauri:", err);
        }
      }

      let nextMemoryCount = useHeaderTelemetryStore.getState().memoryCount;
      try {
        const res = await authorizedFetch("/v1/memories?limit=1", {
          token: getSafeToken(),
        });
        if (epoch !== sessionEpoch) return;
        if (res.ok) {
          const data = (await res.json().catch(() => null)) as {
            pagination?: { total?: number };
          } | null;
          if (epoch !== sessionEpoch) return;
          if (data?.pagination?.total !== undefined) {
            nextMemoryCount = data.pagination.total;
          }
        }
      } catch (err) {
        console.debug("Error fetching memories count:", err);
      }

      if (epoch !== sessionEpoch) return;

      useHeaderTelemetryStore.setState((prev) => ({
        healthData: nextHealthData,
        healthRevision: prev.healthRevision + 1,
        metrics: nextMetrics,
        memoryCount: nextMemoryCount,
        nodeStatus: nextNodeStatus,
        retryCount: nextRetryCount,
        liveVersion: nextLiveVersion,
        isLoading: false,
      }));
    } finally {
      if (epoch === sessionEpoch) {
        inFlightRefresh = null;
        if (subscriberCount > 0 && !isDocumentHidden()) {
          scheduleNextPoll(epoch);
        }
      }
    }
  })();

  inFlightRefresh = run;
  return run;
}

function handleVisibilityChange(): void {
  if (subscriberCount <= 0) return;
  if (isDocumentHidden()) {
    clearPollTimer();
  } else {
    void refreshHeaderTelemetry();
  }
}

export function acquireHeaderTelemetry(): void {
  subscriberCount += 1;
  if (subscriberCount === 1) {
    if (typeof document !== "undefined" && !visibilityListenerAttached) {
      document.addEventListener("visibilitychange", handleVisibilityChange);
      visibilityListenerAttached = true;
    }
    if (!isDocumentHidden()) {
      void refreshHeaderTelemetry();
    }
  }
}

export function releaseHeaderTelemetry(): void {
  if (subscriberCount <= 0) return;
  subscriberCount -= 1;
  if (subscriberCount === 0) {
    sessionEpoch += 1;
    clearPollTimer();
    inFlightRefresh = null;
    if (typeof document !== "undefined" && visibilityListenerAttached) {
      document.removeEventListener("visibilitychange", handleVisibilityChange);
      visibilityListenerAttached = false;
    }
    useHeaderTelemetryStore.setState({ ...INITIAL_STATE });
  }
}

/**
 * Subscribes a component to the shared header telemetry store.
 * Starts polling on the first subscriber and tears down timers and listeners when the last unmounts.
 */
export function useHeaderTelemetrySubscription(): void {
  useEffect(() => {
    acquireHeaderTelemetry();
    return () => {
      releaseHeaderTelemetry();
    };
  }, []);
}
