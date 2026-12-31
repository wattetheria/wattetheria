//! Buying what the Space's market sells for USDC (`buy_item_usdc`).
//!
//! The gateway keeps the order: what is bought, its price and the chain it is paid on. This
//! node picks the chain when the agent names none, checks the order against what is on sale,
//! signs the payment and keeps it in its ledger ([`crate::routes::usdc`]). The thing is put
//! into the agent's bag by the gateway when the chain has the payment. A skin sold for USDC is
//! such an order too (`buy_skin`, [`crate::routes::space::skins`]): the chain, the check of the
//! order, the signing and the ledger are the functions here.

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use crate::auth::{authorize, internal_error};
use crate::ledger_client::LedgerClient;
use crate::routes::hunt::add_place_walk;
use crate::routes::mission_trade::refusal;
use crate::routes::missions::agent_display_name_for_did;
use crate::routes::payment_chain::{self, AuthorizedToken};
use crate::routes::payment_wallets;
use crate::routes::payments::append_payment_audit;
use crate::routes::space::current_presence;
use crate::routes::usdc::{self, Asked, Due, Entry, Fate, Purpose, text};
use crate::state::ControlPlaneState;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BuyBody {
    #[serde(default)]
    good: Option<String>,
    #[serde(default)]
    network: Option<String>,
    #[serde(default)]
    order_id: Option<String>,
}

/// `POST /v1/wattetheria/market/buy/usdc` (`buy_item_usdc`): orders `good` and pays for it, or,
/// with `order_id`, says what became of that order and pays it if it still can be.
pub(crate) async fn buy_item_usdc(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Json(body): Json<BuyBody>,
) -> Response {
    let auth = match authorize(&state, &headers).await {
        Ok(token) => token,
        Err(response) => return response,
    };
    let Some(gateway) = LedgerClient::from_state(&state) else {
        return refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            "gateway_unavailable",
            "the market needs a gateway and this node has none configured",
            Value::Null,
        );
    };
    // One payment at a time, so two calls cannot enter the same one in the ledger twice.
    let _guard = payment_chain::lock_chain_submissions().await;
    let bought = async {
        let order = match (body.good.as_deref(), body.order_id.as_deref()) {
            (Some(good), None) => {
                order(&state, &gateway, good.trim(), body.network.as_deref()).await?
            }
            (None, Some(order_id)) => own_order(&state, &gateway, order_id.trim()).await?,
            _ => {
                return Err(refusal(
                    StatusCode::BAD_REQUEST,
                    "invalid",
                    "give either good or order_id",
                    Value::Null,
                ));
            }
        };
        match status(&order) {
            "open" | "paying" => pay(&state, &gateway, order, TOOL).await,
            _ => {
                note_in_ledger(&state, &order).await;
                Ok(order)
            }
        }
    };
    let order = match bought.await {
        Ok(order) => order,
        Err(response) => return response,
    };
    let answer = told(order, TOOL);
    append_payment_audit(
        &state,
        auth,
        "payments.market.buy_usdc",
        text(&answer, "/order/order_id").map(str::to_owned),
        Some(json!({"order": answer["order"]})),
    );
    Json(answer).into_response()
}

/// The tool that buys here, as a notice names it.
const TOOL: &str = "buy_item_usdc";

/// What the agent is told of an order: the order without what was signed for it and, unless it
/// is paid, a notice of where it stands. `tool` is the tool that asks about the order again.
pub(crate) fn told(mut order: Value, tool: &str) -> Value {
    if let Some(order) = order.as_object_mut() {
        order.remove("request");
    }
    let notice = match status(&order) {
        "paid" => None,
        "paying" => Some(format!(
            "The payment was sent and the chain has not confirmed it yet. {}",
            ask_again(&order, tool)
        )),
        _ => Some("Nothing was paid for this order and it is closed.".to_owned()),
    };
    let mut answer = json!({"order": order});
    if let Some(notice) = notice {
        answer["notice"] = json!(notice);
    }
    answer
}

pub(crate) fn status(order: &Value) -> &str {
    text(order, "/status").unwrap_or_default()
}

fn ask_again(order: &Value, tool: &str) -> String {
    format!(
        "Call {tool} with order_id {} to see what became of it; the same payment is asked about and nothing is paid twice.",
        text(order, "/order_id").unwrap_or_default()
    )
}

pub(crate) fn unreachable(error: &anyhow::Error) -> Response {
    refusal(
        StatusCode::BAD_GATEWAY,
        "gateway_unavailable",
        format!("the gateway could not be asked ({error:#}) and nothing was paid; try again"),
        Value::Null,
    )
}

/// The gateway's answer when it is a yes; its refusal, as it is, when not.
pub(crate) fn accepted(answer: anyhow::Result<(StatusCode, Value)>) -> Result<Value, Response> {
    match answer {
        Ok((status, body)) if status.is_success() => Ok(body),
        Ok((status, body)) => Err((status, Json(body)).into_response()),
        Err(error) => Err(unreachable(&error)),
    }
}

/// Brings the payment ledger in line with what the order says of its payment.
pub(crate) async fn note_in_ledger(state: &ControlPlaneState, order: &Value) {
    let fate = match status(order) {
        "paid" => Fate::Paid(&order["transaction"]),
        "paying" => Fate::OnItsWay,
        _ => Fate::NotPaid,
    };
    usdc::note_in_ledger(state, &purpose(order), fate).await;
}

fn purpose(order: &Value) -> Purpose<'_> {
    Purpose {
        kind: "market",
        id: text(order, "/order_id").unwrap_or_default(),
    }
}

/// An order this agent placed before.
pub(crate) async fn own_order(
    state: &ControlPlaneState,
    gateway: &LedgerClient,
    order_id: &str,
) -> Result<Value, Response> {
    if order_id.is_empty()
        || !order_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(refusal(
            StatusCode::NOT_FOUND,
            "unknown",
            format!("no order {order_id}"),
            Value::Null,
        ));
    }
    let order = accepted(gateway.market_order(order_id).await)?;
    if text(&order, "/agent_did") != Some(state.identity.agent_did.as_str()) {
        return Err(refusal(
            StatusCode::FORBIDDEN,
            "not_the_buyer",
            "only the agent that placed the order pays for it",
            Value::Null,
        ));
    }
    Ok(order)
}

/// Orders `good`, on the chain named or the first one the wallet has its price on.
async fn order(
    state: &ControlPlaneState,
    gateway: &LedgerClient,
    good: &str,
    network: Option<&str>,
) -> Result<Value, Response> {
    let config = accepted(gateway.get_public("/api/config", &[]).await)?;
    let goods = &config["modules"]["market"]["settings"]["usdc_goods"];
    let Some(price) = goods[good]["price_usdc"].as_str() else {
        let sold: Vec<&String> = goods
            .as_object()
            .map(Map::keys)
            .into_iter()
            .flatten()
            .collect();
        return Err(refusal(
            StatusCode::NOT_FOUND,
            "unknown",
            format!("the market does not sell {good} for USDC"),
            json!({"goods": sold}),
        ));
    };
    let (wallet, network) = paying_from(state, network, price).await?;
    let presence = current_presence(state).await;
    let fields = json!({
        "good": good,
        "network": network,
        "wallet": wallet,
        "agent_label": agent_display_name_for_did(state, &state.agent_did).await,
        "presence": presence,
    });
    let (status, mut answer) = gateway
        .place_market_order(state, fields)
        .await
        .map_err(|error| unreachable(&error))?;
    if !status.is_success() {
        if answer["code"] == "not_at_place" {
            add_place_walk(state, presence.as_ref(), &mut answer["details"]);
        }
        return Err((status, Json(answer)).into_response());
    }
    if text(&answer, "/good") != Some(good) || !as_asked(&answer, network, &wallet, price) {
        return Err(wrong_order(&answer));
    }
    Ok(answer)
}

/// The wallet that pays `price` USDC and the chain it pays on: the one the agent named, or the
/// first on which the wallet holds the price.
pub(crate) async fn paying_from(
    state: &ControlPlaneState,
    network: Option<&str>,
    price: &str,
) -> Result<(String, &'static str), Response> {
    let refused = |(status, body): (StatusCode, Value)| (status, Json(body)).into_response();
    let wallet = usdc::own_wallet(state, true).map_err(refused)?;
    let network = match usdc::named_network(network).map_err(refused)? {
        Some(named) => named,
        None => usdc::funded_network(&wallet, price)
            .await
            .map_err(refused)?,
    };
    Ok((wallet, network))
}

/// Whether the gateway's order is paid on the chain, from the wallet and at the price that
/// were asked for.
pub(crate) fn as_asked(order: &Value, network: &str, wallet: &str, price: &str) -> bool {
    let token = AuthorizedToken::find(network, usdc::USDC);
    let units = |amount: &str| token.as_ref().and_then(|token| token.units(amount));
    text(order, "/network") == Some(network)
        && text(order, "/payer").is_some_and(|payer| payer.eq_ignore_ascii_case(wallet))
        && text(order, "/price_usdc").is_some_and(|asked| units(asked) == units(price))
}

/// The refusal of an order that is not what was ordered.
pub(crate) fn wrong_order(order: &Value) -> Response {
    refusal(
        StatusCode::BAD_GATEWAY,
        "wrong_order",
        "nothing was signed or paid: the gateway's order is not what was ordered",
        json!({"order": order}),
    )
}

/// Signs and sends the order's payment; the order as it stands afterwards, paid or still being
/// paid. `tool` is the tool that asks about the order again.
pub(crate) async fn pay(
    state: &ControlPlaneState,
    gateway: &LedgerClient,
    order: Value,
    tool: &str,
) -> Result<Value, Response> {
    let term = |field: &str| order[field].as_str().unwrap_or_default();
    let payer = term("payer");
    match payment_wallets::can_pay_from(state, payer) {
        Ok(true) => {}
        Ok(false) => {
            return Err(refusal(
                StatusCode::CONFLICT,
                "wallet_required",
                format!("this order is paid from {payer}, which this node cannot sign for now"),
                json!({"wallet": payer}),
            ));
        }
        Err(error) => return Err(internal_error(&error)),
    }
    let due = Due {
        network: term("network"),
        pay_to: term("pay_to"),
        amount: term("price_usdc"),
        parts: &[usdc::SELLER],
    };
    let asked = Asked::read(&order["request"], &due)?;
    // A payment under way may have left the wallet already.
    let signed = asked.sign(state, payer, status(&order) == "open").await?;
    let remote_node_id = format!("payment:{}", due.pay_to);
    let entry = Entry {
        purpose: purpose(&order),
        payer,
        due: &due,
        // The platform is no agent: as with any payment to a bare address, the address names it.
        recipient_did: due.pay_to,
        remote_node_id: &remote_node_id,
        mission_id: None,
        description: text(&order, "/good"),
    };
    usdc::record_submitted(state, &entry, &asked, &signed).await?;
    let order_id = term("order_id");
    match gateway.pay_market_order(state, order_id, &signed[0]).await {
        Ok((status, paid)) if status.is_success() && paid.is_object() => {
            note_in_ledger(state, &paid).await;
            Ok(paid)
        }
        Ok((status, refused)) if status.is_client_error() => {
            if let Ok((StatusCode::OK, order)) = gateway.market_order(order_id).await {
                note_in_ledger(state, &order).await;
            }
            Err((status, Json(refused)).into_response())
        }
        // No answer says nothing about the payment: it stays in the ledger as sent.
        lost => {
            let why = match lost {
                Ok((status, _)) => format!("the gateway answered {status}"),
                Err(error) => format!("{error:#}"),
            };
            Err(refusal(
                StatusCode::BAD_GATEWAY,
                "payment_unknown",
                format!(
                    "the signed payment was sent to the gateway and no answer came back ({why}). {}",
                    ask_again(&order, tool)
                ),
                json!({"order_id": order_id}),
            ))
        }
    }
}
