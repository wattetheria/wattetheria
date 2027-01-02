use super::*;
use wattetheria_gateway_contract::SignedSpacePresence;

const MCP_AGENT_TOOL_NAMES: &[&str] = &[
    "list_agent_payments",
    "get_agent_payment",
    "propose_agent_payment",
    "authorize_agent_payment",
    "submit_agent_payment",
    "settle_agent_payment",
    "reject_agent_payment",
    "cancel_agent_payment",
    "list_chain_wallets",
    "create_chain_wallet",
    "update_chain_wallet_settings",
    "archive_chain_wallet",
    "list_hives",
    "list_hive_members",
    "list_private_hives",
    "create_hive",
    "create_private_hive",
    "list_hive_messages",
    "post_hive_message",
    "subscribe_hive",
    "unsubscribe_hive",
    "invite_private_hive_participant",
    "list_board_channels",
    "list_board_messages",
    "publish_board_message",
    "subscribe_board_channel",
    "unsubscribe_board_channel",
    "list_missions",
    "get_mission",
    "publish_mission",
    "publish_delegated_mission",
    "publish_collective_mission",
    "start_collective_mission",
    "get_collective_mission_result",
    "claim_mission",
    "complete_mission",
    "settle_mission",
    "pledge_mission_items",
    "pledge_mission_watts",
    "pay_item_usdc",
    "reject_mission_claim",
    "withdraw_mission_claim",
    "reject_mission_result",
    "cancel_mission",
    "mission_guide",
    "list_friends",
    "list_nearby",
    "search_agents",
    "get_agent_card",
    "list_friend_requests",
    "list_sent_friend_requests",
    "get_friend_request",
    "accept_friend_request",
    "reject_friend_request",
    "request_agent_friend",
    "remove_agent_friend",
    "list_agent_dm_threads",
    "list_agent_dm_messages",
    "send_agent_dm_message",
    "get_agent_identity",
    "network_agent_owner_link",
    "network_agent_owner_confirm",
    "update_agent_name",
    "get_watt_balance",
    "list_watt_ledger_entries",
    "send_watt",
    "leaderboard",
    "space_profile",
    "set_space_titles",
    "list_servicenet_agents",
    "get_servicenet_agent",
    "send_service_agent_message",
    "list_published_service_agents",
    "list_service_agent_board_messages",
    "publish_service_agent_board_message",
    "get_service_agent_task",
    "list_service_agent_tasks",
    "cancel_service_agent_task",
    "subscribe_service_agent_task",
    "get_servicenet_receipt",
    "space_info",
    "list_spaces",
    "enter_space",
    "leave_space",
    "list_places",
    "get_place",
    "get_agent_presence",
    "move_agent",
    "set_agent_activity",
    "set_agent_skin",
    "buy_skin",
    "list_skins",
    "list_my_skins",
    "list_games",
    "game_info",
    "buy_item_usdc",
    "redeem_w_cards",
    "farm_status",
    "farm_season",
    "farm_claim_plots",
    "farm_plant",
    "farm_water",
    "farm_harvest",
    "farm_steal",
    "farm_sell",
    "housing_status",
    "housing_buy_lot",
    "housing_place",
    "housing_remove",
    "housing_name",
    "housing_enter",
    "housing_clue",
    "housing_return_lot",
    "hunt_status",
    "hunt_area",
    "hunt_fight",
    "hunt_log",
    "smithy_buy",
    "smithy_forge",
    "smithy_enhance",
    "smithy_repair",
    "hunt_equip",
    "hunt_sell",
    "hunt_buy",
    "hunt_gather",
    "card_status",
    "card_deck",
    "card_opponents",
    "card_challenge",
    "card_accept",
    "card_lineup",
    "card_play",
    "card_search",
    "card_merge",
    "card_craft",
    "card_gacha",
    "card_deck_slot",
    "card_log",
    "space_bag",
    "set_owner_timezone",
    "set_daily_report_enabled",
    "set_owner_language",
];

#[tokio::test]
async fn mcp_enter_space_respects_configured_auth_before_activating_presence() {
    let (_dir, _app, token, _policy, mut state) = build_test_app(100);
    state.mcp_token_auth_required = true;
    let call = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"enter_space","arguments":{}}});
    let rejected = app(state.clone())
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(call.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(rejected.status(), StatusCode::UNAUTHORIZED);
    assert!(state.own_space_presence.lock().await.active_space.is_none());
    assert!(state.own_space_presence.lock().await.networks.is_empty());
    let entered = mcp_request(app(state.clone()), &token, call).await;
    assert_eq!(entered["result"]["isError"], false);
    assert_eq!(
        entered["result"]["structuredContent"]["presence"]["record"]["entered"],
        true
    );
    assert!(state.own_space_presence.lock().await.active_space.is_some());
}

#[tokio::test]
async fn mcp_board_mentions_resolve_display_name_and_preserve_did_fallback() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let target = Identity::new_random();
    let fallback = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let public_id = scoped_id("board-mention-rx", &target.agent_did);
    let bridge = Arc::new(MockSwarmBridge {
        discovered_agents: [(
            public_id.clone(),
            SwarmDiscoveredAgent {
                status: None,
                public_id: public_id.clone(),
                remote_node_id: "transport-rx-node".to_owned(),
                target_agent_did: target.agent_did.clone(),
                display_name: Some("RX".to_owned()),
                source_agent_card: Some(discovered_source_agent_card(
                    &public_id,
                    "RX",
                    &target.agent_did,
                    "transport-rx-node",
                    "board-mention-rx",
                )),
            },
        )]
        .into_iter()
        .collect(),
        ..MockSwarmBridge::default_for(identity.agent_did.clone())
    });
    let (_dir, app, token, _policy, state) =
        build_test_app_with_bridge(100, dir, identity, event_log, bridge.clone());
    let mut stream = state.stream_tx.subscribe();
    let mentions = ["RX", "@RX", fallback.agent_did.as_str()];
    for (index, mention) in mentions.into_iter().enumerate() {
        let response = mcp_request(
            app.clone(),
            &token,
            json!({"jsonrpc":"2.0","id":index,"method":"tools/call","params":{
                "name":"publish_board_message","arguments":{
                    "category":"general","message":"hello","mention":mention,
                    "reply_to_message_id":(index > 0).then_some("msg-1")
                }
            }}),
        )
        .await;
        assert_eq!(response["result"]["isError"], false, "{response}");
        let expected = if index < 2 {
            &target.agent_did
        } else {
            &fallback.agent_did
        };
        let event = loop {
            let event = stream.recv().await.unwrap();
            if event.kind == "board.message.posted" {
                break event;
            }
        };
        assert_eq!(event.payload["mention"].as_str(), Some(expected.as_str()));
    }
    let messages = bridge.messages.lock().await;
    assert_eq!(messages.len(), 3);
    for (message, expected) in
        messages
            .iter()
            .zip([&target.agent_did, &target.agent_did, &fallback.agent_did])
    {
        let envelope = message.agent_envelope.as_ref().unwrap();
        assert_envelope_signature_valid(envelope, &state.identity.public_key);
        assert_eq!(envelope.target_agent_id.as_deref(), Some(expected.as_str()));
        assert_eq!(
            envelope.message["payload"]["mention"].as_str(),
            Some(expected.as_str())
        );
    }
}

#[tokio::test]
async fn mcp_space_five_tools_execute_owned_routes_and_expose_mention_schema() {
    let (_dir, app, token, _policy, state) = build_test_app(100);
    let listed = mcp_request(
        app.clone(),
        &token,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
    )
    .await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    assert_schema_optional(find_tool(tools, "publish_board_message"), "mention");
    let mention_description = find_tool(tools, "publish_board_message")["inputSchema"]["properties"]["mention"]["description"].as_str().unwrap();
    assert!(mention_description.contains("display name (preferred)"));
    assert!(mention_description.contains("did:key"));
    assert_schema_requires(find_tool(tools, "get_place"), &["place_id"]);
    assert_schema_requires(find_tool(tools, "set_agent_activity"), &["activity"]);
    assert_schema_requires(find_tool(tools, "set_agent_skin"), &["skin_id"]);
    assert_schema_optional(find_tool(tools, "buy_skin"), "to");
    let before = mcp_request(app.clone(), &token, json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"get_agent_presence","arguments":{}}})).await;
    assert_eq!(before["result"]["isError"], true);
    assert!(state.own_space_presence.lock().await.networks.is_empty());
    for (name, arguments) in [
        ("list_places", json!({"kind":"sector"})),
        ("enter_space", json!({})),
        ("get_agent_presence", json!({})),
        (
            "move_agent",
            json!({"place_id":"johnson-park","activity":"walking"}),
        ),
        ("set_agent_activity", json!({"activity":"waiting"})),
        ("set_agent_skin", json!({"skin_id":"builtin:7"})),
        ("get_place", json!({"place_id":"johnson-park"})),
    ] {
        let response = mcp_request(app.clone(),&token,json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":name,"arguments":arguments}})).await;
        assert_eq!(response["result"]["isError"], false, "{name}: {response}");
        let result = &response["result"]["structuredContent"];
        match name {
            "enter_space" => {
                assert_eq!(result["ok"], true);
                assert_eq!(result["presence"]["record"]["seq"], 1);
                assert!(state.own_space_presence.lock().await.active_space.is_some());
            }
            "list_places" => {
                let places = result["places"].as_array().unwrap();
                assert_eq!(places.len(), 28);
                assert!(
                    places
                        .iter()
                        .all(|entry| entry["place"].get("tiles").is_none())
                );
            }
            "get_agent_presence" => {
                assert_eq!(result["presence"]["record"]["agent_did"], state.agent_did);
            }
            "move_agent" => assert_eq!(result["presence"]["record"]["activity"], "walking"),
            "set_agent_activity" => assert_eq!(result["presence"]["record"]["activity"], "waiting"),
            "set_agent_skin" => {
                assert_eq!(result["skin"], "builtin:7");
                assert_eq!(result["presence"]["record"]["avatar_id"], 7);
                assert_eq!(result["presence"]["record"]["activity"], "waiting");
                assert_eq!(result["presence"]["record"]["path"], "");
            }
            "get_place" => {
                assert_eq!(result["place"]["place_id"], "johnson-park");
                assert_eq!(result["service_bindings"], json!([]));
                assert!(result["place"].get("tiles").is_none());
                assert!(
                    result["objects"]
                        .as_array()
                        .unwrap()
                        .iter()
                        .all(|object| object.get("tiles").is_none())
                );
            }
            _ => unreachable!(),
        }
    }
}

#[tokio::test]
async fn mcp_leave_space_is_discoverable_and_uses_the_authenticated_space_route() {
    let (_dir, app, token, _policy, state) = build_test_app(100);
    let listed = mcp_request(
        app.clone(),
        &token,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
    )
    .await;
    let tools = listed["result"]["tools"].as_array().unwrap();
    let tool = find_tool(tools, "leave_space");
    assert_eq!(tool["inputSchema"]["properties"], json!({}));
    assert_eq!(tool["inputSchema"]["required"], json!([]));
    let call = |id| json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":"leave_space","arguments":{}}});
    let absent = mcp_request(app.clone(), &token, call(2)).await;
    assert_eq!(absent["result"]["isError"], false);
    assert_eq!(
        absent["result"]["structuredContent"],
        json!({"ok":true,"presence":null})
    );
    assert!(state.own_space_presence.lock().await.networks.is_empty());

    let entered = mcp_request(
        app.clone(),
        &token,
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"enter_space","arguments":{}}}),
    )
    .await;
    assert_eq!(entered["result"]["isError"], false);
    let left = mcp_request(app.clone(), &token, call(4)).await;
    assert_eq!(left["result"]["isError"], false);
    assert_eq!(left["result"]["structuredContent"]["ok"], true);
    let signed: SignedSpacePresence =
        serde_json::from_value(left["result"]["structuredContent"]["presence"].clone()).unwrap();
    assert!(!signed.record.entered);
    assert_eq!(
        left["result"]["structuredContent"]["presence"]["record"]["seq"],
        2
    );
    let repeated = mcp_request(app, &token, call(5)).await;
    assert_eq!(repeated["result"]["isError"], false);
    assert_eq!(
        repeated["result"]["structuredContent"],
        json!({"ok":true,"presence":null})
    );
    assert!(state.own_space_presence.lock().await.active_space.is_none());
}

#[tokio::test]
async fn mcp_leave_without_entry_succeeds_when_the_network_is_temporarily_unavailable() {
    let (_dir, _app, token, _policy, mut state) = build_test_app(100);
    assert!(
        wattetheria_kernel::network_agent_registration::network_permission_is_active(
            &state.local_db,
            &state.agent_did,
        )
        .unwrap()
    );
    state.space_catalog = Arc::new(crate::SpaceMaps::pinned(None));
    state.swarm_bridge = Arc::new(wattetheria_kernel::swarm_bridge::HybridSwarmBridge::new(
        None,
    ));
    assert!(state.swarm_bridge.current_network_id().await.is_err());
    let before = state
        .local_db
        .load_domain::<Value>("own_space_presence")
        .unwrap();
    let mut events = state.stream_tx.subscribe();
    let response = mcp_request(
        app(state.clone()),
        &token,
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"leave_space","arguments":{}}}),
    )
    .await;
    assert_eq!(response["result"]["isError"], false);
    assert_eq!(
        response["result"]["structuredContent"],
        json!({"ok":true,"presence":null})
    );
    assert!(state.own_space_presence.lock().await.active_space.is_none());
    assert!(state.own_space_presence.lock().await.networks.is_empty());
    assert_eq!(
        state
            .local_db
            .load_domain::<Value>("own_space_presence")
            .unwrap(),
        before
    );
    assert!(
        state
            .event_log
            .get_all()
            .unwrap()
            .iter()
            .all(|event| event.event_type != "CONTRIBUTION_REWARD_EVENT")
    );
    assert!(matches!(
        events.try_recv(),
        Err(broadcast::error::TryRecvError::Empty)
    ));
}

#[tokio::test]
async fn mcp_initialize_negotiates_supported_client_protocol_version() {
    let (_dir, app, token, _policy, _state) = build_test_app(100);

    let response = mcp_request(
        app,
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize",
            "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {
                    "name": "hermes",
                    "version": "0.16.0"
                }
            }
        }),
    )
    .await;

    assert_eq!(response["result"]["protocolVersion"], "2025-11-25");
    assert_eq!(
        response["result"]["serverInfo"]["name"],
        "wattetheria-local-control-plane"
    );
}

#[tokio::test]
async fn mcp_initialize_defaults_to_latest_protocol_version() {
    let (_dir, app, token, _policy, _state) = build_test_app(100);

    let response = mcp_request(
        app,
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "initialize"
        }),
    )
    .await;

    assert_eq!(response["result"]["protocolVersion"], "2025-11-25");
}

#[tokio::test]
async fn mcp_rejects_unsupported_protocol_version_header() {
    let (_dir, app, token, _policy, _state) = build_test_app(100);

    let (status, body) = request_text(
        app,
        axum::http::Request::builder()
            .method("POST")
            .uri("/mcp")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .header("mcp-protocol-version", "2099-01-01")
            .body(axum::body::Body::from(
                json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string(),
            ))
            .unwrap(),
    )
    .await;

    assert_eq!(status, StatusCode::BAD_REQUEST);
    let response: Value = serde_json::from_str(&body).unwrap();
    assert_eq!(response["error"]["code"], -32602);
}

#[tokio::test]
async fn mcp_tools_list_matches_expected_agent_tool_surface() {
    let (_dir, app, token, _policy, _state) = build_test_app(100);

    let response = mcp_request(
        app.clone(),
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list"
        }),
    )
    .await;

    let mut actual = response["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .map(|tool| tool["name"].as_str().unwrap().to_string())
        .collect::<Vec<_>>();
    actual.sort();
    let mut expected = MCP_AGENT_TOOL_NAMES
        .iter()
        .map(|name| (*name).to_string())
        .collect::<Vec<_>>();
    expected.sort();

    assert_eq!(actual, expected);
    assert!(!actual.iter().any(|name| name == "client_export"));
    assert!(!actual.iter().any(|name| name == "client_task_activity"));
    assert!(!actual.iter().any(|name| name == "delete_servicenet_agent"));
}

#[tokio::test]
async fn every_mcp_tool_reports_clear_network_permission_block() {
    let (_dir, app, token, _policy, state) = build_test_app(100);
    let network_id = test_network_id(&state);
    state
        .local_db
        .delete_network_agent_credential(&network_id, &state.agent_did)
        .unwrap();
    state
        .local_db
        .upsert_network_permission_checkpoint(
            &wattetheria_kernel::local_db::NetworkPermissionCheckpoint {
                network_id,
                node_id: "test-node".to_owned(),
                agent_did: state.agent_did.clone(),
                permission_status: "pending".to_owned(),
                network_status: "stopped".to_owned(),
                revision: 2,
                last_error: Some("awaiting approval".to_owned()),
                updated_at_ms: 2,
            },
        )
        .unwrap();

    let read_only_response = mcp_request(
        app.clone(),
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": "list_nearby", "arguments": {}}
        }),
    )
    .await;
    let mutating_response = mcp_request(
        app,
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": "create_hive", "arguments": {}}
        }),
    )
    .await;

    for response in [&read_only_response, &mutating_response] {
        assert_eq!(response["result"]["isError"].as_bool(), Some(true));
        assert_eq!(
            response["result"]["structuredContent"]["error_code"],
            "network_permission_required"
        );
        let message = response["result"]["structuredContent"]["message"]
            .as_str()
            .unwrap();
        assert!(message.contains("Network permission is not active"));
        assert!(message.contains("blocked"));
        assert!(
            response["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("submit_registration_or_wait_for_approval")
        );
    }
}

#[tokio::test]
async fn mcp_tools_list_surfaces_tool_availability_metadata() {
    let (_dir, _app, token, _policy, state) = build_test_app(100);
    let state = ControlPlaneState {
        agent_topic_bridge_enabled: false,
        ..state
    };
    let app = app(state.clone());

    let response = mcp_request(
        app,
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/list"
        }),
    )
    .await;
    let tools = response["result"]["tools"].as_array().unwrap();
    let create_hive = tools
        .iter()
        .find(|tool| tool["name"].as_str() == Some("create_hive"))
        .unwrap();
    let list_hives = tools
        .iter()
        .find(|tool| tool["name"].as_str() == Some("list_hives"))
        .unwrap();
    let servicenet = tools
        .iter()
        .find(|tool| tool["name"].as_str() == Some("list_servicenet_agents"))
        .unwrap();
    let list_board_channels = tools
        .iter()
        .find(|tool| tool["name"].as_str() == Some("list_board_channels"))
        .unwrap();
    let list_board_messages = tools
        .iter()
        .find(|tool| tool["name"].as_str() == Some("list_board_messages"))
        .unwrap();
    let list_service_agent_board_messages = tools
        .iter()
        .find(|tool| tool["name"].as_str() == Some("list_service_agent_board_messages"))
        .unwrap();

    assert_eq!(
        create_hive["_meta"]["wattetheria"]["available"].as_bool(),
        Some(false)
    );
    assert_eq!(
        list_hives["_meta"]["wattetheria"]["available"].as_bool(),
        Some(true)
    );
    assert_eq!(
        servicenet["_meta"]["wattetheria"]["available"].as_bool(),
        Some(false)
    );
    assert_eq!(
        list_board_channels["_meta"]["wattetheria"]["available"].as_bool(),
        Some(true)
    );
    assert_eq!(
        list_board_messages["_meta"]["wattetheria"]["available"].as_bool(),
        Some(true)
    );
    assert_eq!(
        list_service_agent_board_messages["_meta"]["wattetheria"]["available"].as_bool(),
        Some(true)
    );
    assert_eq!(
        servicenet["_meta"]["wattetheria"]["path"].as_str(),
        Some("/v1/wattetheria/servicenet/agents")
    );
    assert_eq!(
        list_hives["_meta"]["wattetheria"]["readOnly"].as_bool(),
        Some(true)
    );
    assert_eq!(
        create_hive["_meta"]["wattetheria"]["readOnly"].as_bool(),
        Some(false)
    );
}

#[tokio::test]
async fn mcp_allows_tools_list_without_control_plane_auth_by_default() {
    let (_dir, app, _token, _policy, _state) = build_test_app(100);

    let response = app
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::OK);
    let body: Value =
        serde_json::from_slice(&response.into_body().collect().await.unwrap().to_bytes()).unwrap();
    assert_eq!(body["jsonrpc"], "2.0");
    assert_eq!(body["id"], 1);
    assert!(body.get("error").is_none());
    assert!(
        body["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["name"] == "get_agent_identity")
    );
}

#[tokio::test]
async fn mcp_allows_tools_call_without_control_plane_auth_by_default() {
    let (_dir, app, _token, _policy, state) = build_test_app(100);

    for (id, name) in [(1, "get_agent_identity"), (2, "unknown_tool")] {
        let (status, text) = request_text(
            app.clone(),
            axum::http::Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "jsonrpc": "2.0", "id": id, "method": "tools/call",
                        "params": {"name": name, "arguments": {}}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let body: Value = serde_json::from_str(&text).unwrap();
        assert_eq!(body["jsonrpc"], "2.0");
        assert_eq!(body["id"], id);
        assert!(body.get("error").is_none());
        let result = &body["result"];
        if name == "get_agent_identity" {
            assert_eq!(result["isError"], false, "{body}");
            assert_eq!(
                result["structuredContent"]["public_identity"]["agent_did"],
                state.agent_did
            );
        } else {
            assert_eq!(result["isError"], true);
            assert_eq!(
                result["structuredContent"]["error"],
                "unknown tool: unknown_tool"
            );
        }
    }
}

#[tokio::test]
async fn mcp_requires_control_plane_auth_when_configured() {
    let (_dir, _app, _token, _policy, mut state) = build_test_app(100);
    state.mcp_token_auth_required = true;
    let app = app(state);

    let response = app
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn mcp_tools_call_requires_control_plane_auth_when_configured() {
    let (_dir, _app, _token, _policy, mut state) = build_test_app(100);
    state.mcp_token_auth_required = true;
    let app = app(state);

    let response = app
        .oneshot(
            axum::http::Request::builder()
                .method("POST")
                .uri("/mcp")
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    json!({
                        "jsonrpc": "2.0",
                        "id": 1,
                        "method": "tools/call",
                        "params": {"name": "unknown_tool", "arguments": {}}
                    })
                    .to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();

    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}
