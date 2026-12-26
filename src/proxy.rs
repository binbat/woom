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

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct MediaSession {
    pub user_id: String,
    pub stream_id: String,
    pub owner_stream_id: String,
    pub kind: String,
    pub room_id: String,
    pub meeting_no: String,
    pub resource: String,
}

fn strip_client_query(uri: &axum::http::Uri) -> (String, Option<String>) {
    let raw = uri.path_and_query().map(|v| v.as_str()).unwrap_or("/");
    if uri.query().is_none() {
        return (raw.to_string(), None);
    }
    let Ok(url) = reqwest::Url::parse(&format!("http://woom.local{raw}")) else {
        return (raw.to_string(), None);
    };
    let mut client = None;
    let mut kept = Vec::new();
    for (key, value) in url.query_pairs() {
        if key == "client" && !value.is_empty() {
            client = Some(value.into_owned());
        } else if key == "nodes" || key == "node" {
            // Clients must not spoof liveman node pinning or probe aliases.
        } else {
            kept.push((key.into_owned(), value.into_owned()));
        }
    }
    let mut resource = url.path().to_string();
    if !kept.is_empty() {
        let mut serializer = reqwest::Url::parse("http://woom.local/").unwrap();
        {
            let mut pairs = serializer.query_pairs_mut();
            for (key, value) in kept {
                pairs.append_pair(&key, &value);
            }
        }
        if let Some(query) = serializer.query() {
            resource.push('?');
            resource.push_str(query);
        }
    }
    (resource, client)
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

const WHEP_LAYER_REL: &str = "urn:ietf:params:whep:ext:core:layer";

fn split_link_header(value: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut in_angle = false;
    let mut in_quotes = false;
    for (idx, ch) in value.char_indices() {
        match ch {
            '<' if !in_quotes => in_angle = true,
            '>' if !in_quotes => in_angle = false,
            '"' if !in_angle => in_quotes = !in_quotes,
            ',' if !in_angle && !in_quotes => {
                parts.push(value[start..idx].trim());
                start = idx + 1;
            }
            _ => {}
        }
    }
    let tail = value[start..].trim();
    if !tail.is_empty() {
        parts.push(tail);
    }
    parts
}

fn rewritten_link(value: &HeaderValue, upstream_url: &reqwest::Url) -> HeaderValue {
    let Ok(raw) = value.to_str() else {
        return value.clone();
    };
    let mut changed = false;
    let rewritten: Vec<String> = split_link_header(raw)
        .into_iter()
        .map(|entry| {
            let Some(start) = entry.find('<') else {
                return entry.to_string();
            };
            let Some(rel_end) = entry[start..].find('>') else {
                return entry.to_string();
            };
            let end = start + rel_end;
            let params = &entry[end + 1..];
            let is_layer = params.split(';').any(|param| {
                let Some((name, val)) = param.split_once('=') else {
                    return false;
                };
                name.trim().eq_ignore_ascii_case("rel")
                    && val.trim().trim_matches('"') == WHEP_LAYER_REL
            });
            if !is_layer {
                return entry.to_string();
            }
            let target = &entry[start + 1..end];
            let Some(url) = upstream_url.join(target).ok() else {
                return entry.to_string();
            };
            let Some(path) = canonical_media_path(url.path()) else {
                return entry.to_string();
            };
            let mut resource = path.to_string();
            if let Some(query) = url.query() {
                resource.push('?');
                resource.push_str(query);
            }
            if let Some(fragment) = url.fragment() {
                resource.push('#');
                resource.push_str(fragment);
            }
            if resource == target {
                return entry.to_string();
            }
            changed = true;
            format!("{}<{resource}>{}", &entry[..start], params)
        })
        .collect();
    if !changed {
        return value.clone();
    }
    HeaderValue::from_str(&rewritten.join(", ")).unwrap_or_else(|_| value.clone())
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
/// upstream; a failed ensure is logged and does not block the forward. On a
/// liveman cluster, a resulting WHEP 404 retries through the strict pinned
/// route so liveion can auto-create the stream without publish admission.
async fn ensure_events_stream(state: &AppState, room_id: &str, stream_id: &str) {
    let url = format!(
        "{}/api/streams/{stream_id}",
        state.cfg.live777_url.trim_end_matches('/')
    );
    let Some(result) = state
        .cluster
        .send_room_pinned_events_stream(room_id, &url, |target_url| {
            let mut request = state.http.post(target_url);
            if !state.cfg.live777_token.is_empty() {
                request = request.bearer_auth(&state.cfg.live777_token);
            }
            request
        })
        .await
    else {
        return;
    };
    match result {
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
    let existing = state
        .media_sessions
        .lock()
        .await
        .iter()
        .map(|(path, session)| (path.clone(), session.clone()))
        .collect::<Vec<_>>();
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
        let mut sessions = state.media_sessions.lock().await;
        if sessions.get(&path) == Some(&session) {
            sessions.remove(&path);
            removed.push(session);
        }
    }
    removed
}

pub(crate) async fn revoke_media_sessions(state: &AppState, sessions: Vec<MediaSession>) {
    stream::iter(sessions)
        .for_each_concurrent(16, |session| async move {
            state
                .pending_media_revocations
                .lock()
                .await
                .insert(session.resource.clone(), session.clone());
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
                let mut pending = state.pending_media_revocations.lock().await;
                if pending.get(&session.resource) == Some(&session) {
                    pending.remove(&session.resource);
                }
            }
        })
        .await;
}

pub(crate) async fn retry_pending_media_revocations(state: &AppState) {
    let pending: Vec<MediaSession> = state
        .pending_media_revocations
        .lock()
        .await
        .values()
        .cloned()
        .collect();
    if !pending.is_empty() {
        revoke_media_sessions(state, pending).await;
    }
}

/// Retry failed upstream DELETEs in the background so repeated upstream errors
/// do not stall presence and room sweeps.
pub fn spawn_revocation_retry(state: AppState) {
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(std::time::Duration::from_secs(15));
        interval.tick().await;
        loop {
            interval.tick().await;
            retry_pending_media_revocations(&state).await;
        }
    });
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
    let (upstream_resource, client_stream_id) = strip_client_query(&uri);
    let mut segments = uri.path().split('/').filter(|segment| !segment.is_empty());
    let Some(route_kind) = segments.next() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let is_session_subresource = route_kind == "session" && uri.path().ends_with("/layer");
    let session_key = if is_session_subresource {
        uri.path().strip_suffix("/layer").unwrap_or(uri.path())
    } else {
        uri.path()
    };
    let (kind, stream_id, existing_session) = if route_kind == "session" {
        let session = state.media_sessions.lock().await.get(session_key).cloned();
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
    // Only events streams need this; user media streams auto-create on WHIP.
    if kind == "whep" && method == Method::POST {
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
    let is_delete = method == Method::DELETE;
    let is_initial = method == Method::POST && existing_session.is_none();
    let is_initial_events =
        is_initial && kind == "whep" && crate::cable::events_room_id(&stream_id).is_some();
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
        build_forward_request(&state, &method, &url, &headers, &connection, body.clone())
            .send()
            .await
    };
    let result = match result {
        Ok(response) if is_initial_events && response.status() == StatusCode::NOT_FOUND => state
            .cluster
            .send_room_pinned_whep(&grant.room_id, &url, |target_url| {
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
            .unwrap_or(Ok(response)),
        result => result,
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
        } else if name == header::LINK {
            builder = builder.header(name, rewritten_link(value, &upstream_url));
        } else {
            builder = builder.header(name, value);
        }
    }
    match response.bytes().await {
        Ok(body) => {
            if !is_session_subresource && route_kind == "session" && status == StatusCode::NOT_FOUND
            {
                if let Some(expected) = existing_session.as_ref() {
                    let mut sessions = state.media_sessions.lock().await;
                    if sessions.get(session_key) == Some(expected) {
                        sessions.remove(session_key);
                    }
                }
            } else if !is_session_subresource
                && is_delete
                && (status.is_success() || status == StatusCode::NOT_FOUND)
            {
                let mut sessions = state.media_sessions.lock().await;
                if let Some(expected) = existing_session.as_ref() {
                    if sessions.get(session_key) == Some(expected) {
                        sessions.remove(session_key);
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
            if let Some((path, session)) = session_mapping {
                match register_media_session(&state, path, session.clone()).await {
                    Ok(replaced) => {
                        let purpose = if crate::cable::events_room_id(&session.stream_id).is_some()
                        {
                            "events"
                        } else if session.stream_id.ends_with("-screen") {
                            "screen"
                        } else {
                            "camera"
                        };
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
    fn strip_client_query_removes_only_client_param() {
        let uri: axum::http::Uri = "/whep/abc?client=tab-1".parse().unwrap();
        assert_eq!(
            strip_client_query(&uri),
            ("/whep/abc".to_string(), Some("tab-1".to_string()))
        );
        let uri: axum::http::Uri = "/whep/abc?foo=1&client=tab-2&bar=x%20y".parse().unwrap();
        assert_eq!(
            strip_client_query(&uri),
            (
                "/whep/abc?foo=1&bar=x+y".to_string(),
                Some("tab-2".to_string())
            )
        );
        let uri: axum::http::Uri = "/whep/abc?foo=1".parse().unwrap();
        assert_eq!(
            strip_client_query(&uri),
            ("/whep/abc?foo=1".to_string(), None)
        );
        let uri: axum::http::Uri = "/whip/abc".parse().unwrap();
        assert_eq!(strip_client_query(&uri), ("/whip/abc".to_string(), None));
        let uri: axum::http::Uri = "/whip/abc?nodes=edge-a&node=edge-b&keep=1".parse().unwrap();
        assert_eq!(
            strip_client_query(&uri),
            ("/whip/abc?keep=1".to_string(), None)
        );
        let uri: axum::http::Uri = "/whep/abc?nodes=edge-a&client=tab-3".parse().unwrap();
        assert_eq!(
            strip_client_query(&uri),
            ("/whep/abc".to_string(), Some("tab-3".to_string()))
        );
    }

    #[test]
    fn rewritten_link_normalizes_mounted_whep_layer_links_only() {
        let upstream = reqwest::Url::parse("http://liveman:8888/liveman/whep/abc").unwrap();
        let layer = HeaderValue::from_static(
            "</liveman/session/abc/s1/layer?x=1>; rel=\"urn:ietf:params:whep:ext:core:layer\"",
        );
        assert_eq!(
            rewritten_link(&layer, &upstream),
            HeaderValue::from_static(
                "</session/abc/s1/layer?x=1>; rel=\"urn:ietf:params:whep:ext:core:layer\""
            )
        );

        let ice = HeaderValue::from_static(
            "<turn:turn.example:3478>; rel=\"ice-server\"; username=\"u,1\"; credential=\"p\"",
        );
        assert_eq!(rewritten_link(&ice, &upstream), ice);

        let combined = HeaderValue::from_static(
            "</liveman/session/abc/s1/layer>; rel=urn:ietf:params:whep:ext:core:layer, <stun:stun.example:3478>; rel=\"ice-server\"",
        );
        assert_eq!(
            rewritten_link(&combined, &upstream),
            HeaderValue::from_static(
                "</session/abc/s1/layer>; rel=urn:ietf:params:whep:ext:core:layer, <stun:stun.example:3478>; rel=\"ice-server\""
            )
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
