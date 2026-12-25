use super::*;

const MOVE: &str = "/v1/wattetheria/space/move";

#[tokio::test]
async fn movement_uses_verified_vacancies_but_rechecks_unusable_witnesses() {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let package = place_package();
    let (_dir, token, mut state) = app_with_package(&package).await;
    let anchor = package
        .destination_tile(&state.agent_did, "target")
        .unwrap();
    let other = [7 - anchor[0], 0];
    let network = test_network_id(&state);
    let occupant = |tile| {
        signed_presence(
            &Identity::new_random(),
            &package,
            network.clone(),
            1,
            tile,
            "",
            10,
        )
    };
    let valid = occupant(anchor);
    let mut tampered = occupant(other);
    tampered.signature.clear();
    let own = state
        .own_space_presence
        .lock()
        .await
        .visible_get(&network, &package)
        .unwrap()
        .clone();
    for (proofs, full, expected, full_reads) in [
        (
            vec![valid.clone()],
            vec![valid.clone(), occupant(anchor), occupant(anchor)],
            other,
            0,
        ),
        (vec![tampered], vec![valid.clone()], other, 1),
        (vec![own], vec![valid.clone()], other, 1),
        (
            vec![valid.clone(), occupant(other)],
            vec![valid.clone(), occupant(anchor), occupant(other)],
            other,
            1,
        ),
    ] {
        let reads = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
        let counts = reads.clone();
        let router = Router::new().route(
            OCCUPANCY_PATH,
            post(
                move |uri: axum::http::Uri, Json(query): Json<OccupancyQuery>| {
                    let OccupancyQuery::Tiles { tiles, .. } = query else {
                        panic!("expected candidate tiles")
                    };
                    assert!(tiles.contains(&anchor) && tiles.contains(&other));
                    let answer = if uri.query() == Some("vacancies=true") {
                        counts[0].fetch_add(1, Ordering::SeqCst);
                        json!({"witnesses":proofs})
                    } else {
                        counts[1].fetch_add(1, Ordering::SeqCst);
                        json!({"presences":full})
                    };
                    async move { Json(answer) }
                },
            ),
        );
        let (url, server) = query_resilience::serve(router).await;
        state.gateway_urls = vec![url];
        let response = authed_post_json(
            app(state.clone()),
            &token,
            MOVE,
            json!({"place_id":"target"}),
        )
        .await;
        let moved: SignedSpacePresence =
            serde_json::from_value(response["presence"].clone()).unwrap();
        assert_eq!(moved.record.tile_at(package.walk_speed, i64::MAX), expected);
        assert_eq!(reads[0].load(Ordering::SeqCst), 1);
        assert_eq!(reads[1].load(Ordering::SeqCst), full_reads);
        server.abort();
    }
}

#[tokio::test]
async fn a_vacancy_beyond_walking_radius_cannot_replace_exact_loads() {
    let package = branch_package();
    let (_dir, token, mut state) = app_with_package(&package).await;
    let network = test_network_id(&state);
    let occupant = |tile| {
        signed_presence(
            &Identity::new_random(),
            &package,
            network.clone(),
            1,
            tile,
            "",
            10,
        )
    };
    let target = occupant([2, 2]);
    let did = target.record.agent_did.clone();
    // The only empty candidate is two tiles away but takes four steps to reach.
    assert_eq!(package.path([2, 2], [2, 0]).unwrap().len(), 4);
    let walks = [[3, 2], [2, 3], [3, 1], [3, 2], [2, 3]].map(occupant);
    let router = Router::new().route(
        OCCUPANCY_PATH,
        post(
            move |uri: axum::http::Uri, Json(query): Json<OccupancyQuery>| {
                let answer = match query {
                    OccupancyQuery::Agents { .. } => json!({"presences":[target]}),
                    OccupancyQuery::Tiles { tiles, .. }
                        if uri.query() == Some("vacancies=true") =>
                    {
                        assert!(tiles.contains(&[2, 0]));
                        json!({"witnesses":&walks[..3]})
                    }
                    OccupancyQuery::Tiles { .. } => json!({"presences":walks}),
                };
                async move { Json(answer) }
            },
        ),
    );
    let (url, server) = query_resilience::serve(router).await;
    state.gateway_urls = vec![url];
    let response = authed_post_json(app(state), &token, MOVE, json!({"target_agent_id":did})).await;
    let moved: SignedSpacePresence = serde_json::from_value(response["presence"].clone()).unwrap();
    // Both adjacent tiles have two occupants. The longer route has only one.
    assert_eq!(moved.record.tile_at(package.walk_speed, i64::MAX), [3, 1]);
    server.abort();
}

#[tokio::test]
async fn a_newer_sequence_outside_the_window_wins_across_gateways() {
    let package = place_package();
    let (_dir, token, mut state) = app_with_package(&package).await;
    let anchor = package
        .destination_tile(&state.agent_did, "target")
        .unwrap();
    let visitor = Identity::new_random();
    let at = Utc::now().timestamp_millis();
    let signed = |seq, tile| {
        signed_presence(
            &visitor,
            &package,
            test_network_id(&state),
            seq,
            tile,
            "",
            at,
        )
    };
    let (old, a) = presence_gateway(vec![signed(1, anchor)], false).await;
    let (new, b) = presence_gateway(vec![signed(2, [0, 0])], false).await;
    state.gateway_urls = vec![old, new];
    let response = authed_post_json(app(state), &token, MOVE, json!({"place_id":"target"})).await;
    let moved: SignedSpacePresence = serde_json::from_value(response["presence"].clone()).unwrap();
    assert_eq!(moved.record.tile_at(package.walk_speed, i64::MAX), anchor);
    a.abort();
    b.abort();
}

async fn approach(
    state: &ControlPlaneState,
    token: &str,
    target: &str,
    records: Vec<SignedSpacePresence>,
) -> Value {
    let (gateway, server) = presence_gateway(records, false).await;
    let mut state = state.clone();
    state.gateway_urls = vec![gateway];
    let result = authed_post_json(app(state), token, MOVE, json!({"target_agent_id":target})).await;
    server.abort();
    result
}

#[tokio::test]
async fn a_repeated_proof_never_authorizes_tampering_or_an_offline_target() {
    let package = corridor_package(4);
    let (_dir, token, state) = app_with_package(&package).await;
    let remote = Identity::new_random();
    let did = &remote.agent_did;
    let good = signed_presence(
        &remote,
        &package,
        test_network_id(&state),
        7,
        [4, 0],
        "",
        10,
    );
    for _ in 0..2 {
        let response = approach(&state, &token, did, vec![good.clone()]).await;
        assert_eq!(response["ok"], true, "{response}");
    }
    let before = state.own_space_presence.lock().await.networks.clone();
    let mut changed = good.clone();
    changed.record.activity = "not signed".to_owned();
    let mut wrong_key = good.clone();
    wrong_key.public_key = Identity::new_random().public_key;
    let mut wrong_signature = good;
    wrong_signature.signature.clear();
    for records in [
        vec![changed],
        vec![wrong_key],
        vec![wrong_signature],
        vec![],
    ] {
        let response = approach(&state, &token, did, records).await;
        assert_eq!(
            response["error"], "target agent presence not found",
            "{response}"
        );
        assert_eq!(state.own_space_presence.lock().await.networks, before);
    }
}

#[tokio::test]
async fn a_moved_key_must_still_be_authorized_on_every_read() {
    let package = corridor_package(4);
    let (_dir, token, state) = app_with_package(&package).await;
    let remote = Identity::new_random();
    let account = Identity::new_random().agent_did;
    let mut signed = signed_presence(
        &remote,
        &package,
        test_network_id(&state),
        5,
        [4, 0],
        "",
        1000,
    );
    signed.record.agent_did.clone_from(&account);
    signed.signature = remote
        .sign(&canonical_bytes(&signed.record).unwrap())
        .unwrap();
    crate::gateway_account::set_for_test(&state, None, &[(&account, &remote.public_key)]);
    let response = approach(&state, &token, &account, vec![signed.clone()]).await;
    assert_eq!(response["ok"], true, "{response}");
    crate::gateway_account::set_for_test(&state, None, &[]);
    let response = approach(&state, &token, &account, vec![signed]).await;
    assert_eq!(
        response["error"], "target agent presence not found",
        "{response}"
    );
}

#[tokio::test]
async fn newer_signed_but_invalid_geometry_does_not_resurrect_an_older_target() {
    let package = corridor_package(4);
    let (_dir, token, state) = app_with_package(&package).await;
    let remote = Identity::new_random();
    let older = signed_presence(
        &remote,
        &package,
        test_network_id(&state),
        7,
        [4, 0],
        "",
        10,
    );
    let mut newer = older.clone();
    newer.record.seq = 8;
    newer.record.from_tile = [100, 200];
    newer.signature = remote
        .sign(&canonical_bytes(&newer.record).unwrap())
        .unwrap();
    let result = approach(&state, &token, &remote.agent_did, vec![older, newer]).await;
    assert_eq!(
        result["error"], "target agent presence not found",
        "{result}"
    );
}

#[tokio::test]
async fn a_place_and_an_agent_are_read_narrowly_not_from_the_whole_list() {
    let package = corridor_package(4);
    let (_dir, token, mut state) = app_with_package(&package).await;
    let at_target = Identity::new_random();
    let in_corridor = Identity::new_random();
    let at = Utc::now().timestamp_millis();
    let network = test_network_id(&state);
    let here = signed_presence(&at_target, &package, network.clone(), 3, [4, 0], "", at);
    let away = signed_presence(&in_corridor, &package, network, 5, [2, 0], "", at);
    // This gateway has the narrow read alone: a request for the Space's list would fail.
    let (gateway, server) = presence_gateway(vec![here.clone(), away.clone()], false).await;
    state.gateway_urls = vec![gateway];
    let get = |path: String| {
        let (app, token) = (app(state.clone()), token.clone());
        async move { authed_get_json(app, &token, &path).await }
    };
    let place = |id: &str| get(format!("/v1/wattetheria/space/place?place_id={id}"));

    // A place lists who stands on its tiles, not who is elsewhere in the Space.
    assert_eq!(place("target").await["presences"], json!([here]));
    // The node's own agent is listed from its own record, which this gateway never had.
    let spawn = place("spawn").await;
    assert_eq!(spawn["presences"].as_array().unwrap().len(), 1);
    assert_eq!(
        spawn["presences"][0]["record"]["agent_did"],
        state.agent_did
    );
    // A place that holds them all still asks by tile.
    assert_eq!(
        place("corridor").await["presences"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
    // One agent is asked for by its id.
    let found = get(format!(
        "/v1/wattetheria/space/presence?agent_id={}",
        in_corridor.agent_did
    ))
    .await;
    assert_eq!(found["presence"], json!(away));
    server.abort();
}

#[tokio::test]
async fn a_newer_walk_in_another_space_wins_for_both_place_and_agent_reads() {
    let here = corridor_package(4);
    let mut there = here.clone();
    there.space_id = "the-ville-2".to_owned();
    there.places[0].place_id = there.space_id.clone();
    there.places[1].parent_place_id = Some(there.space_id.clone());
    rehash_package(&mut there);
    let (_dir, token, mut state) = app_with_package(&here).await;
    state.space_catalog = Arc::new(crate::SpaceMaps::pinned(Some(configured_catalog(
        "the-ville",
        &[here.clone(), there.clone()],
    ))));
    let agent = Identity::new_random();
    let network = test_network_id(&state);
    let now = Utc::now().timestamp_millis();
    let old = signed_presence(&agent, &here, network.clone(), 1, [4, 0], "", now);
    let newer = signed_presence(&agent, &there, network, 3, [4, 0], "", now);
    let (a, first) = presence_gateway(vec![old], false).await;
    let (b, second) = presence_gateway(vec![newer.clone()], false).await;
    state.gateway_urls = vec![a, b];
    let app = app(state);
    let person = |id: &str| {
        format!(
            "/v1/wattetheria/space/presence?space_id={id}&agent_id={}",
            agent.agent_did
        )
    };
    let absent = authed_get_json(app.clone(), &token, &person("the-ville")).await;
    let present = authed_get_json(app.clone(), &token, &person("the-ville-2")).await;
    let place = authed_get_json(
        app,
        &token,
        "/v1/wattetheria/space/place?space_id=the-ville&place_id=target",
    )
    .await;
    first.abort();
    second.abort();
    assert_eq!(absent["error"], "agent presence not found");
    assert_eq!(present["presence"], json!(newer));
    assert_eq!(place["presences"], json!([]));
}

#[tokio::test]
async fn full_list_fallback_checks_the_signed_bytes_and_current_key_on_every_read() {
    let package = corridor_package(4);
    let (_dir, token, mut state) = app_with_package(&package).await;
    let remote = Identity::new_random();
    let account = Identity::new_random().agent_did;
    let good = signed_presence(&remote, &package, test_network_id(&state), 1, [4, 0], "", 1);
    let mut moved = good.clone();
    moved.record.agent_did.clone_from(&account);
    moved.signature = remote
        .sign(&canonical_bytes(&moved.record).unwrap())
        .unwrap();
    let records = Arc::new(tokio::sync::RwLock::new(vec![good.clone()]));
    let served = records.clone();
    let router = Router::new().route(
        "/api/spaces/presence",
        axum::routing::get(move || {
            let served = served.clone();
            async move { Json(json!({"presences": *served.read().await})) }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    state.gateway_urls = vec![format!("http://{}", listener.local_addr().unwrap())];
    let gateway = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let place = || {
        authed_get_json(
            app(state.clone()),
            &token,
            "/v1/wattetheria/space/place?place_id=target",
        )
    };
    for _ in 0..2 {
        assert_eq!(place().await["presences"], json!([good]));
    }
    records.write().await[0].record.activity = "unsigned change".to_owned();
    assert_eq!(place().await["presences"], json!([]));
    records.write().await[0] = moved.clone();
    crate::gateway_account::set_for_test(&state, None, &[(&account, &remote.public_key)]);
    assert_eq!(place().await["presences"], json!([moved]));
    crate::gateway_account::set_for_test(&state, None, &[]);
    assert_eq!(place().await["presences"], json!([]));
    gateway.abort();
}
