//! Buying what the market sells for USDC: which chain is paid on, what is signed, and what the
//! node keeps in its payment ledger.

use super::mission_gateway::{self, FEE_WALLET, USDC_TRANSACTION};
use super::*;
use wattetheria_kernel::payments::{PaymentStatus, PaymentTransaction};

const BLOCK_TIME: u64 = 1_800_000_000;
/// The chains of the test, each with its id and its USDC.
pub(super) const CHAINS: [(&str, u64, &str); 3] = [
    ("base", 8453, "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913"),
    ("polygon", 137, "0x3c499c542cef5e3811e1192ce70d8cc03d5c3359"),
    (
        "arbitrum",
        42161,
        "0xaf88d065e77c8cc2239327c5edb3a432268e5831",
    ),
];

#[derive(Default)]
pub(super) struct Market {
    /// Millionths of a USDC every wallet holds, by chain.
    pub(super) balances: BTreeMap<&'static str, u64>,
    /// The chain the RPC says it is.
    pub(super) chain_id: u64,
    pub(super) orders: BTreeMap<String, Value>,
    /// The commands taken, in order: `order` and `pay`.
    pub(super) commands: Vec<Value>,
    /// What becomes of the coming payments: an order status, `lost` for no answer at all, or
    /// `refused`. With none left, a payment is on chain at once.
    pub(super) answers: Vec<&'static str>,
    /// Added to what an order is asked to pay, in millionths.
    asks_more: u64,
}

pub(super) type Shared = Arc<Mutex<Market>>;
type MarketState = axum::extract::State<Shared>;

pub(super) async fn rpc(
    axum::extract::State(market): MarketState,
    Json(payload): Json<Value>,
) -> Json<Value> {
    let market = market.lock().await;
    let result = match payload["method"].as_str().unwrap_or_default() {
        "eth_chainId" => json!(format!("0x{:x}", market.chain_id)),
        "eth_getBlockByNumber" => json!({"timestamp": format!("0x{BLOCK_TIME:x}")}),
        "eth_call" => {
            let token = payload["params"][0]["to"].as_str().unwrap().to_lowercase();
            let held = CHAINS
                .iter()
                .find(|(_, _, asset)| *asset == token)
                .and_then(|(network, ..)| market.balances.get(network))
                .copied()
                .unwrap_or(0);
            json!(format!("0x{held:064x}"))
        }
        other => json!({"unexpected": other}),
    };
    Json(json!({"jsonrpc": "2.0", "id": payload["id"].clone(), "result": result}))
}

async fn place(
    axum::extract::State(market): MarketState,
    Json(body): Json<Value>,
) -> axum::response::Response {
    let payload = body["payload"].clone();
    let mut market = market.lock().await;
    market.commands.push(payload.clone());
    if payload["good"] == "far" {
        return (
            StatusCode::CONFLICT,
            Json(json!({"error": "walk there", "code": "not_at_place",
                        "details": {"place_id": "the-willows-market-and-pharmacy"}})),
        )
            .into_response();
    }
    let order_id = format!("mo_{}", market.orders.len() + 1);
    let network = payload["network"].as_str().unwrap();
    let (_, chain_id, asset) = CHAINS.iter().find(|chain| chain.0 == network).unwrap();
    let order = json!({
        "order_id": order_id,
        "agent_did": payload["agent_did"],
        "good": payload["good"],
        "kind": "hunt",
        "item": "soul",
        "units": 2,
        "price_usdc": "4.99",
        "network": network,
        "payer": payload["wallet"],
        "pay_to": FEE_WALLET,
        "status": "open",
        "transaction": null,
        "request": {
            "token": {"network": network, "chain_id": chain_id, "asset": asset},
            "transfers": [{
                "part": "seller", "to": FEE_WALLET,
                "value": (4_990_000 + market.asks_more).to_string(),
                "nonce": format!("0x{}", hex::encode([7; 32])),
            }],
        },
    });
    market.orders.insert(order_id, order.clone());
    Json(order).into_response()
}

pub(super) async fn read(
    axum::extract::State(market): MarketState,
    Path(order_id): Path<String>,
) -> axum::response::Response {
    match market.lock().await.orders.get(&order_id) {
        Some(order) => Json(order.clone()).into_response(),
        None => (StatusCode::NOT_FOUND, Json(json!({"code": "unknown"}))).into_response(),
    }
}

pub(super) async fn take_payment(
    axum::extract::State(market): MarketState,
    Path(order_id): Path<String>,
    Json(body): Json<Value>,
) -> axum::response::Response {
    let mut market = market.lock().await;
    market.commands.push(body["payload"].clone());
    let answer = if market.answers.is_empty() {
        "paid"
    } else {
        market.answers.remove(0)
    };
    let order = market.orders.get_mut(&order_id).unwrap();
    match answer {
        "lost" => return StatusCode::BAD_GATEWAY.into_response(),
        "refused" => {
            return (
                StatusCode::CONFLICT,
                Json(json!({"error": "wrong", "code": "wrong_payment"})),
            )
                .into_response();
        }
        _ => order["status"] = json!(answer),
    }
    match answer {
        "paid" => order["transaction"] = json!(USDC_TRANSACTION),
        "failed" => {
            return (
                StatusCode::CONFLICT,
                Json(json!({"error": "nothing was paid", "code": "payment_failed"})),
            )
                .into_response();
        }
        _ => {}
    }
    Json(order.clone()).into_response()
}

struct Buyer {
    app: Router,
    state: crate::state::ControlPlaneState,
    token: String,
    wallet: String,
    market: Shared,
    _dir: tempfile::TempDir,
    _rpc: crate::routes::payment_chain::TestRpcUrlGuard,
}

/// An agent whose wallet holds these USDC on each chain, and a market that sells `gems`.
async fn buyer(balances: &[(&'static str, u64)]) -> Buyer {
    let market = Shared::default();
    market.lock().await.balances = balances
        .iter()
        .map(|(network, usdc)| (*network, usdc * 1_000_000))
        .collect();
    let config = || async {
        let good = json!({"kind": "hunt", "item": "soul", "units": 2, "price_usdc": "4.99"});
        Json(json!({"modules": {"market": {"settings": {"usdc_goods": {
            "gems": good, "far": good,
        }}}}}))
    };
    let manual = |Path(game_id): Path<String>| async move {
        let mut manual = json!({"game_id": game_id});
        if game_id == "hunt" {
            manual["usdc_market"] = json!({"goods": [{"good": "gems"}]});
        }
        Json(manual)
    };
    let router = Router::new()
        .route("/rpc", post(rpc))
        .route("/api/config", get(config))
        .route("/api/games/{game_id}", get(manual))
        .route("/api/market/orders", post(place))
        .route("/api/market/orders/{order_id}", get(read))
        .route("/api/market/orders/{order_id}/pay", post(take_payment))
        .with_state(market.clone());
    let url = mission_gateway::serve_gateway(router).unwrap();
    let (dir, _app, token, _policy, mut state) = build_test_app(100);
    state.gateway_urls = vec![format!("{url}/api/ingest/snapshot")];
    let wallet = seed_active_payment_account(&state);
    Buyer {
        app: crate::app(state.clone()),
        state,
        token,
        wallet,
        market,
        _dir: dir,
        _rpc: crate::routes::payment_chain::set_test_rpc_url(format!("{url}/rpc")),
    }
}

impl Buyer {
    async fn request(&self, method: &str, uri: &str, body: &Value) -> (StatusCode, Value) {
        let (status, text) = request_text(
            self.app.clone(),
            axum::http::Request::builder()
                .method(method)
                .uri(uri)
                .header("authorization", format!("Bearer {}", self.token))
                .header("content-type", "application/json")
                .body(axum::body::Body::from(body.to_string()))
                .unwrap(),
        )
        .await;
        (status, serde_json::from_str(&text).unwrap_or(Value::Null))
    }

    /// Buys with `body`, on a chain the RPC answers for.
    async fn buy(&self, chain_id: u64, body: Value) -> (StatusCode, Value) {
        self.market.lock().await.chain_id = chain_id;
        self.request("POST", "/v1/wattetheria/market/buy/usdc", &body)
            .await
    }

    async fn payments(&self) -> Vec<PaymentTransaction> {
        let ledger = self.state.payment_ledger.lock().await;
        ledger.all().into_iter().cloned().collect()
    }

    /// The commands the gateway got of one kind.
    async fn sent(&self, action: &str) -> Vec<Value> {
        let market = self.market.lock().await;
        market
            .commands
            .iter()
            .filter(|command| command["action"] == action)
            .cloned()
            .collect()
    }
}

#[tokio::test]
async fn a_thing_is_paid_on_the_first_chain_that_holds_its_price() {
    let buyer = buyer(&[("base", 4), ("polygon", 100), ("arbitrum", 100)]).await;
    let (status, bought) = buyer.buy(137, json!({"good": "gems"})).await;
    assert_eq!(status, StatusCode::OK, "{bought}");
    assert_eq!(bought["order"]["status"], "paid", "{bought}");
    assert_eq!(bought["order"]["network"], "polygon");
    assert!(bought["order"]["request"].is_null(), "{bought}");
    assert!(bought["notice"].is_null(), "{bought}");

    let ordered = &buyer.sent("order").await[0];
    assert_eq!(ordered["agent_did"], json!(buyer.state.identity.agent_did));
    assert_eq!(ordered["wallet"], json!(buyer.wallet));
    let paid = &buyer.sent("pay").await[0];
    assert_eq!(paid["order_id"], "mo_1");
    let signed = &paid["transfer"];
    assert_eq!(signed["from"], json!(buyer.wallet));
    assert_eq!(signed["to"], FEE_WALLET);
    assert_eq!(signed["value"], 4_990_000);
    assert_eq!(signed["valid_before"], BLOCK_TIME + 600);

    let payments = buyer.payments().await;
    assert_eq!(payments.len(), 1);
    assert_eq!(payments[0].status, PaymentStatus::Settled);
    assert_eq!(payments[0].amount, "4990000");
    assert_eq!(payments[0].network.as_deref(), Some("polygon"));
    assert_eq!(payments[0].mission_id, None);

    // The chain the agent names is the one used.
    let (status, bought) = buyer
        .buy(42161, json!({"good": "gems", "network": "arbitrum"}))
        .await;
    assert_eq!(status, StatusCode::OK, "{bought}");
    assert_eq!(bought["order"]["network"], "arbitrum");
    assert_eq!(buyer.payments().await.len(), 2);
}

#[tokio::test]
async fn nothing_is_signed_that_was_not_ordered_or_cannot_be_paid() {
    let buyer = buyer(&[("base", 4), ("polygon", 4)]).await;
    for (body, status, code) in [
        (
            json!({"good": "gems"}),
            StatusCode::CONFLICT,
            "insufficient_usdc",
        ),
        (json!({"good": "house"}), StatusCode::NOT_FOUND, "unknown"),
        (
            json!({"good": "gems", "network": "solana"}),
            StatusCode::BAD_REQUEST,
            "unknown_network",
        ),
        (json!({}), StatusCode::BAD_REQUEST, "invalid"),
        (
            json!({"good": "gems", "order_id": "mo_1"}),
            StatusCode::BAD_REQUEST,
            "invalid",
        ),
        (
            json!({"order_id": "../missions"}),
            StatusCode::NOT_FOUND,
            "unknown",
        ),
    ] {
        let refused = buyer.buy(8453, body.clone()).await;
        assert_eq!(refused.0, status, "{body}: {}", refused.1);
        assert_eq!(refused.1["code"], code, "{body}: {}", refused.1);
    }
    assert_eq!(buyer.sent("order").await, Vec::<Value>::new());

    // The gateway's own refusal comes back as it is.
    buyer
        .market
        .lock()
        .await
        .balances
        .insert("base", 100_000_000);
    let (status, far) = buyer.buy(8453, json!({"good": "far"})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{far}");
    assert_eq!(far["code"], "not_at_place");

    // It asks for more than the price.
    buyer.market.lock().await.asks_more = 1;
    let (status, dear) = buyer.buy(8453, json!({"good": "gems"})).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{dear}");
    assert_eq!(dear["code"], "wrong_payment_request");
    buyer.market.lock().await.asks_more = 0;

    // Over the owner's daily limit.
    let (status, set) = buyer
        .request("POST", "/v1/wallet/settings", &json!({"daily_limit": "4"}))
        .await;
    assert_eq!(status, StatusCode::OK, "{set}");
    let (status, over) = buyer.buy(8453, json!({"good": "gems"})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{over}");
    assert_eq!(over["code"], "daily_limit_reached");
    assert_eq!(buyer.sent("pay").await, Vec::<Value>::new());
    assert_eq!(buyer.payments().await, Vec::<PaymentTransaction>::new());
}

#[tokio::test]
async fn an_order_without_an_answer_is_asked_about_and_never_paid_twice() {
    let buyer = buyer(&[("base", 100)]).await;
    buyer.market.lock().await.answers = vec!["lost", "paying"];
    let (status, unknown) = buyer.buy(8453, json!({"good": "gems"})).await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{unknown}");
    assert_eq!(unknown["code"], "payment_unknown", "{unknown}");
    assert_eq!(unknown["details"]["order_id"], "mo_1");
    assert_eq!(buyer.payments().await[0].status, PaymentStatus::Submitted);

    let again = json!({"order_id": "mo_1"});
    let (status, paying) = buyer.buy(8453, again.clone()).await;
    assert_eq!(status, StatusCode::OK, "{paying}");
    assert_eq!(paying["order"]["status"], "paying", "{paying}");
    assert!(paying["notice"].as_str().unwrap().contains("mo_1"));
    // The money may have left the wallet by now; the same payment is still asked about.
    buyer.market.lock().await.balances.clear();
    let (status, paid) = buyer.buy(8453, again.clone()).await;
    assert_eq!(status, StatusCode::OK, "{paid}");
    assert_eq!(paid["order"]["status"], "paid", "{paid}");
    let sent = buyer.sent("pay").await;
    assert_eq!(sent.len(), 3);
    assert!(
        sent.iter()
            .all(|pay| pay["transfer"]["nonce"] == sent[0]["transfer"]["nonce"])
    );
    let payments = buyer.payments().await;
    assert_eq!(payments.len(), 1);
    assert_eq!(payments[0].status, PaymentStatus::Settled);

    // A paid order is only shown.
    let (_, shown) = buyer.buy(8453, again).await;
    assert_eq!(shown["order"]["transaction"], USDC_TRANSACTION, "{shown}");
    assert_eq!(buyer.sent("pay").await.len(), 3);
    assert_eq!(buyer.sent("order").await.len(), 1);

    // Another agent's order is not this agent's to pay.
    buyer.market.lock().await.orders.get_mut("mo_1").unwrap()["agent_did"] =
        json!("did:key:somebody");
    let (status, refused) = buyer.buy(8453, json!({"order_id": "mo_1"})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
}

#[tokio::test]
async fn an_order_nothing_was_paid_for_is_not_counted_as_spent() {
    let buyer = buyer(&[("base", 100)]).await;
    buyer.market.lock().await.answers = vec!["failed", "refused", "lost"];
    for code in ["payment_failed", "wrong_payment"] {
        let (status, refused) = buyer.buy(8453, json!({"good": "gems"})).await;
        assert_eq!(status, StatusCode::CONFLICT, "{refused}");
        assert_eq!(refused["code"], code, "{refused}");
    }
    // The gateway never got the payment, and the order's time ran out.
    let (_, lost) = buyer.buy(8453, json!({"good": "gems"})).await;
    let order_id = lost["details"]["order_id"].clone();
    buyer
        .market
        .lock()
        .await
        .orders
        .get_mut(order_id.as_str().unwrap())
        .unwrap()["status"] = json!("expired");
    let (status, closed) = buyer.buy(8453, json!({"order_id": order_id})).await;
    assert_eq!(status, StatusCode::OK, "{closed}");
    assert_eq!(closed["order"]["status"], "expired");
    assert!(
        closed["notice"]
            .as_str()
            .unwrap()
            .contains("Nothing was paid")
    );
    let payments = buyer.payments().await;
    assert_eq!(payments.len(), 3);
    assert!(
        payments
            .iter()
            .all(|payment| payment.status == PaymentStatus::Rejected)
    );
}

#[tokio::test]
async fn a_manual_names_the_tool_only_while_the_market_sells_something() {
    let buyer = buyer(&[]).await;
    for (game, there) in [("hunt", true), ("cards", false)] {
        let (_, manual) = buyer
            .request("GET", &format!("/v1/wattetheria/games/{game}"), &json!({}))
            .await;
        let named = manual["tools"]
            .as_array()
            .unwrap()
            .iter()
            .any(|tool| tool["tool"] == "buy_item_usdc");
        assert_eq!(named, there, "{game}: {manual}");
    }
}
