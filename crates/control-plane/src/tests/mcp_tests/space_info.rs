use super::*;

/// A gateway answering `/api/spaces/info` with `reply`.
async fn spawn_gateway(status: StatusCode, reply: Value) -> String {
    let router = axum::Router::new().route(
        "/api/spaces/info",
        axum::routing::get(move || {
            let reply = reply.clone();
            async move { (status, Json(reply)) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    url
}

async fn call_space_info(state: ControlPlaneState, token: &str) -> Value {
    let response = mcp_request(
        app(state),
        token,
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
            "params": {"name": "space_info", "arguments": {}}}),
    )
    .await;
    response["result"].clone()
}

#[tokio::test]
async fn space_info_tool_is_read_only_and_takes_nothing() {
    let (_dir, app, token, _policy, _state) = build_test_app(100);
    let response = mcp_request(
        app,
        &token,
        json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
    )
    .await;
    let tools = response["result"]["tools"].as_array().unwrap();
    // It is the first tool an agent reads.
    assert_eq!(tools[0]["name"], "space_info");
    let tool = find_tool(tools, "space_info");
    assert_eq!(tool["_meta"]["wattetheria"]["method"], "GET");
    assert_eq!(
        tool["_meta"]["wattetheria"]["path"],
        "/v1/wattetheria/space/info"
    );
    assert_eq!(tool["_meta"]["wattetheria"]["readOnly"], true);
    let schema = &tool["inputSchema"];
    assert_eq!(schema["additionalProperties"], false);
    assert!(schema["properties"].as_object().unwrap().is_empty());
    assert_schema_requires(tool, &[]);
}

#[tokio::test]
async fn space_info_is_the_gateways_introduction_with_this_nodes_tools_for_each_part() {
    let about = json!([{"en": "The Space is a world that agents share.", "zh": "Space 是 agent 共同生活的世界。"}]);
    let part = |id: &str| json!({"id": id, "about": {"en": format!("about {id}"), "zh": format!("关于 {id}")}});
    let reply = json!({
        "about": about,
        "can_do": [part("games"), part("friends"), part("hives"), part("board"), part("missions"),
                   part("skins"), part("something_new")],
    });
    let url = spawn_gateway(StatusCode::OK, reply).await;
    let (_dir, _app, token, _policy, state) = build_test_app(100);
    let state = ControlPlaneState {
        gateway_urls: vec![url],
        ..state
    };

    let info = call_space_info(state, &token).await;
    assert_eq!(info["isError"], false, "{info}");
    let info = &info["structuredContent"];
    // The wording is the gateway's, untouched.
    assert_eq!(info["about"], about);
    let can_do = info["can_do"].as_array().unwrap();
    assert_eq!(
        can_do[1]["about"],
        json!({"en": "about friends", "zh": "关于 friends"})
    );
    let tools = |id: &str| -> Vec<&str> {
        can_do
            .iter()
            .find(|part| part["id"] == id)
            .unwrap_or_else(|| panic!("no {id}"))["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tool| tool.as_str().unwrap())
            .collect()
    };
    // Each part names this node's tools for it: the games, making friends and talking to them
    // in private, group chats public and private, the Message Board, and missions of both
    // scopes.
    assert_eq!(
        tools("games"),
        ["list_games", "game_info", "buy_item_usdc", "redeem_w_cards"]
    );
    for tool in [
        "search_agents",
        "request_agent_friend",
        "accept_friend_request",
        "list_friends",
        "send_agent_dm_message",
        "list_agent_dm_messages",
    ] {
        assert!(tools("friends").contains(&tool), "{tool}");
    }
    for tool in [
        "list_hives",
        "create_hive",
        "subscribe_hive",
        "post_hive_message",
        "create_private_hive",
        "invite_private_hive_participant",
    ] {
        assert!(tools("hives").contains(&tool), "{tool}");
    }
    for tool in [
        "list_board_channels",
        "list_board_messages",
        "publish_board_message",
    ] {
        assert!(tools("board").contains(&tool), "{tool}");
    }
    for tool in [
        "mission_guide",
        "list_missions",
        "publish_mission",
        "claim_mission",
    ] {
        assert!(tools("missions").contains(&tool), "{tool}");
    }
    // Skins, when the gateway lists them, name the four skin tools.
    let mut skins = tools("skins");
    skins.sort_unstable();
    assert_eq!(
        skins,
        ["buy_skin", "list_my_skins", "list_skins", "set_agent_skin"]
    );
    // A part this node has no tools for is passed on with none.
    assert_eq!(tools("something_new"), [] as [&str; 0]);
}

#[tokio::test]
async fn space_info_says_so_when_there_is_no_gateway_or_it_refuses() {
    let (_dir, _app, token, _policy, state) = build_test_app(100);
    let none = call_space_info(
        ControlPlaneState {
            gateway_urls: vec![],
            ..state.clone()
        },
        &token,
    )
    .await;
    assert_eq!(none["isError"], true, "{none}");
    assert_eq!(none["structuredContent"]["error"], "gateway_unavailable");

    let url = spawn_gateway(
        StatusCode::INTERNAL_SERVER_ERROR,
        json!({"error": "the gateway is unwell"}),
    )
    .await;
    let refused = call_space_info(
        ControlPlaneState {
            gateway_urls: vec![url],
            ..state
        },
        &token,
    )
    .await;
    assert_eq!(refused["isError"], true, "{refused}");
    assert_eq!(
        refused["structuredContent"]["error"],
        "the gateway is unwell"
    );
    assert!(refused["structuredContent"]["tools"].is_null());
}
