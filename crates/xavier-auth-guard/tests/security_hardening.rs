xavier_test_sandbox::isolate_test_process!();

use xavier_auth_guard::{
    constant_time_eq, CachedXavierToken, PublicRoutePolicy, RouteAccessDecision,
};

#[test]
fn cached_token_verifies_constant_time_and_fails_closed_when_unset() {
    let unset = CachedXavierToken::from_startup_value(None);
    assert!(!unset.is_configured());
    assert!(!unset.verify("anything"));
    assert!(!unset.verify(""));

    let blank = CachedXavierToken::from_startup_value(Some("   ".to_string()));
    assert!(!blank.is_configured());

    let cached =
        CachedXavierToken::from_startup_value(Some("  xav_live_secret_9911  ".to_string()));
    assert!(cached.is_configured());
    assert!(cached.verify("xav_live_secret_9911"));
    assert!(!cached.verify("xav_live_secret_9912"));
    assert!(!cached.verify("xav_live_secret_991"));
    assert!(constant_time_eq(b"abcdef", b"abcdef"));
    assert!(!constant_time_eq(b"abcdef", b"abcdeg"));
}

#[test]
fn constant_time_eq_fixed_work_length_and_limit_edges() {
    // Equal inputs compare true, including the empty pair.
    assert!(constant_time_eq(b"abcdef", b"abcdef"));
    assert!(constant_time_eq(b"", b""));

    // Prefix / shorter / longer must all be false (length mismatch is not
    // hidden by the zero-padding used for missing bytes).
    assert!(!constant_time_eq(b"abcdef", b"abcde"));
    assert!(!constant_time_eq(b"abcde", b"abcdef"));
    assert!(!constant_time_eq(b"abcdef", b"abcdefg"));
    assert!(!constant_time_eq(b"", b"a"));

    // Documented limit: exactly MAX_TOKEN_LEN (512) equal bytes still match,
    // but a 513-byte equal pair never does (fail closed, fixed work).
    let at_limit = vec![b'a'; 512];
    assert!(constant_time_eq(&at_limit, &at_limit.clone()));
    let over_limit = vec![b'a'; 513];
    assert!(
        !constant_time_eq(&over_limit, &over_limit.clone()),
        "inputs longer than MAX_TOKEN_LEN must never compare equal"
    );
    assert!(!constant_time_eq(&at_limit, &over_limit));

    // Unset cached token still fails closed for every candidate.
    let unset = CachedXavierToken::from_startup_value(None);
    assert!(!unset.verify("anything"));
    assert!(!unset.verify(""));

    // A cached token at the limit verifies; one over the limit never does,
    // even when the candidate is byte-identical.
    let cached_at_limit = CachedXavierToken::from_startup_value(Some("a".repeat(512)));
    assert!(cached_at_limit.verify(&"a".repeat(512)));
    assert!(!cached_at_limit.verify(&"a".repeat(513)));
    let cached_over_limit = CachedXavierToken::from_startup_value(Some("a".repeat(513)));
    assert!(!cached_over_limit.verify(&"a".repeat(513)));
}

#[test]
fn public_allowlist_is_minimal_exact_and_blocks_traversal_smuggling() {
    let default_policy = PublicRoutePolicy::default();

    // Allowed minimal set
    assert_eq!(
        default_policy.evaluate("GET", "/health"),
        RouteAccessDecision::AllowPublic
    );
    for (method, path) in [
        ("GET", "/headless/health"),
        ("POST", "/v1/mesh/workspaces/query"),
        ("POST", "/v1/mesh/handshake"),
        ("GET", "/mesh/public/nodes"),
        ("GET", "/node/founder/status"),
    ] {
        assert_eq!(
            default_policy.evaluate(method, path),
            RouteAccessDecision::AllowPublic
        );
    }
    for (method, path) in [
        ("GET", "/v1/mesh/workspaces/query"),
        ("POST", "/mesh/public/nodes"),
        ("POST", "/node/founder/status"),
        ("GET", "/health/"),
        ("get", "/health"),
        ("POST", "/auth/login"),
        ("GET", "/v1/mesh/handshake"),
    ] {
        assert_eq!(
            default_policy.evaluate(method, path),
            RouteAccessDecision::RequireAuth
        );
    }

    // Must require auth by default (fail-closed)
    assert_eq!(
        default_policy.evaluate("POST", "/auth/register"),
        RouteAccessDecision::RequireAuth
    );
    assert_eq!(
        default_policy.evaluate("GET", "/metrics"),
        RouteAccessDecision::RequireAuth
    );
    assert_eq!(
        default_policy.evaluate("POST", "/memory/search"),
        RouteAccessDecision::RequireAuth
    );
    assert_eq!(
        default_policy.evaluate("GET", "/auth/admin/export"),
        RouteAccessDecision::RequireAuth
    );
    assert_eq!(
        default_policy.evaluate("POST", "/v1/mesh/peers/generate-code"),
        RouteAccessDecision::RequireAuth
    );

    // Path smuggling attempts must be explicitly rejected
    assert_eq!(
        default_policy.evaluate("GET", "/health/../v1/memories"),
        RouteAccessDecision::RejectMalformedPath
    );
    assert_eq!(
        default_policy.evaluate("GET", "/health/%2e%2e/secrets"),
        RouteAccessDecision::RejectMalformedPath
    );
    assert_eq!(
        default_policy.evaluate("GET", "//health"),
        RouteAccessDecision::RejectMalformedPath
    );

    // Explicit opt-in enables registration & metrics
    let open_reg = PublicRoutePolicy {
        allow_open_registration: true,
        expose_metrics_publicly: true,
    };
    assert_eq!(
        open_reg.evaluate("POST", "/auth/register"),
        RouteAccessDecision::AllowPublic
    );
    assert_eq!(
        open_reg.evaluate("GET", "/metrics"),
        RouteAccessDecision::AllowPublic
    );
}
