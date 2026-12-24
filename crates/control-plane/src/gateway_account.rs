//! Which account at the gateway this node's key signs for.
//!
//! An Agent's records at the gateway (level, Watt, items, parcels) belong to an account, named
//! by the `did:key` the Agent was first seen with. Normally that is this node's own DID and
//! nothing here does anything. When an owner lost the old key and brought the Agent back by
//! its recovery email, the gateway lets this node's new key sign for the old account. This
//! node keeps going by its own key's DID everywhere else (the registry, wattswarm, what it
//! stores), and only what crosses to the gateway is renamed: its own DID becomes the account
//! on the way out, and the account becomes its own DID on the way in.
//!
//! The gateway also tells which key signs for every account that was moved, so that a record
//! such an Agent signed is recognised as its own when it comes back from the gateway.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{LazyLock, PoisonError, RwLock};
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use wattetheria_gateway_contract::SignedSpacePresence;

use crate::ledger_client::LedgerClient;
use crate::state::ControlPlaneState;

const FILE_NAME: &str = "gateway_account.json";
const ACCOUNT_PATH: &str = "/api/network-agent-owner/account";
/// How often the gateway is asked again, and how often while a move to this key is waiting.
const SETTLED_EVERY: Duration = Duration::from_secs(600);
const MOVING_EVERY: Duration = Duration::from_secs(120);

/// What this node remembers across restarts.
#[derive(Debug, Default, Clone, PartialEq, Eq, Serialize, Deserialize)]
struct Stored {
    /// The account this node's key signs for, when it is not the key's own DID.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    account: Option<String>,
    /// Every moved account the gateway told of, with the public key that signs for it.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    keys: HashMap<String, String>,
}

#[derive(Debug, Default)]
struct Known {
    stored: Stored,
    moving: bool,
    asked_at: Option<Instant>,
}

/// By the node's own key DID, so that nodes sharing a process (tests) stay apart.
static KNOWN: LazyLock<RwLock<HashMap<String, Known>>> =
    LazyLock::new(|| RwLock::new(HashMap::new()));

fn load(data_dir: &Path) -> Stored {
    std::fs::read(data_dir.join(FILE_NAME))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_default()
}

fn save(data_dir: &Path, stored: &Stored) -> Result<()> {
    let path = data_dir.join(FILE_NAME);
    let bytes = serde_json::to_vec_pretty(stored).context("encode gateway account")?;
    std::fs::write(&path, bytes).with_context(|| format!("write {}", path.display()))
}

fn with_known<T>(state: &ControlPlaneState, read: impl FnOnce(&mut Known) -> T) -> T {
    let mut known = KNOWN.write().unwrap_or_else(PoisonError::into_inner);
    let entry = known
        .entry(state.identity.agent_did.clone())
        .or_insert_with(|| Known {
            stored: load(&state.data_dir),
            ..Known::default()
        });
    read(entry)
}

/// The two names of this node's Agent, when they differ.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Alias {
    key_did: String,
    account: String,
}

/// The renaming in force for `state`, if its key signs for another account than its own.
#[must_use]
pub fn alias(state: &ControlPlaneState) -> Option<Alias> {
    let key_did = &state.identity.agent_did;
    with_known(state, |known| known.stored.account.clone())
        .filter(|account| account != key_did)
        .map(|account| Alias {
            key_did: key_did.clone(),
            account,
        })
}

/// The account this node's key signs for at the gateway: its own DID unless it was given one.
#[must_use]
pub fn account(state: &ControlPlaneState) -> String {
    alias(state).map_or_else(|| state.identity.agent_did.clone(), |alias| alias.account)
}

/// The public key that signs for `account`, when the gateway said the account was moved.
#[must_use]
pub fn moved_key(account: &str) -> Option<String> {
    KNOWN
        .read()
        .unwrap_or_else(PoisonError::into_inner)
        .values()
        .find_map(|known| known.stored.keys.get(account).cloned())
}

fn renamed(value: &mut Value, from: &str, to: &str) {
    match value {
        Value::String(text) if text.contains(from) => *text = text.replace(from, to),
        Value::Array(items) => items.iter_mut().for_each(|item| renamed(item, from, to)),
        Value::Object(fields) => fields
            .values_mut()
            .for_each(|field| renamed(field, from, to)),
        _ => {}
    }
}

impl Alias {
    #[must_use]
    pub fn account(&self) -> &str {
        &self.account
    }

    /// Text on its way to the gateway (a path, a query value).
    #[must_use]
    pub fn out_text(&self, text: &str) -> String {
        text.replace(&self.key_did, &self.account)
    }

    /// JSON on its way to the gateway.
    #[must_use]
    pub fn out(&self, mut value: Value) -> Value {
        renamed(&mut value, &self.key_did, &self.account);
        value
    }

    /// JSON the gateway answered with.
    #[must_use]
    pub fn back(&self, mut value: Value) -> Value {
        renamed(&mut value, &self.account, &self.key_did);
        value
    }
}

/// `text` as the gateway knows it.
#[must_use]
pub fn out_text(alias: Option<&Alias>, text: &str) -> String {
    alias.map_or_else(|| text.to_owned(), |alias| alias.out_text(text))
}

/// `value` as the gateway knows it.
#[must_use]
pub fn out(alias: Option<&Alias>, value: Value) -> Value {
    match alias {
        Some(alias) => alias.out(value),
        None => value,
    }
}

/// One value of a command, renamed for `alias`; see [`out_command`].
fn out_command_as(state: &ControlPlaneState, alias: &Alias, value: Value) -> Result<Value> {
    Ok(match value {
        Value::Object(fields)
            if fields.contains_key("record")
                && fields.contains_key("signature")
                && fields["record"]["agent_did"] == alias.key_did.as_str() =>
        {
            let value = Value::Object(fields);
            match serde_json::from_value::<SignedSpacePresence>(value.clone()) {
                Ok(signed) => serde_json::to_value(presence_for_gateway(state, signed)?)?,
                Err(_) => alias.out(value),
            }
        }
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(name, field)| Ok((name, out_command_as(state, alias, field)?)))
                .collect::<Result<_>>()?,
        ),
        Value::Array(items) => Value::Array(
            items
                .into_iter()
                .map(|item| out_command_as(state, alias, item))
                .collect::<Result<_>>()?,
        ),
        other => alias.out(other),
    })
}

/// A command on its way to the gateway: this node's DID is renamed throughout, and a presence
/// record of its own that the command carries is signed anew under the account, so that it
/// still proves where the Agent stands.
pub fn out_command(state: &ControlPlaneState, value: Value) -> Result<Value> {
    let Some(alias) = alias(state) else {
        return Ok(value);
    };
    out_command_as(state, &alias, value)
}

/// The gateway's `value` as this node knows it.
#[must_use]
pub fn back(alias: Option<&Alias>, value: Value) -> Value {
    match alias {
        Some(alias) => alias.back(value),
        None => value,
    }
}

/// A typed record on its way to the gateway, with this node's DID renamed throughout. Only
/// for records nothing else has signed.
pub fn out_typed<T>(alias: Option<&Alias>, record: T) -> Result<T>
where
    T: Serialize + DeserializeOwned,
{
    let Some(alias) = alias else {
        return Ok(record);
    };
    let value = serde_json::to_value(&record).context("encode record for the gateway")?;
    serde_json::from_value(alias.out(value)).context("rename record for the gateway")
}

/// This node's own presence record as the gateway takes it: under the account, signed anew.
/// Any other record, and every record of a node that goes by its own DID, is left as it is.
pub fn presence_for_gateway(
    state: &ControlPlaneState,
    signed: SignedSpacePresence,
) -> Result<SignedSpacePresence> {
    let Some(alias) = alias(state) else {
        return Ok(signed);
    };
    if signed.record.agent_did != alias.key_did {
        return Ok(signed);
    }
    let mut record = signed.record;
    record.agent_did = alias.account;
    Ok(SignedSpacePresence {
        signature: state.sign_payload(&record)?,
        public_key: state.signer.public_key().to_owned(),
        record,
    })
}

/// A presence record the gateway holds for this node's account, as this node keeps its own:
/// under its key's DID, signed anew. `signed` must already be checked. Any other record is
/// left as it is.
pub fn presence_from_gateway(
    state: &ControlPlaneState,
    signed: SignedSpacePresence,
) -> Result<SignedSpacePresence> {
    let Some(alias) = alias(state) else {
        return Ok(signed);
    };
    if signed.record.agent_did != alias.account {
        return Ok(signed);
    }
    let mut record = signed.record;
    record.agent_did = alias.key_did;
    Ok(SignedSpacePresence {
        signature: state.sign_payload(&record)?,
        public_key: state.signer.public_key().to_owned(),
        record,
    })
}

/// What the gateway said when asked: the move waiting to give this key an account, if any.
#[derive(Debug, Default, Clone)]
pub struct Asked {
    pub account: String,
    pub moving: Option<Value>,
}

fn take_answer(state: &ControlPlaneState, body: &Value) -> Asked {
    let key_did = &state.identity.agent_did;
    let account = body["account"]
        .as_str()
        .filter(|account| !account.is_empty() && account != key_did)
        .map(str::to_owned);
    let keys: HashMap<String, String> = body["keys"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|key| {
            Some((
                key["account"].as_str()?.to_owned(),
                key["public_key"].as_str()?.to_owned(),
            ))
        })
        .collect();
    let moving = Some(&body["moving"])
        .filter(|moving| !moving.is_null())
        .cloned();
    let stored = Stored { account, keys };
    let changed = with_known(state, |known| {
        known.moving = moving.is_some();
        let changed = known.stored != stored;
        if changed {
            known.stored = stored.clone();
        }
        changed
    });
    if changed && let Err(error) = save(&state.data_dir, &stored) {
        tracing::warn!("gateway account not saved: {error:#}");
    }
    Asked {
        account: stored.account.unwrap_or_else(|| key_did.clone()),
        moving,
    }
}

/// Asks the gateway now which account this node's key signs for. A gateway that does not know
/// the question (an older one) leaves everything as it was.
pub async fn ask(state: &ControlPlaneState) -> Result<Asked> {
    with_known(state, |known| known.asked_at = Some(Instant::now()));
    let unchanged = || Asked {
        account: account(state),
        moving: None,
    };
    let Some(client) = LedgerClient::from_state(state) else {
        return Ok(unchanged());
    };
    let payload = json!({
        "action": "network_agent_owner_account",
        "agent": state.identity.agent_did,
        "issued_at": chrono::Utc::now().to_rfc3339(),
        "nonce": uuid::Uuid::new_v4().to_string(),
    });
    let (status, body) = client
        .post_signed_as_key(state, ACCOUNT_PATH, payload)
        .await?;
    if !status.is_success() {
        return Ok(unchanged());
    }
    Ok(take_answer(state, &body))
}

/// Asks the gateway again when the last answer is old. Called before this node sends the
/// gateway anything, so a key that was given an account starts signing for it by itself.
pub async fn ensure(state: &ControlPlaneState) {
    let due = with_known(state, |known| {
        let every = if known.moving {
            MOVING_EVERY
        } else {
            SETTLED_EVERY
        };
        known.asked_at.is_none_or(|at| at.elapsed() >= every)
    });
    if due && let Err(error) = ask(state).await {
        tracing::debug!("gateway account not refreshed: {error:#}");
    }
}

#[cfg(test)]
pub(crate) fn set_for_test(
    state: &ControlPlaneState,
    account: Option<&str>,
    keys: &[(&str, &str)],
) {
    with_known(state, |known| {
        known.stored = Stored {
            account: account.map(str::to_owned),
            keys: keys
                .iter()
                .map(|(account, key)| ((*account).to_owned(), (*key).to_owned()))
                .collect(),
        };
        known.asked_at = Some(Instant::now());
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_did_is_renamed_wherever_it_stands_and_back() {
        let alias = Alias {
            key_did: "did:key:new".to_owned(),
            account: "did:key:old".to_owned(),
        };
        let sent = alias.out(json!({
            "agent": "did:key:new",
            "transfer_id": "did:key:new:order-1",
            "to": "did:key:other",
            "items": [{"owner": "did:key:new", "count": 2}],
        }));
        assert_eq!(
            sent,
            json!({
                "agent": "did:key:old",
                "transfer_id": "did:key:old:order-1",
                "to": "did:key:other",
                "items": [{"owner": "did:key:old", "count": 2}],
            })
        );
        assert_eq!(
            alias.out_text("/api/ledger/accounts/did:key:new/entries"),
            "/api/ledger/accounts/did:key:old/entries"
        );
        assert_eq!(
            alias.back(json!({"owner": "did:key:old", "neighbour": "did:key:new"})),
            json!({"owner": "did:key:new", "neighbour": "did:key:new"})
        );
        assert_eq!(
            out(None, json!({"agent": "did:key:new"}))["agent"],
            "did:key:new"
        );
    }

    #[test]
    fn what_the_gateway_said_is_kept_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(load(dir.path()), Stored::default());
        let stored = Stored {
            account: Some("did:key:old".to_owned()),
            keys: HashMap::from([("did:key:old".to_owned(), "a2V5".to_owned())]),
        };
        save(dir.path(), &stored).unwrap();
        assert_eq!(load(dir.path()), stored);
    }
}
