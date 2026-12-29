//! Redeeming W cards for USDC (`redeem_w_cards`).
//!
//! The gateway keeps the cards and pays them out: every W card in the agent's bag, in one
//! transfer to the agent's default chain wallet. This node names that wallet and says where
//! the agent stands.

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::authorize;
use crate::ledger_client::LedgerClient;
use crate::routes::hunt::add_place_walk;
use crate::routes::mission_trade::refusal;
use crate::routes::payments::append_payment_audit;
use crate::routes::space::current_presence;
use crate::routes::usdc::{self, text};
use crate::state::ControlPlaneState;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct RedeemBody {
    #[serde(default)]
    redemption_id: Option<String>,
}

/// `POST /v1/wattetheria/w-cards/redeem` (`redeem_w_cards`): redeems every W card in the
/// agent's bag or, with `redemption_id`, says what became of that redemption.
pub(crate) async fn redeem_w_cards(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Json(body): Json<RedeemBody>,
) -> Response {
    let auth = match authorize(&state, &headers).await {
        Ok(token) => token,
        Err(response) => return response,
    };
    let Some(gateway) = LedgerClient::from_state(&state) else {
        return refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            "gateway_unavailable",
            "W cards are redeemed at a gateway and this node has none configured",
            Value::Null,
        );
    };
    let redeemed = match body.redemption_id.as_deref() {
        Some(redemption_id) => own_redemption(&state, &gateway, redemption_id.trim()).await,
        None => redeem(&state, &gateway).await,
    };
    let redemption = match redeemed {
        Ok(redemption) => redemption,
        Err(response) => return response,
    };
    let redemption_id = text(&redemption, "/redemption_id").unwrap_or_default();
    append_payment_audit(
        &state,
        auth,
        "payments.w_card.redeem",
        Some(redemption_id.to_owned()),
        Some(json!({"redemption": redemption})),
    );
    let mut answer = json!({"redemption": redemption});
    if text(&redemption, "/status") != Some("paid") {
        answer["notice"] = json!(format!(
            "The cards are handed over and the chain has not confirmed the USDC yet. Call redeem_w_cards with redemption_id {redemption_id} to see what became of it; nothing is paid twice."
        ));
    }
    Json(answer).into_response()
}

/// The gateway's answer when it is a yes; its refusal, as it is, when not.
fn accepted(answer: anyhow::Result<(StatusCode, Value)>) -> Result<Value, Response> {
    match answer {
        Ok((status, body)) if status.is_success() => Ok(body),
        Ok((status, body)) => Err((status, Json(body)).into_response()),
        Err(error) => Err(refusal(
            StatusCode::BAD_GATEWAY,
            "gateway_unavailable",
            format!(
                "no answer came from the gateway ({error:#}). Read space_bag: W cards still in it were not redeemed, so call again"
            ),
            Value::Null,
        )),
    }
}

/// A redemption this agent made before.
async fn own_redemption(
    state: &ControlPlaneState,
    gateway: &LedgerClient,
    redemption_id: &str,
) -> Result<Value, Response> {
    let unknown = || {
        refusal(
            StatusCode::NOT_FOUND,
            "unknown",
            format!("no redemption {redemption_id}"),
            Value::Null,
        )
    };
    if redemption_id.is_empty()
        || !redemption_id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err(unknown());
    }
    let redemption = accepted(gateway.w_card_redemption(redemption_id).await)?;
    if text(&redemption, "/agent_did") != Some(state.identity.agent_did.as_str()) {
        return Err(unknown());
    }
    Ok(redemption)
}

/// Redeems every W card the agent holds, paid to its default chain wallet.
async fn redeem(state: &ControlPlaneState, gateway: &LedgerClient) -> Result<Value, Response> {
    let wallet = usdc::own_wallet(state, false)
        .map_err(|(status, body)| (status, Json(body)).into_response())?;
    let presence = current_presence(state).await;
    let fields = json!({"wallet": wallet, "presence": presence});
    let mut answer = gateway.redeem_w_cards(state, fields).await;
    if let Ok((status, refused)) = &mut answer
        && !status.is_success()
        && refused["code"] == "not_at_place"
    {
        add_place_walk(state, presence.as_ref(), &mut refused["details"]);
    }
    accepted(answer)
}
