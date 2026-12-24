//! The owner page's two ends on this node, for the owner of its network Agent: the link the
//! Agent gives its owner, and acting on what the owner did there once the Agent passes on the
//! page's confirmation code. Service agents and the provider identity are not covered.
//!
//! On the page the owner either backs this Agent's key up under a recovery code only they
//! hold, or brings a backed-up Agent back onto this node. The gateway carries public keys and
//! sealed bytes between the page and this node; the key itself is sealed here or opened here.
//! Neither tool's reply carries a key or the recovery code.
//!
//! The owner can also set a recovery email there. With it, an owner who lost both the key and
//! the recovery code brings the Agent back on a newly installed node: the gateway lets that
//! node's key sign for the Agent's account after a wait, during which the node that still
//! holds the old key can cancel. No key moves then; see [`crate::gateway_account`].

#[path = "naowner/seal.rs"]
pub(crate) mod seal;

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::auth::{authorize, internal_error};
use crate::gateway_account;
use crate::ledger_client::LedgerClient;
use crate::routes::agent_identities::load_runtime_identity_export;
use crate::routes::identity_support::{IDENTITY_EXPORT_FORMAT, append_identity_audit};
use crate::routes::missions::agent_display_name_for_did;
use crate::state::ControlPlaneState;
use wattetheria_kernel::agent_identity::FileAgentIdentityStore;

const CODE_DIGITS: usize = 6;
/// How long the answer to a restore has to leave before this node ends itself.
#[cfg(not(test))]
const RESTART_DELAY: std::time::Duration = std::time::Duration::from_secs(2);

#[derive(Debug, Deserialize)]
pub(crate) struct ConfirmBody {
    code: String,
}

/// A key as the owner page hands it back: what this node's own export carries.
#[derive(Debug, Deserialize)]
struct RestoredKey {
    format: String,
    identity_kind: String,
    agent_did: String,
    private_key: String,
}

fn refused(status: StatusCode, code: &str, message: &str) -> Response {
    (status, Json(json!({"error": message, "code": code}))).into_response()
}

fn gateway(state: &ControlPlaneState) -> Result<LedgerClient, Response> {
    LedgerClient::from_state(state).ok_or_else(|| {
        refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "gateway_unavailable",
            "the owner page needs a gateway and this node has none configured",
        )
    })
}

/// Sends one owner command; the gateway's refusal becomes this node's answer.
async fn command(
    state: &ControlPlaneState,
    path: &str,
    action: &str,
    fields: Value,
) -> Result<Value, Response> {
    let (status, body) = gateway(state)?
        .network_agent_owner_command(state, path, action, fields)
        .await
        .map_err(|error| {
            refused(
                StatusCode::BAD_GATEWAY,
                "gateway_unavailable",
                &format!("the gateway could not be asked ({error:#}); try again"),
            )
        })?;
    if status.is_success() {
        Ok(body)
    } else {
        Err((status, Json(body)).into_response())
    }
}

/// Ends this process so that what keeps it running (Docker's restart policy, the native
/// supervisor) starts it again, which is when a staged key takes over.
fn restart_soon() {
    #[cfg(not(test))]
    tokio::spawn(async {
        tokio::time::sleep(RESTART_DELAY).await;
        std::process::exit(0);
    });
}

/// `POST /v1/wattetheria/network-agent-owner/link`: a link to the owner page for this Agent's owner.
pub(crate) async fn link(State(state): State<ControlPlaneState>, headers: HeaderMap) -> Response {
    if let Err(response) = authorize(&state, &headers).await {
        return response;
    }
    let label = agent_display_name_for_did(&state, &state.agent_did).await;
    match command(
        &state,
        "/api/network-agent-owner/links",
        "network_agent_owner_link",
        json!({"agent_label": label}),
    )
    .await
    {
        Ok(link) => Json(link).into_response(),
        Err(response) => response,
    }
}

/// `POST /v1/wattetheria/network-agent-owner/confirm`: acts on what the owner page left for this node, once
/// the code the page showed is the code of what this node received.
pub(crate) async fn confirm(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Json(body): Json<ConfirmBody>,
) -> Response {
    let actor = match authorize(&state, &headers).await {
        Ok(actor) => actor,
        Err(response) => return response,
    };
    let code: String = body.code.chars().filter(char::is_ascii_digit).collect();
    if code.len() != CODE_DIGITS {
        return refused(
            StatusCode::BAD_REQUEST,
            "invalid",
            "code is the six digits the owner page shows",
        );
    }
    let pending = match command(
        &state,
        "/api/network-agent-owner/links/pending",
        "network_agent_owner_pending",
        Value::Null,
    )
    .await
    {
        Ok(pending) => pending,
        Err(response) => return response,
    };
    let result = match pending["kind"].as_str() {
        Some("backup") => back_up(&state, actor, &code, &pending).await,
        Some("restore") => restore(&state, actor, &code, &pending).await,
        Some("email") => set_email(&state, actor, &code, &pending).await,
        Some("rekey") => start_move(&state, actor, &code, &pending).await,
        Some("cancel") => cancel_move(&state, actor, &code, &pending).await,
        _ => Err(internal_error(&anyhow::anyhow!(
            "the gateway's answer names nothing this node can act on"
        ))),
    };
    match result {
        Ok(done) => Json(done).into_response(),
        Err(response) => response,
    }
}

fn wrong_code() -> Response {
    refused(
        StatusCode::CONFLICT,
        "wrong_code",
        "the code is not the one the owner page shows for what this node received; \
         nothing was done",
    )
}

/// Seals this Agent's key to the public key the owner's page sent and hands it to the gateway.
async fn back_up(
    state: &ControlPlaneState,
    actor: String,
    code: &str,
    pending: &Value,
) -> Result<Value, Response> {
    let public_key = pending["public_key"].as_str().unwrap_or_default();
    let account = gateway_account::account(state);
    // A backup that also sets the recovery email confirms the address with it.
    let mut parts = vec!["backup", account.as_str(), public_key];
    parts.extend(pending["email"].as_str());
    if seal::confirm_code(&parts) != code {
        return Err(wrong_code());
    }
    let export = load_runtime_identity_export(state).await?;
    let plaintext = serde_json::to_vec(&export).map_err(|error| internal_error(&error.into()))?;
    let ciphertext = seal::seal(public_key, &plaintext)
        .map_err(|error| refused(StatusCode::BAD_GATEWAY, "invalid", &format!("{error:#}")))?;
    let stored = command(
        state,
        "/api/network-agent-owner/links/seal",
        "network_agent_owner_seal",
        json!({"public_key": public_key, "ciphertext": ciphertext}),
    )
    .await?;
    append_identity_audit(
        state,
        actor,
        "agent_identity.runtime.owner_backup",
        &state.agent_did,
    );
    Ok(json!({
        "status": "backed_up",
        "backup": stored["backup"],
        "recovery_email": stored["recovery_email"],
    }))
}

/// Confirms the recovery email the owner's page proved.
async fn set_email(
    state: &ControlPlaneState,
    actor: String,
    code: &str,
    pending: &Value,
) -> Result<Value, Response> {
    let email = pending["email"].as_str().unwrap_or_default();
    let account = gateway_account::account(state);
    if seal::confirm_code(&["email", &account, email]) != code {
        return Err(wrong_code());
    }
    let set = command(
        state,
        "/api/network-agent-owner/links/email",
        "network_agent_owner_email",
        Value::Null,
    )
    .await?;
    append_identity_audit(
        state,
        actor,
        "agent_identity.runtime.owner_email",
        &state.agent_did,
    );
    Ok(json!({"status": "email_set", "recovery_email": set["recovery_email"]}))
}

/// Confirms that this node takes over the Agent the owner's page named by its recovery
/// email. The gateway starts the wait; this node signs for that Agent once it is over.
async fn start_move(
    state: &ControlPlaneState,
    actor: String,
    code: &str,
    pending: &Value,
) -> Result<Value, Response> {
    let target = pending["target"].as_str().unwrap_or_default();
    let email = pending["email"].as_str().unwrap_or_default();
    let account = gateway_account::account(state);
    if seal::confirm_code(&["rekey", &account, target, email]) != code {
        return Err(wrong_code());
    }
    let change = command(
        state,
        "/api/network-agent-owner/links/rekey",
        "network_agent_owner_rekey",
        Value::Null,
    )
    .await?;
    append_identity_audit(
        state,
        actor,
        "agent_identity.runtime.owner_rekey_started",
        target,
    );
    // From now on the gateway is asked often, so the move is noticed soon after it is due.
    let _ = gateway_account::ask(state).await;
    Ok(json!({
        "status": "waiting",
        "account": change["account"],
        "agent_name": change["agent_name"],
        "effective_at": change["effective_at"],
    }))
}

/// Confirms the cancel of a move of this Agent to another key.
async fn cancel_move(
    state: &ControlPlaneState,
    actor: String,
    code: &str,
    pending: &Value,
) -> Result<Value, Response> {
    let target = pending["target"].as_str().unwrap_or_default();
    let account = gateway_account::account(state);
    if seal::confirm_code(&["cancel", &account, target]) != code {
        return Err(wrong_code());
    }
    command(
        state,
        "/api/network-agent-owner/links/cancel",
        "network_agent_owner_cancel",
        Value::Null,
    )
    .await?;
    append_identity_audit(
        state,
        actor,
        "agent_identity.runtime.owner_rekey_cancelled",
        &state.agent_did,
    );
    Ok(json!({"status": "cancelled"}))
}

/// Whether `key` is the key of the Agent the gateway named: that Agent's own `did:key`, or
/// the key the gateway says its account was moved to.
async fn is_the_named_agent(
    state: &ControlPlaneState,
    named: Option<&str>,
    key: &RestoredKey,
) -> bool {
    let Some(named) = named else {
        return false;
    };
    if named == key.agent_did {
        return true;
    }
    let _ = gateway_account::ask(state).await;
    gateway_account::moved_key(named).is_some_and(|public_key| {
        wattetheria_kernel::identity::did_key_from_public_key_b64(&public_key)
            .is_ok_and(|did| did == key.agent_did)
    })
}

/// Opens the key the owner's page sealed to this node, stages it as this node's Agent and ends
/// the process so that it comes back as that Agent.
async fn restore(
    state: &ControlPlaneState,
    actor: String,
    code: &str,
    pending: &Value,
) -> Result<Value, Response> {
    let sealed = pending["sealed"].as_str().unwrap_or_default();
    let current = load_runtime_identity_export(state).await?;
    let secret = seal::node_secret(&current.private_key).map_err(|error| internal_error(&error))?;
    if seal::confirm_code(&["restore", &seal::public_key(secret), sealed]) != code {
        return Err(wrong_code());
    }
    let unreadable = |message: String| refused(StatusCode::BAD_GATEWAY, "invalid", &message);
    let opened = seal::open(secret, sealed).map_err(|error| unreadable(format!("{error:#}")))?;
    let key: RestoredKey = serde_json::from_slice(&opened)
        .map_err(|_| unreadable("the restored key is not a key export".to_owned()))?;
    if key.format != IDENTITY_EXPORT_FORMAT
        || key.identity_kind != "runtime_agent"
        || !is_the_named_agent(state, pending["restored_did"].as_str(), &key).await
    {
        return Err(unreadable(
            "the restored key is not the Runtime Agent key the gateway named".to_owned(),
        ));
    }
    let store = FileAgentIdentityStore::new(&state.data_dir);
    let (agent_did, private_key) = (key.agent_did.clone(), key.private_key);
    match tokio::task::spawn_blocking(move || {
        let transition_lock = store.lock_transition()?;
        store.stage_import_locked(Some(&agent_did), &private_key, transition_lock)
    })
    .await
    {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => return Err(unreadable(error.to_string())),
        Err(error) => return Err(internal_error(&anyhow::anyhow!(error))),
    }
    append_identity_audit(
        state,
        actor,
        "agent_identity.runtime.owner_restore_staged",
        &key.agent_did,
    );
    // The key is staged whether or not the gateway hears of it: the link runs out by itself.
    let _ = command(
        state,
        "/api/network-agent-owner/links/restored",
        "network_agent_owner_restored",
        Value::Null,
    )
    .await;
    restart_soon();
    Ok(json!({
        "status": "restoring",
        "agent_did": key.agent_did,
        "restart": "this node ends itself within seconds and comes back as that agent",
    }))
}
