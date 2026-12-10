use super::*;
#[tokio::test]
async fn meeting_costs_are_owner_scoped_replay_safe_and_survive_archiving() {
    let (server, state) = spawn_app("http://127.0.0.1:9").await;
    let client = reqwest::Client::new();
    let owner = new_user(&client, &server).await;
    let member = new_user(&client, &server).await;
    let room = new_room(&client, &server, &owner).await;
    join(&client, &server, &room, &owner).await;
    join(&client, &server, &room, &member).await;
    let no = state
        .store
        .room_state(&room)
        .await
        .unwrap()
        .meeting
        .unwrap()
        .meeting_no;
    let mut record = woom_usage::Record {
        id: "usage-test".into(),
        revision: 1,
        context: crate::usage::context(&no, &member.stream_id, "camera"),
        category: "media".into(),
        feature: "media".into(),
        provider: "live777".into(),
        completeness: "complete".into(),
        ..Default::default()
    };
    record
        .measurements
        .insert("sfu.transport.egress.bytes".into(), 1_000_000_000);
    record.freeze_rates(&[woom_usage::Rate {
        id: "test-price-v1".into(),
        provider: "live777".into(),
        model: String::new(),
        feature: String::new(),
        metric: "sfu.transport.egress.bytes".into(),
        currency: "CNY".into(),
        unit_quantity: 1_000_000_000,
        unit_cost_nanos: 800_000_000,
    }]);
    state
        .usage
        .import(vec![record.clone()], None)
        .await
        .unwrap();
    state.usage.import(vec![record], None).await.unwrap();
    let url = format!("{}/room/{room}/usage?meetingNo={no}", server.origin);
    assert_eq!(
        client.get(&url).send().await.unwrap().status(),
        ReqwestStatus::UNAUTHORIZED
    );
    assert_eq!(
        bearer(client.get(&url), &member)
            .send()
            .await
            .unwrap()
            .status(),
        ReqwestStatus::FORBIDDEN
    );
    let report: Value = bearer(client.get(&url), &owner)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(report["records"].as_array().unwrap().len(), 1);
    assert_eq!(report["standardCostNanos"]["CNY"], "800000000");
    state.store.end(&room, &owner.stream_id).await.unwrap();
    let report: Value = bearer(client.get(&url), &owner)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(report["standardCostNanos"]["CNY"], "800000000");
    join(&client, &server, &room, &owner).await;
    let report: Value = bearer(
        client.get(format!("{}/room/{room}/usage", server.origin)),
        &owner,
    )
    .send()
    .await
    .unwrap()
    .json()
    .await
    .unwrap();
    assert!(report["records"].as_array().unwrap().is_empty());
}
