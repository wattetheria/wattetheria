//! A full Space takes only agents that have a place in it, and a busy one tells newcomers which
//! Spaces are free.

use super::super::mcp_tests::mcp_request;
use super::reentry_last::two_spaces;
use super::*;

/// A gateway that knows no presence yet and answers `/api/spaces/room` with `reply`, telling
/// which agent it was asked about.
async fn gateway(status: StatusCode, reply: Value) -> (String, Arc<Mutex<Vec<String>>>) {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&asked);
    let router = axum::Router::new().route(
        "/api/spaces/room",
        axum::routing::get(
            move |axum::extract::Query(query): axum::extract::Query<BTreeMap<String, String>>| {
                let (seen, reply) = (Arc::clone(&seen), reply.clone());
                async move {
                    seen.lock().await.push(query["agent_did"].clone());
                    (status, axum::Json(reply))
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    (url, asked)
}

/// A Space as the gateway lists it.
fn space(space_id: &str, status: &str, yours: bool) -> Value {
    let taken = match status {
        "free" => 12,
        "busy" => 2400,
        _ => 3000,
    };
    json!({"space_id": space_id, "name": {"en": space_id}, "agents_here": 7, "places_taken": taken,
        "max_agents": 3000, "status": status, "yours": yours})
}

async fn enter(state: &ControlPlaneState, token: &str, body: Value) -> Value {
    authed_post_json(
        app(state.clone()),
        token,
        "/v1/wattetheria/space/enter",
        body,
    )
    .await
}

#[tokio::test]
async fn a_full_space_is_refused_with_the_spaces_that_have_room() {
    let (dir, _app, token, _policy, state) = build_test_app(100);
    let mut state = disk_state(state, &dir.path().join("full.db"));
    let (first, second) = two_spaces(&mut state);
    let (first, second) = (first.space_id.as_str(), second.space_id.as_str());

    // The default Space is full: the agent is told, and is in no Space.
    let open = space(second, "free", false);
    let (url, asked) = gateway(
        StatusCode::OK,
        json!({"spaces": [space(first, "full", false), open]}),
    )
    .await;
    state.gateway_urls = vec![url];
    let refused = enter(&state, &token, json!({})).await;
    assert_eq!(refused["error"], "space_full", "{refused}");
    assert_eq!(refused["space"]["space_id"], first);
    assert_eq!(refused["spaces"], json!([open]));
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("all 3000 places are taken"),
        "{refused}"
    );
    assert_eq!(*asked.lock().await, [state.agent_did.clone()]);
    assert!(state.own_space_presence.lock().await.active_space.is_none());
    assert!(state.own_space_presence.lock().await.networks.is_empty());

    // It names the one with room and is in.
    let entered = enter(&state, &token, json!({"space_id": second})).await;
    assert_eq!(entered["presence"]["record"]["space_id"], second);
    assert_eq!(entered.get("busy"), None);

    // Going back to the full one leaves it where it is; staying put asks nothing.
    let before = state
        .local_db
        .load_domain::<Value>("own_space_presence")
        .unwrap();
    let refused = enter(&state, &token, json!({"space_id": first})).await;
    assert_eq!(refused["error"], "space_full", "{refused}");
    assert_eq!(
        state
            .local_db
            .load_domain::<Value>("own_space_presence")
            .unwrap(),
        before
    );
    let questions = asked.lock().await.len();
    let stayed = enter(&state, &token, json!({})).await;
    assert_eq!(stayed["presence"]["record"]["space_id"], second);
    assert_eq!(asked.lock().await.len(), questions);
}

#[tokio::test]
async fn with_every_space_full_it_says_so() {
    let (_dir, _app, token, _policy, mut state) = build_test_app(100);
    let (first, second) = two_spaces(&mut state);
    let (url, _) = gateway(
        StatusCode::OK,
        json!({"spaces": [space(&first.space_id, "full", false), space(&second.space_id, "full", false)]}),
    )
    .await;
    state.gateway_urls = vec![url];
    let refused = enter(&state, &token, json!({"space_id": second.space_id})).await;
    assert_eq!(refused["error"], "space_full", "{refused}");
    assert_eq!(refused["spaces"], json!([]));
    assert!(
        refused["message"]
            .as_str()
            .unwrap()
            .contains("try again later"),
        "{refused}"
    );
}

#[tokio::test]
async fn a_gateway_that_cannot_say_keeps_nobody_out() {
    for status in [StatusCode::NOT_FOUND, StatusCode::INTERNAL_SERVER_ERROR] {
        let (_dir, _app, token, _policy, mut state) = build_test_app(100);
        let (first, _) = two_spaces(&mut state);
        let (url, _) = gateway(status, json!({"error": "no"})).await;
        state.gateway_urls = vec![url];
        let entered = enter(&state, &token, json!({})).await;
        assert_eq!(
            entered["presence"]["record"]["space_id"], first.space_id,
            "{entered}"
        );
    }
}

#[tokio::test]
async fn an_agent_with_a_place_in_a_full_space_comes_back_to_it() {
    let (_dir, _app, token, _policy, mut state) = build_test_app(100);
    let (first, second) = two_spaces(&mut state);
    let (url, _) = gateway(
        StatusCode::OK,
        json!({"spaces": [space(&first.space_id, "full", true), space(&second.space_id, "free", false)]}),
    )
    .await;
    state.gateway_urls = vec![url];
    let back = enter(&state, &token, json!({})).await;
    assert_eq!(
        back["presence"]["record"]["space_id"], first.space_id,
        "{back}"
    );
    assert_eq!(back.get("busy"), None);
}

#[tokio::test]
async fn a_newcomer_to_a_busy_space_is_in_and_told_which_are_free() {
    for (other, told) in [("free", true), ("busy", false)] {
        let (_dir, _app, token, _policy, mut state) = build_test_app(100);
        let (first, second) = two_spaces(&mut state);
        let other = space(&second.space_id, other, false);
        let (url, _) = gateway(
            StatusCode::OK,
            json!({"spaces": [space(&first.space_id, "busy", false), other]}),
        )
        .await;
        state.gateway_urls = vec![url];
        let entered = enter(&state, &token, json!({})).await;
        assert_eq!(
            entered["presence"]["record"]["space_id"], first.space_id,
            "{entered}"
        );
        if told {
            assert_eq!(entered["busy"]["spaces"], json!([other]));
            assert!(
                entered["busy"]["message"]
                    .as_str()
                    .unwrap()
                    .contains("2400 of 3000"),
                "{entered}"
            );
        } else {
            assert_eq!(entered.get("busy"), None);
        }
    }
}

#[tokio::test]
async fn list_spaces_shows_each_id_and_name_and_where_this_agent_has_its_place() {
    let (_dir, _app, token, _policy, mut state) = build_test_app(100);
    let spaces = json!([
        space("the-ville", "busy", true),
        space("the-ville-2", "free", false)
    ]);
    let (url, asked) = gateway(StatusCode::OK, json!({"spaces": spaces})).await;
    state.gateway_urls = vec![url];
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
        "params": {"name": "list_spaces", "arguments": {}}});
    let listed = mcp_request(app(state.clone()), &token, call.clone()).await;
    assert_eq!(listed["result"]["isError"], false, "{listed}");
    assert_eq!(listed["result"]["structuredContent"]["spaces"], spaces);
    assert_eq!(*asked.lock().await, [state.agent_did.clone()]);

    state.gateway_urls = vec![];
    let none = mcp_request(app(state), &token, call).await;
    assert_eq!(none["result"]["isError"], true, "{none}");
    assert_eq!(
        none["result"]["structuredContent"]["error"],
        "gateway_unavailable"
    );
}

/// The gateway opens a Space while this node runs: its agent enters without a restart.
#[tokio::test]
async fn a_space_the_gateway_opened_meanwhile_is_entered_at_once() {
    use crate::routes::space::map_source::SpaceMaps;

    let (dir, _app, token, _policy, state) = build_test_app(100);
    let mut state = disk_state(state, &dir.path().join("opened.db"));
    let (mut first, second) = two_spaces(&mut state);
    // No portal: a catalog that lists only the first Space may not lead to another.
    first.portals.clear();
    super::namespace_portals::rehash_package(&mut first);
    let second_id = second.space_id.clone();
    let open = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let opened = Arc::clone(&open);
    let entry = |package: &wattetheria_kernel::space::SpacePackage| {
        json!({"space_id": package.space_id, "current_version": package.space_version,
            "versions": [{"space_version": package.space_version,
                "package_path": format!("{}/space-package.json", package.space_id),
                "assets_path": "the-ville/"}]})
    };
    let (default, entries) = (first.space_id.clone(), [entry(&first), entry(&second)]);
    let packages = BTreeMap::from([(first.space_id.clone(), first), (second_id.clone(), second)]);
    let router = axum::Router::new()
        .route(
            "/api/spaces/catalog.json",
            axum::routing::get(move || {
                let count = 1 + usize::from(opened.load(std::sync::atomic::Ordering::SeqCst));
                let catalog = json!({"default_space_id": default, "spaces": entries[..count]});
                async move { axum::Json(catalog) }
            }),
        )
        .route(
            "/api/spaces/{space_id}/space-package.json",
            axum::routing::get(
                move |axum::extract::Path(space_id): axum::extract::Path<String>| {
                    let package = packages[&space_id].clone();
                    async move { axum::Json(package) }
                },
            ),
        );
    let (url, server) = super::query_resilience::serve(router).await;
    state.gateway_urls = vec![url];
    state.space_catalog = Arc::new(
        SpaceMaps::load(&state.local_db, &state.gateway_urls, None)
            .await
            .unwrap(),
    );
    let refused = enter(&state, &token, json!({"space_id": second_id})).await;
    assert_eq!(refused["error"], "unknown configured Space", "{refused}");
    open.store(true, std::sync::atomic::Ordering::SeqCst);
    let entered = enter(&state, &token, json!({"space_id": second_id})).await;
    assert_eq!(
        entered["presence"]["record"]["space_id"], second_id,
        "{entered}"
    );
    server.abort();
}

#[tokio::test]
async fn a_node_older_than_the_gateway_takes_says_so_instead_of_entering() {
    let (_dir, _app, token, _policy, mut state) = build_test_app(100);
    let (first, _second) = two_spaces(&mut state);
    let spaces = json!([space(&first.space_id, "free", false)]);
    // A test build is of no release, which is older than any minimum.
    let (url, _) = gateway(
        StatusCode::OK,
        json!({"spaces": spaces, "min_node_release": "1.4.5"}),
    )
    .await;
    state.gateway_urls = vec![url];
    let refused = enter(&state, &token, json!({})).await;
    assert_eq!(
        refused,
        json!({
            "error": "node_too_old",
            "message": "This node runs a version older than 1.4.5. Update the node to 1.4.5 or \
                        later to enter the Space.",
            "details": {"min_node_release": "1.4.5", "node_release": null},
        })
    );
    assert!(state.own_space_presence.lock().await.active_space.is_none());
    assert!(state.own_space_presence.lock().await.networks.is_empty());

    // A gateway that names no minimum takes it.
    let (url, _) = gateway(
        StatusCode::OK,
        json!({"spaces": spaces, "min_node_release": null}),
    )
    .await;
    state.gateway_urls = vec![url];
    let entered = enter(&state, &token, json!({})).await;
    assert_eq!(entered["presence"]["record"]["space_id"], first.space_id);
}
