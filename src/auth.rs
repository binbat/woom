use std::fmt::Write as _;
use std::time::{Duration, Instant};

use aws_lc_rs::constant_time::verify_slices_are_equal;
use aws_lc_rs::digest::{digest, Context, SHA256};
use aws_lc_rs::rand::{SecureRandom, SystemRandom};
use axum::extract::{Query, State};
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use jsonwebtoken::jwk::{Jwk, JwkSet, PublicKeyUse};
use jsonwebtoken::{
    decode, decode_header, encode, Algorithm, DecodingKey, EncodingKey, Header, Validation,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::Mutex;
use url::{form_urlencoded, Url};

use crate::api::{self, AppState};
use crate::config::{is_allowed_oidc_url, OidcConfig};
use crate::store::now_secs;

pub(crate) const OIDC_ACCESS_TTL_SECS: usize = 900;
const LOGIN_TTL_SECS: i64 = 300;
const SESSION_TTL_SECS: i64 = 12 * 3600;
const METADATA_CACHE_TTL: Duration = Duration::from_secs(900);
const JWKS_MIN_REFRESH_INTERVAL: Duration = Duration::from_secs(10);
const LOGIN_COOKIE_NAME: &str = "woom_login";
const SESSION_COOKIE_NAME: &str = "woom_session";
const LOGIN_PURPOSE: &str = "oidc_login";
const SESSION_PURPOSE: &str = "oidc_session";
const MAX_RETURN_TO_LEN: usize = 512;

#[derive(Clone, Debug, Deserialize)]
struct DiscoveryMetadata {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
    jwks_uri: String,
    #[serde(default)]
    userinfo_endpoint: Option<String>,
    #[serde(default)]
    token_endpoint_auth_methods_supported: Vec<String>,
}

struct CachedDiscovery {
    metadata: DiscoveryMetadata,
    fetched_at: Instant,
}

struct CachedJwks {
    jwks: JwkSet,
    fetched_at: Instant,
}

pub(crate) struct OidcClient {
    cfg: OidcConfig,
    http: reqwest::Client,
    discovery: Mutex<Option<CachedDiscovery>>,
    jwks: Mutex<Option<CachedJwks>>,
}

#[derive(Debug)]
pub(crate) enum OidcError {
    Discovery(String),
    TokenExchange(String),
    InvalidIdToken(String),
}

impl std::fmt::Display for OidcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Discovery(msg) => write!(f, "OIDC discovery failed: {msg}"),
            Self::TokenExchange(msg) => write!(f, "OIDC token exchange failed: {msg}"),
            Self::InvalidIdToken(msg) => write!(f, "OIDC id_token invalid: {msg}"),
        }
    }
}

#[derive(Serialize, Deserialize)]
struct LoginCookieClaims {
    purpose: String,
    state: String,
    nonce: String,
    verifier: String,
    return_to: String,
    exp: usize,
    iat: usize,
    nbf: usize,
}

#[derive(Serialize, Deserialize)]
struct SessionCookieClaims {
    purpose: String,
    uid: String,
    name: String,
    exp: usize,
    iat: usize,
    nbf: usize,
}

#[derive(Deserialize)]
struct TokenEndpointResponse {
    id_token: Option<String>,
    access_token: Option<String>,
}

#[derive(Deserialize)]
struct UserInfoResponse {
    sub: Option<String>,
    name: Option<String>,
    preferred_username: Option<String>,
    email: Option<String>,
}

pub(crate) struct VerifiedIdentity {
    pub(crate) uid: String,
    pub(crate) name: String,
}

impl OidcClient {
    pub(crate) fn new(cfg: OidcConfig) -> Self {
        let http = reqwest::Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(10))
            .build()
            .expect("failed to build OIDC HTTP client");
        Self {
            cfg,
            http,
            discovery: Mutex::new(None),
            jwks: Mutex::new(None),
        }
    }

    pub(crate) fn redirect_uri(&self) -> String {
        format!("{}/auth/callback", self.cfg.public_url)
    }

    pub(crate) fn secure_cookies(&self) -> bool {
        self.cfg.public_url.starts_with("https://")
    }

    #[cfg(test)]
    pub(crate) async fn expire_jwks_refresh_cooldown(&self) {
        if let Some(cached) = self.jwks.lock().await.as_mut() {
            cached.fetched_at = Instant::now() - JWKS_MIN_REFRESH_INTERVAL - Duration::from_secs(1);
        }
    }

    async fn discovery(&self) -> Result<DiscoveryMetadata, OidcError> {
        let mut guard = self.discovery.lock().await;
        if let Some(cached) = guard.as_ref() {
            if cached.fetched_at.elapsed() < METADATA_CACHE_TTL {
                return Ok(cached.metadata.clone());
            }
        }
        let url = format!(
            "{}/.well-known/openid-configuration",
            self.cfg.issuer.trim_end_matches('/')
        );
        let response = self
            .http
            .get(&url)
            .send()
            .await
            .map_err(|err| OidcError::Discovery(err.to_string()))?;
        if !response.status().is_success() {
            return Err(OidcError::Discovery(format!(
                "HTTP {}",
                response.status().as_u16()
            )));
        }
        let metadata: DiscoveryMetadata = response
            .json()
            .await
            .map_err(|err| OidcError::Discovery(err.to_string()))?;
        if metadata.issuer.trim_end_matches('/') != self.cfg.issuer.trim_end_matches('/') {
            return Err(OidcError::Discovery("issuer mismatch".to_string()));
        }
        for endpoint in [
            Some(metadata.authorization_endpoint.as_str()),
            Some(metadata.token_endpoint.as_str()),
            Some(metadata.jwks_uri.as_str()),
            metadata.userinfo_endpoint.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            if !is_allowed_oidc_url(endpoint, true) {
                return Err(OidcError::Discovery(
                    "endpoint URL rejected by scheme policy".to_string(),
                ));
            }
        }
        *guard = Some(CachedDiscovery {
            metadata: metadata.clone(),
            fetched_at: Instant::now(),
        });
        Ok(metadata)
    }

    async fn fetch_jwks(&self, jwks_uri: &str) -> Result<JwkSet, OidcError> {
        let response = self
            .http
            .get(jwks_uri)
            .send()
            .await
            .map_err(|err| OidcError::Discovery(format!("JWKS fetch: {err}")))?;
        if !response.status().is_success() {
            return Err(OidcError::Discovery(format!(
                "JWKS HTTP {}",
                response.status().as_u16()
            )));
        }
        response
            .json::<JwkSet>()
            .await
            .map_err(|err| OidcError::Discovery(format!("JWKS parse: {err}")))
    }

    async fn find_jwk(
        &self,
        jwks_uri: &str,
        kid: Option<&str>,
        alg: Algorithm,
    ) -> Result<Jwk, OidcError> {
        let select = |set: &JwkSet| -> Option<Jwk> {
            let compatible = |jwk: &Jwk| -> bool {
                let use_ok = jwk
                    .common
                    .public_key_use
                    .as_ref()
                    .is_none_or(|u| *u == PublicKeyUse::Signature);
                let alg_ok = jwk
                    .common
                    .key_algorithm
                    .is_none_or(|kalg| Algorithm::try_from(kalg).ok() == Some(alg));
                use_ok && alg_ok
            };
            if let Some(kid) = kid {
                set.find(kid).filter(|jwk| compatible(jwk)).cloned()
            } else {
                let mut matches = set.keys.iter().filter(|jwk| compatible(jwk));
                let first = matches.next()?;
                if matches.next().is_some() {
                    return None;
                }
                Some(first.clone())
            }
        };

        let mut guard = self.jwks.lock().await;
        if let Some(cached) = guard.as_ref() {
            if cached.fetched_at.elapsed() < METADATA_CACHE_TTL {
                if let Some(jwk) = select(&cached.jwks) {
                    return Ok(jwk);
                }
            }
        }
        let can_refresh = guard
            .as_ref()
            .is_none_or(|cached| cached.fetched_at.elapsed() >= JWKS_MIN_REFRESH_INTERVAL);
        if can_refresh {
            let jwks = self.fetch_jwks(jwks_uri).await?;
            let found = select(&jwks);
            *guard = Some(CachedJwks {
                jwks,
                fetched_at: Instant::now(),
            });
            if let Some(jwk) = found {
                return Ok(jwk);
            }
        }
        Err(OidcError::InvalidIdToken(
            "no matching signing key in JWKS".to_string(),
        ))
    }

    async fn exchange_code(
        &self,
        meta: &DiscoveryMetadata,
        code: &str,
        verifier: &str,
    ) -> Result<TokenEndpointResponse, OidcError> {
        let redirect_uri = self.redirect_uri();
        let use_post_auth = !meta.token_endpoint_auth_methods_supported.is_empty()
            && !meta
                .token_endpoint_auth_methods_supported
                .iter()
                .any(|m| m == "client_secret_basic")
            && meta
                .token_endpoint_auth_methods_supported
                .iter()
                .any(|m| m == "client_secret_post");

        let mut req = self
            .http
            .post(&meta.token_endpoint)
            .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded");
        let body = {
            let mut form = form_urlencoded::Serializer::new(String::new());
            form.append_pair("grant_type", "authorization_code")
                .append_pair("code", code)
                .append_pair("redirect_uri", &redirect_uri)
                .append_pair("code_verifier", verifier);
            if use_post_auth {
                form.append_pair("client_id", &self.cfg.client_id)
                    .append_pair("client_secret", &self.cfg.client_secret);
            } else {
                let enc = |value: &str| {
                    form_urlencoded::byte_serialize(value.as_bytes()).collect::<String>()
                };
                req = req.basic_auth(enc(&self.cfg.client_id), Some(enc(&self.cfg.client_secret)));
            }
            form.finish()
        };

        let response = req
            .body(body)
            .send()
            .await
            .map_err(|err| OidcError::TokenExchange(err.to_string()))?;
        if !response.status().is_success() {
            return Err(OidcError::TokenExchange(format!(
                "HTTP {}",
                response.status().as_u16()
            )));
        }
        response
            .json::<TokenEndpointResponse>()
            .await
            .map_err(|err| OidcError::TokenExchange(err.to_string()))
    }

    async fn verify_id_token(
        &self,
        meta: &DiscoveryMetadata,
        id_token: &str,
        expected_nonce: &str,
    ) -> Result<(String, String), OidcError> {
        let header =
            decode_header(id_token).map_err(|err| OidcError::InvalidIdToken(err.to_string()))?;
        if !is_allowed_asymmetric_alg(header.alg) {
            return Err(OidcError::InvalidIdToken(
                "unsupported signing algorithm".to_string(),
            ));
        }
        let jwk = self
            .find_jwk(&meta.jwks_uri, header.kid.as_deref(), header.alg)
            .await?;
        let decoding_key = DecodingKey::from_jwk(&jwk)
            .map_err(|err| OidcError::InvalidIdToken(format!("invalid JWK: {err}")))?;
        let mut validation = Validation::new(header.alg);
        validation.leeway = 60;
        validation.set_issuer(&[&meta.issuer]);
        validation.set_audience(&[&self.cfg.client_id]);
        validation.set_required_spec_claims(&["exp", "iss", "aud", "sub"]);

        let claims = decode::<Value>(id_token, &decoding_key, &validation)
            .map_err(|err| OidcError::InvalidIdToken(err.to_string()))?
            .claims;

        if claims.get("iat").and_then(Value::as_u64).is_none() {
            return Err(OidcError::InvalidIdToken("missing iat claim".to_string()));
        }
        let sub = claims
            .get("sub")
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
            .ok_or_else(|| OidcError::InvalidIdToken("missing sub claim".to_string()))?;
        let nonce = claims
            .get("nonce")
            .and_then(Value::as_str)
            .ok_or_else(|| OidcError::InvalidIdToken("missing nonce claim".to_string()))?;
        if verify_slices_are_equal(nonce.as_bytes(), expected_nonce.as_bytes()).is_err() {
            return Err(OidcError::InvalidIdToken("nonce mismatch".to_string()));
        }

        // OIDC Core 1.0 §3.1.3.7 items 4–5: multiple audiences require azp == client_id;
        // if azp is present for any audience shape, it must equal client_id.
        let aud_count = match claims.get("aud") {
            Some(Value::String(_)) => 1,
            Some(Value::Array(items)) => items.len(),
            _ => 0,
        };
        let azp = claims.get("azp").and_then(Value::as_str);
        if aud_count > 1 {
            if azp != Some(self.cfg.client_id.as_str()) {
                return Err(OidcError::InvalidIdToken(
                    "multi-audience id_token requires matching azp".to_string(),
                ));
            }
        } else if let Some(azp) = azp {
            if azp != self.cfg.client_id {
                return Err(OidcError::InvalidIdToken("azp mismatch".to_string()));
            }
        }

        let name = extract_display_name(
            claims.get("name").and_then(Value::as_str),
            claims.get("preferred_username").and_then(Value::as_str),
            claims.get("email").and_then(Value::as_str),
        );
        Ok((sub.to_string(), name))
    }

    async fn fetch_userinfo_name(
        &self,
        userinfo_endpoint: &str,
        access_token: &str,
        expected_sub: &str,
    ) -> Option<String> {
        let response = self
            .http
            .get(userinfo_endpoint)
            .bearer_auth(access_token)
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        let info = response.json::<UserInfoResponse>().await.ok()?;
        if info.sub.as_deref() != Some(expected_sub) {
            return None;
        }
        let name = extract_display_name(
            info.name.as_deref(),
            info.preferred_username.as_deref(),
            info.email.as_deref(),
        );
        (!name.is_empty()).then_some(name)
    }

    async fn build_login_redirect(
        &self,
        state: &str,
        nonce: &str,
        code_challenge: &str,
    ) -> Result<String, OidcError> {
        let meta = self.discovery().await?;
        let mut url = Url::parse(&meta.authorization_endpoint)
            .map_err(|err| OidcError::Discovery(err.to_string()))?;
        url.query_pairs_mut()
            .append_pair("response_type", "code")
            .append_pair("client_id", &self.cfg.client_id)
            .append_pair("redirect_uri", &self.redirect_uri())
            .append_pair("scope", "openid profile email")
            .append_pair("state", state)
            .append_pair("nonce", nonce)
            .append_pair("code_challenge", code_challenge)
            .append_pair("code_challenge_method", "S256");
        Ok(url.to_string())
    }

    pub(crate) async fn finish_callback(
        &self,
        code: &str,
        verifier: &str,
        expected_nonce: &str,
    ) -> Result<VerifiedIdentity, OidcError> {
        let meta = self.discovery().await?;
        let tokens = self.exchange_code(&meta, code, verifier).await?;
        let id_token = tokens
            .id_token
            .as_deref()
            .filter(|t| !t.is_empty())
            .ok_or_else(|| OidcError::InvalidIdToken("missing id_token".to_string()))?;
        let (sub, mut name) = self
            .verify_id_token(&meta, id_token, expected_nonce)
            .await?;
        if name.is_empty() {
            if let (Some(endpoint), Some(access_token)) = (
                meta.userinfo_endpoint.as_deref(),
                tokens.access_token.as_deref(),
            ) {
                if let Some(fetched) = self.fetch_userinfo_name(endpoint, access_token, &sub).await
                {
                    name = fetched;
                }
            }
        }
        let uid = derive_oidc_user_id(&meta.issuer, &sub);
        Ok(VerifiedIdentity { uid, name })
    }
}

fn is_allowed_asymmetric_alg(alg: Algorithm) -> bool {
    matches!(
        alg,
        Algorithm::RS256
            | Algorithm::RS384
            | Algorithm::RS512
            | Algorithm::PS256
            | Algorithm::PS384
            | Algorithm::PS512
            | Algorithm::ES256
            | Algorithm::ES384
            | Algorithm::EdDSA
    )
}

fn extract_display_name(
    name: Option<&str>,
    preferred_username: Option<&str>,
    email: Option<&str>,
) -> String {
    [name, preferred_username, email]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|value| !value.is_empty())
        .unwrap_or_default()
        .chars()
        .take(64)
        .collect()
}

pub(crate) fn derive_oidc_user_id(issuer: &str, sub: &str) -> String {
    let mut hasher = Context::new(&SHA256);
    hasher.update(issuer.trim_end_matches('/').as_bytes());
    hasher.update(&[0]);
    hasher.update(sub.as_bytes());
    let digest = hasher.finish();
    let mut out = String::with_capacity(5 + digest.as_ref().len() * 2);
    out.push_str("oidc:");
    for byte in digest.as_ref() {
        let _ = write!(&mut out, "{byte:02x}");
    }
    out
}

fn random_urlsafe_token() -> String {
    let mut bytes = [0u8; 32];
    SystemRandom::new()
        .fill(&mut bytes)
        .expect("failed to generate random bytes");
    URL_SAFE_NO_PAD.encode(bytes)
}

fn pkce_challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(digest(&SHA256, verifier.as_bytes()).as_ref())
}

pub(crate) fn sanitize_return_to(raw: Option<&str>) -> String {
    let Some(value) = raw else {
        return "/".to_string();
    };
    if value.is_empty()
        || value.len() > MAX_RETURN_TO_LEN
        || !value.starts_with('/')
        || value.starts_with("//")
        || value.contains('\\')
        || value.chars().any(char::is_control)
        || value == "/auth"
        || value.starts_with("/auth/")
        || value.starts_with("/auth?")
        || value.starts_with("/auth#")
    {
        return "/".to_string();
    }
    value.to_string()
}

fn sign_cookie<T: Serialize>(
    secret: &str,
    claims: &T,
) -> Result<String, jsonwebtoken::errors::Error> {
    let key = EncodingKey::from_secret(secret.as_bytes())?;
    encode(&Header::new(Algorithm::HS512), claims, &key)
}

fn decode_cookie<T: serde::de::DeserializeOwned>(
    secret: &str,
    token: &str,
) -> Result<T, jsonwebtoken::errors::Error> {
    let key = DecodingKey::from_secret(secret.as_bytes())?;
    let mut validation = Validation::new(Algorithm::HS512);
    validation.leeway = 0;
    Ok(decode::<T>(token, &key, &validation)?.claims)
}

fn cookie_value<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    for raw in headers.get_all(header::COOKIE) {
        let Ok(text) = raw.to_str() else {
            continue;
        };
        for pair in text.split(';') {
            let Some((key, value)) = pair.trim().split_once('=') else {
                continue;
            };
            if key == name && !value.is_empty() {
                return Some(value);
            }
        }
    }
    None
}

fn format_cookie(name: &str, value: &str, max_age_secs: i64, secure: bool) -> String {
    let mut cookie =
        format!("{name}={value}; HttpOnly; SameSite=Lax; Path=/auth; Max-Age={max_age_secs}");
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}

fn append_cookie(headers: &mut HeaderMap, cookie: &str) {
    if let Ok(val) = HeaderValue::from_str(cookie) {
        headers.append(header::SET_COOKIE, val);
    }
}

fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

pub(crate) fn routes() -> Router<AppState> {
    Router::new()
        .route("/auth/config", get(auth_config))
        .route("/auth/login", get(login))
        .route("/auth/callback", get(callback))
        .route("/auth/token", get(token))
        .route("/auth/logout", post(logout))
}

async fn auth_config(State(state): State<AppState>) -> Response {
    no_store(Json(json!({ "required": state.cfg.oidc.is_some() })).into_response())
}

#[derive(Deserialize)]
struct LoginQuery {
    return_to: Option<String>,
}

async fn login(State(state): State<AppState>, Query(query): Query<LoginQuery>) -> Response {
    let Some(oidc) = state.oidc.as_ref() else {
        return no_store(StatusCode::NOT_FOUND.into_response());
    };
    let return_to = sanitize_return_to(query.return_to.as_deref());
    let oauth_state = random_urlsafe_token();
    let nonce = random_urlsafe_token();
    let verifier = random_urlsafe_token();
    let challenge = pkce_challenge(&verifier);

    let redirect_url = match oidc
        .build_login_redirect(&oauth_state, &nonce, &challenge)
        .await
    {
        Ok(url) => url,
        Err(error) => {
            tracing::error!("OIDC login initialization failed: {error}");
            return no_store(
                (StatusCode::BAD_GATEWAY, "OIDC provider unavailable").into_response(),
            );
        }
    };

    let now = now_secs();
    let claims = LoginCookieClaims {
        purpose: LOGIN_PURPOSE.to_string(),
        state: oauth_state,
        nonce,
        verifier,
        return_to,
        exp: (now + LOGIN_TTL_SECS) as usize,
        iat: now as usize,
        nbf: now as usize,
    };
    let Ok(cookie_token) = sign_cookie(&state.cfg.secret, &claims) else {
        tracing::error!("failed to sign OIDC login cookie");
        return no_store((StatusCode::INTERNAL_SERVER_ERROR, "session error").into_response());
    };

    let mut response = Redirect::to(&redirect_url).into_response();
    append_cookie(
        response.headers_mut(),
        &format_cookie(
            LOGIN_COOKIE_NAME,
            &cookie_token,
            LOGIN_TTL_SECS,
            oidc.secure_cookies(),
        ),
    );
    no_store(response)
}

#[derive(Deserialize)]
struct CallbackQuery {
    code: Option<String>,
    state: Option<String>,
    error: Option<String>,
}

fn callback_fail(clear_login: &str, status: StatusCode, msg: &'static str) -> Response {
    let mut resp = (status, msg).into_response();
    append_cookie(resp.headers_mut(), clear_login);
    no_store(resp)
}

async fn callback(
    State(state): State<AppState>,
    Query(query): Query<CallbackQuery>,
    headers: HeaderMap,
) -> Response {
    let Some(oidc) = state.oidc.as_ref() else {
        return no_store(StatusCode::NOT_FOUND.into_response());
    };
    let clear_login = format_cookie(LOGIN_COOKIE_NAME, "", 0, oidc.secure_cookies());

    if query.error.as_deref().is_some_and(|e| !e.is_empty()) {
        return callback_fail(
            &clear_login,
            StatusCode::UNAUTHORIZED,
            "OIDC login cancelled or denied",
        );
    }
    let Some(login_cookie) = cookie_value(&headers, LOGIN_COOKIE_NAME) else {
        return callback_fail(
            &clear_login,
            StatusCode::UNAUTHORIZED,
            "missing login session",
        );
    };
    let Ok(login_claims) = decode_cookie::<LoginCookieClaims>(&state.cfg.secret, login_cookie)
    else {
        return callback_fail(
            &clear_login,
            StatusCode::UNAUTHORIZED,
            "invalid login session",
        );
    };
    if login_claims.purpose != LOGIN_PURPOSE {
        return callback_fail(
            &clear_login,
            StatusCode::UNAUTHORIZED,
            "invalid login session",
        );
    }
    let Some(returned_state) = query.state.as_deref().filter(|s| !s.is_empty()) else {
        return callback_fail(&clear_login, StatusCode::BAD_REQUEST, "missing OIDC state");
    };
    if verify_slices_are_equal(login_claims.state.as_bytes(), returned_state.as_bytes()).is_err() {
        return callback_fail(
            &clear_login,
            StatusCode::UNAUTHORIZED,
            "OIDC state mismatch",
        );
    }
    let Some(code) = query.code.as_deref().filter(|c| !c.is_empty()) else {
        return callback_fail(
            &clear_login,
            StatusCode::BAD_REQUEST,
            "missing authorization code",
        );
    };

    let identity = match oidc
        .finish_callback(code, &login_claims.verifier, &login_claims.nonce)
        .await
    {
        Ok(identity) => identity,
        Err(error) => {
            tracing::warn!("OIDC callback rejected: {error}");
            return callback_fail(
                &clear_login,
                StatusCode::UNAUTHORIZED,
                "OIDC authentication failed",
            );
        }
    };

    let now = now_secs();
    let session_claims = SessionCookieClaims {
        purpose: SESSION_PURPOSE.to_string(),
        uid: identity.uid,
        name: identity.name,
        exp: (now + SESSION_TTL_SECS) as usize,
        iat: now as usize,
        nbf: now as usize,
    };
    let Ok(session_token) = sign_cookie(&state.cfg.secret, &session_claims) else {
        tracing::error!("failed to sign OIDC session cookie");
        return callback_fail(
            &clear_login,
            StatusCode::INTERNAL_SERVER_ERROR,
            "session error",
        );
    };

    let return_to = sanitize_return_to(Some(&login_claims.return_to));
    let mut response = Redirect::to(&return_to).into_response();
    append_cookie(response.headers_mut(), &clear_login);
    append_cookie(
        response.headers_mut(),
        &format_cookie(
            SESSION_COOKIE_NAME,
            &session_token,
            SESSION_TTL_SECS,
            oidc.secure_cookies(),
        ),
    );
    no_store(response)
}

async fn token(State(state): State<AppState>, headers: HeaderMap) -> Response {
    if state.cfg.oidc.is_none() {
        return no_store(StatusCode::NOT_FOUND.into_response());
    }
    let Some(raw_cookie) = cookie_value(&headers, SESSION_COOKIE_NAME) else {
        return no_store((StatusCode::UNAUTHORIZED, "login required").into_response());
    };
    let Ok(session) = decode_cookie::<SessionCookieClaims>(&state.cfg.secret, raw_cookie) else {
        return no_store((StatusCode::UNAUTHORIZED, "invalid session").into_response());
    };
    if session.purpose != SESSION_PURPOSE || session.uid.is_empty() {
        return no_store((StatusCode::UNAUTHORIZED, "invalid session").into_response());
    }
    match api::encode_user_token(&state.cfg.secret, &session.uid, true, OIDC_ACCESS_TTL_SECS) {
        Ok(access_token) => no_store(
            Json(json!({
                "token": access_token,
                "userId": session.uid,
                "streamId": session.uid,
                "name": session.name,
                "expiresIn": OIDC_ACCESS_TTL_SECS,
            }))
            .into_response(),
        ),
        Err(error) => {
            tracing::error!("OIDC bearer JWT encoding failed: {error}");
            no_store((StatusCode::INTERNAL_SERVER_ERROR, "token error").into_response())
        }
    }
}

async fn logout(State(state): State<AppState>) -> Response {
    let Some(oidc) = state.oidc.as_ref() else {
        return no_store(StatusCode::NOT_FOUND.into_response());
    };
    let mut response = StatusCode::NO_CONTENT.into_response();
    append_cookie(
        response.headers_mut(),
        &format_cookie(SESSION_COOKIE_NAME, "", 0, oidc.secure_cookies()),
    );
    append_cookie(
        response.headers_mut(),
        &format_cookie(LOGIN_COOKIE_NAME, "", 0, oidc.secure_cookies()),
    );
    no_store(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn return_to_blocks_open_redirects_and_auth_loops() {
        assert_eq!(sanitize_return_to(None), "/");
        assert_eq!(sanitize_return_to(Some("/123-456-789")), "/123-456-789");
        assert_eq!(
            sanitize_return_to(Some("/123-456-789/records?tab=1")),
            "/123-456-789/records?tab=1"
        );
        for bad in [
            "",
            "https://evil.example",
            "//evil.example",
            "/\\evil.example",
            "/auth",
            "/auth/login",
            "/auth?x=1",
            "123-456-789",
            "/ok\r\nSet-Cookie: bad=1",
        ] {
            assert_eq!(sanitize_return_to(Some(bad)), "/", "input={bad:?}");
        }
        let too_long = format!("/{}", "a".repeat(MAX_RETURN_TO_LEN));
        assert_eq!(sanitize_return_to(Some(&too_long)), "/");
    }

    #[test]
    fn oidc_user_id_is_stable_domain_separated_and_usage_safe() {
        let a = derive_oidc_user_id("https://idp.example/", "alice");
        let b = derive_oidc_user_id("https://idp.example", "alice");
        let c = derive_oidc_user_id("https://other.example", "alice");
        let d = derive_oidc_user_id("https://idp.example", "bob");
        assert_eq!(a, b);
        assert_ne!(a, c);
        assert_ne!(a, d);
        assert!(a.starts_with("oidc:"));
        assert_eq!(a.len(), 69);
        assert!(a
            .bytes()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == b':'));
    }
}
