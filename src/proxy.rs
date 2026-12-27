use axum::{
    body::{Body, Bytes},
    extract::{Extension, OriginalUri, State},
    http::{header, HeaderMap, HeaderName, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
};
use futures_util::{stream, StreamExt};

use crate::{
    api::{AppState, UserId},
    store::MediaGrant,
};

pub(crate) use crate::model::MediaSession;

fn is_stream_endpoint(path: &str) -> bool {
    let mut segments = path.split('/').filter(|segment| !segment.is_empty());
    matches!(
        (segments.next(), segments.next(), segments.next()),
        (Some("whip" | "whep"), Some(_), None)
    )
}

fn client_query_param(uri: &axum::http::Uri) -> Option<String> {
    let raw = uri.path_and_query().map(|v| v.as_str())?;
    uri.query()?;
    let url = reqwest::Url::parse(&format!("http://woom.local{raw}")).ok()?;
    url.query_pairs()
        .filter(|(key, value)| key == "client" && !value.is_empty())
        .map(|(_, value)| value.into_owned())
        .last()
}

fn upstream_resource_and_client(uri: &axum::http::Uri) -> (String, Option<String>) {
    if is_stream_endpoint(uri.path()) {
        // Initial WHIP/WHEP handshakes never forward client query parameters
        // upstream; only `client` is read locally for ownership checks.
        (uri.path().to_string(), client_query_param(uri))
    } else {
        let raw = uri.path_and_query().map(|v| v.as_str()).unwrap_or("/");
        (raw.to_string(), None)
    }
}

#[derive(Debug)]
struct RewrittenLocation {
    value: HeaderValue,
    session_path: Option<String>,
    session_resource: Option<String>,
}

fn connection_headers(headers: &HeaderMap) -> Vec<HeaderName> {
    headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|name| HeaderName::from_bytes(name.trim().as_bytes()).ok())
        .collect()
}

fn stripped(name: &HeaderName, connection: &[HeaderName], request: bool) -> bool {
    matches!(
        *name,
        header::CONNECTION
            | header::HOST
            | header::CONTENT_LENGTH
            | header::TRANSFER_ENCODING
            | header::UPGRADE
            | header::PROXY_AUTHENTICATE
            | header::PROXY_AUTHORIZATION
            | header::TE
            | header::TRAILER
    ) || (request
        && name
            .as_str()
            .eq_ignore_ascii_case(woom_usage::CONTEXT_HEADER))
        || name.as_str().eq_ignore_ascii_case("keep-alive")
        || name.as_str().eq_ignore_ascii_case("proxy-connection")
        || (request && name == header::AUTHORIZATION)
        || connection.contains(name)
}

/// Link headers advertising ICE servers, as emitted by live777/liveman.
fn is_ice_server_link(value: &HeaderValue) -> bool {
    let Ok(text) = value.to_str() else {
        return false;
    };
    let lower = text.to_ascii_lowercase();
    lower.contains("rel=\"ice-server\"") || lower.contains("rel=ice-server")
}

fn is_turn_ice_server_link(value: &HeaderValue) -> bool {
    if !is_ice_server_link(value) {
        return false;
    }
    let Ok(text) = value.to_str() else {
        return false;
    };
    let target = text.trim_start().to_ascii_lowercase();
    target.starts_with("<turn:") || target.starts_with("<turns:")
}

fn canonical_media_path(path: &str) -> Option<&str> {
    ["/whip/", "/whep/", "/session/"]
        .into_iter()
        .filter_map(|marker| path.rfind(marker))
        .max()
        .map(|index| &path[index..])
}

fn rewritten_location(
    value: &HeaderValue,
    upstream_url: &reqwest::Url,
) -> Option<RewrittenLocation> {
    let location = value.to_str().ok()?;
    let url = upstream_url.join(location).ok()?;
    let path = canonical_media_path(url.path())?;
    let mut resource = path.to_string();
    if let Some(query) = url.query() {
        resource.push('?');
        resource.push_str(query);
    }
    let session_path = path.starts_with("/session/").then(|| path.to_string());
    let session_resource = session_path.as_ref().map(|_| resource.clone());
    if let Some(fragment) = url.fragment() {
        resource.push('#');
        resource.push_str(fragment);
    }
    Some(RewrittenLocation {
        value: HeaderValue::from_str(&resource).ok()?,
        session_path,
        session_resource,
    })
}

async fn authorize(
    state: &AppState,
    kind: &str,
    user_id: &str,
    stream_id: &str,
) -> Option<MediaGrant> {
    match kind {
        "whip" => state.store.whip_authorization(user_id, stream_id).await,
        "whep" => match crate::cable::events_room_id(stream_id) {
            Some(_) => {
                state
                    .store
                    .whep_events_authorization(user_id, stream_id)
                    .await
            }
            None => state.store.whep_authorization(user_id, stream_id).await,
        },
        _ => None,
    }
}

fn same_grant(session: &MediaSession, grant: &MediaGrant) -> bool {
    session.room_id == grant.room_id && session.meeting_no == grant.meeting_no
}

/// Live777 reaps publisher-less streams, so a `{room}-events` cable stream
/// can be gone when a subscriber arrives in the gap before the next inject
/// recreates it. Ensure it exists before forwarding the subscribe POST
/// upstream; a failed ensure is logged and does not block the forward —
/// Live777's 404 is then the retryable signal.
async fn ensure_events_stream(state: &AppState, room_id: &str, stream_id: &str) {
    let url = format!(
        "{}/api/streams/{stream_id}",
        state.cfg.live777_url.trim_end_matches('/')
    );
    match state
        .cluster
        .send_room_pinned(room_id, &url, |target_url| {
            let mut request = state.http.post(target_url);
            if !state.cfg.live777_token.is_empty() {
                request = request.bearer_auth(&state.cfg.live777_token);
            }
            request
        })
        .await
    {
        Ok(response)
            if response.status().is_success() || response.status() == StatusCode::CONFLICT => {}
        Ok(response) => tracing::warn!(
            "Live777 events stream ensure for {stream_id} returned {}",
            response.status()
        ),
        Err(error) => {
            tracing::warn!("Live777 events stream ensure for {stream_id} failed: {error}")
        }
    }
}

async fn register_media_session(
    state: &AppState,
    path: String,
    session: MediaSession,
) -> Result<Vec<MediaSession>, Box<MediaSession>> {
    let _guard = state.write_gate.lock().await;
    let grant = authorize(state, &session.kind, &session.user_id, &session.stream_id).await;
    if grant
        .as_ref()
        .is_none_or(|grant| !same_grant(&session, grant))
    {
        return Err(Box::new(session));
    }
    if !session.owner_stream_id.is_empty()
        && !state
            .store
            .owns_stream(
                &session.room_id,
                &session.meeting_no,
                &session.user_id,
                &session.owner_stream_id,
            )
            .await
    {
        return Err(Box::new(session));
    }

    if state.store.is_shared() {
        return state
            .store
            .register_media_session(path, session.clone())
            .await
            .map_err(|_| Box::new(session));
    }
    let mut replaced = Vec::new();
    let mut sessions = state.media_sessions.lock().await;
    sessions.retain(|existing_path, existing| {
        let replace = *existing_path != path
            && existing.room_id == session.room_id
            && existing.user_id == session.user_id
            && existing.stream_id == session.stream_id
            && existing.owner_stream_id == session.owner_stream_id
            && existing.kind == session.kind;
        if replace {
            replaced.push(existing.clone());
        }
        !replace
    });
    let resource = session.resource.clone();
    sessions.insert(path, session);
    drop(sessions);
    state
        .pending_media_revocations
        .lock()
        .await
        .remove(&resource);
    Ok(replaced)
}

pub(crate) async fn take_media_sessions(
    state: &AppState,
    room_id: &str,
    user_id: Option<&str>,
    owner_stream_id: Option<&str>,
) -> Vec<MediaSession> {
    if state.store.is_shared() {
        return state
            .store
            .take_media_sessions(room_id, user_id, owner_stream_id)
            .await
            .unwrap_or_default();
    }
    let mut removed = Vec::new();
    state.media_sessions.lock().await.retain(|_, session| {
        let matches = session.room_id == room_id
            && user_id.is_none_or(|user_id| session.user_id == user_id)
            && owner_stream_id.is_none_or(|sid| session.owner_stream_id == sid);
        if matches {
            removed.push(session.clone());
        }
        !matches
    });
    removed
}

pub(crate) async fn take_invalid_media_sessions(state: &AppState) -> Vec<MediaSession> {
    let _guard = state.write_gate.lock().await;
    let existing = if state.store.is_shared() {
        state.store.media_session_entries().await
    } else {
        state
            .media_sessions
            .lock()
            .await
            .iter()
            .map(|(path, session)| (path.clone(), session.clone()))
            .collect::<Vec<_>>()
    };
    let mut removed = Vec::new();
    for (path, session) in existing {
        let grant = authorize(state, &session.kind, &session.user_id, &session.stream_id).await;
        let valid_grant = grant
            .as_ref()
            .is_some_and(|grant| same_grant(&session, grant));
        let valid_owner = if valid_grant && !session.owner_stream_id.is_empty() {
            state
                .store
                .owns_stream(
                    &session.room_id,
                    &session.meeting_no,
                    &session.user_id,
                    &session.owner_stream_id,
                )
                .await
        } else {
            valid_grant
        };
        if valid_grant && valid_owner {
            continue;
        }
        tracing::debug!(
            ?session,
            ?grant,
            valid_owner,
            "revoking invalid media session"
        );
        if state.store.is_shared() {
            state.store.remove_media_session(&path, &session).await;
            removed.push(session);
        } else {
            let mut sessions = state.media_sessions.lock().await;
            if sessions.get(&path) == Some(&session) {
                sessions.remove(&path);
                removed.push(session);
            }
        }
    }
    removed
}

pub(crate) async fn revoke_media_sessions(state: &AppState, sessions: Vec<MediaSession>) {
    stream::iter(sessions)
        .for_each_concurrent(16, |session| async move {
            if state.store.is_shared() {
                state.store.queue_media_revocation(session.clone()).await;
            } else {
                state
                    .pending_media_revocations
                    .lock()
                    .await
                    .insert(session.resource.clone(), session.clone());
            }
            let url = format!(
                "{}{}",
                state.cfg.live777_url.trim_end_matches('/'),
                session.resource
            );
            let mut request = state
                .http
                .delete(url)
                .timeout(std::time::Duration::from_secs(5));
            if !state.cfg.live777_token.is_empty() {
                request = request.bearer_auth(&state.cfg.live777_token);
            }
            let removed = match request.send().await {
                Ok(response) if response.status().is_success() || response.status() == 404 => true,
                Ok(response) => {
                    tracing::warn!(
                        "Live777 media revocation for {} returned {}",
                        session.resource,
                        response.status()
                    );
                    false
                }
                Err(error) => {
                    tracing::warn!(
                        "Live777 media revocation for {} failed: {error}",
                        session.resource
                    );
                    false
                }
            };
            if removed {
                if state.store.is_shared() {
                    state.store.complete_media_revocation(&session).await;
                } else {
                    let mut pending = state.pending_media_revocations.lock().await;
                    if pending.get(&session.resource) == Some(&session) {
                        pending.remove(&session.resource);
                    }
                }
            }
        })
        .await;
}

pub(crate) async fn retry_pending_media_revocations(state: &AppState) {
    let pending: Vec<MediaSession> = if state.store.is_shared() {
        state.store.pending_media_revocations().await
    } else {
        state
            .pending_media_revocations
            .lock()
            .await
            .values()
            .cloned()
            .collect()
    };
    if !pending.is_empty() {
        revoke_media_sessions(state, pending).await;
    }
}

/// Retry failed upstream DELETEs in the background so repeated upstream errors
/// do not stall presence and room sweeps.
pub fn spawn_revocation_retry(state: AppState) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
        interval.tick().await;
        loop {
            interval.tick().await;
            if state.is_draining() {
                break;
            }
            retry_pending_media_revocations(&state).await;
        }
    })
}

fn build_forward_request(
    state: &AppState,
    method: &Method,
    url: &str,
    headers: &HeaderMap,
    connection: &[HeaderName],
    body: Bytes,
) -> reqwest::RequestBuilder {
    let mut request = state.http.request(method.clone(), url).body(body);
    for (name, value) in headers {
        if !stripped(name, connection, true) {
            request = request.header(name, value);
        }
    }
    if !state.cfg.live777_token.is_empty() {
        request = request.bearer_auth(&state.cfg.live777_token);
    }
    request
}

pub async fn forward(
    State(state): State<AppState>,
    Extension(user): Extension<UserId>,
    method: Method,
    OriginalUri(uri): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    let (upstream_resource, client_stream_id) = upstream_resource_and_client(&uri);
    let mut segments = uri.path().split('/').filter(|segment| !segment.is_empty());
    let Some(route_kind) = segments.next() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let (kind, stream_id, existing_session) = if route_kind == "session" {
        let session = if state.store.is_shared() {
            state.store.media_session(uri.path()).await
        } else {
            state.media_sessions.lock().await.get(uri.path()).cloned()
        };
        let Some(session) = session else {
            return (StatusCode::FORBIDDEN, "media session is not authorized").into_response();
        };
        if session.user_id != user.0 {
            return (
                StatusCode::FORBIDDEN,
                "media session belongs to another user",
            )
                .into_response();
        }
        (
            session.kind.clone(),
            session.stream_id.clone(),
            Some(session),
        )
    } else {
        let Some(stream_id) = segments.next() else {
            return StatusCode::NOT_FOUND.into_response();
        };
        (route_kind.to_string(), stream_id.to_string(), None)
    };
    if kind != "whip" && kind != "whep" {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(grant) = authorize(&state, &kind, &user.0, &stream_id).await else {
        return (StatusCode::FORBIDDEN, "media stream is not authorized").into_response();
    };
    if existing_session
        .as_ref()
        .is_some_and(|session| !same_grant(session, &grant))
    {
        return (StatusCode::FORBIDDEN, "media stream is not authorized").into_response();
    }
    let owner_stream_id = if let Some(session) = existing_session.as_ref() {
        if !session.owner_stream_id.is_empty()
            && !state
                .store
                .owns_stream(
                    &grant.room_id,
                    &grant.meeting_no,
                    &user.0,
                    &session.owner_stream_id,
                )
                .await
        {
            return (StatusCode::FORBIDDEN, "media stream is not authorized").into_response();
        }
        session.owner_stream_id.clone()
    } else if kind == "whip" {
        stream_id.clone()
    } else if let Some(client) = client_stream_id {
        if !state
            .store
            .owns_stream(&grant.room_id, &grant.meeting_no, &user.0, &client)
            .await
        {
            return (StatusCode::FORBIDDEN, "media stream is not authorized").into_response();
        }
        client
    } else {
        String::new()
    };
    let is_delete = method == Method::DELETE;
    let is_initial = method == Method::POST && existing_session.is_none();
    // Only events streams need this; user media streams auto-create on WHIP.
    if is_initial && kind == "whep" {
        if let Some(room_id) = crate::cable::events_room_id(&stream_id) {
            ensure_events_stream(&state, room_id, &stream_id).await;
        }
    }

    let url = format!(
        "{}{}",
        state.cfg.live777_url.trim_end_matches('/'),
        upstream_resource
    );
    let connection = connection_headers(&headers);
    let result = if is_initial && kind == "whip" {
        state
            .cluster
            .send_room_pinned(&grant.room_id, &url, |target_url| {
                build_forward_request(
                    &state,
                    &method,
                    target_url,
                    &headers,
                    &connection,
                    body.clone(),
                )
            })
            .await
    } else {
        build_forward_request(&state, &method, &url, &headers, &connection, body)
            .send()
            .await
    };

    let response = match result {
        Ok(response) => response,
        Err(error) => {
            tracing::warn!("Live777 request failed: {error}");
            return (StatusCode::BAD_GATEWAY, "upstream request failed").into_response();
        }
    };
    let status =
        StatusCode::from_u16(response.status().as_u16()).unwrap_or(StatusCode::BAD_GATEWAY);
    let upstream_url = response.url().clone();
    let connection = connection_headers(response.headers());
    let purpose = if crate::cable::events_room_id(&stream_id).is_some() {
        "events"
    } else if stream_id.ends_with("-screen") {
        "screen"
    } else {
        "camera"
    };
    // Replace TURN links with scoped credentials while retaining STUN and
    // other non-TURN gathering paths from the upstream response.
    let scoped_links = if is_initial && status.is_success() {
        crate::usage::scoped_turn_links(&state, &grant.meeting_no, &user.0, purpose).await
    } else {
        None
    };
    let mut session_mapping = None;
    let mut builder = Response::builder().status(status);
    for (name, value) in response.headers() {
        if stripped(name, &connection, false) {
            continue;
        }
        if name == header::LOCATION {
            if let Some(location) = rewritten_location(value, &upstream_url) {
                if is_initial && status.is_success() {
                    if let (Some(path), Some(resource)) =
                        (location.session_path, location.session_resource)
                    {
                        session_mapping = Some((
                            path,
                            MediaSession {
                                user_id: user.0.clone(),
                                stream_id: stream_id.clone(),
                                owner_stream_id: owner_stream_id.clone(),
                                kind: kind.clone(),
                                room_id: grant.room_id.clone(),
                                meeting_no: grant.meeting_no.clone(),
                                resource,
                            },
                        ));
                    }
                }
                builder = builder.header(name, location.value);
            }
        } else if name == header::LINK && scoped_links.is_some() && is_turn_ice_server_link(value) {
            continue;
        } else {
            builder = builder.header(name, value);
        }
    }
    if let Some(links) = scoped_links {
        for link in links {
            if let Ok(value) = HeaderValue::from_str(&link) {
                builder = builder.header(header::LINK, value);
            }
        }
    }
    match response.bytes().await {
        Ok(body) => {
            if route_kind == "session" && status == StatusCode::NOT_FOUND {
                if let Some(expected) = existing_session.as_ref() {
                    if state.store.is_shared() {
                        state.store.remove_media_session(uri.path(), expected).await;
                    } else {
                        let mut sessions = state.media_sessions.lock().await;
                        if sessions.get(uri.path()) == Some(expected) {
                            sessions.remove(uri.path());
                        }
                    }
                }
            } else if is_delete && (status.is_success() || status == StatusCode::NOT_FOUND) {
                if state.store.is_shared() {
                    if let Some(expected) = existing_session.as_ref() {
                        state.store.remove_media_session(uri.path(), expected).await;
                    } else {
                        state
                            .store
                            .delete_media_sessions(&user.0, &stream_id, &kind, &owner_stream_id)
                            .await;
                    }
                } else {
                    let mut sessions = state.media_sessions.lock().await;
                    if let Some(expected) = existing_session.as_ref() {
                        if sessions.get(uri.path()) == Some(expected) {
                            sessions.remove(uri.path());
                        }
                    } else {
                        sessions.retain(|_, session| {
                            session.user_id != user.0
                                || session.stream_id != stream_id
                                || session.kind != kind
                                || (!owner_stream_id.is_empty()
                                    && session.owner_stream_id != owner_stream_id)
                        });
                    }
                }
            }
            if let Some((path, session)) = session_mapping {
                match register_media_session(&state, path, session.clone()).await {
                    Ok(replaced) => {
                        if let Err(error) = crate::usage::remember_media_session(
                            &state.usage,
                            &session.resource,
                            &session.meeting_no,
                            &session.user_id,
                            purpose,
                        )
                        .await
                        {
                            tracing::error!(
                                "could not persist Live777 media session attribution: {error}"
                            );
                        }
                        revoke_media_sessions(&state, replaced).await;
                        // A publisher joining a meeting that is being recorded
                        // gets its stream recorded too.
                        crate::recorder::start_for_session(&state, &session).await;
                    }
                    Err(session) => {
                        revoke_media_sessions(&state, vec![*session]).await;
                        return (
                            StatusCode::FORBIDDEN,
                            "media authorization changed during signaling",
                        )
                            .into_response();
                    }
                }
            }
            builder
                .body(Body::from(body))
                .unwrap_or_else(|_| StatusCode::BAD_GATEWAY.into_response())
        }
        Err(error) => {
            if let Some((_, session)) = session_mapping {
                revoke_media_sessions(&state, vec![session]).await;
            }
            tracing::warn!("Live777 response body failed: {error}");
            (StatusCode::BAD_GATEWAY, "upstream response body failed").into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scoped_credentials_replace_only_turn_links() {
        assert!(is_turn_ice_server_link(&HeaderValue::from_static(
            "<turn:turn.example.com>; rel=\"ice-server\"; username=\"u\"; credential=\"p\""
        )));
        assert!(is_turn_ice_server_link(&HeaderValue::from_static(
            "<turns:turn.example.com?transport=tcp>; rel=ice-server"
        )));
        assert!(!is_turn_ice_server_link(&HeaderValue::from_static(
            "<stun:stun.example.com>; rel=ice-server"
        )));
        assert!(!is_turn_ice_server_link(&HeaderValue::from_static(
            "<stuns:stun.example.com>; rel=ice-server"
        )));
        assert!(!is_turn_ice_server_link(&HeaderValue::from_static(
            "<https://example.com/next>; rel=\"next\""
        )));
    }

    #[test]
    fn connection_and_credentials_are_not_forwarded() {
        let mut headers = HeaderMap::new();
        headers.insert(header::CONNECTION, HeaderValue::from_static("x-remove"));
        headers.insert("x-remove", HeaderValue::from_static("yes"));
        let connection = connection_headers(&headers);
        assert!(stripped(&header::AUTHORIZATION, &connection, true));
        assert!(stripped(
            &HeaderName::from_static("x-remove"),
            &connection,
            true
        ));
        assert!(!stripped(&header::IF_MATCH, &connection, true));
        assert!(!stripped(&header::AUTHORIZATION, &connection, false));
    }

    #[test]
    fn stream_endpoints_forward_path_only_while_session_urls_keep_query() {
        let uri: axum::http::Uri = "/whep/abc?client=tab-1".parse().unwrap();
        assert_eq!(
            upstream_resource_and_client(&uri),
            ("/whep/abc".to_string(), Some("tab-1".to_string()))
        );
        let uri: axum::http::Uri = "/whep/abc?foo=1&client=tab-2&nodes[0]=edge-a"
            .parse()
            .unwrap();
        assert_eq!(
            upstream_resource_and_client(&uri),
            ("/whep/abc".to_string(), Some("tab-2".to_string()))
        );
        let uri: axum::http::Uri = "/whep/abc?client=".parse().unwrap();
        assert_eq!(
            upstream_resource_and_client(&uri),
            ("/whep/abc".to_string(), None)
        );
        let uri: axum::http::Uri = "/whip/abc?nodes=edge-a&nodes[0]=edge-b&foo=1"
            .parse()
            .unwrap();
        assert_eq!(
            upstream_resource_and_client(&uri),
            ("/whip/abc".to_string(), None)
        );
        let uri: axum::http::Uri = "/session/abc/s1?resource=whip".parse().unwrap();
        assert_eq!(
            upstream_resource_and_client(&uri),
            ("/session/abc/s1?resource=whip".to_string(), None)
        );
        let uri: axum::http::Uri = "/whip/abc/session?x=1".parse().unwrap();
        assert_eq!(
            upstream_resource_and_client(&uri),
            ("/whip/abc/session?x=1".to_string(), None)
        );
    }

    #[test]
    fn upstream_location_stays_on_the_woom_proxy() {
        let base = reqwest::Url::parse("http://live777:7777/whip/user").unwrap();
        let location = HeaderValue::from_static("http://live777:7777/whip/user/session?x=1");
        let rewritten = rewritten_location(&location, &base).unwrap();
        assert_eq!(
            rewritten.value,
            HeaderValue::from_static("/whip/user/session?x=1")
        );
        assert!(rewritten.session_path.is_none());

        for location in [
            HeaderValue::from_static("/session/abc?x=1"),
            HeaderValue::from_static("http://live777:7777/session/abc?x=1"),
            HeaderValue::from_static("../session/abc?x=1"),
        ] {
            let rewritten = rewritten_location(&location, &base).unwrap();
            assert_eq!(
                rewritten.value,
                HeaderValue::from_static("/session/abc?x=1")
            );
            assert_eq!(rewritten.session_path.as_deref(), Some("/session/abc"));
            assert_eq!(
                rewritten.session_resource.as_deref(),
                Some("/session/abc?x=1")
            );
        }
        assert!(rewritten_location(
            &HeaderValue::from_static("https://example.com/other"),
            &base
        )
        .is_none());
    }

    #[test]
    fn upstream_location_ignores_media_markers_in_mount_prefix() {
        for prefix in ["/whip", "/whep", "/session", "/session/liveman"] {
            let base =
                reqwest::Url::parse(&format!("http://live777:7777{prefix}/whip/user")).unwrap();
            let location = HeaderValue::from_str(&format!("{prefix}/session/abc/1?x=1")).unwrap();
            let rewritten = rewritten_location(&location, &base).unwrap();
            assert_eq!(
                rewritten.value,
                HeaderValue::from_static("/session/abc/1?x=1")
            );
            assert_eq!(rewritten.session_path.as_deref(), Some("/session/abc/1"));
            assert_eq!(
                rewritten.session_resource.as_deref(),
                Some("/session/abc/1?x=1")
            );
        }
    }
}
