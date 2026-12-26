//! Lightweight room-anchor affinity for `liveman` cluster deployments.
//!
//! `liveman` already handles WHEP same-node placement, automatic cross-node
//! cascading, cross-replica `/session/*` routing, recorder selection, cable
//! message fanout, and usage aggregation. The one room-level concept it lacks
//! is that WOOM's distinct per-participant UUID streams belong to the same
//! meeting room. `MediaCluster` detects `liveman` lazily via `GET /api/nodes/`,
//! caches standalone `liveion` (`404`/`501`) permanently with zero ongoing
//! overhead, pins a room's WHIP publishes and `{room_id}-events` stream creation
//! to one healthy anchor node (`?nodes={anchor}`), and transparently rotates
//! anchors on overflow, drain, or node failure. A missing events stream can
//! also use the strict pinned WHEP route to let `liveion` auto-create it.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use reqwest::StatusCode;
use serde::Deserialize;

const TOPOLOGY_TTL: Duration = Duration::from_secs(5);
const PROBE_RETRY_BACKOFF: Duration = Duration::from_secs(2);
const NODE_QUARANTINE_TTL: Duration = Duration::from_secs(10);
const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Debug, PartialEq, Eq)]
struct EligibleNode {
    alias: String,
    pub_max: Option<u16>,
    sub_max: Option<u16>,
}

#[derive(Debug)]
enum Topology {
    Unknown,
    /// Standalone `liveion` (or non-liveman upstream): never re-probe.
    Standalone,
    /// Transient probe failure: fall back unpinned and retry later.
    ProbeFailed {
        retry_after: Instant,
    },
    Cluster {
        nodes: Vec<EligibleNode>,
        fetched_at: Instant,
    },
}

struct ClusterState {
    topology: Topology,
    room_anchors: HashMap<String, String>,
    quarantined_nodes: HashMap<String, Instant>,
    rr_cursor: usize,
}

impl Default for ClusterState {
    fn default() -> Self {
        Self {
            topology: Topology::Unknown,
            room_anchors: HashMap::new(),
            quarantined_nodes: HashMap::new(),
            rr_cursor: 0,
        }
    }
}

struct MediaClusterInner {
    http: reqwest::Client,
    base_url: String,
    token: String,
    refresh_gate: tokio::sync::Mutex<()>,
    state: Mutex<ClusterState>,
}

#[derive(Clone)]
pub struct MediaCluster {
    inner: Arc<MediaClusterInner>,
}

#[derive(Deserialize)]
struct LivemanNode {
    alias: String,
    status: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct NodePolicy {
    pub_max: Option<u16>,
    sub_max: Option<u16>,
}

fn url_with_node(base_url: &str, alias: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(base_url) else {
        return base_url.to_string();
    };
    url.query_pairs_mut().append_pair("nodes", alias);
    url.into()
}

fn pinned_whep_url(base_url: &str, alias: &str) -> String {
    let Ok(mut url) = reqwest::Url::parse(base_url) else {
        return base_url.to_string();
    };
    let stream = url.path_segments().and_then(|mut segments| {
        let stream = segments.next_back()?;
        (!stream.is_empty() && segments.next_back() == Some("whep")).then(|| stream.to_string())
    });
    let Some(stream) = stream else {
        return base_url.to_string();
    };
    let Ok(mut segments) = url.path_segments_mut() else {
        return base_url.to_string();
    };
    segments
        .pop_if_empty()
        .pop()
        .pop()
        .extend(["api", "whep", alias, &stream]);
    drop(segments);
    url.into()
}

fn policy_url(base_url: &str, alias: &str) -> Option<String> {
    let mut url = reqwest::Url::parse(base_url).ok()?;
    let mut segments = url.path_segments_mut().ok()?;
    segments.pop_if_empty();
    segments.extend(["api", "nodes", alias, "policy"]);
    drop(segments);
    Some(url.into())
}

impl MediaCluster {
    pub fn new(http: reqwest::Client, live777_url: &str, live777_token: &str) -> Self {
        Self {
            inner: Arc::new(MediaClusterInner {
                http,
                base_url: live777_url.trim_end_matches('/').to_string(),
                token: live777_token.to_string(),
                refresh_gate: tokio::sync::Mutex::new(()),
                state: Mutex::new(ClusterState::default()),
            }),
        }
    }

    pub fn release_room(&self, room_id: &str) {
        self.inner
            .state
            .lock()
            .expect("cluster state lock poisoned")
            .room_anchors
            .remove(room_id);
    }

    pub fn anchored_rooms(&self) -> Vec<String> {
        self.inner
            .state
            .lock()
            .expect("cluster state lock poisoned")
            .room_anchors
            .keys()
            .cloned()
            .collect()
    }

    pub fn retain_rooms(&self, keep: &HashSet<String>) {
        self.inner
            .state
            .lock()
            .expect("cluster state lock poisoned")
            .room_anchors
            .retain(|room_id, _| keep.contains(room_id));
    }

    fn auth(&self, request: reqwest::RequestBuilder) -> reqwest::RequestBuilder {
        if self.inner.token.is_empty() {
            request
        } else {
            request.bearer_auth(&self.inner.token)
        }
    }

    fn needs_refresh(&self, force_refresh: bool) -> Option<bool> {
        let state = self
            .inner
            .state
            .lock()
            .expect("cluster state lock poisoned");
        match &state.topology {
            Topology::Standalone => None,
            Topology::Unknown => Some(true),
            Topology::ProbeFailed { retry_after } => {
                Some(force_refresh || Instant::now() >= *retry_after)
            }
            Topology::Cluster { fetched_at, .. } => {
                Some(force_refresh || fetched_at.elapsed() >= TOPOLOGY_TTL)
            }
        }
    }

    async fn ensure_topology(&self, force_refresh: bool) {
        if !self.needs_refresh(force_refresh).unwrap_or(false) {
            return;
        }
        let _guard = self.inner.refresh_gate.lock().await;
        if !self.needs_refresh(force_refresh).unwrap_or(false) {
            return;
        }
        let topology = self.probe_topology().await;
        let mut state = self
            .inner
            .state
            .lock()
            .expect("cluster state lock poisoned");
        if matches!(state.topology, Topology::Standalone) {
            return;
        }
        if matches!(topology, Topology::Standalone) {
            state.room_anchors.clear();
            state.quarantined_nodes.clear();
        }
        state.topology = topology;
    }

    async fn probe_topology(&self) -> Topology {
        let url = format!("{}/api/nodes/", self.inner.base_url);
        let request = self.auth(self.inner.http.get(url).timeout(PROBE_TIMEOUT));
        let response = match request.send().await {
            Ok(response) => response,
            Err(error) => {
                tracing::debug!("liveman topology probe failed: {error}");
                return Topology::ProbeFailed {
                    retry_after: Instant::now() + PROBE_RETRY_BACKOFF,
                };
            }
        };
        let status = response.status();
        if matches!(status, StatusCode::NOT_FOUND | StatusCode::NOT_IMPLEMENTED) {
            return Topology::Standalone;
        }
        if status != StatusCode::OK {
            tracing::debug!("liveman topology probe returned {status}");
            return Topology::ProbeFailed {
                retry_after: Instant::now() + PROBE_RETRY_BACKOFF,
            };
        }
        let body = match response.bytes().await {
            Ok(body) => body,
            Err(error) => {
                tracing::debug!("liveman topology probe body failed: {error}");
                return Topology::ProbeFailed {
                    retry_after: Instant::now() + PROBE_RETRY_BACKOFF,
                };
            }
        };
        let Ok(raw_nodes) = serde_json::from_slice::<Vec<LivemanNode>>(&body) else {
            // Wildcard mock servers or non-liveman proxies may answer 200 with a non-array body.
            tracing::debug!(
                "liveman topology probe returned non-cluster payload; using standalone"
            );
            return Topology::Standalone;
        };

        let running_aliases: Vec<String> = raw_nodes
            .into_iter()
            .filter(|node| node.status == "running" && !node.alias.is_empty())
            .map(|node| node.alias)
            .collect();

        let policy_futures = running_aliases.into_iter().map(|alias| async move {
            let policy = self.fetch_node_policy(&alias).await;
            (alias, policy)
        });
        let mut nodes: Vec<EligibleNode> = join_all(policy_futures)
            .await
            .into_iter()
            .filter_map(|(alias, policy)| {
                let (pub_max, sub_max) =
                    policy.map_or((None, None), |policy| (policy.pub_max, policy.sub_max));
                if pub_max == Some(0) {
                    None
                } else {
                    Some(EligibleNode {
                        alias,
                        pub_max,
                        sub_max,
                    })
                }
            })
            .collect();
        nodes.sort_by(|a, b| a.alias.cmp(&b.alias));

        Topology::Cluster {
            nodes,
            fetched_at: Instant::now(),
        }
    }

    async fn fetch_node_policy(&self, alias: &str) -> Option<NodePolicy> {
        let url = policy_url(&self.inner.base_url, alias)?;
        let response = self
            .auth(self.inner.http.get(url).timeout(PROBE_TIMEOUT))
            .send()
            .await
            .ok()?;
        if response.status() != StatusCode::OK {
            return None;
        }
        let body = response.bytes().await.ok()?;
        serde_json::from_slice::<NodePolicy>(&body).ok()
    }

    fn current_healthy_subscriber_anchor(&self, room_id: &str) -> Option<String> {
        let now = Instant::now();
        let mut state = self
            .inner
            .state
            .lock()
            .expect("cluster state lock poisoned");
        state.quarantined_nodes.retain(|_, until| *until > now);
        let Topology::Cluster { nodes, .. } = &state.topology else {
            return None;
        };
        let current = state.room_anchors.get(room_id)?;
        if state.quarantined_nodes.contains_key(current) {
            return None;
        }
        nodes
            .iter()
            .find(|node| node.alias == *current)
            .is_some_and(|node| node.sub_max != Some(0))
            .then(|| current.clone())
    }

    fn restore_anchor_if_present(&self, room_id: &str, alias: Option<String>) {
        let Some(alias) = alias else {
            return;
        };
        let mut state = self
            .inner
            .state
            .lock()
            .expect("cluster state lock poisoned");
        let Topology::Cluster { nodes, .. } = &state.topology else {
            return;
        };
        if nodes.iter().any(|node| node.alias == alias) {
            state.room_anchors.insert(room_id.to_string(), alias);
        }
    }

    fn can_fallback_unpinned_events(&self, excluded: &HashSet<String>) -> bool {
        let state = self
            .inner
            .state
            .lock()
            .expect("cluster state lock poisoned");
        let Topology::Cluster { nodes, .. } = &state.topology else {
            return true;
        };
        nodes
            .iter()
            .any(|node| !excluded.contains(&node.alias) && node.sub_max != Some(0))
    }

    async fn select_room_anchor(
        &self,
        room_id: &str,
        excluded: &HashSet<String>,
        force_refresh: bool,
        require_subscribers: bool,
    ) -> (Option<String>, bool) {
        self.ensure_topology(force_refresh).await;
        let now = Instant::now();
        let mut state = self
            .inner
            .state
            .lock()
            .expect("cluster state lock poisoned");
        state.quarantined_nodes.retain(|_, until| *until > now);

        let Topology::Cluster { nodes, .. } = &state.topology else {
            return (None, false);
        };
        if nodes.is_empty() {
            state.room_anchors.remove(room_id);
            return (None, true);
        }

        if let Some(current) = state.room_anchors.get(room_id) {
            if !excluded.contains(current)
                && !state.quarantined_nodes.contains_key(current)
                && nodes
                    .iter()
                    .find(|node| node.alias == *current)
                    .is_some_and(|node| !require_subscribers || node.sub_max != Some(0))
            {
                return (Some(current.clone()), true);
            }
        }

        let allows = |node: &&EligibleNode| {
            !excluded.contains(&node.alias) && (!require_subscribers || node.sub_max != Some(0))
        };
        let mut candidates: Vec<&EligibleNode> = nodes
            .iter()
            .filter(|node| allows(node) && !state.quarantined_nodes.contains_key(&node.alias))
            .collect();
        if candidates.is_empty() {
            candidates = nodes.iter().filter(allows).collect();
        }
        if candidates.is_empty() {
            let current_missing = state
                .room_anchors
                .get(room_id)
                .is_some_and(|current| !nodes.iter().any(|node| node.alias == *current));
            if !require_subscribers || current_missing {
                state.room_anchors.remove(room_id);
            }
            return (None, true);
        }

        let start = state.rr_cursor % candidates.len();
        let mut best_alias = None;
        let mut best_score = (false, false, usize::MAX);
        for offset in 0..candidates.len() {
            let candidate = candidates[(start + offset) % candidates.len()];
            let load = state
                .room_anchors
                .iter()
                .filter(|(other_room, alias)| {
                    other_room.as_str() != room_id && *alias == &candidate.alias
                })
                .count();
            let allows_subs = candidate.sub_max != Some(0);
            let has_headroom = candidate.pub_max.is_none_or(|max| load < max as usize);
            let score_pair = (allows_subs, has_headroom);
            let best_pair = (best_score.0, best_score.1);
            let better = match best_alias {
                None => true,
                Some(_) => {
                    score_pair > best_pair || (score_pair == best_pair && load < best_score.2)
                }
            };
            if better {
                best_score = (allows_subs, has_headroom, load);
                best_alias = Some(candidate.alias.clone());
            }
        }
        state.rr_cursor = state.rr_cursor.wrapping_add(1);
        let chosen = best_alias;
        if let Some(ref alias) = chosen {
            state
                .room_anchors
                .insert(room_id.to_string(), alias.clone());
        }
        (chosen, true)
    }

    fn mark_node_unavailable(&self, room_id: &str, alias: &str) {
        let mut state = self
            .inner
            .state
            .lock()
            .expect("cluster state lock poisoned");
        state
            .quarantined_nodes
            .insert(alias.to_string(), Instant::now() + NODE_QUARANTINE_TTL);
        if state
            .room_anchors
            .get(room_id)
            .is_some_and(|current| current == alias)
        {
            state.room_anchors.remove(room_id);
        }
    }

    /// Sends a room-scoped placement request pinned to the room's anchor node
    /// when talking to `liveman`. On `422`/`502`/`503`/`504`, rotates the room
    /// anchor and retries once more before falling back unpinned.
    pub async fn send_room_pinned<F>(
        &self,
        room_id: &str,
        base_url: &str,
        build_request: F,
    ) -> Result<reqwest::Response, reqwest::Error>
    where
        F: Fn(&str) -> reqwest::RequestBuilder,
    {
        let mut excluded = HashSet::new();
        for attempt in 0..2 {
            let (Some(anchor), _) = self
                .select_room_anchor(room_id, &excluded, attempt > 0, false)
                .await
            else {
                break;
            };
            let target_url = url_with_node(base_url, &anchor);
            match build_request(&target_url).send().await {
                Ok(response)
                    if matches!(
                        response.status(),
                        StatusCode::UNPROCESSABLE_ENTITY
                            | StatusCode::BAD_GATEWAY
                            | StatusCode::SERVICE_UNAVAILABLE
                            | StatusCode::GATEWAY_TIMEOUT
                    ) =>
                {
                    tracing::warn!(
                        room_id,
                        node = %anchor,
                        status = %response.status(),
                        "liveman node rejected pinned placement; rotating room anchor"
                    );
                    self.mark_node_unavailable(room_id, &anchor);
                    excluded.insert(anchor);
                }
                Ok(response) => return Ok(response),
                Err(error) => return Err(error),
            }
        }
        build_request(base_url).send().await
    }

    /// Provisions a `{room_id}-events` stream on a subscriber-capable node.
    /// A `503` indicates full `pub_max` rather than an unhealthy node, so the
    /// room's anchor is preserved for subsequent `send_room_pinned_whep`
    /// recovery instead of quarantining healthy nodes. Returns `None` when no
    /// subscriber-capable cluster node remains eligible.
    pub async fn send_room_pinned_events_stream<F>(
        &self,
        room_id: &str,
        base_url: &str,
        build_request: F,
    ) -> Option<Result<reqwest::Response, reqwest::Error>>
    where
        F: Fn(&str) -> reqwest::RequestBuilder,
    {
        let mut saved_anchor = self.current_healthy_subscriber_anchor(room_id);
        let mut excluded = HashSet::new();
        for attempt in 0..2 {
            let (anchor, is_cluster) = self
                .select_room_anchor(room_id, &excluded, attempt > 0, true)
                .await;
            let Some(anchor) = anchor else {
                if !is_cluster {
                    break;
                }
                continue;
            };
            let target_url = url_with_node(base_url, &anchor);
            match build_request(&target_url).send().await {
                Ok(response)
                    if matches!(
                        response.status(),
                        StatusCode::UNPROCESSABLE_ENTITY
                            | StatusCode::BAD_GATEWAY
                            | StatusCode::GATEWAY_TIMEOUT
                    ) =>
                {
                    tracing::warn!(
                        room_id,
                        node = %anchor,
                        status = %response.status(),
                        "liveman node rejected events stream create; rotating room anchor"
                    );
                    self.mark_node_unavailable(room_id, &anchor);
                    if saved_anchor.as_deref() == Some(anchor.as_str()) {
                        saved_anchor = None;
                    }
                    excluded.insert(anchor);
                }
                Ok(response) if response.status() == StatusCode::SERVICE_UNAVAILABLE => {
                    tracing::debug!(
                        room_id,
                        node = %anchor,
                        "liveman node has no publish capacity for events stream; keeping anchor"
                    );
                    excluded.insert(anchor);
                }
                Ok(response) => return Some(Ok(response)),
                Err(error) => return Some(Err(error)),
            }
        }
        self.restore_anchor_if_present(room_id, saved_anchor);
        if !self.can_fallback_unpinned_events(&excluded) {
            return None;
        }
        Some(build_request(base_url).send().await)
    }

    /// Uses liveman's strict pinned WHEP route so liveion can auto-create a
    /// missing events stream without publish-capacity admission. Returns
    /// `None` when no subscriber-capable cluster node can be tried so callers
    /// keep their initial unpinned `404` without sending a duplicate request.
    pub async fn send_room_pinned_whep<F>(
        &self,
        room_id: &str,
        base_url: &str,
        build_request: F,
    ) -> Option<Result<reqwest::Response, reqwest::Error>>
    where
        F: Fn(&str) -> reqwest::RequestBuilder,
    {
        let mut excluded = HashSet::new();
        for attempt in 0..2 {
            let (anchor, is_cluster) = self
                .select_room_anchor(room_id, &excluded, attempt > 0, true)
                .await;
            let Some(anchor) = anchor else {
                if !is_cluster {
                    return None;
                }
                continue;
            };
            let target_url = pinned_whep_url(base_url, &anchor);
            match build_request(&target_url).send().await {
                Ok(response)
                    if matches!(
                        response.status(),
                        StatusCode::UNPROCESSABLE_ENTITY
                            | StatusCode::BAD_GATEWAY
                            | StatusCode::GATEWAY_TIMEOUT
                    ) =>
                {
                    tracing::warn!(
                        room_id,
                        node = %anchor,
                        status = %response.status(),
                        "liveman node rejected pinned events WHEP; rotating room anchor"
                    );
                    self.mark_node_unavailable(room_id, &anchor);
                    excluded.insert(anchor);
                }
                Ok(response) if response.status() == StatusCode::SERVICE_UNAVAILABLE => {
                    tracing::warn!(
                        room_id,
                        node = %anchor,
                        "liveman node returned 503 for pinned events WHEP; trying another node"
                    );
                    excluded.insert(anchor);
                }
                Ok(response) => return Some(Ok(response)),
                Err(error) => return Some(Err(error)),
            }
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use axum::{
        extract::{Path, Query},
        http::StatusCode as AxumStatus,
        response::IntoResponse,
        routing::{get, post},
        Json, Router,
    };
    use serde_json::{json, Value};

    use super::*;

    struct TestServer {
        origin: String,
        task: tokio::task::JoinHandle<()>,
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.task.abort();
        }
    }

    async fn serve(app: Router) -> TestServer {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        TestServer {
            origin: format!("http://{addr}"),
            task,
        }
    }

    #[test]
    fn pinned_whep_urls_preserve_mount_and_query() {
        assert_eq!(
            pinned_whep_url("http://localhost:7777/whep/room-events", "node-a"),
            "http://localhost:7777/api/whep/node-a/room-events"
        );
        assert_eq!(
            pinned_whep_url("http://gateway/liveman/whep/room-events?x=1", "node-a"),
            "http://gateway/liveman/api/whep/node-a/room-events?x=1"
        );
    }

    #[tokio::test]
    async fn standalone_404_is_cached_permanently() {
        let probes = Arc::new(AtomicUsize::new(0));
        let probes_route = probes.clone();
        let server = serve(
            Router::new()
                .route(
                    "/api/nodes/",
                    get(move || {
                        let probes = probes_route.clone();
                        async move {
                            probes.fetch_add(1, Ordering::SeqCst);
                            AxumStatus::NOT_FOUND
                        }
                    }),
                )
                .route("/whip/{stream}", post(|| async { AxumStatus::CREATED })),
        )
        .await;

        let http = reqwest::Client::new();
        let cluster = MediaCluster::new(http.clone(), &server.origin, "");
        for _ in 0..3 {
            let res = cluster
                .send_room_pinned(
                    "100-100-100",
                    &format!("{}/whip/s1", server.origin),
                    |url| http.post(url),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::CREATED);
        }
        assert_eq!(probes.load(Ordering::SeqCst), 1);
        assert!(cluster
            .send_room_pinned_whep(
                "100-100-100",
                &format!("{}/whep/100-100-100-events", server.origin),
                |url| http.post(url),
            )
            .await
            .is_none());
        assert_eq!(probes.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn non_array_200_on_nodes_falls_back_to_standalone() {
        let probes = Arc::new(AtomicUsize::new(0));
        let probes_route = probes.clone();
        let server = serve(
            Router::new()
                .route(
                    "/api/nodes/",
                    get(move || {
                        let probes = probes_route.clone();
                        async move {
                            probes.fetch_add(1, Ordering::SeqCst);
                            Json(json!({ "ok": true }))
                        }
                    }),
                )
                .route("/whip/{stream}", post(|| async { AxumStatus::CREATED })),
        )
        .await;

        let http = reqwest::Client::new();
        let cluster = MediaCluster::new(http.clone(), &server.origin, "");
        for _ in 0..2 {
            let res = cluster
                .send_room_pinned(
                    "100-100-100",
                    &format!("{}/whip/s1", server.origin),
                    |url| http.post(url),
                )
                .await
                .unwrap();
            assert_eq!(res.status(), StatusCode::CREATED);
        }
        assert_eq!(probes.load(Ordering::SeqCst), 1);
        assert!(cluster
            .send_room_pinned_whep(
                "100-100-100",
                &format!("{}/whep/100-100-100-events", server.origin),
                |url| http.post(url),
            )
            .await
            .is_none());
        assert_eq!(probes.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn transient_probe_failure_recovers_into_cluster_mode() {
        let fail = Arc::new(AtomicBool::new(true));
        let fail_route = fail.clone();
        let seen_nodes = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let seen_route = seen_nodes.clone();
        let server = serve(
            Router::new()
                .route(
                    "/api/nodes/",
                    get(move || {
                        let fail = fail_route.clone();
                        async move {
                            if fail.load(Ordering::SeqCst) {
                                return AxumStatus::SERVICE_UNAVAILABLE.into_response();
                            }
                            Json(json!([
                                { "alias": "node-a", "status": "running" }
                            ]))
                            .into_response()
                        }
                    }),
                )
                .route(
                    "/api/nodes/{alias}/policy",
                    get(|| async { Json(json!({ "pubMax": null })) }),
                )
                .route(
                    "/whip/{stream}",
                    post(move |Query(query): Query<HashMap<String, String>>| {
                        let seen = seen_route.clone();
                        async move {
                            seen.lock().unwrap().push(query.get("nodes").cloned());
                            AxumStatus::CREATED
                        }
                    }),
                ),
        )
        .await;

        let http = reqwest::Client::new();
        let cluster = MediaCluster::new(http.clone(), &server.origin, "");
        cluster
            .send_room_pinned(
                "100-100-100",
                &format!("{}/whip/s1", server.origin),
                |url| http.post(url),
            )
            .await
            .unwrap();

        fail.store(false, Ordering::SeqCst);
        {
            let mut state = cluster.inner.state.lock().unwrap();
            state.topology = Topology::ProbeFailed {
                retry_after: Instant::now() - Duration::from_millis(1),
            };
        }

        cluster
            .send_room_pinned(
                "100-100-100",
                &format!("{}/whip/s2", server.origin),
                |url| http.post(url),
            )
            .await
            .unwrap();
        assert_eq!(
            *seen_nodes.lock().unwrap(),
            vec![None, Some("node-a".to_string())]
        );
    }

    #[tokio::test]
    async fn filters_stopped_and_drained_nodes_balances_rooms_and_rotates_on_rejection() {
        let reject_node = Arc::new(Mutex::new(HashSet::<String>::new()));
        let reject_route = reject_node.clone();
        let seen = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let seen_route = seen.clone();
        let server = serve(
            Router::new()
                .route(
                    "/api/nodes/",
                    get(|| async {
                        Json(json!([
                            { "alias": "node-a", "status": "running" },
                            { "alias": "node-b", "status": "running" },
                            { "alias": "node-drained", "status": "running" },
                            { "alias": "node-stopped", "status": "stopped" },
                        ]))
                    }),
                )
                .route(
                    "/api/nodes/{alias}/policy",
                    get(|Path(alias): Path<String>| async move {
                        let pub_max: Value = if alias == "node-drained" {
                            json!(0)
                        } else {
                            json!(2)
                        };
                        Json(json!({ "pubMax": pub_max }))
                    }),
                )
                .route(
                    "/whip/{stream}",
                    post(move |Query(query): Query<HashMap<String, String>>| {
                        let reject = reject_route.clone();
                        let seen = seen_route.clone();
                        async move {
                            let node = query.get("nodes").cloned();
                            seen.lock().unwrap().push(node.clone());
                            if let Some(alias) = node {
                                if reject.lock().unwrap().contains(&alias) {
                                    return AxumStatus::SERVICE_UNAVAILABLE.into_response();
                                }
                            }
                            AxumStatus::CREATED.into_response()
                        }
                    }),
                ),
        )
        .await;

        let http = reqwest::Client::new();
        let cluster = MediaCluster::new(http.clone(), &server.origin, "");

        // Same room sticks to one anchor; second room lands on the other healthy node.
        cluster
            .send_room_pinned("room-1", &format!("{}/whip/s1", server.origin), |url| {
                http.post(url)
            })
            .await
            .unwrap();
        cluster
            .send_room_pinned("room-1", &format!("{}/whip/s2", server.origin), |url| {
                http.post(url)
            })
            .await
            .unwrap();
        cluster
            .send_room_pinned("room-2", &format!("{}/whip/s3", server.origin), |url| {
                http.post(url)
            })
            .await
            .unwrap();

        let calls = seen.lock().unwrap().clone();
        assert_eq!(calls[0], Some("node-a".to_string()));
        assert_eq!(calls[1], Some("node-a".to_string()));
        assert_eq!(calls[2], Some("node-b".to_string()));

        // Releasing room-1 frees node-a's load so room-3 reuses node-a.
        cluster.release_room("room-1");
        cluster
            .send_room_pinned("room-3", &format!("{}/whip/s4", server.origin), |url| {
                http.post(url)
            })
            .await
            .unwrap();
        assert_eq!(seen.lock().unwrap()[3], Some("node-a".to_string()));

        // Rejecting node-a rotates room-3 to node-b.
        reject_node.lock().unwrap().insert("node-a".to_string());
        cluster
            .send_room_pinned("room-3", &format!("{}/whip/s5", server.origin), |url| {
                http.post(url)
            })
            .await
            .unwrap();
        let calls = seen.lock().unwrap().clone();
        assert_eq!(calls[4], Some("node-a".to_string()));
        assert_eq!(calls[5], Some("node-b".to_string()));

        // Rejecting both healthy nodes falls back unpinned.
        reject_node.lock().unwrap().insert("node-b".to_string());
        cluster
            .send_room_pinned("room-3", &format!("{}/whip/s6", server.origin), |url| {
                http.post(url)
            })
            .await
            .unwrap();
        let calls = seen.lock().unwrap().clone();
        assert_eq!(calls.last(), Some(&None));
    }
}
