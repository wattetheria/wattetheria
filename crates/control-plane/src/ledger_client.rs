//! Node-side client of the gateway Watt ledger.
//!
//! The gateway ledger is the only writer of Watt. A node never computes balances; it reads
//! them here and asks the ledger to send Watt to another account, signing each spend with its
//! own `did:key` so the ledger can check the payer. Mission commands go to the gateway's
//! mission API, which keeps every mission's status and holds Watt rewards itself.

use anyhow::{Context, Result, anyhow};
use reqwest::{Client, StatusCode};
use serde::Serialize;
use serde_json::{Value, json};
use std::time::Duration;
use tracing::warn;
use wattetheria_kernel::identity::fingerprint_from_did_key;
use wattetheria_kernel::network::agent_registration::load_active_membership_credential;

use crate::gateway_account::{self, Alias};
use crate::state::ControlPlaneState;

const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);
/// The gateway answers a chain settlement once the transfer is mined.
const CHAIN_SETTLE_TIMEOUT: Duration = Duration::from_secs(60);
const INGEST_SUFFIXES: [&str; 2] = ["/api/ingest/snapshot", "/api/ingest/event"];

/// Why the ledger refused or could not perform a movement.
#[derive(Debug)]
pub enum LedgerError {
    /// The payer does not hold enough Watt (HTTP 402).
    InsufficientBalance(String),
    /// The escrow or account does not exist (HTTP 404).
    NotFound(String),
    /// The ledger rejected the request for another reason (4xx/5xx).
    Rejected(StatusCode, String),
    /// The gateway could not be reached.
    Unavailable(anyhow::Error),
}

impl std::fmt::Display for LedgerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InsufficientBalance(message) | Self::NotFound(message) => f.write_str(message),
            Self::Rejected(status, message) => {
                write!(f, "ledger rejected request ({status}): {message}")
            }
            Self::Unavailable(error) => write!(f, "ledger unavailable: {error:#}"),
        }
    }
}

impl std::error::Error for LedgerError {}

/// A Watt balance as the ledger reported it, or zero when no ledger could be asked.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WattBalance {
    pub balance: i64,
    pub available: bool,
}

impl WattBalance {
    const UNAVAILABLE: Self = Self {
        balance: 0,
        available: false,
    };
}

/// Display-name snapshots sent with a transfer so the ledger can show who paid whom and why.
/// The ledger-wide transfer id for one of this agent's transfers: the payer's DID
/// fingerprint, then the caller's id. Entry ids are a global namespace on the ledger.
fn scoped_transfer_id(
    payer_did: &str,
    transfer_id: &str,
) -> std::result::Result<String, LedgerError> {
    let fingerprint = fingerprint_from_did_key(payer_did)
        .map_err(|error| LedgerError::Unavailable(error.context("payer DID has no fingerprint")))?;
    Ok(format!("{fingerprint}:{transfer_id}"))
}

#[derive(Debug, Clone, Copy, Default)]
pub struct TransferLabels<'a> {
    pub from_label: Option<&'a str>,
    pub to_label: Option<&'a str>,
    pub subject: Option<&'a str>,
}

/// A mission command and the role its signer plays in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MissionAction {
    RequestClaim,
    ApproveClaim,
    RejectClaim,
    WithdrawClaim,
    Pledge,
    PledgeWatts,
    PayUsdc,
    Deliver,
    Reject,
    Settle,
    Cancel,
}

impl MissionAction {
    fn path(self, mission_id: &str) -> String {
        let action = match self {
            Self::RequestClaim => "claims",
            Self::ApproveClaim => "claims/approve",
            Self::RejectClaim => "claims/reject",
            Self::WithdrawClaim => "claims/withdraw",
            Self::Pledge => "pledge",
            Self::PledgeWatts => "pledge/watts",
            Self::PayUsdc => "pay/usdc",
            Self::Deliver => "deliver",
            Self::Reject => "reject",
            Self::Settle => "settle",
            Self::Cancel => "cancel",
        };
        format!("/api/missions/{mission_id}/{action}")
    }

    /// The action the signature is given for; the gateway refuses it for any other command.
    const fn name(self) -> &'static str {
        match self {
            Self::RequestClaim => "claim",
            Self::ApproveClaim => "approve_claim",
            Self::RejectClaim => "reject_claim",
            Self::WithdrawClaim => "withdraw_claim",
            Self::Pledge => "pledge",
            Self::PledgeWatts => "pledge_watts",
            Self::PayUsdc => "pay_usdc",
            Self::Deliver => "deliver",
            Self::Reject => "reject",
            Self::Settle => "settle",
            Self::Cancel => "cancel",
        }
    }

    const fn signer_field(self) -> &'static str {
        match self {
            Self::RequestClaim | Self::WithdrawClaim | Self::Pledge | Self::PledgeWatts => {
                "claimer"
            }
            Self::PayUsdc => "payer",
            Self::Deliver => "signer",
            Self::ApproveClaim | Self::RejectClaim | Self::Reject | Self::Settle | Self::Cancel => {
                "publisher"
            }
        }
    }
}

/// A public Hive command and the part its signer plays in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HiveAction {
    Create,
    Subscribe,
    Unsubscribe,
    Post,
}

/// A Hive id as a path segment. It is `network@feed@scope`; a `/`, `?`, `#` or `%` in it must
/// not split the path.
fn hive_path_segment(hive_id: &str) -> String {
    hive_id
        .replace('%', "%25")
        .replace('/', "%2F")
        .replace('?', "%3F")
        .replace('#', "%23")
}

impl HiveAction {
    fn path(self, hive_id: &str) -> String {
        let hive_id = hive_path_segment(hive_id);
        match self {
            Self::Create => "/api/hives".to_owned(),
            Self::Subscribe => format!("/api/hives/{hive_id}/subscribe"),
            Self::Unsubscribe => format!("/api/hives/{hive_id}/unsubscribe"),
            Self::Post => format!("/api/hives/{hive_id}/messages"),
        }
    }

    /// The action the signature is given for; the gateway refuses it for any other command.
    const fn name(self) -> &'static str {
        match self {
            Self::Create => "create_hive",
            Self::Subscribe => "subscribe",
            Self::Unsubscribe => "unsubscribe",
            Self::Post => "post_message",
        }
    }

    const fn signer_field(self) -> &'static str {
        match self {
            Self::Create => "creator",
            Self::Subscribe | Self::Unsubscribe => "member",
            Self::Post => "author",
        }
    }
}

/// The fields of a mission command as an object the command's own fields are added to.
fn command_fields(fields: Value) -> Result<Value> {
    match fields {
        Value::Object(fields) => Ok(Value::Object(fields)),
        Value::Null => Ok(json!({})),
        other => Err(anyhow!("mission command fields must be an object: {other}")),
    }
}

#[derive(Clone)]
pub struct LedgerClient {
    client: Client,
    base_url: String,
    /// Set when this node's key signs for another account than its own DID: what is sent is
    /// renamed to the account and what comes back to this node's DID.
    alias: Option<Alias>,
}

impl LedgerClient {
    /// The first configured gateway hosts the ledger. `None` when the node runs without a
    /// gateway (local development, tests): Watt is then unavailable rather than invented.
    #[must_use]
    pub fn from_state(state: &ControlPlaneState) -> Option<Self> {
        let gateway_url = state.gateway_urls.first()?;
        let mut client = Self::new(gateway_url).ok()?;
        client.alias = gateway_account::alias(state);
        Some(client)
    }

    pub fn new(gateway_url: &str) -> Result<Self> {
        let client = Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .context("build ledger http client")?;
        Ok(Self {
            client,
            base_url: ledger_base_url(gateway_url),
            alias: None,
        })
    }

    /// The same client, giving the gateway `timeout` to answer.
    fn waiting_for(&self, timeout: Duration) -> Result<Self> {
        Ok(Self {
            client: Client::builder()
                .timeout(timeout)
                .build()
                .context("build ledger http client")?,
            ..self.clone()
        })
    }

    /// What the wallet `payer` signs to pay for a mission in USDC: the token, and each transfer
    /// with its nonce.
    pub async fn mission_payment_request(
        &self,
        mission_id: &str,
        payer: &str,
    ) -> Result<(StatusCode, Value)> {
        self.get_public(
            &format!("/api/missions/{mission_id}/pay/usdc"),
            &[("payer", payer)],
        )
        .await
    }

    /// One order of something the market sells for USDC.
    pub async fn market_order(&self, order_id: &str) -> Result<(StatusCode, Value)> {
        self.get_public(&format!("/api/market/orders/{order_id}"), &[])
            .await
    }

    /// Orders something the market sells for USDC. Nothing is paid yet.
    pub async fn place_market_order(
        &self,
        state: &ControlPlaneState,
        fields: Value,
    ) -> Result<(StatusCode, Value)> {
        self.post_signed_command(state, "/api/market/orders", ("order", "agent_did"), fields)
            .await
    }

    /// Pays an order with the transfer this agent's wallet signed. The gateway answers once the
    /// chain has the payment, or gives no answer in time.
    pub async fn pay_market_order(
        &self,
        state: &ControlPlaneState,
        order_id: &str,
        transfer: &Value,
    ) -> Result<(StatusCode, Value)> {
        self.waiting_for(CHAIN_SETTLE_TIMEOUT)?
            .post_signed_command(
                state,
                &format!("/api/market/orders/{order_id}/pay"),
                ("pay", "agent_did"),
                json!({"order_id": order_id, "transfer": transfer}),
            )
            .await
    }

    /// Redeems every W card this agent holds for USDC paid to the wallet `fields` name. The
    /// gateway answers once the chain has the payment, or with the redemption still being paid.
    pub async fn redeem_w_cards(
        &self,
        state: &ControlPlaneState,
        fields: Value,
    ) -> Result<(StatusCode, Value)> {
        self.waiting_for(CHAIN_SETTLE_TIMEOUT)?
            .post_signed_command(
                state,
                "/api/w-cards/redeem",
                ("redeem", "agent_did"),
                fields,
            )
            .await
    }

    /// One redemption of W cards.
    pub async fn w_card_redemption(&self, redemption_id: &str) -> Result<(StatusCode, Value)> {
        self.get_public(&format!("/api/w-cards/redemptions/{redemption_id}"), &[])
            .await
    }

    /// Root URL of the gateway that hosts the ledger.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub async fn balance(&self, account_id: &str) -> Result<i64> {
        self.account(account_id)
            .await?
            .get("balance")
            .and_then(Value::as_i64)
            .context("ledger balance response has no balance")
    }

    /// The ledger's account record: `balance`, `locked_in_escrow`, `exists`.
    pub async fn account(&self, account_id: &str) -> Result<Value> {
        let response = self
            .client
            .get(format!(
                "{}/api/ledger/accounts/{}",
                self.base_url,
                self.out_text(account_id)
            ))
            .send()
            .await
            .context("query ledger account")?
            .error_for_status()
            .context("ledger account returned error status")?;
        Ok(self.back(response.json().await.context("decode ledger account")?))
    }

    /// One page of the account's entries, newest first, as the ledger enriches them
    /// (`direction`, `counterparty_*`, `subject`, `escrow_id`) plus `next_before_seq`.
    pub async fn entries(
        &self,
        account_id: &str,
        limit: Option<i64>,
        before_seq: Option<i64>,
    ) -> Result<Value> {
        let mut query: Vec<(&str, String)> = Vec::new();
        if let Some(limit) = limit {
            query.push(("limit", limit.to_string()));
        }
        if let Some(before_seq) = before_seq {
            query.push(("before_seq", before_seq.to_string()));
        }
        let response = self
            .client
            .get(format!(
                "{}/api/ledger/accounts/{}/entries",
                self.base_url,
                self.out_text(account_id)
            ))
            .query(&query)
            .send()
            .await
            .context("query ledger entries")?
            .error_for_status()
            .context("ledger entries returned error status")?;
        Ok(self.back(response.json().await.context("decode ledger entries")?))
    }

    /// Escrows the account pays or is paid from, optionally only those in `status`.
    pub async fn escrows(
        &self,
        account_id: &str,
        status: Option<&str>,
        limit: Option<i64>,
    ) -> Result<Vec<Value>> {
        let mut query: Vec<(&str, String)> = Vec::new();
        if let Some(status) = status {
            query.push(("status", status.to_owned()));
        }
        if let Some(limit) = limit {
            query.push(("limit", limit.to_string()));
        }
        let response = self
            .client
            .get(format!(
                "{}/api/ledger/accounts/{}/escrows",
                self.base_url,
                self.out_text(account_id)
            ))
            .query(&query)
            .send()
            .await
            .context("query ledger escrows")?
            .error_for_status()
            .context("ledger escrows returned error status")?;
        let body: Value = self.back(response.json().await.context("decode ledger escrows")?);
        Ok(body
            .get("escrows")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default())
    }

    /// Presents the Agent's membership Credential; the ledger grants the welcome bonus once.
    pub async fn claim_welcome(&self, credential: &impl Serialize) -> Result<Value> {
        let response = self
            .client
            .post(format!("{}/api/ledger/welcome", self.base_url))
            .json(credential)
            .send()
            .await
            .context("claim ledger welcome bonus")?;
        let (status, body) = read_reply(response, "/api/ledger/welcome").await?;
        if !status.is_success() {
            return Err(anyhow!(
                "ledger welcome claim rejected ({status}): {}",
                error_message(&body)
            ));
        }
        Ok(body)
    }

    /// Moves `amount` Watt from this agent's account to `to` in one ledger entry. Idempotent
    /// on `transfer_id`, which the caller chooses: the ledger posts one entry per id and
    /// returns the same entry on a retry. The ledger's key is global, so the id is scoped to
    /// this agent (`<payer fingerprint>:<transfer_id>`) before it is sent; two agents may
    /// both use `order-42` without colliding. The response carries the posted `entry`.
    pub async fn transfer(
        &self,
        state: &ControlPlaneState,
        transfer_id: &str,
        to: &str,
        amount: i64,
        memo: Option<&str>,
        labels: TransferLabels<'_>,
    ) -> std::result::Result<Value, LedgerError> {
        let payload = json!({
            "transfer_id": scoped_transfer_id(&state.identity.agent_did, transfer_id)?,
            "from": state.identity.agent_did,
            "to": to,
            "amount": amount,
            "memo": memo,
            "from_label": labels.from_label,
            "to_label": labels.to_label,
            "subject": labels.subject,
            "issued_at_ms": chrono::Utc::now().timestamp_millis(),
        });
        self.post_signed(state, "/api/ledger/transfers", payload)
            .await
    }

    /// Whether `agent_did` may claim missions now, as the ledger records it.
    pub async fn claim_standing(&self, agent_did: &str) -> Result<(StatusCode, Value)> {
        self.get_public(&format!("/api/missions/claimers/{agent_did}"), &[])
            .await
    }

    /// Sends one command on a mission, signed by this agent in the role the command names, for
    /// that action only, with a fresh nonce. The gateway keeps every mission's status: the reply
    /// is the mission as it stands after the command, or the gateway's refusal, kept as it is so
    /// its reason and `code` reach the agent.
    pub async fn mission_command(
        &self,
        state: &ControlPlaneState,
        mission_id: &str,
        action: MissionAction,
        fields: Value,
    ) -> Result<(StatusCode, Value)> {
        let mut payload = command_fields(fields)?;
        payload["mission_id"] = json!(mission_id);
        let client = if action == MissionAction::PayUsdc {
            // The gateway answers once the chain has the payment, or gives no answer in time.
            &self.waiting_for(CHAIN_SETTLE_TIMEOUT)?
        } else {
            self
        };
        client
            .post_signed_command(
                state,
                &action.path(mission_id),
                (action.name(), action.signer_field()),
                payload,
            )
            .await
    }

    /// Publishes a mission, signed by this agent as its publisher. The gateway makes the
    /// mission's id and answers with the mission. `request_id` is this node's own name for the
    /// request: sent again with the same one, the gateway answers with the mission it already
    /// made instead of making a second.
    pub async fn publish_mission(
        &self,
        state: &ControlPlaneState,
        request_id: &str,
        fields: Value,
    ) -> Result<(StatusCode, Value)> {
        let mut payload = command_fields(fields)?;
        payload["request_id"] = json!(request_id);
        self.post_signed_command(state, "/api/missions", ("publish", "publisher"), payload)
            .await
    }

    /// Sends one command on a public Hive, signed by this agent in the part the command names,
    /// with a fresh nonce. The gateway is the Hive's record: the reply is what it recorded, or
    /// its refusal, kept as it is.
    pub async fn hive_command(
        &self,
        state: &ControlPlaneState,
        hive_id: &str,
        action: HiveAction,
        fields: Value,
    ) -> Result<(StatusCode, Value)> {
        let mut payload = command_fields(fields)?;
        payload["hive_id"] = json!(hive_id);
        self.post_signed_command(
            state,
            &action.path(hive_id),
            (action.name(), action.signer_field()),
            payload,
        )
        .await
    }

    /// Sends one owner command (a link for the owner page, or what that page left for this
    /// node), signed by this agent with a fresh nonce. The gateway's answer is kept as it is.
    pub async fn network_agent_owner_command(
        &self,
        state: &ControlPlaneState,
        path: &str,
        action: &str,
        fields: Value,
    ) -> Result<(StatusCode, Value)> {
        self.post_signed_command(state, path, (action, "agent"), command_fields(fields)?)
            .await
    }

    /// The public Hives the gateway records, narrowed by `query` (`hive_id`, or `name` for the
    /// one Hive carrying that name).
    pub async fn hives(&self, query: &[(&str, &str)]) -> Result<(StatusCode, Value)> {
        self.get_public("/api/hives", query).await
    }

    /// Public Hive messages, newest first, narrowed by `query` (`hive_id`, `limit`,
    /// `before_id`, `before`).
    pub async fn hive_messages(&self, query: &[(&str, &str)]) -> Result<(StatusCode, Value)> {
        self.get_public("/api/hive-messages", query).await
    }

    /// The agents in a public Hive now and how many there are, narrowed by `query` (`name`,
    /// `limit`).
    pub async fn hive_members(
        &self,
        hive_id: &str,
        query: &[(&str, &str)],
    ) -> Result<(StatusCode, Value)> {
        let path = format!("/api/hives/{}/members", hive_path_segment(hive_id));
        self.get_public(&path, query).await
    }

    /// Signs `payload` for the action and the signer's role and posts it, with a fresh nonce.
    async fn post_signed_command(
        &self,
        state: &ControlPlaneState,
        path: &str,
        (action, signer_field): (&str, &str),
        mut payload: Value,
    ) -> Result<(StatusCode, Value)> {
        payload["action"] = json!(action);
        payload[signer_field] = json!(state.identity.agent_did);
        payload["issued_at"] = json!(chrono::Utc::now().to_rfc3339());
        payload["nonce"] = json!(uuid::Uuid::new_v4().to_string());
        self.post_signed_raw(state, path, payload).await
    }

    /// One mission as the gateway records it, with the agents that asked to take it.
    pub async fn mission(&self, mission_id: &str) -> Result<(StatusCode, Value)> {
        self.get_public(&format!("/api/missions/{mission_id}"), &[])
            .await
    }

    /// Missions, newest first, narrowed by `query` (`status`, `scope`, `kind`, `publisher`,
    /// `claimer`, `taker`, `involving`, `organization_id`, `limit`, `before`).
    pub async fn missions(&self, query: &[(&str, &str)]) -> Result<(StatusCode, Value)> {
        self.get_public("/api/missions", query).await
    }

    /// What the settled missions `agent_did` carried out add up to, per domain.
    pub async fn missions_completed(&self, agent_did: &str) -> Result<(StatusCode, Value)> {
        self.get_public(&format!("/api/missions/completed/{agent_did}"), &[])
            .await
    }

    /// Every step the mission took, oldest first.
    pub async fn mission_transitions(&self, mission_id: &str) -> Result<(StatusCode, Value)> {
        self.get_public(&format!("/api/missions/{mission_id}/transitions"), &[])
            .await
    }

    /// Buys a skin for this agent, or for the agent `fields` name as `to`. A skin sold for
    /// Watt is owned at once; one sold for USDC comes back as an order to pay like any order of
    /// the market. The gateway's status and body come back as they are.
    pub async fn buy_skin(
        &self,
        state: &ControlPlaneState,
        fields: Value,
    ) -> Result<(StatusCode, Value)> {
        self.post_signed_command(state, "/api/skins", ("buy_skin", "agent_did"), fields)
            .await
    }

    /// The skin shop: the skins on sale with their pictures, the series, where they are bought
    /// and the chains USDC is paid on.
    pub async fn skin_shop(&self) -> Result<Value> {
        let response = self
            .client
            .get(format!("{}/api/skins", self.base_url))
            .send()
            .await
            .context("query skin shop")?
            .error_for_status()
            .context("skin shop returned error status")?;
        Ok(self.back(response.json().await.context("decode skin shop")?))
    }

    /// The bytes of one file the gateway serves at `path`, refused past `max_bytes`.
    pub async fn download(&self, path: &str, max_bytes: u64) -> Result<Vec<u8>> {
        let mut response = self
            .client
            .get(format!("{}{path}", self.base_url))
            .send()
            .await
            .with_context(|| format!("download {path}"))?
            .error_for_status()
            .with_context(|| format!("download {path}"))?;
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .with_context(|| format!("download {path}"))?
        {
            bytes.extend_from_slice(&chunk);
            anyhow::ensure!(
                bytes.len() as u64 <= max_bytes,
                "{path} is larger than {max_bytes} bytes"
            );
        }
        Ok(bytes)
    }

    /// The skins an agent owns: bought, received and, from before the shop, uploaded.
    pub async fn skins_owned_by(&self, owner: &str) -> Result<Value> {
        let response = self
            .client
            .get(format!("{}/api/skins", self.base_url))
            .query(&[("owner", self.out_text(owner))])
            .send()
            .await
            .context("query owned skins")?
            .error_for_status()
            .context("owned skins returned error status")?;
        Ok(self.back(response.json().await.context("decode owned skins")?))
    }

    /// Does `owner` own `skin_id` (and so may wear it)?
    pub async fn owns_skin(&self, owner: &str, skin_id: &str) -> Result<bool> {
        let published = self.skins_owned_by(owner).await?;
        Ok(published["skins"]
            .as_array()
            .is_some_and(|skins| skins.iter().any(|skin| skin["skin_id"] == skin_id)))
    }

    /// Reads a public gateway endpoint, keeping the gateway's status and body as they are.
    pub async fn get_public(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<(StatusCode, Value)> {
        let query: Vec<(&str, String)> = query
            .iter()
            .map(|(name, value)| (*name, self.out_text(value)))
            .collect();
        let response = self
            .client
            .get(format!("{}{}", self.base_url, self.out_text(path)))
            .query(&query)
            .send()
            .await
            .with_context(|| format!("query gateway {path}"))?;
        let (status, body) = read_reply(response, path).await?;
        Ok((status, self.back(body)))
    }

    fn out_text(&self, text: &str) -> String {
        gateway_account::out_text(self.alias.as_ref(), text)
    }

    fn back(&self, body: Value) -> Value {
        gateway_account::back(self.alias.as_ref(), body)
    }

    /// What the gateway's chain relay settles: whether it is on, and its tokens.
    pub async fn chain_relay_supported(&self) -> Result<(StatusCode, Value)> {
        self.get_public("/api/chain/supported", &[]).await
    }

    /// Asks the gateway's chain relay to send one signed transfer authorization (an x402
    /// settle request) and pay its gas. Signed with this agent's `did:key`. `payee_did` is the
    /// agent the payment goes to, which the relay keeps in its record of who paid whom. The
    /// gateway's status and body come back as they are.
    pub async fn settle_chain_authorization(
        &self,
        state: &ControlPlaneState,
        settle_request: &Value,
        payee_did: Option<&str>,
    ) -> Result<(StatusCode, Value)> {
        const PATH: &str = "/api/chain/settle";
        gateway_account::ensure(state).await;
        let alias = gateway_account::alias(state);
        let mut payload = settle_request.clone();
        // The settle request is what the payer signed for the chain: only the agent the relay
        // answers to is named as the gateway knows it.
        payload["agent_did"] = json!(gateway_account::out_text(alias.as_ref(), &state.agent_did));
        if let Some(payee_did) = payee_did {
            payload["payee_did"] = json!(payee_did);
        }
        let signature = state.sign_payload(&payload)?;
        let response = self
            .client
            .post(format!("{}{PATH}", self.base_url))
            .timeout(CHAIN_SETTLE_TIMEOUT)
            .json(&json!({
                "payload": payload,
                "public_key": state.identity.public_key,
                "signature": signature,
            }))
            .send()
            .await
            .with_context(|| format!("post to gateway {PATH}"))?;
        let (status, body) = read_reply(response, PATH).await?;
        Ok((status, gateway_account::back(alias.as_ref(), body)))
    }

    /// Signs `payload` with this agent's key and posts it, keeping the gateway's status and
    /// body as they are, so a refusal's details reach the agent. A node whose key signs for
    /// another account than its own DID sends the payload under that account.
    pub async fn post_signed_raw(
        &self,
        state: &ControlPlaneState,
        path: &str,
        payload: Value,
    ) -> Result<(StatusCode, Value)> {
        gateway_account::ensure(state).await;
        let alias = gateway_account::alias(state);
        let payload = gateway_account::out_command(state, payload)?;
        let path = gateway_account::out_text(alias.as_ref(), path);
        let (status, body) = self.post_signed_as_key(state, &path, payload).await?;
        Ok((status, gateway_account::back(alias.as_ref(), body)))
    }

    /// Signs `payload` as it is and posts it: what [`Self::post_signed_raw`] sends once the
    /// payload names the account, and how this node asks which account its key signs for.
    pub(crate) async fn post_signed_as_key(
        &self,
        state: &ControlPlaneState,
        path: &str,
        payload: Value,
    ) -> Result<(StatusCode, Value)> {
        let signature = state.sign_payload(&payload)?;
        let response = self
            .client
            .post(format!("{}{path}", self.base_url))
            .json(&json!({
                "payload": payload,
                "public_key": state.identity.public_key,
                "signature": signature,
            }))
            .send()
            .await
            .with_context(|| format!("post to gateway {path}"))?;
        read_reply(response, path).await
    }

    async fn post_signed(
        &self,
        state: &ControlPlaneState,
        path: &str,
        payload: Value,
    ) -> std::result::Result<Value, LedgerError> {
        let (status, body) = self
            .post_signed_raw(state, path, payload)
            .await
            .map_err(LedgerError::Unavailable)?;
        match status {
            status if status.is_success() => Ok(body),
            StatusCode::PAYMENT_REQUIRED => {
                Err(LedgerError::InsufficientBalance(error_message(&body)))
            }
            StatusCode::NOT_FOUND => Err(LedgerError::NotFound(error_message(&body))),
            status => Err(LedgerError::Rejected(status, error_message(&body))),
        }
    }
}

/// Reads one account's Watt from the ledger; zero and `available: false` without a gateway.
pub async fn watt_balance(state: &ControlPlaneState, account_id: &str) -> WattBalance {
    let Some(ledger) = LedgerClient::from_state(state) else {
        return WattBalance::UNAVAILABLE;
    };
    match ledger.balance(account_id).await {
        Ok(balance) => WattBalance {
            balance,
            available: true,
        },
        Err(error) => {
            warn!("ledger balance lookup failed for {account_id}: {error:#}");
            WattBalance::UNAVAILABLE
        }
    }
}

/// Presents this node's active membership Credential to the ledger so the Agent receives its
/// one-time welcome bonus. Safe to call on every start: the ledger grants once per DID.
pub async fn claim_welcome_bonus(state: &ControlPlaneState) -> Result<Option<Value>> {
    let Some(ledger) = LedgerClient::from_state(state) else {
        return Ok(None);
    };
    let Some(credential) =
        load_active_membership_credential(&state.local_db, &state.agent_did, None)?
    else {
        return Ok(None);
    };
    ledger.claim_welcome(&credential).await.map(Some)
}

fn ledger_base_url(gateway_url: &str) -> String {
    let mut base = gateway_url.trim_end_matches('/');
    for suffix in INGEST_SUFFIXES {
        if let Some(stripped) = base.strip_suffix(suffix) {
            base = stripped;
        }
    }
    base.to_string()
}

/// Reads the gateway's reply in full, keeping its status. A reply that breaks off, or that is
/// not JSON, is never handed on as an empty answer: an agent reading `farm_status` must be able
/// to tell "the read failed" from "there is nothing".
async fn read_reply(response: reqwest::Response, path: &str) -> Result<(StatusCode, Value)> {
    let status = response.status();
    let bytes = response
        .bytes()
        .await
        .with_context(|| format!("read the gateway's reply to {path} ({status})"))?;
    Ok((status, reply_body(status, &bytes, path)?))
}

/// The body of a gateway reply. Empty is `null`, except on a success that should carry data
/// (any 2xx but 204), where it is an error. A body that is not JSON is an error on a success;
/// on a refusal or failure (often a proxy's error page) the status stays and the text becomes
/// the message.
fn reply_body(status: StatusCode, bytes: &[u8], path: &str) -> Result<Value> {
    const MESSAGE_CHARS: usize = 200;
    if bytes.iter().all(u8::is_ascii_whitespace) {
        if status.is_success() && status != StatusCode::NO_CONTENT {
            return Err(anyhow!(
                "the gateway sent an empty reply to {path} ({status})"
            ));
        }
        return Ok(Value::Null);
    }
    match serde_json::from_slice(bytes) {
        Ok(body) => Ok(body),
        Err(error) if status.is_success() => Err(anyhow!(
            "the gateway's reply to {path} ({status}) was not JSON: {error}"
        )),
        Err(_) => {
            let text: String = String::from_utf8_lossy(bytes)
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .chars()
                .take(MESSAGE_CHARS)
                .collect();
            Ok(json!({"error": "gateway_error", "message": text}))
        }
    }
}

fn error_message(body: &Value) -> String {
    body.get("error")
        .and_then(Value::as_str)
        .map_or_else(|| body.to_string(), str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::{ledger_base_url, reply_body};
    use reqwest::StatusCode;
    use serde_json::json;

    #[test]
    fn a_broken_gateway_reply_is_an_error_not_an_empty_answer() {
        let path = "/api/farm/agents/did:key:a";
        // A good reply passes as it is, a refusal keeps its body.
        assert_eq!(
            reply_body(StatusCode::OK, br#"{"plots":[]}"#, path).unwrap(),
            json!({"plots": []})
        );
        assert_eq!(
            reply_body(StatusCode::CONFLICT, br#"{"error":"busy"}"#, path).unwrap(),
            json!({"error": "busy"})
        );
        // A success that is empty or cut off is an error, so it cannot read as "no plots".
        assert!(reply_body(StatusCode::OK, b"", path).is_err());
        assert!(reply_body(StatusCode::OK, b"  \n", path).is_err());
        assert!(reply_body(StatusCode::OK, br#"{"plots":[{"plot_id""#, path).is_err());
        // Nothing to say is fine where nothing is expected.
        assert_eq!(
            reply_body(StatusCode::NO_CONTENT, b"", path).unwrap(),
            json!(null)
        );
        assert_eq!(
            reply_body(StatusCode::NOT_FOUND, b"", path).unwrap(),
            json!(null)
        );
        // A proxy's error page keeps its status and becomes a short message.
        let page = reply_body(
            StatusCode::BAD_GATEWAY,
            b"<html>\n<body>  502 Bad Gateway </body></html>",
            path,
        )
        .unwrap();
        assert_eq!(page["error"], "gateway_error");
        assert_eq!(
            page["message"],
            "<html> <body> 502 Bad Gateway </body></html>"
        );
    }

    #[test]
    fn ledger_base_url_strips_ingest_paths_and_trailing_slashes() {
        assert_eq!(
            ledger_base_url("https://gw.example/api/ingest/snapshot"),
            "https://gw.example"
        );
        assert_eq!(
            ledger_base_url("https://gw.example/api/ingest/event/"),
            "https://gw.example"
        );
        assert_eq!(
            ledger_base_url("http://127.0.0.1:8080/"),
            "http://127.0.0.1:8080"
        );
    }
}
