xavier::isolate_test_process!();

mod router_harness;

use axum::body::{to_bytes, Body};
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;
use uuid::Uuid;
use xavier::crypto::{base64_encode, hex_encode};
use xavier::memory::qmd_memory::MemoryDocument;
use xavier::memory::schema::ClearanceLevel;
use xavier::memory::store::MemoryRecord;
use xavier::mesh::data_consent::WorkspaceQueryGrant;
use xavier::mesh::{ActiveConsent, DataConsentManager, NodeIdentity, PeerInfo, PeerRegistry};

const ROUTE: &str = "/v1/mesh/workspaces/query";
const WORKSPACE: &str = "test-ws";

fn register_peer(identity: &NodeIdentity, endpoint: String, token: Option<String>) {
    let mut peer = PeerInfo {
        node_id: identity.node_id.clone(),
        public_key_hex: hex_encode(&identity.public_key),
        endpoint_url: endpoint,
        ..PeerInfo::default()
    };
    if let Some(token) = token {
        peer.shared_workspace_ids.push(WORKSPACE.into());
        peer.shared_workspace_tokens.insert(WORKSPACE.into(), token);
    }
    PeerRegistry::load().unwrap().add_peer(peer).unwrap();
}

fn token(
    issuer: &NodeIdentity,
    grantee: &NodeIdentity,
    id: &str,
    clearance: ClearanceLevel,
) -> String {
    let claims = json!({
        "token_id": id,
        "node_id": issuer.node_id.as_str(),
        "public_key_hex": hex_encode(&issuer.public_key),
        "grantee_node_id": grantee.node_id.as_str(),
        "workspace_id": "workspace-from-token",
        "clearance": clearance,
        "expires_at": jiff::Timestamp::now().as_second() + 3600,
    })
    .to_string();
    base64_encode(
        json!({
            "signature": hex_encode(issuer.sign(claims.as_bytes())),
            "payload": claims,
        })
        .to_string(),
    )
}

struct GrantFixture {
    app: router_harness::TestApp,
    host: NodeIdentity,
    grantee: NodeIdentity,
    id: String,
    _env: router_harness::RestoreEnv,
    _temp: tempfile::TempDir,
}

impl GrantFixture {
    async fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let env = router_harness::RestoreEnv::set(&[
            ("XDG_CONFIG_HOME", temp.path()),
            ("XDG_DATA_HOME", temp.path()),
            ("XDG_STATE_HOME", temp.path()),
            ("XDG_CACHE_HOME", temp.path()),
            ("XAVIER_CONFIG_DIR", temp.path()),
            ("XAVIER_STATE_DIR", temp.path()),
            ("XAVIER_HOME", temp.path()),
            ("XAVIER_CONFIG_PATH", &temp.path().join("defaults.json")),
            (
                "XAVIER_RUNTIME_STATE_PATH",
                &temp.path().join("runtime.json"),
            ),
            // The mock peers listen on loopback, which peer requests refuse by default.
            (
                "XAVIER_ALLOWED_SYNC_PEERS",
                std::path::Path::new("127.0.0.1"),
            ),
        ]);
        let app = router_harness::test_app().await;
        let host = NodeIdentity::load_or_create().unwrap();
        let grantee = NodeIdentity::generate();
        register_peer(&grantee, String::new(), None);
        let id = Uuid::new_v4().to_string();
        Self {
            app,
            host,
            grantee,
            id,
            _env: env,
            _temp: temp,
        }
    }

    fn grant(
        &self,
        claimed: ClearanceLevel,
        allowed_federation: Vec<xavier::mesh::NodeId>,
    ) -> String {
        let token = token(&self.host, &self.grantee, &self.id, claimed);
        DataConsentManager::register_active_consent(ActiveConsent {
            token_id: self.id.clone(),
            workspace_id: WORKSPACE.into(),
            expires_at: (jiff::Timestamp::now().as_second() + 3600) as u64,
            token: token.clone(),
            grant: Some(WorkspaceQueryGrant {
                grantee_node_id: self.grantee.node_id.clone(),
                namespaces: Some(vec!["handbook".into()]),
                clearance: ClearanceLevel::Confidential,
                allowed_federation,
            }),
        })
        .unwrap();
        token
    }

    async fn query(
        &self,
        body: &Value,
        signer: Option<&NodeIdentity>,
        skew: i64,
    ) -> (StatusCode, Value) {
        let bytes = serde_json::to_vec(body).unwrap();
        let mut request = Request::post(ROUTE).header("content-type", "application/json");
        if let Some(signer) = signer {
            let timestamp = jiff::Timestamp::now().as_second() + skew;
            let mut message = b"xavier:mesh-workspace-query:v1\0".to_vec();
            message.extend_from_slice(self.id.as_bytes());
            message.extend_from_slice(&Sha256::digest(&bytes));
            message.extend_from_slice(&timestamp.to_be_bytes());
            request = request
                .header("x-xavier-mesh-timestamp", timestamp.to_string())
                .header("x-xavier-mesh-signature", hex_encode(signer.sign(&message)));
        }
        let response = self
            .app
            .app
            .clone()
            .oneshot(request.body(Body::from(bytes)).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
        (status, serde_json::from_slice(&body).unwrap())
    }

    async fn seed(&self) {
        for (path, clearance) in [
            ("handbook/visible", ClearanceLevel::Confidential),
            ("handbook/restricted", ClearanceLevel::TopSecret),
            ("handbook-private/other", ClearanceLevel::Confidential),
        ] {
            let document = MemoryDocument {
                path: path.into(),
                content: "orchard handbook guidance".into(),
                metadata: json!({"clearance": clearance}),
                clearance,
                ..Default::default()
            };
            let record = MemoryRecord::from_document(WORKSPACE, &document, true, None);
            self.app.store.put_without_embedding(record).await.unwrap();
        }
    }
}

fn query_body(token: &str) -> Value {
    json!({"token": token, "query": "orchard handbook", "request_id": Uuid::new_v4()})
}

#[tokio::test]
async fn issued_grant_allows_the_bound_grantee() {
    let mut fixture = GrantFixture::new().await;
    let previous_acceptance = {
        let mut settings = xavier::settings::GLOBAL_SETTINGS.write();
        std::mem::replace(&mut settings.license.mesh_accepted, true)
    };

    let admin = router_harness::jwt(xavier::security::auth::UserRole::Admin);
    let body = json!({
        "workspace_id": WORKSPACE,
        "grantee_node_id": fixture.grantee.node_id.as_str(),
    });
    let response = fixture
        .app
        .app
        .clone()
        .oneshot(
            Request::post("/v1/mesh/workspaces/share")
                .header("content-type", "application/json")
                .header("authorization", format!("Bearer {admin}"))
                .body(Body::from(body.to_string()))
                .unwrap(),
        )
        .await;
    xavier::settings::GLOBAL_SETTINGS
        .write()
        .license
        .mesh_accepted = previous_acceptance;
    let response = response.unwrap();
    let status = response.status();
    let response = to_bytes(response.into_body(), 1024 * 1024).await.unwrap();
    assert_eq!(
        status,
        StatusCode::OK,
        "{}",
        String::from_utf8_lossy(&response)
    );
    let response: Value = serde_json::from_slice(&response).unwrap();
    let token = response["token"].as_str().unwrap();
    let consent = DataConsentManager::list_active_consents()
        .unwrap()
        .into_iter()
        .find(|consent| consent.token == token)
        .unwrap();
    assert!(consent.grant.unwrap().allowed_federation.is_empty());
    fixture.id = consent.token_id;
    assert_eq!(
        fixture
            .query(&query_body(token), Some(&fixture.grantee), 0)
            .await
            .0,
        StatusCode::OK
    );
}

#[tokio::test]
async fn grant_requires_the_local_issuer() {
    let fixture = GrantFixture::new().await;
    fixture.grant(ClearanceLevel::Confidential, vec![]);
    let other_issuer = NodeIdentity::generate();
    register_peer(&other_issuer, String::new(), None);
    let other_token = token(
        &other_issuer,
        &fixture.grantee,
        &fixture.id,
        ClearanceLevel::Confidential,
    );
    assert_eq!(
        fixture
            .query(&query_body(&other_token), Some(&fixture.grantee), 0)
            .await
            .0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn stored_clearance_and_namespace_control_results() {
    let fixture = GrantFixture::new().await;
    fixture.seed().await;
    let token = fixture.grant(ClearanceLevel::TopSecret, vec![]);
    let (status, result) = fixture
        .query(&query_body(&token), Some(&fixture.grantee), 0)
        .await;
    assert_eq!(status, StatusCode::OK, "{result}");
    assert_eq!(result["workspace_id"], WORKSPACE);
    let paths: Vec<_> = result["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["path"].as_str().unwrap())
        .collect();
    assert_eq!(paths, ["handbook/visible"]);
}

#[tokio::test]
async fn query_requires_current_grantee_proof() {
    let fixture = GrantFixture::new().await;
    let token = fixture.grant(ClearanceLevel::Confidential, vec![]);
    let body = query_body(&token);
    for (signer, skew) in [
        (None, 0),
        (Some(&fixture.host), 0),
        (Some(&fixture.grantee), -360),
        (Some(&fixture.grantee), 360),
    ] {
        assert_eq!(
            fixture.query(&body, signer, skew).await.0,
            StatusCode::UNAUTHORIZED
        );
    }
    assert_eq!(
        fixture.query(&body, Some(&fixture.grantee), 0).await.0,
        StatusCode::OK
    );
    assert_eq!(
        fixture.query(&body, Some(&fixture.grantee), 0).await.0,
        StatusCode::CONFLICT
    );
}

#[tokio::test]
async fn query_requires_active_stored_grant() {
    let fixture = GrantFixture::new().await;
    let token = token(
        &fixture.host,
        &fixture.grantee,
        &fixture.id,
        ClearanceLevel::Confidential,
    );
    let body = query_body(&token);
    assert_eq!(
        fixture.query(&body, Some(&fixture.grantee), 0).await.0,
        StatusCode::UNAUTHORIZED
    );
    fixture.grant(ClearanceLevel::Confidential, vec![]);
    DataConsentManager::revoke_consent(&fixture.id).unwrap();
    assert_eq!(
        fixture.query(&body, Some(&fixture.grantee), 0).await.0,
        StatusCode::UNAUTHORIZED
    );
}

#[tokio::test]
async fn federation_clamps_hops_and_uses_grant_peers() {
    let fixture = GrantFixture::new().await;
    let mut server = mockito::Server::new_async().await;
    let peer = NodeIdentity::generate();
    let unlisted = NodeIdentity::generate();
    let remote_token = token(
        &peer,
        &fixture.host,
        "remote-fixture",
        ClearanceLevel::Confidential,
    );
    let unlisted_token = token(
        &unlisted,
        &fixture.host,
        "unlisted-fixture",
        ClearanceLevel::Confidential,
    );
    register_peer(&peer, server.url(), Some(remote_token.clone()));
    register_peer(&unlisted, server.url(), Some(unlisted_token.clone()));
    let incoming = fixture.grant(ClearanceLevel::Confidential, vec![peer.node_id]);
    let mut body = query_body(&incoming);
    let denied = server
        .mock("POST", ROUTE)
        .match_body(mockito::Matcher::PartialJson(
            json!({"token": unlisted_token}),
        ))
        .expect(0)
        .create_async()
        .await;
    for (requested, remaining) in [(255, 1), (1, 0)] {
        body["request_id"] = json!(Uuid::new_v4());
        body["federated"] = json!({"max_hops": requested, "propagate_to_mesh": true});
        let allowed = server
            .mock("POST", ROUTE)
            .match_body(mockito::Matcher::PartialJson(json!({
                "token": remote_token,
                "request_id": body["request_id"],
                "federated": {"max_hops": remaining},
            })))
            .match_header(
                "x-xavier-mesh-signature",
                mockito::Matcher::Regex("^[a-f0-9]{128}$".into()),
            )
            .with_status(200)
            .with_body(r#"{"results":[]}"#)
            .expect(1)
            .create_async()
            .await;
        assert_eq!(
            fixture.query(&body, Some(&fixture.grantee), 0).await.0,
            StatusCode::OK
        );
        assert_eq!(
            fixture.query(&body, Some(&fixture.grantee), 0).await.0,
            StatusCode::CONFLICT
        );
        allowed.assert_async().await;
    }
    body["request_id"] = json!(Uuid::new_v4());
    body["federated"]["max_hops"] = json!(0);
    let exhausted = server.mock("POST", ROUTE).expect(0).create_async().await;
    assert_eq!(
        fixture.query(&body, Some(&fixture.grantee), 0).await.0,
        StatusCode::OK
    );
    exhausted.assert_async().await;
    denied.assert_async().await;
}
