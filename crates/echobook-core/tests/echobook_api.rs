//! The EchoBook client against a mock HTTP server (mockito). The JSON shapes follow
//! `echobook-server/openapi/v1.json`.

use std::sync::Arc;
use std::time::Duration;

use echobook_core::echobook::{ClientInfo, EchoBookSource, account_key};
use echobook_core::meta::{Compatibility, Platform};
use echobook_core::source::{LibrarySource, SignInStep};
use echobook_core::store::{MemoryStore, SecretStore};
use echobook_core::{Error, Secret};
use mockito::{Matcher, Server, ServerGuard};
use serde_json::json;

fn client() -> ClientInfo {
    ClientInfo {
        platform: Platform::Desktop,
        version: "0.1.0".into(),
    }
}

fn tokens(access: &str, refresh: &str) -> String {
    json!({"access_token": access, "refresh_token": refresh, "expires_in": 900, "token_type": "bearer"})
        .to_string()
}

fn user() -> String {
    json!({
        "id": "5b0c3c38-0000-4000-8000-000000000001", "username": "ann", "email": "ann@example.com",
        "display_name": "Ann", "is_admin": false, "is_active": true, "mfa_enabled": true,
        "created_at": "2027-01-01T00:00:00Z"
    })
    .to_string()
}

fn repo(id: &str, name: &str) -> serde_json::Value {
    json!({
        "id": id, "name": name, "slug": name.to_lowercase(), "description": "Books",
        "owner_user_id": null, "owner_org_id": "5b0c3c38-0000-4000-8000-0000000000aa",
        "location_id": "5b0c3c38-0000-4000-8000-0000000000bb", "path": "x", "path_template": "y",
        "dlna_enabled": false, "dlna_active": false, "my_permission": "read",
        "created_at": "2027-01-01T00:00:00Z"
    })
}

/// A source for `server` whose saved refresh token is `refresh` (as after a restart).
fn restored(server: &ServerGuard, refresh: &str) -> (EchoBookSource, Arc<MemoryStore>, String) {
    let store = Arc::new(MemoryStore::default());
    let base = reqwest_url(&server.url());
    let key = account_key(&base, "ann");
    store.set(&key, &Secret::new(refresh)).unwrap();
    let source = EchoBookSource::restore(&server.url(), client(), store.clone(), &key).unwrap();
    (source, store, key)
}

fn reqwest_url(s: &str) -> reqwest::Url {
    echobook_core::api::http::normalize_server_url(s).unwrap()
}

#[test]
fn sign_in_with_a_second_factor() {
    let mut server = Server::new();
    let login = server
        .mock("POST", "/api/v1/auth/login")
        .match_body(Matcher::PartialJson(
            json!({"username": "ann", "password": "pw", "device_name": "Test"}),
        ))
        .with_header("content-type", "application/json")
        .with_body(
            json!({"mfa_required": true, "mfa_token": "ticket-1", "tokens": null}).to_string(),
        )
        .expect(1)
        .create();
    let wrong = server
        .mock("POST", "/api/v1/auth/login/mfa")
        .match_body(Matcher::PartialJson(
            json!({"mfa_token": "ticket-1", "code": "000000"}),
        ))
        .with_status(401)
        .with_header("content-type", "application/json")
        .with_body(json!({"detail": "that code isn't right"}).to_string())
        .create();
    let right = server
        .mock("POST", "/api/v1/auth/login/mfa")
        .match_body(Matcher::PartialJson(
            json!({"mfa_token": "ticket-1", "code": "123456", "device_name": "Test"}),
        ))
        .with_header("content-type", "application/json")
        .with_body(tokens("a1", "r1"))
        .expect(1)
        .create();
    let me = server
        .mock("GET", "/api/v1/me")
        .match_header("authorization", "Bearer a1")
        .with_header("content-type", "application/json")
        .with_body(user())
        .create();

    let store = Arc::new(MemoryStore::default());
    let source = EchoBookSource::new(&server.url(), client(), store.clone()).unwrap();
    assert!(!source.has_session());
    let step = source.sign_in(" ann ", &Secret::new("pw"), "Test").unwrap();
    let SignInStep::SecondFactor(challenge) = step else {
        panic!("expected a second factor")
    };
    // No token yet, and a wrong code shows the server's message.
    assert!(!source.has_session());
    let err = source
        .submit_second_factor(&challenge, "000 000")
        .unwrap_err();
    assert_eq!(err, Error::Unauthorized("that code isn't right".into()));
    assert_eq!(err.to_string(), "that code isn't right");

    source.submit_second_factor(&challenge, "123 456").unwrap();
    assert!(source.has_session());
    let key = source.store_key().unwrap();
    assert_eq!(store.get(&key).unwrap(), Some(Secret::new("r1")));
    let account = source.account().unwrap();
    assert_eq!(account.name(), "Ann");
    assert!(account.two_factor);

    login.assert();
    wrong.assert();
    right.assert();
    me.assert();
}

#[test]
fn sign_in_without_a_second_factor_and_list_repos() {
    let mut server = Server::new();
    server
        .mock("POST", "/api/v1/auth/login")
        .with_header("content-type", "application/json")
        .with_body(
            json!({"mfa_required": false, "mfa_token": null, "tokens": {
            "access_token": "a1", "refresh_token": "r1", "expires_in": 900}})
            .to_string(),
        )
        .create();
    let id = "5b0c3c38-0000-4000-8000-0000000000cc";
    server
        .mock("GET", "/api/v1/repos")
        .match_header("authorization", "Bearer a1")
        .with_header("content-type", "application/json")
        .with_body(
            json!([
                repo(id, "Fiction"),
                repo("5b0c3c38-0000-4000-8000-0000000000dd", "Audio")
            ])
            .to_string(),
        )
        .create();
    server
        .mock("GET", format!("/api/v1/repos/{id}").as_str())
        .match_header("authorization", "Bearer a1")
        .with_header("content-type", "application/json")
        .with_body(repo(id, "Fiction").to_string())
        .create();

    let store = Arc::new(MemoryStore::default());
    let source = EchoBookSource::new(&server.url(), client(), store).unwrap();
    assert!(matches!(
        source.sign_in("ann", &Secret::new("pw"), "Test").unwrap(),
        SignInStep::SignedIn
    ));
    let libs = source.libraries().unwrap();
    assert_eq!(
        libs.iter().map(|l| l.name.as_str()).collect::<Vec<_>>(),
        ["Fiction", "Audio"]
    );
    let one = source.library(id).unwrap();
    assert_eq!(one.access.as_deref(), Some("Can read"));
    // Ids can't reach other paths.
    assert!(source.library("../users").is_err());
}

/// Eight requests start together with no access token. Exactly one refresh goes out, everyone
/// uses its result, and the rotated refresh token is saved.
#[test]
fn concurrent_callers_share_one_refresh() {
    let mut server = Server::new();
    let refresh = server
        .mock("POST", "/api/v1/auth/refresh")
        .match_body(Matcher::Json(json!({"refresh_token": "r1"})))
        .with_header("content-type", "application/json")
        .with_body(tokens("a2", "r2"))
        .expect(1)
        .create();
    let me = server
        .mock("GET", "/api/v1/me")
        .match_header("authorization", "Bearer a2")
        .with_header("content-type", "application/json")
        .with_body(user())
        .expect(8)
        .create();

    let (source, store, key) = restored(&server, "r1");
    let source = Arc::new(source);
    let threads: Vec<_> = (0..8)
        .map(|_| {
            let s = source.clone();
            std::thread::spawn(move || s.account().map(|a| a.username))
        })
        .collect();
    for t in threads {
        assert_eq!(t.join().unwrap().unwrap(), "ann");
    }
    refresh.assert();
    me.assert();
    assert_eq!(store.get(&key).unwrap(), Some(Secret::new("r2")));
}

/// The access token is rejected, one refresh is tried, and the server says the session is over:
/// the app must ask to sign in again and forget the dead token.
#[test]
fn rejected_session_asks_to_sign_in_again() {
    let mut server = Server::new();
    server
        .mock("POST", "/api/v1/auth/refresh")
        .match_body(Matcher::Json(json!({"refresh_token": "r1"})))
        .with_header("content-type", "application/json")
        .with_body(tokens("a2", "r2"))
        .expect(1)
        .create();
    let dead = server
        .mock("POST", "/api/v1/auth/refresh")
        .match_body(Matcher::Json(json!({"refresh_token": "r2"})))
        .with_status(401)
        .with_header("content-type", "application/json")
        .with_body(json!({"detail": "sign in again"}).to_string())
        .expect(1)
        .create();
    server
        .mock("GET", "/api/v1/repos")
        .with_status(401)
        .with_header("content-type", "application/json")
        .with_body(json!({"detail": "your sign-in has expired"}).to_string())
        .expect(1)
        .create();

    let (source, store, key) = restored(&server, "r1");
    assert!(source.has_session());
    assert_eq!(source.libraries().unwrap_err(), Error::SignInRequired);
    dead.assert();
    assert!(!source.has_session());
    assert_eq!(store.get(&key).unwrap(), None);
    // No more refreshes: there is nothing left to refresh with.
    assert_eq!(source.libraries().unwrap_err(), Error::SignInRequired);
}

#[test]
fn nothing_saved_means_sign_in() {
    let server = Server::new();
    let store = Arc::new(MemoryStore::default());
    let source = EchoBookSource::restore(&server.url(), client(), store, "missing").unwrap();
    assert_eq!(source.account().unwrap_err(), Error::SignInRequired);
    assert!(!source.has_session());
}

#[test]
fn client_too_old_and_setup_status() {
    let mut server = Server::new();
    server
        .mock("GET", "/api/v1/meta")
        .with_header("content-type", "application/json")
        .with_body(
            json!({"version": "2.0.0", "api": {"min": 1, "max": 1},
            "min_client": {"web": "1.0.0", "desktop": "99.0.0", "mobile": "0.1.0"}})
            .to_string(),
        )
        .create();
    server
        .mock("GET", "/api/v1/setup")
        .with_header("content-type", "application/json")
        .with_body(json!({"needs_setup": true}).to_string())
        .create();
    let store = Arc::new(MemoryStore::default());
    let source = EchoBookSource::new(&server.url(), client(), store).unwrap();
    let status = source.check_server().unwrap();
    assert_eq!(status.server_version, "2.0.0");
    assert_eq!(
        status.compatibility,
        Compatibility::ClientTooOld {
            required: "99.0.0".into()
        }
    );
    assert!(status.needs_setup);
}

#[test]
fn not_an_echobook_server() {
    let mut server = Server::new();
    server.mock("GET", "/api/v1/meta").with_status(404).create();
    let source =
        EchoBookSource::new(&server.url(), client(), Arc::new(MemoryStore::default())).unwrap();
    let err = source.check_server().unwrap_err();
    assert!(err.to_string().contains("no EchoBook server"), "{err}");
}

/// 429 with Retry-After: the error says how long, and nothing is sent until then.
#[test]
fn too_many_requests_waits_for_retry_after() {
    let mut server = Server::new();
    let login = server
        .mock("POST", "/api/v1/auth/login")
        .with_status(429)
        .with_header("retry-after", "120")
        .with_header("content-type", "application/json")
        .with_body(json!({"detail": "too many failed attempts; try again later"}).to_string())
        .expect(1)
        .create();
    let source =
        EchoBookSource::new(&server.url(), client(), Arc::new(MemoryStore::default())).unwrap();
    let err = source
        .sign_in("ann", &Secret::new("pw"), "Test")
        .unwrap_err();
    let Error::RateLimited {
        retry_after,
        detail,
    } = &err
    else {
        panic!("expected rate limiting, got {err:?}")
    };
    assert_eq!(*retry_after, Duration::from_secs(120));
    assert_eq!(
        detail.as_deref(),
        Some("too many failed attempts; try again later")
    );
    assert_eq!(
        err.to_string(),
        "too many failed attempts; try again later. Try again in 2 minutes."
    );

    // The second try doesn't reach the server.
    let again = source
        .sign_in("ann", &Secret::new("pw"), "Test")
        .unwrap_err();
    assert!(
        matches!(again, Error::RateLimited { retry_after, .. } if retry_after <= Duration::from_secs(120))
    );
    login.assert();
}

#[test]
fn errors_carry_the_server_detail() {
    let mut server = Server::new();
    server
        .mock("GET", "/api/v1/setup")
        .with_status(422)
        .with_header("content-type", "application/json")
        .with_body(
            json!({"detail": [{"loc": ["body", "x"], "msg": "Field required", "type": "missing"}]})
                .to_string(),
        )
        .create();
    server
        .mock("GET", "/api/v1/meta")
        .with_status(503)
        .with_header("content-type", "application/json")
        .with_body(json!({"detail": "the server isn't ready yet"}).to_string())
        .create();
    let source =
        EchoBookSource::new(&server.url(), client(), Arc::new(MemoryStore::default())).unwrap();
    assert_eq!(
        source.setup_status().unwrap_err(),
        Error::Api {
            status: 422,
            detail: "Field required".into()
        }
    );
    assert_eq!(
        source.check_server().unwrap_err().to_string(),
        "the server isn't ready yet"
    );
}

#[test]
fn sessions_and_sign_out() {
    let mut server = Server::new();
    server
        .mock("POST", "/api/v1/auth/refresh")
        .with_header("content-type", "application/json")
        .with_body(tokens("a2", "r2"))
        .expect(1)
        .create();
    let sid = "5b0c3c38-0000-4000-8000-0000000000ee";
    server
        .mock("GET", "/api/v1/me/sessions")
        .match_header("authorization", "Bearer a2")
        .with_header("content-type", "application/json")
        .with_body(
            json!([{"id": sid, "device_name": "Pixel 9",
            "last_refreshed_at": "2027-01-01T10:00:00Z", "expires_at": "2027-01-31T10:00:00Z"}])
            .to_string(),
        )
        .create();
    let revoke = server
        .mock("DELETE", format!("/api/v1/me/sessions/{sid}").as_str())
        .match_header("authorization", "Bearer a2")
        .with_status(204)
        .expect(1)
        .create();
    let logout = server
        .mock("POST", "/api/v1/auth/logout")
        .match_body(Matcher::Json(json!({"refresh_token": "r2"})))
        .with_status(204)
        .expect(1)
        .create();

    let (source, store, key) = restored(&server, "r1");
    let sessions = source.sessions().unwrap();
    assert_eq!(sessions[0].device_name, "Pixel 9");
    source.revoke_session(sid).unwrap();
    source.sign_out().unwrap();
    assert!(!source.has_session());
    assert_eq!(store.get(&key).unwrap(), None);
    revoke.assert();
    logout.assert();
}

#[test]
fn offline_sign_out_still_forgets_the_token() {
    // Nothing listens on this port.
    let store = Arc::new(MemoryStore::default());
    store.set("k", &Secret::new("r1")).unwrap();
    let source =
        EchoBookSource::restore("http://127.0.0.1:9", client(), store.clone(), "k").unwrap();
    assert!(matches!(source.sign_out(), Err(Error::Network(_))));
    assert_eq!(store.get("k").unwrap(), None);
}

#[test]
fn debug_output_never_shows_tokens() {
    let mut server = Server::new();
    server
        .mock("POST", "/api/v1/auth/refresh")
        .with_header("content-type", "application/json")
        .with_body(tokens("access-secret", "refresh-secret"))
        .create();
    server
        .mock("GET", "/api/v1/me")
        .with_header("content-type", "application/json")
        .with_body(user())
        .create();
    let (source, _store, _) = restored(&server, "r1");
    source.account().unwrap();
    let dump = format!("{source:?}");
    assert!(!dump.contains("secret"), "{dump}");
    assert!(!dump.contains("r1"), "{dump}");
}

/// Against a real server: `ECHOBOOK_TEST_URL`, `ECHOBOOK_TEST_USER` and
/// `ECHOBOOK_TEST_PASSWORD` (an account without two-factor sign-in). Run with
/// `cargo test -p echobook-core --test echobook_api -- --ignored`.
#[test]
#[ignore = "needs a real server: set ECHOBOOK_TEST_URL, ECHOBOOK_TEST_USER, ECHOBOOK_TEST_PASSWORD"]
fn real_server() {
    let (Ok(url), Ok(user), Ok(password)) = (
        std::env::var("ECHOBOOK_TEST_URL"),
        std::env::var("ECHOBOOK_TEST_USER"),
        std::env::var("ECHOBOOK_TEST_PASSWORD"),
    ) else {
        panic!("set ECHOBOOK_TEST_URL, ECHOBOOK_TEST_USER and ECHOBOOK_TEST_PASSWORD");
    };
    let store = Arc::new(MemoryStore::default());
    let source = EchoBookSource::new(&url, client(), store.clone()).unwrap();
    let status = source.check_server().unwrap();
    assert!(!status.needs_setup, "finish setup in the web app first");
    let step = source
        .sign_in(&user, &Secret::new(password), "EchoBook client tests")
        .unwrap();
    assert!(
        matches!(step, SignInStep::SignedIn),
        "use an account without two-factor sign-in"
    );
    let key = source.store_key().unwrap();
    let account = source.account().unwrap();
    assert_eq!(account.username.to_lowercase(), user.to_lowercase());
    source.libraries().unwrap();
    assert!(!source.sessions().unwrap().is_empty());

    // A restart: only the saved refresh token, so the next call rotates it.
    let before = store.get(&key).unwrap();
    let restarted = EchoBookSource::restore(&url, client(), store.clone(), &key).unwrap();
    restarted.account().unwrap();
    assert_ne!(store.get(&key).unwrap(), before);

    restarted.sign_out().unwrap();
    assert_eq!(store.get(&key).unwrap(), None);
}
