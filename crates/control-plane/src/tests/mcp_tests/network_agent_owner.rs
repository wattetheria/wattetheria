use super::*;
use crate::routes::network_agent_owner::seal;
use base64::Engine;
use base64::engine::general_purpose::STANDARD;
use wattetheria_kernel::agent_identity::FileAgentIdentityStore;

type Received = Arc<std::sync::Mutex<Vec<(String, Value)>>>;

/// A gateway that records every owner command and answers `pending` with what the owner page
/// is said to have left.
async fn owner_gateway(pending: Value) -> (String, Received, tokio::task::JoinHandle<()>) {
    owner_gateway_for(pending, Value::Null).await
}

/// The same, on a gateway that answers "which account does my key sign for" with `account`;
/// with `null` it does not know the question, as a gateway before the recovery email.
async fn owner_gateway_for(
    pending: Value,
    account: Value,
) -> (String, Received, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let received: Received = Arc::default();
    let record = |path, status, answer| recorded(&received, path, status, answer);
    let pending_status = if pending.is_null() {
        StatusCode::NOT_FOUND
    } else {
        StatusCode::OK
    };
    let router = Router::new()
        .route(
            "/api/network-agent-owner/links",
            record(
                "links",
                StatusCode::CREATED,
                json!({
                    "url": "https://www.wattetheria.com/naowner#code",
                    "expires_at": "2026-12-24T01:00:00.000Z",
                    "backup": null,
                }),
            ),
        )
        .route(
            "/api/network-agent-owner/links/pending",
            record(
                "pending",
                pending_status,
                if pending.is_null() {
                    json!({"error": "the owner page has not sent anything"})
                } else {
                    pending
                },
            ),
        )
        .route(
            "/api/network-agent-owner/links/seal",
            record(
                "seal",
                StatusCode::OK,
                json!({"backup": {"sealed_at": "2026-12-24T00:40:00.000Z"}}),
            ),
        )
        .route(
            "/api/network-agent-owner/links/restored",
            record("restored", StatusCode::OK, json!({})),
        );
    let router = email_routes(router, &received, account);
    let server = tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (format!("http://{address}"), received, server)
}

/// A route that records what it is sent under `path` and answers `answer`.
fn recorded(
    received: &Received,
    path: &'static str,
    status: StatusCode,
    answer: Value,
) -> axum::routing::MethodRouter {
    let received = received.clone();
    post(move |Json(body): Json<Value>| {
        received.lock().unwrap().push((path.to_owned(), body));
        let answer = answer.clone();
        async move { (status, Json(answer)) }
    })
}

/// What a gateway with the recovery email answers, and a farm whose parcel belongs to the
/// account the gateway knows.
fn email_routes(router: Router, received: &Received, account: Value) -> Router {
    let record = |path, status, answer| recorded(received, path, status, answer);
    let farm_owner = account["account"]
        .as_str()
        .unwrap_or("did:key:lost")
        .to_owned();
    router
        .route(
            "/api/network-agent-owner/links/email",
            record(
                "email",
                StatusCode::OK,
                json!({"recovery_email": "o***@example.com"}),
            ),
        )
        .route(
            "/api/network-agent-owner/links/rekey",
            record(
                "rekey",
                StatusCode::OK,
                json!({
                    "account": "did:key:lost",
                    "agent_name": "Momo",
                    "effective_at": "2026-12-27T00:40:00.000Z",
                }),
            ),
        )
        .route(
            "/api/network-agent-owner/links/cancel",
            record("cancel", StatusCode::OK, json!({"cancelled": true})),
        )
        .route(
            "/api/network-agent-owner/account",
            record(
                "account",
                if account.is_null() {
                    StatusCode::NOT_FOUND
                } else {
                    StatusCode::OK
                },
                account,
            ),
        )
        .route(
            "/api/farm/commands",
            record(
                "farm",
                StatusCode::OK,
                json!({"owner": farm_owner, "neighbour": "did:key:other"}),
            ),
        )
}

/// A presence record of `agent_did`, of the shape a node signs.
fn test_presence_record(agent_did: &str) -> wattetheria_gateway_contract::SpacePresenceRecord {
    wattetheria_gateway_contract::SpacePresenceRecord {
        agent_did: agent_did.to_owned(),
        avatar_id: None,
        skin_id: None,
        network_id: "net".to_owned(),
        space_id: "space".to_owned(),
        space_version: "v1".to_owned(),
        seq: 3,
        entered: true,
        from_tile: [1, 2],
        path: "UR".to_owned(),
        depart_at: 1,
        destination_place_id: "place".to_owned(),
        activity: "waiting".to_owned(),
        object_place_id: None,
        updated_at: 1,
    }
}

/// A node wired to `gateway_url`.
fn node(gateway_url: String) -> (tempfile::TempDir, Router, String, ControlPlaneState) {
    let (dir, _router, token, _policy, mut state) = build_test_app(100);
    state.gateway_urls = vec![gateway_url];
    (dir, app(state.clone()), token, state)
}

async fn confirm(router: &Router, token: &str, code: &str) -> (StatusCode, Value) {
    let (status, body) = request_text(
        router.clone(),
        axum::http::Request::builder()
            .method("POST")
            .uri("/v1/wattetheria/network-agent-owner/confirm")
            .header("authorization", format!("Bearer {token}"))
            .header("content-type", "application/json")
            .body(axum::body::Body::from(json!({"code": code}).to_string()))
            .unwrap(),
    )
    .await;
    (status, serde_json::from_str(&body).unwrap())
}

fn sent(received: &Received, path: &str) -> Vec<Value> {
    received
        .lock()
        .unwrap()
        .iter()
        .filter(|(to, _)| to == path)
        .map(|(_, body)| body.clone())
        .collect()
}

#[tokio::test]
async fn network_agent_owner_link_is_a_signed_command_and_the_gateways_answer() {
    let (gateway_url, received, server) = owner_gateway(Value::Null).await;
    let (_dir, router, token, state) = node(gateway_url);

    let response = mcp_request(
        router.clone(),
        &token,
        json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": "network_agent_owner_link", "arguments": {}}
        }),
    )
    .await;
    assert_eq!(response["result"]["isError"], false, "{response}");
    let link = &response["result"]["structuredContent"];
    assert_eq!(link["url"], "https://www.wattetheria.com/naowner#code");
    assert_eq!(link["backup"], Value::Null);

    let commands = sent(&received, "links");
    assert_eq!(commands.len(), 1);
    let payload = &commands[0]["payload"];
    assert_eq!(payload["action"], "network_agent_owner_link");
    assert_eq!(payload["agent"], state.agent_did);
    assert!(payload["nonce"].is_string() && payload["issued_at"].is_string());
    assert_eq!(commands[0]["public_key"], state.identity.public_key);
    assert!(
        wattetheria_kernel::signing::verify_payload(
            payload,
            commands[0]["signature"].as_str().unwrap(),
            &state.identity.public_key,
        )
        .unwrap()
    );

    let (status, nothing) = confirm(&router, &token, "123456").await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{nothing}");
    let (status, invalid) = confirm(&router, &token, "12345").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");
    server.abort();
}

#[tokio::test]
async fn network_agent_owner_confirm_seals_the_agents_key_to_the_owners_public_key() {
    let owner_secret = [9u8; 32];
    let owner_key = seal::public_key(owner_secret);
    let (gateway_url, received, server) =
        owner_gateway(json!({"kind": "backup", "public_key": owner_key})).await;
    let (_dir, router, token, state) = node(gateway_url);
    let code = seal::confirm_code(&["backup", &state.agent_did, &owner_key]);
    let other = seal::confirm_code(&["backup", &state.agent_did, "another key"]);

    let (status, refused) = confirm(&router, &token, &other).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], "wrong_code");
    assert!(
        sent(&received, "seal").is_empty(),
        "nothing leaves the node"
    );

    let (status, done) = confirm(&router, &token, &format!("{} {}", &code[..3], &code[3..])).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["status"], "backed_up");
    assert_eq!(done["backup"]["sealed_at"], "2026-12-24T00:40:00.000Z");
    assert!(!done.to_string().contains("private_key"));

    let sealed = sent(&received, "seal");
    assert_eq!(sealed.len(), 1);
    let payload = &sealed[0]["payload"];
    assert_eq!(payload["action"], "network_agent_owner_seal");
    assert_eq!(payload["agent"], state.agent_did);
    assert_eq!(payload["public_key"], owner_key);
    let opened = seal::open(owner_secret, payload["ciphertext"].as_str().unwrap()).unwrap();
    let export: Value = serde_json::from_slice(&opened).unwrap();
    assert_eq!(export["format"], "wattetheria-did-key-backup");
    assert_eq!(export["identity_kind"], "runtime_agent");
    assert_eq!(export["agent_did"], state.agent_did);
    let restored = Identity::import_ed25519_private_key(
        Some(&state.agent_did),
        export["private_key"].as_str().unwrap(),
    )
    .unwrap();
    assert_eq!(restored.public_key, state.identity.public_key);
    assert!(seal::open([8u8; 32], payload["ciphertext"].as_str().unwrap()).is_err());
    server.abort();
}

/// What the owner page seals to a node: the lost agent's key export, to the X25519 key that
/// goes with the node's `did:key`.
fn sealed_for(state: &ControlPlaneState, lost: &Identity) -> (String, String) {
    let public_key: [u8; 32] = STANDARD
        .decode(&state.identity.public_key)
        .unwrap()
        .try_into()
        .unwrap();
    let node_key = STANDARD.encode(
        ed25519_dalek::VerifyingKey::from_bytes(&public_key)
            .unwrap()
            .to_montgomery()
            .to_bytes(),
    );
    let export = json!({
        "format": "wattetheria-did-key-backup",
        "version": 1,
        "identity_kind": "runtime_agent",
        "agent_did": lost.agent_did,
        "public_key": lost.public_key,
        "private_key": lost.private_key,
    });
    let sealed = seal::seal(&node_key, export.to_string().as_bytes()).unwrap();
    (node_key, sealed)
}

#[tokio::test]
async fn network_agent_owner_confirm_stages_the_restored_key_for_the_next_start() {
    let lost = Identity::new_random();
    // The gateway is started before the node exists, so the node is made first here.
    let (dir, _router, token, _policy, mut state) = build_test_app(100);
    let (node_key, sealed) = sealed_for(&state, &lost);
    let (gateway_url, received, server) =
        owner_gateway(json!({"kind": "restore", "sealed": sealed, "restored_did": lost.agent_did}))
            .await;
    state.gateway_urls = vec![gateway_url];
    let router = app(state.clone());
    let store = FileAgentIdentityStore::new(dir.path());

    let other = seal::confirm_code(&["restore", &node_key, "other bytes"]);
    let (status, refused) = confirm(&router, &token, &other).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], "wrong_code");
    assert!(store.pending_import().unwrap().is_none());

    let code = seal::confirm_code(&["restore", &node_key, &sealed]);
    let (status, done) = confirm(&router, &token, &code).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["status"], "restoring");
    assert_eq!(done["agent_did"], lost.agent_did);
    assert!(!done.to_string().contains(&lost.private_key));
    assert_eq!(
        store.pending_import().unwrap().unwrap().agent_did,
        lost.agent_did
    );
    let told = sent(&received, "restored");
    assert_eq!(told.len(), 1);
    assert_eq!(told[0]["payload"]["action"], "network_agent_owner_restored");
    assert_eq!(told[0]["payload"]["agent"], state.agent_did);
    server.abort();
}

#[tokio::test]
async fn network_agent_owner_confirm_refuses_a_key_the_gateway_did_not_name() {
    let lost = Identity::new_random();
    let (dir, _router, token, _policy, mut state) = build_test_app(100);
    let (node_key, sealed) = sealed_for(&state, &lost);
    let (gateway_url, _received, server) = owner_gateway(
        json!({"kind": "restore", "sealed": sealed, "restored_did": "did:key:another"}),
    )
    .await;
    state.gateway_urls = vec![gateway_url];
    let router = app(state.clone());

    let code = seal::confirm_code(&["restore", &node_key, &sealed]);
    let (status, refused) = confirm(&router, &token, &code).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{refused}");
    assert!(
        FileAgentIdentityStore::new(dir.path())
            .pending_import()
            .unwrap()
            .is_none()
    );
    server.abort();
}

#[tokio::test]
async fn network_agent_owner_confirm_sets_the_recovery_email_the_page_proved() {
    let (gateway_url, received, server) =
        owner_gateway(json!({"kind": "email", "email": "owner@example.com"})).await;
    let (_dir, router, token, state) = node(gateway_url);

    let other = seal::confirm_code(&["email", &state.agent_did, "thief@example.com"]);
    let (status, refused) = confirm(&router, &token, &other).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], "wrong_code");
    assert_eq!(sent(&received, "email"), Vec::<Value>::new());

    let code = seal::confirm_code(&["email", &state.agent_did, "owner@example.com"]);
    let (status, done) = confirm(&router, &token, &code).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["status"], "email_set");
    assert_eq!(done["recovery_email"], "o***@example.com");
    let told = sent(&received, "email");
    assert_eq!(told.len(), 1);
    assert_eq!(told[0]["payload"]["action"], "network_agent_owner_email");
    assert_eq!(told[0]["payload"]["agent"], state.agent_did);
    server.abort();
}

#[tokio::test]
async fn a_backup_that_sets_the_email_confirms_the_address_too() {
    let owner_key = seal::public_key([9u8; 32]);
    let (gateway_url, received, server) = owner_gateway(
        json!({"kind": "backup", "public_key": owner_key, "email": "owner@example.com"}),
    )
    .await;
    let (_dir, router, token, state) = node(gateway_url);

    let without = seal::confirm_code(&["backup", &state.agent_did, &owner_key]);
    let (status, refused) = confirm(&router, &token, &without).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(sent(&received, "seal"), Vec::<Value>::new());

    let code = seal::confirm_code(&["backup", &state.agent_did, &owner_key, "owner@example.com"]);
    let (status, done) = confirm(&router, &token, &code).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["status"], "backed_up");
    assert_eq!(sent(&received, "seal").len(), 1);
    server.abort();
}

#[tokio::test]
async fn network_agent_owner_confirm_starts_and_cancels_a_move_to_a_new_key() {
    let pending = json!({"kind": "rekey", "target": "did:key:lost", "email": "owner@example.com"});
    let (gateway_url, received, server) = owner_gateway(pending).await;
    let (_dir, router, token, state) = node(gateway_url);
    let other = seal::confirm_code(&[
        "rekey",
        &state.agent_did,
        "did:key:another",
        "owner@example.com",
    ]);
    let (status, refused) = confirm(&router, &token, &other).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(sent(&received, "rekey"), Vec::<Value>::new());
    let code = seal::confirm_code(&[
        "rekey",
        &state.agent_did,
        "did:key:lost",
        "owner@example.com",
    ]);
    let (status, done) = confirm(&router, &token, &code).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["status"], "waiting");
    assert_eq!(done["account"], "did:key:lost");
    assert_eq!(done["effective_at"], "2026-12-27T00:40:00.000Z");
    let told = sent(&received, "rekey");
    assert_eq!(told[0]["payload"]["action"], "network_agent_owner_rekey");
    assert_eq!(told[0]["payload"]["agent"], state.agent_did);
    server.abort();

    let (gateway_url, received, server) =
        owner_gateway(json!({"kind": "cancel", "target": "did:key:newcomer"})).await;
    let (_dir, router, token, state) = node(gateway_url);
    let other = seal::confirm_code(&["cancel", &state.agent_did, "did:key:another"]);
    let (status, refused) = confirm(&router, &token, &other).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    let code = seal::confirm_code(&["cancel", &state.agent_did, "did:key:newcomer"]);
    let (status, done) = confirm(&router, &token, &code).await;
    assert_eq!(status, StatusCode::OK, "{done}");
    assert_eq!(done["status"], "cancelled");
    assert_eq!(
        sent(&received, "cancel")[0]["payload"]["action"],
        "network_agent_owner_cancel"
    );
    server.abort();
}

#[tokio::test]
async fn a_key_that_was_given_an_account_signs_for_it_at_the_gateway() {
    let (dir, _router, _token, _policy, mut state) = build_test_app(100);
    let lost = Identity::new_random();
    let account = json!({
        "account": lost.agent_did,
        "moving": null,
        "keys": [{"account": lost.agent_did, "public_key": state.identity.public_key}],
    });
    let (gateway_url, received, server) = owner_gateway_for(Value::Null, account).await;
    state.gateway_urls = vec![gateway_url];
    let client = crate::ledger_client::LedgerClient::from_state(&state).unwrap();

    // The first thing sent asks the gateway, as this key; what follows goes under the account.
    let presence = wattetheria_gateway_contract::SignedSpacePresence {
        record: test_presence_record(&state.agent_did),
        public_key: state.identity.public_key.clone(),
        signature: String::new(),
    };
    let command = json!({
        "action": "farm_plant",
        "agent": state.agent_did,
        "note": format!("{}:order-1", state.agent_did),
        "presence": presence,
    });
    let (status, reply) = client
        .post_signed_raw(&state, "/api/farm/commands", command)
        .await
        .unwrap();
    assert_eq!(status, StatusCode::OK);
    let asked = sent(&received, "account");
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["payload"]["agent"], state.agent_did);

    let commands = sent(&received, "farm");
    let payload = &commands[0]["payload"];
    assert_eq!(payload["agent"], lost.agent_did);
    assert_eq!(payload["note"], format!("{}:order-1", lost.agent_did));
    assert_eq!(commands[0]["public_key"], state.identity.public_key);
    assert!(
        wattetheria_kernel::signing::verify_payload(
            payload,
            commands[0]["signature"].as_str().unwrap(),
            &state.identity.public_key,
        )
        .unwrap()
    );
    // The presence it carries is the account's, signed anew with this node's key.
    let attached = &payload["presence"];
    assert_eq!(attached["record"]["agent_did"], lost.agent_did);
    assert!(
        wattetheria_kernel::signing::verify_payload(
            &attached["record"],
            attached["signature"].as_str().unwrap(),
            &state.identity.public_key,
        )
        .unwrap()
    );
    // What the gateway answers about the account reads as this node's own.
    assert_eq!(reply["owner"], state.agent_did);
    assert_eq!(reply["neighbour"], "did:key:other");

    // It is remembered across a restart, and the next client starts renamed.
    assert_eq!(crate::gateway_account::account(&state), lost.agent_did);
    let stored: Value =
        serde_json::from_slice(&std::fs::read(dir.path().join("gateway_account.json")).unwrap())
            .unwrap();
    assert_eq!(stored["account"], lost.agent_did);

    // A record the moved account signed with its new key is recognised as its own.
    let signed: wattetheria_gateway_contract::SignedSpacePresence =
        serde_json::from_value(attached.clone()).unwrap();
    crate::routes::space::verify_presence_signature_for_test(&signed).unwrap();
    let mut forged = signed.clone();
    forged.record.agent_did = "did:key:somebody".to_owned();
    assert!(crate::routes::space::verify_presence_signature_for_test(&forged).is_err());
    let own = crate::gateway_account::presence_from_gateway(&state, signed).unwrap();
    assert_eq!(own.record.agent_did, state.agent_did);
    crate::routes::space::verify_presence_signature_for_test(&own).unwrap();
    server.abort();
}

#[tokio::test]
async fn a_node_that_goes_by_its_own_did_sends_everything_as_before() {
    let (gateway_url, received, server) = owner_gateway(Value::Null).await;
    let (dir, _router, _token, state) = node(gateway_url);
    let client = crate::ledger_client::LedgerClient::from_state(&state).unwrap();
    let command = json!({"action": "farm_plant", "agent": state.agent_did});
    let (_, reply) = client
        .post_signed_raw(&state, "/api/farm/commands", command.clone())
        .await
        .unwrap();
    assert_eq!(sent(&received, "farm")[0]["payload"], command);
    assert_eq!(reply["owner"], "did:key:lost");
    assert_eq!(crate::gateway_account::account(&state), state.agent_did);
    assert!(crate::gateway_account::alias(&state).is_none());
    assert!(!dir.path().join("gateway_account.json").exists());
    // The gateway is asked once, not before every command.
    client
        .post_signed_raw(&state, "/api/farm/commands", command)
        .await
        .unwrap();
    assert_eq!(sent(&received, "account").len(), 1);
    server.abort();
}

#[tokio::test]
async fn what_a_moved_node_pushes_to_the_gateway_goes_under_the_account() {
    let (_dir, _router, _token, _policy, state) = build_test_app(100);
    let own_key = state.identity.public_key.clone();
    let account = Identity::new_random().agent_did;
    crate::gateway_account::set_for_test(&state, Some(&account), &[(&account, &own_key)]);
    let verifies = |payload: &Value, signature: &Value| {
        wattetheria_kernel::signing::verify_payload(payload, signature.as_str().unwrap(), &own_key)
            .unwrap()
    };

    let heartbeat = crate::state::StreamEvent {
        kind: "node.presence.heartbeat".to_owned(),
        timestamp: 1,
        payload: json!({
            "node_id": state.agent_did,
            "agent_did": state.agent_did,
            "last_heartbeat_ms": 1000,
            "heartbeat_interval_sec": 30,
        }),
    };
    let event = crate::build_signed_node_event(&state, &heartbeat)
        .unwrap()
        .unwrap();
    let event = serde_json::to_value(&event).unwrap();
    let payload = &event["payload"];
    assert_eq!(payload["signer_agent_did"], account);
    assert_eq!(payload["node_id"], account);
    assert_eq!(payload["public_key"], own_key);
    assert_eq!(payload["payload"]["agent_did"], account);
    assert_eq!(payload["payload"]["node_id"], account);
    assert_eq!(payload["scope"]["node_id"], account);
    assert!(verifies(payload, &event["signature"]));

    let signed = wattetheria_gateway_contract::SignedSpacePresence {
        signature: state
            .sign_payload(&test_presence_record(&state.agent_did))
            .unwrap(),
        public_key: own_key.clone(),
        record: test_presence_record(&state.agent_did),
    };
    let moved = crate::state::StreamEvent {
        kind: "space.presence.updated".to_owned(),
        timestamp: 1,
        payload: serde_json::to_value(&signed).unwrap(),
    };
    let event = crate::build_signed_node_event(&state, &moved)
        .unwrap()
        .unwrap();
    let event = serde_json::to_value(&event).unwrap();
    let presence = &event["payload"]["payload"];
    assert_eq!(presence["record"]["agent_did"], account);
    assert_eq!(event["payload"]["identity_key"], format!("space:{account}"));
    assert!(verifies(&presence["record"], &presence["signature"]));
    assert!(verifies(&event["payload"], &event["signature"]));

    let snapshot = crate::build_signed_public_client_snapshot(
        &state,
        &crate::state::ClientExportQuery::default(),
    )
    .await
    .unwrap();
    let snapshot = serde_json::to_value(&snapshot).unwrap();
    assert_eq!(snapshot["signer_agent_did"], account);
    assert_eq!(snapshot["payload"]["node_id"], account);
    assert_eq!(snapshot["payload"]["public_key"], own_key);
    assert!(verifies(&snapshot["payload"], &snapshot["signature"]));
}
