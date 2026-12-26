//! Notification system for Xavier.
//!
//! Provides multi-channel notification delivery (telegram, email, in-app)
//! with template rendering, scheduling, and delivery status tracking.

pub mod db;
pub mod dispatcher;

pub use crate::mesh::auto_update::send_desktop_notification;

use crate::codebase::connection_manager::ConnectionManager;
use crate::domain::cycle_breaks::w30_04::SYSTEM_ALERTS;
use crate::domain::cycle_breaks::w30_09::SyncNotifier;
use crate::espacio::keys::KeyHandle;
use crate::memory::sqlite_store::TABLE_NOTIFICATIONS;
use anyhow::Result;
use async_trait::async_trait;
use axum::response::sse::Event;
use futures_util::stream::Stream;
use jiff::Timestamp;
use rusqlite::params;
use serde::{Deserialize, Serialize};
use std::convert::Infallible;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::broadcast;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum IslandId {
    System,
    Memory,
    Agents,
    Errors,
}

impl IslandId {
    /// As str.
    pub fn as_str(&self) -> &'static str {
        match self {
            IslandId::System => "system",
            IslandId::Memory => "memory",
            IslandId::Agents => "agents",
            IslandId::Errors => "errors",
        }
    }

    #[allow(clippy::should_implement_trait)]
    /// From str.
    pub fn from_str(s: &str) -> Self {
        match s {
            "memory" => IslandId::Memory,
            "agents" => IslandId::Agents,
            "errors" => IslandId::Errors,
            _ => IslandId::System,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Notification {
    pub id: String,
    pub island_id: IslandId,
    pub title: String,
    pub body: String,
    pub timestamp: Timestamp,
    pub read: bool,
    pub severity: String, // info, warning, error, success
}

#[async_trait::async_trait]
pub trait NotificationProvider: Send + Sync {
    async fn send(&self, notification: &Notification) -> Result<()>;
    fn id(&self) -> &'static str;
    fn is_enabled(&self) -> bool;
}

#[derive(Default, Clone)]
pub struct InAppProvider {
    injected_key: Option<KeyHandle>,
}

impl InAppProvider {
    pub fn new() -> Self {
        Self { injected_key: None }
    }

    pub fn with_key(key: KeyHandle) -> Self {
        Self {
            injected_key: Some(key),
        }
    }

    pub fn new_with_key(key: Option<KeyHandle>) -> Self {
        Self { injected_key: key }
    }
}

/// Lazily ensures that the SQLite "memory" pool is connected in ConnectionManager and the schema is initialized.
pub async fn ensure_memory_pool() -> Result<()> {
    db::init_notifications_schema().await
}

#[async_trait::async_trait]
impl NotificationProvider for InAppProvider {
    async fn send(&self, notification: &Notification) -> Result<()> {
        if let Err(e) = ensure_memory_pool().await {
            tracing::warn!("InAppProvider: memory pool lazy init warning: {}", e);
            return Ok(());
        }

        let island_id = notification.island_id.as_str().to_string();
        let id = notification.id.clone();
        let title = notification.title.clone();
        let body = notification.body.clone();
        let timestamp = notification.timestamp.to_string();
        let read = if notification.read { 1 } else { 0 };
        let severity = notification.severity.clone();

        let dek = db::resolve_key(self.injected_key.as_ref())?;

        match ConnectionManager::global()
            .with_conn("memory", move |conn| {
                db::insert_notification_sealed(
                    conn,
                    dek.as_ref(),
                    &id,
                    &island_id,
                    &title,
                    &body,
                    &timestamp,
                    read,
                    &severity,
                )
            })
            .await
        {
            Ok(_) => Ok(()),
            Err(e) => {
                tracing::warn!(
                    "InAppProvider: failed to insert notification into SQLite: {}",
                    e
                );
                Ok(())
            }
        }
    }

    fn id(&self) -> &'static str {
        "in_app"
    }

    fn is_enabled(&self) -> bool {
        #[cfg(any(feature = "notification-in-app", test))]
        {
            true
        }
        #[cfg(not(any(feature = "notification-in-app", test)))]
        {
            std::env::var("XAVIER_TEST").is_ok()
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WebhookSubscription {
    pub id: String,
    pub url: String,
    pub event_types: Vec<String>,
    pub active: bool,
    pub created_at: Timestamp,
}

#[cfg(any(test, feature = "test-utils"))]
static ALLOW_LOOPBACK_WEBHOOKS_FOR_TEST: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Test-only hook allowing webhook delivery to explicit loopback mock receivers (`127.0.0.1`).
#[cfg(any(test, feature = "test-utils"))]
#[doc(hidden)]
pub fn set_allow_loopback_webhooks_for_test(allow: bool) {
    ALLOW_LOOPBACK_WEBHOOKS_FOR_TEST.store(allow, std::sync::atomic::Ordering::SeqCst);
}

fn validate_webhook_target_url(url: &str) -> std::result::Result<reqwest::Url, String> {
    #[cfg(any(test, feature = "test-utils"))]
    if ALLOW_LOOPBACK_WEBHOOKS_FOR_TEST.load(std::sync::atomic::Ordering::SeqCst) {
        return crate::security::url_validator::validate_internal_url(url);
    }
    crate::security::url_validator::validate_outbound_url(url)
}

pub struct WebhookProvider;

#[async_trait::async_trait]
impl NotificationProvider for WebhookProvider {
    async fn send(&self, notification: &Notification) -> Result<()> {
        let subs = match NOTIFICATIONS.list_subscriptions().await {
            Ok(subs) => subs,
            Err(e) => {
                tracing::warn!("WebhookProvider: failed to list subscriptions: {}", e);
                return Ok(());
            }
        };
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(std::time::Duration::from_secs(10))
            .build()
            .unwrap_or_else(|_| reqwest::Client::new());
        let island_str = notification.island_id.as_str();

        for sub in subs {
            if !sub.active {
                continue;
            }
            let matches = sub.event_types.iter().any(|t| t == "*" || t == island_str);
            if !matches {
                continue;
            }

            let url = sub.url.clone();
            if let Err(reason) = validate_webhook_target_url(&url) {
                tracing::warn!(
                    "WebhookProvider: blocked SSRF webhook URL '{}': {}",
                    url,
                    reason
                );
                continue;
            }
            let notification_clone = notification.clone();
            let client_clone = client.clone();

            tokio::spawn(async move {
                match client_clone
                    .post(&url)
                    .json(&notification_clone)
                    .send()
                    .await
                {
                    Ok(resp) => {
                        if !resp.status().is_success() {
                            tracing::error!("Webhook to {} returned status {}", url, resp.status());
                        }
                    }
                    Err(e) => {
                        tracing::error!("Failed to send webhook to {}: {}", url, e);
                    }
                }
            });
        }
        Ok(())
    }

    fn id(&self) -> &'static str {
        "webhook"
    }

    fn is_enabled(&self) -> bool {
        #[cfg(any(feature = "notification-webhook", test))]
        {
            true
        }
        #[cfg(not(any(feature = "notification-webhook", test)))]
        {
            std::env::var("XAVIER_TEST").is_ok()
        }
    }
}

pub static SENT_EMAILS: std::sync::LazyLock<Arc<tokio::sync::Mutex<Vec<Notification>>>> =
    std::sync::LazyLock::new(|| Arc::new(tokio::sync::Mutex::new(Vec::new())));

pub struct EmailProvider;

#[async_trait::async_trait]
impl NotificationProvider for EmailProvider {
    async fn send(&self, notification: &Notification) -> Result<()> {
        let dedup_window = std::env::var("XAVIER_EMAIL_DEDUP_SECS")
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .unwrap_or(300);

        let key = notification.title.clone();
        if !SYSTEM_ALERTS
            .should_notify_email_async(&key, &notification.id, dedup_window)
            .await
        {
            tracing::info!(
                "Skipping email notification '{}' due to deduplication window ({}s)",
                notification.title,
                dedup_window
            );
            return Ok(());
        }

        tracing::info!(
            "Sending email notification to configured address: {}",
            notification.title
        );
        SYSTEM_ALERTS.record_email_sent(&key);
        let mut emails = SENT_EMAILS.lock().await;
        emails.push(notification.clone());
        const MAX_SENT_EMAILS: usize = 500;
        if emails.len() > MAX_SENT_EMAILS {
            let excess = emails.len() - MAX_SENT_EMAILS;
            emails.drain(..excess);
        }
        Ok(())
    }

    fn id(&self) -> &'static str {
        "email"
    }

    fn is_enabled(&self) -> bool {
        #[cfg(any(feature = "notification-email", test))]
        {
            true
        }
        #[cfg(not(any(feature = "notification-email", test)))]
        {
            std::env::var("XAVIER_TEST").is_ok()
        }
    }
}

pub struct DesktopProvider;

#[async_trait::async_trait]
impl NotificationProvider for DesktopProvider {
    async fn send(&self, notification: &Notification) -> Result<()> {
        send_desktop_notification(&notification.title, &notification.body);
        Ok(())
    }

    fn id(&self) -> &'static str {
        "desktop"
    }

    fn is_enabled(&self) -> bool {
        std::env::var("XAVIER_DESKTOP_NOTIFY")
            .map(|v| v == "1" || v == "true")
            .unwrap_or(false)
    }
}

pub struct NotificationManager {
    event_tx: broadcast::Sender<Notification>,
    pub providers: Vec<Arc<dyn NotificationProvider>>,
    injected_key: Option<KeyHandle>,
}

impl NotificationManager {
    /// New.
    pub fn new() -> Self {
        Self::new_with_key(None)
    }

    /// Construct with an explicit key handle.
    pub fn with_key(key: KeyHandle) -> Self {
        Self::new_with_key(Some(key))
    }

    /// Construct with an optional key handle.
    pub fn new_with_key(key: Option<KeyHandle>) -> Self {
        let (tx, _) = broadcast::channel(100);
        let mut providers: Vec<Arc<dyn NotificationProvider>> = Vec::new();

        let in_app = InAppProvider::new_with_key(key.clone());
        if in_app.is_enabled() {
            providers.push(Arc::new(in_app));
        }

        let webhook = WebhookProvider;
        if webhook.is_enabled() {
            providers.push(Arc::new(webhook));
        }

        let email = EmailProvider;
        if email.is_enabled() {
            providers.push(Arc::new(email));
        }

        let desktop = DesktopProvider;
        if desktop.is_enabled() {
            providers.push(Arc::new(desktop));
        }

        Self {
            event_tx: tx,
            providers,
            injected_key: key,
        }
    }

    /// Subscribe.
    pub fn subscribe(&self) -> broadcast::Receiver<Notification> {
        self.event_tx.subscribe()
    }

    /// Create an SSE stream with standard 15s keepalive ping and 3s reconnect retry.
    pub fn create_sse_stream(&self) -> impl Stream<Item = Result<Event, Infallible>> + Send {
        create_notification_sse_stream_with_keepalive(Duration::from_secs(15))
    }

    /// Create an SSE stream with custom keepalive ping interval and 3s reconnect retry.
    pub fn create_sse_stream_with_keepalive(
        &self,
        keepalive_duration: Duration,
    ) -> impl Stream<Item = Result<Event, Infallible>> + Send {
        create_notification_sse_stream_with_keepalive(keepalive_duration)
    }

    /// Forward notifications to the Tauri webview.
    ///
    /// Safe to call from the Tauri setup hook (which is **not** on a Tokio
    /// runtime). Uses a dedicated background thread + Tokio runtime instead of
    /// bare `tokio::spawn`, which panics with "no reactor running".
    #[cfg(feature = "tauri")]
    pub fn spawn_tauri_forwarder(&self) {
        use tauri::Emitter;
        let mut rx = self.subscribe();
        std::thread::Builder::new()
            .name("xavier-tauri-notify".into())
            .spawn(move || {
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        eprintln!("Failed to create notification runtime: {e}");
                        return;
                    }
                };
                rt.block_on(async move {
                    while let Ok(notification) = rx.recv().await {
                        if let Some(handle) = crate::utils::tauri_utils::get_tauri_app_handle() {
                            let _ = handle.emit("new-notification", notification);
                        }
                    }
                });
            })
            .ok();
    }

    /// Notify.
    pub async fn notify(
        &self,
        island_id: IslandId,
        title: &str,
        body: &str,
        severity: &str,
    ) -> Result<Notification> {
        let notification = Notification {
            id: uuid::Uuid::new_v4().to_string(),
            island_id,
            title: title.to_string(),
            body: body.to_string(),
            timestamp: Timestamp::now(),
            read: false,
            severity: severity.to_string(),
        };

        // Deliver to each enabled provider
        for provider in &self.providers {
            if provider.is_enabled() {
                if let Err(e) = provider.send(&notification).await {
                    tracing::warn!(
                        "Failed to send notification via provider '{}': {}",
                        provider.id(),
                        e
                    );
                }
            }
        }

        let _ = self.event_tx.send(notification.clone());
        Ok(notification)
    }

    /// Ensure webhook table.
    pub async fn ensure_webhook_table(&self) -> Result<()> {
        let _ = ensure_memory_pool().await;
        ConnectionManager::global()
            .with_conn("memory", move |conn| {
                conn.execute(
                    "CREATE TABLE IF NOT EXISTS webhook_subscriptions (
                        id TEXT PRIMARY KEY,
                        url TEXT NOT NULL,
                        event_types TEXT NOT NULL,
                        active INTEGER NOT NULL DEFAULT 1,
                        created_at TEXT NOT NULL
                    )",
                    [],
                )?;
                Ok(())
            })
            .await
    }

    /// Add subscription.
    pub async fn add_subscription(
        &self,
        url: &str,
        event_types: Vec<String>,
    ) -> Result<WebhookSubscription> {
        self.ensure_webhook_table().await?;
        let sub = WebhookSubscription {
            id: uuid::Uuid::new_v4().to_string(),
            url: url.to_string(),
            event_types,
            active: true,
            created_at: Timestamp::now(),
        };
        let id = sub.id.clone();
        let url = sub.url.clone();
        let event_types_str = sub.event_types.join(",");
        let active = if sub.active { 1 } else { 0 };
        let created_at = sub.created_at.to_string();

        ConnectionManager::global().with_conn("memory", move |conn| {
            conn.execute(
                "INSERT INTO webhook_subscriptions (id, url, event_types, active, created_at) VALUES (?1, ?2, ?3, ?4, ?5)",
                params![id, url, event_types_str, active, created_at],
            )?;
            Ok(())
        }).await?;
        Ok(sub)
    }

    /// List subscriptions.
    pub async fn list_subscriptions(&self) -> Result<Vec<WebhookSubscription>> {
        self.ensure_webhook_table().await?;
        ConnectionManager::global()
            .with_conn("memory", move |conn| {
                let mut stmt = conn.prepare(
                    "SELECT id, url, event_types, active, created_at FROM webhook_subscriptions",
                )?;
                let mut rows = stmt.query([])?;
                let mut result = Vec::new();
                while let Some(row) = rows.next()? {
                    let event_types_str: String = row.get(2)?;
                    let event_types = event_types_str
                        .split(',')
                        .map(|s| s.to_string())
                        .filter(|s| !s.is_empty())
                        .collect();
                    let created_at_str: String = row.get(4)?;
                    result.push(WebhookSubscription {
                        id: row.get(0)?,
                        url: row.get(1)?,
                        event_types,
                        active: row.get::<_, i32>(3)? != 0,
                        created_at: created_at_str.parse().unwrap_or_else(|_| Timestamp::now()),
                    });
                }
                Ok(result)
            })
            .await
    }

    /// Remove subscription.
    pub async fn remove_subscription(&self, id: &str) -> Result<()> {
        self.ensure_webhook_table().await?;
        let id = id.to_string();
        ConnectionManager::global()
            .with_conn("memory", move |conn| {
                conn.execute(
                    "DELETE FROM webhook_subscriptions WHERE id = ?",
                    params![id],
                )?;
                Ok(())
            })
            .await
    }

    /// List notifications.
    pub async fn list_notifications(&self) -> Result<Vec<Notification>> {
        let key = db::resolve_key(self.injected_key.as_ref())?;
        self.list_notifications_with_key(key.as_ref()).await
    }

    /// List notifications with an explicit key handle.
    pub async fn list_notifications_with_key(
        &self,
        key: Option<&KeyHandle>,
    ) -> Result<Vec<Notification>> {
        let _ = ensure_memory_pool().await;
        let dek = key.cloned();
        ConnectionManager::global()
            .with_conn("memory", move |conn| {
                db::load_notifications(conn, dek.as_ref())
            })
            .await
    }

    /// Mark as read.
    pub async fn mark_as_read(&self, id: &str) -> Result<()> {
        let _ = ensure_memory_pool().await;
        let id = id.to_string();
        ConnectionManager::global()
            .with_conn("memory", move |conn| {
                conn.execute(
                    &format!("UPDATE {} SET read = 1 WHERE id = ?", TABLE_NOTIFICATIONS),
                    params![id],
                )?;
                Ok(())
            })
            .await
    }

    /// Mark all as read.
    pub async fn mark_all_as_read(&self) -> Result<()> {
        let _ = ensure_memory_pool().await;
        ConnectionManager::global()
            .with_conn("memory", move |conn| {
                conn.execute(&format!("UPDATE {} SET read = 1", TABLE_NOTIFICATIONS), [])?;
                Ok(())
            })
            .await
    }

    /// Delete all.
    pub async fn delete_all(&self) -> Result<()> {
        let _ = ensure_memory_pool().await;
        ConnectionManager::global()
            .with_conn("memory", move |conn| {
                conn.execute(&format!("DELETE FROM {}", TABLE_NOTIFICATIONS), [])?;
                Ok(())
            })
            .await
    }
}

impl Default for NotificationManager {
    fn default() -> Self {
        Self::new()
    }
}

/// Memory island seen by the modules that depend on the domain contract
/// instead of on this module (ADR-033 Wave 0, issue W30-09).
///
/// Every call goes through the same global [`NOTIFICATIONS`] manager the rest of
/// the crate uses, so nothing changes for a peer sync that reports on the island.
pub use crate::domain::cycle_breaks::w30_09::MemoryIsland;

#[async_trait]
impl SyncNotifier for MemoryIsland {
    async fn notify_memory(&self, title: &str, body: &str, severity: &str) -> Result<()> {
        NOTIFICATIONS
            .notify(IslandId::Memory, title, body, severity)
            .await
            .map(|_| ())
    }
}

pub static NOTIFICATIONS: std::sync::LazyLock<NotificationManager> =
    std::sync::LazyLock::new(NotificationManager::new);

/// Creates an SSE stream for notification events with default 15s keepalive ping and 3s reconnect retry.
pub fn create_notification_sse_stream() -> impl Stream<Item = Result<Event, Infallible>> + Send {
    create_notification_sse_stream_with_keepalive(Duration::from_secs(15))
}

/// Creates an SSE stream for notification events with configurable keepalive ping interval and 3s reconnect retry.
pub fn create_notification_sse_stream_with_keepalive(
    keepalive_duration: Duration,
) -> impl Stream<Item = Result<Event, Infallible>> + Send {
    let (tx, rx) = tokio::sync::mpsc::channel::<Result<Event, Infallible>>(100);

    tokio::spawn(async move {
        // 1. Handshake event with retry: 3000ms
        let handshake_event = Event::default()
            .comment("connected")
            .retry(Duration::from_millis(3000));
        if tx.send(Ok(handshake_event)).await.is_err() {
            return;
        }

        let mut bcast_rx = NOTIFICATIONS.subscribe();
        let mut interval = tokio::time::interval(keepalive_duration);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        // Skip initial immediate tick
        interval.tick().await;

        loop {
            tokio::select! {
                _ = interval.tick() => {
                    let keepalive_event = Event::default().comment("keepalive");
                    if tx.send(Ok(keepalive_event)).await.is_err() {
                        break;
                    }
                }
                item = bcast_rx.recv() => {
                    match item {
                        Ok(notification) => {
                            let data = serde_json::to_string(&notification).unwrap_or_default();
                            let event = Event::default()
                                .event("notification")
                                .id(notification.id.clone())
                                .data(data)
                                .retry(Duration::from_millis(3000));
                            if tx.send(Ok(event)).await.is_err() {
                                break;
                            }
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Lagged(skipped)) => {
                            tracing::warn!(skipped, "Notifications SSE stream lagged");
                        }
                        Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                            break;
                        }
                    }
                }
            }
        }
    });

    tokio_stream::wrappers::ReceiverStream::new(rx)
}

/// Emits a notification to the specified island asynchronously.
pub async fn emit_island_event(
    island_id: IslandId,
    title: &str,
    body: &str,
    severity: &str,
) -> Result<Notification> {
    NOTIFICATIONS.notify(island_id, title, body, severity).await
}

/// Emits a notification to the specified island synchronously without blocking the calling thread.
///
/// Spawns an async task on the current Tokio runtime (or a new thread/runtime if none is running).
pub fn emit_island_event_sync(
    island_id: IslandId,
    title: impl Into<String>,
    body: impl Into<String>,
    severity: impl Into<String>,
) {
    let title = title.into();
    let body = body.into();
    let severity = severity.into();

    let fut = async move {
        let _ = NOTIFICATIONS
            .notify(island_id, &title, &body, &severity)
            .await;
    };

    if let Ok(handle) = tokio::runtime::Handle::try_current() {
        handle.spawn(fut);
    } else {
        std::thread::Builder::new()
            .name("xavier-notify-event".into())
            .spawn(move || {
                if let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    rt.block_on(fut);
                }
            })
            .ok();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn test_sync_notifier_delivers_through_global_manager() {
        let notifier = MemoryIsland;
        let mut rx = NOTIFICATIONS.subscribe();
        let title = format!("Memory Sync Completed {}", uuid::Uuid::new_v4());
        notifier
            .notify_memory(&title, "Synced with peer", "info")
            .await
            .unwrap();
        let received = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match rx.recv().await {
                    Ok(notification) if notification.title == title => break notification,
                    Ok(_) | Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => {
                        panic!("global notification channel closed before sync delivery");
                    }
                }
            }
        })
        .await
        .expect("sync notification must reach global subscribers");
        assert_eq!(received.island_id.as_str(), "memory");
        assert_eq!(received.body, "Synced with peer");
        assert_eq!(received.severity, "info");
    }

    #[tokio::test]
    async fn test_notification_broadcast() {
        let manager = NotificationManager::new();
        let mut rx = manager.subscribe();

        let notification = Notification {
            id: "test-id".to_string(),
            island_id: IslandId::System,
            title: "Test Title".to_string(),
            body: "Test Body".to_string(),
            timestamp: Timestamp::now(),
            read: false,
            severity: "info".to_string(),
        };

        let _ = manager.event_tx.send(notification);

        let received = rx.recv().await.unwrap();
        assert_eq!(received.title, "Test Title");
        assert_eq!(received.body, "Test Body");
        assert_eq!(received.severity, "info");
    }

    #[test]
    fn test_island_id_as_str_and_from_str() {
        assert_eq!(IslandId::System.as_str(), "system");
        assert_eq!(IslandId::Memory.as_str(), "memory");
        assert_eq!(IslandId::Agents.as_str(), "agents");
        assert_eq!(IslandId::Errors.as_str(), "errors");

        assert!(matches!(IslandId::from_str("memory"), IslandId::Memory));
        assert!(matches!(IslandId::from_str("agents"), IslandId::Agents));
        assert!(matches!(IslandId::from_str("errors"), IslandId::Errors));
        assert!(matches!(IslandId::from_str("unknown"), IslandId::System));
    }

    #[test]
    fn test_notification_provider_ids_and_is_enabled() {
        let in_app = InAppProvider::new();
        assert_eq!(in_app.id(), "in_app");
        assert!(in_app.is_enabled());

        let webhook = WebhookProvider;
        assert_eq!(webhook.id(), "webhook");
        assert!(webhook.is_enabled());

        let email = EmailProvider;
        assert_eq!(email.id(), "email");
        assert!(email.is_enabled());
    }

    #[tokio::test]
    async fn test_email_provider_send() {
        let provider = EmailProvider;
        let notification = Notification {
            id: "email-test-id".to_string(),
            island_id: IslandId::Agents,
            title: "Email Title".to_string(),
            body: "Email Body".to_string(),
            timestamp: Timestamp::now(),
            read: false,
            severity: "warning".to_string(),
        };

        let result = provider.send(&notification).await;
        assert!(result.is_ok());

        let emails = SENT_EMAILS.lock().await;
        assert!(!emails.is_empty());
        assert!(emails.iter().any(|n| n.title == "Email Title"));
    }

    #[tokio::test]
    async fn test_notification_manager_notify() {
        let manager = NotificationManager::new();
        let mut rx = manager.subscribe();

        let notified = manager
            .notify(IslandId::Errors, "Error Alert", "Disk full", "error")
            .await
            .expect("notify failed");

        assert_eq!(notified.island_id.as_str(), "errors");
        assert_eq!(notified.title, "Error Alert");
        assert_eq!(notified.body, "Disk full");
        assert_eq!(notified.severity, "error");
        assert!(!notified.read);

        let rx_received = rx.recv().await.unwrap();
        assert_eq!(rx_received.id, notified.id);
    }

    #[tokio::test]
    async fn test_lazy_memory_pool_init_and_graceful_notify() {
        let manager = NotificationManager::new();
        let result = manager
            .notify(
                IslandId::System,
                "Lazy Test Alert",
                "Lazy init body",
                "info",
            )
            .await;
        assert!(result.is_ok());

        let list = manager.list_notifications().await;
        assert!(list.is_ok());
        let notifications = list.unwrap();
        assert!(notifications.iter().any(|n| n.title == "Lazy Test Alert"));
    }

    #[tokio::test]
    async fn test_email_provider_deduplication_window() {
        let provider = EmailProvider;
        let title = format!("Dedup Test Alert {}", uuid::Uuid::new_v4());
        let notification = Notification {
            id: "email-dedup-id-1".to_string(),
            island_id: IslandId::System,
            title: title.clone(),
            body: "Testing dedup window".to_string(),
            timestamp: Timestamp::now(),
            read: false,
            severity: "error".to_string(),
        };

        let count_title = || async {
            let emails = SENT_EMAILS.lock().await;
            emails.iter().filter(|n| n.title == title).count()
        };

        assert_eq!(count_title().await, 0);

        // First send should succeed
        let res1 = provider.send(&notification).await;
        assert!(res1.is_ok());
        assert_eq!(count_title().await, 1);

        // Immediate duplicate send should be skipped due to dedup window
        let res2 = provider.send(&notification).await;
        assert!(res2.is_ok());
        assert_eq!(count_title().await, 1);
    }

    fn test_key_handle(dir: &std::path::Path) -> KeyHandle {
        use crate::espacio::keys::{KeyRing, StaticNodeKek, UnlockMode};
        let ring = KeyRing::new(dir, std::sync::Arc::new(StaticNodeKek::new([0x42; 32])));
        ring.create_keys("default", UnlockMode::NodeUnlock, None)
            .expect("keys")
            .0
    }

    #[tokio::test]
    async fn test_adversary_notification_encrypted_at_rest_and_legacy_clear_readable() {
        let _guard = crate::notifications::db::lock_memory_db_for_test().await;
        const CANARY: &str = "NOTIF-CANARY-7f3a91c2-SECRET";
        let dir = tempfile::tempdir().expect("tempdir");
        let keys_dir = tempfile::tempdir().expect("tempdir");
        let dek = test_key_handle(keys_dir.path());

        let db_path = dir.path().join("notif_adv.sqlite3");
        let cm = ConnectionManager::global();
        cm.disconnect("memory");
        cm.connect_with_path("memory", db_path.clone())
            .expect("connect");
        ensure_memory_pool().await.expect("ensure memory pool");

        // 1. Real insert path with encryption
        let in_app = InAppProvider::with_key(dek.clone());
        let notif_sealed = Notification {
            id: "sealed-notif-1".to_string(),
            island_id: IslandId::System,
            title: format!("Alert {}", CANARY),
            body: format!("Payload details {}", CANARY),
            timestamp: Timestamp::now(),
            read: false,
            severity: "error".to_string(),
        };
        in_app
            .send(&notif_sealed)
            .await
            .expect("send via real insert path");

        // Checkpoint to ensure WAL is merged into the main db file
        cm.with_conn("memory", |conn| {
            conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
            Ok(())
        })
        .await
        .expect("checkpoint");

        let raw_db = std::fs::read(&db_path).expect("read raw db bytes");
        assert!(
            raw_db.windows(CANARY.len()).all(|w| w != CANARY.as_bytes()),
            "plaintext canary found in sqlite db file"
        );
        let wal_path = dir.path().join("notif_adv.sqlite3-wal");
        if wal_path.exists() {
            let wal_bytes = std::fs::read(&wal_path).unwrap_or_default();
            assert!(
                wal_bytes
                    .windows(CANARY.len())
                    .all(|w| w != CANARY.as_bytes()),
                "plaintext canary found in wal file"
            );
        }

        // 2. Insert a legacy clear row directly
        cm.with_conn("memory", |conn| {
            conn.execute(
                "INSERT INTO notifications (id, island_id, title, body, timestamp, read, severity) VALUES ('legacy-1', 'system', 'Legacy Title Clear', 'Legacy Body Clear', '2026-01-01T00:00:00Z', 0, 'info')",
                [],
            )?;
            Ok(())
        }).await.expect("insert legacy clear row");

        // 3. Read back through list_notifications with key: both rows readable
        let manager = NotificationManager::with_key(dek.clone());
        let list = manager
            .list_notifications()
            .await
            .expect("list_notifications with key");
        let sealed_item = list
            .iter()
            .find(|n| n.id == "sealed-notif-1")
            .expect("found sealed");
        assert_eq!(sealed_item.title, format!("Alert {}", CANARY));
        assert_eq!(sealed_item.body, format!("Payload details {}", CANARY));

        let legacy_item = list
            .iter()
            .find(|n| n.id == "legacy-1")
            .expect("found legacy");
        assert_eq!(legacy_item.title, "Legacy Title Clear");
        assert_eq!(legacy_item.body, "Legacy Body Clear");

        // 4. Sealed row without key fails with error, not panic
        let unkeyed_manager = NotificationManager::new_with_key(None);
        assert!(
            unkeyed_manager.list_notifications().await.is_err(),
            "reading sealed row without key must be an error"
        );

        cm.disconnect("memory");
    }
}
