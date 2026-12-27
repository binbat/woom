//! Lightweight room node affinity for `liveman` cluster deployments.
//!
//! `liveman` already handles WHEP same-node placement, automatic cross-node
//! cascading, cross-replica `/session/*` routing, recorder selection, cable
//! message fanout, and usage aggregation. The one room-level concept it lacks
//! is that WOOM's distinct per-participant UUID streams belong to the same
//! meeting room. `MediaCluster` detects `liveman` lazily via `GET /api/nodes/`,
//! caches standalone `liveion` (`404`/`501`) permanently with zero ongoing
//! overhead, pins a room's WHIP publishes and `{room_id}-events` stream creation
//! to one healthy preferred room node (`?nodes={alias}`), and transparently
//! switches room nodes on overflow, drain, or node failure.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::future::join_all;
use reqwest::StatusCode;
use serde::Deserialize;

use crate::store::Store;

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
        refresh_after: Instant,
    },
}

struct ClusterState {
    topology: Topology,
    room_nodes: HashMap<String, String>,
    quarantined_nodes: HashMap<String, Instant>,
    rr_cursor: usize,
}

impl Default for ClusterState {
    fn default() -> Self {
        Self {
            topology: Topology::Unknown,
            room_nodes: HashMap::new(),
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
    store: Option<Arc<Store>>,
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
        Self::with_store(http, live777_url, live777_token, None)
    }

    pub fn new_shared(
        http: reqwest::Client,
        live777_url: &str,
        live777_token: &str,
        store: Arc<Store>,
    ) -> Self {
        Self::with_store(http, live777_url, live777_token, Some(store))
    }

    fn with_store(
        http: reqwest::Client,
        live777_url: &str,
        live777_token: &str,
        store: Option<Arc<Store>>,
    ) -> Self {
        Self {
            inner: Arc::new(MediaClusterInner {
                http,
                base_url: live777_url.trim_end_matches('/').to_string(),
                token: live777_token.to_string(),
                refresh_gate: tokio::sync::Mutex::new(()),
                state: Mutex::new(ClusterState::default()),
                store,
            }),
        }
    }

    pub async fn release_room(&self, room_id: &str) {
        if let Some(store) = &self.inner.store {
            store.release_room_node(room_id, None).await;
        }
        self.inner
            .state
            .lock()
            .expect("cluster state lock poisoned")
            .room_nodes
            .remove(room_id);
    }

    pub async fn assigned_rooms(&self) -> Vec<String> {
        if let Some(store) = &self.inner.store {
            return store.room_nodes().await.into_keys().collect();
        }
        self.inner
            .state
            .lock()
            .expect("cluster state lock poisoned")
            .room_nodes
            .keys()
            .cloned()
            .collect()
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
            Topology::Cluster { refresh_after, .. } => {
                Some(force_refresh || Instant::now() >= *refresh_after)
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
        match (&mut state.topology, topology) {
            (Topology::Standalone, _) => {}
            (_, Topology::Standalone) => {
                state.room_nodes.clear();
                state.quarantined_nodes.clear();
                state.topology = Topology::Standalone;
            }
            (Topology::Cluster { refresh_after, .. }, Topology::ProbeFailed { retry_after }) => {
                *refresh_after = retry_after;
            }
            (_, next) => {
                state.topology = next;
            }
        }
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
            refresh_after: Instant::now() + TOPOLOGY_TTL,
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

    fn choose_room_node(
        &self,
        room_id: &str,
        excluded: &HashSet<String>,
        shared_assignments: HashMap<String, String>,
        publisher_loads: HashMap<String, usize>,
    ) -> Option<(String, Option<String>, Vec<EligibleNode>)> {
        let now = Instant::now();
        let mut state = self
            .inner
            .state
            .lock()
            .expect("cluster state lock poisoned");
        state.quarantined_nodes.retain(|_, until| *until > now);
        let nodes = match &state.topology {
            Topology::Cluster { nodes, .. } => nodes.clone(),
            _ => return None,
        };
        if nodes.is_empty() {
            return None;
        }
        let assignments = if self.inner.store.is_some() {
            shared_assignments
        } else {
            state.room_nodes.clone()
        };
        let current = assignments.get(room_id).cloned();
        if let Some(current) = &current {
            if !excluded.contains(current)
                && !state.quarantined_nodes.contains_key(current)
                && nodes.iter().any(|node| node.alias == *current)
            {
                return Some((current.clone(), Some(current.clone()), nodes));
            }
        }
        let mut candidates: Vec<EligibleNode> = nodes
            .iter()
            .filter(|node| {
                !excluded.contains(&node.alias)
                    && !state.quarantined_nodes.contains_key(&node.alias)
            })
            .cloned()
            .collect();
        if candidates.is_empty() {
            candidates = nodes
                .iter()
                .filter(|node| !excluded.contains(&node.alias))
                .cloned()
                .collect();
        }
        if candidates.is_empty() {
            return None;
        }
        let start = state.rr_cursor % candidates.len();
        let mut best_alias = None;
        let mut best_score = (false, false, usize::MAX);
        for offset in 0..candidates.len() {
            let candidate = &candidates[(start + offset) % candidates.len()];
            let load = if self.inner.store.is_some() {
                publisher_loads.get(&candidate.alias).copied().unwrap_or(0)
            } else {
                assignments
                    .iter()
                    .filter(|(other_room, alias)| {
                        other_room.as_str() != room_id && *alias == &candidate.alias
                    })
                    .count()
            };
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
        let chosen = best_alias?;
        if self.inner.store.is_none() {
            state.room_nodes.insert(room_id.to_string(), chosen.clone());
        }
        Some((chosen, current, nodes))
    }

    async fn select_room_node(
        &self,
        room_id: &str,
        excluded: &HashSet<String>,
        force_refresh: bool,
    ) -> Option<String> {
        self.ensure_topology(force_refresh).await;
        for _ in 0..3 {
            let shared_assignments = match &self.inner.store {
                Some(store) => store.room_nodes().await,
                None => HashMap::new(),
            };
            let publisher_loads = match &self.inner.store {
                Some(store) => store.publisher_loads().await,
                None => HashMap::new(),
            };
            let Some((chosen, current, nodes)) =
                self.choose_room_node(room_id, excluded, shared_assignments, publisher_loads)
            else {
                self.release_room(room_id).await;
                return None;
            };
            let Some(store) = &self.inner.store else {
                return Some(chosen);
            };
            let assigned = store
                .assign_room_node(room_id, current, chosen.clone())
                .await
                .ok()??;
            if assigned == chosen {
                return Some(chosen);
            }
            if !excluded.contains(&assigned) && nodes.iter().any(|node| node.alias == assigned) {
                return Some(assigned);
            }
        }
        None
    }

    async fn mark_node_unavailable(&self, room_id: &str, alias: &str) {
        {
            let mut state = self
                .inner
                .state
                .lock()
                .expect("cluster state lock poisoned");
            state
                .quarantined_nodes
                .insert(alias.to_string(), Instant::now() + NODE_QUARANTINE_TTL);
            if state
                .room_nodes
                .get(room_id)
                .is_some_and(|current| current == alias)
            {
                state.room_nodes.remove(room_id);
            }
        }
        if let Some(store) = &self.inner.store {
            store.release_room_node(room_id, Some(alias)).await;
        }
    }

    /// Sends a room-scoped placement request pinned to the preferred room node
    /// when talking to `liveman`. On `422`/`502`/`503`/`504`, switches the room
    /// node and retries once more before falling back unpinned.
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
            let Some(node) = self.select_room_node(room_id, &excluded, attempt > 0).await else {
                break;
            };
            let target_url = url_with_node(base_url, &node);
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
                        node = %node,
                        status = %response.status(),
                        "liveman node rejected pinned placement; switching room node"
                    );
                    self.mark_node_unavailable(room_id, &node).await;
                    excluded.insert(node);
                }
                Ok(response) => return Ok(response),
                Err(error) => return Err(error),
            }
        }
        build_request(base_url).send().await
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

        // Same room sticks to one preferred node; second room lands on the other healthy node.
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
        cluster.release_room("room-1").await;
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

    #[tokio::test]
    async fn deprioritizes_subscriber_drained_nodes_until_needed() {
        let reject_b = Arc::new(AtomicBool::new(false));
        let reject_b_route = reject_b.clone();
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
                        ]))
                    }),
                )
                .route(
                    "/api/nodes/{alias}/policy",
                    get(|Path(alias): Path<String>| async move {
                        if alias == "node-a" {
                            Json(json!({ "pubMax": 4, "subMax": 0 }))
                        } else {
                            Json(json!({ "pubMax": 4, "subMax": null }))
                        }
                    }),
                )
                .route(
                    "/whip/{stream}",
                    post(move |Query(query): Query<HashMap<String, String>>| {
                        let reject_b = reject_b_route.clone();
                        let seen = seen_route.clone();
                        async move {
                            let node = query.get("nodes").cloned();
                            seen.lock().unwrap().push(node.clone());
                            if node.as_deref() == Some("node-b") && reject_b.load(Ordering::SeqCst)
                            {
                                return AxumStatus::SERVICE_UNAVAILABLE.into_response();
                            }
                            AxumStatus::CREATED.into_response()
                        }
                    }),
                ),
        )
        .await;

        let http = reqwest::Client::new();
        let cluster = MediaCluster::new(http.clone(), &server.origin, "");

        cluster
            .send_room_pinned("room-1", &format!("{}/whip/s1", server.origin), |url| {
                http.post(url)
            })
            .await
            .unwrap();
        cluster
            .send_room_pinned("room-2", &format!("{}/whip/s2", server.origin), |url| {
                http.post(url)
            })
            .await
            .unwrap();

        reject_b.store(true, Ordering::SeqCst);
        cluster
            .send_room_pinned("room-3", &format!("{}/whip/s3", server.origin), |url| {
                http.post(url)
            })
            .await
            .unwrap();

        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                Some("node-b".to_string()),
                Some("node-b".to_string()),
                Some("node-b".to_string()),
                Some("node-a".to_string()),
            ]
        );
    }

    #[tokio::test]
    async fn transient_refresh_failure_preserves_known_cluster_topology() {
        let fail = Arc::new(AtomicBool::new(false));
        let fail_route = fail.clone();
        let probes = Arc::new(AtomicUsize::new(0));
        let probes_route = probes.clone();
        let seen = Arc::new(Mutex::new(Vec::<Option<String>>::new()));
        let seen_route = seen.clone();
        let server = serve(
            Router::new()
                .route(
                    "/api/nodes/",
                    get(move || {
                        let fail = fail_route.clone();
                        let probes = probes_route.clone();
                        async move {
                            probes.fetch_add(1, Ordering::SeqCst);
                            if fail.load(Ordering::SeqCst) {
                                return AxumStatus::SERVICE_UNAVAILABLE.into_response();
                            }
                            Json(json!([
                                { "alias": "node-a", "status": "running" },
                                { "alias": "node-b", "status": "running" },
                            ]))
                            .into_response()
                        }
                    }),
                )
                .route(
                    "/api/nodes/{alias}/policy",
                    get(|| async { Json(json!({ "pubMax": 4, "subMax": null })) }),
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
            .send_room_pinned("room-1", &format!("{}/whip/s1", server.origin), |url| {
                http.post(url)
            })
            .await
            .unwrap();
        assert_eq!(probes.load(Ordering::SeqCst), 1);

        fail.store(true, Ordering::SeqCst);
        {
            let mut state = cluster.inner.state.lock().unwrap();
            if let Topology::Cluster { refresh_after, .. } = &mut state.topology {
                *refresh_after = Instant::now() - Duration::from_millis(1);
            }
        }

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

        assert_eq!(probes.load(Ordering::SeqCst), 2);
        assert_eq!(
            *seen.lock().unwrap(),
            vec![
                Some("node-a".to_string()),
                Some("node-a".to_string()),
                Some("node-b".to_string()),
            ]
        );
    }
}
