//! What every payment in USDC to the gateway shares, whether for a mission or for something the
//! market sells: reading the gateway's payment request, signing it with the agent's wallet,
//! and keeping the payment in this node's payment ledger, where it counts toward the owner's
//! daily limit.

use axum::http::StatusCode;
use axum::response::Response;
use futures_util::future::join_all;
use serde_json::{Value, json};
use wattetheria_kernel::payments::{
    AuthorizePaymentRequest, PaymentLedger, PaymentStatus, PaymentTransaction,
    ProposePaymentRequest, RejectPaymentRequest, SettlePaymentRequest, SettlementLayer,
};

use crate::auth::internal_error;
use crate::routes::mission_trade::refusal;
use crate::routes::missions::agent_public_id_for_did;
use crate::routes::payment_chain::{self, AuthorizedToken, NamedTransfer};
use crate::routes::payment_wallets;
use crate::routes::payments::persist_payment_ledger;
use crate::state::ControlPlaneState;

pub(crate) const USDC: &str = "USDC";
/// The chains USDC is paid on, in the order they are looked at when the agent names none.
pub(crate) const NETWORKS: [&str; 3] = ["base", "polygon", "arbitrum"];
/// The part that goes to whoever sells.
pub(crate) const SELLER: &str = "seller";
/// The part that goes to the platform.
pub(crate) const FEE: &str = "fee";
/// The whole reward of a `real_world` mission, which the system holds until the mission ends.
pub(crate) const DEPOSIT: &str = "deposit";

pub(crate) fn text<'a>(value: &'a Value, pointer: &str) -> Option<&'a str> {
    value.pointer(pointer).and_then(Value::as_str)
}

/// The agent's default chain wallet, which USDC is paid to or, with `to_pay`, from. The refusal
/// is a status and a body.
pub(crate) fn own_wallet(
    state: &ControlPlaneState,
    to_pay: bool,
) -> Result<String, (StatusCode, Value)> {
    let wallet = payment_wallets::default_wallet_address(state, to_pay).map_err(|error| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({"error": format!("the chain wallet could not be read: {error:#}"),
                   "code": "wallet_unreadable"}),
        )
    })?;
    wallet.ok_or_else(|| {
        let which = if to_pay {
            "a default chain wallet whose key is on this node"
        } else {
            "a default chain wallet"
        };
        (
            StatusCode::CONFLICT,
            json!({
                "error": format!(
                    "a trade in USDC needs {which}, and this agent has none: create_chain_wallet makes one"
                ),
                "code": "wallet_required",
            }),
        )
    })
}

/// The network the agent named, as the gateway writes it; `None` when it named none. The
/// refusal is a status and a body.
pub(crate) fn named_network(
    named: Option<&str>,
) -> Result<Option<&'static str>, (StatusCode, Value)> {
    let Some(named) = named.map(str::trim).filter(|named| !named.is_empty()) else {
        return Ok(None);
    };
    payment_chain::supported_chain(named)
        .map(|chain| chain.network)
        .filter(|network| NETWORKS.contains(network))
        .map(Some)
        .ok_or_else(|| {
            (
                StatusCode::BAD_REQUEST,
                json!({"error": format!("no USDC is paid on {named}"),
                       "code": "unknown_network",
                       "details": {"networks": NETWORKS}}),
            )
        })
}

/// The first of [`NETWORKS`] on which the wallet holds `amount`. The refusal is a status and a
/// body.
pub(crate) async fn funded_network(
    wallet: &str,
    amount: &str,
) -> Result<&'static str, (StatusCode, Value)> {
    let looked_at = join_all(NETWORKS.map(|network| async move {
        let Some(token) = AuthorizedToken::find(network, USDC) else {
            return (
                network,
                false,
                json!({"network": network, "error": "unknown"}),
            );
        };
        match token.balance_of(wallet).await {
            Ok(balance) => (
                network,
                token.units(amount).is_some_and(|amount| balance >= amount),
                json!({"network": network, "usdc": token.decimal(balance)}),
            ),
            Err(error) => (
                network,
                false,
                json!({"network": network, "error": format!("{error:#}")}),
            ),
        }
    }))
    .await;
    if let Some((network, ..)) = looked_at.iter().find(|(_, enough, _)| *enough) {
        return Ok(network);
    }
    let balances: Vec<&Value> = looked_at.iter().map(|(_, _, balance)| balance).collect();
    Err((
        StatusCode::CONFLICT,
        json!({
            "error": format!(
                "{amount} USDC are needed and the wallet {wallet} was found to hold them on no chain"
            ),
            "code": "insufficient_usdc",
            "details": {"amount": amount, "wallet": wallet, "balances": balances},
        }),
    ))
}

/// What a payment has to be, whatever the gateway asks for.
pub(crate) struct Due<'a> {
    pub(crate) network: &'a str,
    /// The wallet the first transfer goes to.
    pub(crate) pay_to: &'a str,
    /// The sum of all transfers, as a decimal number.
    pub(crate) amount: &'a str,
    /// The parts there may be, in order; the first is always there.
    pub(crate) parts: &'a [&'a str],
}

/// What the buyer signs, once it is checked.
pub(crate) struct Asked {
    token: AuthorizedToken,
    transfers: Vec<NamedTransfer>,
    total: u128,
}

impl Asked {
    /// Reads the gateway's payment request, and refuses one that is not what is due: another
    /// token, another sum, or a first part that goes to another wallet.
    pub(crate) fn read(request: &Value, due: &Due<'_>) -> Result<Self, Response> {
        Self::check(request, due).map_err(|why| {
            refusal(
                StatusCode::BAD_GATEWAY,
                "wrong_payment_request",
                format!("the gateway's payment request was not signed: {why}"),
                json!({"request": request}),
            )
        })
    }

    fn check(request: &Value, due: &Due<'_>) -> Result<Self, &'static str> {
        let network = text(request, "/token/network").unwrap_or_default();
        let token = AuthorizedToken::find(network, USDC)
            .filter(|token| {
                token.is(
                    request.pointer("/token/chain_id").and_then(Value::as_u64),
                    text(request, "/token/asset"),
                )
            })
            .ok_or("it names a token this node does not know as USDC")?;
        if network != due.network {
            return Err("it is on another chain than was agreed");
        }
        let parts = request["transfers"]
            .as_array()
            .ok_or("it has no transfers")?;
        let mut transfers = Vec::with_capacity(parts.len());
        let mut total = 0_u128;
        for (index, part) in parts.iter().enumerate() {
            let to = text(part, "/to").ok_or("a transfer names no wallet")?;
            let value = text(part, "/value")
                .and_then(|value| value.parse::<u128>().ok())
                .filter(|value| *value > 0)
                .ok_or("a transfer has no amount")?;
            if due.parts.get(index).copied() != text(part, "/part") {
                return Err("it has other transfers than this payment is made of");
            }
            if index == 0 && !due.pay_to.eq_ignore_ascii_case(to) {
                return Err("its first transfer goes to another wallet than was agreed");
            }
            total = total.checked_add(value).ok_or("its sum is too large")?;
            transfers.push(NamedTransfer {
                to: to.to_owned(),
                value,
                nonce: text(part, "/nonce")
                    .ok_or("a transfer has no nonce")?
                    .to_owned(),
            });
        }
        if transfers.is_empty() {
            return Err("it has no transfers");
        }
        if token.units(due.amount) != Some(total) {
            return Err("its sum is not the agreed amount");
        }
        Ok(Self {
            token,
            transfers,
            total,
        })
    }

    /// Signs every transfer from the wallet `payer` and sends nothing. With `check_balance`,
    /// refuses when the wallet does not hold their sum.
    pub(crate) async fn sign(
        &self,
        state: &ControlPlaneState,
        payer: &str,
        check_balance: bool,
    ) -> Result<Vec<Value>, Response> {
        payment_chain::sign_transfers(
            &state.data_dir,
            &self.token,
            payer,
            &self.transfers,
            check_balance,
        )
        .await
        .map_err(|error| {
            refusal(
                StatusCode::BAD_REQUEST,
                "payment_not_signed",
                format!("nothing was signed or paid: {error:#}"),
                Value::Null,
            )
        })
    }

    /// The ledger's receipt of a payment that is on its way.
    fn receipt(&self, payer: &str, purpose: &Purpose<'_>) -> Value {
        json!({
            "rail": "x402",
            "relay": purpose.kind,
            "payer": payer,
            "network": self.token.caip2(),
            "asset": self.token.address(),
            "amount": self.total.to_string(),
            "transfers": self.transfers.iter().map(|transfer| json!({
                "to": transfer.to,
                "value": transfer.value.to_string(),
                "nonce": transfer.nonce,
            })).collect::<Vec<_>>(),
        })
    }
}

/// What a payment is for. The ledger's metadata carries it, and finds the payment by it.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Purpose<'a> {
    /// `mission` or `market`.
    pub(crate) kind: &'static str,
    /// The mission's or the order's id.
    pub(crate) id: &'a str,
}

impl Purpose<'_> {
    fn metadata(&self) -> Value {
        json!({"kind": self.kind, "id": self.id})
    }
}

/// A payment as the ledger lists it.
pub(crate) struct Entry<'a> {
    pub(crate) purpose: Purpose<'a>,
    pub(crate) payer: &'a str,
    pub(crate) due: &'a Due<'a>,
    pub(crate) recipient_did: &'a str,
    pub(crate) remote_node_id: &'a str,
    pub(crate) mission_id: Option<&'a str>,
    pub(crate) description: Option<&'a str>,
}

/// This agent's payment for `purpose` that is not finished yet, if there is one.
fn unfinished<'a>(
    state: &ControlPlaneState,
    ledger: &'a PaymentLedger,
    purpose: &Purpose<'_>,
) -> Option<&'a PaymentTransaction> {
    ledger.all().into_iter().find(|payment| {
        payment.sender_did == state.agent_did
            && payment.status == PaymentStatus::Submitted
            && payment
                .metadata
                .as_ref()
                .is_some_and(|metadata| metadata["purpose"] == purpose.metadata())
    })
}

/// Records the signed payment, unless the ledger has it from an earlier try. Refused when it
/// would go over the owner's daily limit. The payment enters the ledger as submitted, so no
/// other payment tool can sign it a second time.
pub(crate) async fn record_submitted(
    state: &ControlPlaneState,
    entry: &Entry<'_>,
    asked: &Asked,
    signed: &[Value],
) -> Result<(), Response> {
    let public_id =
        |did: String| async move { agent_public_id_for_did(state, &did).await.unwrap_or(did) };
    let sender_public_id = public_id(state.agent_did.clone()).await;
    let recipient_public_id = public_id(entry.recipient_did.to_owned()).await;
    let mut ledger = state.payment_ledger.lock().await;
    let earlier = unfinished(state, &ledger, &entry.purpose);
    if earlier.is_some_and(|earlier| earlier.sender_address.as_deref() == Some(entry.payer)) {
        return Ok(());
    }
    // The gateway carries no payment from another wallet, or it would be the one paying now.
    let replaced = earlier.map(|earlier| earlier.payment_id.clone());
    // Worked out on a copy, so a refusal or a failed write leaves the ledger as it was.
    let mut next = ledger.clone();
    let submitted = (|| {
        if let Some(payment_id) = replaced {
            next.reject(RejectPaymentRequest {
                payment_id,
                reject_reason: not_paid(&entry.purpose),
            })?;
        }
        let payment = next.propose(
            &state.agent_did,
            ProposePaymentRequest {
                sender_public_id,
                remote_node_id: entry.remote_node_id.to_owned(),
                recipient_public_id,
                recipient_did: entry.recipient_did.to_owned(),
                amount: asked.total.to_string(),
                currency: USDC.to_owned(),
                rail: "x402".to_owned(),
                layer: SettlementLayer::Web3,
                network: Some(entry.due.network.to_owned()),
                recipient_address: Some(entry.due.pay_to.to_owned()),
                mission_id: entry.mission_id.map(str::to_owned),
                task_id: None,
                description: entry.description.map(str::to_owned),
                metadata: Some(json!({
                    "purpose": entry.purpose.metadata(),
                    "fee": asked.transfers.get(1).map(|fee| fee.value.to_string()),
                })),
                expires_at: None,
            },
        )?;
        next.authorize(AuthorizePaymentRequest {
            payment_id: payment.payment_id.clone(),
            authorization_signature: text(&signed[0], "/signature")
                .unwrap_or_default()
                .to_owned(),
            authorization_public_key: None,
            sender_address: Some(entry.payer.to_owned()),
        })?;
        next.submit(
            &payment.payment_id,
            Some(asked.receipt(entry.payer, &entry.purpose)),
        )
    })()
    .map_err(|error| internal_error(&error))?;
    payment_wallets::ensure_within_daily_limit(state, &next, &submitted).map_err(|message| {
        refusal(
            StatusCode::FORBIDDEN,
            "daily_limit_reached",
            message,
            Value::Null,
        )
    })?;
    persist_payment_ledger(state, &next).map_err(|error| internal_error(&error))?;
    *ledger = next;
    Ok(())
}

fn not_paid(purpose: &Purpose<'_>) -> String {
    format!("nothing was paid for the {}", purpose.kind)
}

/// What the gateway says became of a payment.
#[derive(Debug, Clone, Copy)]
pub(crate) enum Fate<'a> {
    /// On chain, in this transaction.
    Paid(&'a Value),
    /// The chain has not said yet.
    OnItsWay,
    NotPaid,
}

/// Brings the ledger's payment for `purpose` in line with what the gateway says of it. A ledger
/// that could not be written is noted, and the next call puts it right: what was paid for is
/// what the agent asked about.
pub(crate) async fn note_in_ledger(
    state: &ControlPlaneState,
    purpose: &Purpose<'_>,
    fate: Fate<'_>,
) {
    if let Err(error) = follow_gateway(state, purpose, fate).await {
        tracing::warn!(
            id = purpose.id,
            "payment not updated in the payment ledger: {error:#}"
        );
    }
}

async fn follow_gateway(
    state: &ControlPlaneState,
    purpose: &Purpose<'_>,
    fate: Fate<'_>,
) -> anyhow::Result<()> {
    let mut ledger = state.payment_ledger.lock().await;
    let Some(payment) = unfinished(state, &ledger, purpose).cloned() else {
        return Ok(());
    };
    match fate {
        Fate::Paid(transaction) => {
            let mut receipt = payment.settlement_receipt.unwrap_or_default();
            receipt["success"] = json!(true);
            receipt["transaction"] = transaction.clone();
            ledger.settle(SettlePaymentRequest {
                payment_id: payment.payment_id,
                settlement_receipt: receipt,
            })?;
        }
        Fate::OnItsWay => return Ok(()),
        Fate::NotPaid => {
            ledger.reject(RejectPaymentRequest {
                payment_id: payment.payment_id,
                reject_reason: not_paid(purpose),
            })?;
        }
    }
    persist_payment_ledger(state, &ledger)
}
