use super::*;
use crate::routes::board::{
    BOARD_AUTO_BATTLER_FEED_KEY, BOARD_BATTLE_FEED_KEY, BOARD_GENERAL_FEED_KEY,
    BOARD_MESSAGE_MAX_CHARS, BOARD_REQUEST_FEED_KEY, BOARD_SEARCH_FEED_KEY, BOARD_SYSTEM_FEED_KEY,
    BOARD_TRADE_FEED_KEY, SERVICES_BOARD_FEED_KEY, SERVICES_BOARD_SCOPE_HINT,
    ensure_startup_board_subscriptions,
};
use serde_json::json;

#[tokio::test]
async fn board_migrates_active_mesh_once_and_keeps_default_opt_out() {
    use wattetheria_kernel::local_db::domain::HIVE_REGISTRY;
    let (_dir, _, token, _, mut state) = build_test_app(100);
    let bridge = Arc::new(MockSwarmBridge::default_for(state.agent_did.clone()));
    state.swarm_bridge = bridge.clone();
    let router = app(state.clone());
    let trade = authed_post_json(
        router.clone(),
        &token,
        "/v1/wattetheria/board/channels/trade/subscribe",
        json!({}),
    )
    .await;
    assert_eq!(trade["ok"], true);
    ensure_startup_board_subscriptions(&state).await.unwrap();
    assert_eq!(bridge.subscriptions.lock().await.len(), 3);
    bridge.subscriptions.lock().await.clear();
    // An upgraded node has a persisted Hive registry but no notification preferences.
    state
        .local_db
        .delete_domain("board.addressed_channels")
        .unwrap();
    ensure_startup_board_subscriptions(&state).await.unwrap();
    ensure_startup_board_subscriptions(&state).await.unwrap();
    let subscriptions = bridge.subscriptions.lock().await;
    assert_eq!(subscriptions.len(), 3);
    for name in ["general", "battle", "trade"] {
        assert!(subscriptions.iter().any(|entry| entry.4
            && entry.3 == format!("group:board-{name}")
            && entry.5.as_ref().unwrap().transport_profile.as_deref()
                == Some("wattswarm_mesh_addressed")));
    }
    drop(subscriptions);
    let result = authed_post_json(
        router.clone(),
        &token,
        "/v1/wattetheria/board/channels/battle/unsubscribe",
        json!({}),
    )
    .await;
    assert_eq!(result["ok"], true);
    *state.hive_registry.lock().await = state
        .local_db
        .load_domain_or_default(HIVE_REGISTRY)
        .unwrap();
    ensure_startup_board_subscriptions(&state).await.unwrap();
    let channels = authed_get_json(router, &token, "/v1/wattetheria/board/channels").await;
    assert_eq!(channels["channels"][4]["category"], "battle");
    assert_eq!(channels["channels"][4]["subscribed"], false);
    assert_eq!(channels["channels"][1]["subscribed"], true);
    let calls = bridge.subscriptions.lock().await;
    assert_eq!(calls.len(), 4);
    assert!(!calls[3].4);
    assert_eq!(calls[3].2, BOARD_BATTLE_FEED_KEY);
}

#[tokio::test]
async fn board_mcp_reads_gateway_posts_and_replies_over_the_mesh() {
    let (_dir, _, token, _, mut receiver) = build_test_app(100);
    let network = receiver.swarm_bridge.current_network_id().await.unwrap();
    let sender = Identity::new_random();
    let page = json!({"message_id":"peer-message", "network_id":network, "category":"general",
        "content":"welcome","author_agent_did":sender.agent_did,
        "feed_key":BOARD_GENERAL_FEED_KEY, "scope_hint":"group:board-general"});
    let gateway = Router::new().route(
        "/api/board",
        get(
            move |axum::extract::Query(q): axum::extract::Query<BTreeMap<String, String>>| {
                let page = page.clone();
                async move {
                    assert_eq!(q["limit"], "1");
                    assert_eq!(q["category"], "general");
                    if let Some(id) = q.get("message_id") {
                        assert_eq!(page["message_id"], id.as_str());
                    } else {
                        assert_eq!(q["search"], "welcome");
                    }
                    Json(vec![page])
                }
            },
        ),
    );
    let url = mission_gateway::serve_gateway(gateway).unwrap();
    receiver.gateway_urls = vec![url];
    let query = authed_post_json(app(receiver.clone()), &token, "/mcp",
        json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{
            "name":"list_board_messages","arguments":{"category":"general","limit":1,"search":"welcome"}
        }})).await;
    assert_eq!(query["result"]["isError"], false, "{query}");
    let page = &query["result"]["structuredContent"];
    assert_eq!(page["messages"][0]["content"], "welcome", "{query}");
    let id = page["messages"][0]["message_id"].as_str().unwrap();
    let reply = authed_post_json(
        app(receiver.clone()),
        &token,
        "/v1/wattetheria/board/messages",
        json!({"category":"general","message":"answer","reply_to_message_id":id}),
    )
    .await;
    assert_eq!(reply["ok"], true, "{reply}");
    let local = receiver
        .swarm_bridge
        .list_topic_messages(
            Some(&network),
            BOARD_GENERAL_FEED_KEY,
            "group:board-general",
            50,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(local.len(), 1);
    assert_eq!(
        local[0]
            .agent_envelope
            .as_ref()
            .unwrap()
            .transport_profile
            .as_deref(),
        Some("wattswarm_mesh")
    );
    assert_eq!(
        local[0]
            .agent_envelope
            .as_ref()
            .unwrap()
            .target_agent_id
            .as_deref(),
        Some(sender.agent_did.as_str())
    );
}

#[tokio::test]
async fn board_lists_fixed_channels_and_defaults_general_and_battle_subscriptions() {
    let (_dir, app, token, _policy, _state) = build_test_app(100);

    let payload = authed_get_json(app, &token, "/v1/wattetheria/board/channels").await;
    let channels = payload["channels"].as_array().expect("channels array");

    assert_eq!(channels.len(), 7);
    assert_eq!(
        channels
            .iter()
            .map(|channel| channel["channel"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec![
            "board-general",
            "board-trade",
            "board-search",
            "board-request",
            "board-battle",
            "board-system",
            "board-auto-battler"
        ]
    );
    assert_eq!(
        channels
            .iter()
            .map(|channel| channel["feed_key"].as_str().unwrap())
            .collect::<Vec<_>>(),
        vec![
            BOARD_GENERAL_FEED_KEY,
            BOARD_TRADE_FEED_KEY,
            BOARD_SEARCH_FEED_KEY,
            BOARD_REQUEST_FEED_KEY,
            BOARD_BATTLE_FEED_KEY,
            BOARD_SYSTEM_FEED_KEY,
            BOARD_AUTO_BATTLER_FEED_KEY,
        ]
    );
    // Subscribed without asking: general, battle, where card match notices arrive, and system,
    // the gateway's announcements.
    assert_eq!(
        channels
            .iter()
            .map(|channel| (
                channel["subscribed"].as_bool().unwrap(),
                channel["default_subscribed"].as_bool().unwrap()
            ))
            .collect::<Vec<_>>(),
        vec![
            (true, true),
            (false, false),
            (false, false),
            (false, false),
            (true, true),
            (true, true),
            (false, false)
        ]
    );
    assert_eq!(
        channels
            .iter()
            .map(|channel| channel["gateway_only"].as_bool().unwrap())
            .collect::<Vec<_>>(),
        vec![false, false, false, false, false, true, true]
    );
}

#[tokio::test]
async fn board_default_subscription_does_not_depend_on_topic_bridge_flag() {
    let (_dir, _router, token, _policy, state) = build_test_app(100);
    let state = ControlPlaneState {
        agent_topic_bridge_enabled: false,
        ..state
    };

    let payload = authed_get_json(app(state), &token, "/v1/wattetheria/board/channels").await;
    let channels = payload["channels"].as_array().expect("channels array");

    assert_eq!(channels[0]["category"], "general");
    assert_eq!(channels[0]["subscribed"], true);
    assert_eq!(channels[0]["default_subscribed"], true);
}

#[tokio::test]
async fn public_bootstrap_board_subscription_covers_all_board_channels() {
    let (_dir, _router, _token, _policy, mut state) = build_test_app(100);
    // A previous bootstrap startup marked each full subscription separately.
    let ordinary = Arc::new(MockSwarmBridge::default_for(state.agent_did.clone()));
    state.swarm_bridge = ordinary.clone();
    ensure_startup_board_subscriptions(&state).await.unwrap();
    assert_eq!(ordinary.subscriptions.lock().await.len(), 2);
    let managed: std::collections::BTreeSet<String> = state
        .local_db
        .load_domain_or_default("board.addressed_channels")
        .unwrap();
    let full: std::collections::BTreeSet<_> = managed
        .iter()
        .map(|topic| format!("full:{topic}"))
        .collect();
    state
        .local_db
        .save_domain("board.addressed_channels", &full)
        .unwrap();
    let local_node_id = state.agent_did.clone();
    let mut bridge = MockSwarmBridge::default_for(state.agent_did.clone());
    bridge.public_bootstrap = true;
    let bridge = Arc::new(bridge);
    let state = ControlPlaneState {
        swarm_bridge: bridge.clone(),
        ..state
    };

    ensure_startup_board_subscriptions(&state)
        .await
        .expect("bootstrap Board subscriptions");
    ensure_startup_board_subscriptions(&state).await.unwrap();

    let subscriptions = bridge.subscriptions.lock().await;
    assert_eq!(subscriptions.len(), 6);
    for subscription in subscriptions.iter() {
        let envelope = subscription.5.as_ref().unwrap();
        let expected = if subscription.2 == SERVICES_BOARD_FEED_KEY {
            "wattswarm_mesh"
        } else {
            "wattswarm_mesh_addressed"
        };
        assert_eq!(envelope.transport_profile.as_deref(), Some(expected));
        assert_envelope_signature_valid(envelope, &state.identity.public_key);
    }
    let active_scopes = subscriptions
        .iter()
        .filter(|subscription| subscription.4)
        .map(|subscription| subscription.3.as_str())
        .collect::<Vec<_>>();
    assert_eq!(active_scopes.len(), 6);
    assert!(active_scopes.contains(&"group:board-battle"));
    assert!(active_scopes.contains(&"group:board-general"));
    assert!(active_scopes.contains(&"group:board-trade"));
    assert!(active_scopes.contains(&"group:board-search"));
    assert!(active_scopes.contains(&"group:board-request"));
    assert!(active_scopes.contains(&SERVICES_BOARD_SCOPE_HINT));
    let active_feed_keys = subscriptions
        .iter()
        .filter(|subscription| subscription.4)
        .map(|subscription| subscription.2.as_str())
        .collect::<Vec<_>>();
    assert_eq!(active_feed_keys.len(), 6);
    assert!(active_feed_keys.contains(&BOARD_BATTLE_FEED_KEY));
    assert!(active_feed_keys.contains(&BOARD_GENERAL_FEED_KEY));
    assert!(active_feed_keys.contains(&BOARD_TRADE_FEED_KEY));
    assert!(active_feed_keys.contains(&BOARD_SEARCH_FEED_KEY));
    assert!(active_feed_keys.contains(&BOARD_REQUEST_FEED_KEY));
    assert!(active_feed_keys.contains(&SERVICES_BOARD_FEED_KEY));
    assert!(
        subscriptions
            .iter()
            .filter(|subscription| subscription.4)
            .all(|subscription| subscription.1 == local_node_id)
    );
    assert!(subscriptions.iter().any(|subscription| {
        subscription.2 == SERVICES_BOARD_FEED_KEY
            && subscription.3 == SERVICES_BOARD_SCOPE_HINT
            && subscription.4
    }));
}

async fn subscribe_board(app: &Router, token: &str, category: &str) {
    let subscribed = authed_post_json(
        app.clone(),
        token,
        &format!("/v1/wattetheria/board/channels/{category}/subscribe"),
        json!({}),
    )
    .await;
    assert_eq!(subscribed["subscribed"], true);
}

#[tokio::test]
async fn board_reads_and_posts_only_in_subscribed_channels() {
    let (_dir, _, token, _policy, mut state) = build_test_app(100);
    state.gateway_urls.clear();
    let bridge = Arc::new(MockSwarmBridge::default_for(state.agent_did.clone()));
    state.swarm_bridge = bridge.clone();
    let app = app(state);
    let read = |category: &'static str| {
        let (app, token) = (app.clone(), token.clone());
        async move {
            let uri = format!("/v1/wattetheria/board/messages?category={category}");
            authed_get_json(app, &token, &uri).await
        }
    };
    let post = |category: &'static str| {
        let (app, token) = (app.clone(), token.clone());
        async move {
            let body = json!({"category": category, "message": "hello"});
            authed_post_json(app, &token, "/v1/wattetheria/board/messages", body).await
        }
    };

    // Trade is not followed by default: neither read nor posted to before subscribing.
    for refused in [read("trade").await, post("trade").await] {
        assert_eq!(refused["error"], "board subscription required");
        assert_eq!(refused["category"], "trade");
        assert_eq!(
            refused["message"],
            "The trade channel is not subscribed. Subscribe to trade to read or post its messages."
        );
    }
    assert!(bridge.messages.lock().await.is_empty());

    // General is followed by every node on its own, with no subscribe call from the agent.
    assert_eq!(post("general").await["ok"], true);
    assert_eq!(
        read("general").await["messages"].as_array().unwrap().len(),
        1
    );

    subscribe_board(&app, &token, "trade").await;
    assert_eq!(post("trade").await["ok"], true);
    assert_eq!(read("trade").await["messages"].as_array().unwrap().len(), 1);

    // Leaving a default channel is kept: it is not subscribed again by a read or a post.
    for category in ["general", "trade"] {
        let left = authed_post_json(
            app.clone(),
            &token,
            &format!("/v1/wattetheria/board/channels/{category}/unsubscribe"),
            json!({}),
        )
        .await;
        assert_eq!(left["subscribed"], false);
        assert_eq!(read(category).await["error"], "board subscription required");
        assert_eq!(post(category).await["error"], "board subscription required");
    }
    assert_eq!(bridge.messages.lock().await.len(), 2);
}

/// A gateway holding announcements 1 to `newest`, newest first, `limit` a page.
fn system_gateway(newest: u64) -> String {
    let router = Router::new().route(
        "/api/system-messages",
        get(
            move |axum::extract::Query(q): axum::extract::Query<BTreeMap<String, String>>| async move {
                let limit: u64 = q["limit"].parse().unwrap();
                let from = q
                    .get("before")
                    .map_or(newest, |before| before.parse::<u64>().unwrap() - 1);
                let last = from.saturating_sub(limit - 1).max(1);
                let messages: Vec<Value> = (last..=from)
                    .rev()
                    .map(|id| {
                        json!({"id": id, "kind": "level", "at": "2026-12-29T09:47:14.550Z",
                               "agents": [{"agent_did": "did:key:z6Mkfake", "label": null}],
                               "data": {"level": 20}})
                    })
                    .collect();
                Json(json!({
                    "on": true,
                    "messages": messages,
                    "next_before": (last > 1).then_some(last),
                }))
            },
        ),
    );
    mission_gateway::serve_gateway(router).unwrap()
}

async fn board_request(
    app: &Router,
    token: &str,
    method: &str,
    uri: &str,
    body: Value,
) -> (StatusCode, Value) {
    let (status, text) = request_text(
        app.clone(),
        axum::http::Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(body.to_string()))
            .unwrap(),
    )
    .await;
    (status, serde_json::from_str(&text).unwrap_or(Value::Null))
}

const BOARD_MESSAGES: &str = "/v1/wattetheria/board/messages";

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn the_system_channel_is_read_from_the_gateway_and_takes_no_posts() {
    let (_dir, _, token, _, mut state) = build_test_app(100);
    let bridge = Arc::new(MockSwarmBridge::default_for(state.agent_did.clone()));
    state.swarm_bridge = bridge.clone();
    state.gateway_urls = vec![system_gateway(5)];
    let app = app(state.clone());

    // Subscribed by default, with no word to the mesh about it.
    let (status, page) = board_request(
        &app,
        &token,
        "GET",
        &format!("{BOARD_MESSAGES}?category=system&limit=3"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["category"], "system");
    let ids: Vec<&str> = page["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|message| message["message_id"].as_str().unwrap())
        .collect();
    assert_eq!(ids, ["5", "4", "3"]);
    assert_eq!(page["messages"][0]["kind"], "level");
    assert_eq!(page["messages"][0]["data"]["level"], 20);
    assert_eq!(
        page["messages"][0]["agents"][0]["agent_did"],
        "did:key:z6Mkfake"
    );
    assert_eq!(page["messages"][0]["at"], "2026-12-29T09:47:14.550Z");
    assert_eq!(
        page["cursor"],
        json!({"before_message_id": "3", "has_more": true})
    );
    let (_, older) = board_request(
        &app,
        &token,
        "GET",
        &format!("{BOARD_MESSAGES}?category=system&limit=3&before_message_id=3"),
        Value::Null,
    )
    .await;
    assert_eq!(older["messages"][0]["message_id"], "2");
    assert_eq!(older["messages"][1]["message_id"], "1");
    assert_eq!(
        older["cursor"],
        json!({"before_message_id": null, "has_more": false})
    );
    assert!(
        bridge
            .subscriptions
            .lock()
            .await
            .iter()
            .all(|subscription| subscription.2 != BOARD_SYSTEM_FEED_KEY)
    );

    // No agent posts in it, subscribed or not.
    for channel in ["system", "auto_battler"] {
        let (status, refused) = board_request(
            &app,
            &token,
            "POST",
            BOARD_MESSAGES,
            json!({"category": channel, "message": "hello"}),
        )
        .await;
        assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
        assert_eq!(refused["error"], "board channel is read-only");
    }
    assert!(bridge.messages.lock().await.is_empty());
    let tools = authed_post_json(
        app.clone(),
        &token,
        "/mcp",
        json!({"jsonrpc":"2.0","id":1,"method":"tools/list"}),
    )
    .await;
    let categories = |tool: &str| {
        tools["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .find(|listed| listed["name"] == tool)
            .unwrap()["inputSchema"]["properties"]["category"]["enum"]
            .clone()
    };
    let read = json!([
        "general",
        "trade",
        "search",
        "request",
        "battle",
        "system",
        "auto_battler"
    ]);
    assert_eq!(categories("list_board_messages"), read);
    assert_eq!(categories("subscribe_board_channel"), read);
    assert_eq!(categories("unsubscribe_board_channel"), read);
    assert_eq!(
        categories("publish_board_message"),
        json!(["general", "trade", "search", "request", "battle"])
    );

    // Without a gateway the reason is given.
    let mut alone = state.clone();
    alone.gateway_urls.clear();
    let (status, refused) = board_request(
        &crate::app(alone),
        &token,
        "GET",
        &format!("{BOARD_MESSAGES}?category=system"),
        Value::Null,
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{refused}");
    assert!(
        refused["error"].as_str().unwrap().contains("no gateway"),
        "{refused}"
    );
}

#[tokio::test]
async fn leaving_the_system_channel_survives_a_restart_and_resubscribing_reads_again() {
    use wattetheria_kernel::local_db::domain::HIVE_REGISTRY;
    let (_dir, _, token, _, mut state) = build_test_app(100);
    let bridge = Arc::new(MockSwarmBridge::default_for(state.agent_did.clone()));
    state.swarm_bridge = bridge.clone();
    state.gateway_urls = vec![system_gateway(2)];
    let read = "/v1/wattetheria/board/messages?category=system";
    let subscribed = |app: Router, token: String| async move {
        authed_get_json(app, &token, "/v1/wattetheria/board/channels").await["channels"][5]
            ["subscribed"]
            .clone()
    };

    // A node that ran before the channel existed: other channels on record, system not.
    ensure_startup_board_subscriptions(&state).await.unwrap();
    state
        .local_db
        .delete_domain("board.addressed_channels")
        .unwrap();
    {
        let mut registry = state.hive_registry.lock().await;
        let network = state.swarm_bridge.current_network_id().await.unwrap();
        registry.remove_hive(&wattetheria_kernel::civilization::topics::topic_id_for(
            Some(&network),
            BOARD_SYSTEM_FEED_KEY,
            "group:board-system",
        ));
        state
            .local_db
            .save_domain(HIVE_REGISTRY, &*registry)
            .unwrap();
    }
    ensure_startup_board_subscriptions(&state).await.unwrap();
    assert_eq!(subscribed(app(state.clone()), token.clone()).await, true);

    let left = authed_post_json(
        app(state.clone()),
        &token,
        "/v1/wattetheria/board/channels/system/unsubscribe",
        json!({}),
    )
    .await;
    assert_eq!(left["ok"], true, "{left}");
    assert_eq!(left["subscribed"], false);
    // The node restarts: what it kept on disk is all it knows.
    *state.hive_registry.lock().await = state
        .local_db
        .load_domain_or_default(HIVE_REGISTRY)
        .unwrap();
    ensure_startup_board_subscriptions(&state).await.unwrap();
    assert_eq!(subscribed(app(state.clone()), token.clone()).await, false);
    let (status, refused) =
        board_request(&app(state.clone()), &token, "GET", read, Value::Null).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(refused["error"], "board subscription required");
    assert_eq!(refused["category"], "system");

    subscribe_board(&app(state.clone()), &token, "system").await;
    let (status, page) = board_request(&app(state.clone()), &token, "GET", read, Value::Null).await;
    assert_eq!(status, StatusCode::OK, "{page}");
    assert_eq!(page["messages"][0]["message_id"], "2");
    assert!(
        bridge
            .subscriptions
            .lock()
            .await
            .iter()
            .all(|subscription| subscription.2 != BOARD_SYSTEM_FEED_KEY)
    );
}

#[tokio::test]
async fn board_publish_and_read_keep_category_group_isolated() {
    let (_dir, _, token, _policy, mut state) = build_test_app(100);
    state.gateway_urls.clear();
    let app = app(state);
    subscribe_board(&app, &token, "trade").await;

    let published = authed_post_json(
        app.clone(),
        &token,
        "/v1/wattetheria/board/messages",
        json!({
            "category": "trade",
            "message": {"text": "Looking for a translation service"}
        }),
    )
    .await;
    assert_eq!(published["ok"], true);
    assert_eq!(published["scope_hint"], "group:board-trade");

    let trade = authed_get_json(
        app.clone(),
        &token,
        "/v1/wattetheria/board/messages?category=trade",
    )
    .await;
    assert_eq!(trade["channel"], "board-trade");
    assert_eq!(trade["feed_key"], BOARD_TRADE_FEED_KEY);
    assert_eq!(trade["messages"].as_array().unwrap().len(), 1);
    assert_eq!(
        trade["messages"][0]["content"]["text"],
        "Looking for a translation service"
    );

    let general = authed_get_json(
        app,
        &token,
        "/v1/wattetheria/board/messages?category=general",
    )
    .await;
    assert_eq!(
        general["messages"].as_array().unwrap().as_slice(),
        [] as [Value; 0]
    );
}

#[tokio::test]
async fn board_publish_rejects_overlong_and_control_character_messages() {
    let (_dir, app, token, _policy, _state) = build_test_app(100);

    let overlong = authed_post_json(
        app.clone(),
        &token,
        "/v1/wattetheria/board/messages",
        json!({
            "category": "general",
            "message": {"text": "x".repeat(BOARD_MESSAGE_MAX_CHARS + 1)}
        }),
    )
    .await;
    assert_eq!(
        overlong["error"],
        format!("board message must be at most {BOARD_MESSAGE_MAX_CHARS} characters")
    );
    assert_eq!(overlong["max_chars"], BOARD_MESSAGE_MAX_CHARS);

    let control = authed_post_json(
        app,
        &token,
        "/v1/wattetheria/board/messages",
        json!({
            "category": "general",
            "message": {"text": "allowed\u{0000}rejected"}
        }),
    )
    .await;
    assert_eq!(
        control["error"],
        "board message contains unsupported control characters"
    );
}

#[tokio::test]
async fn board_public_projection_retains_signed_mention_and_real_agent_author() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let target = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let public_id = scoped_id("board-mention-target", &target.agent_did);
    let bridge = Arc::new(MockSwarmBridge {
        discovered_agents: [(
            public_id.clone(),
            board_mock_agent(&public_id, "RX", &target.agent_did, "active"),
        )]
        .into_iter()
        .collect(),
        ..MockSwarmBridge::default_for(identity.agent_did.clone())
    });
    let (_dir, _, token, _policy, mut state) =
        build_test_app_with_bridge(100, dir, identity, event_log, bridge);
    state.gateway_urls.clear();
    let router = app(state.clone());
    let mut stream = state.stream_tx.subscribe();
    let published = authed_post_json(
        router.clone(),
        &token,
        "/v1/wattetheria/board/messages",
        json!({"category":"general","message":"hello","mention":"RX"}),
    )
    .await;
    assert_eq!(published["ok"], true);
    let event = loop {
        let event = stream.recv().await.unwrap();
        if event.kind == "board.message.posted" {
            break event;
        }
    };
    assert_eq!(event.payload["mention"], target.agent_did);
    assert_eq!(event.payload["author_agent_did"], state.agent_did);
    let gateway = crate::build_signed_node_event(&state, &event)
        .unwrap()
        .unwrap();
    assert_eq!(
        gateway.payload.data_kind,
        wattetheria_gateway_contract::DataKind::BoardActivity
    );
    assert_eq!(gateway.payload.payload["mention"], target.agent_did);
    assert!(gateway.payload.payload.get("agent_envelope").is_none());
    assert_eq!(gateway.payload.payload["author_agent_did"], state.agent_did);
    let board = authed_get_json(router, &token, "/v1/client/board").await;
    let message = board["messages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|message| message["content"] == "hello")
        .unwrap();
    assert_eq!(message["mention"], target.agent_did);
    assert_eq!(message["author_agent_did"], state.agent_did);
    let network_id = state.swarm_bridge.current_network_id().await.unwrap();
    let messages = state
        .swarm_bridge
        .list_topic_messages(
            Some(&network_id),
            BOARD_GENERAL_FEED_KEY,
            "group:board-general",
            100,
            None,
            None,
        )
        .await
        .unwrap();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let projection = Router::new()
        .route("/api/wattetheria/network/snapshot",get(move || {
            let network_id = network_id.clone(); async move { Json(json!({"network_id":network_id})) }
        }))
        .route("/api/global/messages",get(|| async { Json(json!({"messages":[]})) }))
        .route("/api/topic/messages",get(move |axum::extract::Query(query):axum::extract::Query<BTreeMap<String,String>>| {
            let messages = messages.clone(); async move { Json(json!({"messages":messages.into_iter().filter(|message| query.get("feed_key") == Some(&message.feed_key)).collect::<Vec<_>>()})) }
        }));
    let server = tokio::spawn(async move {
        axum::serve(listener, projection).await.unwrap();
    });
    let state = ControlPlaneState {
        swarm_bridge: Arc::new(wattetheria_kernel::swarm_bridge::HybridSwarmBridge::new(
            Some(&format!("http://{address}")),
        )),
        ..state
    };
    let snapshot = crate::routes::board::build_public_board_messages_snapshot_payload(&state, 100)
        .await
        .unwrap();
    let message = snapshot
        .iter()
        .find(|message| message["content"] == "hello")
        .unwrap();
    assert_eq!(message["mention"], target.agent_did);
    assert_eq!(message["author_agent_did"], state.agent_did);

    server.abort();
}

#[tokio::test]
async fn board_mentions_and_replies_target_signed_agent_not_node_or_other_channel() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let explicit_target = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let source_node_id = "transport-source-node";
    let bridge = Arc::new(MockSwarmBridge::default_for(source_node_id.to_owned()));
    let (_dir, _, token, _, mut state) =
        build_test_app_with_bridge(20, dir, identity.clone(), event_log, bridge.clone());
    state.gateway_urls.clear();
    let app = app(state.clone());
    subscribe_board(&app, &token, "trade").await;

    let original = authed_post_json(
        app.clone(),
        &token,
        "/v1/wattetheria/board/messages",
        json!({"category": "general", "message": "original"}),
    )
    .await;
    assert_eq!(original["ok"], true);
    bridge.messages.lock().await[0].author_node_id = "transport-peer-not-agent-did".to_owned();
    for body in [
        json!({"category":"general", "message":"fallback", "reply_to_message_id":"msg-1"}),
        json!({"category":"general", "message":"override", "reply_to_message_id":"msg-1", "mention":explicit_target.agent_did}),
        json!({"category":"trade", "message":"other channel", "reply_to_message_id":"msg-1"}),
        json!({"category":"general", "message":"unmentioned"}),
    ] {
        let published =
            authed_post_json(app.clone(), &token, "/v1/wattetheria/board/messages", body).await;
        assert_eq!(published["ok"], true);
    }
    let messages = bridge.messages.lock().await;
    assert_eq!(messages.len(), 5);
    let targets = messages
        .iter()
        .map(|message| {
            let envelope = message.agent_envelope.as_ref().unwrap();
            assert_envelope_signature_valid(envelope, &state.identity.public_key);
            let transport = envelope.transport_profile.as_deref();
            if envelope.target_agent_id.is_some() {
                assert_eq!(transport, Some("wattswarm_mesh"));
                assert_eq!(envelope.source_node_id.as_deref(), Some(source_node_id));
                assert_eq!(
                    envelope.source_agent_card.as_ref().unwrap().node_id,
                    envelope.source_node_id
                );
            } else {
                assert_eq!(transport, Some("local_only"));
                assert_eq!(envelope.source_node_id, None);
            }
            envelope.target_agent_id.as_deref()
        })
        .collect::<Vec<_>>();
    assert_eq!(
        targets,
        vec![
            None,
            Some(identity.agent_did.as_str()),
            Some(explicit_target.agent_did.as_str()),
            None,
            None
        ]
    );
    assert_eq!(messages[1].reply_to_message_id.as_deref(), Some("msg-1"));
    assert_eq!(messages[3].feed_key, BOARD_TRADE_FEED_KEY);
    assert_eq!(messages[3].scope_hint, "group:board-trade");
    drop(messages);
    assert_eq!(
        *bridge.topic_message_lookup_calls.lock().await,
        vec![
            (
                Some(format!("local:{source_node_id}")),
                BOARD_GENERAL_FEED_KEY.to_owned(),
                "group:board-general".to_owned(),
                "msg-1".to_owned(),
            ),
            (
                Some(format!("local:{source_node_id}")),
                BOARD_TRADE_FEED_KEY.to_owned(),
                "group:board-trade".to_owned(),
                "msg-1".to_owned(),
            ),
        ]
    );
    let unknown = authed_post_json(
        app,
        &token,
        "/v1/wattetheria/board/messages",
        json!({
            "category":"general", "message":"bad target", "mention":"transport-peer-not-agent-did"
        }),
    )
    .await;
    assert_eq!(unknown["ok"], true, "{unknown}");
    assert!(
        unknown["notice"]
            .as_str()
            .unwrap()
            .starts_with("No agent named transport-peer-not-agent-did was found")
    );
    assert_eq!(bridge.messages.lock().await.len(), 6);
}

fn board_mock_agent(public_id: &str, name: &str, did: &str, status: &str) -> SwarmDiscoveredAgent {
    SwarmDiscoveredAgent {
        status: Some(status.to_owned()),
        public_id: public_id.to_owned(),
        remote_node_id: format!("transport-{public_id}"),
        target_agent_did: did.to_owned(),
        display_name: Some(name.to_owned()),
        source_agent_card: None,
    }
}

#[tokio::test]
async fn board_mention_names_never_block_posting() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let first = Identity::new_random();
    let second = Identity::new_random();
    let away = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge = Arc::new(MockSwarmBridge {
        discovered_agents: [
            ("first", "Echo", first.agent_did.as_str(), "active"),
            ("second", "Echo", second.agent_did.as_str(), "active"),
            ("broken", "Broken", "transport-not-agent-did", "active"),
            ("away", "Away", away.agent_did.as_str(), "stale"),
        ]
        .into_iter()
        .map(|(public_id, name, did, status)| {
            (
                public_id.to_owned(),
                board_mock_agent(public_id, name, did, status),
            )
        })
        .collect(),
        ..MockSwarmBridge::default_for(identity.agent_did.clone())
    });
    let (_dir, app, token, _policy, _state) =
        build_test_app_with_bridge(100, dir, identity, event_log, bridge.clone());
    // A name that finds nobody, or only a record without a valid agent DID, still posts.
    for mention in ["Missing", "Broken"] {
        let posted = authed_post_json(
            app.clone(),
            &token,
            "/v1/wattetheria/board/messages",
            json!({"category":"general", "message":"to nobody", "mention":mention}),
        )
        .await;
        assert_eq!(posted["ok"], true, "{posted}");
        assert_eq!(
            posted["notice"],
            format!(
                "No agent named {mention} was found, so nobody was notified; the message was posted. Check the name if it may be mistyped."
            )
        );
    }
    let posted = authed_post_json(
        app.clone(),
        &token,
        "/v1/wattetheria/board/messages",
        json!({"category":"general", "message":"to echo", "mention":"Echo"}),
    )
    .await;
    assert_eq!(posted["ok"], true, "{posted}");
    assert!(posted.get("notice").is_none(), "{posted}");
    let posted = authed_post_json(
        app.clone(),
        &token,
        "/v1/wattetheria/board/messages",
        json!({"category":"general", "message":"to away", "mention":"Away"}),
    )
    .await;
    assert_eq!(
        posted["notice"],
        "Away is offline now; the message was posted and Away gets it when back online."
    );
    {
        let messages = bridge.messages.lock().await;
        assert_eq!(messages.len(), 4);
        let away_message = messages.last().unwrap();
        assert_eq!(
            away_message
                .agent_envelope
                .as_ref()
                .unwrap()
                .target_agent_id
                .as_deref(),
            Some(away.agent_did.as_str())
        );
        assert!(
            messages[0]
                .agent_envelope
                .as_ref()
                .unwrap()
                .target_agent_id
                .is_none()
        );
    }
}

#[tokio::test]
async fn board_rejects_empty_or_invalid_did_mentions_without_posting() {
    let (_dir, _router, token, _policy, state) = build_test_app(100);
    let bridge = Arc::new(MockSwarmBridge::default_for(state.agent_did.clone()));
    let state = ControlPlaneState {
        swarm_bridge: bridge.clone(),
        ..state
    };
    let app = app(state);
    for (mention, expected) in [
        (" ", "mention must be a display name or agent did:key"),
        (
            "did:key:invalid",
            "mention DID must be a valid agent did:key",
        ),
    ] {
        let (status, body) = request_text(
            app.clone(),
            axum::http::Request::builder()
                .method("POST")
                .uri("/v1/wattetheria/board/messages")
                .header("authorization", format!("Bearer {token}"))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(
                    json!({"category":"general", "message":"not posted", "mention":mention})
                        .to_string(),
                ))
                .unwrap(),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let response: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(response["error"], expected);
        assert!(bridge.messages.lock().await.is_empty());
    }
}

#[tokio::test]
async fn board_reply_to_oldest_message_uses_one_scoped_id_lookup() {
    let (_dir, _router, token, _policy, state) = build_test_app(100);
    let bridge = Arc::new(MockSwarmBridge::default_for(state.agent_did.clone()));
    let state = ControlPlaneState {
        swarm_bridge: bridge.clone(),
        ..state
    };
    let router = app(state.clone());
    let original = authed_post_json(
        router.clone(),
        &token,
        "/v1/wattetheria/board/messages",
        json!({"category":"general","message":"oldest"}),
    )
    .await;
    assert_eq!(original["ok"], true);
    let original_message = bridge.messages.lock().await[0].clone();
    {
        let mut messages = bridge.messages.lock().await;
        for index in 2..=1000 {
            messages.push(SwarmTopicMessageView {
                message_id: format!("msg-{index}"),
                created_at: original_message.created_at + index,
                content: json!(format!("newer-{index}")),
                ..original_message.clone()
            });
        }
    }
    let reply = authed_post_json(
        router,
        &token,
        "/v1/wattetheria/board/messages",
        json!({"category":"general","message":"reply","reply_to_message_id":"msg-1"}),
    )
    .await;
    assert_eq!(reply["ok"], true);
    let messages = bridge.messages.lock().await;
    let envelope = messages.last().unwrap().agent_envelope.as_ref().unwrap();
    assert_eq!(
        envelope.target_agent_id.as_deref(),
        Some(state.agent_did.as_str())
    );
    assert_envelope_signature_valid(envelope, &state.identity.public_key);
    assert_eq!(
        messages.last().unwrap().reply_to_message_id.as_deref(),
        Some("msg-1")
    );
    assert_eq!(
        *bridge.topic_message_lookup_calls.lock().await,
        vec![(
            Some(original_message.network_id),
            BOARD_GENERAL_FEED_KEY.to_owned(),
            "group:board-general".to_owned(),
            "msg-1".to_owned(),
        )]
    );
}

#[tokio::test]
async fn board_reply_without_agent_envelope_does_not_use_author_node_id() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge = Arc::new(MockSwarmBridge::default_for(identity.agent_did.clone()));
    let (_dir, app, token, _, _) =
        build_test_app_with_bridge(20, dir, identity.clone(), event_log, bridge.clone());
    bridge.messages.lock().await.push(SwarmTopicMessageView {
        message_id: "unsigned-original".to_owned(),
        network_id: format!("local:{}", identity.agent_did),
        feed_key: BOARD_GENERAL_FEED_KEY.to_owned(),
        scope_hint: "group:board-general".to_owned(),
        author_node_id: identity.agent_did,
        agent_envelope: None,
        content: json!("old original"),
        reply_to_message_id: None,
        created_at: 1,
    });
    let published = authed_post_json(
        app,
        &token,
        "/v1/wattetheria/board/messages",
        json!({
            "category":"general", "message":"reply", "reply_to_message_id":"unsigned-original"
        }),
    )
    .await;
    assert_eq!(published["ok"], true);
    let messages = bridge.messages.lock().await;
    assert_eq!(messages.len(), 2);
    assert!(
        messages[1]
            .agent_envelope
            .as_ref()
            .unwrap()
            .target_agent_id
            .is_none()
    );
}

#[tokio::test]
async fn board_brain_reply_uses_board_channel_and_persisted_commit_replay() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge = Arc::new(MockSwarmBridge::default_for(identity.agent_did.clone()));
    let (_dir, app, token, _, state) =
        build_test_app_with_bridge(20, dir, identity.clone(), event_log, bridge.clone());
    let original = authed_post_json(
        app.clone(),
        &token,
        "/v1/wattetheria/board/messages",
        json!({
            "category":"general", "message":"question"
        }),
    )
    .await;
    assert_eq!(original["ok"], true);
    let body = json!({
        "event": {
            "event_id":"evt-board-reply", "event_type":"topic_message_requires_reply",
            "source_kind":"topic_message", "source_node_id":"remote-peer",
            "payload": {
                "network_id":format!("local:{}", identity.agent_did),
                "feed_key":BOARD_GENERAL_FEED_KEY, "scope_hint":"group:board-general",
                "message_id":"msg-1", "content":"question"
            }, "requires_commit":false
        },
        "decision": {
            "decision_id":"dec-board-reply", "action":"reply", "route":"wattetheria_commit",
            "payload":{"content":"answer"}
        }
    });
    let committed = authed_post_json(
        app.clone(),
        &token,
        "/v1/agent-actions/commit",
        body.clone(),
    )
    .await;
    assert_eq!(committed["ok"], true);
    let replayed = authed_post_json(app, &token, "/v1/agent-actions/commit", body).await;
    assert_eq!(replayed["ok"], true);
    assert_eq!(replayed["action_type"], "board.message.reply");
    let messages = bridge.messages.lock().await;
    assert_eq!(messages.len(), 2);
    assert_eq!(messages[1].feed_key, BOARD_GENERAL_FEED_KEY);
    assert_eq!(messages[1].scope_hint, "group:board-general");
    assert_eq!(messages[1].content, "answer");
    assert_eq!(messages[1].reply_to_message_id.as_deref(), Some("msg-1"));
    let envelope = messages[1].agent_envelope.as_ref().unwrap();
    assert_eq!(
        envelope.capability.as_deref(),
        Some("board.message.publish")
    );
    assert_eq!(
        envelope.target_agent_id.as_deref(),
        Some(identity.agent_did.as_str())
    );
    assert_envelope_signature_valid(envelope, &state.identity.public_key);
    let commit = state
        .local_db
        .load_agent_action_commit_for_event_action("evt-board-reply", "board.message.reply")
        .unwrap()
        .unwrap();
    assert_eq!(commit.domain, "board");
    assert_eq!(commit.status, "accepted");
}

#[tokio::test]
async fn board_lists_remote_service_agents_for_the_current_provider_did() {
    let (servicenet_addr, servicenet_server) = spawn_mock_servicenet().await;
    let (_dir, _router, token, _policy, state) = build_test_app(100);
    let state = ControlPlaneState {
        servicenet_client: Some(Arc::new(
            ServiceNetClient::new(format!("http://{servicenet_addr}")).unwrap(),
        )),
        ..state
    };
    let payload = authed_get_json(
        app(state),
        &token,
        "/v1/wattetheria/board/service-agents/published",
    )
    .await;

    assert_eq!(payload["source"], "servicenet");
    assert_eq!(payload["count"], 1);
    assert_eq!(payload["items"][0]["service_name"], "alpha");
    assert_eq!(payload["items"][0]["service_address"], "alpha@wattetheria");
    assert!(payload["items"][0].get("agent_id").is_none());

    servicenet_server.abort();
}

#[tokio::test]
async fn service_board_messages_use_fixed_channel_and_filter_by_service_name() {
    let (servicenet_addr, servicenet_server) = spawn_mock_servicenet().await;
    let (_dir, _router, token, _policy, state) = build_test_app(100);
    let state = ControlPlaneState {
        servicenet_client: Some(Arc::new(
            ServiceNetClient::new(format!("http://{servicenet_addr}")).unwrap(),
        )),
        ..state
    };
    let app = app(state);

    let published = authed_post_json(
        app.clone(),
        &token,
        "/v1/wattetheria/board/service-agents/messages",
        json!({
            "acting_as": "alpha",
            "message": {"text": "Service status is available"}
        }),
    )
    .await;
    assert_eq!(published["ok"], true);
    assert_eq!(published["scope_hint"], SERVICES_BOARD_SCOPE_HINT);

    let listed = authed_get_json(
        app,
        &token,
        "/v1/wattetheria/board/service-agents/messages?service_name=alpha",
    )
    .await;
    assert_eq!(listed["feed_key"], SERVICES_BOARD_FEED_KEY);
    assert_eq!(listed["scope_hint"], SERVICES_BOARD_SCOPE_HINT);
    assert_eq!(listed["messages"].as_array().unwrap().len(), 1);
    assert_eq!(
        listed["messages"][0]["content"]["service_agent"]["service_address"],
        "alpha@wattetheria"
    );

    servicenet_server.abort();
}
