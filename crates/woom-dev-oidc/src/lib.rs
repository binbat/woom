//! Minimal OpenID Connect Core 1.0 Provider for local development and tests.
//!
//! **DEVELOPMENT / TEST ONLY — DO NOT USE IN PRODUCTION.**
//!
//! Implements Authorization Code + PKCE (`S256`), discovery, JWKS (`ES256`),
//! `/authorize` account picker, `/token`, `/userinfo`, `/logout`, and `/healthz`
//! strictly in memory with no database and no password verification.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use aws_lc_rs::constant_time::verify_slices_are_equal;
use aws_lc_rs::digest::{digest, SHA256};
use aws_lc_rs::rand::SystemRandom;
use aws_lc_rs::signature::{EcdsaKeyPair, ECDSA_P256_SHA256_FIXED_SIGNING};
use axum::body::Bytes;
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::{STANDARD as BASE64_STD, URL_SAFE_NO_PAD};
use base64::Engine;
use jsonwebtoken::jwk::{Jwk, JwkSet, KeyAlgorithm, PublicKeyUse, ThumbprintHash};
use jsonwebtoken::{encode, Algorithm, EncodingKey, Header};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::RwLock;
use tokio::task::JoinHandle;
use url::{form_urlencoded, Url};

const CODE_TTL_SECS: u64 = 120;
const ACCESS_TOKEN_TTL_SECS: u64 = 600;
const ID_TOKEN_TTL_SECS: u64 = 600;
const MAX_ENTRIES: usize = 1024;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DevUser {
    pub sub: String,
    pub name: String,
    pub preferred_username: String,
    pub email: String,
}

impl DevUser {
    pub fn presets() -> Vec<Self> {
        vec![
            Self {
                sub: "alice".to_string(),
                name: "Alice".to_string(),
                preferred_username: "alice".to_string(),
                email: "alice@example.test".to_string(),
            },
            Self {
                sub: "bob".to_string(),
                name: "Bob".to_string(),
                preferred_username: "bob".to_string(),
                email: "bob@example.test".to_string(),
            },
            Self {
                sub: "carol".to_string(),
                name: "Carol".to_string(),
                preferred_username: "carol".to_string(),
                email: "carol@example.test".to_string(),
            },
        ]
    }
}

#[derive(Clone)]
pub struct DevOidcConfig {
    pub issuer: String,
    pub client_id: String,
    pub client_secret: String,
    pub redirect_uris: Vec<String>,
    pub users: Vec<DevUser>,
}

struct SigningKey {
    kid: String,
    encoding_key: EncodingKey,
    public_jwk: Jwk,
}

impl SigningKey {
    fn generate() -> Self {
        let rng = SystemRandom::new();
        let pkcs8 = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_FIXED_SIGNING, &rng)
            .expect("failed to generate ephemeral ES256 keypair");
        let encoding_key = EncodingKey::from_ec_der(pkcs8.as_ref());
        let mut public_jwk = Jwk::from_encoding_key(&encoding_key, Algorithm::ES256)
            .expect("failed to derive public JWK");
        let kid = public_jwk
            .thumbprint(ThumbprintHash::SHA256)
            .expect("failed to compute JWK thumbprint");
        public_jwk.common.key_id = Some(kid.clone());
        public_jwk.common.public_key_use = Some(PublicKeyUse::Signature);
        public_jwk.common.key_algorithm = Some(KeyAlgorithm::ES256);
        Self {
            kid,
            encoding_key,
            public_jwk,
        }
    }
}

#[derive(Clone)]
struct AuthCodeRecord {
    client_id: String,
    redirect_uri: String,
    nonce: Option<String>,
    code_challenge: String,
    user: DevUser,
    expires_at: u64,
}

#[derive(Clone)]
struct AccessTokenRecord {
    user: DevUser,
    expires_at: u64,
}

#[derive(Default)]
struct EphemeralStore {
    codes: HashMap<String, AuthCodeRecord>,
    access_tokens: HashMap<String, AccessTokenRecord>,
}

impl EphemeralStore {
    fn prune(&mut self, now: u64) {
        self.codes.retain(|_, record| record.expires_at > now);
        self.access_tokens
            .retain(|_, record| record.expires_at > now);
        if self.codes.len() >= MAX_ENTRIES {
            self.codes.clear();
        }
        if self.access_tokens.len() >= MAX_ENTRIES {
            self.access_tokens.clear();
        }
    }
}

pub struct DevOidcState {
    pub cfg: DevOidcConfig,
    signing_key: RwLock<SigningKey>,
    store: RwLock<EphemeralStore>,
}

impl DevOidcState {
    pub fn new(mut cfg: DevOidcConfig) -> Self {
        cfg.issuer = cfg.issuer.trim_end_matches('/').to_string();
        if cfg.users.is_empty() {
            cfg.users = DevUser::presets();
        }
        Self {
            cfg,
            signing_key: RwLock::new(SigningKey::generate()),
            store: RwLock::new(EphemeralStore::default()),
        }
    }

    /// Replaces the active `ES256` signing key and `kid` so tests can verify
    /// relying-party JWKS refresh on key rotation.
    pub async fn rotate_signing_key(&self) -> String {
        let next = SigningKey::generate();
        let kid = next.kid.clone();
        *self.signing_key.write().await = next;
        kid
    }

    pub async fn current_kid(&self) -> String {
        self.signing_key.read().await.kid.clone()
    }
}

pub struct DevOidcServer {
    issuer: String,
    state: Arc<DevOidcState>,
    task: JoinHandle<()>,
}

impl DevOidcServer {
    /// Spawns a local dev/test OIDC server bound to `127.0.0.1:0`.
    /// When `cfg.issuer` is empty, it is populated with the bound origin.
    pub async fn spawn(mut cfg: DevOidcConfig) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("failed to bind dev OIDC listener");
        let addr = listener.local_addr().expect("missing dev OIDC local addr");
        if cfg.issuer.trim().is_empty() {
            cfg.issuer = format!("http://127.0.0.1:{}", addr.port());
        }
        let issuer = cfg.issuer.trim_end_matches('/').to_string();
        let state = Arc::new(DevOidcState::new(cfg));
        let app = router(state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app)
                .await
                .expect("dev OIDC server error");
        });
        Self {
            issuer,
            state,
            task,
        }
    }

    pub fn issuer(&self) -> &str {
        &self.issuer
    }

    pub fn state(&self) -> &Arc<DevOidcState> {
        &self.state
    }
}

impl Drop for DevOidcServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub fn router(state: Arc<DevOidcState>) -> Router {
    Router::new()
        .route("/.well-known/openid-configuration", get(discovery))
        .route("/.well-known/jwks.json", get(jwks))
        .route("/authorize", get(authorize_page).post(authorize_submit))
        .route("/token", post(token))
        .route("/userinfo", get(userinfo))
        .route("/logout", get(logout))
        .route("/healthz", get(healthz))
        .with_state(state)
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs()
}

fn no_store_json(status: StatusCode, value: serde_json::Value) -> Response {
    (status, [(header::CACHE_CONTROL, "no-store")], Json(value)).into_response()
}

fn oauth_error(status: StatusCode, code: &str, description: &str) -> Response {
    no_store_json(
        status,
        json!({ "error": code, "error_description": description }),
    )
}

async fn healthz() -> impl IntoResponse {
    (StatusCode::OK, "ok")
}

async fn discovery(State(state): State<Arc<DevOidcState>>) -> Response {
    let issuer = state.cfg.issuer.trim_end_matches('/');
    no_store_json(
        StatusCode::OK,
        json!({
            "issuer": issuer,
            "authorization_endpoint": format!("{issuer}/authorize"),
            "token_endpoint": format!("{issuer}/token"),
            "userinfo_endpoint": format!("{issuer}/userinfo"),
            "jwks_uri": format!("{issuer}/.well-known/jwks.json"),
            "end_session_endpoint": format!("{issuer}/logout"),
            "response_types_supported": ["code"],
            "subject_types_supported": ["public"],
            "id_token_signing_alg_values_supported": ["ES256"],
            "scopes_supported": ["openid", "profile", "email"],
            "token_endpoint_auth_methods_supported": ["client_secret_basic", "client_secret_post"],
            "code_challenge_methods_supported": ["S256"],
            "claims_supported": ["iss", "sub", "aud", "exp", "iat", "nonce", "name", "preferred_username", "email"]
        }),
    )
}

async fn jwks(State(state): State<Arc<DevOidcState>>) -> Response {
    let key = state.signing_key.read().await;
    let set = JwkSet {
        keys: vec![key.public_jwk.clone()],
    };
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Json(set),
    )
        .into_response()
}

#[derive(Deserialize)]
struct AuthorizeParams {
    response_type: Option<String>,
    client_id: Option<String>,
    redirect_uri: Option<String>,
    scope: Option<String>,
    state: Option<String>,
    nonce: Option<String>,
    code_challenge: Option<String>,
    code_challenge_method: Option<String>,
}

struct ValidatedAuthRequest {
    client_id: String,
    redirect_uri: String,
    state: Option<String>,
    nonce: Option<String>,
    code_challenge: String,
}

fn validate_authorize(
    cfg: &DevOidcConfig,
    params: &AuthorizeParams,
) -> Result<ValidatedAuthRequest, (StatusCode, &'static str, &'static str)> {
    if params.response_type.as_deref() != Some("code") {
        return Err((
            StatusCode::BAD_REQUEST,
            "unsupported_response_type",
            "response_type must be code",
        ));
    }
    let client_id = params.client_id.as_deref().unwrap_or_default();
    if client_id != cfg.client_id {
        return Err((
            StatusCode::BAD_REQUEST,
            "invalid_client",
            "unknown client_id",
        ));
    }
    let redirect_uri = params.redirect_uri.as_deref().unwrap_or_default();
    if !cfg
        .redirect_uris
        .iter()
        .any(|allowed| allowed == redirect_uri)
    {
        return Err((
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "redirect_uri is not registered",
        ));
    }
    let has_openid = params
        .scope
        .as_deref()
        .is_some_and(|scope| scope.split_whitespace().any(|part| part == "openid"));
    if !has_openid {
        return Err((
            StatusCode::BAD_REQUEST,
            "invalid_scope",
            "scope must include openid",
        ));
    }
    let code_challenge = params
        .code_challenge
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or((
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "code_challenge is required",
        ))?;
    if params.code_challenge_method.as_deref() != Some("S256") {
        return Err((
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "code_challenge_method must be S256",
        ));
    }
    Ok(ValidatedAuthRequest {
        client_id: client_id.to_string(),
        redirect_uri: redirect_uri.to_string(),
        state: params.state.clone(),
        nonce: params.nonce.clone(),
        code_challenge: code_challenge.to_string(),
    })
}

fn escape_html(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#x27;"),
            _ => out.push(ch),
        }
    }
    out
}

fn hidden_input(name: &str, value: &str) -> String {
    format!(
        r#"<input type="hidden" name="{}" value="{}">"#,
        escape_html(name),
        escape_html(value)
    )
}

async fn authorize_page(
    State(state): State<Arc<DevOidcState>>,
    Query(params): Query<AuthorizeParams>,
) -> Response {
    let validated = match validate_authorize(&state.cfg, &params) {
        Ok(v) => v,
        Err((status, code, desc)) => return oauth_error(status, code, desc),
    };

    let mut hidden_fields = String::new();
    hidden_fields.push_str(&hidden_input("response_type", "code"));
    hidden_fields.push_str(&hidden_input("client_id", &validated.client_id));
    hidden_fields.push_str(&hidden_input("redirect_uri", &validated.redirect_uri));
    hidden_fields.push_str(&hidden_input(
        "scope",
        params.scope.as_deref().unwrap_or("openid"),
    ));
    if let Some(st) = &validated.state {
        hidden_fields.push_str(&hidden_input("state", st));
    }
    if let Some(nonce) = &validated.nonce {
        hidden_fields.push_str(&hidden_input("nonce", nonce));
    }
    hidden_fields.push_str(&hidden_input("code_challenge", &validated.code_challenge));
    hidden_fields.push_str(&hidden_input("code_challenge_method", "S256"));

    let mut user_buttons = String::new();
    for user in &state.cfg.users {
        let test_id = format!("dev-oidc-user-{}", user.sub);
        user_buttons.push_str(&format!(
            r#"<button type="submit" name="selected_sub" value="{sub}" data-testid="{tid}" class="user-btn"><strong>{name}</strong><span>{email}</span></button>"#,
            sub = escape_html(&user.sub),
            tid = escape_html(&test_id),
            name = escape_html(&user.name),
            email = escape_html(&user.email),
        ));
    }

    let html = format!(
        r#"<!doctype html>
<html lang="en">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1">
<title>WOOM Dev OIDC (DEV/TEST ONLY)</title>
<style>
  body {{ font-family: system-ui, -apple-system, sans-serif; background: #0f172a; color: #f1f5f9; margin: 0; padding: 2rem 1rem; display: flex; justify-content: center; }}
  main {{ width: 100%; max-width: 420px; background: #1e293b; border: 1px solid #334155; border-radius: 16px; padding: 1.5rem; box-sizing: border-box; }}
  .banner {{ background: #7c2d12; color: #ffedd5; border: 1px solid #ea580c; border-radius: 8px; padding: 0.5rem 0.75rem; font-size: 0.75rem; font-weight: 700; text-transform: uppercase; letter-spacing: 0.04em; margin-bottom: 1rem; text-align: center; }}
  h1 {{ margin: 0 0 0.25rem; font-size: 1.25rem; }}
  p {{ margin: 0 0 1rem; color: #94a3b8; font-size: 0.875rem; }}
  .users {{ display: flex; flex-direction: column; gap: 0.5rem; margin-bottom: 1.25rem; }}
  .user-btn {{ display: flex; justify-content: space-between; align-items: center; width: 100%; padding: 0.75rem 1rem; border-radius: 10px; border: 1px solid #475569; background: #0f172a; color: #f8fafc; cursor: pointer; font-size: 0.9rem; }}
  .user-btn:hover {{ border-color: #6366f1; background: #1e1b4b; }}
  .user-btn span {{ color: #94a3b8; font-size: 0.8rem; }}
  hr {{ border: none; border-top: 1px solid #334155; margin: 1rem 0; }}
  label {{ display: block; font-size: 0.75rem; color: #cbd5e1; margin-bottom: 0.25rem; }}
  input[type=text], input[type=email] {{ width: 100%; box-sizing: border-box; padding: 0.5rem 0.75rem; margin-bottom: 0.75rem; border-radius: 8px; border: 1px solid #475569; background: #0f172a; color: #f8fafc; }}
  .submit-btn {{ width: 100%; padding: 0.65rem 1rem; border-radius: 10px; border: none; background: #4f46e5; color: #fff; font-weight: 600; cursor: pointer; }}
  .submit-btn:hover {{ background: #6366f1; }}
</style>
</head>
<body>
<main>
  <div class="banner">Dev / Test Only — Do Not Use In Production</div>
  <h1>Sign in to {client}</h1>
  <p>Select a preset development account or supply a custom identity.</p>
  <form method="post" action="/authorize">
    {hidden_fields}
    <div class="users">
      {user_buttons}
    </div>
  </form>
  <hr>
  <form method="post" action="/authorize">
    {hidden_fields}
    <label for="custom_sub">Custom subject (sub)</label>
    <input id="custom_sub" name="custom_sub" type="text" required placeholder="dev-user" data-testid="dev-oidc-custom-sub">
    <label for="custom_name">Display name</label>
    <input id="custom_name" name="custom_name" type="text" placeholder="Dev User" data-testid="dev-oidc-custom-name">
    <label for="custom_email">Email</label>
    <input id="custom_email" name="custom_email" type="email" placeholder="dev@example.test" data-testid="dev-oidc-custom-email">
    <button type="submit" class="submit-btn" data-testid="dev-oidc-custom-submit">Sign in with custom user</button>
  </form>
</main>
</body>
</html>"#,
        client = escape_html(&validated.client_id),
        hidden_fields = hidden_fields,
        user_buttons = user_buttons,
    );

    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Html(html),
    )
        .into_response()
}

fn parse_form_map(body: &[u8]) -> HashMap<String, String> {
    form_urlencoded::parse(body)
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

async fn authorize_submit(State(state): State<Arc<DevOidcState>>, body: Bytes) -> Response {
    let form = parse_form_map(&body);
    let params = AuthorizeParams {
        response_type: form.get("response_type").cloned(),
        client_id: form.get("client_id").cloned(),
        redirect_uri: form.get("redirect_uri").cloned(),
        scope: form.get("scope").cloned(),
        state: form.get("state").cloned(),
        nonce: form.get("nonce").cloned(),
        code_challenge: form.get("code_challenge").cloned(),
        code_challenge_method: form.get("code_challenge_method").cloned(),
    };
    let validated = match validate_authorize(&state.cfg, &params) {
        Ok(v) => v,
        Err((status, code, desc)) => return oauth_error(status, code, desc),
    };

    let user = if let Some(sub) = form.get("selected_sub").filter(|s| !s.is_empty()) {
        match state.cfg.users.iter().find(|user| user.sub == *sub) {
            Some(user) => user.clone(),
            None => {
                return oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "unknown user");
            }
        }
    } else if let Some(sub) = form
        .get("custom_sub")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        let name = form
            .get("custom_name")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or(sub);
        let email = form
            .get("custom_email")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| format!("{sub}@example.test"));
        DevUser {
            sub: sub.to_string(),
            name: name.to_string(),
            preferred_username: sub.to_string(),
            email,
        }
    } else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "missing user");
    };

    let code = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let now = now_secs();
    {
        let mut store = state.store.write().await;
        store.prune(now);
        store.codes.insert(
            code.clone(),
            AuthCodeRecord {
                client_id: validated.client_id,
                redirect_uri: validated.redirect_uri.clone(),
                nonce: validated.nonce,
                code_challenge: validated.code_challenge,
                user,
                expires_at: now + CODE_TTL_SECS,
            },
        );
    }

    let Ok(mut redirect) = Url::parse(&validated.redirect_uri) else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "invalid redirect_uri",
        );
    };
    {
        let mut pairs = redirect.query_pairs_mut();
        pairs.append_pair("code", &code);
        if let Some(st) = validated.state.as_deref().filter(|s| !s.is_empty()) {
            pairs.append_pair("state", st);
        }
    }
    Redirect::to(redirect.as_str()).into_response()
}

fn decode_basic_auth(headers: &HeaderMap) -> Result<Option<(String, String)>, ()> {
    let Some(raw) = headers.get(header::AUTHORIZATION) else {
        return Ok(None);
    };
    let text = raw.to_str().map_err(|_| ())?;
    let Some((scheme, encoded)) = text.split_once(' ') else {
        return Err(());
    };
    if !scheme.eq_ignore_ascii_case("basic") {
        return Err(());
    }
    let decoded = BASE64_STD.decode(encoded.trim()).map_err(|_| ())?;
    let decoded = String::from_utf8(decoded).map_err(|_| ())?;
    let (id, secret) = decoded.split_once(':').ok_or(())?;
    // RFC 6749 §2.3.1 specifies application/x-www-form-urlencoded credentials inside Basic.
    let decode_part = |value: &str| {
        form_urlencoded::parse(format!("v={value}").as_bytes())
            .next()
            .map(|(_, v)| v.into_owned())
            .unwrap_or_else(|| value.to_string())
    };
    Ok(Some((decode_part(id), decode_part(secret))))
}

fn constant_eq(a: &str, b: &str) -> bool {
    verify_slices_are_equal(a.as_bytes(), b.as_bytes()).is_ok()
}

fn authenticate_client(
    cfg: &DevOidcConfig,
    headers: &HeaderMap,
    form: &HashMap<String, String>,
) -> Result<String, (StatusCode, &'static str, &'static str)> {
    let basic = decode_basic_auth(headers).map_err(|_| {
        (
            StatusCode::UNAUTHORIZED,
            "invalid_client",
            "malformed Authorization header",
        )
    })?;
    let post_id = form.get("client_id").map(String::as_str);
    let post_secret = form.get("client_secret").map(String::as_str);

    let (client_id, client_secret) = match (basic, post_secret) {
        (Some((bid, bsecret)), Some(psecret)) => {
            if post_id.is_some_and(|pid| pid != bid) || !constant_eq(&bsecret, psecret) {
                return Err((
                    StatusCode::UNAUTHORIZED,
                    "invalid_client",
                    "conflicting client authentication methods",
                ));
            }
            (bid, bsecret)
        }
        (Some(creds), None) => {
            if post_id.is_some_and(|pid| pid != creds.0) {
                return Err((
                    StatusCode::UNAUTHORIZED,
                    "invalid_client",
                    "client_id mismatch",
                ));
            }
            creds
        }
        (None, Some(psecret)) => match post_id {
            Some(pid) => (pid.to_string(), psecret.to_string()),
            None => {
                return Err((
                    StatusCode::UNAUTHORIZED,
                    "invalid_client",
                    "missing client_id",
                ));
            }
        },
        (None, None) => {
            return Err((
                StatusCode::UNAUTHORIZED,
                "invalid_client",
                "missing client credentials",
            ));
        }
    };

    if !constant_eq(&client_id, &cfg.client_id) || !constant_eq(&client_secret, &cfg.client_secret)
    {
        return Err((
            StatusCode::UNAUTHORIZED,
            "invalid_client",
            "invalid client credentials",
        ));
    }
    Ok(client_id)
}

#[derive(Serialize)]
struct IdTokenClaims<'a> {
    iss: &'a str,
    sub: &'a str,
    aud: &'a str,
    exp: u64,
    iat: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    nonce: Option<&'a str>,
    name: &'a str,
    preferred_username: &'a str,
    email: &'a str,
}

async fn token(
    State(state): State<Arc<DevOidcState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let form = parse_form_map(&body);
    let client_id = match authenticate_client(&state.cfg, &headers, &form) {
        Ok(id) => id,
        Err((status, code, desc)) => return oauth_error(status, code, desc),
    };

    if form.get("grant_type").map(String::as_str) != Some("authorization_code") {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "unsupported_grant_type",
            "grant_type must be authorization_code",
        );
    }
    let Some(code) = form.get("code").filter(|c| !c.is_empty()) else {
        return oauth_error(StatusCode::BAD_REQUEST, "invalid_request", "missing code");
    };
    let Some(redirect_uri) = form.get("redirect_uri").filter(|u| !u.is_empty()) else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "missing redirect_uri",
        );
    };
    let Some(code_verifier) = form.get("code_verifier").filter(|v| !v.is_empty()) else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "missing code_verifier",
        );
    };

    let now = now_secs();
    let record = {
        let mut store = state.store.write().await;
        store.codes.remove(code)
    };
    let Some(record) = record else {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "authorization code invalid or already used",
        );
    };
    if record.expires_at <= now
        || record.client_id != client_id
        || record.redirect_uri != *redirect_uri
    {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "authorization code expired or parameters mismatched",
        );
    }

    let computed = URL_SAFE_NO_PAD.encode(digest(&SHA256, code_verifier.as_bytes()).as_ref());
    if !constant_eq(&computed, &record.code_challenge) {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_grant",
            "PKCE verification failed",
        );
    }

    let issuer = state.cfg.issuer.trim_end_matches('/');
    let claims = IdTokenClaims {
        iss: issuer,
        sub: &record.user.sub,
        aud: &client_id,
        exp: now + ID_TOKEN_TTL_SECS,
        iat: now,
        nonce: record.nonce.as_deref(),
        name: &record.user.name,
        preferred_username: &record.user.preferred_username,
        email: &record.user.email,
    };

    let id_token = {
        let key = state.signing_key.read().await;
        let mut header = Header::new(Algorithm::ES256);
        header.kid = Some(key.kid.clone());
        match encode(&header, &claims, &key.encoding_key) {
            Ok(token) => token,
            Err(error) => {
                tracing::error!("dev OIDC failed to sign id_token: {error}");
                return oauth_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "server_error",
                    "token signing failed",
                );
            }
        }
    };

    let access_token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    {
        let mut store = state.store.write().await;
        store.prune(now);
        store.access_tokens.insert(
            access_token.clone(),
            AccessTokenRecord {
                user: record.user,
                expires_at: now + ACCESS_TOKEN_TTL_SECS,
            },
        );
    }

    no_store_json(
        StatusCode::OK,
        json!({
            "access_token": access_token,
            "token_type": "Bearer",
            "expires_in": ACCESS_TOKEN_TTL_SECS,
            "id_token": id_token,
            "scope": "openid profile email"
        }),
    )
}

async fn userinfo(State(state): State<Arc<DevOidcState>>, headers: HeaderMap) -> Response {
    let Some(token) = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            let (scheme, token) = value.split_once(' ')?;
            (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
        })
    else {
        return oauth_error(
            StatusCode::UNAUTHORIZED,
            "invalid_token",
            "missing bearer token",
        );
    };
    let now = now_secs();
    let user = {
        let store = state.store.read().await;
        store
            .access_tokens
            .get(token)
            .filter(|record| record.expires_at > now)
            .map(|record| record.user.clone())
    };
    match user {
        Some(user) => no_store_json(StatusCode::OK, serde_json::to_value(user).unwrap()),
        None => oauth_error(
            StatusCode::UNAUTHORIZED,
            "invalid_token",
            "invalid or expired access token",
        ),
    }
}

#[derive(Deserialize)]
struct LogoutParams {
    post_logout_redirect_uri: Option<String>,
    state: Option<String>,
}

async fn logout(
    State(state): State<Arc<DevOidcState>>,
    Query(params): Query<LogoutParams>,
) -> Response {
    if let Some(target) = params
        .post_logout_redirect_uri
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        if let Ok(mut target_url) = Url::parse(target) {
            let origin_allowed = state.cfg.redirect_uris.iter().any(|allowed| {
                Url::parse(allowed)
                    .ok()
                    .is_some_and(|u| u.origin() == target_url.origin())
            });
            if origin_allowed {
                if let Some(st) = params.state.as_deref().filter(|s| !s.is_empty()) {
                    target_url.query_pairs_mut().append_pair("state", st);
                }
                return Redirect::to(target_url.as_str()).into_response();
            }
        }
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "post_logout_redirect_uri origin is not allowed",
        );
    }
    (
        StatusCode::OK,
        [(header::CACHE_CONTROL, "no-store")],
        Html("<!doctype html><html><body><h1>Signed out</h1></body></html>"),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use jsonwebtoken::{decode, decode_header, DecodingKey, Validation};

    use super::*;

    fn test_config() -> DevOidcConfig {
        DevOidcConfig {
            issuer: String::new(),
            client_id: "woom".to_string(),
            client_secret: "secret-value".to_string(),
            redirect_uris: vec!["http://127.0.0.1:4000/auth/callback".to_string()],
            users: DevUser::presets(),
        }
    }

    fn pkce_pair() -> (String, String) {
        let verifier = "test-pkce-verifier-0123456789abcdef0123456789";
        let challenge = URL_SAFE_NO_PAD.encode(digest(&SHA256, verifier.as_bytes()).as_ref());
        (verifier.to_string(), challenge)
    }

    async fn issue_code(client: &reqwest::Client, issuer: &str, challenge: &str) -> String {
        let resp = client
            .post(format!("{issuer}/authorize"))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(
                form_urlencoded::Serializer::new(String::new())
                    .append_pair("response_type", "code")
                    .append_pair("client_id", "woom")
                    .append_pair("redirect_uri", "http://127.0.0.1:4000/auth/callback")
                    .append_pair("scope", "openid profile email")
                    .append_pair("state", "st-1")
                    .append_pair("nonce", "nc-1")
                    .append_pair("code_challenge", challenge)
                    .append_pair("code_challenge_method", "S256")
                    .append_pair("selected_sub", "alice")
                    .finish(),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::SEE_OTHER);
        let location = resp
            .headers()
            .get(header::LOCATION)
            .unwrap()
            .to_str()
            .unwrap();
        let url = Url::parse(location).unwrap();
        assert_eq!(
            url.query_pairs().find(|(k, _)| k == "state").unwrap().1,
            "st-1"
        );
        url.query_pairs()
            .find(|(k, _)| k == "code")
            .unwrap()
            .1
            .into_owned()
    }

    #[tokio::test]
    async fn discovery_jwks_exchange_and_security_checks() {
        let server = DevOidcServer::spawn(test_config()).await;
        let client = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let issuer = server.issuer();

        let meta: serde_json::Value = client
            .get(format!("{issuer}/.well-known/openid-configuration"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(meta["issuer"], issuer);

        let jwks: JwkSet = client
            .get(meta["jwks_uri"].as_str().unwrap())
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(jwks.keys.len(), 1);

        let (verifier, challenge) = pkce_pair();
        let code = issue_code(&client, issuer, &challenge).await;

        let token_resp = client
            .post(meta["token_endpoint"].as_str().unwrap())
            .basic_auth("woom", Some("secret-value"))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(
                form_urlencoded::Serializer::new(String::new())
                    .append_pair("grant_type", "authorization_code")
                    .append_pair("code", &code)
                    .append_pair("redirect_uri", "http://127.0.0.1:4000/auth/callback")
                    .append_pair("code_verifier", &verifier)
                    .finish(),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(token_resp.status(), StatusCode::OK);
        let tokens: serde_json::Value = token_resp.json().await.unwrap();
        let id_token = tokens["id_token"].as_str().unwrap();
        let access_token = tokens["access_token"].as_str().unwrap();

        let header = decode_header(id_token).unwrap();
        let jwk = jwks.find(header.kid.as_deref().unwrap()).unwrap();
        let mut validation = Validation::new(Algorithm::ES256);
        validation.set_audience(&["woom"]);
        validation.set_issuer(&[issuer]);
        let decoded = decode::<serde_json::Value>(
            id_token,
            &DecodingKey::from_jwk(jwk).unwrap(),
            &validation,
        )
        .unwrap();
        assert_eq!(decoded.claims["sub"], "alice");
        assert_eq!(decoded.claims["nonce"], "nc-1");

        let userinfo: DevUser = client
            .get(meta["userinfo_endpoint"].as_str().unwrap())
            .bearer_auth(access_token)
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(userinfo.email, "alice@example.test");

        // Replaying the same authorization code must fail.
        let replay = client
            .post(meta["token_endpoint"].as_str().unwrap())
            .basic_auth("woom", Some("secret-value"))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(
                form_urlencoded::Serializer::new(String::new())
                    .append_pair("grant_type", "authorization_code")
                    .append_pair("code", &code)
                    .append_pair("redirect_uri", "http://127.0.0.1:4000/auth/callback")
                    .append_pair("code_verifier", &verifier)
                    .finish(),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(replay.status(), StatusCode::BAD_REQUEST);

        // Wrong PKCE verifier must fail.
        let bad_pkce_code = issue_code(&client, issuer, &challenge).await;
        let bad_pkce = client
            .post(meta["token_endpoint"].as_str().unwrap())
            .basic_auth("woom", Some("secret-value"))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(
                form_urlencoded::Serializer::new(String::new())
                    .append_pair("grant_type", "authorization_code")
                    .append_pair("code", &bad_pkce_code)
                    .append_pair("redirect_uri", "http://127.0.0.1:4000/auth/callback")
                    .append_pair("code_verifier", "wrong-verifier")
                    .finish(),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(bad_pkce.status(), StatusCode::BAD_REQUEST);

        // Wrong client secret must fail.
        let bad_secret_code = issue_code(&client, issuer, &challenge).await;
        let bad_secret = client
            .post(meta["token_endpoint"].as_str().unwrap())
            .basic_auth("woom", Some("wrong-secret"))
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(
                form_urlencoded::Serializer::new(String::new())
                    .append_pair("grant_type", "authorization_code")
                    .append_pair("code", &bad_secret_code)
                    .append_pair("redirect_uri", "http://127.0.0.1:4000/auth/callback")
                    .append_pair("code_verifier", &verifier)
                    .finish(),
            )
            .send()
            .await
            .unwrap();
        assert_eq!(bad_secret.status(), StatusCode::UNAUTHORIZED);
    }
}
