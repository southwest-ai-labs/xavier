use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use http_body_util::BodyExt;
use serde_json::{json, Value};
use tower::ServiceExt;

use xavier::adapters::inbound::http::handlers::marketplace::{
    compute_dataset_fingerprint, derive_address_from_pk,
};
use xavier::adapters::inbound::http::routes::create_router;
use xavier::crypto::hex_encode;
use xavier::mesh::node::NodeIdentity;

fn signed_dataset_payload(
    name: &str,
    description: &str,
    category: &str,
    tier: &str,
    rows: Value,
) -> (Value, String) {
    let signer = NodeIdentity::generate();
    let publisher = derive_address_from_pk(&signer.public_key);
    let fp = compute_dataset_fingerprint(name, category, &publisher, description);
    let sig = signer.sign(fp.as_bytes());
    let payload = json!({
        "name": name,
        "description": description,
        "category": category,
        "publisher": publisher,
        "tier": tier,
        "reputation": 0.0,
        "rows": rows,
        "public_key": hex_encode(&signer.public_key),
        "signature": hex_encode(sig),
        "fingerprint": fp
    });
    (payload, publisher)
}

#[tokio::test]
async fn test_list_datasets_returns_available_datasets() {
    let router = create_router().layer(axum::Extension(xavier::security::auth::Claims::new(
        "marketplace-test-admin".into(),
        String::new(),
        xavier::security::auth::UserRole::Admin,
        jiff::Span::new().hours(1),
    )));

    let (list_payload, _pub) = signed_dataset_payload(
        "Marketplace List Test Dataset",
        "Dataset for list testing",
        "Analytics",
        "Free",
        json!([
            { "id": 1, "data": "alpha" },
            { "id": 2, "data": "beta" }
        ]),
    );

    let list_req = Request::builder()
        .uri("/v1/marketplace/datasets")
        .method(Method::POST)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&list_payload).unwrap()))
        .unwrap();

    let response = router.clone().oneshot(list_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let list_json: Value = serde_json::from_slice(&body).unwrap();
    let dataset_id = list_json["dataset_id"].as_str().unwrap();

    let get_req = Request::builder()
        .uri("/v1/marketplace/datasets")
        .method(Method::GET)
        .body(Body::empty())
        .unwrap();

    let response = router.clone().oneshot(get_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let get_json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(get_json["status"], "ok");
    assert!(get_json["count"].as_u64().unwrap() >= 1);

    let datasets = get_json["datasets"].as_array().unwrap();
    let found = datasets.iter().find(|d| d["id"] == dataset_id);
    assert!(found.is_some());
    let ds = found.unwrap();
    assert_eq!(ds["name"], "Marketplace List Test Dataset");
    assert_eq!(ds["rows"], json!([])); // rows omitted in metadata
}

#[tokio::test]
async fn test_query_dataset_valid_and_invalid_id() {
    let router = create_router().layer(axum::Extension(xavier::security::auth::Claims::new(
        "marketplace-test-admin".into(),
        String::new(),
        xavier::security::auth::UserRole::Admin,
        jiff::Span::new().hours(1),
    )));

    let (list_payload, _pub) = signed_dataset_payload(
        "Query Test Dataset",
        "Dataset for query testing",
        "Logs",
        "Free",
        json!([
            { "metric": "cpu", "value": 85 },
            { "metric": "memory", "value": 60 }
        ]),
    );

    let list_req = Request::builder()
        .uri("/v1/marketplace/datasets")
        .method(Method::POST)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&list_payload).unwrap()))
        .unwrap();

    let response = router.clone().oneshot(list_req).await.unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let list_json: Value = serde_json::from_slice(&body).unwrap();
    let dataset_id = list_json["dataset_id"].as_str().unwrap();

    // Query valid dataset ID
    let valid_query_payload = json!({
        "query": "cpu",
        "payment": 0
    });

    let query_req = Request::builder()
        .uri(format!("/v1/marketplace/datasets/{}/query", dataset_id))
        .method(Method::POST)
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&valid_query_payload).unwrap(),
        ))
        .unwrap();

    let response = router.clone().oneshot(query_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let query_json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(query_json["status"], "ok");
    let records = query_json["page"]["records"].as_array().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["metric"], "cpu");

    // Query invalid dataset ID
    let invalid_id = "ds_invalid_nonexistent_999999";
    let invalid_query_req = Request::builder()
        .uri(format!("/v1/marketplace/datasets/{}/query", invalid_id))
        .method(Method::POST)
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&valid_query_payload).unwrap(),
        ))
        .unwrap();

    let response = router.clone().oneshot(invalid_query_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let err_json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(err_json["status"], "error");
    assert!(err_json["message"].as_str().unwrap().contains("not found"));
}

#[tokio::test]
async fn test_revoke_dataset_removes_access() {
    let router = create_router().layer(axum::Extension(xavier::security::auth::Claims::new(
        "marketplace-test-admin".into(),
        String::new(),
        xavier::security::auth::UserRole::Admin,
        jiff::Span::new().hours(1),
    )));

    let (list_payload, _pub) = signed_dataset_payload(
        "Revoke Test Dataset",
        "Dataset to test revocation",
        "Telemetry",
        "Free",
        json!([
            { "event": "login", "user": "alice" }
        ]),
    );

    let list_req = Request::builder()
        .uri("/v1/marketplace/datasets")
        .method(Method::POST)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&list_payload).unwrap()))
        .unwrap();

    let response = router.clone().oneshot(list_req).await.unwrap();
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let list_json: Value = serde_json::from_slice(&body).unwrap();
    let dataset_id = list_json["dataset_id"].as_str().unwrap();

    // Revoke access
    let revoke_req = Request::builder()
        .uri(format!("/v1/marketplace/datasets/{}", dataset_id))
        .method(Method::DELETE)
        .body(Body::empty())
        .unwrap();

    let response = router.clone().oneshot(revoke_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let revoke_json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(revoke_json["status"], "ok");

    // Verify querying revoked dataset fails
    let query_payload = json!({
        "query": "login",
        "payment": 0
    });

    let query_req = Request::builder()
        .uri(format!("/v1/marketplace/datasets/{}/query", dataset_id))
        .method(Method::POST)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&query_payload).unwrap()))
        .unwrap();

    let response = router.clone().oneshot(query_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let err_json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(err_json["status"], "error");
    assert!(err_json["message"].as_str().unwrap().contains("revoked"));
}

#[tokio::test]
async fn test_list_dataset_with_invalid_signature_rejected() {
    let router = create_router().layer(axum::Extension(xavier::security::auth::Claims::new(
        "marketplace-test-admin".into(),
        String::new(),
        xavier::security::auth::UserRole::Admin,
        jiff::Span::new().hours(1),
    )));

    let invalid_sig_payload = json!({
        "name": "Invalid Sig Dataset",
        "description": "Dataset with bad signature",
        "category": "Security",
        "publisher": "xv1_publisher_invalid",
        "tier": "Free",
        "reputation": 0.0,
        "rows": [],
        "public_key": "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff",
        "signature": "112233445566778899aabbccddeeff00112233445566778899aabbccddeeff00",
        "fingerprint": "bad_fingerprint"
    });

    let req = Request::builder()
        .uri("/v1/marketplace/datasets")
        .method(Method::POST)
        .header("content-type", "application/json")
        .body(Body::from(
            serde_json::to_vec(&invalid_sig_payload).unwrap(),
        ))
        .unwrap();

    let response = router.oneshot(req).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let err_json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(err_json["status"], "error");
}

#[tokio::test]
async fn test_pricing_metadata_responses() {
    let router = create_router().layer(axum::Extension(xavier::security::auth::Claims::new(
        "marketplace-test-admin".into(),
        String::new(),
        xavier::security::auth::UserRole::Admin,
        jiff::Span::new().hours(1),
    )));

    let pricing_req = Request::builder()
        .uri("/v1/marketplace/pricing?size=1000&reputation=0.8")
        .method(Method::GET)
        .body(Body::empty())
        .unwrap();

    let response = router.clone().oneshot(pricing_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let pricing_json: Value = serde_json::from_slice(&body).unwrap();

    assert_eq!(pricing_json["status"], "ok");
    assert_eq!(pricing_json["preview_size"], 1000);
    assert_eq!(pricing_json["reputation"], 0.8);
    assert!(pricing_json["pricing_tiers"]["Free"].is_number());
    assert!(pricing_json["pricing_tiers"]["Colaborador"].is_number());
    assert!(pricing_json["pricing_tiers"]["ColaboradorPlus"].is_number());
}

#[tokio::test]
async fn test_marketplace_full_lifecycle() {
    let router = create_router().layer(axum::Extension(xavier::security::auth::Claims::new(
        "marketplace-test-admin".into(),
        String::new(),
        xavier::security::auth::UserRole::Admin,
        jiff::Span::new().hours(1),
    )));

    // 1. GET /v1/marketplace/pricing preview
    let pricing_req = Request::builder()
        .uri("/v1/marketplace/pricing?size=500&reputation=0.5")
        .method(Method::GET)
        .body(Body::empty())
        .unwrap();

    let response = router.clone().oneshot(pricing_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let pricing_json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(pricing_json["status"], "ok");
    assert_eq!(pricing_json["preview_size"], 500);
    assert_eq!(pricing_json["pricing_tiers"]["Free"], 0);
    assert!(
        pricing_json["pricing_tiers"]["Colaborador"]
            .as_u64()
            .unwrap()
            > 0
    );

    // 2. POST /v1/marketplace/datasets list dataset
    let (list_payload, _pub) = signed_dataset_payload(
        "Integration Test Telemetry",
        "Realtime logs from node cluster",
        "Telemetry",
        "Colaborador",
        json!([
            { "node_id": "xv1-node-alpha", "status": "active", "load": 22 },
            { "node_id": "xv1-node-beta", "status": "overloaded", "load": 99 },
            { "node_id": "xv1-node-gamma", "status": "idle", "load": 5 }
        ]),
    );

    let list_req = Request::builder()
        .uri("/v1/marketplace/datasets")
        .method(Method::POST)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&list_payload).unwrap()))
        .unwrap();

    let response = router.clone().oneshot(list_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let list_json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(list_json["status"], "ok");
    let dataset_id = list_json["dataset_id"].as_str().unwrap().to_string();
    assert!(dataset_id.starts_with("ds_"));

    // 3. GET /v1/marketplace/datasets list active datasets
    let get_req = Request::builder()
        .uri("/v1/marketplace/datasets")
        .method(Method::GET)
        .body(Body::empty())
        .unwrap();

    let response = router.clone().oneshot(get_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let active_json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(active_json["status"], "ok");
    assert!(active_json["count"].as_u64().unwrap() >= 1);

    // Verify rows are stripped in public metadata
    let datasets = active_json["datasets"].as_array().unwrap();
    let listed = datasets.iter().find(|d| d["id"] == dataset_id).unwrap();
    assert_eq!(listed["rows"], json!([]));

    // 4. POST /v1/marketplace/datasets/{id}/query
    let query_payload = json!({
        "query": "overloaded",
        "payment": 100
    });

    let query_req = Request::builder()
        .uri(format!("/v1/marketplace/datasets/{}/query", dataset_id))
        .method(Method::POST)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&query_payload).unwrap()))
        .unwrap();

    let response = router.clone().oneshot(query_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let query_json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(query_json["status"], "ok");
    let records = query_json["page"]["records"].as_array().unwrap();
    assert_eq!(records.len(), 1);
    assert_eq!(records[0]["node_id"], "xv1-node-beta");

    // 5. DELETE /v1/marketplace/datasets/{id} revoke dataset
    let revoke_req = Request::builder()
        .uri(format!("/v1/marketplace/datasets/{}", dataset_id))
        .method(Method::DELETE)
        .body(Body::empty())
        .unwrap();

    let response = router.clone().oneshot(revoke_req).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let revoke_json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(revoke_json["status"], "ok");

    // Verify query fails after revocation
    let query_post_revoke = Request::builder()
        .uri(format!("/v1/marketplace/datasets/{}/query", dataset_id))
        .method(Method::POST)
        .header("content-type", "application/json")
        .body(Body::from(serde_json::to_vec(&query_payload).unwrap()))
        .unwrap();

    let response = router.clone().oneshot(query_post_revoke).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let body = response.into_body().collect().await.unwrap().to_bytes();
    let err_json: Value = serde_json::from_slice(&body).unwrap();
    assert_eq!(err_json["status"], "error");
    assert!(err_json["message"].as_str().unwrap().contains("revoked"));
}

// Sandbox HOME/XDG/XAVIER_* dirs before main: tests must never touch the real ~/.xavier.
xavier::isolate_test_process!();
