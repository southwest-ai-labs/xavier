use parking_lot::Mutex;
use std::collections::HashMap;
use std::sync::Arc;
use xavier::agents::rate_limit::RateLimitManager;
use xavier::app::proxy_use_case::ProxyUseCase;
use xavier::coordination::{KeyLendingEngine, XavierEventBus};
use xavier::domain::proxy::{ProxyChatCommand, ProxyError};
use xavier::secrets::audit::QmdAuditLogger;

#[tokio::test]
async fn test_proxy_use_case_rate_limited() {
    // Use a private metrics pool so other tests cannot affect provider cooldowns.
    let rate_manager = std::sync::Arc::new(RateLimitManager::new_with_project(
        "test_proxy_integration_rate_limited",
    ));
    rate_manager.init_schema_async().await.unwrap();
    let prompt_cache = Arc::new(Mutex::new(HashMap::new()));

    let providers = [
        "opencode-go",
        "deepseek",
        "groq",
        "openrouter",
        "google",
        "openai",
        "anthropic",
        "managed-local",
        "local",
        "ollama",
    ];
    for p in providers {
        rate_manager.report_429(p, 10).await.unwrap();
    }

    let use_case = ProxyUseCase::new(rate_manager, prompt_cache);
    let audit_logger = Box::new(QmdAuditLogger::new());
    let event_bus = XavierEventBus::new(10);
    let secrets_engine = Arc::new(KeyLendingEngine::new(audit_logger, Some(event_bus.clone())));

    let cmd = ProxyChatCommand {
        model: "test-model".into(),
        messages: vec![serde_json::json!({"role": "user", "content": "hello"})],
        temperature: None,
        max_tokens: None,
        lease_token: None,
    };

    let provider_env = [
        ("OPENAI_API_KEY", "test-key"),
        ("OPENAI_BASE_URL", "http://127.0.0.1:9/v1"),
    ];
    let saved_env = provider_env.map(|(key, _)| std::env::var_os(key));
    for (key, value) in provider_env {
        std::env::set_var(key, value);
    }
    let result = use_case
        .execute_secured(cmd, false, secrets_engine, event_bus)
        .await;
    for ((key, _), saved) in provider_env.into_iter().zip(saved_env) {
        match saved {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }

    assert!(
        matches!(result, Err(ProxyError::RateLimited)),
        "Expected RateLimited, got {:?}",
        result
    );
}

// Sandbox HOME/XDG/XAVIER_* dirs before main: tests must never touch the real ~/.xavier.
xavier::isolate_test_process!();
