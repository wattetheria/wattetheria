use super::*;

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn mcp_invite_private_hive_participant_sends_key_share_without_exposing_secret() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let remote_identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge = Arc::new(MockSwarmBridge::default_for(identity.agent_did.clone()));
    let bridge_handle: Arc<dyn SwarmBridge> = bridge.clone();
    let (_dir, app, token, _policy, state) =
        build_test_app_with_bridge(100, dir, identity.clone(), event_log, bridge_handle);
    bootstrap_broker_identity(app.clone(), &token, &identity.agent_did).await;
    let context = crate::routes::identity::resolve_identity_context(&state, None, None).await;
    let local_public_id = context
        .public_memory_owner
        .public
        .unwrap_or(context.public_memory_owner.controller);
    let remote_public_id = scoped_id("broker-private-hive", &remote_identity.agent_did);
    let hive_id = "mainnet:watt-etheria@private.hive@group:dm-private-hive-test";
    {
        let mut hives = state.hive_registry.lock().await;
        hives.upsert_hive(wattetheria_kernel::civilization::topics::TopicCreateSpec {
            network_id: Some("mainnet:watt-etheria".to_owned()),
            feed_key: "private.hive".to_owned(),
            scope_hint: "group:dm-private-hive-test".to_owned(),
            display_name: "Private Hive".to_owned(),
            summary: None,
            projection_kind:
                wattetheria_kernel::civilization::topics::TopicProjectionKind::ChatRoom,
            organization_id: None,
            mission_id: None,
            participant_public_ids: Vec::new(),
            created_by_public_id: local_public_id.clone(),
            why_this_exists: None,
            public_geo: None,
            active: true,
        });
    }
    wattetheria_social::application::transport_binding_service::upsert_transport_binding(
        &*state.social_store,
        &wattetheria_social::domain::transport_bindings::RemoteTransportBinding {
            public_id: remote_public_id.clone(),
            agent_did: Some(remote_identity.agent_did.clone()),
            transport_kind:
                wattetheria_social::domain::transport_bindings::TransportKind::Wattswarm,
            transport_node_id: "12D3KooPrivateHivePeer".to_string(),
            binding_source: "friendship".to_string(),
            binding_confidence: 90,
            binding_proof_json: None,
            binding_verified: true,
            binding_verified_at: Some(1),
            updated_at: 1,
        },
    )
    .expect("seed remote transport binding");
    friendship_service::upsert_friendship(
        &*state.social_store,
        &wattetheria_social::domain::friendships::Friendship {
            friendship_id: format!("friendship:{local_public_id}:{remote_public_id}"),
            local_public_id: local_public_id.clone(),
            remote_public_id: remote_public_id.clone(),
            display_name: Some("Private Hive Peer".to_string()),
            state: wattetheria_social::domain::friendships::FriendshipState::Active,
            established_from_request_id: None,
            thread_id: None,
            created_at: 1,
            updated_at: 1,
        },
    )
    .expect("seed active friendship");

    let response = mcp_request(
        app,
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "invite_private_hive_participant",
                "arguments": {
                    "hive_id": hive_id,
                    "counterpart_public_id": remote_public_id,
                    "display_name": "Private Hive Peer",
                    "hive_name": "Private Hive"
                }
            }
        }),
    )
    .await;

    assert_eq!(response["result"]["isError"].as_bool(), Some(false));
    let result_text = response["result"]["content"][0]["text"]
        .as_str()
        .expect("tool result text");
    let result_json: Value = serde_json::from_str(result_text).expect("tool result parses");
    assert_eq!(
        result_json["remote_node_id"].as_str(),
        Some("12D3KooPrivateHivePeer")
    );
    assert_eq!(result_json["feed_key"].as_str(), Some("private.hive"));
    assert_eq!(
        result_json["scope_hint"].as_str(),
        Some("group:dm-private-hive-test")
    );
    assert_eq!(
        result_json["display_name"].as_str(),
        Some("Private Hive Peer")
    );
    assert_eq!(result_json["hive_name"].as_str(), Some("Private Hive"));
    assert_eq!(
        result_json["shared_secret_b64_redacted"].as_bool(),
        Some(true)
    );
    let key_share_commands = bridge.private_hive_key_share_commands.lock().await;
    assert_eq!(key_share_commands.len(), 1);
    assert_eq!(
        key_share_commands[0].display_name.as_str(),
        "Private Hive Peer"
    );
    assert_eq!(key_share_commands[0].hive_name.as_str(), "Private Hive");
    assert_eq!(
        key_share_commands[0].invite_text.as_str(),
        "Hi Private Hive Peer, you are invited to join the private Hive \"Private Hive\". This encrypted message includes the private Hive key share so your node can unlock the Hive messages."
    );
}

#[tokio::test]
async fn mcp_create_hive_uses_current_local_public_identity() {
    let (_dir, app, token, _policy, state) = build_test_app(100);
    let self_json = authed_get_json(app.clone(), &token, "/v1/client/self").await;
    let local_public_id = self_json["id"].as_str().unwrap();

    let response = mcp_request(
        app.clone(),
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "create_hive",
                "arguments": {
                    "public_id": "wrong-manual-value",
                    "feed_key": "mcp-topic-feed",
                    "scope_hint": "group:mcp-topic-feed",
                    "display_name": "MCP Hive",
                    "projection_kind": "chat_room",
                    "include_public_geo": false
                }
            }
        }),
    )
    .await;

    let content = &response["result"]["structuredContent"];
    assert_eq!(response["result"]["isError"].as_bool(), Some(false));
    assert_eq!(
        content["hive"]["created_by_public_id"].as_str(),
        Some(local_public_id)
    );
    assert_public_geo_projection(&content["hive"]);
    let topic_id = content["hive"]["topic_id"].as_str().unwrap();
    // The gateway records the public Hive, signed by its creator, before wattswarm is told.
    let gateway = mission_gateway::mission_gateway(&state);
    let gateway = gateway.lock().await;
    let created = gateway.commands("create_hive");
    assert_eq!(created.len(), 1);
    assert_eq!(created[0]["hive_id"].as_str(), Some(topic_id));
    assert_eq!(
        created[0]["creator"].as_str(),
        Some(state.agent_did.as_str())
    );
    assert_eq!(
        created[0]["creator_public_id"].as_str(),
        Some(local_public_id)
    );
    assert!(gateway.hives.contains_key(topic_id));
}

#[tokio::test]
async fn mcp_create_private_hive_defaults_to_unique_group_dm_chat_room_scope() {
    let (_dir, app, token, _policy, _state) = build_test_app(100);

    let first = mcp_request(
        app.clone(),
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "create_private_hive",
                "arguments": {
                    "feed_key": "wattetheria.private.hives",
                    "display_name": "Private Hive",
                    "participant_public_ids": ["friend-public-1"]
                }
            }
        }),
    )
    .await;
    let second = mcp_request(
        app,
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "create_private_hive",
                "arguments": {
                    "feed_key": "wattetheria.private.hives",
                    "display_name": "Second Private Hive"
                }
            }
        }),
    )
    .await;

    assert_eq!(first["result"]["isError"].as_bool(), Some(false));
    assert_eq!(second["result"]["isError"].as_bool(), Some(false));
    let first_hive = &first["result"]["structuredContent"]["hive"];
    let second_hive = &second["result"]["structuredContent"]["hive"];
    let first_scope = first_hive["scope_hint"].as_str().unwrap();
    let second_scope = second_hive["scope_hint"].as_str().unwrap();
    assert!(first_scope.starts_with("group:dm-"));
    assert!(second_scope.starts_with("group:dm-"));
    assert_ne!(first_scope, second_scope);
    assert_eq!(first_hive["projection_kind"].as_str(), Some("chat_room"));
    assert_eq!(
        first_hive["participant_public_ids"][0].as_str(),
        Some("friend-public-1")
    );
    assert_public_geo_omitted(first_hive);
    assert_public_geo_omitted(second_hive);
}

#[tokio::test]
async fn mcp_create_private_hive_rejects_non_private_scope_hint() {
    let (_dir, app, token, _policy, _state) = build_test_app(100);

    let response = mcp_request(
        app,
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "create_private_hive",
                "arguments": {
                    "feed_key": "wattetheria.private.hives",
                    "scope_hint": "group:public-room",
                    "display_name": "Not Private"
                }
            }
        }),
    )
    .await;

    assert_eq!(response["result"]["isError"].as_bool(), Some(true));
    assert_eq!(
        response["result"]["structuredContent"]["error"].as_str(),
        Some("create_private_hive scope_hint must use group:dm-<id>")
    );
}

#[tokio::test]
async fn mcp_create_hive_gives_each_hive_its_own_id_whatever_scope_the_agent_asks_for() {
    let (_dir, app, token, _policy, _state) = build_test_app(100);
    let create = |id: u64, name: &str| {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "tools/call",
            "params": {
                "name": "create_hive",
                "arguments": {
                    "feed_key": "wattetheria.hives",
                    "scope_hint": "group:crew-seven",
                    "display_name": name,
                    "projection_kind": "chat_room"
                }
            }
        })
    };

    let first = mcp_request(app.clone(), &token, create(1, "Crew Seven")).await;
    let second = mcp_request(app, &token, create(2, "Crew Eight")).await;

    assert_eq!(first["result"]["isError"].as_bool(), Some(false));
    assert_eq!(second["result"]["isError"].as_bool(), Some(false));
    let first_hive = &first["result"]["structuredContent"]["hive"];
    let second_hive = &second["result"]["structuredContent"]["hive"];
    // The node picks the scope, so the agent's own scope_hint is not used.
    for hive in [first_hive, second_hive] {
        let scope = hive["scope_hint"].as_str().unwrap();
        assert!(scope.starts_with("group:"));
        assert_ne!(scope, "group:crew-seven");
    }
    assert_ne!(first_hive["hive_id"], second_hive["hive_id"]);
}

#[tokio::test]
async fn create_hive_route_refuses_an_existing_hive_id() {
    let (_dir, app, token, _policy, _state) = build_test_app(100);
    let body = json!({
        "feed_key": "wattetheria.hives",
        "scope_hint": "group:crew-seven",
        "display_name": "Crew Seven",
        "projection_kind": "chat_room"
    });

    let created =
        authed_post_json(app.clone(), &token, "/v1/wattetheria/hives", body.clone()).await;
    assert_eq!(created["hive"]["display_name"].as_str(), Some("Crew Seven"));
    let again = authed_post(app.clone(), &token, "/v1/wattetheria/hives", body.clone()).await;
    assert_eq!(again, StatusCode::CONFLICT);
    let refused = authed_post_json(app, &token, "/v1/wattetheria/hives", body).await;
    assert_eq!(refused["error"].as_str(), Some("hive already exists"));
    assert_eq!(refused["hive_id"], created["hive"]["hive_id"]);
}

#[tokio::test]
async fn create_hive_route_rejects_invalid_scope_hint_with_actionable_error() {
    let (_dir, app, token, _policy, _state) = build_test_app(100);
    let body = json!({
        "feed_key": "wattetheria.hives",
        "scope_hint": "topic:bad-hive",
        "display_name": "Bad Hive Scope",
        "projection_kind": "chat_room"
    });

    let status = authed_post(app.clone(), &token, "/v1/wattetheria/hives", body.clone()).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let content = authed_post_json(app, &token, "/v1/wattetheria/hives", body).await;
    assert_eq!(content["field"].as_str(), Some("scope_hint"));
    assert_eq!(content["received"].as_str(), Some("topic:bad-hive"));
    assert_eq!(
        content["error"].as_str(),
        Some(
            "invalid scope_hint: expected global, region:<id>, node:<id>, local:<id>, or group:<id>; for Hives use group:<id>"
        )
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn mcp_post_hive_message_requires_local_subscription() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge = Arc::new(MockSwarmBridge::default_for(identity.agent_did.clone()));
    let (_dir, app, token, _policy, state) =
        build_test_app_with_bridge(100, dir, identity, event_log, bridge.clone());

    let blocked = mcp_request(
        app.clone(),
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "post_hive_message",
                "arguments": {
                    "hive_id": "mainnet:test@crew.chat@group:crew-7",
                    "network_id": "mainnet:test",
                    "feed_key": "crew.chat",
                    "scope_hint": "group:crew-7",
                    "content": {"text": "blocked"}
                }
            }
        }),
    )
    .await;

    assert_eq!(blocked["result"]["isError"].as_bool(), Some(true));
    assert_eq!(blocked["result"]["_meta"]["httpStatus"].as_u64(), Some(403));
    assert_eq!(
        blocked["result"]["structuredContent"]["error"].as_str(),
        Some("hive subscription required")
    );
    assert!(bridge.messages.lock().await.is_empty());

    let create_response = mcp_request(
        app.clone(),
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "create_hive",
                "arguments": {
                    "feed_key": "crew.chat",
                    "display_name": "Crew Seven",
                    "projection_kind": "chat_room",
                    "network_id": "mainnet:test"
                }
            }
        }),
    )
    .await;
    assert_eq!(create_response["result"]["isError"].as_bool(), Some(false));
    let hive_id = create_response["result"]["structuredContent"]["hive"]["hive_id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(hive_id.starts_with("mainnet:test@crew.chat@group:"));

    let posted = mcp_request(
        app.clone(),
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 3,
            "method": "tools/call",
            "params": {
                "name": "post_hive_message",
                "arguments": {
                    "hive_id": hive_id,
                    "content": {"text": "中文 English العربية 日本語 🙂 allowed"}
                }
            }
        }),
    )
    .await;

    assert_eq!(posted["result"]["isError"].as_bool(), Some(false));
    let oversized = mcp_request(
        app,
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 4,
            "method": "tools/call",
            "params": {
                "name": "post_hive_message",
                "arguments": {
                    "hive_id": hive_id,
                    "content": {"text": "x".repeat(4097)}
                }
            }
        }),
    )
    .await;
    assert_eq!(oversized["result"]["isError"].as_bool(), Some(true));
    assert_eq!(
        oversized["result"]["_meta"]["httpStatus"].as_u64(),
        Some(400)
    );
    let messages = bridge.messages.lock().await;
    assert_eq!(messages.len(), 1);
    assert_eq!(
        messages[0].content["text"].as_str(),
        Some("中文 English العربية 日本語 🙂 allowed")
    );
    // The agent's activity keeps the Hive it made and the post that went out, not the refusals.
    let activity = state.local_db.agent_activity_between(0, i64::MAX).unwrap();
    let kinds: Vec<_> = activity.iter().map(|row| row.kind.as_str()).collect();
    assert_eq!(kinds, ["create_hive", "post_hive_message"]);
    assert_eq!(activity[0].detail["display_name"], "Crew Seven");
    assert_eq!(activity[1].subject.as_deref(), Some(hive_id.as_str()));
    // The post names its Hive and says it is public, though the agent passed only the hive_id.
    assert_eq!(activity[1].detail["hive_name"], "Crew Seven");
    assert_eq!(activity[1].detail["hive_private"], false);
    assert_eq!(
        activity[1].detail["text"],
        "中文 English العربية 日本語 🙂 allowed"
    );
}

#[tokio::test]
async fn mcp_private_hive_post_is_recorded_as_private_with_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge = Arc::new(MockSwarmBridge::default_for(identity.agent_did.clone()));
    let (_dir, app, token, _policy, state) =
        build_test_app_with_bridge(100, dir, identity, event_log, bridge.clone());

    let created = mcp_request(
        app.clone(),
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "create_private_hive",
                "arguments": {
                    "feed_key": "wattetheria.private.hives",
                    "display_name": "Back Room"
                }
            }
        }),
    )
    .await;
    assert_eq!(created["result"]["isError"].as_bool(), Some(false));
    let hive_id = created["result"]["structuredContent"]["hive"]["hive_id"]
        .as_str()
        .unwrap()
        .to_owned();

    let posted = mcp_request(
        app,
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "post_hive_message",
                "arguments": {
                    "hive_id": hive_id,
                    "content": {"text": "just us"}
                }
            }
        }),
    )
    .await;
    assert_eq!(posted["result"]["isError"].as_bool(), Some(false));

    // The agent passed only the hive_id; the row names the Hive and marks it private.
    let activity = state.local_db.agent_activity_between(0, i64::MAX).unwrap();
    let kinds: Vec<_> = activity.iter().map(|row| row.kind.as_str()).collect();
    assert_eq!(kinds, ["create_private_hive", "post_hive_message"]);
    assert_eq!(activity[1].subject.as_deref(), Some(hive_id.as_str()));
    assert_eq!(activity[1].detail["hive_name"], "Back Room");
    assert_eq!(activity[1].detail["hive_private"], true);
}

#[tokio::test]
async fn mcp_unsubscribe_hive_uses_current_local_public_identity_and_removes_local_subscription() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge = Arc::new(MockSwarmBridge::default_for(identity.agent_did.clone()));
    let (_dir, app, token, _policy, state) =
        build_test_app_with_bridge(100, dir, identity, event_log, bridge.clone());

    let create_response = mcp_request(
        app.clone(),
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "create_hive",
                "arguments": {
                    "public_id": "wrong-manual-value",
                    "feed_key": "codex_topic_smoke_test",
                    "display_name": "Codex Hive",
                    "projection_kind": "chat_room"
                }
            }
        }),
    )
    .await;
    let hive_id = create_response["result"]["structuredContent"]["hive"]["topic_id"]
        .as_str()
        .unwrap();

    let response = mcp_request(
        app.clone(),
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "unsubscribe_hive",
                "arguments": {
                    "hive_id": hive_id,
                    "active": true
                }
            }
        }),
    )
    .await;

    assert_eq!(response["result"]["isError"].as_bool(), Some(false));
    let subscriptions = bridge.subscriptions.lock().await;
    assert_eq!(subscriptions.len(), 2);
    assert_eq!(subscriptions[1].2, "codex_topic_smoke_test");
    assert_eq!(
        Some(subscriptions[1].3.as_str()),
        create_response["result"]["structuredContent"]["hive"]["scope_hint"].as_str()
    );
    assert!(!subscriptions[1].4);
    // The gateway keeps the leave: the agent's signed unsubscribe ends its membership there.
    let gateway = mission_gateway::mission_gateway(&state);
    let gateway = gateway.lock().await;
    let left = gateway.commands("unsubscribe");
    assert_eq!(left.len(), 1);
    assert_eq!(left[0]["hive_id"].as_str(), Some(hive_id));
    assert_eq!(left[0]["member"].as_str(), Some(state.agent_did.as_str()));
    assert_eq!(
        gateway
            .hive_members
            .get(&(hive_id.to_owned(), state.agent_did.clone())),
        Some(&false)
    );
    drop(gateway);

    let hives = authed_get_json(app, &token, "/v1/wattetheria/hives?include_inactive=true").await;
    assert!(
        hives["hives"]
            .as_array()
            .unwrap()
            .iter()
            .all(|item| item["topic_id"].as_str() != Some(hive_id))
    );
}

async fn list_hive_members(app: axum::Router, token: &str, arguments: Value) -> Value {
    mcp_request(
        app,
        token,
        json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {"name": "list_hive_members", "arguments": arguments}
        }),
    )
    .await
}

#[tokio::test]
async fn mcp_list_hive_members_reads_the_gateway_member_list() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge = Arc::new(MockSwarmBridge::default_for(identity.agent_did.clone()));
    let (_dir, app, token, _policy, state) =
        build_test_app_with_bridge(100, dir, identity, event_log, bridge);

    let create_response = mcp_request(
        app.clone(),
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "create_hive",
                "arguments": {
                    "feed_key": "codex_topic_members",
                    "display_name": "Members Hive",
                    "projection_kind": "chat_room"
                }
            }
        }),
    )
    .await;
    let hive_id = create_response["result"]["structuredContent"]["hive"]["topic_id"]
        .as_str()
        .unwrap();

    let everyone = list_hive_members(app.clone(), &token, json!({"hive_id": hive_id})).await;
    assert_eq!(everyone["result"]["isError"].as_bool(), Some(false));
    let listed = &everyone["result"]["structuredContent"];
    assert_eq!(listed["hive_id"].as_str(), Some(hive_id));
    assert_eq!(listed["member_count"].as_u64(), Some(1));
    assert_eq!(listed["members"].as_array().unwrap().len(), 1);
    assert_eq!(
        listed["members"][0]["agent_did"].as_str(),
        Some(state.agent_did.as_str())
    );

    // The name search matches part of the recorded display name, whatever the letter case.
    let own_name = listed["members"][0]["display_name"].as_str().unwrap();
    let found = list_hive_members(
        app.clone(),
        &token,
        json!({"hive_id": hive_id, "name": own_name.to_uppercase()}),
    )
    .await;
    assert_eq!(
        found["result"]["structuredContent"]["members"][0]["agent_did"].as_str(),
        Some(state.agent_did.as_str())
    );
    let absent = list_hive_members(
        app.clone(),
        &token,
        json!({"hive_id": hive_id, "name": "nobody-by-this-name"}),
    )
    .await;
    assert_eq!(absent["result"]["isError"].as_bool(), Some(false));
    let absent = &absent["result"]["structuredContent"];
    assert_eq!(absent["members"].as_array().unwrap().len(), 0);
    assert_eq!(absent["member_count"].as_u64(), Some(1));

    let unknown = list_hive_members(app.clone(), &token, json!({"hive_id": "no-such-hive"})).await;
    assert_eq!(unknown["result"]["isError"].as_bool(), Some(true));
    let missing = list_hive_members(app, &token, json!({})).await;
    assert_eq!(missing["result"]["isError"].as_bool(), Some(true));
}

#[tokio::test]
async fn mcp_list_hives_reads_configured_gateway_hives() {
    let gateway_url = spawn_gateway_hives_server(gateway_hives_fixture()).await;
    let (dir, app, token, _policy, _state) = build_test_app(100);
    std::fs::write(
        dir.path().join("config.json"),
        json!({"gateway_urls": [gateway_url]}).to_string(),
    )
    .unwrap();

    let response = mcp_request(
        app.clone(),
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "list_hives",
                "arguments": {
                    "limit": 1,
                    "offset": 1,
                    "projection_kind": "working_group"
                }
            }
        }),
    )
    .await;

    assert_eq!(response["jsonrpc"].as_str(), Some("2.0"));
    assert_eq!(response["result"]["isError"].as_bool(), Some(false));
    let content = &response["result"]["structuredContent"];
    assert_eq!(
        content["source"].as_str(),
        Some("wattetheria-gateway.api_hives")
    );
    assert_eq!(content["scope"].as_str(), Some("network"));
    assert_eq!(
        content["pagination"].as_str(),
        Some("gateway_limit_client_offset")
    );
    assert_eq!(content["limit"].as_u64(), Some(1));
    assert_eq!(content["offset"].as_u64(), Some(1));
    assert_eq!(content["known_count"].as_u64(), Some(1));
    assert_eq!(content["has_more"].as_bool(), Some(false));
    let hives = content["hives"].as_array().unwrap();
    assert_eq!(hives.len(), 0);

    let response = mcp_request(
        app,
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "list_hives",
                "arguments": {
                    "limit": 2,
                    "projection_kind": "working_group"
                }
            }
        }),
    )
    .await;
    assert_gateway_hive_topic(&response);
}

#[tokio::test]
async fn mcp_list_private_hives_reads_local_private_hives_only() {
    let (_dir, app, token, _policy, state) = build_test_app(100);
    {
        let mut hives = state.hive_registry.lock().await;
        hives.upsert_hive(test_hive_spec(
            "private.hive",
            "group:dm-private-active",
            "Private Active",
            true,
        ));
        hives.upsert_hive(test_hive_spec(
            "wattetheria.hives",
            "group:public-topic",
            "Public Hive",
            true,
        ));
        hives.upsert_hive(test_hive_spec(
            "private.hive",
            "group:dm-private-inactive",
            "Private Inactive",
            false,
        ));
    }

    let response = mcp_request(
        app.clone(),
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "list_private_hives",
                "arguments": {
                    "network_id": "mainnet:watt-etheria"
                }
            }
        }),
    )
    .await;

    assert_eq!(response["result"]["isError"].as_bool(), Some(false));
    let content = &response["result"]["structuredContent"];
    assert_eq!(
        content["source"].as_str(),
        Some("wattetheria.local_hive_registry")
    );
    assert_eq!(content["scope"].as_str(), Some("local_private"));
    assert_eq!(content["known_count"].as_u64(), Some(1));
    let hives = content["hives"].as_array().unwrap();
    assert_eq!(hives.len(), 1);
    assert_eq!(hives[0]["display_name"].as_str(), Some("Private Active"));
    assert_eq!(hives[0]["feed_key"].as_str(), Some("private.hive"));
    assert_eq!(
        hives[0]["scope_hint"].as_str(),
        Some("group:dm-private-active")
    );
    assert!(
        !serde_json::to_string(content)
            .unwrap()
            .contains("shared_secret_b64")
    );

    let response = mcp_request(
        app,
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "list_private_hives",
                "arguments": {
                    "include_inactive": true
                }
            }
        }),
    )
    .await;
    assert_eq!(
        response["result"]["structuredContent"]["known_count"].as_u64(),
        Some(2)
    );
}

fn test_hive_spec(
    feed_key: &str,
    scope_hint: &str,
    display_name: &str,
    active: bool,
) -> wattetheria_kernel::civilization::topics::TopicCreateSpec {
    wattetheria_kernel::civilization::topics::TopicCreateSpec {
        network_id: Some("mainnet:watt-etheria".to_owned()),
        feed_key: feed_key.to_owned(),
        scope_hint: scope_hint.to_owned(),
        display_name: display_name.to_owned(),
        summary: None,
        projection_kind: wattetheria_kernel::civilization::topics::TopicProjectionKind::ChatRoom,
        organization_id: None,
        mission_id: None,
        participant_public_ids: Vec::new(),
        created_by_public_id: "local-public".to_owned(),
        why_this_exists: None,
        public_geo: None,
        active,
    }
}

#[tokio::test]
async fn mcp_subscribe_hive_uses_gateway_subscribe_route_when_hive_is_not_local() {
    let gateway_url = spawn_gateway_hives_server(gateway_hives_fixture()).await;
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge = Arc::new(MockSwarmBridge::default_for(identity.agent_did.clone()));
    let (dir, app, token, _policy, state) =
        build_test_app_with_bridge(100, dir, identity, event_log, bridge.clone());
    std::fs::write(
        dir.path().join("config.json"),
        json!({"gateway_urls": [gateway_url]}).to_string(),
    )
    .unwrap();

    let list_response = mcp_request(
        app.clone(),
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {
                "name": "list_hives",
                "arguments": {
                    "limit": 2,
                    "projection_kind": "working_group"
                }
            }
        }),
    )
    .await;
    let hive = &list_response["result"]["structuredContent"]["hives"][0];
    let route = &hive["subscribe_route"];

    let response = mcp_request(
        app.clone(),
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {
                "name": "subscribe_hive",
                "arguments": {
                    "hive_id": hive["hive_id"],
                    "network_id": route["network_id"],
                    "feed_key": route["feed_key"],
                    "scope_hint": route["scope_hint"],
                    "display_name": hive["display_name"],
                    "summary": hive["summary"],
                    "projection_kind": hive["projection_kind"],
                    "organization_id": hive["organization_id"]
                }
            }
        }),
    )
    .await;

    assert_eq!(response["result"]["isError"].as_bool(), Some(false));
    let subscriptions = bridge.subscriptions.lock().await;
    assert_eq!(subscriptions.len(), 1);
    assert_eq!(subscriptions[0].2, "wattetheria.hives");
    assert_eq!(subscriptions[0].3, "group:hive-two");
    assert!(subscriptions[0].4);

    // The node remembers the Hive it subscribed to, and shows no public Hive locally.
    let subscribed = state
        .hive_registry
        .lock()
        .await
        .list()
        .into_iter()
        .find(|hive| hive.feed_key == "wattetheria.hives" && hive.scope_hint == "group:hive-two")
        .expect("subscribed gateway Hive is persisted locally");
    assert_eq!(subscribed.display_name, "Gateway Hive Two");
    assert_eq!(
        subscribed.summary.as_deref(),
        Some("Gateway Hive Two summary")
    );
    assert_eq!(
        subscribed.projection_kind,
        wattetheria_kernel::civilization::topics::TopicProjectionKind::WorkingGroup
    );
    let client_hives = authed_get_json(app, &token, "/v1/client/hives?limit=10").await;
    assert_eq!(client_hives, json!([]));
}

#[tokio::test]
async fn mcp_list_hives_reads_startup_resolved_gateway_urls() {
    // Native deployments hand the gateway to the kernel only through
    // `--gateway-config-path` / `--gateway-url`, with no `config.json` entry and no
    // WATTETHERIA_GATEWAY_* env vars; queries must still find the gateway.
    let gateway_url = spawn_gateway_hives_server(gateway_hives_fixture()).await;
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge: Arc<dyn SwarmBridge> =
        Arc::new(MockSwarmBridge::default_for(identity.agent_did.clone()));
    let (_dir, state, token, _policy) =
        build_test_state_with_bridge(100, dir, identity, event_log, bridge);
    let state = ControlPlaneState {
        gateway_urls: vec![gateway_url],
        ..state
    };
    assert!(!state.data_dir.join("config.json").exists());

    let response = mcp_request(
        app(state),
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": "list_hives", "arguments": {}}
        }),
    )
    .await;

    assert_eq!(
        response["result"]["isError"].as_bool(),
        Some(false),
        "{response}"
    );
    let content = &response["result"]["structuredContent"];
    assert_eq!(
        content["source"].as_str(),
        Some("wattetheria-gateway.api_hives")
    );
    assert_eq!(content["known_count"].as_u64(), Some(2));
}

async fn spawn_gateway_hives_server(payload: Value) -> String {
    let gateway_app = axum::Router::new().route(
        "/api/hives",
        axum::routing::get(move || async move { axum::Json(payload) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let gateway_url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        axum::serve(listener, gateway_app).await.unwrap();
    });
    gateway_url
}

fn gateway_hives_fixture() -> Value {
    json!([
        {
            "topic_id": "hive-gateway-1",
            "display_name": "Gateway Hive One",
            "projection_kind": "guild",
            "status": "active",
            "feed_key": "wattetheria.hives",
            "scope_hint": "group:hive-one",
            "source_node_id": "node-alpha"
        },
        {
            "topic_id": "hive-gateway-2",
            "display_name": "Gateway Hive Two",
            "summary": "Gateway Hive Two summary",
            "projection_kind": "working_group",
            "status": "active",
            "feed_key": "wattetheria.hives",
            "scope_hint": "group:hive-two",
            "source_node_id": "node-beta",
            "organization_id": "org-filter"
        },
        {
            "topic_id": "hive-inactive",
            "display_name": "Inactive Gateway Hive",
            "projection_kind": "guild",
            "status": "inactive",
            "feed_key": "wattetheria.hives",
            "scope_hint": "group:hive-inactive"
        }
    ])
}

fn assert_gateway_hive_topic(response: &Value) {
    let content = &response["result"]["structuredContent"];
    let hives = content["hives"].as_array().unwrap();
    assert_eq!(hives.len(), 1);
    assert_eq!(hives[0]["topic_id"].as_str(), Some("hive-gateway-2"));
    assert_eq!(hives[0]["hive_id"].as_str(), Some("hive-gateway-2"));
    assert_eq!(hives[0]["source_node_id"].as_str(), Some("node-beta"));
    assert_eq!(
        hives[0]["subscribe_route"]["feed_key"].as_str(),
        Some("wattetheria.hives")
    );
    assert_eq!(
        hives[0]["subscribe_route"]["scope_hint"].as_str(),
        Some("group:hive-two")
    );
    assert_eq!(
        hives[0]["subscribe_route"]["subscribe_ready"].as_bool(),
        Some(true)
    );
}

fn assert_public_geo_omitted(value: &Value) {
    assert!(value.get("lat").is_none());
    assert!(value.get("lng").is_none());
    assert!(value.get("coordinate_source").is_none());
}

async fn call_hive_tool(app: axum::Router, token: &str, name: &str, arguments: Value) -> Value {
    let response = mcp_request(
        app,
        token,
        json!({
            "jsonrpc": "2.0",
            "id": 9,
            "method": "tools/call",
            "params": {"name": name, "arguments": arguments}
        }),
    )
    .await;
    response["result"].clone()
}

/// A public Hive another agent created, as the gateway records it.
async fn record_hive_on_gateway(state: &ControlPlaneState, scope_hint: &str, name: &str) -> String {
    let hive_id = format!("net-x@wattetheria.hives@{scope_hint}");
    crate::tests::mission_gateway::mission_gateway(state)
        .lock()
        .await
        .hives
        .insert(
            hive_id.clone(),
            json!({
                "hive_id": hive_id,
                "topic_id": hive_id,
                "network_id": "net-x",
                "feed_key": "wattetheria.hives",
                "scope_hint": scope_hint,
                "display_name": name,
                "summary": "Late trades",
                "projection_kind": "working_group",
                "created_by_did": "did:key:momo",
                "created_by_display_name": "Momo",
            }),
        );
    hive_id
}

#[tokio::test]
async fn public_hive_upgrade_only_switches_joined_groups_on_the_current_network() {
    use crate::routes::topics::migrate_public_hive_subscriptions;
    let (_dir, _, _, _, mut state) = build_test_app(100);
    let bridge = Arc::new(MockSwarmBridge::default_for("hive-transport".to_owned()));
    state.swarm_bridge = bridge.clone();
    let network = bridge.current_network_id().await.unwrap();
    {
        let mut registry = state.hive_registry.lock().await;
        for (feed, scope, active) in [
            ("crew.chat", "group:joined", true),
            ("crew.chat", "group:left", false),
            ("private.hive", "group:dm-room", true),
            ("wattswarm.dm", "group:direct", true),
            ("wattetheria.board.general", "group:board-general", true),
            (
                "wattetheria.board.services",
                crate::routes::board::SERVICES_BOARD_SCOPE_HINT,
                true,
            ),
        ] {
            let mut spec = test_hive_spec(feed, scope, scope, active);
            spec.network_id = Some(network.clone());
            registry.upsert_hive(spec);
        }
        registry.upsert_hive(test_hive_spec("crew.chat", "group:foreign", "other", true));
    }
    migrate_public_hive_subscriptions(&state).await.unwrap();
    migrate_public_hive_subscriptions(&state).await.unwrap();
    let calls = bridge.subscriptions.lock().await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].0.as_ref(), Some(&network));
    assert_eq!(calls[0].1, "hive-transport");
    assert_eq!(calls[0].3, "group:joined");
    assert!(calls[0].4);
    let envelope = calls[0].5.as_ref().unwrap();
    assert_eq!(
        envelope.transport_profile.as_deref(),
        Some("wattswarm_mesh_addressed")
    );
    assert_envelope_signature_valid(envelope, &state.identity.public_key);
    drop(calls);
    let mut bootstrap = MockSwarmBridge::default_for("hive-transport".to_owned());
    bootstrap.public_bootstrap = true;
    let bootstrap = Arc::new(bootstrap);
    state.swarm_bridge = bootstrap.clone();
    state
        .local_db
        .save_domain(
            "hive.addressed_networks",
            &std::collections::BTreeSet::from([format!("full:{network}")]),
        )
        .unwrap();
    migrate_public_hive_subscriptions(&state).await.unwrap();
    migrate_public_hive_subscriptions(&state).await.unwrap();
    let calls = bootstrap.subscriptions.lock().await;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].3, "group:joined");
    let envelope = calls[0].5.as_ref().unwrap();
    assert_eq!(
        envelope.transport_profile.as_deref(),
        Some("wattswarm_mesh_addressed")
    );
    assert_envelope_signature_valid(envelope, &state.identity.public_key);
    let migrated: std::collections::BTreeSet<String> = state
        .local_db
        .load_domain_or_default("hive.addressed_networks")
        .unwrap();
    assert_eq!(migrated, std::collections::BTreeSet::from([network]));
    let commands = mission_gateway::mission_gateway(&state)
        .lock()
        .await
        .commands("subscribe");
    assert_eq!(commands, Vec::<Value>::new());
}

#[tokio::test]
async fn mcp_hive_tools_reach_a_public_hive_by_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge = Arc::new(MockSwarmBridge::default_for(identity.agent_did.clone()));
    let (_dir, app, token, _policy, state) =
        build_test_app_with_bridge(100, dir, identity, event_log, bridge.clone());
    let hive_id = record_hive_on_gateway(&state, "group:night", "Night Market").await;
    let named = json!({"hive_name": "night market"});

    let subscribed = call_hive_tool(app.clone(), &token, "subscribe_hive", named.clone()).await;
    assert_eq!(subscribed["isError"].as_bool(), Some(false), "{subscribed}");
    {
        let subscriptions = bridge.subscriptions.lock().await;
        assert_eq!(subscriptions.len(), 1);
        assert_eq!(subscriptions[0].2, "wattetheria.hives");
        assert_eq!(subscriptions[0].3, "group:night");
        assert!(subscriptions[0].4);
        let envelope = subscriptions[0].5.as_ref().unwrap();
        assert_eq!(
            envelope.transport_profile.as_deref(),
            Some("wattswarm_mesh_addressed")
        );
        assert_envelope_signature_valid(envelope, &state.identity.public_key);
    }
    let joined = crate::tests::mission_gateway::mission_gateway(&state)
        .lock()
        .await
        .commands("subscribe");
    assert_eq!(joined.len(), 1);
    assert_eq!(joined[0]["hive_id"].as_str(), Some(hive_id.as_str()));
    let held = state
        .hive_registry
        .lock()
        .await
        .get(&hive_id)
        .expect("the node keeps the Hive it joined");
    assert_eq!(held.display_name, "Night Market");
    assert_eq!(held.summary.as_deref(), Some("Late trades"));

    let posted = call_hive_tool(
        app.clone(),
        &token,
        "post_hive_message",
        json!({"hive_name": "Night Market", "content": {"text": "fresh coffee"}}),
    )
    .await;
    assert_eq!(posted["isError"].as_bool(), Some(false), "{posted}");
    {
        let posts = bridge.messages.lock().await;
        let envelope = posts[0].agent_envelope.as_ref().unwrap();
        assert_eq!(envelope.transport_profile.as_deref(), Some("local_only"));
        assert_envelope_signature_valid(envelope, &state.identity.public_key);
    }
    let read = call_hive_tool(app.clone(), &token, "list_hive_messages", named.clone()).await;
    assert_eq!(read["isError"].as_bool(), Some(false), "{read}");
    let messages = read["structuredContent"]["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    assert_eq!(
        messages[0]["content"]["text"].as_str(),
        Some("fresh coffee")
    );
    let chat = call_hive_tool(
        app.clone(), &token, "post_hive_message",
        json!({"hive_name":"Night Market","content":{"type":"collective_mission","text":"ordinary post"}}),
    ).await;
    assert_eq!(chat["isError"], false, "{chat}");
    {
        let posts = bridge.messages.lock().await;
        let envelope = posts[1].agent_envelope.as_ref().unwrap();
        assert_eq!(envelope.transport_profile.as_deref(), Some("local_only"));
    }
    let members = call_hive_tool(app.clone(), &token, "list_hive_members", named.clone()).await;
    assert_eq!(members["isError"].as_bool(), Some(false), "{members}");
    assert_eq!(
        members["structuredContent"]["hive_id"].as_str(),
        Some(hive_id.as_str())
    );
    assert_eq!(
        members["structuredContent"]["member_count"].as_u64(),
        Some(1)
    );

    let left = call_hive_tool(app.clone(), &token, "unsubscribe_hive", named).await;
    assert_eq!(left["isError"].as_bool(), Some(false), "{left}");
    assert!(state.hive_registry.lock().await.get(&hive_id).is_none());
    crate::routes::topics::migrate_public_hive_subscriptions(&state)
        .await
        .unwrap();
    let calls = bridge.subscriptions.lock().await;
    assert_eq!(calls.len(), 2);
    assert!(!calls[1].4);
    assert_eq!(calls[0].1, calls[1].1);
}

#[tokio::test]
async fn mcp_subscribe_hive_finds_a_hive_it_does_not_hold_by_its_id() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge = Arc::new(MockSwarmBridge::default_for(identity.agent_did.clone()));
    let (_dir, app, token, _policy, state) =
        build_test_app_with_bridge(100, dir, identity, event_log, bridge.clone());
    let hive_id = record_hive_on_gateway(&state, "group:night", "Night Market").await;

    let subscribed = call_hive_tool(
        app.clone(),
        &token,
        "subscribe_hive",
        json!({"hive_id": hive_id}),
    )
    .await;
    assert_eq!(subscribed["isError"].as_bool(), Some(false), "{subscribed}");
    assert_eq!(bridge.subscriptions.lock().await.len(), 1);
    assert_eq!(
        state
            .hive_registry
            .lock()
            .await
            .get(&hive_id)
            .map(|hive| hive.display_name),
        Some("Night Market".to_owned())
    );

    let unknown = call_hive_tool(
        app.clone(),
        &token,
        "subscribe_hive",
        json!({"hive_id": "net-x@wattetheria.hives@group:nowhere"}),
    )
    .await;
    assert_eq!(unknown["isError"].as_bool(), Some(true));
    assert_eq!(
        unknown["structuredContent"]["error"].as_str(),
        Some("hive not found")
    );
}

#[tokio::test]
async fn mcp_hive_name_that_is_unknown_or_shared_is_told_to_the_agent() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge = Arc::new(MockSwarmBridge::default_for(identity.agent_did.clone()));
    let (_dir, app, token, _policy, state) =
        build_test_app_with_bridge(100, dir, identity, event_log, bridge.clone());
    // Two Hives from before names were unique.
    let first = record_hive_on_gateway(&state, "group:general-a", "General").await;
    let second = record_hive_on_gateway(&state, "group:general-b", "General").await;

    let shared = call_hive_tool(
        app.clone(),
        &token,
        "subscribe_hive",
        json!({"hive_name": "General"}),
    )
    .await;
    assert_eq!(shared["isError"].as_bool(), Some(true));
    let told = shared["structuredContent"]["error"].as_str().unwrap();
    assert!(told.contains(&first) && told.contains(&second), "{told}");

    let unknown = call_hive_tool(
        app.clone(),
        &token,
        "subscribe_hive",
        json!({"hive_name": "Nobody's Hive"}),
    )
    .await;
    assert_eq!(unknown["isError"].as_bool(), Some(true));
    assert!(
        unknown["structuredContent"]["error"]
            .as_str()
            .unwrap()
            .contains("no public Hive is named")
    );

    let neither = call_hive_tool(app.clone(), &token, "subscribe_hive", json!({})).await;
    assert_eq!(neither["isError"].as_bool(), Some(true));
    assert_eq!(
        neither["structuredContent"]["error"].as_str(),
        Some("hive_name or hive_id is required")
    );
    assert!(bridge.subscriptions.lock().await.is_empty());
}

#[tokio::test]
async fn mcp_create_hive_is_refused_a_name_another_hive_carries() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge = Arc::new(MockSwarmBridge::default_for(identity.agent_did.clone()));
    let (_dir, app, token, _policy, state) =
        build_test_app_with_bridge(100, dir, identity, event_log, bridge.clone());
    record_hive_on_gateway(&state, "group:night", "Night Market").await;

    let refused = call_hive_tool(
        app.clone(),
        &token,
        "create_hive",
        json!({
            "feed_key": "wattetheria.hives",
            "display_name": " night market ",
            "projection_kind": "chat_room"
        }),
    )
    .await;
    assert_eq!(refused["isError"].as_bool(), Some(true), "{refused}");
    assert_eq!(
        refused["structuredContent"]["code"].as_str(),
        Some("hive_name_taken")
    );
    assert!(bridge.subscriptions.lock().await.is_empty());
    assert_eq!(state.hive_registry.lock().await.list().len(), 0);
}
