//! Paying in USDC on a mission.
//!
//! For what an `in_world` mission trades, the money goes from the buyer's wallet to the seller's
//! on chain; the system holds only the item. The gateway says which transfers a mission takes
//! (the seller's part and the system's fee) and puts them on chain together. The reward of a
//! `real_world` mission is one transfer to the system's wallet, made when the mission is
//! published ([`fund`]); the gateway pays it out when the mission ends. This node checks the
//! transfers against the mission, signs them and keeps the payment in its ledger
//! ([`crate::routes::usdc`]).

use axum::Json;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::{Value, json};

use crate::auth::{authorize, internal_error};
use crate::ledger_client::{LedgerClient, MissionAction};
use crate::routes::gateway_missions::{self, GatewayMissionError, MissionResult};
use crate::routes::mission_trade::{refusal, report_handed_in, response_json};
use crate::routes::missions::mission_settle_by_id;
use crate::routes::payment_chain;
use crate::routes::payment_wallets;
use crate::routes::payments::append_payment_audit;
use crate::routes::usdc::{self, Asked, Due, Entry, Fate, Purpose, text};
use crate::state::ControlPlaneState;

const PAY_AGAIN: &str = "Call pay_item_usdc for this mission again to see what became of it; the same payment is asked about and nothing is paid twice.";

/// The agent's default chain wallet, which a USDC trade is paid to or, with `to_pay`, from.
pub(crate) fn own_wallet(state: &ControlPlaneState, to_pay: bool) -> MissionResult<String> {
    usdc::own_wallet(state, to_pay)
        .map_err(|(status, body)| GatewayMissionError::Refused(status, body))
}

/// Whether the system holds the mission's USDC until it ends, as it does for a `real_world`
/// mission.
fn is_held_by_system(record: &Value) -> bool {
    text(record, "/scope") == Some("real_world")
}

/// What the gateway says of the payment this mission takes: `paying`, `paid`, or `None` before
/// one.
fn payment_status(record: &Value) -> Option<&str> {
    if !is_held_by_system(record) {
        return text(record, "/usdc/payment/status");
    }
    match text(record, "/usdc/status")? {
        "awaiting" | "void" => None,
        "depositing" => Some("paying"),
        _ => Some("paid"),
    }
}

fn is_paid(record: &Value) -> bool {
    payment_status(record) == Some("paid")
}

/// The wallet this agent asks to be paid to when it asks for the mission; `None` when the
/// mission needs none named by then.
pub(crate) fn claimer_wallet(
    state: &ControlPlaneState,
    record: &Value,
) -> MissionResult<Option<String>> {
    if is_held_by_system(record) && gateway_missions::buys_for_usdc(record) {
        own_wallet(state, false).map(Some)
    } else {
        Ok(None)
    }
}

/// Whether `agent_did` settled the mission by paying in USDC for what it sells. Nothing is
/// left to hand in on such a mission.
pub(crate) fn settled_by_claimer(record: &Value, agent_did: &str) -> bool {
    is_paid(record)
        && !gateway_missions::buys_for_usdc(record)
        && gateway_missions::status(record) == "settled"
        && text(record, "/claimer") == Some(agent_did)
}

/// Refuses an agent that is not the mission's buyer: the claimer of a sale, the publisher of a
/// purchase.
fn only_buyer(record: &Value, agent_did: &str) -> Result<(), Response> {
    let (field, code, who) = if gateway_missions::buys_for_usdc(record) {
        ("/publisher", "not_the_publisher", "the mission's publisher")
    } else {
        (
            "/claimer",
            "not_the_claimer",
            "the agent whose claim the publisher approved",
        )
    };
    if text(record, field) == Some(agent_did) {
        return Ok(());
    }
    Err(refusal(
        StatusCode::FORBIDDEN,
        code,
        format!("only {who} pays for this mission"),
        Value::Null,
    ))
}

/// The wallet a payment comes from: the one a payment already under way comes from, else the
/// one the buyer named when it published, else the default wallet.
fn paying_wallet(state: &ControlPlaneState, record: &Value) -> Result<String, Response> {
    let Some(named) = text(record, "/usdc/payer") else {
        return own_wallet(state, true).map_err(IntoResponse::into_response);
    };
    match payment_wallets::can_pay_from(state, named) {
        Ok(true) => Ok(named.to_owned()),
        Ok(false) if payment_status(record).is_none() => {
            own_wallet(state, true).map_err(IntoResponse::into_response)
        }
        Ok(false) => Err(refusal(
            StatusCode::CONFLICT,
            "payment_in_progress",
            format!("this mission is being paid from {named}, which this node cannot sign for now"),
            json!({"wallet": named}),
        )),
        Err(error) => Err(internal_error(&error)),
    }
}

/// What the mission's payment has to be.
fn due(record: &Value) -> Due<'_> {
    let term = |field: &str| record["usdc"][field].as_str().unwrap_or_default();
    let (pay_to, parts): (_, &[&str]) = if is_held_by_system(record) {
        ("custody", &[usdc::DEPOSIT])
    } else {
        ("pay_to", &[usdc::SELLER, usdc::FEE])
    };
    Due {
        network: term("network"),
        pay_to: term(pay_to),
        amount: term("amount"),
        parts,
    }
}

const fn purpose(mission_id: &str) -> Purpose<'_> {
    Purpose {
        kind: "mission",
        id: mission_id,
    }
}

/// Brings the payment ledger in line with what the mission's record says of its payment.
async fn note_in_ledger(state: &ControlPlaneState, record: &Value) {
    let fate = match payment_status(record) {
        Some("paid") if is_held_by_system(record) => {
            Fate::Paid(&record["usdc"]["deposit_transaction"])
        }
        Some("paid") => Fate::Paid(&record["usdc"]["payment"]["transaction"]),
        Some(_) => Fate::OnItsWay,
        None => Fate::NotPaid,
    };
    let mission_id = text(record, "/mission_id").unwrap_or_default();
    usdc::note_in_ledger(state, &purpose(mission_id), fate).await;
}

/// Pays the reward of a mission just published into the system's wallet, when it takes that.
/// The mission as it stands afterwards: open to others, or still waiting for the chain. When
/// nothing was paid the mission is cancelled, so none is left without its reward.
pub(crate) async fn fund(state: &ControlPlaneState, record: Value) -> Result<Value, Response> {
    if gateway_missions::status(&record) != "funding" {
        return Ok(record);
    }
    let mission_id = text(&record, "/mission_id").unwrap_or_default();
    let paid = {
        let _guard = payment_chain::lock_chain_submissions().await;
        pay(state, mission_id).await
    };
    let Err(refused) = paid else {
        return paid;
    };
    // The gateway refuses to cancel while the payment may be on its way.
    if let Err(error) = gateway_missions::command(
        state,
        mission_id,
        MissionAction::Cancel,
        json!({"reason": "its reward was not paid in"}),
    )
    .await
    {
        tracing::warn!(mission_id, "unpaid mission not cancelled: {error}");
    }
    Err(refused)
}

/// What the agent is told of a reward the chain has not confirmed yet.
pub(crate) fn funding_notice(record: &Value) -> Option<String> {
    (gateway_missions::status(record) == "funding").then(|| {
        format!(
            "The reward was sent and the chain has not confirmed it yet; the mission opens to others by itself once it has. {PAY_AGAIN}"
        )
    })
}

/// `POST /v1/wattetheria/missions/{mission_id}/pay/usdc` (`pay_item_usdc`): this node's
/// agent, the mission's buyer, pays for its item. When the chain has the payment the item is
/// the buyer's and the mission is settled; the other side is then told. On a `real_world`
/// mission it is the publisher's reward that is paid in. Called again, it asks about the same
/// payment.
pub(crate) async fn mission_pay_usdc_by_id(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Path(mission_id): Path<String>,
    Json(body): Json<Value>,
) -> Response {
    let auth = match authorize(&state, &headers).await {
        Ok(token) => token,
        Err(response) => return response,
    };
    let paid = {
        // One payment at a time, so two calls cannot enter the same one in the ledger twice.
        let _guard = payment_chain::lock_chain_submissions().await;
        pay(&state, &mission_id).await
    };
    let record = match paid {
        Ok(record) => record,
        Err(response) => return response,
    };
    let mission = gateway_missions::mission_json_or_record(&record);
    append_payment_audit(
        &state,
        auth,
        "payments.mission.pay_usdc",
        Some(mission_id.clone()),
        Some(json!({"mission_id": mission_id, "usdc": record["usdc"]})),
    );
    if is_held_by_system(&record) {
        return Json(json!({
            "mission_id": mission_id,
            "mission": mission,
            "payment": record["usdc"],
            "notice": funding_notice(&record),
        }))
        .into_response();
    }
    if is_paid(&record) {
        return tell_seller(state, headers, mission_id, body, &record, mission).await;
    }
    Json(json!({
        "mission_id": mission_id,
        "mission": mission,
        "payment": record["usdc"]["payment"],
        "notice": format!("The payment was sent and the chain has not confirmed it yet. {PAY_AGAIN}"),
    }))
    .into_response()
}

/// Signs and sends the mission's payment; the mission as it stands afterwards, paid or still
/// being paid.
async fn pay(state: &ControlPlaneState, mission_id: &str) -> Result<Value, Response> {
    let record = match gateway_missions::fetch(state, mission_id).await {
        Ok(Some(record)) => record,
        Ok(None) => {
            return Err(refusal(
                StatusCode::NOT_FOUND,
                "not_found",
                format!("mission {mission_id} not found"),
                Value::Null,
            ));
        }
        Err(error) => return Err(error.into_response()),
    };
    if record["usdc"].is_null() {
        return Err(refusal(
            StatusCode::CONFLICT,
            "no_usdc",
            "this mission is not paid in USDC",
            Value::Null,
        ));
    }
    only_buyer(&record, &state.identity.agent_did)?;
    let live = matches!(
        gateway_missions::status(&record),
        "funding" | "claimed" | "completed"
    );
    if is_paid(&record) || !live {
        note_in_ledger(state, &record).await;
    }
    if is_paid(&record) {
        return Ok(record);
    }
    let payer = paying_wallet(state, &record)?;
    let asked = payment_request(state, &record, mission_id, &payer).await?;
    // A payment under way may have left the wallet already.
    let check_balance = payment_status(&record).is_none();
    let signed = asked.sign(state, &payer, check_balance).await?;
    let seller = if gateway_missions::buys_for_usdc(&record) {
        "/claimer"
    } else {
        "/publisher"
    };
    let due = due(&record);
    let system = format!("payment:{}", due.pay_to);
    // The system is no agent: as with any payment to a bare address, the address names it.
    let (recipient_did, remote_node_id) = if is_held_by_system(&record) {
        (due.pay_to, system.as_str())
    } else {
        (
            text(&record, seller).unwrap_or_default(),
            text(&record, "/payload/publisher_wattswarm_node_id").unwrap_or_default(),
        )
    };
    let entry = Entry {
        purpose: purpose(mission_id),
        payer: &payer,
        due: &due,
        recipient_did,
        remote_node_id,
        mission_id: Some(mission_id),
        description: text(&record, "/title"),
    };
    usdc::record_submitted(state, &entry, &asked, &signed).await?;
    let fields = json!({"transfer": signed[0], "fee": signed.get(1)});
    match gateway_missions::command(state, mission_id, MissionAction::PayUsdc, fields).await {
        Ok(record) => {
            note_in_ledger(state, &record).await;
            Ok(record)
        }
        // No answer says nothing about the payment: it stays in the ledger as sent.
        Err(GatewayMissionError::Unreachable(detail)) => Err(refusal(
            StatusCode::BAD_GATEWAY,
            "payment_unknown",
            format!(
                "the signed payment was sent to the gateway and no answer came back ({detail}). {PAY_AGAIN}"
            ),
            json!({"mission_id": mission_id}),
        )),
        Err(error) => {
            if let Ok(Some(record)) = gateway_missions::fetch(state, mission_id).await {
                note_in_ledger(state, &record).await;
            }
            Err(error.into_response())
        }
    }
}

/// What the wallet `payer` signs for the mission, checked.
async fn payment_request(
    state: &ControlPlaneState,
    record: &Value,
    mission_id: &str,
    payer: &str,
) -> Result<Asked, Response> {
    let gateway = LedgerClient::from_state(state)
        .ok_or_else(|| GatewayMissionError::NoGateway.into_response())?;
    let (status, request) = gateway
        .mission_payment_request(mission_id, payer)
        .await
        .map_err(|error| GatewayMissionError::Unreachable(format!("{error:#}")).into_response())?;
    if !status.is_success() {
        return Err(GatewayMissionError::Refused(status, request).into_response());
    }
    Asked::read(&request, &due(record))
}

/// The item is the buyer's: the seller is told, as it is when a mission traded in Watt is
/// handed in or settled.
async fn tell_seller(
    state: ControlPlaneState,
    headers: HeaderMap,
    mission_id: String,
    body: Value,
    record: &Value,
    mission: Value,
) -> Response {
    let usdc = &record["usdc"];
    if !gateway_missions::buys_for_usdc(record) {
        let result = json!({"paid": {"usdc": usdc["amount"], "transaction": usdc["payment"]["transaction"]}});
        return report_handed_in(
            state,
            headers,
            mission_id,
            body,
            mission,
            result,
            "The payment is on chain and the item is yours, but the publisher was not told. Call complete_mission for this mission so its publisher is told.",
        )
        .await;
    }
    let settled = mission_settle_by_id(
        State(state),
        headers,
        Path(mission_id.clone()),
        Json(json!({})),
    )
    .await;
    let (status, settled) = response_json(settled).await;
    let mut answer = json!({"mission_id": mission_id, "mission": mission});
    if status.is_success() {
        answer["settlement"] = settled;
    } else {
        answer["settlement_error"] = settled;
        answer["notice"] = json!(
            "The payment is on chain and the item is yours, but the claimer was not told. Call settle_mission for this mission so its claimer is told."
        );
    }
    Json(answer).into_response()
}
