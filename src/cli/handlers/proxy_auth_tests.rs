use serde_json::json;
use std::sync::Arc;
use xavier_lib::agents::rate_limit::RateLimitManager;
use xavier_lib::app::proxy_use_case::ProxyUseCase;
use xavier_lib::coordination::secrets::KeyLendingEngine;
use xavier_lib::domain::proxy::ProxyError;
use xavier_lib::secrets::audit::QmdAuditLogger;

#[tokio::test]
#[serial_test::serial(proxy_provider_env)]
async fn test_proxy_auth_and_rate_limit() {
    let rate_manager = Arc::new(RateLimitManager::new_with_project("test_proxy_auth"));
    rate_manager.init_schema_async().await.unwrap();

    let audit_logger = Box::new(QmdAuditLogger::new());
    let secrets_engine = Arc::new(KeyLendingEngine::new(audit_logger, None));

    let prompt_cache = Arc::new(parking_lot::Mutex::new(std::collections::HashMap::new()));
    let proxy = ProxyUseCase::new(rate_manager.clone(), prompt_cache);

    let agent_id = "test-agent";
    let lease = secrets_engine
        .lend("test-key", Some("secret-value"), agent_id, 3600)
        .await
        .unwrap();
    let token = lease.token;

    let cmd = xavier_lib::domain::proxy::ProxyChatCommand {
        model: "gpt-4".to_string(),
        messages: vec![json!({"role": "user", "content": "hello"})],
        temperature: None,
        max_tokens: None,
        lease_token: Some(token.clone()),
    };

    for provider in ["deepseek", "groq", "openrouter", "google"] {
        rate_manager.report_429(provider, 10).await.unwrap();
    }

    let expired_lease = secrets_engine
        .lend("expired-key", Some("secret-value"), agent_id, 0)
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(10)).await; // Ensure it's expired

    let cmd_expired = xavier_lib::domain::proxy::ProxyChatCommand {
        model: "gpt-4".to_string(),
        messages: vec![json!({"role": "user", "content": "hello"})],
        temperature: None,
        max_tokens: None,
        lease_token: Some(expired_lease.token),
    };

    // The first request is allowed at 99, then counts toward the limit of 100.
    for _ in 0..99 {
        rate_manager
            .track_request(&format!("lease:{token}"), 0, 200, 0.0, false)
            .await
            .unwrap();
    }

    let mut server = mockito::Server::new_async().await;
    let completion = server
        .mock("POST", "/v1/chat/completions")
        .match_header("authorization", "Bearer secret-value")
        .with_status(200)
        .with_header("content-type", "application/json")
        .with_body(r#"{"choices":[{"message":{"role":"assistant","content":"hello"}}]}"#)
        .create_async()
        .await;
    let provider_env = [
        ("OPENAI_API_KEY", "test-key".to_owned()),
        ("OPENAI_BASE_URL", format!("{}/v1", server.url())),
    ];
    let saved_env = provider_env
        .each_ref()
        .map(|(key, _)| std::env::var_os(key));
    for (key, value) in &provider_env {
        std::env::set_var(key, value);
    }

    let accepted = proxy
        .execute_secured(
            cmd.clone(),
            true,
            secrets_engine.clone(),
            xavier_lib::coordination::XavierEventBus::new(1),
        )
        .await;

    let limited = proxy
        .execute_secured(
            cmd,
            true,
            secrets_engine.clone(),
            xavier_lib::coordination::XavierEventBus::new(1),
        )
        .await;
    let expired = proxy
        .execute_secured(
            cmd_expired,
            true,
            secrets_engine.clone(),
            xavier_lib::coordination::XavierEventBus::new(1),
        )
        .await;
    for ((key, _), saved) in provider_env.into_iter().zip(saved_env) {
        match saved {
            Some(value) => std::env::set_var(key, value),
            None => std::env::remove_var(key),
        }
    }

    assert!(
        accepted.is_ok(),
        "Expected a successful leased request, got {accepted:?}"
    );
    assert!(
        matches!(limited, Err(ProxyError::RateLimited)),
        "Expected lease rate limit, got {limited:?}"
    );
    assert!(
        matches!(&expired, Err(ProxyError::SecretError(msg)) if msg.contains("expired")),
        "Expected an expired lease error, got {expired:?}"
    );
    completion.assert_async().await;
}
