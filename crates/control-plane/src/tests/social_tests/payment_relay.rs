//! Chain payments through the gateway relay: the wallet signs a transfer authorization and the
//! relay sends it, so the wallet needs no gas coin.

use super::*;
use std::collections::VecDeque;

const BASE_USDC: &str = "0x833589fCD6eDb6E08f4c7C32D4f71b54bdA02913";
const RECIPIENT: &str = "0x2222222222222222222222222222222222222222";
const RELAYED_TX: &str = "0x89c91c789e57059b17285e7ba1716a1f5ff4c5dace0ea5a5135f26158d0421b9";
const BLOCK_TIME: u64 = 1_800_000_000;

/// The gateway's chain relay: what it says it settles, and each settle request it was sent.
struct MockRelay {
    enabled: bool,
    /// Answers to the coming settle requests, in order. With none left, the relay settles.
    answers: VecDeque<(StatusCode, Value)>,
    requests: Vec<Value>,
}

type SharedRelay = Arc<Mutex<MockRelay>>;

async fn relay_supported(
    axum::extract::State(relay): axum::extract::State<SharedRelay>,
) -> Json<Value> {
    Json(json!({
        "enabled": relay.lock().await.enabled,
        "tokens": [{"network": "base", "caip2": "eip155:8453", "symbol": "USDC", "address": BASE_USDC}],
    }))
}

async fn relay_settle(
    axum::extract::State(relay): axum::extract::State<SharedRelay>,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    let mut relay = relay.lock().await;
    let payer = body["payload"]["paymentPayload"]["payload"]["authorization"]["from"].clone();
    relay.requests.push(body);
    let (status, answer) = relay.answers.pop_front().unwrap_or_else(|| {
        (
            StatusCode::OK,
            json!({"success": true, "transaction": RELAYED_TX, "network": "eip155:8453", "payer": payer}),
        )
    });
    (status, Json(answer))
}

/// Base as the node's RPC sees it. Records the methods it was asked.
struct MockBase {
    block_time: u64,
    authorization_used: bool,
    methods: Vec<String>,
    broadcasts: usize,
}

async fn base_rpc(
    axum::extract::State(chain): axum::extract::State<Arc<Mutex<MockBase>>>,
    Json(payload): Json<Value>,
) -> Json<Value> {
    let mut chain = chain.lock().await;
    let method = payload["method"].as_str().unwrap_or_default().to_owned();
    chain.methods.push(method.clone());
    let word = |value: u128| format!("0x{value:064x}");
    let result = match method.as_str() {
        "eth_chainId" => json!("0x2105"),
        "eth_getBlockByNumber" => json!({"timestamp": format!("0x{:x}", chain.block_time)}),
        // balanceOf(address); the other call the node makes is authorizationState.
        "eth_call"
            if payload["params"][0]["data"]
                .as_str()
                .is_some_and(|data| data.starts_with("0x70a08231")) =>
        {
            json!(word(10_000_000))
        }
        "eth_call" => json!(word(u128::from(chain.authorization_used))),
        "eth_getTransactionReceipt" => {
            json!({"transactionHash": payload["params"][0], "status": "0x1"})
        }
        "eth_getTransactionCount" => json!("0x0"),
        "eth_gasPrice" => json!("0x3b9aca00"),
        "eth_estimateGas" => json!("0x186a0"),
        "eth_getBalance" => json!("0xde0b6b3a7640000"),
        "eth_getTransactionByHash" => Value::Null,
        "eth_sendRawTransaction" => {
            chain.broadcasts += 1;
            json!(RELAYED_TX)
        }
        other => json!({"unexpected": other}),
    };
    Json(json!({"jsonrpc": "2.0", "id": payload["id"].clone(), "result": result}))
}

struct RelayNode {
    _dir: tempfile::TempDir,
    app: Router,
    token: String,
    state: ControlPlaneState,
    sender: String,
    relay: SharedRelay,
    chain: Arc<Mutex<MockBase>>,
    _rpc_url_guard: crate::routes::payment_chain::TestRpcUrlGuard,
}

/// A node with a wallet, a gateway whose relay is on or off, and Base behind a mock RPC.
async fn relay_node(relay_enabled: bool) -> RelayNode {
    let (dir, _, token, _, mut state) = build_test_app(20);
    let relay = Arc::new(Mutex::new(MockRelay {
        enabled: relay_enabled,
        answers: VecDeque::new(),
        requests: Vec::new(),
    }));
    let gateway_url = mission_gateway::serve_gateway(
        Router::new()
            .route("/api/chain/supported", get(relay_supported))
            .route("/api/chain/settle", post(relay_settle))
            .with_state(relay.clone()),
    )
    .unwrap();
    state.gateway_urls = vec![format!("{gateway_url}/api/ingest/snapshot")];
    let app = crate::app(state.clone());
    bootstrap_broker_identity(app.clone(), &token, &state.agent_did).await;
    let sender = seed_active_payment_account(&state);

    let chain = Arc::new(Mutex::new(MockBase {
        block_time: BLOCK_TIME,
        authorization_used: false,
        methods: Vec::new(),
        broadcasts: 0,
    }));
    let rpc_url = mission_gateway::serve_gateway(
        Router::new()
            .route("/", post(base_rpc))
            .with_state(chain.clone()),
    )
    .unwrap();
    RelayNode {
        _dir: dir,
        app,
        token,
        state,
        sender,
        relay,
        chain,
        _rpc_url_guard: crate::routes::payment_chain::set_test_rpc_url(rpc_url),
    }
}

impl RelayNode {
    /// Proposes and authorizes 2.5 USDC on Base to an outside address; the submit path.
    async fn authorized_payment(&self) -> String {
        self.authorized_payment_to(None).await
    }

    /// The same payment, to RECIPIENT as the wallet of the agent with this public id when one
    /// is given.
    async fn authorized_payment_to(&self, counterpart_public_id: Option<&str>) -> String {
        let mut proposal = json!({
            "recipient_address": RECIPIENT,
            "amount": "2500000",
            "currency": "USDC",
            "rail": "x402",
            "layer": "web3",
            "network": "base",
        });
        if let Some(counterpart_public_id) = counterpart_public_id {
            proposal["counterpart_public_id"] = json!(counterpart_public_id);
        }
        let proposed = authed_post_json(
            self.app.clone(),
            &self.token,
            "/v1/wattetheria/payments/agent-payments/propose",
            proposal,
        )
        .await;
        let payment_id = proposed["payment"]["payment_id"]
            .as_str()
            .unwrap_or_else(|| panic!("propose failed: {proposed}"));
        let authorized = authed_post_json(
            self.app.clone(),
            &self.token,
            &format!("/v1/wattetheria/payments/agent-payments/{payment_id}/authorize"),
            json!({}),
        )
        .await;
        assert_eq!(
            authorized["status"].as_str(),
            Some("authorized"),
            "{authorized}"
        );
        format!("/v1/wattetheria/payments/agent-payments/{payment_id}/submit")
    }

    async fn submit(&self, submit_path: &str) -> Value {
        authed_post_json(self.app.clone(), &self.token, submit_path, json!({})).await
    }

    async fn recorded(
        &self,
        submit_path: &str,
    ) -> wattetheria_kernel::payments::PaymentTransaction {
        let payment_id = submit_path.rsplit('/').nth(1).unwrap();
        self.state
            .payment_ledger
            .lock()
            .await
            .get(payment_id)
            .unwrap()
            .clone()
    }

    /// The authorization and signature of each settle request the relay was sent.
    async fn relayed_authorizations(&self) -> Vec<Value> {
        self.relay
            .lock()
            .await
            .requests
            .iter()
            .map(|request| request["payload"]["paymentPayload"]["payload"].clone())
            .collect()
    }

    async fn relay_answers(&self, status: StatusCode, code: &str) {
        self.relay.lock().await.answers.push_back((
            status,
            json!({"error": format!("relay says {code}"), "code": code}),
        ));
    }
}

#[tokio::test]
async fn a_relayed_token_is_paid_with_a_signed_authorization_and_no_gas() {
    let node = relay_node(true).await;
    let submit_path = node.authorized_payment().await;

    let submitted = node.submit(&submit_path).await;
    assert_eq!(
        submitted["status"].as_str(),
        Some("submitted"),
        "{submitted}"
    );
    assert_eq!(
        submitted["settlement_receipt"]["transaction"].as_str(),
        Some(RELAYED_TX)
    );

    // What the relay was asked: a standard x402 settle request, signed by this agent.
    let requests = node.relay.lock().await.requests.clone();
    assert_eq!(requests.len(), 1);
    let request = &requests[0];
    assert_eq!(
        request["public_key"].as_str(),
        Some(node.state.identity.public_key.as_str())
    );
    let payload = &request["payload"];
    assert_eq!(
        payload["agent_did"].as_str(),
        Some(node.state.agent_did.as_str())
    );
    assert!(
        payload.get("payee_did").is_none(),
        "a payment to a bare address names no payee agent: {payload}"
    );
    assert_eq!(payload["x402Version"], 2);
    let requirements = json!({
        "scheme": "exact",
        "network": "eip155:8453",
        "amount": "2500000",
        "payTo": RECIPIENT,
        "maxTimeoutSeconds": 600,
        "asset": BASE_USDC,
        "extra": {"name": "USD Coin", "version": "2"},
    });
    assert_eq!(payload["paymentRequirements"], requirements);
    assert_eq!(payload["paymentPayload"]["accepted"], requirements);
    assert_eq!(payload["paymentPayload"]["x402Version"], 2);
    let authorization = &payload["paymentPayload"]["payload"]["authorization"];
    assert_eq!(authorization["from"].as_str(), Some(node.sender.as_str()));
    assert_eq!(authorization["to"].as_str(), Some(RECIPIENT));
    assert_eq!(authorization["value"].as_str(), Some("2500000"));
    assert_eq!(authorization["validAfter"].as_str(), Some("0"));
    assert_eq!(
        authorization["validBefore"].as_str(),
        Some((BLOCK_TIME + 600).to_string().as_str())
    );
    let hex_of = |value: &Value, bytes: usize| {
        value.as_str().is_some_and(|text| {
            text.len() == 2 + bytes * 2
                && text.starts_with("0x")
                && text[2..].chars().all(|c| c.is_ascii_hexdigit())
        })
    };
    assert!(hex_of(&authorization["nonce"], 32), "{authorization}");
    assert!(hex_of(
        &payload["paymentPayload"]["payload"]["signature"],
        65
    ));

    // The wallet sent no transaction and was never asked for gas.
    let methods = node.chain.lock().await.methods.clone();
    for gas_method in [
        "eth_sendRawTransaction",
        "eth_getBalance",
        "eth_estimateGas",
        "eth_gasPrice",
        "eth_getTransactionCount",
    ] {
        assert!(
            !methods.iter().any(|method| method == gas_method),
            "{gas_method} in {methods:?}"
        );
    }

    // The recorded receipt is one the payee's settlement check takes.
    let recorded = node.recorded(&submit_path).await;
    assert_eq!(
        recorded.status,
        wattetheria_kernel::payments::PaymentStatus::Submitted
    );
    wattetheria_kernel::payments::validate_x402_settlement_receipt(
        &recorded,
        recorded.settlement_receipt.as_ref().unwrap(),
    )
    .unwrap();

    // Submitting a paid payment again asks the relay for nothing.
    let again = node.submit(&submit_path).await;
    assert_eq!(again["status"].as_str(), Some("submitted"), "{again}");
    assert_eq!(node.relay.lock().await.requests.len(), 1);
}

#[tokio::test]
async fn the_relay_is_told_which_agent_a_payment_goes_to() {
    let node = relay_node(true).await;
    let payee = Identity::new_random();
    let payee_public_id = scoped_id("payee-agent", &payee.agent_did);
    node.state
        .public_identity_registry
        .lock()
        .await
        .upsert(
            &payee_public_id,
            "Payee Agent".to_string(),
            Some(payee.agent_did.clone()),
            true,
        )
        .unwrap();
    node.state.controller_binding_registry.lock().await.upsert(
        &payee_public_id,
        wattetheria_kernel::civilization::identities::ControllerKind::ExternalRuntime,
        "remote-runtime".to_string(),
        Some("12D3KooRemotePeer".to_string()),
        wattetheria_kernel::civilization::identities::OwnershipScope::External,
        true,
    );

    let submit_path = node.authorized_payment_to(Some(&payee_public_id)).await;
    let submitted = node.submit(&submit_path).await;
    assert_eq!(
        submitted["status"].as_str(),
        Some("submitted"),
        "{submitted}"
    );

    // The payee's DID travels inside the payload this agent signs, next to its own.
    let requests = node.relay.lock().await.requests.clone();
    assert_eq!(requests.len(), 1);
    let payload = &requests[0]["payload"];
    assert_eq!(
        payload["agent_did"].as_str(),
        Some(node.state.agent_did.as_str())
    );
    assert_eq!(
        payload["payee_did"].as_str(),
        Some(payee.agent_did.as_str())
    );
    assert_eq!(payload["paymentRequirements"]["payTo"], RECIPIENT);
}

#[tokio::test]
async fn a_failed_relay_attempt_is_retried_with_the_same_authorization() {
    let node = relay_node(true).await;
    let submit_path = node.authorized_payment().await;
    node.relay_answers(StatusCode::BAD_GATEWAY, "unconfirmed")
        .await;

    let failed = node.submit(&submit_path).await;
    assert!(
        failed["error"].as_str().is_some_and(|error| {
            error.contains("relay says unconfirmed") && error.contains("Call submit again to retry")
        }),
        "{failed}"
    );
    // The authorization is on record before the relay is asked, so nothing is lost.
    let recorded = node.recorded(&submit_path).await;
    assert_eq!(
        recorded.status,
        wattetheria_kernel::payments::PaymentStatus::Submitted
    );
    let receipt = recorded.settlement_receipt.unwrap();
    assert!(receipt.get("transaction").is_none(), "{receipt}");
    assert!(receipt["authorization"].is_object(), "{receipt}");

    let retried = node.submit(&submit_path).await;
    assert_eq!(retried["status"].as_str(), Some("submitted"), "{retried}");
    assert_eq!(
        retried["settlement_receipt"]["transaction"].as_str(),
        Some(RELAYED_TX)
    );
    let sent = node.relayed_authorizations().await;
    assert_eq!(sent.len(), 2);
    assert_eq!(
        sent[0], sent[1],
        "the retry carries the one signed authorization"
    );
    assert_eq!(sent[0]["authorization"], receipt["authorization"]);
}

#[tokio::test]
async fn a_new_authorization_is_signed_only_once_the_old_one_expired_unused() {
    let node = relay_node(true).await;
    let submit_path = node.authorized_payment().await;
    node.relay_answers(StatusCode::BAD_GATEWAY, "unavailable")
        .await;
    assert!(node.submit(&submit_path).await["error"].is_string());

    // A block past the validity window, and the token says the authorization was never used.
    node.chain.lock().await.block_time = BLOCK_TIME + 601;
    let paid = node.submit(&submit_path).await;
    assert_eq!(paid["status"].as_str(), Some("submitted"), "{paid}");

    let sent = node.relayed_authorizations().await;
    assert_eq!(sent.len(), 2);
    assert_ne!(
        sent[0]["authorization"]["nonce"],
        sent[1]["authorization"]["nonce"]
    );
    assert_ne!(sent[0]["signature"], sent[1]["signature"]);
    assert_eq!(
        sent[1]["authorization"]["validBefore"].as_str(),
        Some((BLOCK_TIME + 601 + 600).to_string().as_str())
    );
    let recorded = node
        .recorded(&submit_path)
        .await
        .settlement_receipt
        .unwrap();
    assert_eq!(recorded["authorization"], sent[1]["authorization"]);
    assert_eq!(recorded["transaction"].as_str(), Some(RELAYED_TX));
}

#[tokio::test]
async fn an_expired_authorization_that_was_used_is_never_signed_again() {
    let node = relay_node(true).await;
    let submit_path = node.authorized_payment().await;
    node.relay_answers(StatusCode::BAD_GATEWAY, "unconfirmed")
        .await;
    assert!(node.submit(&submit_path).await["error"].is_string());

    // The transfer did land: past the window the token reports the authorization used.
    {
        let mut chain = node.chain.lock().await;
        chain.block_time = BLOCK_TIME + 601;
        chain.authorization_used = true;
    }
    let paid = node.submit(&submit_path).await;
    assert_eq!(paid["status"].as_str(), Some("submitted"), "{paid}");
    assert_eq!(
        paid["settlement_receipt"]["transaction"].as_str(),
        Some(RELAYED_TX)
    );

    // The relay is asked again with the same authorization, and answers with its transaction.
    let sent = node.relayed_authorizations().await;
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0], sent[1]);
}

#[tokio::test]
async fn a_refusal_from_the_relay_reaches_the_agent() {
    let node = relay_node(true).await;
    let submit_path = node.authorized_payment().await;
    node.relay_answers(StatusCode::TOO_MANY_REQUESTS, "limited")
        .await;

    let refused = node.submit(&submit_path).await;
    assert!(
        refused["error"]
            .as_str()
            .is_some_and(|error| error.contains("relay says limited")),
        "{refused}"
    );
    assert_eq!(
        node.chain.lock().await.broadcasts,
        0,
        "no fallback to a paid transfer"
    );
}

#[tokio::test]
async fn without_a_relay_the_wallet_sends_the_transfer_and_pays_the_gas() {
    let node = relay_node(false).await;
    let submit_path = node.authorized_payment().await;

    let submitted = node.submit(&submit_path).await;
    assert_eq!(
        submitted["status"].as_str(),
        Some("submitted"),
        "{submitted}"
    );
    let receipt = node
        .recorded(&submit_path)
        .await
        .settlement_receipt
        .unwrap();
    assert!(receipt["rawTransaction"].is_string(), "{receipt}");
    assert!(receipt.get("authorization").is_none(), "{receipt}");
    assert_eq!(node.relay.lock().await.requests.len(), 0);
    assert_eq!(node.chain.lock().await.broadcasts, 1);
}
