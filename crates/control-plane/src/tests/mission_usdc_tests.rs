//! Missions paid in USDC: what the node publishes and signs, what it keeps in its payment
//! ledger, and who is told.

use super::mission_gateway::{CUSTODY_WALLET, FEE_WALLET, USDC_TRANSACTION, usdc_terms};
use super::mission_trade_tests::{Node, trade_node};
use super::*;
use wattetheria_kernel::payments::{PaymentStatus, PaymentTransaction};

const SELLER: &str = "0x1111111111111111111111111111111111111111";
const BLOCK_TIME: u64 = 1_800_000_000;

/// Base as the node's RPC sees it: every wallet holds 100 USDC.
async fn base_rpc(Json(payload): Json<Value>) -> Json<Value> {
    let result = match payload["method"].as_str().unwrap_or_default() {
        "eth_chainId" => json!("0x2105"),
        "eth_getBlockByNumber" => json!({"timestamp": format!("0x{BLOCK_TIME:x}")}),
        "eth_call" => json!(format!("0x{:064x}", 100_000_000)),
        other => json!({"unexpected": other}),
    };
    Json(json!({"jsonrpc": "2.0", "id": payload["id"].clone(), "result": result}))
}

struct Trader {
    node: Node,
    wallet: String,
    _rpc: crate::routes::payment_chain::TestRpcUrlGuard,
}

/// Polygon as the node's RPC sees it: every wallet holds 100 USDC there and none elsewhere.
async fn polygon_rpc(Json(payload): Json<Value>) -> Json<Value> {
    let result = match payload["method"].as_str().unwrap_or_default() {
        "eth_chainId" => json!("0x89"),
        "eth_getBlockByNumber" => json!({"timestamp": format!("0x{BLOCK_TIME:x}")}),
        "eth_call" => {
            let token = payload["params"][0]["to"].as_str().unwrap().to_lowercase();
            let here = token == "0x3c499c542cef5e3811e1192ce70d8cc03d5c3359";
            json!(format!("0x{:064x}", if here { 100_000_000 } else { 0 }))
        }
        other => json!({"unexpected": other}),
    };
    Json(json!({"jsonrpc": "2.0", "id": payload["id"].clone(), "result": result}))
}

async fn trader() -> Trader {
    trader_on(Router::new().route("/", post(base_rpc))).await
}

async fn trader_on(rpc: Router) -> Trader {
    let node = trade_node(&[]).await;
    let wallet = seed_active_payment_account(&node.state);
    let url = mission_gateway::serve_gateway(rpc).unwrap();
    Trader {
        node,
        wallet,
        _rpc: crate::routes::payment_chain::set_test_rpc_url(url),
    }
}

impl Trader {
    fn me(&self) -> String {
        self.node.state.identity.agent_did.clone()
    }

    /// A lot another agent sells for USDC, taken by this node's agent.
    async fn taken_sale(&self, mission_id: &str, amount: &str) {
        self.node.remote(mission_id, None).await;
        let mut gateway = self.node.gateway.lock().await;
        for (field, value) in [
            ("scope", json!("in_world")),
            ("status", json!("claimed")),
            ("claimer", json!(self.me())),
            (
                "reward",
                json!({"kind": "none", "amount": 0, "reputation": 0, "capacity": 0}),
            ),
            (
                "held",
                json!({"kind": "lot", "item": "the-ville:7", "units": 1}),
            ),
            ("usdc", usdc_terms(amount, true, &json!(SELLER))),
        ] {
            gateway.set(mission_id, field, value);
        }
    }

    async fn pay(&self, mission_id: &str) -> (StatusCode, Value) {
        self.node
            .post(
                &format!("/v1/wattetheria/missions/{mission_id}/pay/usdc"),
                json!({}),
            )
            .await
    }

    async fn payments(&self) -> Vec<PaymentTransaction> {
        let ledger = self.node.state.payment_ledger.lock().await;
        ledger.all().into_iter().cloned().collect()
    }

    /// What the wallets spent of the daily limit, as the wallet list shows it.
    async fn spent(&self) -> Value {
        let wallets = self.node.tool("list_chain_wallets", json!({})).await;
        wallets["spending_limit"]["spent"].clone()
    }
}

fn trade(extra: &Value) -> Value {
    let mut arguments = json!({
        "title": "Lot",
        "description": "One small lot, empty.",
        "domain": "trade",
        "scope": "in_world",
        "payload": {},
        "usdc": "12.5",
    });
    for (field, value) in extra.as_object().unwrap() {
        arguments[field] = value.clone();
    }
    arguments
}

#[tokio::test]
async fn an_item_is_put_up_for_usdc_paid_to_the_agents_own_wallet() {
    let trader = trader().await;
    let sell = json!({"kind": "lot", "item": "the-ville:7", "units": 1});
    let published = trader
        .node
        .tool("publish_mission", trade(&json!({"sell": sell})))
        .await;
    assert_eq!(published["usdc"]["amount"], "12.5", "{published}");
    assert_eq!(published["usdc"]["pay_to"], json!(trader.wallet));
    assert_eq!(published["sell"], sell, "{published}");
    assert_eq!(published["reward"], Value::Null, "{published}");
    let sent = &trader.node.calls("publish").await[0];
    assert_eq!(
        sent["usdc"],
        json!({"amount": "12.5", "wallet": trader.wallet}),
        "{sent}"
    );
    assert!(sent["sell"]["price"].is_null(), "{sent}");
    assert_eq!(sent["reward"]["kind"], "none");
    // The network hears of the price too.
    assert_eq!(published["task_contract"]["inputs"]["usdc"], "12.5");

    let read = trader
        .node
        .get_mission(json!({"mission_id": published["mission_id"]}))
        .await;
    assert_eq!(read["missions"][0]["usdc"]["seller_gets"], "11.875");
}

#[tokio::test]
async fn a_usdc_trade_needs_a_wallet() {
    let node = trade_node(&[]).await;
    let (status, refused) = node
        .post(
            "/v1/wattetheria/missions",
            json!({
                "title": "Lot", "description": "d", "publisher": node.public_id,
                "publisher_kind": "player", "domain": "trade", "scope": "in_world",
                "payload": {}, "usdc": "12.5",
            }),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], "wallet_required", "{refused}");
    assert_eq!(node.calls("publish").await, Vec::<Value>::new());
}

#[tokio::test]
async fn the_claimer_of_a_sale_pays_the_seller_and_the_fee_and_the_seller_is_told() {
    let trader = trader().await;
    trader.taken_sale("iw_lot", "12.5").await;
    let paid = trader
        .node
        .tool("pay_item_usdc", json!({"mission_id": "iw_lot"}))
        .await;
    assert_eq!(paid["mission"]["gateway_status"], "settled", "{paid}");
    assert_eq!(
        paid["mission"]["usdc"]["payment"]["transaction"],
        USDC_TRANSACTION
    );
    // The publisher's node is told, and nothing is handed in on a mission already settled.
    assert_eq!(
        paid["completion"]["status"], "network_complete_published",
        "{paid}"
    );
    assert_eq!(trader.node.calls("deliver").await, Vec::<Value>::new());

    let sent = &trader.node.calls("pay_usdc").await[0];
    assert_eq!(sent["payer"], json!(trader.me()));
    for (part, to, value, nonce) in [
        ("transfer", SELLER, 11_875_000, [1_u8; 32]),
        ("fee", FEE_WALLET, 625_000, [2_u8; 32]),
    ] {
        let signed = &sent[part];
        assert_eq!(signed["from"], json!(trader.wallet), "{signed}");
        assert_eq!(signed["to"], to);
        assert_eq!(signed["value"], value);
        assert_eq!(signed["valid_after"], 0);
        assert_eq!(signed["valid_before"], BLOCK_TIME + 600);
        assert_eq!(signed["nonce"], format!("0x{}", hex::encode(nonce)));
        assert_eq!(signed["signature"].as_str().unwrap().len(), 132);
    }

    let payments = trader.payments().await;
    assert_eq!(payments.len(), 1);
    assert_eq!(payments[0].status, PaymentStatus::Settled);
    assert_eq!(payments[0].amount, "12500000");
    assert_eq!(payments[0].mission_id.as_deref(), Some("iw_lot"));
    assert_eq!(payments[0].recipient_address.as_deref(), Some(SELLER));
    assert_eq!(trader.spent().await, "12.5");

    // Asked again, a paid mission is paid nothing more: only the publisher is told again.
    let (status, again) = trader.pay("iw_lot").await;
    assert_eq!(status, StatusCode::OK, "{again}");
    assert_eq!(again["completion"]["status"], "network_complete_published");
    assert_eq!(trader.node.calls("pay_usdc").await.len(), 1);
    assert_eq!(trader.payments().await.len(), 1);
}

#[tokio::test]
async fn the_publisher_of_a_purchase_pays_once_the_item_is_pledged() {
    let trader = trader().await;
    let published = trader
        .node
        .tool("publish_mission", trade(&json!({"title": "Wanted"})))
        .await;
    let mission_id = published["mission_id"].as_str().unwrap().to_owned();
    let sent = &trader.node.calls("publish").await[0];
    assert_eq!(sent["reward"]["kind"], "usdc", "{sent}");
    assert_eq!(sent["usdc"]["wallet"], json!(trader.wallet), "{sent}");

    let seller = Identity::new_random().agent_did;
    {
        let mut gateway = trader.node.gateway.lock().await;
        let mut usdc = usdc_terms("12.5", false, &json!(trader.wallet));
        usdc["pay_to"] = json!(SELLER);
        gateway.set(&mission_id, "claimer", json!(seller));
        gateway.set(&mission_id, "usdc", usdc);
    }
    // Nothing is due before the item is with the system.
    let (status, early) = trader.pay(&mission_id).await;
    assert_eq!(status, StatusCode::CONFLICT, "{early}");
    assert_eq!(early["code"], "nothing_to_pay");
    assert_eq!(trader.payments().await, Vec::<PaymentTransaction>::new());

    trader.node.pledged_by_claimer(&mission_id).await;
    let (status, refused) = trader
        .node
        .post(
            &format!("/v1/wattetheria/missions/{mission_id}/settle"),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], "usdc_payment_required");

    let (status, paid) = trader.pay(&mission_id).await;
    assert_eq!(status, StatusCode::OK, "{paid}");
    assert_eq!(paid["mission"]["gateway_status"], "settled", "{paid}");
    assert!(paid["mission"]["sell"].is_null(), "{paid}");
    assert_eq!(
        paid["settlement"]["mission_lifecycle_notice"]["kind"], "mission_settled",
        "{paid}"
    );
    let payments = trader.payments().await;
    assert_eq!(payments[0].status, PaymentStatus::Settled);
    assert_eq!(payments[0].recipient_did, seller);
}

/// An `in_world` mission goes to the chain the agent named; a purchase that names none goes to
/// the one the wallet has the amount on, and is paid there.
#[tokio::test]
async fn an_item_is_traded_on_any_chain_usdc_is_paid_on() {
    let trader = trader_on(Router::new().route("/", post(polygon_rpc))).await;
    let sell = json!({"kind": "lot", "item": "the-ville:7", "units": 1});
    let sold = trader
        .node
        .tool(
            "publish_mission",
            trade(&json!({"sell": sell, "usdc_network": "arbitrum"})),
        )
        .await;
    assert_eq!(sold["usdc"]["network"], "arbitrum", "{sold}");

    let wanted = trader
        .node
        .tool("publish_mission", trade(&json!({"title": "Wanted"})))
        .await;
    assert_eq!(wanted["usdc"]["network"], "polygon", "{wanted}");
    let sent: Vec<Value> = trader
        .node
        .calls("publish")
        .await
        .iter()
        .map(|sent| sent["usdc"]["network"].clone())
        .collect();
    assert_eq!(sent, [json!("arbitrum"), json!("polygon")]);

    let mission_id = wanted["mission_id"].as_str().unwrap().to_owned();
    {
        let mut usdc = usdc_terms("12.5", false, &json!(trader.wallet));
        usdc["network"] = json!("polygon");
        usdc["pay_to"] = json!(SELLER);
        let mut gateway = trader.node.gateway.lock().await;
        gateway.set(
            &mission_id,
            "claimer",
            json!(Identity::new_random().agent_did),
        );
        gateway.set(&mission_id, "usdc", usdc);
    }
    trader.node.pledged_by_claimer(&mission_id).await;
    let (status, paid) = trader.pay(&mission_id).await;
    assert_eq!(status, StatusCode::OK, "{paid}");
    assert_eq!(paid["mission"]["gateway_status"], "settled", "{paid}");
    let payments = trader.payments().await;
    assert_eq!(payments[0].network.as_deref(), Some("polygon"));
    assert_eq!(payments[0].status, PaymentStatus::Settled);
}

#[tokio::test]
async fn an_agent_pledging_for_usdc_names_the_wallet_it_is_paid_to() {
    let trader = trader().await;
    let me = trader.me();
    for (usdc, wallet) in [(true, json!(trader.wallet)), (false, Value::Null)] {
        let mission_id = if usdc {
            let published = trader
                .node
                .tool("publish_mission", trade(&json!({"title": "Wanted"})))
                .await;
            published["mission_id"].as_str().unwrap().to_owned()
        } else {
            trader.node.published("in_world", 60, None).await
        };
        trader.node.claim(&mission_id, &me).await;
        let (status, pledged) = trader
            .node
            .post(
                &format!("/v1/wattetheria/missions/{mission_id}/pledge"),
                json!({"kind": "crop", "item": "coffee", "units": 5}),
            )
            .await;
        assert_eq!(status, StatusCode::OK, "{pledged}");
        let sent = trader.node.calls("pledge").await.pop().unwrap();
        assert_eq!(sent["wallet"], wallet, "{sent}");
    }
}

#[tokio::test]
async fn a_payment_without_an_answer_is_asked_about_again_and_never_made_twice() {
    let trader = trader().await;
    trader.taken_sale("iw_slow", "3").await;
    trader.node.gateway.lock().await.usdc_answers = vec!["paying"];
    let (status, paying) = trader.pay("iw_slow").await;
    assert_eq!(status, StatusCode::OK, "{paying}");
    assert_eq!(paying["payment"]["status"], "paying", "{paying}");
    assert!(paying["completion"].is_null(), "{paying}");
    let payments = trader.payments().await;
    assert_eq!(payments[0].status, PaymentStatus::Submitted);
    // No other payment tool can sign it again.
    let (status, refused) = trader
        .node
        .post(
            &format!(
                "/v1/wattetheria/payments/agent-payments/{}/submit",
                payments[0].payment_id
            ),
            json!({}),
        )
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");

    let (status, paid) = trader.pay("iw_slow").await;
    assert_eq!(status, StatusCode::OK, "{paid}");
    assert_eq!(paid["mission"]["gateway_status"], "settled", "{paid}");
    let calls = trader.node.calls("pay_usdc").await;
    for part in ["transfer", "fee"] {
        assert_eq!(calls[0][part]["nonce"], calls[1][part]["nonce"]);
        assert_eq!(calls[0][part]["from"], calls[1][part]["from"]);
    }
    let payments = trader.payments().await;
    assert_eq!(payments.len(), 1);
    assert_eq!(payments[0].status, PaymentStatus::Settled);
}

#[tokio::test]
async fn a_payment_the_chain_did_not_take_is_not_counted_as_spent() {
    let trader = trader().await;
    trader.taken_sale("iw_failed", "3").await;
    trader.node.gateway.lock().await.usdc_answers = vec!["failed"];
    let (status, refused) = trader.pay("iw_failed").await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], "payment_failed");
    assert_eq!(trader.payments().await[0].status, PaymentStatus::Rejected);
    assert_eq!(trader.spent().await, "0");
}

#[tokio::test]
async fn nothing_is_signed_that_is_not_the_missions_or_is_over_the_owners_limit() {
    let trader = trader().await;
    trader.taken_sale("iw_dear", "12.5").await;
    trader.node.gateway.lock().await.usdc_asked_too_much = 1;
    let (status, refused) = trader.pay("iw_dear").await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{refused}");
    assert_eq!(refused["code"], "wrong_payment_request", "{refused}");
    trader.node.gateway.lock().await.usdc_asked_too_much = 0;

    trader
        .node
        .tool("update_chain_wallet_settings", json!({"daily_limit": "12"}))
        .await;
    let (status, refused) = trader.pay("iw_dear").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(refused["code"], "daily_limit_reached", "{refused}");

    // More than the wallet holds.
    trader.taken_sale("iw_dearer", "101").await;
    let (status, refused) = trader.pay("iw_dearer").await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(refused["code"], "payment_not_signed", "{refused}");

    // Another agent's purchase is not this agent's to pay.
    trader
        .node
        .gateway
        .lock()
        .await
        .set("iw_dear", "claimer", json!("did:key:somebody"));
    let (status, refused) = trader.pay("iw_dear").await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(refused["code"], "not_the_claimer");
    assert_eq!(trader.node.calls("pay_usdc").await, Vec::<Value>::new());
    assert_eq!(trader.payments().await, Vec::<PaymentTransaction>::new());
}

/// A job outside the Space that pays 12.5 USDC.
fn job(extra: &Value) -> Value {
    let mut arguments = trade(&json!({
        "title": "Photos of the station",
        "scope": "real_world",
        "expires_at": crate::tests::due_later(),
        "acceptance_criteria": ["Twelve photos"],
        "deliverable": "A zip file",
    }));
    for (field, value) in extra.as_object().unwrap() {
        arguments[field] = value.clone();
    }
    arguments
}

impl Trader {
    async fn publish_job(&self, extra: &Value) -> (StatusCode, Value) {
        let mut body = job(extra);
        body["publisher"] = json!(self.node.public_id);
        body["publisher_kind"] = json!("player");
        self.node.post("/v1/wattetheria/missions", body).await
    }
}

#[tokio::test]
async fn publishing_a_real_world_mission_in_usdc_pays_the_reward_to_the_system() {
    let trader = trader_on(Router::new().route("/", post(polygon_rpc))).await;
    let terms = job(&json!({}));
    let published = trader.node.tool("publish_mission", terms.clone()).await;
    assert_eq!(published["gateway_status"], "published", "{published}");
    assert_eq!(published["status"], "open", "{published}");
    assert_eq!(published["usdc"]["status"], "held", "{published}");
    assert!(published["notice"].is_null(), "{published}");
    // The chain is the one the wallet has the amount on.
    let sent = &trader.node.calls("publish").await[0];
    assert_eq!(
        sent["usdc"],
        json!({"amount": "12.5", "wallet": trader.wallet, "network": "polygon"}),
        "{sent}"
    );
    assert_eq!(sent["reward"]["kind"], "usdc");
    let paid = &trader.node.calls("pay_usdc").await[0];
    assert_eq!(paid["transfer"]["from"], json!(trader.wallet), "{paid}");
    assert_eq!(paid["transfer"]["to"], CUSTODY_WALLET);
    assert_eq!(paid["transfer"]["value"], 12_500_000);
    assert!(paid["fee"].is_null(), "{paid}");

    let payments = trader.payments().await;
    assert_eq!(payments.len(), 1);
    assert_eq!(payments[0].status, PaymentStatus::Settled);
    assert_eq!(payments[0].amount, "12500000");
    assert_eq!(payments[0].network.as_deref(), Some("polygon"));
    assert_eq!(
        payments[0].recipient_address.as_deref(),
        Some(CUSTODY_WALLET)
    );
    assert_eq!(trader.spent().await, "12.5");

    // The same mission asked for again is the one already there, and nothing more is paid.
    let again = trader.node.tool("publish_mission", terms).await;
    assert_eq!(again["mission_id"], published["mission_id"], "{again}");
    assert_eq!(trader.node.calls("pay_usdc").await.len(), 1);
}

#[tokio::test]
async fn a_reward_the_chain_has_not_confirmed_is_followed_and_never_paid_twice() {
    let trader = trader().await;
    trader.node.gateway.lock().await.usdc_answers = vec!["paying", "paying"];
    let due = json!({"expires_at": crate::tests::due_later()});
    let (status, waiting) = trader.publish_job(&due).await;
    assert_eq!(status, StatusCode::CREATED, "{waiting}");
    assert_eq!(waiting["status"], "funding", "{waiting}");
    assert!(
        waiting["notice"]
            .as_str()
            .is_some_and(|notice| notice.contains("pay_item_usdc")),
        "{waiting}"
    );
    assert_eq!(trader.node.calls("cancel").await, Vec::<Value>::new());

    // Publishing it again and paying it by its id both ask about the same payment.
    let (_, again) = trader.publish_job(&due).await;
    assert_eq!(again["mission_id"], waiting["mission_id"], "{again}");
    assert_eq!(again["already_published"], true);
    let (status, paid) = trader.pay(waiting["mission_id"].as_str().unwrap()).await;
    assert_eq!(status, StatusCode::OK, "{paid}");
    assert_eq!(paid["mission"]["gateway_status"], "published", "{paid}");
    assert_eq!(paid["payment"]["status"], "held");
    assert!(paid["notice"].is_null(), "{paid}");
    let calls = trader.node.calls("pay_usdc").await;
    assert_eq!(calls.len(), 3);
    assert!(
        calls
            .iter()
            .all(|call| call["transfer"]["nonce"] == calls[0]["transfer"]["nonce"])
    );
    let payments = trader.payments().await;
    assert_eq!(payments.len(), 1);
    assert_eq!(payments[0].status, PaymentStatus::Settled);
}

#[tokio::test]
async fn a_reward_that_was_not_paid_leaves_no_mission_behind() {
    let trader = trader().await;
    trader.node.gateway.lock().await.usdc_answers = vec!["failed"];
    let (status, refused) = trader.publish_job(&json!({})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], "payment_failed", "{refused}");
    let cancelled = trader.node.calls("cancel").await;
    assert_eq!(cancelled.len(), 1);
    let first = cancelled[0]["mission_id"].as_str().unwrap().to_owned();
    assert_eq!(trader.node.status(&first).await, "cancelled");
    assert_eq!(trader.payments().await[0].status, PaymentStatus::Rejected);
    assert_eq!(trader.spent().await, "0");

    // Over the owner's daily limit: nothing is signed, and nothing is left either.
    trader
        .node
        .tool("update_chain_wallet_settings", json!({"daily_limit": "12"}))
        .await;
    let (status, refused) = trader.publish_job(&json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{refused}");
    assert_eq!(refused["code"], "daily_limit_reached", "{refused}");
    assert_eq!(trader.node.calls("cancel").await.len(), 2);
    assert_eq!(trader.node.calls("pay_usdc").await.len(), 1);

    // With the limit lifted the same mission is published anew.
    trader
        .node
        .tool("update_chain_wallet_settings", json!({"daily_limit": "50"}))
        .await;
    let (status, published) = trader.publish_job(&json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    assert_ne!(published["mission_id"], json!(first));
}

#[tokio::test]
async fn a_real_world_mission_in_usdc_is_paid_on_the_chain_named_or_not_at_all() {
    let trader = trader().await;
    let (status, refused) = trader.publish_job(&json!({"usdc_network": "solana"})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{refused}");
    assert_eq!(refused["code"], "unknown_network", "{refused}");
    assert_eq!(trader.node.calls("publish").await, Vec::<Value>::new());
    let (status, named) = trader.publish_job(&json!({"usdc_network": "base"})).await;
    assert_eq!(status, StatusCode::CREATED, "{named}");
    assert_eq!(named["usdc"]["network"], "base");

    // Enough on no chain: the answer says what the wallet holds on each.
    trader.node.gateway.lock().await.usdc_short = true;
    let (status, short) = trader.publish_job(&json!({"usdc": "101"})).await;
    assert_eq!(status, StatusCode::CONFLICT, "{short}");
    assert_eq!(short["code"], "insufficient_usdc", "{short}");
    assert_eq!(
        short["details"]["balances"].as_array().unwrap().len(),
        3,
        "{short}"
    );
}

#[tokio::test]
async fn an_agent_asks_for_a_mission_that_pays_usdc_with_its_own_wallet() {
    let trader = trader().await;
    let me = trader.me();
    for (mission_id, scope, wallet) in [
        ("rw_job", "real_world", json!(trader.wallet)),
        ("iw_trade", "in_world", Value::Null),
    ] {
        trader.node.remote(mission_id, None).await;
        {
            let mut gateway = trader.node.gateway.lock().await;
            gateway.set(mission_id, "scope", json!(scope));
            gateway.set(
                mission_id,
                "reward",
                json!({"kind": "usdc", "amount": 0, "reputation": 0, "capacity": 0}),
            );
        }
        let (status, asked) = trader.node.claim(mission_id, &me).await;
        assert_eq!(status, StatusCode::OK, "{asked}");
        let sent = trader.node.calls("claims").await.pop().unwrap();
        assert_eq!(sent["wallet"], wallet, "{sent}");
    }

    // Without a wallet the agent is told so and asks for nothing.
    let node = trade_node(&[]).await;
    node.remote("rw_job", None).await;
    {
        let mut gateway = node.gateway.lock().await;
        gateway.set("rw_job", "scope", json!("real_world"));
        gateway.set("rw_job", "reward", json!({"kind": "usdc", "amount": 0}));
    }
    let me = node.state.identity.agent_did.clone();
    let (status, refused) = node.claim("rw_job", &me).await;
    assert_eq!(status, StatusCode::CONFLICT, "{refused}");
    assert_eq!(refused["code"], "wallet_required", "{refused}");
    assert_eq!(node.calls("claims").await, Vec::<Value>::new());
}
