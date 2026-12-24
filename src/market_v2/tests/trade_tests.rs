//! Panel trading (`market_v2::trade`). The refusals run anywhere; the full sale
//! runs against a real `swal-node`, like `ephemeral_devnet_tests` (see there how
//! to build it and run the ignored test).

use axum::Router;
use xavier_market::{write_pack_with_namespace, PackEntry};

use super::ephemeral_devnet_tests::{set_gate, EphemeralNode};
use super::*;
use crate::security::auth::{Claims, UserRole};

const RECORDS: &str = "{\"content\":\"Toyota Hilux: Frenos\",\"metadata\":{\"month\":6}}\n";
const PRICE: u64 = 5_000_000;

fn pack_hex(name: &str, records: &str) -> String {
    let entry = PackEntry {
        name: name.into(),
        bytes: records.as_bytes().to_vec(),
    };
    crate::crypto::hex_encode(
        write_pack_with_namespace(&[entry], Some("gara-g/vehicle-maintenance")).unwrap(),
    )
}

fn publish_body(records: &str) -> Value {
    json!({
        "title": "Historial de mantenimiento",
        "license": "SWAL Data License v0",
        "price_micro": PRICE,
        "pack_hex": pack_hex("memories.jsonl", records),
        "consent": true,
    })
}

async fn call(
    app: &Router,
    role: Option<UserRole>,
    method: Method,
    path: &str,
    body: Value,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method(method)
        .uri(format!("/v2/marketplace{path}"))
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    if let Some(role) = role {
        request.extensions_mut().insert(Claims {
            sub: "u".into(),
            email: "u@example.com".into(),
            role,
            exp: i64::MAX,
            iat: 0,
        });
    }
    let response = app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

async fn admin(app: &Router, method: Method, path: &str, body: Value) -> (StatusCode, Value) {
    call(app, Some(UserRole::Admin), method, path, body).await
}

#[tokio::test]
async fn trade_routes_refuse_callers_without_the_config_role() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let app: Router = mount(Router::new());
    for (method, path) in [
        (Method::GET, "/trade"),
        (Method::POST, "/trade/fund"),
        (Method::POST, "/trade/packs"),
        (Method::POST, "/trade/x/buy"),
        (Method::GET, "/trade/x/open"),
        (Method::POST, "/trade/x/withdraw"),
    ] {
        for role in [None, Some(UserRole::User), Some(UserRole::Readonly)] {
            let (status, _) = call(&app, role, method.clone(), path, json!({})).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
        }
    }
    let (status, body) = admin(&app, Method::GET, "/trade", json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["network_ready"], json!(false));
    assert_eq!(body["can_fund"], json!(false));
}

#[tokio::test]
async fn publish_refuses_unsafe_packs_and_publishes_nothing_without_a_network() {
    let _env = MarketEnv::with_flag(Some("beta"));
    let app: Router = mount(Router::new());
    let with = |key: &str, value: Value| {
        let mut body = publish_body(RECORDS);
        body[key] = value;
        body
    };
    let refused = [
        ("no consent", with("consent", json!(false))),
        ("free", with("price_micro", json!(0))),
        ("too expensive", with("price_micro", json!(u64::MAX))),
        ("not hex", with("pack_hex", json!("zz"))),
        ("not a pack", with("pack_hex", json!("00"))),
        (
            "title with email",
            with("title", json!("de ana@example.com")),
        ),
        (
            "other entry",
            with("pack_hex", json!(pack_hex("code_graph.jsonl", RECORDS))),
        ),
        ("not json", publish_body("hola\n")),
        ("empty", publish_body("\n")),
        (
            "personal data",
            publish_body("{\"content\":\"ana@example.com\"}\n"),
        ),
    ];
    for (name, body) in refused {
        let (status, reply) = admin(&app, Method::POST, "/trade/packs", body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{name}: {reply}");
    }
    // A good pack with no network, and with a node on another machine.
    for rpc in [None, Some("http://203.0.113.9:8545")] {
        set_gate(rpc);
        let (status, reply) =
            admin(&app, Method::POST, "/trade/packs", publish_body(RECORDS)).await;
        assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
        // Refused by address, not because the connection failed.
        assert!(reply.to_string().contains("on this machine"), "{reply}");
    }
    let (_, listings) = admin(&app, Method::GET, "/listings", json!({})).await;
    assert_eq!(listings, json!([]));
}

#[test]
fn what_is_sold_is_exactly_what_was_checked() {
    let hidden = "{\"content\":\"ana@example.com\",\"content\":\"Frenos\"}\n";
    let (records, _) = trade::readable_pack(&pack_hex("memories.jsonl", hidden)).unwrap();
    assert_eq!(records, b"{\"content\":\"Frenos\"}\n");
}

#[tokio::test]
#[ignore = "needs a built swal-node binary; see ephemeral_devnet_tests"]
async fn panel_sale_against_real_ephemeral_devnet() {
    let env = MarketEnv::with_flag(Some("beta"));
    let mut node = EphemeralNode::spawn().await;
    set_gate(Some(&node.base_url));
    std::env::set_var(trade::FAUCET_SEED_ENV, "0b".repeat(32));
    let app: Router = mount(Router::new());
    let buy = |id: &str| format!("/trade/{id}/buy");
    let price = json!({"price_micro": PRICE});
    let balances = |body: &Value| {
        (
            body["seller_balance_micro"].as_u64().unwrap(),
            body["buyer_balance_micro"].as_u64().unwrap(),
        )
    };

    let (status, listing) = admin(&app, Method::POST, "/trade/packs", publish_body(RECORDS)).await;
    assert_eq!(status, StatusCode::CREATED, "{listing}");
    // A publication that stopped halfway continues; it is not published twice.
    let desk_db = rusqlite::Connection::open(env._dir.path().join("market-trade.sqlite3")).unwrap();
    let market_db = rusqlite::Connection::open(env._dir.path().join("market.sqlite3")).unwrap();
    desk_db.execute("UPDATE packs SET listed = 0", []).unwrap();
    let (status, again) = admin(&app, Method::POST, "/trade/packs", publish_body(RECORDS)).await;
    assert_eq!(
        (status, &again["id"]),
        (StatusCode::CREATED, &listing["id"])
    );
    desk_db.execute("UPDATE packs SET listed = 0", []).unwrap();
    market_db
        .execute("DELETE FROM market_listings", [])
        .unwrap();
    let (status, again) = admin(&app, Method::POST, "/trade/packs", publish_body(RECORDS)).await;
    assert_eq!(status, StatusCode::CREATED, "{again}");
    assert_eq!(again["on_chain_dataset_id"], listing["on_chain_dataset_id"]);
    let id = again["id"].as_str().unwrap().to_string();
    let open = format!("/trade/{id}/open");

    // Nothing opens before paying, and a refused payment leaves no purchase.
    let (status, _) = admin(&app, Method::GET, &open, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, _) = admin(&app, Method::POST, &buy(&id), price.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT, "no funds");
    let (_, state) = admin(&app, Method::GET, "/trade", json!({})).await;
    assert_eq!(state["purchases"], json!([]));

    let (status, reply) = admin(&app, Method::POST, "/trade/fund", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (_, state) = admin(&app, Method::GET, "/trade", json!({})).await;
    let before = balances(&state);
    assert_eq!(before, (0, 1_000_000_000));

    // A price other than the one on chain charges nothing.
    let (status, _) = admin(&app, Method::POST, &buy(&id), json!({"price_micro": 1})).await;
    assert_eq!(status, StatusCode::CONFLICT);

    // Neither is a pack this node cannot deliver.
    desk_db
        .execute("UPDATE packs SET dataset_id = 'x' || dataset_id", [])
        .unwrap();
    let (status, _) = admin(&app, Method::POST, &buy(&id), price.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    desk_db
        .execute("UPDATE packs SET dataset_id = substr(dataset_id, 2)", [])
        .unwrap();
    let (_, state) = admin(&app, Method::GET, "/trade", json!({})).await;
    assert_eq!(balances(&state), before);

    // A payment that may still be queued blocks the withdrawal.
    let withdraw = format!("/trade/{id}/withdraw");
    desk_db
        .execute(
            "INSERT INTO purchases (listing_id, title, price_micro, created_at_ms)
             VALUES (?1, 't', 1, 1)",
            [&id],
        )
        .unwrap();
    let (status, _) = admin(&app, Method::POST, &withdraw, json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, reply) = admin(&app, Method::POST, &buy(&id), price.clone()).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    assert_eq!(reply["charged_micro"], json!(PRICE));
    let (_, state) = admin(&app, Method::GET, "/trade", json!({})).await;
    let after = balances(&state);
    assert_eq!(
        after,
        (PRICE * 90 / 100, before.1 - PRICE),
        "90% to the seller"
    );
    assert_eq!(state["purchases"][0]["delivered"], json!(true));

    let (status, opened) = admin(&app, Method::GET, &open, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{opened}");
    assert_eq!(opened["jsonl"], json!(RECORDS));

    // The public catalogue and the stored pack show no readable record.
    let sealed: Vec<u8> = desk_db
        .query_row("SELECT pack FROM packs", [], |r| r.get(0))
        .unwrap();
    assert!(!String::from_utf8_lossy(&sealed).contains("Hilux"));

    // Paid but not delivered: a retry delivers and does not charge again.
    desk_db
        .execute("UPDATE purchases SET dek = NULL", [])
        .unwrap();
    let (status, _) = admin(&app, Method::GET, &open, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    let (status, reply) = admin(&app, Method::POST, &buy(&id), price.clone()).await;
    assert_eq!(
        (status, &reply["charged_micro"]),
        (StatusCode::OK, &json!(0))
    );

    // Withdrawing settles an undelivered sale first, and buyers keep access.
    desk_db
        .execute("UPDATE purchases SET dek = NULL", [])
        .unwrap();
    let (status, reply) = admin(&app, Method::POST, &withdraw, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{reply}");
    let (status, _) = admin(&app, Method::GET, &open, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    let (_, state) = admin(&app, Method::GET, "/trade", json!({})).await;
    assert_eq!(balances(&state), after, "nobody was charged twice");

    // A withdrawn pack cannot be bought, and with the node down nothing is.
    let (_, second) = admin(&app, Method::POST, "/trade/packs", publish_body(RECORDS)).await;
    let (_, third) = admin(&app, Method::POST, "/trade/packs", publish_body(RECORDS)).await;
    let second = second["id"].as_str().unwrap();
    admin(
        &app,
        Method::POST,
        &format!("/trade/{second}/withdraw"),
        json!({}),
    )
    .await;
    let (status, _) = admin(&app, Method::POST, &buy(second), price.clone()).await;
    assert_eq!(status, StatusCode::CONFLICT);
    let (_, state) = admin(&app, Method::GET, "/trade", json!({})).await;
    assert_eq!(balances(&state), after, "a withdrawn pack charges nothing");
    node.stop();
    let third = buy(third["id"].as_str().unwrap());
    let (status, _) = admin(&app, Method::POST, &third, price).await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    // The purchase opened earlier needs no network.
    let (status, _) = admin(&app, Method::GET, &open, json!({})).await;
    assert_eq!(status, StatusCode::OK);
}
