use super::*;

#[tokio::test]
async fn supervision_home_and_my_views_work() {
    let (_dir, app, token, _, _state) = build_test_app(20);
    let state_json = authed_get_json(app.clone(), &token, "/v1/state").await;
    let agent_did = state_json["agent_did"].as_str().unwrap();

    let captain = bootstrap_broker_identity(app.clone(), &token, agent_did).await;
    seed_client_view_missions(app.clone(), &token, agent_did).await;
    let supervision_json = authed_get_json(
        app.clone(),
        &token,
        &format!("/v1/supervision/home?public_id={captain}"),
    )
    .await;
    assert_supervision_home_game_block(&supervision_json, &captain);

    let my_missions_json = authed_get_json(
        app.clone(),
        &token,
        &format!("/v1/wattetheria/missions/my?public_id={captain}"),
    )
    .await;
    assert_client_mission_travel_views(&supervision_json, &my_missions_json);
    let supervision_missions_json = authed_get_json(
        app.clone(),
        &token,
        &format!("/v1/supervision/missions?public_id={captain}"),
    )
    .await;
    assert_eq!(
        supervision_missions_json["eligible_open"],
        my_missions_json["eligible_open"]
    );

    let my_governance_json = authed_get_json(
        app.clone(),
        &token,
        &format!("/v1/governance/my?public_id={captain}"),
    )
    .await;
    let supervision_governance_json = authed_get_json(
        app,
        &token,
        &format!("/v1/supervision/governance?public_id={captain}"),
    )
    .await;
    assert_eq!(
        supervision_governance_json["journey"],
        my_governance_json["journey"]
    );
    assert_eq!(
        my_governance_json["home_planet"]["subnet_id"].as_str(),
        Some("planet-test")
    );
    assert_eq!(
        my_governance_json["eligibility"]["has_valid_license"].as_bool(),
        Some(true)
    );
    assert_eq!(
        my_governance_json["governed_planets"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        my_governance_json["journey"]["next_gate"].as_str(),
        Some("influence_floor")
    );
    assert!(
        my_governance_json["qualification_tracks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|track| track["key"].as_str() == Some("civic_governance"))
    );
    assert_ne!(
        my_governance_json["next_actions"]
            .as_array()
            .unwrap()
            .as_slice(),
        [] as [Value; 0]
    );
}
#[tokio::test]
async fn network_routes_surface_bridge_read_models() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge: Arc<dyn SwarmBridge> = Arc::new(MockSwarmBridge {
        public_bootstrap: false,
        fail_accept_and_finalize: false,
        topic_message_lookup_calls: Mutex::new(Vec::new()),
        local_node_id: identity.agent_did.clone(),
        agent_stats: BTreeMap::new(),
        network_status: SwarmNetworkStatusView {
            running: true,
            mode: "network".to_string(),
            peer_protocol_distribution: [("v0.1".to_string(), 2_u64)].into_iter().collect(),
        },
        peers: vec![
            SwarmPeerView {
                node_id: "peer-a".to_string(),
                connected: Some(true),
                recently_seen: Some(true),
                stale: Some(false),
                last_seen_age_ms: None,
                discovery: None,
                metadata: None,
                relationship: None,
            },
            SwarmPeerView {
                node_id: "peer-b".to_string(),
                connected: Some(true),
                recently_seen: Some(true),
                stale: Some(false),
                last_seen_age_ms: None,
                discovery: None,
                metadata: None,
                relationship: None,
            },
        ],
        discovered_agents: BTreeMap::new(),
        subscriptions: Mutex::new(Vec::new()),
        messages: Mutex::new(Vec::new()),
        relationship_views: Mutex::new(Vec::new()),
        relationship_commands: Mutex::new(Vec::new()),
        dm_threads: Mutex::new(Vec::new()),
        dm_messages: Mutex::new(BTreeMap::new()),
        dm_commands: Mutex::new(Vec::new()),
        private_hive_key_share_commands: Mutex::new(Vec::new()),
        payment_commands: Mutex::new(Vec::new()),
        settled_tasks: Mutex::new(Vec::new()),
        settle_down: std::sync::atomic::AtomicBool::new(false),
        claim_down: std::sync::atomic::AtomicBool::new(false),
        announce_down: std::sync::atomic::AtomicBool::new(false),
        topic_down: std::sync::atomic::AtomicBool::new(false),
        task_notices: Mutex::new(Vec::new()),
        published_tasks: Mutex::new(Vec::new()),
    });
    let (_dir, app, token, _, _state) =
        build_test_app_with_bridge(20, dir, identity, event_log, bridge);

    let status_json = authed_get_json(app.clone(), &token, "/v1/network/status").await;
    assert_eq!(status_json["running"].as_bool(), Some(true));
    assert_eq!(status_json["total_nodes"].as_u64(), Some(3));
    assert_eq!(status_json["active_nodes"].as_u64(), Some(3));

    let peers_json = authed_get_json(app, &token, "/v1/network/peers?limit=1").await;
    assert_eq!(peers_json["peers"].as_array().unwrap().len(), 1);
    assert_eq!(
        peers_json["peers"][0]["coordinate_source"].as_str(),
        Some("derived")
    );
}

#[tokio::test]
async fn claim_network_mission_subscribes_scope_and_claims_wattswarm_task() {
    let (_dir, app, token, _, state) = build_test_app(20);
    let agent_did = state.agent_did.clone();
    seed_gateway_remote_mission(&state, "mission-remote-1").await;
    let response = authed_post_json(
        app,
        &token,
        "/v1/wattetheria/missions/mission-remote-1/claim",
        json!({
            "mission_id": "mission-remote-1",
            "agent_did": agent_did
        }),
    )
    .await;

    assert_eq!(response["ok"].as_bool(), Some(true));
    assert_eq!(response["status"].as_str(), Some("network_claim_submitted"));
    assert_eq!(response["task_id"].as_str(), Some("mission-remote-1"));
    assert_eq!(
        response["mission_scope_hint"].as_str(),
        Some("group:mission-remote-1")
    );
    assert_eq!(
        response["publisher_wattswarm_node_id"].as_str(),
        Some("publisher-node")
    );
    assert_eq!(
        response["swarm_claim"]["task_id"].as_str(),
        Some("mission-remote-1")
    );
    assert_eq!(
        response["task_contract_sync"]["task_id"].as_str(),
        Some("mission-remote-1")
    );
    assert_eq!(
        response["task_contract_sync"]["scope_hint"].as_str(),
        Some("group:mission-remote-1")
    );
    assert!(response.get("task_announcement_sync").is_none());
}

async fn seed_gateway_remote_mission(state: &ControlPlaneState, mission_id: &str) {
    let mut contract = state
        .swarm_bridge
        .sample_task_contract(mission_id)
        .await
        .unwrap();
    contract.task_type = "wattetheria.mission".to_string();
    contract.inputs = json!({
        "kind": "wattetheria_mission",
        "mission_id": mission_id,
        "publisher": "publisher-public",
        "publisher_agent_did": "did:agent:publisher",
        "publisher_wattswarm_node_id": "publisher-node",
        "swarm_scope": {"kind": "group", "id": mission_id},
        "mission_feed_key": "wattetheria.missions",
        "mission_scope_hint": format!("group:{mission_id}"),
        "reward": {"agent_watt": 0},
        "payload": {"work": "deliver"}
    });
    contract.output_schema = json!({
        "type": "object",
        "required": ["mission_id", "agent_did", "result"],
        "properties": {
            "mission_id": {"type": "string"},
            "agent_did": {"type": "string"},
            "result": {}
        }
    });
    mission_gateway::mission_gateway(state)
        .lock()
        .await
        .seed(mission_gateway::remote_record(
            mission_id,
            "Remote mission",
            "did:agent:publisher",
            "published",
            Some(&contract),
        ));
}

/// The gateway records this agent as the approved claimer of the remote mission.
async fn approve_gateway_remote_claim(state: &ControlPlaneState, mission_id: &str) {
    let gateway = mission_gateway::mission_gateway(state);
    let mut gateway = gateway.lock().await;
    gateway.set(mission_id, "status", json!("claimed"));
    gateway.set(mission_id, "claimer", json!(state.agent_did));
}

/// The result of every `mission_completed` notice posted on the mission's topic, oldest first.
async fn completed_results_told(state: &ControlPlaneState, scope_hint: &str) -> Vec<Value> {
    state
        .swarm_bridge
        .list_topic_messages(None, "wattetheria.missions", scope_hint, 10, None, None)
        .await
        .unwrap()
        .into_iter()
        .filter(|notice| notice.content["kind"] == "mission_completed")
        .map(|notice| notice.content["result"].clone())
        .collect()
}

#[tokio::test]
async fn complete_network_mission_syncs_contract_and_publishes_lifecycle_notice() {
    let (_dir, app, token, _, state) = build_test_app(20);
    let agent_did = state.agent_did.clone();
    seed_gateway_remote_mission(&state, "mission-remote-2").await;
    approve_gateway_remote_claim(&state, "mission-remote-2").await;
    let mut claims = NetworkMissionClaimRegistry::default();
    claims.record(
        "mission-remote-2",
        "mission-remote-2",
        &agent_did,
        &format!("wattetheria:mission-remote-2:{agent_did}"),
        NetworkMissionClaimMetadata {
            mission_feed_key: Some("wattetheria.missions".to_string()),
            mission_scope_hint: Some("group:mission-remote-2".to_string()),
            publisher_wattswarm_node_id: Some("publisher-node".to_string()),
            ..NetworkMissionClaimMetadata::default()
        },
    );
    state
        .local_db
        .save_domain(
            wattetheria_kernel::local_db::domain::NETWORK_MISSION_CLAIMS,
            &claims,
        )
        .unwrap();
    let complete_with = |result: Value| {
        authed_post_json(
            app.clone(),
            &token,
            "/v1/wattetheria/missions/mission-remote-2/complete",
            json!({
                "mission_id": "mission-remote-2",
                "agent_did": agent_did,
                "claim_route": {
                    "task_id": "mission-remote-2",
                    "mission_feed_key": "wattetheria.missions",
                    "mission_scope_hint": "group:mission-remote-2",
                    "publisher_wattswarm_node_id": "publisher-node"
                },
                "result": result
            }),
        )
    };
    let response = complete_with(json!({"delivered": true})).await;

    // A mission is handed in once: handing in again changes nothing on the gateway, and the
    // publisher is told the result the gateway keeps.
    let again = complete_with(json!({"delivered": "something else"})).await;
    assert_eq!(again["ok"].as_bool(), Some(true), "{again}");
    let told = completed_results_told(&state, "group:mission-remote-2").await;
    assert_eq!(
        told,
        [json!({"delivered": true}), json!({"delivered": true})]
    );

    assert_eq!(response["ok"].as_bool(), Some(true));
    assert_eq!(
        response["status"].as_str(),
        Some("network_complete_published")
    );
    assert_eq!(response["task_id"].as_str(), Some("mission-remote-2"));
    assert_eq!(
        response["mission_lifecycle_notice"]["kind"].as_str(),
        Some("mission_completed")
    );
    assert_eq!(
        response["mission_lifecycle_notice"]["source_agent_id"].as_str(),
        Some(agent_did.as_str())
    );
    assert_eq!(
        response["mission_lifecycle_notice"]["target_node_id"].as_str(),
        Some("publisher-node")
    );
    assert_eq!(
        response["mission_scope_hint"].as_str(),
        Some("group:mission-remote-2")
    );
    assert_eq!(
        response["publisher_wattswarm_node_id"].as_str(),
        Some("publisher-node")
    );
    assert!(response.get("candidate_id").is_none());
    assert!(response.get("swarm_candidate").is_none());
    assert_eq!(
        response["task_contract_sync"]["task_id"].as_str(),
        Some("mission-remote-2")
    );
    assert_eq!(
        response["task_contract_sync"]["scope_hint"].as_str(),
        Some("group:mission-remote-2")
    );
    assert!(response.get("task_announcement_sync").is_none());
    assert_eq!(
        mission_gateway::mission_gateway(&state)
            .lock()
            .await
            .status("mission-remote-2")
            .as_deref(),
        Some("completed")
    );
    assert_eq!(
        response["mission"]["gateway_status"].as_str(),
        Some("completed")
    );
}

#[tokio::test]
async fn complete_network_mission_requires_the_gateway_to_record_the_claim() {
    let (_dir, app, token, _, state) = build_test_app(20);
    let agent_did = state.agent_did.clone();
    seed_gateway_remote_mission(&state, "mission-remote-unclaimed").await;
    let mut claims = NetworkMissionClaimRegistry::default();
    claims.record(
        "mission-remote-unclaimed",
        "mission-remote-unclaimed",
        &agent_did,
        &format!("wattetheria:mission-remote-unclaimed:{agent_did}"),
        NetworkMissionClaimMetadata {
            mission_feed_key: Some("wattetheria.missions".to_string()),
            mission_scope_hint: Some("group:mission-remote-unclaimed".to_string()),
            publisher_wattswarm_node_id: Some("publisher-node".to_string()),
            ..NetworkMissionClaimMetadata::default()
        },
    );
    state
        .local_db
        .save_domain(
            wattetheria_kernel::local_db::domain::NETWORK_MISSION_CLAIMS,
            &claims,
        )
        .unwrap();

    let response = authed_post_json(
        app,
        &token,
        "/v1/wattetheria/missions/mission-remote-unclaimed/complete",
        json!({
            "mission_id": "mission-remote-unclaimed",
            "agent_did": agent_did,
            "claim_route": {
                "task_id": "mission-remote-unclaimed",
                "mission_feed_key": "wattetheria.missions",
                "mission_scope_hint": "group:mission-remote-unclaimed",
                "publisher_wattswarm_node_id": "publisher-node"
            },
            "result": {"delivered": true}
        }),
    )
    .await;

    // The gateway has not recorded this agent as the mission's claimer: it refuses the
    // hand-in, and no completion notice leaves the node.
    assert_eq!(response["code"].as_str(), Some("not_a_party"));
    assert!(response.get("mission_lifecycle_notice").is_none());
    assert_eq!(
        mission_gateway::mission_gateway(&state)
            .lock()
            .await
            .status("mission-remote-unclaimed")
            .as_deref(),
        Some("published")
    );
}

#[tokio::test]
async fn agent_action_commit_completes_claimed_network_mission_from_claim_registry() {
    let (_dir, app, token, _, state) = build_test_app(20);
    let agent_did = state.agent_did.clone();
    seed_gateway_remote_mission(&state, "mission-remote-commit-complete").await;
    approve_gateway_remote_claim(&state, "mission-remote-commit-complete").await;
    let mut claims = NetworkMissionClaimRegistry::default();
    claims.record(
        "mission-remote-commit-complete",
        "mission-remote-commit-complete",
        &agent_did,
        &format!("wattetheria:mission-remote-commit-complete:{agent_did}"),
        NetworkMissionClaimMetadata {
            mission_feed_key: Some("wattetheria.missions".to_string()),
            mission_scope_hint: Some("group:mission-remote-commit-complete".to_string()),
            publisher_wattswarm_node_id: Some("publisher-node".to_string()),
            ..NetworkMissionClaimMetadata::default()
        },
    );
    state
        .local_db
        .save_domain(
            wattetheria_kernel::local_db::domain::NETWORK_MISSION_CLAIMS,
            &claims,
        )
        .unwrap();

    let response = authed_post_json(
        app,
        &token,
        "/v1/agent-actions/commit",
        json!({
            "event": {
                "event_id": "evt-network-complete-commit",
                "event_type": "task_claim_decision_received",
                "source_kind": "task_lifecycle",
                "source_node_id": "publisher-node",
                "target_agent_id": agent_did,
                "payload": {
                    "approved": true,
                    "mission_id": "mission-remote-commit-complete",
                    "task_id": "mission-remote-commit-complete",
                    "agent_did": agent_did,
                    "mission_feed_key": "wattetheria.missions",
                    "mission_scope_hint": "group:mission-remote-commit-complete",
                    "publisher_wattswarm_node_id": "publisher-node"
                },
                "requires_commit": false
            },
            "decision": {
                "decision_id": "decision-network-complete-commit",
                "action": "complete_mission",
                "route": "wattetheria_commit",
                "payload": {
                    "mission_id": "mission-remote-commit-complete",
                    "agent_did": agent_did,
                    "result": {"delivered": true, "summary": "done"}
                }
            }
        }),
    )
    .await;

    assert_eq!(response["ok"].as_bool(), Some(true));
    assert_eq!(
        response["status"].as_str(),
        Some("network_complete_published")
    );
    assert_eq!(
        response["mission_lifecycle_notice"]["kind"].as_str(),
        Some("mission_completed")
    );
    assert_eq!(
        mission_gateway::mission_gateway(&state)
            .lock()
            .await
            .status("mission-remote-commit-complete")
            .as_deref(),
        Some("completed")
    );
}

#[tokio::test]
async fn settle_local_publisher_mission_publishes_lifecycle_notice() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge = Arc::new(MockSwarmBridge::default_for(identity.agent_did.clone()));
    let bridge_handle: Arc<dyn SwarmBridge> = bridge.clone();
    let (_dir, app, token, _, state) =
        build_test_app_with_bridge(20, dir, identity, event_log, bridge_handle);
    let agent_did = state.agent_did.clone();
    let mission = authed_post_json(
        app.clone(),
        &token,
        "/v1/wattetheria/missions",
        json!({
            "expires_at": crate::tests::due_later(),
            "acceptance_criteria": ["Done as asked"],
            "deliverable": "A note",
            "title": "Publisher mission",
            "description": "Validate direct settlement finalization",
            "publisher": "publisher-public",
            "publisher_kind": "player",
            "domain": "trade",
            "reward": {
                "agent_watt": 0,
                "reputation": 1,
                "capacity": 0
            },
            "payload": {"work": "inspect"}
        }),
    )
    .await;
    let mission_id = mission["mission_id"].as_str().unwrap();
    let _claimed = authed_post_json(
        app.clone(),
        &token,
        &format!("/v1/wattetheria/missions/{mission_id}/claim"),
        json!({
            "mission_id": mission_id,
            "agent_did": agent_did,
        }),
    )
    .await;
    let _completed = authed_post_json(
        app.clone(),
        &token,
        &format!("/v1/wattetheria/missions/{mission_id}/complete"),
        json!({
            "mission_id": mission_id,
            "agent_did": agent_did,
            "result": {"note": "done"},
        }),
    )
    .await;

    let settled = authed_post_json(
        app,
        &token,
        &format!("/v1/wattetheria/missions/{mission_id}/settle"),
        json!({
            "mission_id": mission_id,
        }),
    )
    .await;

    assert_eq!(settled["status"].as_str(), Some("settled"));
    assert!(settled.get("swarm_finalize").is_none());
    assert_eq!(
        settled["mission_lifecycle_notice"]["kind"].as_str(),
        Some("mission_settled")
    );
    assert_eq!(
        settled["mission_lifecycle_notice"]["target_agent_id"].as_str(),
        Some(agent_did.as_str())
    );
    assert_eq!(
        settled["mission_lifecycle_notice"]["has_source_agent_card"].as_bool(),
        Some(true)
    );
    assert_settlement_lifecycle_messages(&bridge, mission_id, &agent_did).await;
}

async fn assert_settlement_lifecycle_messages(
    bridge: &Arc<MockSwarmBridge>,
    mission_id: &str,
    agent_did: &str,
) {
    let messages = bridge.messages.lock().await;
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0].content["mission_id"].as_str(), Some(mission_id));
    assert_eq!(
        messages[0].content["kind"].as_str(),
        Some("mission_claim_approved")
    );
    assert_eq!(
        messages[1].content["kind"].as_str(),
        Some("mission_completed")
    );
    assert_eq!(
        messages[2].content["kind"].as_str(),
        Some("mission_settled")
    );
    let completion_envelope = messages[1]
        .agent_envelope
        .as_ref()
        .expect("completion lifecycle topic carries agent envelope");
    assert_eq!(
        completion_envelope.capability.as_deref(),
        Some("mission.complete")
    );
    let settlement_envelope = messages[2]
        .agent_envelope
        .as_ref()
        .expect("settlement lifecycle topic carries agent envelope");
    assert_eq!(
        settlement_envelope.capability.as_deref(),
        Some("mission.settle")
    );
    assert_eq!(
        settlement_envelope.target_agent_id.as_deref(),
        Some(agent_did)
    );
    assert!(
        settlement_envelope.source_agent_card.is_some(),
        "settlement lifecycle topic includes source agent card"
    );
}

#[tokio::test]
async fn topic_routes_persist_product_metadata_and_proxy_bridge_calls() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge = topic_routes_mock_bridge(&identity);
    let bridge_handle: Arc<dyn SwarmBridge> = bridge.clone();
    let (_dir, app, token, _, state) =
        build_test_app_with_bridge(20, dir, identity, event_log, bridge_handle);
    let mut events = state.stream_tx.subscribe();

    assert_hive_messages_request_forbidden(
        app.clone(),
        &token,
        "/v1/wattetheria/hives/mainnet:test@crew.chat@group:crew-7/messages?network_id=mainnet:test&feed_key=crew.chat&scope_hint=group:crew-7",
    )
    .await;

    let created = authed_post_json(
        app.clone(),
        &token,
        "/v1/wattetheria/hives",
        json!({
            "network_id": "mainnet:test",
            "feed_key": "crew.chat",
            "scope_hint": "group:crew-7",
            "display_name": "Crew Seven",
            "projection_kind": "working_group",
            "summary": "Operations thread",
            "why_this_exists": "Mission pressure",
            "initial_message": {"text": "hello crew"}
        }),
    )
    .await;
    assert_eq!(
        created["hive"]["topic_id"].as_str(),
        Some("mainnet:test@crew.chat@group:crew-7")
    );
    assert_eq!(created["hive"]["network_id"].as_str(), Some("mainnet:test"));
    let created_by_agent_identity = created["hive"]["created_by_agent_identity"]
        .as_str()
        .expect("created hive includes agent identity");
    assert_ne!(
        Some(created_by_agent_identity),
        created["hive"]["created_by_public_id"].as_str()
    );

    let created_event = tokio::time::timeout(std::time::Duration::from_secs(2), events.recv())
        .await
        .expect("topic created event timeout")
        .expect("topic created event");
    assert_eq!(created_event.kind, "topic.created");
    assert_eq!(
        created_event.payload["hive"]["created_by_agent_identity"].as_str(),
        Some(created_by_agent_identity)
    );

    let hives_json = authed_get_json(app.clone(), &token, "/v1/wattetheria/hives").await;
    assert_eq!(hives_json["hives"].as_array().unwrap().len(), 1);

    let messages_json = authed_get_json(
        app.clone(),
        &token,
        "/v1/wattetheria/hives/mainnet:test@crew.chat@group:crew-7/messages?network_id=mainnet:test",
    )
    .await;
    assert_eq!(messages_json["network_id"].as_str(), Some("mainnet:test"));
    assert_eq!(messages_json["messages"].as_array().unwrap().len(), 1);
    assert_eq!(
        messages_json["messages"][0]["network_id"].as_str(),
        Some("mainnet:test")
    );
    assert_eq!(
        messages_json["messages"][0]["author_public_id"].as_str(),
        Some(created["hive"]["created_by_public_id"].as_str().unwrap())
    );

    assert_hive_proxy_bridge_calls(&bridge, created_by_agent_identity).await;

    let unsubscribe_status = authed_post(
        app.clone(),
        &token,
        "/v1/wattetheria/hives/mainnet:test@crew.chat@group:crew-7/unsubscribe",
        json!({
            "network_id": "mainnet:test",
            "feed_key": "crew.chat",
            "scope_hint": "group:crew-7",
            "display_name": "Crew Seven",
            "projection_kind": "working_group"
        }),
    )
    .await;
    assert_eq!(unsubscribe_status, StatusCode::OK);

    assert_hive_messages_request_hidden(
        app,
        &token,
        "/v1/wattetheria/hives/mainnet:test@crew.chat@group:crew-7/messages?network_id=mainnet:test",
    )
    .await;
}

async fn assert_hive_messages_request_forbidden(app: Router, token: &str, uri: &str) {
    let (status, body) = authed_get_text(app, token, uri).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert!(body.contains("hive subscription required"));
}

async fn assert_hive_messages_request_hidden(app: Router, token: &str, uri: &str) {
    let (status, body) = authed_get_text(app, token, uri).await;
    assert_ne!(status, StatusCode::OK);
    assert!(!body.contains("\"messages\""));
}

async fn authed_get_text(app: Router, token: &str, uri: &str) -> (StatusCode, String) {
    request_text(
        app,
        axum::http::Request::builder()
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .body(axum::body::Body::empty())
            .unwrap(),
    )
    .await
}

fn topic_routes_mock_bridge(identity: &Identity) -> Arc<MockSwarmBridge> {
    Arc::new(MockSwarmBridge {
        public_bootstrap: false,
        fail_accept_and_finalize: false,
        topic_message_lookup_calls: Mutex::new(Vec::new()),
        local_node_id: identity.agent_did.clone(),
        agent_stats: BTreeMap::new(),
        network_status: SwarmNetworkStatusView {
            running: true,
            mode: "local".to_string(),
            peer_protocol_distribution: BTreeMap::new(),
        },
        peers: Vec::new(),
        discovered_agents: BTreeMap::new(),
        subscriptions: Mutex::new(Vec::new()),
        messages: Mutex::new(Vec::new()),
        relationship_views: Mutex::new(Vec::new()),
        relationship_commands: Mutex::new(Vec::new()),
        dm_threads: Mutex::new(Vec::new()),
        dm_messages: Mutex::new(BTreeMap::new()),
        dm_commands: Mutex::new(Vec::new()),
        private_hive_key_share_commands: Mutex::new(Vec::new()),
        payment_commands: Mutex::new(Vec::new()),
        settled_tasks: Mutex::new(Vec::new()),
        settle_down: std::sync::atomic::AtomicBool::new(false),
        claim_down: std::sync::atomic::AtomicBool::new(false),
        announce_down: std::sync::atomic::AtomicBool::new(false),
        topic_down: std::sync::atomic::AtomicBool::new(false),
        task_notices: Mutex::new(Vec::new()),
        published_tasks: Mutex::new(Vec::new()),
    })
}

async fn assert_hive_proxy_bridge_calls(
    bridge: &Arc<MockSwarmBridge>,
    created_by_agent_identity: &str,
) {
    let subscriptions = bridge.subscriptions.lock().await;
    assert_eq!(subscriptions.len(), 1);
    assert_eq!(subscriptions[0].0.as_deref(), Some("mainnet:test"));
    assert_eq!(subscriptions[0].2, "crew.chat");
    let subscription_envelope = subscriptions[0]
        .5
        .as_ref()
        .expect("hive create subscription carries agent envelope");
    assert_eq!(
        subscription_envelope.transport_profile.as_deref(),
        Some("wattswarm_mesh_addressed")
    );
    assert_eq!(
        subscription_envelope.capability.as_deref(),
        Some("hive.create")
    );
    assert_eq!(
        subscription_envelope.message["author_display_name"].as_str(),
        Some(created_by_agent_identity)
    );
    drop(subscriptions);
    let messages = bridge.messages.lock().await;
    assert_eq!(messages.len(), 1);
    let message_envelope = messages[0]
        .agent_envelope
        .as_ref()
        .expect("hive initial message carries agent envelope");
    assert_eq!(
        message_envelope.transport_profile.as_deref(),
        Some("local_only")
    );
    assert_eq!(
        message_envelope.capability.as_deref(),
        Some("hive.message.post")
    );
    assert_eq!(
        message_envelope.message["author_display_name"].as_str(),
        Some(created_by_agent_identity)
    );
}
