use std::collections::{HashMap, HashSet};
use std::sync::{
    atomic::{AtomicBool, AtomicUsize, Ordering},
    Arc, Mutex,
};
use std::time::Duration;

use axum::{
    body::Bytes,
    extract::{OriginalUri, Path, Query, State},
    http::{header, HeaderMap, HeaderValue, Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{any, get, patch, post},
    Json, Router,
};
use serde_json::{json, Value};

use super::admin::{admin_login_token, TEST_ADMIN_PASSWORD, TEST_ADMIN_USER};
use super::*;

#[derive(Clone)]
struct MockNode {
    alias: String,
    status: String,
    pub_max: Option<u16>,
    sub_max: Option<u16>,
    active_pubs: usize,
}

type NodeCallLog = Arc<Mutex<Vec<(String, Option<String>)>>>;

#[derive(Clone, Default)]
struct MockLivemanState {
    nodes: Arc<Mutex<Vec<MockNode>>>,
    whip_calls: NodeCallLog,
    whep_calls: NodeCallLog,
    stream_creates: NodeCallLog,
    cable_injects: Arc<Mutex<Vec<String>>>,
    session_calls: Arc<Mutex<Vec<(String, String)>>>,
    record_starts: Arc<Mutex<Vec<String>>>,
    record_stops: Arc<Mutex<Vec<String>>>,
    index_ops: Arc<Mutex<Vec<String>>>,
    created_streams: Arc<Mutex<HashSet<String>>>,
    objects: Arc<Mutex<HashMap<String, Vec<u8>>>>,
    next_id: Arc<AtomicUsize>,
    block_next_delete: Arc<AtomicBool>,
    delete_started: Arc<AtomicBool>,
    delete_release: Arc<tokio::sync::Notify>,
}

impl MockLivemanState {
    fn new(nodes: Vec<MockNode>) -> Self {
        Self {
            nodes: Arc::new(Mutex::new(nodes)),
            ..Default::default()
        }
    }
}

fn mock_liveman_router(state: MockLivemanState) -> Router {
    Router::new()
        .route("/api/nodes/", get(list_nodes))
        .route("/api/nodes/{alias}/policy", get(node_policy))
        .route("/whip/{stream}", post(whip_publish))
        .route("/whep/{stream}", post(whep_subscribe))
        .route("/api/whep/{alias}/{stream}", post(pinned_whep_subscribe))
        .route("/session/{*rest}", any(session_op))
        .route("/api/streams/{stream}", post(create_stream))
        .route(
            "/api/streams/{stream}/cables/{label}/messages",
            post(cable_inject),
        )
        .route("/api/playback", get(|| async { Json(json!([])) }))
        .route(
            "/api/record/{stream}",
            post(record_start).delete(record_stop),
        )
        .route("/api/record/object/{*path}", get(record_object))
        .route(
            "/api/recordings",
            patch(recordings_index).delete(recordings_index),
        )
        .with_state(state)
}

async fn list_nodes(State(state): State<MockLivemanState>) -> Response {
    let body: Vec<Value> = state
        .nodes
        .lock()
        .unwrap()
        .iter()
        .map(|node| {
            json!({
                "alias": node.alias,
                "url": format!("http://{}.internal:7777", node.alias),
                "status": node.status,
                "duration": "1ms",
            })
        })
        .collect();
    Json(body).into_response()
}

async fn node_policy(State(state): State<MockLivemanState>, Path(alias): Path<String>) -> Response {
    let nodes = state.nodes.lock().unwrap();
    let Some(node) = nodes.iter().find(|n| n.alias == alias) else {
        return StatusCode::UNPROCESSABLE_ENTITY.into_response();
    };
    Json(json!({ "pubMax": node.pub_max, "subMax": node.sub_max })).into_response()
}

async fn whip_publish(
    State(state): State<MockLivemanState>,
    Path(stream): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let requested = query
        .get("nodes")
        .or_else(|| query.get("nodes[0]"))
        .cloned();
    state
        .whip_calls
        .lock()
        .unwrap()
        .push((stream.clone(), requested.clone()));
    let mut nodes = state.nodes.lock().unwrap();
    if let Some(alias) = requested {
        let Some(node) = nodes.iter_mut().find(|n| n.alias == alias) else {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                "requested media node does not exist",
            )
                .into_response();
        };
        if node.status != "running" {
            return (StatusCode::BAD_GATEWAY, "requested media node is unhealthy").into_response();
        }
        if node
            .pub_max
            .is_some_and(|max| node.active_pubs >= max as usize)
        {
            return (StatusCode::SERVICE_UNAVAILABLE, "no available node").into_response();
        }
        node.active_pubs += 1;
    } else {
        // Unpinned publish succeeds even if existing pinned nodes were full/stopped.
    }
    let id = state.next_id.fetch_add(1, Ordering::SeqCst);
    let location = format!("/liveman/session/{stream}/whip-{id}");
    (
        StatusCode::CREATED,
        [(header::LOCATION, HeaderValue::from_str(&location).unwrap())],
        "answer",
    )
        .into_response()
}

async fn whep_subscribe(
    State(state): State<MockLivemanState>,
    Path(stream): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    state.whep_calls.lock().unwrap().push((
        stream.clone(),
        query
            .get("nodes")
            .or_else(|| query.get("nodes[0]"))
            .cloned(),
    ));
    if stream.ends_with("-events") && !state.created_streams.lock().unwrap().contains(&stream) {
        return StatusCode::NOT_FOUND.into_response();
    }
    whep_created(state, stream)
}

async fn pinned_whep_subscribe(
    State(state): State<MockLivemanState>,
    Path((alias, stream)): Path<(String, String)>,
) -> Response {
    {
        let nodes = state.nodes.lock().unwrap();
        let Some(node) = nodes.iter().find(|node| node.alias == alias) else {
            return StatusCode::UNPROCESSABLE_ENTITY.into_response();
        };
        if node.status != "running" {
            return StatusCode::BAD_GATEWAY.into_response();
        }
    }
    state.created_streams.lock().unwrap().insert(stream.clone());
    state
        .whep_calls
        .lock()
        .unwrap()
        .push((stream.clone(), Some(alias)));
    whep_created(state, stream)
}

fn whep_created(state: MockLivemanState, stream: String) -> Response {
    let id = state.next_id.fetch_add(1, Ordering::SeqCst);
    let location = format!("/liveman/session/{stream}/whep-{id}");
    let layer_link = format!(
        "</liveman/session/{stream}/whep-{id}/layer>; rel=\"urn:ietf:params:whep:ext:core:layer\""
    );
    let mut headers = HeaderMap::new();
    headers.insert(header::LOCATION, HeaderValue::from_str(&location).unwrap());
    headers.append(header::LINK, HeaderValue::from_str(&layer_link).unwrap());
    headers.append(
        header::LINK,
        HeaderValue::from_static("<stun:stun.example:3478>; rel=\"ice-server\""),
    );
    (StatusCode::CREATED, headers, "answer").into_response()
}

async fn session_op(
    State(state): State<MockLivemanState>,
    method: Method,
    OriginalUri(uri): OriginalUri,
) -> StatusCode {
    if method == Method::DELETE && state.block_next_delete.swap(false, Ordering::SeqCst) {
        state.delete_started.store(true, Ordering::SeqCst);
        state.delete_release.notified().await;
    }
    state
        .session_calls
        .lock()
        .unwrap()
        .push((method.to_string(), uri.path().to_string()));
    StatusCode::NO_CONTENT
}

async fn create_stream(
    State(state): State<MockLivemanState>,
    Path(stream): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> Response {
    let requested = query
        .get("nodes")
        .or_else(|| query.get("nodes[0]"))
        .cloned();
    state
        .stream_creates
        .lock()
        .unwrap()
        .push((stream.clone(), requested.clone()));
    if state.created_streams.lock().unwrap().contains(&stream) {
        return StatusCode::CONFLICT.into_response();
    }
    let has_capacity = state.nodes.lock().unwrap().iter().any(|node| {
        node.status == "running"
            && requested.as_ref().is_none_or(|alias| alias == &node.alias)
            && node
                .pub_max
                .is_none_or(|max| node.active_pubs < max as usize)
    });
    if !has_capacity {
        return StatusCode::SERVICE_UNAVAILABLE.into_response();
    }
    state.created_streams.lock().unwrap().insert(stream);
    StatusCode::NO_CONTENT.into_response()
}

async fn cable_inject(
    State(state): State<MockLivemanState>,
    Path((stream, label)): Path<(String, String)>,
    _body: Bytes,
) -> Response {
    if !state.created_streams.lock().unwrap().contains(&stream) {
        return StatusCode::NOT_FOUND.into_response();
    }
    state
        .cable_injects
        .lock()
        .unwrap()
        .push(format!("{stream}:{label}"));
    Json(json!({ "receivers": 1 })).into_response()
}

async fn record_start(
    State(state): State<MockLivemanState>,
    Path(stream): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let record_dir = body["base_dir"]
        .as_str()
        .map(str::to_string)
        .unwrap_or_else(|| format!("{stream}/1"));
    state.record_starts.lock().unwrap().push(stream.clone());
    state
        .objects
        .lock()
        .unwrap()
        .insert(format!("{record_dir}/manifest.mpd"), b"<MPD/>".to_vec());
    Json(json!({
        "id": stream,
        "record_id": "1",
        "record_dir": record_dir,
        "mpd_path": format!("{record_dir}/manifest.mpd"),
        "audio": body["audio"].as_bool().unwrap_or(false),
        "video": body["video"].as_bool().unwrap_or(false),
    }))
    .into_response()
}

async fn record_stop(
    State(state): State<MockLivemanState>,
    Path(stream): Path<String>,
) -> StatusCode {
    state.record_stops.lock().unwrap().push(stream);
    StatusCode::OK
}

async fn record_object(
    State(state): State<MockLivemanState>,
    Path(path): Path<String>,
) -> Response {
    match state.objects.lock().unwrap().get(&path) {
        Some(bytes) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/dash+xml")
            .body(axum::body::Body::from(bytes.clone()))
            .unwrap(),
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn recordings_index(
    State(state): State<MockLivemanState>,
    method: Method,
    Json(body): Json<Value>,
) -> Response {
    state
        .index_ops
        .lock()
        .unwrap()
        .push(format!("{method} {body}"));
    Json(json!({ "acked": 1, "deleted": 1 })).into_response()
}

async fn spawn_cluster_app(
    liveman_url: &str,
    events_cable: bool,
    with_admin: bool,
) -> (TestServer, AppState) {
    let mut cfg = test_config(liveman_url);
    cfg.events_cable = events_cable;
    if with_admin {
        cfg.admin_user = Some(TEST_ADMIN_USER.to_string());
        cfg.admin_password = Some(TEST_ADMIN_PASSWORD.to_string());
    }
    let state = AppState::new(Arc::new(Store::memory()), crate::events::new_bus(), cfg);
    let server = serve(router(state.clone())).await;
    (server, state)
}

#[tokio::test]
async fn same_room_publishers_colocate_and_distinct_rooms_spread_across_nodes() {
    let liveman_state = MockLivemanState::new(vec![
        MockNode {
            alias: "node-a".into(),
            status: "running".into(),
            pub_max: Some(10),
            sub_max: None,
            active_pubs: 0,
        },
        MockNode {
            alias: "node-b".into(),
            status: "running".into(),
            pub_max: Some(10),
            sub_max: None,
            active_pubs: 0,
        },
    ]);
    let liveman = serve(mock_liveman_router(liveman_state.clone())).await;
    let (server, state) = spawn_cluster_app(&liveman.origin, false, false).await;
    let client = reqwest::Client::new();

    let owner1 = new_user(&client, &server).await;
    let guest1 = new_user(&client, &server).await;
    let owner2 = new_user(&client, &server).await;

    let room1 = new_room(&client, &server, &owner1).await;
    let s1 = join(&client, &server, &room1, &owner1).await;
    let s2 = join(&client, &server, &room1, &guest1).await;
    let room2 = new_room(&client, &server, &owner2).await;
    let s3 = join(&client, &server, &room2, &owner2).await;

    // Client-supplied query params (including indexed serde_html_form keys) must be dropped on WHIP and WHEP.
    let res = bearer(
        client.post(format!(
            "{}/whip/{s1}?nodes=evil&nodes[0]=evil",
            server.origin
        )),
        &owner1,
    )
    .body("offer")
    .send()
    .await
    .unwrap();
    assert_eq!(res.status(), ReqwestStatus::CREATED);
    assert_eq!(
        res.headers()[header::LOCATION.as_str()].to_str().unwrap(),
        format!("/session/{s1}/whip-0")
    );

    let res = bearer(client.post(format!("{}/whip/{s2}", server.origin)), &guest1)
        .body("offer")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), ReqwestStatus::CREATED);

    let res = bearer(client.post(format!("{}/whip/{s3}", server.origin)), &owner2)
        .body("offer")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), ReqwestStatus::CREATED);

    assert_eq!(
        *liveman_state.whip_calls.lock().unwrap(),
        vec![
            (s1.clone(), Some("node-a".into())),
            (s2.clone(), Some("node-a".into())),
            (s3.clone(), Some("node-b".into())),
        ]
    );

    // WHEP stays unpinned, rewrites mounted Location + layer Link, preserves ice-server Link.
    let whep = bearer(
        client.post(format!("{}/whep/{s1}?nodes[0]=evil", server.origin)),
        &guest1,
    )
    .body("offer")
    .send()
    .await
    .unwrap();
    assert_eq!(whep.status(), ReqwestStatus::CREATED);
    let session_loc = whep.headers()[header::LOCATION.as_str()]
        .to_str()
        .unwrap()
        .to_string();
    assert_eq!(session_loc, format!("/session/{s1}/whep-3"));
    let links: Vec<&str> = whep
        .headers()
        .get_all(header::LINK.as_str())
        .iter()
        .filter_map(|v| v.to_str().ok())
        .collect();
    assert_eq!(
        links,
        vec![
            format!("</session/{s1}/whep-3/layer>; rel=\"urn:ietf:params:whep:ext:core:layer\""),
            "<stun:stun.example:3478>; rel=\"ice-server\"".to_string(),
        ]
    );
    assert_eq!(
        *liveman_state.whep_calls.lock().unwrap(),
        vec![(s1.clone(), None)]
    );

    // Layer operations must not drop the underlying session mapping.
    let layer_post = bearer(
        client.post(format!("{}{session_loc}/layer", server.origin)),
        &guest1,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(layer_post.status(), ReqwestStatus::NO_CONTENT);
    let layer_del = bearer(
        client.delete(format!("{}{session_loc}/layer", server.origin)),
        &guest1,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(layer_del.status(), ReqwestStatus::NO_CONTENT);
    let session_del = bearer(
        client.delete(format!("{}{session_loc}", server.origin)),
        &guest1,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(session_del.status(), ReqwestStatus::NO_CONTENT);

    // Ending room1 revokes its sessions and frees its room node assignment.
    let end = bearer(
        client.post(format!("{}/room/{room1}/end", server.origin)),
        &owner1,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(end.status(), ReqwestStatus::NO_CONTENT);
    let assigned = state.cluster.assigned_rooms();
    assert!(!assigned.contains(&room1));
    assert!(assigned.contains(&room2));

    let session_calls = liveman_state.session_calls.lock().unwrap().clone();
    assert!(session_calls.contains(&("DELETE".into(), format!("/session/{s1}/whip-0"))));
    assert!(session_calls.contains(&("DELETE".into(), format!("/session/{s2}/whip-1"))));
}

#[tokio::test]
async fn room_node_overflow_drain_and_failure_switch_seamlessly() {
    let liveman_state = MockLivemanState::new(vec![
        MockNode {
            alias: "node-a".into(),
            status: "running".into(),
            pub_max: Some(1),
            sub_max: None,
            active_pubs: 0,
        },
        MockNode {
            alias: "node-b".into(),
            status: "running".into(),
            pub_max: Some(5),
            sub_max: None,
            active_pubs: 0,
        },
        MockNode {
            alias: "node-c".into(),
            status: "stopped".into(),
            pub_max: Some(5),
            sub_max: None,
            active_pubs: 0,
        },
    ]);
    let liveman = serve(mock_liveman_router(liveman_state.clone())).await;
    let (server, _state) = spawn_cluster_app(&liveman.origin, false, false).await;
    let client = reqwest::Client::new();

    let owner = new_user(&client, &server).await;
    let u2 = new_user(&client, &server).await;
    let u3 = new_user(&client, &server).await;
    let u4 = new_user(&client, &server).await;
    let u5 = new_user(&client, &server).await;

    let room = new_room(&client, &server, &owner).await;
    let s1 = join(&client, &server, &room, &owner).await;
    let s2 = join(&client, &server, &room, &u2).await;
    let s3 = join(&client, &server, &room, &u3).await;
    let s4 = join(&client, &server, &room, &u4).await;
    let s5 = join(&client, &server, &room, &u5).await;

    // s1 lands on node-a (fills pub_max = 1).
    let res = bearer(client.post(format!("{}/whip/{s1}", server.origin)), &owner)
        .body("offer")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), ReqwestStatus::CREATED);

    // s2 hits node-a (503) and switches to node-b, which becomes the room node.
    let res = bearer(client.post(format!("{}/whip/{s2}", server.origin)), &u2)
        .body("offer")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), ReqwestStatus::CREATED);

    // s3 goes straight to node-b.
    let res = bearer(client.post(format!("{}/whip/{s3}", server.origin)), &u3)
        .body("offer")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), ReqwestStatus::CREATED);

    // Simulate node-b stopping and node-c coming online.
    {
        let mut nodes = liveman_state.nodes.lock().unwrap();
        nodes[1].status = "stopped".into();
        nodes[2].status = "running".into();
    }
    // s4 hits stopped node-b (502), refreshes topology, and rotates to node-c.
    let res = bearer(client.post(format!("{}/whip/{s4}", server.origin)), &u4)
        .body("offer")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), ReqwestStatus::CREATED);

    // Drain node-c as well: pinned retries fail and unpinned fallback succeeds.
    {
        let mut nodes = liveman_state.nodes.lock().unwrap();
        nodes[2].pub_max = Some(0);
    }
    let res = bearer(client.post(format!("{}/whip/{s5}", server.origin)), &u5)
        .body("offer")
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), ReqwestStatus::CREATED);

    let calls = liveman_state.whip_calls.lock().unwrap().clone();
    assert_eq!(
        calls,
        vec![
            (s1, Some("node-a".into())),
            (s2.clone(), Some("node-a".into())),
            (s2, Some("node-b".into())),
            (s3, Some("node-b".into())),
            (s4.clone(), Some("node-b".into())),
            (s4, Some("node-c".into())),
            (s5.clone(), Some("node-c".into())),
            // node-a was quarantined earlier, not stopped/drained, so refresh retries it once before unpinned fallback.
            (s5.clone(), Some("node-a".into())),
            (s5, None),
        ]
    );
}

#[tokio::test]
async fn events_cable_and_recording_work_through_liveman_cluster() {
    let liveman_state = MockLivemanState::new(vec![MockNode {
        alias: "node-a".into(),
        status: "running".into(),
        pub_max: Some(10),
        sub_max: None,
        active_pubs: 0,
    }]);
    let liveman = serve(mock_liveman_router(liveman_state.clone())).await;
    let (server, state) = spawn_cluster_app(&liveman.origin, true, true).await;
    let client = reqwest::Client::new();

    let owner = new_user(&client, &server).await;
    let room = new_room(&client, &server, &owner).await;
    let stream_id = join(&client, &server, &room, &owner).await;

    let whip = bearer(
        client.post(format!("{}/whip/{stream_id}", server.origin)),
        &owner,
    )
    .body("offer")
    .send()
    .await
    .unwrap();
    assert_eq!(whip.status(), ReqwestStatus::CREATED);

    let chat = bearer(
        client.post(format!("{}/room/{room}/message", server.origin)),
        &owner,
    )
    .json(&json!({ "content": "hello cluster" }))
    .send()
    .await
    .unwrap();
    assert_eq!(chat.status(), ReqwestStatus::CREATED);

    let events_stream = crate::cable::events_stream_id(&room);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if !liveman_state.cable_injects.lock().unwrap().is_empty() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("timed out waiting for cable inject");
    assert_eq!(
        *liveman_state.stream_creates.lock().unwrap(),
        vec![(events_stream.clone(), Some("node-a".into()))]
    );
    assert!(liveman_state
        .cable_injects
        .lock()
        .unwrap()
        .iter()
        .any(|entry| entry == &format!("{events_stream}:events")));

    // Start recording and confirm record_dir is persisted.
    let start_rec = bearer(
        client.post(format!("{}/room/{room}/recording", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(start_rec.status(), ReqwestStatus::OK);
    assert_eq!(
        *liveman_state.record_starts.lock().unwrap(),
        vec![stream_id.clone()]
    );

    let end = bearer(
        client.post(format!("{}/room/{room}/end", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap();
    assert_eq!(end.status(), ReqwestStatus::NO_CONTENT);
    assert_eq!(
        *liveman_state.record_stops.lock().unwrap(),
        vec![stream_id.clone()]
    );
    assert!(!state.cluster.assigned_rooms().contains(&room));

    let records = bearer(
        client.get(format!("{}/room/{room}/records", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap()
    .json::<Value>()
    .await
    .unwrap();
    let meeting_no = records[0]["meetingNo"].as_str().unwrap().to_string();
    let record_dir = records[0]["recordings"][0]["recordDir"]
        .as_str()
        .unwrap()
        .to_string();

    let ticket = bearer(
        client.post(format!(
            "{}/room/{room}/records/{meeting_no}/playback/ticket",
            server.origin
        )),
        &owner,
    )
    .send()
    .await
    .unwrap()
    .json::<Value>()
    .await
    .unwrap()["ticket"]
        .as_str()
        .unwrap()
        .to_string();
    let manifest = client
        .get(format!(
            "{}/room/{room}/records/{meeting_no}/playback/{record_dir}/manifest.mpd?ticket={ticket}",
            server.origin
        ))
        .send()
        .await
        .unwrap();
    assert_eq!(manifest.status(), ReqwestStatus::OK);
    assert_eq!(manifest.text().await.unwrap(), "<MPD/>");

    let admin_token = admin_login_token(&client, &server).await;
    let deleted = client
        .delete(format!(
            "{}/api/admin/records/{meeting_no}/recordings/{record_dir}",
            server.origin
        ))
        .bearer_auth(&admin_token)
        .send()
        .await
        .unwrap();
    assert_eq!(deleted.status(), ReqwestStatus::NO_CONTENT);
    let ops = liveman_state.index_ops.lock().unwrap().clone();
    assert!(ops.iter().any(|op| op.starts_with("PATCH ")));
    assert!(ops.iter().any(|op| op.starts_with("DELETE ")));
}

#[tokio::test]
async fn end_cleanup_does_not_release_reopened_room_node() {
    let liveman_state = MockLivemanState::new(vec![
        MockNode {
            alias: "node-a".into(),
            status: "running".into(),
            pub_max: Some(10),
            sub_max: None,
            active_pubs: 0,
        },
        MockNode {
            alias: "node-b".into(),
            status: "running".into(),
            pub_max: Some(10),
            sub_max: None,
            active_pubs: 0,
        },
    ]);
    let liveman = serve(mock_liveman_router(liveman_state.clone())).await;
    let (server, _state) = spawn_cluster_app(&liveman.origin, false, false).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let guest = new_user(&client, &server).await;
    let room = new_room(&client, &server, &owner).await;

    let old_stream = join(&client, &server, &room, &owner).await;
    let old_publish = bearer(
        client.post(format!("{}/whip/{old_stream}", server.origin)),
        &owner,
    )
    .body("offer")
    .send()
    .await
    .unwrap();
    assert_eq!(old_publish.status(), ReqwestStatus::CREATED);

    liveman_state
        .block_next_delete
        .store(true, Ordering::SeqCst);
    let end_client = client.clone();
    let end_origin = server.origin.clone();
    let end_room = room.clone();
    let end_token = owner.token.clone();
    let end_task = tokio::spawn(async move {
        end_client
            .post(format!("{end_origin}/room/{end_room}/end"))
            .bearer_auth(end_token)
            .send()
            .await
            .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !liveman_state.delete_started.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let first_new_stream = join(&client, &server, &room, &owner).await;
    let first_new_publish = bearer(
        client.post(format!("{}/whip/{first_new_stream}", server.origin)),
        &owner,
    )
    .body("offer")
    .send()
    .await
    .unwrap();
    assert_eq!(first_new_publish.status(), ReqwestStatus::CREATED);

    liveman_state.delete_release.notify_one();
    let end_response = tokio::time::timeout(Duration::from_secs(5), end_task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(end_response.status(), ReqwestStatus::NO_CONTENT);

    let second_new_stream = join(&client, &server, &room, &guest).await;
    let second_new_publish = bearer(
        client.post(format!("{}/whip/{second_new_stream}", server.origin)),
        &guest,
    )
    .body("offer")
    .send()
    .await
    .unwrap();
    assert_eq!(second_new_publish.status(), ReqwestStatus::CREATED);

    let calls = liveman_state.whip_calls.lock().unwrap().clone();
    let new_calls: Vec<_> = calls
        .into_iter()
        .filter(|(stream, _)| stream == &first_new_stream || stream == &second_new_stream)
        .collect();
    assert_eq!(new_calls.len(), 2);
    assert_eq!(new_calls[0].0, first_new_stream);
    assert_eq!(new_calls[1].0, second_new_stream);
    assert!(new_calls[0].1.is_some());
    assert_eq!(new_calls[0].1, new_calls[1].1);
}

async fn events_status_with_full_publish_capacity(
    sub_max: Option<u16>,
) -> (ReqwestStatus, Vec<(String, Option<String>)>) {
    let liveman_state = MockLivemanState::new(vec![MockNode {
        alias: "node-a".into(),
        status: "running".into(),
        pub_max: Some(1),
        sub_max,
        active_pubs: 0,
    }]);
    let liveman = serve(mock_liveman_router(liveman_state.clone())).await;
    let (server, state) = spawn_cluster_app(&liveman.origin, true, false).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let room = new_room(&client, &server, &owner).await;
    let stream = state
        .store
        .join(&room, &owner.stream_id, None, None)
        .await
        .unwrap()
        .value
        .stream_id;

    let publish = bearer(
        client.post(format!("{}/whip/{stream}", server.origin)),
        &owner,
    )
    .body("offer")
    .send()
    .await
    .unwrap();
    assert_eq!(publish.status(), ReqwestStatus::CREATED);

    let events = bearer(
        client.post(format!("{}/whep/{room}-events", server.origin)),
        &owner,
    )
    .body("offer")
    .send()
    .await
    .unwrap();
    let status = events.status();
    let calls = liveman_state.whep_calls.lock().unwrap().clone();
    (status, calls)
}

#[tokio::test]
async fn events_whep_recovers_when_publish_capacity_is_full() {
    let (status, calls) = events_status_with_full_publish_capacity(None).await;
    assert_eq!(status, ReqwestStatus::CREATED);
    let nodes: Vec<_> = calls.into_iter().map(|(_, node)| node).collect();
    assert_eq!(nodes, vec![None, Some("node-a".into())]);
}

#[tokio::test]
async fn events_whep_recovery_respects_subscriber_drain() {
    let (status, calls) = events_status_with_full_publish_capacity(Some(0)).await;
    assert_eq!(status, ReqwestStatus::NOT_FOUND);
    let nodes: Vec<_> = calls.into_iter().map(|(_, node)| node).collect();
    assert_eq!(nodes, vec![None]);
}

#[tokio::test]
async fn events_whep_skips_subscriber_drained_node_and_preserves_room_node_under_cluster_full_pub_max(
) {
    // Case A: assigned room node becomes sub_max=0 while sibling node is pub_max full.
    let liveman_a = MockLivemanState::new(vec![
        MockNode {
            alias: "node-a".into(),
            status: "running".into(),
            pub_max: Some(1),
            sub_max: None,
            active_pubs: 0,
        },
        MockNode {
            alias: "node-b".into(),
            status: "running".into(),
            pub_max: Some(1),
            sub_max: None,
            active_pubs: 0,
        },
    ]);
    let server_a = serve(mock_liveman_router(liveman_a.clone())).await;
    let (woom_a, state_a) = spawn_cluster_app(&server_a.origin, true, false).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &woom_a).await;
    let room = new_room(&client, &woom_a, &owner).await;
    let stream = state_a
        .store
        .join(&room, &owner.stream_id, None, None)
        .await
        .unwrap()
        .value
        .stream_id;

    let whip = bearer(
        client.post(format!("{}/whip/{stream}", woom_a.origin)),
        &owner,
    )
    .body("offer")
    .send()
    .await
    .unwrap();
    assert_eq!(whip.status(), ReqwestStatus::CREATED);
    assert_eq!(
        liveman_a.whip_calls.lock().unwrap()[0].1.as_deref(),
        Some("node-a")
    );

    {
        let mut nodes = liveman_a.nodes.lock().unwrap();
        nodes[0].sub_max = Some(0);
        nodes[1].active_pubs = 1;
    }
    let events = bearer(
        client.post(format!("{}/whep/{room}-events", woom_a.origin)),
        &owner,
    )
    .body("offer")
    .send()
    .await
    .unwrap();
    assert_eq!(events.status(), ReqwestStatus::CREATED);
    assert_eq!(
        liveman_a
            .whep_calls
            .lock()
            .unwrap()
            .iter()
            .map(|(_, node)| node.clone())
            .collect::<Vec<_>>(),
        vec![None, Some("node-b".into())]
    );

    // Case B: both nodes at pub_max full; ensure_events_stream 503s must keep room1 assigned to node-a.
    let liveman_b = MockLivemanState::new(vec![
        MockNode {
            alias: "node-a".into(),
            status: "running".into(),
            pub_max: Some(1),
            sub_max: None,
            active_pubs: 0,
        },
        MockNode {
            alias: "node-b".into(),
            status: "running".into(),
            pub_max: Some(1),
            sub_max: None,
            active_pubs: 0,
        },
    ]);
    let server_b = serve(mock_liveman_router(liveman_b.clone())).await;
    let (woom_b, state_b) = spawn_cluster_app(&server_b.origin, true, false).await;
    let owner1 = new_user(&client, &woom_b).await;
    let owner2 = new_user(&client, &woom_b).await;
    let room1 = new_room(&client, &woom_b, &owner1).await;
    let room2 = new_room(&client, &woom_b, &owner2).await;
    let s1 = state_b
        .store
        .join(&room1, &owner1.stream_id, None, None)
        .await
        .unwrap()
        .value
        .stream_id;
    let s2 = state_b
        .store
        .join(&room2, &owner2.stream_id, None, None)
        .await
        .unwrap()
        .value
        .stream_id;

    assert_eq!(
        bearer(client.post(format!("{}/whip/{s1}", woom_b.origin)), &owner1)
            .body("offer")
            .send()
            .await
            .unwrap()
            .status(),
        ReqwestStatus::CREATED
    );
    assert_eq!(
        bearer(client.post(format!("{}/whip/{s2}", woom_b.origin)), &owner2)
            .body("offer")
            .send()
            .await
            .unwrap()
            .status(),
        ReqwestStatus::CREATED
    );

    let events1 = bearer(
        client.post(format!("{}/whep/{room1}-events", woom_b.origin)),
        &owner1,
    )
    .body("offer")
    .send()
    .await
    .unwrap();
    assert_eq!(events1.status(), ReqwestStatus::CREATED);
    assert_eq!(
        liveman_b
            .stream_creates
            .lock()
            .unwrap()
            .iter()
            .map(|(_, node)| node.clone())
            .collect::<Vec<_>>(),
        vec![Some("node-a".into()), Some("node-b".into())]
    );
    assert_eq!(
        liveman_b
            .whep_calls
            .lock()
            .unwrap()
            .iter()
            .map(|(_, node)| node.clone())
            .collect::<Vec<_>>(),
        vec![None, Some("node-a".into())]
    );
}

#[tokio::test]
async fn leave_cleanup_does_not_release_rejoined_room_node() {
    let liveman_state = MockLivemanState::new(vec![
        MockNode {
            alias: "node-a".into(),
            status: "running".into(),
            pub_max: Some(10),
            sub_max: None,
            active_pubs: 0,
        },
        MockNode {
            alias: "node-b".into(),
            status: "running".into(),
            pub_max: Some(10),
            sub_max: None,
            active_pubs: 0,
        },
    ]);
    let liveman = serve(mock_liveman_router(liveman_state.clone())).await;
    let (server, _state) = spawn_cluster_app(&liveman.origin, false, false).await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let guest = new_user(&client, &server).await;
    let room = new_room(&client, &server, &owner).await;

    let old_stream = join(&client, &server, &room, &owner).await;
    let old_publish = bearer(
        client.post(format!("{}/whip/{old_stream}", server.origin)),
        &owner,
    )
    .body("offer")
    .send()
    .await
    .unwrap();
    assert_eq!(old_publish.status(), ReqwestStatus::CREATED);

    liveman_state
        .block_next_delete
        .store(true, Ordering::SeqCst);
    let leave_client = client.clone();
    let leave_origin = server.origin.clone();
    let leave_room = room.clone();
    let leave_token = owner.token.clone();
    let leave_task = tokio::spawn(async move {
        leave_client
            .post(format!("{leave_origin}/room/{leave_room}/leave"))
            .bearer_auth(leave_token)
            .send()
            .await
            .unwrap()
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !liveman_state.delete_started.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    let first_new_stream = join(&client, &server, &room, &owner).await;
    let first_new_publish = bearer(
        client.post(format!("{}/whip/{first_new_stream}", server.origin)),
        &owner,
    )
    .body("offer")
    .send()
    .await
    .unwrap();
    assert_eq!(first_new_publish.status(), ReqwestStatus::CREATED);

    liveman_state.delete_release.notify_one();
    let leave_response = tokio::time::timeout(Duration::from_secs(5), leave_task)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(leave_response.status(), ReqwestStatus::NO_CONTENT);

    let second_new_stream = join(&client, &server, &room, &guest).await;
    let second_new_publish = bearer(
        client.post(format!("{}/whip/{second_new_stream}", server.origin)),
        &guest,
    )
    .body("offer")
    .send()
    .await
    .unwrap();
    assert_eq!(second_new_publish.status(), ReqwestStatus::CREATED);

    let calls = liveman_state.whip_calls.lock().unwrap().clone();
    let new_calls: Vec<_> = calls
        .into_iter()
        .filter(|(stream, _)| stream == &first_new_stream || stream == &second_new_stream)
        .collect();
    assert_eq!(new_calls.len(), 2);
    assert_eq!(new_calls[0].0, first_new_stream);
    assert_eq!(new_calls[1].0, second_new_stream);
    assert!(new_calls[0].1.is_some());
    assert_eq!(new_calls[0].1, new_calls[1].1);
}
