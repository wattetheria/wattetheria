//! The node's chain wallets: listing them with balances, naming them, choosing
//! the default, archiving and restoring them, and the owner's daily spending
//! limit.

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use watt_wallet::{PaymentAccount, PaymentAccountKind, PaymentAccountStatus, WalletError};

use super::payment_chain;
use super::payments::{payment_account_to_json, wallet_now_ms};
use crate::auth::{authorize, internal_error};
use crate::state::{ControlPlaneState, WalletArchiveBody, WalletListQuery, WalletSettingsBody};
use wattetheria_kernel::audit::AuditEntry;
use wattetheria_kernel::local_db;
use wattetheria_kernel::payments::{PaymentLedger, PaymentStatus, PaymentTransaction};
use wattetheria_kernel::wallet_identity::open_local_wallet;

const WALLET_CAPABILITY: &str = "wallet.bind";
const DEFAULT_WALLET_LABEL: &str = "agent-wallet";
/// The limit is counted in USD stablecoin units with six decimals.
const LIMIT_DECIMALS: u32 = 6;
const LIMIT_WINDOW_HOURS: i64 = 24;

#[derive(Debug, Default, Serialize, Deserialize)]
struct WalletSpendingLimit {
    /// Most the node's wallets may pay out within the window, as a decimal
    /// number of USD stablecoin units. `None` means no limit.
    daily_limit: Option<String>,
}

pub(crate) async fn list_payment_wallets(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Query(query): Query<WalletListQuery>,
) -> Response {
    if let Err(response) = authorize(&state, &headers).await {
        return response;
    }
    let wallet_state = match open_local_wallet(&state.data_dir) {
        Ok(wallet) => wallet,
        Err(error) => return internal_error(&error),
    };
    let default_id = wallet_state.profile.active_payment_account_id.clone();
    let include_archived = query.include_archived.unwrap_or(false);
    let mut wallets = Vec::new();
    for account in wallet_state
        .profile
        .payment_accounts
        .iter()
        .filter(|account| account.kind == PaymentAccountKind::Web3Evm)
        .filter(|account| include_archived || account.status == PaymentAccountStatus::Active)
    {
        let mut wallet = wallet_to_json(account, default_id.as_deref());
        if account.status == PaymentAccountStatus::Active
            && let Some(address) = account.address.as_deref()
        {
            wallet["balances"] = Value::Array(payment_chain::wallet_chain_balances(address).await);
        }
        wallets.push(wallet);
    }
    let ledger = state.payment_ledger.lock().await;
    let spending_limit = match spending_limit_view(&state, &ledger) {
        Ok(view) => view,
        Err(error) => return internal_error(&error),
    };
    Json(json!({
        "wallets": wallets,
        "spending_limit": spending_limit,
        "supported_chains": payment_chain::supported_chains_json(),
    }))
    .into_response()
}

pub(crate) async fn update_wallet_settings(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Json(body): Json<WalletSettingsBody>,
) -> Response {
    let auth = match authorize(&state, &headers).await {
        Ok(token) => token,
        Err(response) => return response,
    };
    let label = body.label.as_deref().map(str::trim);
    let make_default = body.make_default.unwrap_or(false);
    let restore = body.restore.unwrap_or(false);
    let clear_daily_limit = body.clear_daily_limit.unwrap_or(false);
    let changes_wallet = label.is_some() || make_default || restore;
    if !changes_wallet && body.daily_limit.is_none() && !clear_daily_limit {
        return wallet_error(
            StatusCode::BAD_REQUEST,
            "no wallet setting was given to change",
        );
    }
    if body.daily_limit.is_some() && clear_daily_limit {
        return wallet_error(
            StatusCode::BAD_REQUEST,
            "give either daily_limit or clear_daily_limit, not both",
        );
    }
    let daily_limit = match body.daily_limit.as_deref().map(parse_limit_units) {
        Some(Ok(units)) => Some(payment_chain::format_units(units, LIMIT_DECIMALS)),
        Some(Err(message)) => return wallet_error(StatusCode::BAD_REQUEST, &message),
        None => None,
    };

    let updated_wallet = if changes_wallet {
        match change_wallet(&state, body.wallet.as_deref(), label, restore, make_default) {
            Ok(wallet) => Some(wallet),
            Err(response) => return response,
        }
    } else {
        None
    };

    if daily_limit.is_some() || clear_daily_limit {
        let limit = WalletSpendingLimit { daily_limit };
        if let Err(error) = state
            .local_db
            .save_domain(local_db::domain::WALLET_SPENDING_LIMIT, &limit)
        {
            return internal_error(&error);
        }
    }

    let ledger = state.payment_ledger.lock().await;
    let spending_limit = match spending_limit_view(&state, &ledger) {
        Ok(view) => view,
        Err(error) => return internal_error(&error),
    };
    drop(ledger);
    let response = json!({
        "ok": true,
        "wallet": updated_wallet,
        "spending_limit": spending_limit,
    });
    append_wallet_audit(&state, auth, "wallet.settings.update", &response);
    Json(response).into_response()
}

/// Renames, restores or makes the default the wallet `reference` names, and
/// returns the wallet as it then stands. Nothing is changed when any part of
/// the request cannot be done.
fn change_wallet(
    state: &ControlPlaneState,
    reference: Option<&str>,
    label: Option<&str>,
    restore: bool,
    make_default: bool,
) -> Result<Value, Response> {
    let Some(reference) = reference else {
        return Err(wallet_error(
            StatusCode::BAD_REQUEST,
            "wallet is required to rename, restore or make a wallet the default",
        ));
    };
    let mut wallet_state =
        open_local_wallet(&state.data_dir).map_err(|error| internal_error(&error))?;
    let account = find_wallet(&wallet_state.profile.payment_accounts, reference)
        .map_err(|message| wallet_error(StatusCode::NOT_FOUND, &message))?;
    let account_id = account.account_id.clone();
    let final_label = label.or(account.label.as_deref()).unwrap_or_default();
    let becomes_usable = restore || account.status == PaymentAccountStatus::Active;
    if make_default && !becomes_usable {
        return Err(wallet_failure(WalletError::PaymentAccountNotActive(
            account_id,
        )));
    }
    if (label.is_some() || restore) && becomes_usable {
        ensure_label_is_free(
            &wallet_state.profile.payment_accounts,
            final_label,
            Some(&account_id),
        )
        .map_err(|message| wallet_error(StatusCode::CONFLICT, &message))?;
    }
    let now_ms = wallet_now_ms();
    let wallet = &wallet_state.wallet;
    let profile = &mut wallet_state.profile;
    if let Some(label) = label {
        wallet
            .rename_payment_account(profile, &account_id, Some(label.to_owned()), now_ms)
            .map_err(wallet_failure)?;
    }
    if restore {
        wallet
            .restore_payment_account(profile, &account_id, now_ms)
            .map_err(wallet_failure)?;
    }
    if make_default {
        wallet
            .set_active_payment_account(profile, &account_id, now_ms)
            .map_err(wallet_failure)?;
    }
    let account = profile
        .payment_account(&account_id)
        .ok_or_else(|| wallet_error(StatusCode::NOT_FOUND, "wallet not found"))?;
    Ok(wallet_to_json(
        account,
        profile.active_payment_account_id.as_deref(),
    ))
}

pub(crate) async fn archive_payment_wallet(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Json(body): Json<WalletArchiveBody>,
) -> Response {
    let auth = match authorize(&state, &headers).await {
        Ok(token) => token,
        Err(response) => return response,
    };
    let mut wallet_state = match open_local_wallet(&state.data_dir) {
        Ok(wallet) => wallet,
        Err(error) => return internal_error(&error),
    };
    let account = match find_wallet(&wallet_state.profile.payment_accounts, &body.wallet) {
        Ok(account) => account.clone(),
        Err(message) => return wallet_error(StatusCode::NOT_FOUND, &message),
    };
    if let Some(address) = account.address.as_deref() {
        let unfinished = unfinished_payment_ids(&*state.payment_ledger.lock().await, address);
        if !unfinished.is_empty() {
            return (
                StatusCode::CONFLICT,
                Json(json!({
                    "error": "this wallet still has unfinished payments; finish or cancel them first",
                    "payment_ids": unfinished,
                })),
            )
                .into_response();
        }
    }
    let archived = match wallet_state.wallet.archive_payment_account(
        &mut wallet_state.profile,
        &account.account_id,
        wallet_now_ms(),
    ) {
        Ok(account) => account,
        Err(error) => return wallet_failure(error),
    };
    let remaining_balances = match archived.address.as_deref() {
        Some(address) => non_zero_balances(payment_chain::wallet_chain_balances(address).await),
        None => Vec::new(),
    };
    let response = json!({
        "ok": true,
        "wallet": wallet_to_json(
            &archived,
            wallet_state.profile.active_payment_account_id.as_deref(),
        ),
        "remaining_balances": remaining_balances,
    });
    append_wallet_audit(&state, auth, "wallet.payment_account.archive", &response);
    Json(response).into_response()
}

/// Refuses an outbound chain payment that would take the node's wallets over
/// the owner's daily limit. Does nothing when no limit is set.
pub(crate) fn ensure_within_daily_limit(
    state: &ControlPlaneState,
    ledger: &PaymentLedger,
    payment: &PaymentTransaction,
) -> Result<(), String> {
    if !payment_chain::is_x402_chain_payment(payment) {
        return Ok(());
    }
    let Some(limit) = load_daily_limit_units(state).map_err(|error| error.to_string())? else {
        return Ok(());
    };
    let Some(amount) = payment_limit_units(payment) else {
        return Err(format!(
            "a daily spending limit is set and {} on {} cannot be counted against it",
            payment.currency,
            payment.network.as_deref().unwrap_or("an unnamed network")
        ));
    };
    let spent = spent_in_window(state, ledger, Some(&payment.payment_id));
    if spent.saturating_add(amount) > limit {
        return Err(format!(
            "daily spending limit reached: {} of {} spent in the last {LIMIT_WINDOW_HOURS} hours, this payment is {}",
            payment_chain::format_units(spent, LIMIT_DECIMALS),
            payment_chain::format_units(limit, LIMIT_DECIMALS),
            payment_chain::format_units(amount, LIMIT_DECIMALS),
        ));
    }
    Ok(())
}

/// The label for a new wallet: the requested one when it is free, else the
/// first unused default name.
pub(crate) fn new_wallet_label(
    accounts: &[PaymentAccount],
    requested: Option<&str>,
) -> Result<String, String> {
    if let Some(label) = requested.map(str::trim).filter(|label| !label.is_empty()) {
        ensure_label_is_free(accounts, label, None)?;
        return Ok(label.to_owned());
    }
    let mut index = 1_u32;
    loop {
        let candidate = if index == 1 {
            DEFAULT_WALLET_LABEL.to_owned()
        } else {
            format!("{DEFAULT_WALLET_LABEL}-{index}")
        };
        if ensure_label_is_free(accounts, &candidate, None).is_ok() {
            return Ok(candidate);
        }
        index += 1;
    }
}

pub(crate) fn wallet_to_json(account: &PaymentAccount, default_id: Option<&str>) -> Value {
    let mut wallet = payment_account_to_json(account);
    wallet["is_default"] = Value::Bool(default_id == Some(account.account_id.as_str()));
    wallet
}

fn ensure_label_is_free(
    accounts: &[PaymentAccount],
    label: &str,
    except_account_id: Option<&str>,
) -> Result<(), String> {
    if label.is_empty() {
        return Err("a wallet name cannot be empty".to_owned());
    }
    let taken = accounts.iter().any(|account| {
        account.status == PaymentAccountStatus::Active
            && Some(account.account_id.as_str()) != except_account_id
            && account.label.as_deref().map(str::trim) == Some(label)
    });
    if taken {
        return Err(format!("another wallet is already named {label}"));
    }
    Ok(())
}

/// The address of this agent's default chain wallet, when it has one. With `to_pay`, only one
/// whose key this node holds.
pub(crate) fn default_wallet_address(
    state: &ControlPlaneState,
    to_pay: bool,
) -> anyhow::Result<Option<String>> {
    let wallet = open_local_wallet(&state.data_dir)?;
    Ok(wallet
        .profile
        .active_payment_account()
        .filter(|account| {
            account.kind == PaymentAccountKind::Web3Evm
                && account.status == PaymentAccountStatus::Active
                && (account.key_handle.is_some() || !to_pay)
        })
        .and_then(|account| account.address.clone()))
}

/// Whether this node can sign payments from `address` now.
pub(crate) fn can_pay_from(state: &ControlPlaneState, address: &str) -> anyhow::Result<bool> {
    let wallet = open_local_wallet(&state.data_dir)?;
    Ok(
        find_wallet(&wallet.profile.payment_accounts, address).is_ok_and(|account| {
            account.status == PaymentAccountStatus::Active && account.key_handle.is_some()
        }),
    )
}

/// Whether `address` is one of this agent's own chain wallets, in any state.
pub(crate) fn owns_wallet_address(state: &ControlPlaneState, address: &str) -> bool {
    open_local_wallet(&state.data_dir).is_ok_and(|wallet| {
        find_wallet(&wallet.profile.payment_accounts, address).is_ok_and(|account| {
            account
                .address
                .as_deref()
                .is_some_and(|own| own.eq_ignore_ascii_case(address.trim()))
        })
    })
}

/// Finds a wallet by its address, or else by its name.
fn find_wallet<'a>(
    accounts: &'a [PaymentAccount],
    reference: &str,
) -> Result<&'a PaymentAccount, String> {
    let reference = reference.trim();
    let wallets = || {
        accounts
            .iter()
            .filter(|account| account.kind == PaymentAccountKind::Web3Evm)
    };
    if let Some(account) = wallets().find(|account| {
        account
            .address
            .as_deref()
            .is_some_and(|address| address.eq_ignore_ascii_case(reference))
    }) {
        return Ok(account);
    }
    let mut named =
        wallets().filter(|account| account.label.as_deref().map(str::trim) == Some(reference));
    match (named.next(), named.next()) {
        (Some(account), None) => Ok(account),
        (Some(_), Some(_)) => Err(format!(
            "more than one wallet is named {reference}; give the wallet address instead"
        )),
        _ => Err(format!("no wallet has the name or address {reference}")),
    }
}

/// Payments that still depend on a wallet address: ones it has signed but not
/// settled, and ones still on their way to it.
fn unfinished_payment_ids(ledger: &PaymentLedger, address: &str) -> Vec<String> {
    let same = |candidate: Option<&str>| {
        candidate.is_some_and(|value| value.eq_ignore_ascii_case(address))
    };
    ledger
        .all()
        .into_iter()
        .filter(|payment| {
            let pays_from = same(payment.sender_address.as_deref())
                && matches!(
                    payment.status,
                    PaymentStatus::Authorized | PaymentStatus::Submitted
                );
            let pays_to = same(payment.recipient_address.as_deref())
                && matches!(
                    payment.status,
                    PaymentStatus::Proposed | PaymentStatus::Authorized | PaymentStatus::Submitted
                );
            pays_from || pays_to
        })
        .map(|payment| payment.payment_id.clone())
        .collect()
}

fn non_zero_balances(chains: Vec<Value>) -> Vec<Value> {
    let is_non_zero = |entry: &Value| {
        entry["balance_base_units"]
            .as_str()
            .is_some_and(|units| units != "0")
    };
    chains
        .into_iter()
        .filter_map(|chain| {
            if chain.get("error").is_some() {
                return Some(chain);
            }
            let mut held = Vec::new();
            if is_non_zero(&chain["native"]) {
                held.push(chain["native"].clone());
            }
            held.extend(
                chain["tokens"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|token| is_non_zero(token))
                    .cloned(),
            );
            (!held.is_empty()).then(|| json!({"network": chain["network"], "held": held}))
        })
        .collect()
}

fn spending_limit_view(state: &ControlPlaneState, ledger: &PaymentLedger) -> anyhow::Result<Value> {
    let limit = load_daily_limit_units(state)?;
    Ok(json!({
        "daily_limit": limit.map(|units| payment_chain::format_units(units, LIMIT_DECIMALS)),
        "spent": payment_chain::format_units(spent_in_window(state, ledger, None), LIMIT_DECIMALS),
        "window_hours": LIMIT_WINDOW_HOURS,
        "unit": "USD stablecoin",
    }))
}

fn load_daily_limit_units(state: &ControlPlaneState) -> anyhow::Result<Option<u128>> {
    let limit: WalletSpendingLimit = state
        .local_db
        .load_domain_or_default(local_db::domain::WALLET_SPENDING_LIMIT)?;
    limit
        .daily_limit
        .as_deref()
        .map(|value| parse_limit_units(value).map_err(|message| anyhow::anyhow!(message)))
        .transpose()
}

/// What this node's wallets paid out, or committed to pay, within the window.
fn spent_in_window(
    state: &ControlPlaneState,
    ledger: &PaymentLedger,
    except_payment_id: Option<&str>,
) -> u128 {
    let window_start = Utc::now().timestamp() - LIMIT_WINDOW_HOURS * 3600;
    ledger
        .all()
        .into_iter()
        .filter(|payment| payment.sender_did == state.agent_did)
        .filter(|payment| Some(payment.payment_id.as_str()) != except_payment_id)
        .filter(|payment| payment_chain::is_x402_chain_payment(payment))
        .filter(|payment| {
            matches!(
                payment.status,
                PaymentStatus::Authorized | PaymentStatus::Submitted | PaymentStatus::Settled
            )
        })
        .filter(|payment| payment.authorized_at.is_some_and(|at| at >= window_start))
        .filter_map(payment_limit_units)
        .fold(0_u128, u128::saturating_add)
}

/// A payment's amount in limit units, when its token is a known stablecoin.
fn payment_limit_units(payment: &PaymentTransaction) -> Option<u128> {
    let decimals = payment_chain::payment_token_decimals(payment)?;
    let amount = payment.amount.parse::<u128>().ok()?;
    Some(if decimals >= LIMIT_DECIMALS {
        amount / 10_u128.pow(decimals - LIMIT_DECIMALS)
    } else {
        amount.saturating_mul(10_u128.pow(LIMIT_DECIMALS - decimals))
    })
}

/// Parses a decimal amount such as `50` or `12.5` into limit units.
fn parse_limit_units(value: &str) -> Result<u128, String> {
    let value = value.trim();
    let invalid =
        || format!("daily_limit must be a non-negative number such as 50 or 12.5, got {value}");
    let (whole, fraction) = value.split_once('.').unwrap_or((value, ""));
    let all_digits = |part: &str| part.chars().all(|character| character.is_ascii_digit());
    if whole.is_empty() || !all_digits(whole) || !all_digits(fraction) {
        return Err(invalid());
    }
    if fraction.len() > LIMIT_DECIMALS as usize {
        return Err(format!(
            "daily_limit can have at most {LIMIT_DECIMALS} decimal places"
        ));
    }
    let scale = 10_u128.pow(LIMIT_DECIMALS);
    let whole_units = whole
        .parse::<u128>()
        .ok()
        .and_then(|whole| whole.checked_mul(scale))
        .ok_or_else(invalid)?;
    let fraction_units = format!("{fraction:0<width$}", width = LIMIT_DECIMALS as usize)
        .parse::<u128>()
        .map_err(|_| invalid())?;
    whole_units.checked_add(fraction_units).ok_or_else(invalid)
}

fn wallet_error(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({"error": message}))).into_response()
}

fn wallet_failure(error: WalletError) -> Response {
    match error {
        WalletError::PaymentAccountIsActiveAccount(_) => wallet_error(
            StatusCode::CONFLICT,
            "this is the default wallet; make another wallet the default first",
        ),
        WalletError::PaymentAccountNotActive(_) => wallet_error(
            StatusCode::CONFLICT,
            "this wallet is archived; restore it first",
        ),
        error => internal_error(&error.into()),
    }
}

fn append_wallet_audit(state: &ControlPlaneState, actor: String, action: &str, details: &Value) {
    let _ = state.audit_log.append(AuditEntry {
        id: String::new(),
        timestamp: 0,
        category: "wallet".to_string(),
        action: action.to_string(),
        status: "ok".to_string(),
        actor: Some(actor),
        subject: details["wallet"]["address"].as_str().map(ToOwned::to_owned),
        capability: Some(WALLET_CAPABILITY.to_string()),
        reason: None,
        duration_ms: None,
        details: Some(details.clone()),
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_limit_units_reads_decimal_amounts() {
        assert_eq!(parse_limit_units("50"), Ok(50_000_000));
        assert_eq!(parse_limit_units(" 12.5 "), Ok(12_500_000));
        assert_eq!(parse_limit_units("0"), Ok(0));
        assert_eq!(parse_limit_units("0.000001"), Ok(1));
        assert!(parse_limit_units("0.0000001").is_err());
        assert!(parse_limit_units("-1").is_err());
        assert!(parse_limit_units("abc").is_err());
        assert!(parse_limit_units(".5").is_err());
    }
}
