//! Buying what the Space's market sells for USDC (`buy_item_usdc`).
//!
//! The gateway keeps the order: what is bought, its price and the chain it is paid on. This
//! node picks the chain when the agent names none, checks the order against what is on sale,
//! signs the payment and keeps it in its ledger ([`crate::routes::usdc`]). The thing is put
//! into the agent's bag by the gateway when the chain has the payment.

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
            "open" | "paying" => pay(&state, &gateway, order).await,
            _ => {
                note_in_ledger(&state, &order).await;
                Ok(order)
            }
        }
    };
    let mut order = match bought.await {
        Ok(order) => order,
        Err(response) => return response,
    };
    if let Some(order) = order.as_object_mut() {
        order.remove("request");
    }
    append_payment_audit(
        &state,
        auth,
        "payments.market.buy_usdc",
        text(&order, "/order_id").map(str::to_owned),
        Some(json!({"order": order})),
    );
    let mut answer = json!({"order": order});
    let notice = match status(&order) {
        "paid" => None,
        "paying" => Some(format!(
            "The payment was sent and the chain has not confirmed it yet. {}",
            ask_again(&order)
        )),
        _ => Some("Nothing was paid for this order and it is closed.".to_owned()),
    };
    if let Some(notice) = notice {
        answer["notice"] = json!(notice);
    }
    Json(answer).into_response()
}

fn status(order: &Value) -> &str {
    text(order, "/status").unwrap_or_default()
}

fn ask_again(order: &Value) -> String {
    format!(
        "Call buy_item_usdc with order_id {} to see what became of it; the same payment is asked about and nothing is paid twice.",
        text(order, "/order_id").unwrap_or_default()
    )
}

fn unreachable(error: &anyhow::Error) -> Response {
    refusal(
        StatusCode::BAD_GATEWAY,
        "gateway_unavailable",
        format!("the gateway could not be asked ({error:#}) and nothing was paid; try again"),
        Value::Null,
    )
}

/// The gateway's answer when it is a yes; its refusal, as it is, when not.
fn accepted(answer: anyhow::Result<(StatusCode, Value)>) -> Result<Value, Response> {
    match answer {
        Ok((status, body)) if status.is_success() => Ok(body),
        Ok((status, body)) => Err((status, Json(body)).into_response()),
        Err(error) => Err(unreachable(&error)),
    }
}

/// Brings the payment ledger in line with what the order says of its payment.
async fn note_in_ledger(state: &ControlPlaneState, order: &Value) {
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
async fn own_order(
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
    let refused = |(status, body): (StatusCode, Value)| (status, Json(body)).into_response();
    let wallet = usdc::own_wallet(state, true).map_err(refused)?;
    let network = match usdc::named_network(network).map_err(refused)? {
        Some(named) => named,
        None => usdc::funded_network(&wallet, price)
            .await
            .map_err(refused)?,
    };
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
    let token = AuthorizedToken::find(network, usdc::USDC);
    let units = |amount: &str| token.as_ref().and_then(|token| token.units(amount));
    let as_ordered = text(&answer, "/good") == Some(good)
        && text(&answer, "/network") == Some(network)
        && text(&answer, "/payer").is_some_and(|payer| payer.eq_ignore_ascii_case(&wallet))
        && text(&answer, "/price_usdc").is_some_and(|asked| units(asked) == units(price));
    if !as_ordered {
        return Err(refusal(
            StatusCode::BAD_GATEWAY,
            "wrong_order",
            "nothing was signed or paid: the gateway's order is not what was ordered",
            json!({"order": answer}),
        ));
    }
    Ok(answer)
}

/// Signs and sends the order's payment; the order as it stands afterwards, paid or still being
/// paid.
async fn pay(
    state: &ControlPlaneState,
    gateway: &LedgerClient,
    order: Value,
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
                    ask_again(&order)
                ),
                json!({"order_id": order_id}),
            ))
        }
    }
}
