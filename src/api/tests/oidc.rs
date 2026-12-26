use std::collections::HashMap;
use std::sync::Arc;

use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{EcdsaKeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use axum::http::header;
use axum::routing::{get, post};
use axum::{Json, Router};
use jsonwebtoken::jwk::{Jwk, JwkSet, KeyAlgorithm, PublicKeyUse, ThumbprintHash};
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use url::{form_urlencoded, Url};
use woom_dev_oidc::{DevOidcConfig, DevOidcServer, DevUser};

use super::*;
use crate::config::OidcConfig;

fn cookie_pair_from_set_cookie(headers: &reqwest::header::HeaderMap, name: &str) -> Option<String> {
    for raw in headers.get_all(reqwest::header::SET_COOKIE) {
        let Ok(text) = raw.to_str() else {
            continue;
        };
        let first = text.split(';').next()?.trim();
        let (key, value) = first.split_once('=')?;
        if key == name {
            return Some(value.to_string());
        }
    }
    None
}

fn find_set_cookie(headers: &reqwest::header::HeaderMap, name: &str) -> Option<String> {
    headers
        .get_all(reqwest::header::SET_COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .find(|line| line.starts_with(&format!("{name}=")))
        .map(ToOwned::to_owned)
}

fn no_redirect_client() -> reqwest::Client {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
}

async fn spawn_oidc_app(
    issuer: &str,
    client_id: &str,
    client_secret: &str,
    public_url: &str,
) -> (tokio::net::TcpListener, AppState) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let cfg = Config {
        oidc: Some(OidcConfig {
            issuer: issuer.to_string(),
            client_id: client_id.to_string(),
            client_secret: client_secret.to_string(),
            public_url: public_url.to_string(),
        }),
        ..test_config("http://127.0.0.1:9")
    };
    let state = AppState::new(Arc::new(Store::memory()), crate::events::new_bus(), cfg);
    (listener, state)
}

async fn bind_oidc_pair(
    client_id: &str,
    client_secret: &str,
) -> (String, TestServer, AppState, DevOidcServer) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let woom_origin = format!("http://{}", listener.local_addr().unwrap());
    let dev_oidc = DevOidcServer::spawn(DevOidcConfig {
        issuer: String::new(),
        client_id: client_id.to_string(),
        client_secret: client_secret.to_string(),
        redirect_uris: vec![format!("{woom_origin}/auth/callback")],
        users: DevUser::presets(),
    })
    .await;
    let cfg = Config {
        oidc: Some(OidcConfig {
            issuer: dev_oidc.issuer().to_string(),
            client_id: client_id.to_string(),
            client_secret: client_secret.to_string(),
            public_url: woom_origin.clone(),
        }),
        ..test_config("http://127.0.0.1:9")
    };
    let state = AppState::new(Arc::new(Store::memory()), crate::events::new_bus(), cfg);
    let app = router(state.clone());
    let task = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    let server = TestServer {
        origin: woom_origin.clone(),
        task,
    };
    (woom_origin, server, state, dev_oidc)
}

struct LoginOutcome {
    callback_location: String,
    session_cookie: String,
    token_json: Value,
}

async fn complete_dev_login(
    client: &reqwest::Client,
    woom_origin: &str,
    sub: &str,
    return_to: Option<&str>,
) -> LoginOutcome {
    let login_url = match return_to {
        Some(rt) => {
            let mut url = Url::parse(&format!("{woom_origin}/auth/login")).unwrap();
            url.query_pairs_mut().append_pair("return_to", rt);
            url.to_string()
        }
        None => format!("{woom_origin}/auth/login"),
    };
    let login_resp = client.get(&login_url).send().await.unwrap();
    assert_eq!(login_resp.status(), ReqwestStatus::SEE_OTHER);
    let login_set_cookie = find_set_cookie(login_resp.headers(), "woom_login").unwrap();
    assert!(login_set_cookie.contains("HttpOnly"));
    assert!(login_set_cookie.contains("SameSite=Lax"));
    assert!(login_set_cookie.contains("Path=/auth"));
    assert!(!login_set_cookie.contains("; Secure"));

    let login_cookie = cookie_pair_from_set_cookie(login_resp.headers(), "woom_login").unwrap();
    let idp_redirect = Url::parse(
        login_resp
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap(),
    )
    .unwrap();
    let params: HashMap<String, String> = idp_redirect
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    assert_eq!(
        params.get("code_challenge_method").map(String::as_str),
        Some("S256")
    );

    let authorize_url = format!(
        "{}://{}{}",
        idp_redirect.scheme(),
        idp_redirect.authority(),
        idp_redirect.path()
    );
    let idp_submit = client
        .post(&authorize_url)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(
            form_urlencoded::Serializer::new(String::new())
                .append_pair("response_type", &params["response_type"])
                .append_pair("client_id", &params["client_id"])
                .append_pair("redirect_uri", &params["redirect_uri"])
                .append_pair("scope", &params["scope"])
                .append_pair("state", &params["state"])
                .append_pair("nonce", &params["nonce"])
                .append_pair("code_challenge", &params["code_challenge"])
                .append_pair("code_challenge_method", &params["code_challenge_method"])
                .append_pair("selected_sub", sub)
                .finish(),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(idp_submit.status(), ReqwestStatus::SEE_OTHER);
    let callback_url = idp_submit
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap();

    let cb_resp = client
        .get(callback_url)
        .header(header::COOKIE, format!("woom_login={login_cookie}"))
        .send()
        .await
        .unwrap();
    assert_eq!(cb_resp.status(), ReqwestStatus::SEE_OTHER);
    let callback_location = cb_resp
        .headers()
        .get(header::LOCATION)
        .unwrap()
        .to_str()
        .unwrap()
        .to_string();
    let clear_login = find_set_cookie(cb_resp.headers(), "woom_login").unwrap();
    assert!(clear_login.contains("Max-Age=0"));
    let session_cookie = cookie_pair_from_set_cookie(cb_resp.headers(), "woom_session").unwrap();

    let token_resp = client
        .get(format!("{woom_origin}/auth/token"))
        .header(header::COOKIE, format!("woom_session={session_cookie}"))
        .send()
        .await
        .unwrap();
    assert_eq!(token_resp.status(), ReqwestStatus::OK);
    assert_eq!(
        token_resp
            .headers()
            .get(header::CACHE_CONTROL)
            .and_then(|v| v.to_str().ok()),
        Some("no-store")
    );
    let token_json: Value = token_resp.json().await.unwrap();
    LoginOutcome {
        callback_location,
        session_cookie,
        token_json,
    }
}

#[tokio::test]
async fn anonymous_mode_exposes_disabled_config_and_rejects_oidc_tokens() {
    let (server, _state) = spawn_app("http://127.0.0.1:9").await;
    let client = no_redirect_client();

    let cfg: Value = client
        .get(format!("{}/auth/config", server.origin))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg["required"], false);

    for (method, path) in [
        (reqwest::Method::GET, "/auth/login"),
        (reqwest::Method::GET, "/auth/callback"),
        (reqwest::Method::GET, "/auth/token"),
        (reqwest::Method::POST, "/auth/logout"),
    ] {
        let resp = client
            .request(method, format!("{}{path}", server.origin))
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), ReqwestStatus::NOT_FOUND, "path={path}");
    }

    let oidc_token = encode_user_token(TEST_SECRET, "oidc:abc", true, 900).unwrap();
    let resp = client
        .get(format!("{}/user/records", server.origin))
        .bearer_auth(&oidc_token)
        .send()
        .await
        .unwrap();
    assert_eq!(resp.status(), ReqwestStatus::UNAUTHORIZED);

    let sse_resp = client
        .get(format!("{}/room/123-456-789/events", server.origin))
        .bearer_auth(&oidc_token)
        .send()
        .await
        .unwrap();
    assert_eq!(sse_resp.status(), ReqwestStatus::UNAUTHORIZED);
}

#[tokio::test]
async fn oidc_full_flow_multi_device_ownership_and_logout() {
    let (woom_origin, _server, _state, _dev_oidc) =
        bind_oidc_pair("woom", "oidc-test-secret").await;
    let client = no_redirect_client();

    let cfg: Value = client
        .get(format!("{woom_origin}/auth/config"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(cfg["required"], true);

    // Anonymous signup is disabled when OIDC is active.
    let anon_signup = client
        .post(format!("{woom_origin}/user/"))
        .send()
        .await
        .unwrap();
    assert_eq!(anon_signup.status(), ReqwestStatus::FORBIDDEN);

    // Pre-existing 10-year anonymous JWTs are rejected on REST and SSE.
    let anon_token =
        encode_user_token(TEST_SECRET, "legacy-user", false, 10 * 365 * 24 * 3600).unwrap();
    assert_eq!(
        client
            .get(format!("{woom_origin}/user/records"))
            .bearer_auth(&anon_token)
            .send()
            .await
            .unwrap()
            .status(),
        ReqwestStatus::UNAUTHORIZED
    );
    assert_eq!(
        client
            .get(format!("{woom_origin}/room/123-456-789/events"))
            .bearer_auth(&anon_token)
            .send()
            .await
            .unwrap()
            .status(),
        ReqwestStatus::UNAUTHORIZED
    );

    // Over-TTL OIDC JWT is rejected.
    let long_oidc = encode_user_token(TEST_SECRET, "oidc:long", true, 3600).unwrap();
    assert_eq!(
        client
            .get(format!("{woom_origin}/user/records"))
            .bearer_auth(&long_oidc)
            .send()
            .await
            .unwrap()
            .status(),
        ReqwestStatus::UNAUTHORIZED
    );

    // Alice logs in on device 1 with a typed room return_to.
    let alice1 = complete_dev_login(&client, &woom_origin, "alice", Some("/123-456-789")).await;
    assert_eq!(alice1.callback_location, "/123-456-789");
    let alice_uid = alice1.token_json["userId"].as_str().unwrap().to_string();
    assert_eq!(alice1.token_json["streamId"], alice_uid);
    assert_eq!(alice1.token_json["name"], "Alice");
    assert_eq!(alice1.token_json["expiresIn"], 900);
    assert!(alice_uid.starts_with("oidc:"));
    assert_eq!(alice_uid.len(), 69);
    let alice1_token = alice1.token_json["token"].as_str().unwrap();

    // Alice creates a room and joins on device 1.
    let room: Value = client
        .post(format!("{woom_origin}/room/"))
        .bearer_auth(alice1_token)
        .json(&json!({}))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let room_id = room["roomId"].as_str().unwrap().to_string();
    let join1: Value = client
        .post(format!("{woom_origin}/room/{room_id}/join"))
        .bearer_auth(alice1_token)
        .json(&json!({ "name": "Alice Laptop" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let stream1 = join1["streamId"].as_str().unwrap().to_string();
    assert_ne!(stream1, alice_uid);

    // Alice logs in again on device 2 and keeps the exact same owner identity.
    let alice2 = complete_dev_login(&client, &woom_origin, "alice", None).await;
    assert_eq!(alice2.token_json["userId"], alice_uid);
    let alice2_token = alice2.token_json["token"].as_str().unwrap();
    let detail: Value = client
        .get(format!("{woom_origin}/room/{room_id}"))
        .bearer_auth(alice2_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(detail["owner"], alice_uid);

    let join2: Value = client
        .post(format!("{woom_origin}/room/{room_id}/join"))
        .bearer_auth(alice2_token)
        .json(&json!({ "name": "Alice Phone" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let stream2 = join2["streamId"].as_str().unwrap().to_string();
    assert_ne!(stream2, stream1);

    let active_detail: Value = client
        .get(format!("{woom_origin}/room/{room_id}"))
        .bearer_auth(alice2_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(active_detail["participants"].as_array().unwrap().len(), 1);
    assert_eq!(
        active_detail["participants"][0]["streams"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // Bob logs in and joins; cannot access room records as non-owner.
    let bob = complete_dev_login(&client, &woom_origin, "bob", None).await;
    let bob_token = bob.token_json["token"].as_str().unwrap();
    assert_ne!(bob.token_json["userId"], alice_uid);
    assert_eq!(
        client
            .post(format!("{woom_origin}/room/{room_id}/join"))
            .bearer_auth(bob_token)
            .json(&json!({ "name": "Bob" }))
            .send()
            .await
            .unwrap()
            .status(),
        ReqwestStatus::OK
    );

    // Device 2 ends the meeting and reads records across both endpoints.
    assert_eq!(
        client
            .post(format!("{woom_origin}/room/{room_id}/end"))
            .bearer_auth(alice2_token)
            .send()
            .await
            .unwrap()
            .status(),
        ReqwestStatus::NO_CONTENT
    );
    let room_recs: Value = client
        .get(format!("{woom_origin}/room/{room_id}/records"))
        .bearer_auth(alice2_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(room_recs.as_array().unwrap().len(), 1);
    let my_recs: Value = client
        .get(format!("{woom_origin}/user/records"))
        .bearer_auth(alice2_token)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(my_recs
        .as_array()
        .unwrap()
        .iter()
        .any(|r| r["roomId"] == room_id));

    assert_eq!(
        client
            .get(format!("{woom_origin}/room/{room_id}/records"))
            .bearer_auth(bob_token)
            .send()
            .await
            .unwrap()
            .status(),
        ReqwestStatus::FORBIDDEN
    );

    // Logout clears session cookie.
    let logout_resp = client
        .post(format!("{woom_origin}/auth/logout"))
        .send()
        .await
        .unwrap();
    assert_eq!(logout_resp.status(), ReqwestStatus::NO_CONTENT);
    assert!(find_set_cookie(logout_resp.headers(), "woom_session")
        .unwrap()
        .contains("Max-Age=0"));
    assert_eq!(
        cookie_pair_from_set_cookie(logout_resp.headers(), "woom_session"),
        Some(String::new())
    );
    assert_eq!(
        client
            .get(format!("{woom_origin}/auth/token"))
            .header(header::COOKIE, "woom_session=")
            .send()
            .await
            .unwrap()
            .status(),
        ReqwestStatus::UNAUTHORIZED
    );
    assert!(!alice1.session_cookie.is_empty());
}

#[tokio::test]
async fn oidc_rejects_state_cookie_replay_and_open_redirects() {
    let (woom_origin, _server, _state, _dev_oidc) =
        bind_oidc_pair("woom", "oidc-test-secret").await;
    let client = no_redirect_client();

    // Missing login cookie.
    assert_eq!(
        client
            .get(format!("{woom_origin}/auth/callback?code=abc&state=xyz"))
            .send()
            .await
            .unwrap()
            .status(),
        ReqwestStatus::UNAUTHORIZED
    );

    // Open redirect falls back to '/'.
    let open =
        complete_dev_login(&client, &woom_origin, "alice", Some("https://evil.example")).await;
    assert_eq!(open.callback_location, "/");
    let scheme_rel =
        complete_dev_login(&client, &woom_origin, "alice", Some("//evil.example")).await;
    assert_eq!(scheme_rel.callback_location, "/");

    // Start login, tamper with state, then replay valid code.
    let login_resp = client
        .get(format!("{woom_origin}/auth/login"))
        .send()
        .await
        .unwrap();
    let login_cookie = cookie_pair_from_set_cookie(login_resp.headers(), "woom_login").unwrap();
    let idp_redirect = Url::parse(
        login_resp
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap(),
    )
    .unwrap();
    let params: HashMap<String, String> = idp_redirect
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    let authorize_url = format!(
        "{}://{}{}",
        idp_redirect.scheme(),
        idp_redirect.authority(),
        idp_redirect.path()
    );
    let idp_submit = client
        .post(&authorize_url)
        .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
        .body(
            form_urlencoded::Serializer::new(String::new())
                .append_pair("response_type", &params["response_type"])
                .append_pair("client_id", &params["client_id"])
                .append_pair("redirect_uri", &params["redirect_uri"])
                .append_pair("scope", &params["scope"])
                .append_pair("state", &params["state"])
                .append_pair("nonce", &params["nonce"])
                .append_pair("code_challenge", &params["code_challenge"])
                .append_pair("code_challenge_method", &params["code_challenge_method"])
                .append_pair("selected_sub", "alice")
                .finish(),
        )
        .send()
        .await
        .unwrap();
    let callback_url = Url::parse(
        idp_submit
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap(),
    )
    .unwrap();
    let code = callback_url
        .query_pairs()
        .find(|(k, _)| k == "code")
        .unwrap()
        .1
        .into_owned();

    // State mismatch rejected.
    let bad_state = client
        .get(format!(
            "{woom_origin}/auth/callback?code={code}&state=tampered"
        ))
        .header(header::COOKIE, format!("woom_login={login_cookie}"))
        .send()
        .await
        .unwrap();
    assert_eq!(bad_state.status(), ReqwestStatus::UNAUTHORIZED);

    // Valid callback succeeds once.
    let good = client
        .get(callback_url.as_str())
        .header(header::COOKIE, format!("woom_login={login_cookie}"))
        .send()
        .await
        .unwrap();
    assert_eq!(good.status(), ReqwestStatus::SEE_OTHER);

    // Replaying the same code fails.
    let replay = client
        .get(callback_url.as_str())
        .header(header::COOKIE, format!("woom_login={login_cookie}"))
        .send()
        .await
        .unwrap();
    assert_eq!(replay.status(), ReqwestStatus::UNAUTHORIZED);
}

#[tokio::test]
async fn oidc_refreshes_jwks_on_key_rotation() {
    let (woom_origin, _server, state, dev_oidc) = bind_oidc_pair("woom", "oidc-test-secret").await;
    let client = no_redirect_client();

    let first = complete_dev_login(&client, &woom_origin, "alice", None).await;
    let first_uid = first.token_json["userId"].as_str().unwrap().to_string();

    let old_kid = dev_oidc.state().current_kid().await;
    let new_kid = dev_oidc.state().rotate_signing_key().await;
    assert_ne!(old_kid, new_kid);
    state
        .oidc
        .as_ref()
        .unwrap()
        .expire_jwks_refresh_cooldown()
        .await;

    let second = complete_dev_login(&client, &woom_origin, "alice", None).await;
    assert_eq!(second.token_json["userId"], first_uid);
}

#[tokio::test]
async fn oidc_rejects_bad_nonce_aud_iss_and_hs256_id_tokens() {
    let rng = SystemRandom::new();
    let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng).unwrap();
    let enc_key = EncodingKey::from_ec_der(pkcs8.as_ref());
    let mut jwk: Jwk = Jwk::from_encoding_key(&enc_key, Algorithm::ES256).unwrap();
    let kid = jwk.thumbprint(ThumbprintHash::SHA256).unwrap();
    jwk.common.key_id = Some(kid.clone());
    jwk.common.public_key_use = Some(PublicKeyUse::Signature);
    jwk.common.key_algorithm = Some(KeyAlgorithm::ES256);

    let next_token: Arc<Mutex<String>> = Arc::new(Mutex::new(String::new()));
    let idp_listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let idp_origin = format!("http://{}", idp_listener.local_addr().unwrap());

    let idp_origin_meta = idp_origin.clone();
    let jwks_doc = JwkSet { keys: vec![jwk] };
    let next_token_handler = next_token.clone();
    let idp_app = Router::new()
        .route(
            "/.well-known/openid-configuration",
            get(move || {
                let iss = idp_origin_meta.clone();
                async move {
                    Json(json!({
                        "issuer": iss,
                        "authorization_endpoint": format!("{iss}/authorize"),
                        "token_endpoint": format!("{iss}/token"),
                        "jwks_uri": format!("{iss}/jwks"),
                    }))
                }
            }),
        )
        .route(
            "/jwks",
            get(move || {
                let doc = jwks_doc.clone();
                async move { Json(doc) }
            }),
        )
        .route(
            "/token",
            post(move || {
                let tok = next_token_handler.clone();
                async move {
                    let id_token = tok.lock().await.clone();
                    Json(json!({ "id_token": id_token, "token_type": "Bearer" }))
                }
            }),
        );
    let _idp_task = tokio::spawn(async move {
        axum::serve(idp_listener, idp_app).await.unwrap();
    });

    let (woom_listener, state) =
        spawn_oidc_app(&idp_origin, "woom", "oidc-secret", "http://127.0.0.1:4000").await;
    let woom_origin = format!("http://{}", woom_listener.local_addr().unwrap());
    let _woom_server = TestServer {
        origin: woom_origin.clone(),
        task: tokio::spawn(async move {
            axum::serve(woom_listener, router(state)).await.unwrap();
        }),
    };

    let client = no_redirect_client();
    let now = crate::store::now_secs() as u64;
    let es_header = || {
        let mut h = Header::new(Algorithm::ES256);
        h.kid = Some(kid.clone());
        h
    };

    let cases = [
        (
            "wrong-nonce",
            "wrong-nonce",
            idp_origin.as_str(),
            "woom",
            false,
        ),
        (
            "wrong-aud",
            "match",
            idp_origin.as_str(),
            "other-client",
            false,
        ),
        ("wrong-iss", "match", "https://wrong.issuer", "woom", false),
        ("hs256", "match", idp_origin.as_str(), "woom", true),
    ];

    for (label, nonce_mode, iss, aud, use_hs256) in cases {
        let login_resp = client
            .get(format!("{woom_origin}/auth/login"))
            .send()
            .await
            .unwrap();
        let login_cookie = cookie_pair_from_set_cookie(login_resp.headers(), "woom_login").unwrap();
        let redirect = Url::parse(
            login_resp
                .headers()
                .get(header::LOCATION)
                .unwrap()
                .to_str()
                .unwrap(),
        )
        .unwrap();
        let state_val = redirect
            .query_pairs()
            .find(|(k, _)| k == "state")
            .unwrap()
            .1
            .into_owned();
        let nonce_val = redirect
            .query_pairs()
            .find(|(k, _)| k == "nonce")
            .unwrap()
            .1
            .into_owned();
        let claimed_nonce = if nonce_mode == "match" {
            nonce_val.as_str()
        } else {
            nonce_mode
        };
        let claims = json!({
            "iss": iss,
            "sub": "alice",
            "aud": aud,
            "nonce": claimed_nonce,
            "iat": now,
            "exp": now + 300,
        });
        let forged = if use_hs256 {
            encode(
                &Header::new(Algorithm::HS256),
                &claims,
                &EncodingKey::from_secret(b"oidc-secret").unwrap(),
            )
            .unwrap()
        } else {
            encode(&es_header(), &claims, &enc_key).unwrap()
        };
        *next_token.lock().await = forged;

        let cb_resp = client
            .get(format!(
                "{woom_origin}/auth/callback?code=c1&state={state_val}"
            ))
            .header(header::COOKIE, format!("woom_login={login_cookie}"))
            .send()
            .await
            .unwrap();
        assert_eq!(
            cb_resp.status(),
            ReqwestStatus::UNAUTHORIZED,
            "case={label}"
        );
    }
}
