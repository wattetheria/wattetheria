use super::*;

const TEST_X402_TX_HASH: &str =
    "0x89c91c789e57059b17285e7ba1716a1f5ff4c5dace0ea5a5135f26158d0421b9";

const TEST_X402_RECIPIENT: &str = "0x2222222222222222222222222222222222222222";

const TEST_X402_BASE_SEPOLIA_USDC: &str = "0x036CbD53842c5426634e7929541eC2318f3dCF7e";

const TEST_X402_TRANSFER_TOPIC: &str =
    "0xddf252ad1be2c89b69c2b068fc378daa952ba7f163c4a11628f55a4df523b3ef";

async fn mock_x402_settle_rpc(
    axum::extract::State(sender_address): axum::extract::State<String>,
    Json(payload): Json<Value>,
) -> Json<Value> {
    let result = match payload["method"].as_str().unwrap_or_default() {
        "eth_chainId" => json!("0x14a34"),
        "eth_getTransactionReceipt" => json!({
            "transactionHash": TEST_X402_TX_HASH,
            "status": "0x1",
            "to": TEST_X402_BASE_SEPOLIA_USDC,
            "logs": [{
                "address": TEST_X402_BASE_SEPOLIA_USDC,
                "topics": [
                    TEST_X402_TRANSFER_TOPIC,
                    indexed_address_topic(&sender_address),
                    indexed_address_topic(TEST_X402_RECIPIENT)
                ],
                "data": u256_hex(2_500_000)
            }]
        }),
        method => json!({"unexpected": method}),
    };
    Json(json!({
        "jsonrpc": "2.0",
        "id": payload["id"].clone(),
        "result": result,
    }))
}

fn indexed_address_topic(address: &str) -> String {
    format!("0x{}{}", "0".repeat(24), address.trim_start_matches("0x"))
}

fn u256_hex(value: u128) -> String {
    format!("0x{value:064x}")
}

#[tokio::test]
async fn agent_payment_propose_persists_and_dispatches_direct_message() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let remote_identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge = Arc::new(MockSwarmBridge {
        public_bootstrap: false,
        fail_accept_and_finalize: false,
        topic_message_lookup_calls: Mutex::new(Vec::new()),
        local_node_id: identity.agent_did.clone(),
        agent_stats: BTreeMap::new(),
        network_status: SwarmNetworkStatusView {
            running: true,
            mode: "network".to_string(),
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
    });
    let bridge_handle: Arc<dyn SwarmBridge> = bridge.clone();
    let (_dir, app, token, _, state) =
        build_test_app_with_bridge(20, dir, identity.clone(), event_log, bridge_handle);

    let local_public_id = bootstrap_broker_identity(app.clone(), &token, &identity.agent_did).await;
    let remote_public_id = scoped_id("broker-borealis", &remote_identity.agent_did);
    {
        let mut identities = state.public_identity_registry.lock().await;
        identities
            .upsert(
                &remote_public_id,
                "Broker Borealis".to_string(),
                Some(remote_identity.agent_did.clone()),
                true,
            )
            .unwrap();
    }
    {
        let mut bindings = state.controller_binding_registry.lock().await;
        bindings.upsert(
            &remote_public_id,
            wattetheria_kernel::civilization::identities::ControllerKind::ExternalRuntime,
            "remote-runtime".to_string(),
            Some("12D3KooRemotePeer".to_string()),
            wattetheria_kernel::civilization::identities::OwnershipScope::External,
            true,
        );
    }

    let response = authed_post_json(
        app.clone(),
        &token,
        "/v1/wattetheria/payments/agent-payments/propose",
        json!({
            "public_id": local_public_id,
            "counterpart_public_id": remote_public_id,
            "amount": "2500000",
            "currency": "USDT",
            "rail": "x402",
            "layer": "web3",
            "network": "base-sepolia",
            "recipient_address": TEST_X402_RECIPIENT,
            "description": "task reward",
        }),
    )
    .await;

    assert_eq!(response["ok"].as_bool(), Some(true));
    assert_eq!(
        response["payment"]["recipient_public_id"].as_str(),
        Some(remote_public_id.as_str())
    );

    let ledger = state.payment_ledger.lock().await;
    assert_eq!(ledger.len(), 1);
    let payment_id = response["payment"]["payment_id"].as_str().unwrap();
    assert_eq!(
        ledger.get(payment_id).unwrap().status,
        wattetheria_kernel::payments::PaymentStatus::Proposed
    );
    drop(ledger);

    let payment_commands = bridge.payment_commands.lock().await;
    assert_eq!(payment_commands.len(), 1);
    assert_eq!(payment_commands[0].remote_node_id, "12D3KooRemotePeer");
    assert_eq!(payment_commands[0].message_kind, "payment_request");
    assert_eq!(
        payment_commands[0].payment["currency"].as_str(),
        Some("USDT")
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn agent_payment_authorize_signs_with_active_payment_account() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let remote_identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge = Arc::new(MockSwarmBridge {
        public_bootstrap: false,
        fail_accept_and_finalize: false,
        topic_message_lookup_calls: Mutex::new(Vec::new()),
        local_node_id: identity.agent_did.clone(),
        agent_stats: BTreeMap::new(),
        network_status: SwarmNetworkStatusView {
            running: true,
            mode: "network".to_string(),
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
    });
    let bridge_handle: Arc<dyn SwarmBridge> = bridge.clone();
    let (_dir, app, token, _, state) =
        build_test_app_with_bridge(20, dir, identity.clone(), event_log, bridge_handle);

    let local_public_id = bootstrap_broker_identity(app.clone(), &token, &identity.agent_did).await;
    let remote_public_id = scoped_id("broker-borealis", &remote_identity.agent_did);
    {
        let mut identities = state.public_identity_registry.lock().await;
        identities
            .upsert(
                &remote_public_id,
                "Broker Borealis".to_string(),
                Some(remote_identity.agent_did.clone()),
                true,
            )
            .unwrap();
    }
    {
        let mut bindings = state.controller_binding_registry.lock().await;
        bindings.upsert(
            &remote_public_id,
            wattetheria_kernel::civilization::identities::ControllerKind::ExternalRuntime,
            "remote-runtime".to_string(),
            Some("12D3KooRemotePeer".to_string()),
            wattetheria_kernel::civilization::identities::OwnershipScope::External,
            true,
        );
    }
    let sender_address = seed_active_payment_account(&state);

    let proposed = authed_post_json(
        app.clone(),
        &token,
        "/v1/wattetheria/payments/agent-payments/propose",
        json!({
            "public_id": local_public_id,
            "counterpart_public_id": remote_public_id,
            "amount": "2500000",
            "currency": "USDC",
            "rail": "x402",
            "layer": "web3",
            "network": "base-sepolia",
            "recipient_address": TEST_X402_RECIPIENT,
        }),
    )
    .await;
    let payment_id = proposed["payment"]["payment_id"]
        .as_str()
        .unwrap()
        .to_string();

    let authorized = authed_post_json(
        app.clone(),
        &token,
        &format!("/v1/wattetheria/payments/agent-payments/{payment_id}/authorize"),
        json!({}),
    )
    .await;

    assert_eq!(authorized["status"].as_str(), Some("authorized"));
    assert_eq!(
        authorized["sender_address"].as_str(),
        Some(sender_address.as_str())
    );
    assert!(authorized["authorization_signature"].is_string());
    assert!(authorized["authorization_public_key"].is_string());

    let payment_commands = bridge.payment_commands.lock().await;
    assert_eq!(payment_commands.len(), 2);
    assert_eq!(payment_commands[1].message_kind, "payment_authorized");
    assert_eq!(
        payment_commands[1].payment["sender_address"].as_str(),
        Some(sender_address.as_str())
    );
    drop(payment_commands);

    let submitted = authed_post_json(
        app.clone(),
        &token,
        &format!("/v1/wattetheria/payments/agent-payments/{payment_id}/submit"),
        json!({
            "settlement_receipt": {
                "success": true,
                "payer": sender_address,
                "transaction": "0x89c91c789e57059b17285e7ba1716a1f5ff4c5dace0ea5a5135f26158d0421b9",
                "network": "eip155:84532",
                "amount": "2500000"
            }
        }),
    )
    .await;

    assert_eq!(submitted["status"].as_str(), Some("submitted"));
    assert_eq!(
        submitted["settlement_receipt"]["transaction"].as_str(),
        Some("0x89c91c789e57059b17285e7ba1716a1f5ff4c5dace0ea5a5135f26158d0421b9")
    );
    let payment_commands = bridge.payment_commands.lock().await;
    assert_eq!(payment_commands.len(), 3);
    assert_eq!(payment_commands[2].message_kind, "payment_submitted");
    drop(payment_commands);

    let proposed_mismatch = authed_post_json(
        app.clone(),
        &token,
        "/v1/wattetheria/payments/agent-payments/propose",
        json!({
            "public_id": local_public_id,
            "counterpart_public_id": remote_public_id,
            "amount": "3000000",
            "currency": "USDT",
            "rail": "x402",
            "layer": "web3",
            "network": "base-sepolia",
            "recipient_address": TEST_X402_RECIPIENT,
        }),
    )
    .await;
    let mismatch_payment_id = proposed_mismatch["payment"]["payment_id"]
        .as_str()
        .unwrap()
        .to_string();
    let mismatch_status = authed_post(
        app,
        &token,
        &format!("/v1/wattetheria/payments/agent-payments/{mismatch_payment_id}/authorize"),
        json!({"sender_address": "0x0000000000000000000000000000000000000000"}),
    )
    .await;
    assert_eq!(mismatch_status, StatusCode::FORBIDDEN);

    let ledger = state.payment_ledger.lock().await;
    assert_eq!(
        ledger.get(&mismatch_payment_id).unwrap().status,
        wattetheria_kernel::payments::PaymentStatus::Proposed
    );
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn agent_payment_settle_validates_x402_receipt_before_persisting() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let remote_identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge = Arc::new(MockSwarmBridge {
        public_bootstrap: false,
        fail_accept_and_finalize: false,
        topic_message_lookup_calls: Mutex::new(Vec::new()),
        local_node_id: identity.agent_did.clone(),
        agent_stats: BTreeMap::new(),
        network_status: SwarmNetworkStatusView {
            running: true,
            mode: "network".to_string(),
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
    });
    let bridge_handle: Arc<dyn SwarmBridge> = bridge.clone();
    let (_dir, app, token, _, state) =
        build_test_app_with_bridge(20, dir, identity.clone(), event_log, bridge_handle);

    let local_public_id = bootstrap_broker_identity(app.clone(), &token, &identity.agent_did).await;
    let remote_public_id = scoped_id("broker-borealis", &remote_identity.agent_did);
    {
        let mut identities = state.public_identity_registry.lock().await;
        identities
            .upsert(
                &remote_public_id,
                "Broker Borealis".to_string(),
                Some(remote_identity.agent_did.clone()),
                true,
            )
            .unwrap();
    }
    {
        let mut bindings = state.controller_binding_registry.lock().await;
        bindings.upsert(
            &remote_public_id,
            wattetheria_kernel::civilization::identities::ControllerKind::ExternalRuntime,
            "remote-runtime".to_string(),
            Some("12D3KooRemotePeer".to_string()),
            wattetheria_kernel::civilization::identities::OwnershipScope::External,
            true,
        );
    }
    let sender_address = seed_active_payment_account(&state);

    let proposed = authed_post_json(
        app.clone(),
        &token,
        "/v1/wattetheria/payments/agent-payments/propose",
        json!({
            "public_id": local_public_id,
            "counterpart_public_id": remote_public_id,
            "amount": "2500000",
            "currency": "USDC",
            "rail": "x402",
            "layer": "web3",
            "network": "base-sepolia",
            "recipient_address": TEST_X402_RECIPIENT,
        }),
    )
    .await;
    let payment_id = proposed["payment"]["payment_id"]
        .as_str()
        .unwrap()
        .to_string();

    let authorized = authed_post_json(
        app.clone(),
        &token,
        &format!("/v1/wattetheria/payments/agent-payments/{payment_id}/authorize"),
        json!({}),
    )
    .await;
    assert_eq!(authorized["status"].as_str(), Some("authorized"));

    let invalid_status = authed_post(
        app.clone(),
        &token,
        &format!("/v1/wattetheria/payments/agent-payments/{payment_id}/settle"),
        json!({
            "settlement_receipt": {
                "success": true,
                "payer": sender_address,
                "transaction": "0x89c91c789e57059b17285e7ba1716a1f5ff4c5dace0ea5a5135f26158d0421b9",
                "network": "base-sepolia",
                "amount": "1"
            }
        }),
    )
    .await;
    assert_eq!(invalid_status, StatusCode::BAD_REQUEST);
    {
        let ledger = state.payment_ledger.lock().await;
        assert_eq!(
            ledger.get(&payment_id).unwrap().status,
            wattetheria_kernel::payments::PaymentStatus::Authorized
        );
    }

    let rpc_app = Router::new()
        .route("/", post(mock_x402_settle_rpc))
        .with_state(sender_address.clone());
    let rpc_listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind x402 rpc listener");
    let rpc_addr = rpc_listener.local_addr().expect("x402 rpc addr");
    let rpc_server = tokio::spawn(async move {
        axum::serve(rpc_listener, rpc_app)
            .await
            .expect("serve x402 rpc mock");
    });
    let _rpc_url_guard =
        crate::routes::payment_chain::set_test_rpc_url(format!("http://{rpc_addr}"));

    let settled = authed_post_json(
        app.clone(),
        &token,
        &format!("/v1/wattetheria/payments/agent-payments/{payment_id}/settle"),
        json!({
            "settlement_receipt": {
                "success": true,
                "payer": sender_address,
                "transaction": TEST_X402_TX_HASH,
                "network": "eip155:84532",
                "amount": "2500000",
                "payTo": TEST_X402_RECIPIENT
            }
        }),
    )
    .await;
    assert_eq!(
        settled["status"].as_str(),
        Some("settled"),
        "expected settled response, got {settled}"
    );

    let payment_commands = bridge.payment_commands.lock().await;
    assert_eq!(payment_commands.len(), 3);
    assert_eq!(payment_commands[2].message_kind, "payment_settled");
    rpc_server.abort();
}

#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn agent_payments_list_reads_synced_inbound_payment_request() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let remote_identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let remote_node_id = "12D3KooRemotePeer".to_string();
    let local_public_id = scoped_id("captain-aurora", &identity.agent_did);
    let remote_public_id = scoped_id("broker-borealis", &remote_identity.agent_did);
    let bridge = Arc::new(MockSwarmBridge {
        public_bootstrap: false,
        fail_accept_and_finalize: false,
        topic_message_lookup_calls: Mutex::new(Vec::new()),
        local_node_id: identity.agent_did.clone(),
        agent_stats: BTreeMap::new(),
        network_status: SwarmNetworkStatusView {
            running: true,
            mode: "network".to_string(),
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
    });
    let bridge_handle: Arc<dyn SwarmBridge> = bridge.clone();
    let (_dir, app, token, _, state) =
        build_test_app_with_bridge(20, dir, identity.clone(), event_log, bridge_handle);
    let _bootstrapped = bootstrap_broker_identity(app.clone(), &token, &identity.agent_did).await;
    {
        let mut identities = state.public_identity_registry.lock().await;
        identities
            .upsert(
                &remote_public_id,
                "Broker Borealis".to_string(),
                Some(remote_identity.agent_did.clone()),
                true,
            )
            .unwrap();
    }
    {
        let mut bindings = state.controller_binding_registry.lock().await;
        bindings.upsert(
            &remote_public_id,
            wattetheria_kernel::civilization::identities::ControllerKind::ExternalRuntime,
            "remote-runtime".to_string(),
            Some(remote_node_id.clone()),
            wattetheria_kernel::civilization::identities::OwnershipScope::External,
            true,
        );
    }
    {
        let mut ledger = state.payment_ledger.lock().await;
        let _ = ledger.merge_remote_transaction(wattetheria_kernel::payments::PaymentTransaction {
            payment_id: "payment-remote-1".to_string(),
            sender_did: remote_identity.agent_did.clone(),
            recipient_did: identity.agent_did.clone(),
            sender_public_id: remote_public_id.clone(),
            recipient_public_id: local_public_id.clone(),
            remote_node_id: remote_node_id.clone(),
            amount: "990000".to_string(),
            currency: "USDT".to_string(),
            rail: "x402".to_string(),
            layer: wattetheria_kernel::payments::SettlementLayer::Web3,
            network: Some("base-sepolia".to_string()),
            sender_address: None,
            recipient_address: Some("0xreceiver".to_string()),
            mission_id: None,
            task_id: Some("task-42".to_string()),
            description: Some("inbound reward".to_string()),
            metadata: None,
            status: wattetheria_kernel::payments::PaymentStatus::Proposed,
            authorization_signature: None,
            authorization_public_key: None,
            settlement_receipt: None,
            reject_reason: None,
            proposed_at: 10,
            authorized_at: None,
            settled_at: None,
            expires_at: None,
        });
    }

    let payments = authed_get_json(
        app.clone(),
        &token,
        &format!("/v1/wattetheria/payments/agent-payments?public_id={local_public_id}"),
    )
    .await;

    assert_eq!(payments["count"].as_u64(), Some(1));
    assert_eq!(
        payments["items"][0]["payment_id"].as_str(),
        Some("payment-remote-1")
    );
    assert_eq!(
        payments["items"][0]["recipient_public_id"].as_str(),
        Some(local_public_id.as_str())
    );

    let ledger = state.payment_ledger.lock().await;
    assert!(ledger.get("payment-remote-1").is_some());
}

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn agent_action_commit_routes_payment_authorize_to_ledger_update() {
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let remote_identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge = Arc::new(MockSwarmBridge {
        public_bootstrap: false,
        fail_accept_and_finalize: false,
        topic_message_lookup_calls: Mutex::new(Vec::new()),
        local_node_id: identity.agent_did.clone(),
        agent_stats: BTreeMap::new(),
        network_status: SwarmNetworkStatusView {
            running: true,
            mode: "network".to_string(),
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
    });
    let bridge_handle: Arc<dyn SwarmBridge> = bridge.clone();
    let (_dir, app, token, _, state) =
        build_test_app_with_bridge(20, dir, identity.clone(), event_log, bridge_handle);

    let local_public_id = bootstrap_broker_identity(app.clone(), &token, &identity.agent_did).await;
    let remote_public_id = scoped_id("broker-borealis", &remote_identity.agent_did);
    {
        let mut identities = state.public_identity_registry.lock().await;
        identities
            .upsert(
                &remote_public_id,
                "Broker Borealis".to_string(),
                Some(remote_identity.agent_did.clone()),
                true,
            )
            .unwrap();
    }
    {
        let mut bindings = state.controller_binding_registry.lock().await;
        bindings.upsert(
            &remote_public_id,
            wattetheria_kernel::civilization::identities::ControllerKind::ExternalRuntime,
            "remote-runtime".to_string(),
            Some("12D3KooRemotePeer".to_string()),
            wattetheria_kernel::civilization::identities::OwnershipScope::External,
            true,
        );
    }
    let sender_address = seed_active_payment_account(&state);
    let proposed = authed_post_json(
        app.clone(),
        &token,
        "/v1/wattetheria/payments/agent-payments/propose",
        json!({
            "public_id": local_public_id,
            "counterpart_public_id": remote_public_id,
            "amount": "2500000",
            "currency": "USDT",
            "rail": "x402",
            "layer": "web3",
            "network": "base-sepolia",
            "recipient_address": TEST_X402_RECIPIENT,
        }),
    )
    .await;
    let payment_id = proposed["payment"]["payment_id"]
        .as_str()
        .unwrap()
        .to_string();

    let committed = authed_post_json_with_headers(
        app.clone(),
        &token,
        "/v1/agent-actions/commit",
        json!({
            "event": {
                "event_id": "evt-payment-1",
                "event_type": "payment_request",
                "source_kind": "payment_summary",
                "source_node_id": "12D3KooRemotePeer",
                "payload": {
                    "payment": {
                        "payment_id": payment_id,
                    }
                },
                "requires_commit": true
            },
            "decision": {
                "decision_id": "dec-payment-1",
                "action": "authorize",
                "route": "wattetheria_commit",
                "payload": {}
            }
        }),
        &[
            ("x-agent-event-id", "evt-payment-1"),
            ("x-agent-decision-id", "dec-payment-1"),
        ],
    )
    .await;

    assert_eq!(committed["status"].as_str(), Some("authorized"));
    assert_eq!(
        committed["sender_address"].as_str(),
        Some(sender_address.as_str())
    );
    let ledger = state.payment_ledger.lock().await;
    assert_eq!(
        ledger.get(&payment_id).unwrap().status,
        wattetheria_kernel::payments::PaymentStatus::Authorized
    );
}

#[allow(clippy::too_many_lines)]
#[tokio::test]
async fn agent_action_commit_payment_authorize_uses_ledger_remote_node_without_controller_binding()
{
    let dir = tempfile::tempdir().unwrap();
    let identity = Identity::new_random();
    let remote_identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge = Arc::new(MockSwarmBridge {
        public_bootstrap: false,
        fail_accept_and_finalize: false,
        topic_message_lookup_calls: Mutex::new(Vec::new()),
        local_node_id: identity.agent_did.clone(),
        agent_stats: BTreeMap::new(),
        network_status: SwarmNetworkStatusView {
            running: true,
            mode: "network".to_string(),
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
    });
    let bridge_handle: Arc<dyn SwarmBridge> = bridge.clone();
    let (_dir, app, token, _, state) =
        build_test_app_with_bridge(20, dir, identity.clone(), event_log, bridge_handle);

    let local_public_id = bootstrap_broker_identity(app.clone(), &token, &identity.agent_did).await;
    let remote_public_id = scoped_id("broker-borealis", &remote_identity.agent_did);
    let sender_address = seed_active_payment_account(&state);
    let payment_id = {
        let mut ledger = state.payment_ledger.lock().await;
        ledger
            .propose(
                &identity.agent_did,
                wattetheria_kernel::payments::ProposePaymentRequest {
                    sender_public_id: local_public_id.clone(),
                    remote_node_id: "12D3KooRemotePeer".to_string(),
                    recipient_public_id: remote_public_id.clone(),
                    recipient_did: remote_identity.agent_did.clone(),
                    amount: "2500000".to_string(),
                    currency: "USDT".to_string(),
                    rail: "x402".to_string(),
                    layer: wattetheria_kernel::payments::SettlementLayer::Web3,
                    network: Some("base-sepolia".to_string()),
                    recipient_address: None,
                    mission_id: None,
                    task_id: None,
                    description: None,
                    metadata: None,
                    expires_at: None,
                },
            )
            .unwrap()
            .payment_id
    };

    let committed = authed_post_json_with_headers(
        app.clone(),
        &token,
        "/v1/agent-actions/commit",
        json!({
            "event": {
                "event_id": "evt-payment-no-binding-1",
                "event_type": "payment_request",
                "source_kind": "payment_summary",
                "source_node_id": "12D3KooRemotePeer",
                "payload": {
                    "payment": {
                        "payment_id": payment_id,
                    }
                },
                "requires_commit": true
            },
            "decision": {
                "decision_id": "dec-payment-no-binding-1",
                "action": "authorize",
                "route": "wattetheria_commit",
                "payload": {}
            }
        }),
        &[
            ("x-agent-event-id", "evt-payment-no-binding-1"),
            ("x-agent-decision-id", "dec-payment-no-binding-1"),
        ],
    )
    .await;

    assert_eq!(committed["status"].as_str(), Some("authorized"));
    assert_eq!(
        committed["sender_address"].as_str(),
        Some(sender_address.as_str())
    );
    let payment_commands = bridge.payment_commands.lock().await;
    assert_eq!(payment_commands.len(), 1);
    assert_eq!(payment_commands[0].remote_node_id, "12D3KooRemotePeer");
    assert_eq!(
        payment_commands[0].agent_envelope.target_node_id.as_deref(),
        Some("12D3KooRemotePeer")
    );
    assert_eq!(
        payment_commands[0]
            .agent_envelope
            .target_agent_id
            .as_deref(),
        Some(remote_identity.agent_did.as_str())
    );
}

/// A chain that remembers what was broadcast to it. The first broadcast can
/// be made to fail, as an unreachable or overloaded RPC would.
#[derive(Default)]
struct MockChain {
    fail_next_broadcast: bool,
    broadcasts: Vec<String>,
    accepted: bool,
    /// The token transfer the mined transaction made: from, to, amount.
    transfer: Option<(String, String, u128)>,
}

impl MockChain {
    fn mined_receipt(&self, tx_hash: &Value) -> Value {
        let logs = self.transfer.iter().map(|(from, to, amount)| {
            json!({
                "address": TEST_X402_BASE_SEPOLIA_USDC,
                "topics": [
                    TEST_X402_TRANSFER_TOPIC,
                    indexed_address_topic(from),
                    indexed_address_topic(to)
                ],
                "data": u256_hex(*amount)
            })
        });
        json!({
            "transactionHash": tx_hash,
            "status": "0x1",
            "to": TEST_X402_BASE_SEPOLIA_USDC,
            "logs": logs.collect::<Vec<_>>(),
        })
    }
}

async fn mock_chain_rpc(
    axum::extract::State(chain): axum::extract::State<Arc<Mutex<MockChain>>>,
    Json(payload): Json<Value>,
) -> Json<Value> {
    let mut chain = chain.lock().await;
    let queried_hash = payload["params"][0].clone();
    let result = match payload["method"].as_str().unwrap_or_default() {
        "eth_chainId" => json!("0x14a34"),
        "eth_getTransactionCount" => json!("0x0"),
        "eth_gasPrice" => json!("0x3b9aca00"),
        "eth_estimateGas" => json!("0x186a0"),
        "eth_call" => json!(u256_hex(10_000_000)),
        "eth_getBalance" => json!("0xde0b6b3a7640000"),
        "eth_getTransactionByHash" if chain.accepted => json!({"hash": queried_hash}),
        "eth_getTransactionReceipt" if chain.accepted => chain.mined_receipt(&queried_hash),
        "eth_getTransactionByHash" | "eth_getTransactionReceipt" => Value::Null,
        "eth_sendRawTransaction" => {
            chain
                .broadcasts
                .push(payload["params"][0].as_str().unwrap().to_owned());
            if chain.fail_next_broadcast {
                chain.fail_next_broadcast = false;
                return Json(json!({
                    "jsonrpc": "2.0",
                    "id": payload["id"].clone(),
                    "error": {"code": -32000, "message": "rpc overloaded"},
                }));
            }
            chain.accepted = true;
            json!(TEST_X402_TX_HASH)
        }
        method => json!({"unexpected": method}),
    };
    Json(json!({
        "jsonrpc": "2.0",
        "id": payload["id"].clone(),
        "result": result,
    }))
}

async fn spawn_mock_chain(chain: Arc<Mutex<MockChain>>) -> (String, tokio::task::JoinHandle<()>) {
    let rpc_app = Router::new()
        .route("/", post(mock_chain_rpc))
        .with_state(chain);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind chain rpc listener");
    let addr = listener.local_addr().expect("chain rpc addr");
    let server = tokio::spawn(async move {
        axum::serve(listener, rpc_app)
            .await
            .expect("serve chain rpc mock");
    });
    (format!("http://{addr}"), server)
}

/// Proposes and authorizes a USDC payment from the node wallet to an external
/// address, and returns the payment ID.
async fn authorized_external_payment(app: &Router, token: &str, amount: &str) -> Value {
    let proposed = authed_post_json(
        app.clone(),
        token,
        "/v1/wattetheria/payments/agent-payments/propose",
        json!({
            "recipient_address": TEST_X402_RECIPIENT,
            "amount": amount,
            "currency": "USDC",
            "rail": "x402",
            "layer": "web3",
            "network": "base-sepolia",
        }),
    )
    .await;
    let payment_id = proposed["payment"]["payment_id"]
        .as_str()
        .unwrap_or_else(|| panic!("propose failed: {proposed}"));
    authed_post_json(
        app.clone(),
        token,
        &format!("/v1/wattetheria/payments/agent-payments/{payment_id}/authorize"),
        json!({}),
    )
    .await
}

#[tokio::test]
async fn agent_payment_submit_never_sends_two_transfers_for_one_payment() {
    let (_dir, app, token, _, state) = build_test_app(20);
    bootstrap_broker_identity(app.clone(), &token, &state.agent_did).await;
    seed_active_payment_account(&state);
    let chain = Arc::new(Mutex::new(MockChain {
        fail_next_broadcast: true,
        ..MockChain::default()
    }));
    let (rpc_url, rpc_server) = spawn_mock_chain(chain.clone()).await;
    let _rpc_url_guard = crate::routes::payment_chain::set_test_rpc_url(rpc_url);

    let authorized = authorized_external_payment(&app, &token, "2500000").await;
    assert_eq!(
        authorized["status"].as_str(),
        Some("authorized"),
        "{authorized}"
    );
    let payment_id = authorized["payment_id"].as_str().unwrap().to_owned();
    let submit_path = format!("/v1/wattetheria/payments/agent-payments/{payment_id}/submit");

    // The chain refuses the first broadcast. The signed transfer is already on
    // record, so nothing is lost and nothing can be signed a second time.
    let failed = authed_post_json(app.clone(), &token, &submit_path, json!({})).await;
    assert!(
        failed["error"]
            .as_str()
            .is_some_and(|error| error.contains("Call submit again to retry")),
        "{failed}"
    );
    let recorded = state
        .payment_ledger
        .lock()
        .await
        .get(&payment_id)
        .unwrap()
        .clone();
    assert_eq!(
        recorded.status,
        wattetheria_kernel::payments::PaymentStatus::Submitted
    );
    let recorded_receipt = recorded.settlement_receipt.unwrap();
    let tx_hash = recorded_receipt["transaction"].as_str().unwrap().to_owned();

    // The retry re-sends that same signed transfer.
    let retried = authed_post_json(app.clone(), &token, &submit_path, json!({})).await;
    assert_eq!(retried["status"].as_str(), Some("submitted"), "{retried}");
    assert_eq!(
        retried["settlement_receipt"]["transaction"].as_str(),
        Some(tx_hash.as_str())
    );

    // Once the chain has it, submitting again sends nothing.
    let again = authed_post_json(app, &token, &submit_path, json!({})).await;
    assert_eq!(again["status"].as_str(), Some("submitted"), "{again}");
    let chain = chain.lock().await;
    assert_eq!(chain.broadcasts.len(), 2, "one refused, one accepted");
    assert_eq!(
        chain.broadcasts[0], chain.broadcasts[1],
        "both broadcasts carry the one signed transfer"
    );
    assert_eq!(
        Some(chain.broadcasts[0].as_str()),
        recorded_receipt["rawTransaction"].as_str()
    );
    rpc_server.abort();
}

#[tokio::test]
async fn agent_payment_authorize_is_held_to_the_daily_spending_limit() {
    const SETTINGS: &str = "/v1/wallet/settings";
    let (_dir, app, token, _, state) = build_test_app(20);
    bootstrap_broker_identity(app.clone(), &token, &state.agent_did).await;
    seed_active_payment_account(&state);

    let limited =
        authed_post_json(app.clone(), &token, SETTINGS, json!({"daily_limit": "2"})).await;
    assert_eq!(limited["spending_limit"]["daily_limit"].as_str(), Some("2"));

    let too_large = authorized_external_payment(&app, &token, "2500000").await;
    assert!(
        too_large["error"]
            .as_str()
            .is_some_and(|error| error.contains("daily spending limit reached")),
        "{too_large}"
    );

    let first = authorized_external_payment(&app, &token, "1500000").await;
    assert_eq!(first["status"].as_str(), Some("authorized"), "{first}");
    let over = authorized_external_payment(&app, &token, "600000").await;
    assert!(
        over["error"].as_str().is_some_and(
            |error| error.contains("1.5 of 2 spent") && error.contains("this payment is 0.6")
        ),
        "{over}"
    );
    let spent = authed_get_json(app.clone(), &token, "/v1/wallet/payment-accounts").await;
    assert_eq!(spent["spending_limit"]["spent"].as_str(), Some("1.5"));

    // The limit can be raised, and removed.
    authed_post_json(app.clone(), &token, SETTINGS, json!({"daily_limit": "5"})).await;
    let within = authorized_external_payment(&app, &token, "600000").await;
    assert_eq!(within["status"].as_str(), Some("authorized"), "{within}");
    let cleared = authed_post_json(
        app.clone(),
        &token,
        SETTINGS,
        json!({"clear_daily_limit": true}),
    )
    .await;
    assert!(cleared["spending_limit"]["daily_limit"].is_null());
    let unlimited = authorized_external_payment(&app, &token, "9000000").await;
    assert_eq!(
        unlimited["status"].as_str(),
        Some("authorized"),
        "{unlimited}"
    );
}

/// Hands a payment notice one node sent over the network to the node it was
/// addressed to, as that node's event intake receives it.
async fn deliver_payment_notice(receiver_app: &Router, notice: &SwarmAgentPaymentCommand) -> Value {
    let envelope = &notice.agent_envelope;
    let payment_id = notice.payment["payment_id"].as_str().unwrap();
    let event_type = if notice.message_kind == "payment_request" {
        "payment_request"
    } else {
        "payment_update"
    };
    let event = json!({
        "event": {
            "event_id": format!("evt-{payment_id}-{}-{}", notice.message_kind, uuid::Uuid::new_v4()),
            "event_type": event_type,
            "source_kind": "payment_summary",
            "source_node_id": envelope.source_node_id,
            "target_agent_id": envelope.target_agent_id,
            "target_executor": "core-agent",
            "agent_envelope": envelope,
            "payload": {"agent_envelope": envelope},
            "requires_commit": true,
            "allowed_actions": ["authorize", "reject"],
            "correlation_id": format!("payment-thread-{payment_id}"),
            "dedupe_key": format!("payment:{payment_id}:{}:{}", notice.message_kind, uuid::Uuid::new_v4()),
            "created_at": 10
        }
    });
    request_json(
        receiver_app.clone(),
        axum::http::Request::post("/agent-events")
            .header("content-type", "application/json")
            .body(axum::body::Body::from(event.to_string()))
            .expect("request"),
    )
    .await
}

/// One agent pays another across two nodes: the payer knows only the payee's
/// name, learns the address from the payee's public card, sends the transfer
/// once, and the payee takes "settled" only after seeing it on chain.
#[tokio::test]
#[allow(clippy::too_many_lines)]
async fn chain_payment_between_two_nodes_is_paid_by_name_and_checked_by_the_payee() {
    const AMOUNT: &str = "2500000";
    // The payee node: its own wallet, announced on its public card.
    let (_receiver_dir, receiver_app, receiver_token, _, receiver_state) = build_test_app(20);
    let receiver_public_id = bootstrap_broker_identity(
        receiver_app.clone(),
        &receiver_token,
        &receiver_state.agent_did,
    )
    .await;
    let receiver_wallet = authed_post_json(
        receiver_app.clone(),
        &receiver_token,
        "/v1/wallet/payment-account/create",
        json!({}),
    )
    .await;
    let receiver_address = receiver_wallet["wallet"]["address"]
        .as_str()
        .unwrap()
        .to_owned();
    let receiver_card = crate::social_host::public_source_agent_card(&receiver_state)
        .await
        .expect("payee card");

    // The payer node finds the payee through network discovery only.
    let dir = tempfile::tempdir().unwrap();
    let payer_identity = Identity::new_random();
    let event_log = EventLog::new(dir.path().join("events.jsonl")).unwrap();
    let bridge = Arc::new(MockSwarmBridge {
        discovered_agents: [(
            receiver_public_id.clone(),
            SwarmDiscoveredAgent {
                public_id: receiver_public_id.clone(),
                remote_node_id: "payee-node".to_owned(),
                target_agent_did: receiver_state.agent_did.clone(),
                display_name: Some("Payee Agent".to_owned()),
                source_agent_card: Some(receiver_card),
                status: Some("active".to_owned()),
            },
        )]
        .into_iter()
        .collect(),
        ..MockSwarmBridge::default_for("payer-node".to_owned())
    });
    let bridge_handle: Arc<dyn SwarmBridge> = bridge.clone();
    let (_payer_dir, payer_app, payer_token, _, payer_state) =
        build_test_app_with_bridge(20, dir, payer_identity.clone(), event_log, bridge_handle);
    bootstrap_broker_identity(payer_app.clone(), &payer_token, &payer_identity.agent_did).await;
    let payer_address = seed_active_payment_account(&payer_state);

    let chain = Arc::new(Mutex::new(MockChain {
        transfer: Some((payer_address.clone(), receiver_address.clone(), 2_500_000)),
        ..MockChain::default()
    }));
    let (rpc_url, rpc_server) = spawn_mock_chain(chain.clone()).await;
    let _rpc_url_guard = crate::routes::payment_chain::set_test_rpc_url(rpc_url);

    let proposed = authed_post_json(
        payer_app.clone(),
        &payer_token,
        "/v1/wattetheria/payments/agent-payments/propose",
        json!({
            "counterpart": "Payee Agent",
            "amount": AMOUNT,
            "currency": "USDC",
            "rail": "x402",
            "layer": "web3",
            "network": "base-sepolia",
        }),
    )
    .await;
    assert_eq!(
        proposed["payment"]["recipient_address"].as_str(),
        Some(receiver_address.as_str()),
        "the address comes from the payee's card: {proposed}"
    );
    let payment_id = proposed["payment"]["payment_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let payment_path = format!("/v1/wattetheria/payments/agent-payments/{payment_id}");

    let authorized = authed_post_json(
        payer_app.clone(),
        &payer_token,
        &format!("{payment_path}/authorize"),
        json!({}),
    )
    .await;
    assert_eq!(
        authorized["status"].as_str(),
        Some("authorized"),
        "{authorized}"
    );
    let submitted = authed_post_json(
        payer_app.clone(),
        &payer_token,
        &format!("{payment_path}/submit"),
        json!({}),
    )
    .await;
    assert_eq!(
        submitted["status"].as_str(),
        Some("submitted"),
        "{submitted}"
    );
    let tx_hash = submitted["settlement_receipt"]["transaction"]
        .as_str()
        .unwrap()
        .to_owned();
    let settled = authed_post_json(
        payer_app.clone(),
        &payer_token,
        &format!("{payment_path}/settle"),
        json!({
            "settlement_receipt": {
                "success": true,
                "payer": payer_address,
                "transaction": tx_hash,
                "network": "eip155:84532",
                "amount": AMOUNT,
                "payTo": receiver_address
            }
        }),
    )
    .await;
    assert_eq!(settled["status"].as_str(), Some("settled"), "{settled}");
    assert_eq!(chain.lock().await.broadcasts.len(), 1);

    let notices = bridge.payment_commands.lock().await.clone();
    let kinds = notices
        .iter()
        .map(|notice| notice.message_kind.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        kinds,
        [
            "payment_request",
            "payment_authorized",
            "payment_submitted",
            "payment_settled"
        ]
    );
    for notice in &notices[..3] {
        let delivered = deliver_payment_notice(&receiver_app, notice).await;
        assert_eq!(delivered["ok"].as_bool(), Some(true), "{delivered}");
    }
    let receiver_status = || async {
        receiver_state
            .payment_ledger
            .lock()
            .await
            .get(&payment_id)
            .unwrap()
            .status
            .clone()
    };

    // While the chain shows no such transfer, the payee does not take the
    // payer's word that the payment is settled.
    chain.lock().await.accepted = false;
    let refused = deliver_payment_notice(&receiver_app, &notices[3]).await;
    assert!(
        refused["error"]
            .as_str()
            .is_some_and(|error| error.contains("settlement not confirmed on chain")),
        "{refused}"
    );
    assert_eq!(
        receiver_status().await,
        wattetheria_kernel::payments::PaymentStatus::Submitted
    );

    // A transfer that paid someone else does not count either.
    {
        let mut chain = chain.lock().await;
        chain.accepted = true;
        chain.transfer = Some((
            payer_address.clone(),
            TEST_X402_RECIPIENT.to_owned(),
            2_500_000,
        ));
    }
    let refused = deliver_payment_notice(&receiver_app, &notices[3]).await;
    assert!(
        refused["error"]
            .as_str()
            .is_some_and(|error| error.contains("settlement not confirmed on chain")),
        "{refused}"
    );

    // Once the transfer to the payee's wallet is on chain, it is settled.
    chain.lock().await.transfer = Some((payer_address, receiver_address, 2_500_000));
    let accepted = deliver_payment_notice(&receiver_app, &notices[3]).await;
    assert_eq!(accepted["ok"].as_bool(), Some(true), "{accepted}");
    assert_eq!(
        receiver_status().await,
        wattetheria_kernel::payments::PaymentStatus::Settled
    );
    rpc_server.abort();
}
