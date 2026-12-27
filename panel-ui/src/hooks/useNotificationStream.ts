import { useEffect, useMemo } from "react";
import { create } from "zustand";
import { useShallow } from "zustand/react/shallow";
import { authorizedFetch, buildAuthorizedEventSourceUrl } from "../api/client";
import type { Notification } from "../components/NotificationsDropdown";
import { getApiTokenSync } from "./useApiToken";

export type { Notification };

export interface UseNotificationStreamReturn {
  notifications: Notification[];
  unreadCount: number;
  isConnected: boolean;
  isLoading: boolean;
  error: Error | null;
  markRead: (id: string) => Promise<void>;
  markAllRead: () => Promise<void>;
  refetch: () => Promise<void>;
}

interface NotificationStreamState {
  notifications: Notification[];
  isConnected: boolean;
  isLoading: boolean;
  error: Error | null;
}

const FALLBACK_POLL_INTERVAL_MS = 30000;

const INITIAL_STATE: NotificationStreamState = {
  notifications: [],
  isConnected: false,
  isLoading: true,
  error: null,
};

const useNotificationStreamStore = create<NotificationStreamState>(() => ({
  ...INITIAL_STATE,
}));

let subscriberCount = 0;
let sessionEpoch = 0;
let eventSource: EventSource | null = null;
let retryCount = 0;
let reconnectTimer: ReturnType<typeof setTimeout> | null = null;
let fallbackPollTimer: ReturnType<typeof setTimeout> | null = null;
let inFlightFetch: Promise<void> | null = null;
let needsReconnectCatchUp = false;
let visibilityListenerAttached = false;

function getToken(): string {
  try {
    return getApiTokenSync();
  } catch {
    return "";
  }
}

function isDocumentHidden(): boolean {
  return typeof document !== "undefined" && document.visibilityState === "hidden";
}

function clearReconnectTimer(): void {
  if (reconnectTimer !== null) {
    clearTimeout(reconnectTimer);
    reconnectTimer = null;
  }
}

function clearFallbackPollTimer(): void {
  if (fallbackPollTimer !== null) {
    clearTimeout(fallbackPollTimer);
    fallbackPollTimer = null;
  }
}

function scheduleFallbackPoll(epoch: number): void {
  clearFallbackPollTimer();
  if (
    epoch !== sessionEpoch ||
    subscriberCount <= 0 ||
    isDocumentHidden() ||
    useNotificationStreamStore.getState().isConnected
  ) {
    return;
  }

  fallbackPollTimer = setTimeout(() => {
    fallbackPollTimer = null;
    if (
      epoch !== sessionEpoch ||
      subscriberCount <= 0 ||
      isDocumentHidden() ||
      useNotificationStreamStore.getState().isConnected
    ) {
      return;
    }
    void fetchNotifications();
  }, FALLBACK_POLL_INTERVAL_MS);
}

function handleNewNotification(data: unknown, epoch: number): void {
  if (epoch !== sessionEpoch || subscriberCount <= 0 || !data) return;

  let incoming: Notification[] = [];
  if (Array.isArray(data)) {
    incoming = data;
  } else if (typeof data === "object") {
    incoming = [data as Notification];
  }

  if (incoming.length === 0) return;

  useNotificationStreamStore.setState((state) => {
    const existingIds = new Set(state.notifications.map((n) => n.id));
    const newItems = incoming.filter((item) => item && item.id && !existingIds.has(item.id));
    if (newItems.length === 0) {
      // If updating an existing item (e.g. read status change from SSE)
      return {
        notifications: state.notifications.map((n) => {
          const match = incoming.find((item) => item && item.id === n.id);
          return match ? { ...n, ...match } : n;
        }),
      };
    }
    return { notifications: [...newItems, ...state.notifications] };
  });
}

function fetchNotifications(): Promise<void> {
  if (subscriberCount <= 0) {
    return Promise.resolve();
  }

  if (inFlightFetch) {
    return inFlightFetch;
  }

  clearFallbackPollTimer();
  const epoch = sessionEpoch;

  const run = (async () => {
    try {
      const response = await authorizedFetch("/notifications", {
        token: getToken(),
      });

      if (epoch !== sessionEpoch) return;

      if (!response.ok) {
        if (response.status === 401) {
          useNotificationStreamStore.setState({ isLoading: false });
          return;
        }
        throw new Error(`HTTP ${response.status}`);
      }

      const data = await response.json();
      if (epoch !== sessionEpoch) return;

      if (Array.isArray(data)) {
        useNotificationStreamStore.setState({
          notifications: data,
          error: null,
        });
      }
    } catch (err) {
      if (epoch === sessionEpoch) {
        useNotificationStreamStore.setState({
          error: err instanceof Error ? err : new Error("Failed to fetch notifications"),
        });
      }
    } finally {
      if (epoch === sessionEpoch) {
        inFlightFetch = null;
        useNotificationStreamStore.setState({ isLoading: false });
        if (
          subscriberCount > 0 &&
          !isDocumentHidden() &&
          !useNotificationStreamStore.getState().isConnected
        ) {
          scheduleFallbackPoll(epoch);
        }
      }
    }
  })();

  inFlightFetch = run;
  return run;
}

function connectStream(epoch: number): void {
  if (epoch !== sessionEpoch || subscriberCount <= 0 || isDocumentHidden()) {
    return;
  }

  clearReconnectTimer();

  if (eventSource) {
    eventSource.close();
    eventSource = null;
  }

  const streamUrl = buildAuthorizedEventSourceUrl("/notifications/stream", {
    token: getToken(),
  });

  try {
    const es = new EventSource(streamUrl);
    eventSource = es;

    es.onopen = () => {
      if (epoch !== sessionEpoch || subscriberCount <= 0) return;
      retryCount = 0;
      clearFallbackPollTimer();
      useNotificationStreamStore.setState({
        isConnected: true,
        error: null,
      });

      if (needsReconnectCatchUp) {
        needsReconnectCatchUp = false;
        if (!isDocumentHidden()) {
          void fetchNotifications();
        }
      }
    };

    const processEvent = (event: MessageEvent) => {
      if (epoch !== sessionEpoch || subscriberCount <= 0) return;
      try {
        const parsed = JSON.parse(event.data);
        handleNewNotification(parsed, epoch);
      } catch (err) {
        console.error("Failed to parse SSE notification payload:", err);
      }
    };

    es.onmessage = processEvent;
    es.addEventListener("notification", processEvent as EventListener);

    es.onerror = () => {
      if (epoch !== sessionEpoch || subscriberCount <= 0) return;
      needsReconnectCatchUp = true;
      useNotificationStreamStore.setState({ isConnected: false });
      es.close();
      if (eventSource === es) {
        eventSource = null;
      }

      if (isDocumentHidden()) {
        clearReconnectTimer();
        clearFallbackPollTimer();
        return;
      }

      // Exponential backoff delay: 1s, 2s, 4s, 8s, 16s, max 30s
      const backoffDelay = Math.min(1000 * Math.pow(2, retryCount), 30000);
      retryCount += 1;

      clearReconnectTimer();
      reconnectTimer = setTimeout(() => {
        reconnectTimer = null;
        if (epoch === sessionEpoch && subscriberCount > 0 && !isDocumentHidden()) {
          connectStream(epoch);
        }
      }, backoffDelay);

      scheduleFallbackPoll(epoch);
    };
  } catch (err) {
    if (epoch === sessionEpoch && subscriberCount > 0) {
      useNotificationStreamStore.setState({
        isConnected: false,
        error: err instanceof Error ? err : new Error("Failed to connect EventSource"),
      });
      scheduleFallbackPoll(epoch);
    }
  }
}

function handleVisibilityChange(): void {
  if (subscriberCount <= 0) return;
  const epoch = sessionEpoch;

  if (isDocumentHidden()) {
    clearFallbackPollTimer();
    clearReconnectTimer();
    return;
  }

  // Tab became visible: perform one guarded catch-up fetch and resume SSE/fallback if needed
  void fetchNotifications();
  if (!useNotificationStreamStore.getState().isConnected) {
    if (!eventSource) {
      connectStream(epoch);
    }
    scheduleFallbackPoll(epoch);
  }
}

function acquireNotificationStream(): void {
  subscriberCount += 1;
  if (subscriberCount === 1) {
    const epoch = sessionEpoch;
    if (typeof document !== "undefined" && !visibilityListenerAttached) {
      document.addEventListener("visibilitychange", handleVisibilityChange);
      visibilityListenerAttached = true;
    }
    if (!isDocumentHidden()) {
      void fetchNotifications();
      connectStream(epoch);
    }
  }
}

function releaseNotificationStream(): void {
  if (subscriberCount <= 0) return;
  subscriberCount -= 1;
  if (subscriberCount === 0) {
    sessionEpoch += 1;
    if (eventSource) {
      eventSource.close();
      eventSource = null;
    }
    clearReconnectTimer();
    clearFallbackPollTimer();
    inFlightFetch = null;
    retryCount = 0;
    needsReconnectCatchUp = false;
    if (typeof document !== "undefined" && visibilityListenerAttached) {
      document.removeEventListener("visibilitychange", handleVisibilityChange);
      visibilityListenerAttached = false;
    }
    useNotificationStreamStore.setState({ ...INITIAL_STATE });
  }
}

async function markRead(id: string): Promise<void> {
  useNotificationStreamStore.setState((state) => ({
    notifications: state.notifications.map((n) =>
      n.id === id ? { ...n, read: true } : n,
    ),
  }));

  try {
    await authorizedFetch(`/notifications/${id}/read`, {
      method: "PATCH",
      token: getToken(),
    });
  } catch (err) {
    console.error("Failed to mark notification as read:", err);
  }
}

async function markAllRead(): Promise<void> {
  useNotificationStreamStore.setState((state) => ({
    notifications: state.notifications.map((n) => ({ ...n, read: true })),
  }));

  try {
    await authorizedFetch("/notifications/read-all", {
      method: "PATCH",
      token: getToken(),
    });
  } catch (err) {
    console.error("Failed to mark all notifications as read:", err);
  }
}

/**
 * Custom hook backed by a reference-counted singleton store to stream real-time notifications
 * via EventSource (SSE) with exponential backoff auto-reconnection and visibility-aware
 * guarded fallback polling when SSE is disconnected.
 */
export function useNotificationStream(): UseNotificationStreamReturn {
  useEffect(() => {
    acquireNotificationStream();
    return () => {
      releaseNotificationStream();
    };
  }, []);

  const { notifications, isConnected, isLoading, error } =
    useNotificationStreamStore(
      useShallow((state) => ({
        notifications: state.notifications,
        isConnected: state.isConnected,
        isLoading: state.isLoading,
        error: state.error,
      })),
    );

  const unreadCount = useMemo(() => {
    return notifications.reduce((acc, n) => acc + (n.read ? 0 : 1), 0);
  }, [notifications]);

  return {
    notifications,
    unreadCount,
    isConnected,
    isLoading,
    error,
    markRead,
    markAllRead,
    refetch: fetchNotifications,
  };
}
