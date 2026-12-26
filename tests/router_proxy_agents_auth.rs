//! Auth tests for proxy chat, agent spawn and mini-experts on the production router.

xavier::isolate_test_process!();

mod router_harness;

use axum::http::{Method, StatusCode};
use router_harness::{jwt, status, test_app};
use xavier::security::auth::UserRole;
use xavier::security::tokens::TokenStore;

#[tokio::test]
async fn proxy_agents_auth_matrix() {
    let t = test_app().await;

    // Use build_app test harness

    let token_store = TokenStore::new();
    token_store.init_schema_async().await.unwrap();
    let (read_only_token, _) = token_store
        .create_token("ro".into(), vec!["read_only".into()], None)
        .await
        .unwrap();

    let endpoints = vec![
        "/v1/proxy/chat/completions",
        "/v1/proxy/chat/completions/batch",
        "/v1/proxy/request",
        "/v1/agents/spawn",
        "/v1/agents/mini-experts/invoke",
    ];

    let readonly_jwt = jwt(UserRole::Readonly);

    for path in endpoints {
        // 1. No token -> 401 on all
        assert_eq!(
            status(&t.app, Method::POST, path, None).await,
            StatusCode::UNAUTHORIZED,
            "Expected 401 for missing token on POST {}",
            path
        );

        // 2. Read-only scoped token -> 403 on proxy POSTs, 403 on root-only proxy/request, etc.
        assert_eq!(
            status(&t.app, Method::POST, path, Some(&read_only_token)).await,
            StatusCode::FORBIDDEN,
            "Expected 403 for read-only scoped token on POST {}",
            path
        );
    }

    // 3. Readonly JWT -> 403 on mini-experts invoke (gated by can_add_memory)
    assert_eq!(
        status(
            &t.app,
            Method::POST,
            "/v1/agents/mini-experts/invoke",
            Some(&readonly_jwt)
        )
        .await,
        StatusCode::FORBIDDEN,
        "Expected 403 for Readonly JWT on POST /v1/agents/mini-experts/invoke"
    );
}

#[tokio::test]
async fn proxy_lease_binding_and_egress_policy_enforced_on_production_router() {
    use axum::body::Body;
    use axum::http::Request;
    use tower::ServiceExt;

    let t = test_app().await;

    // Issue two distinct leases for agent-a and agent-b.
    let lease_a = t
        .secrets_engine
        .lend("SECRET_A", Some("sk-secret-a"), "agent-a", 3600)
        .await
        .unwrap();
    let lease_b = t
        .secrets_engine
        .lend("SECRET_B", Some("sk-secret-b"), "agent-b", 3600)
        .await
        .unwrap();

    // Helper to POST JSON with X-Xavier-Token.
    async fn post_json(
        app: &axum::Router,
        path: &str,
        token: &str,
        body: serde_json::Value,
    ) -> StatusCode {
        let req = Request::builder()
            .method(Method::POST)
            .uri(path)
            .header("X-Xavier-Token", token)
            .header("Content-Type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap();
        app.clone().oneshot(req).await.unwrap().status()
    }

    // 1. Lease A attempting to substitute Lease B or clavis:<id> on POST /v1/proxy/request -> 403.
    assert_eq!(
        post_json(
            &t.app,
            "/v1/proxy/request",
            &lease_a.token,
            serde_json::json!({
                "url": "http://203.0.113.1:9/check",
                "method": "GET",
                "lease_token": lease_b.token,
            }),
        )
        .await,
        StatusCode::FORBIDDEN,
        "Lease A must not substitute Lease B on /v1/proxy/request"
    );
    assert_eq!(
        post_json(
            &t.app,
            "/v1/proxy/request",
            &lease_a.token,
            serde_json::json!({
                "url": "http://203.0.113.1:9/check",
                "method": "GET",
                "lease_token": "clavis:inert_probe_key",
            }),
        )
        .await,
        StatusCode::FORBIDDEN,
        "Lease A must not resolve clavis: on /v1/proxy/request"
    );

    // 2. Lease A omitting lease_token (or using its own lease) toward an unallowlisted host -> 403
    //    because XAVIER_SECRET_EGRESS is unset (fail-closed).
    assert_eq!(
        post_json(
            &t.app,
            "/v1/proxy/request",
            &lease_a.token,
            serde_json::json!({
                "url": "http://203.0.113.1:9/check",
                "method": "GET",
            }),
        )
        .await,
        StatusCode::FORBIDDEN,
        "Lease A omitting lease_token must bind to Lease A and fail closed on SecretEgressPolicy"
    );

    // 3. Lease A attempting to substitute Lease B or clavis:<id> on POST /v1/proxy/chat/completions -> 403.
    for bad_token in [lease_b.token.as_str(), "clavis:inert_probe_key"] {
        assert_eq!(
            post_json(
                &t.app,
                "/v1/proxy/chat/completions",
                &lease_a.token,
                serde_json::json!({
                    "model": "gpt-4",
                    "messages": [{"role": "user", "content": "hi"}],
                    "lease_token": bad_token,
                }),
            )
            .await,
            StatusCode::FORBIDDEN,
            "Lease A must not substitute {bad_token} on /v1/proxy/chat/completions"
        );
    }

    // 4. Lease A attempting to substitute Lease B or clavis:<id> on POST /v1/proxy/chat/completions/batch -> 403.
    for bad_token in [lease_b.token.as_str(), "clavis:inert_probe_key"] {
        assert_eq!(
            post_json(
                &t.app,
                "/v1/proxy/chat/completions/batch",
                &lease_a.token,
                serde_json::json!([
                    {
                        "model": "gpt-4",
                        "messages": [{"role": "user", "content": "ok"}],
                    },
                    {
                        "model": "gpt-4",
                        "messages": [{"role": "user", "content": "attack"}],
                        "lease_token": bad_token,
                    }
                ]),
            )
            .await,
            StatusCode::FORBIDDEN,
            "Lease A must not substitute {bad_token} on /v1/proxy/chat/completions/batch"
        );
    }

    // 5. Reconcile ROOT_ONLY_PREFIXES with lease_may_access:
    //    Persistent `xav_` token (even with `all` scope) and ephemeral session are blocked (403)
    //    on POST /v1/proxy/request, while Lease A is blocked on non-proxy paths.
    let token_store = TokenStore::new();
    token_store.init_schema_async().await.unwrap();
    let (all_scope_token, _) = token_store
        .create_token("all-scope".into(), vec!["all".into()], None)
        .await
        .unwrap();
    assert_eq!(
        post_json(
            &t.app,
            "/v1/proxy/request",
            &all_scope_token,
            serde_json::json!({
                "url": "http://203.0.113.1:9/check",
                "method": "GET",
            }),
        )
        .await,
        StatusCode::FORBIDDEN,
        "Persistent xav_ token with `all` scope must stay blocked on /v1/proxy/request"
    );

    let ephemeral_session = t.session_manager.create_session();
    assert_eq!(
        post_json(
            &t.app,
            "/v1/proxy/request",
            &ephemeral_session.id,
            serde_json::json!({
                "url": "http://203.0.113.1:9/check",
                "method": "GET",
            }),
        )
        .await,
        StatusCode::FORBIDDEN,
        "Ephemeral session must stay blocked on /v1/proxy/request"
    );

    assert_eq!(
        status(&t.app, Method::GET, "/secrets/leases", Some(&lease_a.token)).await,
        StatusCode::FORBIDDEN,
        "Lease token must remain blocked outside /v1/proxy/*"
    );

    // 6. Root token with clavis:<id> is still rejected by SecretEgressPolicy when unset -> 403.
    let clavis_engine = xavier::clavis::get_global_engine();
    clavis_engine
        .register_key("router_probe_key", "ROUTER_PROBE_SECRET", "sk-probe", 3600)
        .await;
    assert_eq!(
        post_json(
            &t.app,
            "/v1/proxy/request",
            router_harness::ROOT_TOKEN,
            serde_json::json!({
                "url": "http://203.0.113.1:9/check",
                "method": "GET",
                "lease_token": "clavis:router_probe_key",
            }),
        )
        .await,
        StatusCode::FORBIDDEN,
        "Root clavis: request must still fail closed when host is not in SecretEgressPolicy"
    );
}
