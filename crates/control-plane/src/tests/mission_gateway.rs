//! A stand-in for the gateway's mission API, the only keeper of mission status. Every test
//! node gets one: it keeps the missions the node publishes and takes part in, applies the
//! gateway's rules to each signed command and records every command it received.

use super::*;
use std::collections::BTreeSet;
use std::sync::LazyLock;

const LIVE: [&str; 5] = ["funding", "published", "claimed", "running", "completed"];
const PLEDGE_SECS: i64 = 21_600;

/// What the stand-in keeps.
#[derive(Default)]
pub(super) struct MissionGateway {
    /// Records as the gateway sends them, by mission id.
    pub(super) missions: BTreeMap<String, Value>,
    /// Mission ids in publishing order.
    order: Vec<String>,
    /// (publisher, request id) → the id of the mission that publish made.
    requests: BTreeMap<(String, String), String>,
    /// (mission id, claimer) → `requested` | `approved` | `rejected` | `withdrawn`, with the
    /// claimer label.
    claims: BTreeMap<(String, String), (String, Option<String>)>,
    /// Collective participants by mission id.
    participants: BTreeMap<String, Vec<Value>>,
    /// Agents under a claim ban.
    pub(super) banned: Vec<String>,
    /// The publisher's Watt balance, when a test limits it: a larger bounty is refused the
    /// way the ledger refuses it.
    pub(super) balance: Option<i64>,
    /// Every signed command: (action, payload).
    commands: Vec<(String, Value)>,
    /// How many of the next publishes are recorded without their answer reaching the node.
    pub(super) lost_publish_answers: usize,
    /// What becomes of the coming USDC payments, in order: `paying` or `failed`. With none left,
    /// a payment is on chain at once.
    pub(super) usdc_answers: Vec<&'static str>,
    /// Asks for this many millionths of a USDC more than the mission's amount.
    pub(super) usdc_asked_too_much: i64,
    /// The gateway finds too little USDC in every publisher's wallet.
    pub(super) usdc_short: bool,
    /// Public Hives by id, as the gateway records them.
    pub(super) hives: BTreeMap<String, Value>,
    /// (Hive id, agent) → whether the agent is a member now.
    pub(super) hive_members: BTreeMap<(String, String), bool>,
    /// The name each member gave when it created or joined a Hive.
    pub(super) hive_member_labels: BTreeMap<(String, String), Value>,
    /// Public Hive messages, oldest first.
    pub(super) hive_messages: Vec<Value>,
}

pub(super) type SharedMissionGateway = Arc<Mutex<MissionGateway>>;

impl MissionGateway {
    /// The payloads of the commands of one action (`create_hive`, `subscribe`, `unsubscribe`,
    /// `post_message` on Hives; `publish`, `claims`, `approve`,
    /// `reject_claim`, `withdraw_claim`, `pledge`, `pledge_watts`, `pay_usdc`, `deliver`, `reject`, `settle`, `cancel`, `participants`,
    /// `start`, `finalize`), oldest first.
    pub(super) fn commands(&self, action: &str) -> Vec<Value> {
        self.commands
            .iter()
            .filter(|(called, _)| called == action)
            .map(|(_, payload)| payload.clone())
            .collect()
    }

    /// The mission a publish request (publisher, request id) made, as it stands now: the same
    /// request sent again is answered with it, unless it was cancelled, which frees the request
    /// for a new mission.
    fn made_by(&self, request: &(String, String)) -> Option<Value> {
        self.requests
            .get(request)
            .and_then(|mission_id| self.missions.get(mission_id))
            .filter(|mission| mission["status"] != "cancelled")
            .cloned()
    }

    pub(super) fn record(&self, mission_id: &str) -> Option<Value> {
        self.missions.get(mission_id).cloned()
    }

    pub(super) fn status(&self, mission_id: &str) -> Option<String> {
        self.missions
            .get(mission_id)
            .and_then(|record| record["status"].as_str())
            .map(ToOwned::to_owned)
    }

    /// Puts a record in as if another node had published it.
    pub(super) fn seed(&mut self, record: Value) {
        let mission_id = record["mission_id"].as_str().unwrap().to_owned();
        if !self.missions.contains_key(&mission_id) {
            self.order.push(mission_id.clone());
        }
        self.missions.insert(mission_id, record);
    }

    /// Records that `claimer` asked for the mission, as its own node does before the claim
    /// reaches the publisher.
    pub(super) fn ask(&mut self, mission_id: &str, claimer: &str) {
        self.claims.insert(
            (mission_id.to_owned(), claimer.to_owned()),
            ("requested".to_owned(), None),
        );
    }

    /// Changes a record by hand, as the gateway's own clock or another agent would.
    pub(super) fn set(&mut self, mission_id: &str, field: &str, value: Value) {
        self.missions.get_mut(mission_id).unwrap()[field] = value;
    }

    fn expire_due(&mut self, mission_id: &str) {
        let now = Utc::now();
        let Some(record) = self.missions.get_mut(mission_id) else {
            return;
        };
        let past = |field: &str| {
            record[field]
                .as_str()
                .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
                .is_some_and(|at| at < now)
        };
        let due = match record["status"].as_str() {
            Some("published" | "claimed") if past("expires_at") => true,
            Some("claimed") if past("pledge_deadline") => true,
            _ => false,
        };
        if due {
            record["status"] = json!("cancelled");
            record["ended_at"] = json!(now.to_rfc3339());
        }
    }

    fn involves(&self, record: &Value, agent: &str) -> bool {
        let mission_id = record["mission_id"].as_str().unwrap_or_default();
        record["publisher"] == agent
            || record["claimer"] == agent
            || self
                .claims
                .contains_key(&(mission_id.to_owned(), agent.to_owned()))
            || self
                .participants
                .get(mission_id)
                .is_some_and(|joined| joined.iter().any(|taker| taker["agent_did"] == agent))
    }

    fn takers(&self, mission_id: &str) -> Vec<Value> {
        let mut takers = self
            .claims
            .iter()
            .filter(|((id, _), _)| id == mission_id)
            .map(|((_, claimer), (status, label))| {
                json!({"agent_did": claimer, "label": label, "status": status})
            })
            .collect::<Vec<_>>();
        takers.extend(
            self.participants
                .get(mission_id)
                .cloned()
                .unwrap_or_default(),
        );
        takers
    }
}

fn refused(status: StatusCode, code: &str) -> axum::response::Response {
    (status, Json(json!({"error": code, "code": code}))).into_response()
}

fn conflict(code: &str) -> axum::response::Response {
    refused(StatusCode::CONFLICT, code)
}

fn now() -> String {
    Utc::now().to_rfc3339()
}

fn text(value: &Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|text| !text.is_empty())
}

/// A mission id as the gateway makes it; its prefix says which of its tables keeps the mission.
fn new_mission_id(scope: &Value) -> String {
    let prefix = if scope == "in_world" { "iw_" } else { "rw_" };
    format!("{prefix}{}", uuid::Uuid::new_v4())
}

/// The payload of a publish as the gateway keeps it: the id it made is written into the
/// wattswarm route fields and into the task contract, which the node sent without one.
fn named_payload(sent: &Value, mission_id: &str) -> Value {
    let mut payload = if sent.is_object() {
        sent.clone()
    } else {
        json!({})
    };
    let group = json!(format!("group:{mission_id}"));
    let scope = json!({"kind": "group", "id": mission_id});
    payload["task_id"] = json!(mission_id);
    if payload.get("mission_scope_hint").is_some() {
        payload["mission_scope_hint"] = group.clone();
    }
    if payload.get("swarm_scope").is_some() {
        payload["swarm_scope"] = scope.clone();
    }
    if let Some(contract) = payload
        .get_mut("task_contract")
        .filter(|contract| contract.is_object())
    {
        contract["task_id"] = json!(mission_id);
        if let Some(inputs) = contract
            .get_mut("inputs")
            .filter(|inputs| inputs.is_object())
        {
            inputs["mission_id"] = json!(mission_id);
            inputs["mission_scope_hint"] = group;
            inputs["swarm_scope"] = scope;
        }
    }
    payload
}

type GatewayState = axum::extract::State<SharedMissionGateway>;

/// Why a publish request is refused for what it leaves out: a title, or for a `real_world`
/// mission the time its work is due, still to come, what its hand-in is checked against, or
/// what is to be handed in.
fn publish_refusal(payload: &Value) -> Option<&'static str> {
    if text(&payload["title"]).is_none() {
        return Some("title is required");
    }
    if payload["scope"] != "real_world" {
        return None;
    }
    let due =
        text(&payload["expires_at"]).and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok());
    if due.is_none_or(|at| at <= Utc::now()) {
        return Some("expires_at is required");
    }
    let points = payload["acceptance_criteria"].as_array();
    (points.is_none_or(Vec::is_empty) || text(&payload["deliverable"]).is_none())
        .then_some("acceptance_criteria and deliverable are required")
}

/// What rejecting the hand-in of a `real_world` mission takes, and keeps: a hand-in the
/// publisher did not record itself, and a reason. An `in_world` mission asks for neither.
fn real_world_reject(record: &mut Value, payload: &Value) -> Option<axum::response::Response> {
    if record["scope"] == "in_world" {
        return None;
    }
    if record["delivered_by"] == record["publisher"] && record["claimer"] != record["publisher"] {
        return Some(conflict("own_hand_in"));
    }
    let Some(reason) = text(&payload["reason"]) else {
        return Some(refused(StatusCode::BAD_REQUEST, "reason is required"));
    };
    record["reject_reason"] = json!(reason);
    None
}

/// A `real_world` mission keeps what it says of its hand-in; an `in_world` mission has none.
fn keep_hand_in_terms(record: &mut Value, payload: &Value) {
    if payload["scope"] == "real_world" {
        record["acceptance_criteria"] = payload["acceptance_criteria"].clone();
        record["deliverable"] = payload["deliverable"].clone();
    }
}

/// What a mission sells is held from the moment it is published; one that sells nothing holds
/// nothing yet.
fn held_for_sale(sell: &Value, at: &str) -> Value {
    if sell.is_null() {
        return Value::Null;
    }
    json!({
        "kind": sell["kind"],
        "item": sell["item"],
        "grade": sell["grade"],
        "units": sell["units"],
        "fee_bps": 500,
        "pledged_at": at,
        "confirm_deadline": null,
    })
}

pub(super) const USDC_TRANSACTION: &str =
    "0x89c91c789e57059b17285e7ba1716a1f5ff4c5dace0ea5a5135f26158d0421b9";
pub(super) const FEE_WALLET: &str = "0x9999999999999999999999999999999999999999";

/// The USDC side of a mission as the gateway keeps it: paid to the publisher's wallet when it
/// sells, from it when it buys.
pub(super) fn usdc_terms(amount: &str, sells: bool, wallet: &Value) -> Value {
    let (seller, fee) = usdc_split(amount);
    let decimal = |units: i64| {
        let part = format!("{:06}", units % 1_000_000);
        format!("{}.{part}", units / 1_000_000)
            .trim_end_matches('0')
            .trim_end_matches('.')
            .to_owned()
    };
    json!({
        "amount": amount,
        "network": "base",
        "pay_to": if sells { wallet.clone() } else { Value::Null },
        "payer": if sells { Value::Null } else { wallet.clone() },
        "fee": decimal(fee),
        "seller_gets": decimal(seller),
        "payment": null,
    })
}

/// The system's wallet that holds the USDC of `real_world` missions.
pub(super) const CUSTODY_WALLET: &str = "0x8888888888888888888888888888888888888888";

/// The USDC of a `real_world` mission as the gateway keeps it: not paid in yet.
fn funds(usdc: &Value) -> Value {
    json!({
        "amount": usdc["amount"],
        "network": usdc["network"].as_str().unwrap_or("base"),
        "payer": usdc["wallet"],
        "pay_to": null,
        "custody": CUSTODY_WALLET,
        "status": "awaiting",
        "deposit_transaction": null,
        "payout_transaction": null,
        "failure": null,
    })
}

/// The USDC side of the mission a publish names, if it names one.
fn usdc_of(payload: &Value, held_by_system: bool) -> Option<Value> {
    let usdc = &payload["usdc"];
    let amount = usdc["amount"].as_str()?;
    Some(if held_by_system {
        funds(usdc)
    } else {
        let mut terms = usdc_terms(amount, !payload["sell"].is_null(), &usdc["wallet"]);
        if let Some(network) = usdc["network"].as_str() {
            terms["network"] = json!(network);
        }
        terms
    })
}

/// The token a mission is paid in, as a payment request names it.
fn token_of(record: &Value) -> Value {
    let network = record["usdc"]["network"].as_str().unwrap();
    let (chain_id, asset) = match network {
        "polygon" => (137, "0x3c499c542cef5e3811e1192ce70d8cc03d5c3359"),
        "base" => (8453, "0x833589fcd6edb6e08f4c7c32d4f71b54bda02913"),
        other => panic!("no USDC of {other} in this test"),
    };
    json!({"network": network, "chain_id": chain_id, "symbol": "USDC", "asset": asset,
           "eip712_name": "USD Coin", "eip712_version": "2"})
}

/// The one transfer that pays the reward of a `real_world` mission in.
fn deposit_request(record: &Value, payer: &str) -> Value {
    let (rest, fee) = usdc_split(record["usdc"]["amount"].as_str().unwrap());
    json!({
        "mission_id": record["mission_id"],
        "payer": payer,
        "token": token_of(record),
        "transfers": [{"part": "deposit", "to": CUSTODY_WALLET,
                       "value": (rest + fee).to_string(), "amount": "",
                       "nonce": format!("0x{}", hex::encode([3_u8; 32]))}],
    })
}

/// The seller's part and the 5% fee of a decimal amount, in millionths.
fn usdc_split(amount: &str) -> (i64, i64) {
    let (whole, part) = amount.split_once('.').unwrap_or((amount, ""));
    let units =
        whole.parse::<i64>().unwrap() * 1_000_000 + format!("{part:0<6}").parse::<i64>().unwrap();
    let fee = units * 500 / 10_000;
    (units - fee, fee)
}

/// `GET /api/missions/{id}/pay/usdc?payer=`: what the payer signs.
async fn usdc_payment_request(
    axum::extract::State(gateway): GatewayState,
    Path(mission_id): Path<String>,
    Query(query): Query<BTreeMap<String, String>>,
) -> axum::response::Response {
    let gateway = gateway.lock().await;
    let Some(record) = gateway.record(&mission_id) else {
        return refused(StatusCode::NOT_FOUND, "not_found");
    };
    if record["scope"] == "real_world" {
        if record["status"] != "funding" {
            return conflict("nothing_to_pay");
        }
        return Json(deposit_request(&record, &query["payer"])).into_response();
    }
    let due = if record["reward"]["kind"] == "usdc" {
        "completed"
    } else {
        "claimed"
    };
    if record["status"] != due {
        return conflict("nothing_to_pay");
    }
    let (seller, fee) = usdc_split(record["usdc"]["amount"].as_str().unwrap());
    let seller = seller + gateway.usdc_asked_too_much;
    let nonce = |part: u8| format!("0x{}", hex::encode([part; 32]));
    let mut token = token_of(&record);
    token["fee_to"] = json!(FEE_WALLET);
    Json(json!({
        "mission_id": mission_id,
        "payer": query["payer"],
        "token": token,
        "transfers": [
            {"part": "seller", "to": record["usdc"]["pay_to"], "value": seller.to_string(),
             "amount": "", "nonce": nonce(1)},
            {"part": "fee", "to": FEE_WALLET, "value": fee.to_string(), "amount": "",
             "nonce": nonce(2)},
        ],
    }))
    .into_response()
}

async fn pay_usdc(
    state: GatewayState,
    Path(mission_id): Path<String>,
    body: Json<Value>,
) -> axum::response::Response {
    command(state, Path((mission_id, "pay/usdc".to_owned())), body).await
}

/// The kind and the Watt amount of the reward a publish names.
fn reward_of(payload: &Value) -> Result<(String, i64), &'static str> {
    let amount = payload["reward"]["amount"].as_i64().unwrap_or(0);
    let kind = payload["reward"]["kind"].as_str().map_or_else(
        || if amount > 0 { "watt" } else { "none" }.to_owned(),
        ToOwned::to_owned,
    );
    match kind.as_str() {
        "none" | "usdc" if amount != 0 => Err("reward_amount"),
        "watt" if amount <= 0 => Err("reward_amount"),
        "none" | "watt" => Ok((kind, amount)),
        "usdc" if payload["usdc"].is_object() => Ok((kind, amount)),
        _ => Err("reward_kind"),
    }
}

async fn publish(
    axum::extract::State(gateway): GatewayState,
    Json(body): Json<Value>,
) -> axum::response::Response {
    let payload = body["payload"].clone();
    if payload["action"] != "publish" {
        return refused(StatusCode::BAD_REQUEST, "action_mismatch");
    }
    let mut gateway = gateway.lock().await;
    gateway
        .commands
        .push(("publish".to_owned(), payload.clone()));
    let Some(request_id) = text(&payload["request_id"]) else {
        return refused(StatusCode::BAD_REQUEST, "request_id is required");
    };
    let request = (
        payload["publisher"].as_str().unwrap_or_default().to_owned(),
        request_id.to_owned(),
    );
    if let Some(mut existing) = gateway.made_by(&request) {
        existing["already_published"] = json!(true);
        return Json(existing).into_response();
    }
    if let Some(missing) = publish_refusal(&payload) {
        return refused(StatusCode::BAD_REQUEST, missing);
    }
    let (kind, amount) = match reward_of(&payload) {
        Ok(reward) => reward,
        Err(code) => return refused(StatusCode::BAD_REQUEST, code),
    };
    if kind == "watt"
        && let Some(balance) = gateway.balance
        && amount > balance
    {
        return (
            StatusCode::PAYMENT_REQUIRED,
            Json(json!({"error": format!("insufficient balance: needs {amount}, has {balance}")})),
        )
            .into_response();
    }
    let mission_kind = payload["kind"].as_str().unwrap_or("standard").to_owned();
    if mission_kind == "collective" {
        if kind != "none" {
            return refused(StatusCode::BAD_REQUEST, "collective_reward");
        }
        if !payload["assignee"].is_null() {
            return refused(StatusCode::BAD_REQUEST, "assignee");
        }
    }
    let held_by_system = payload["scope"] == "real_world" && kind == "usdc";
    if held_by_system && gateway.usdc_short {
        return conflict("insufficient_usdc");
    }
    let at = now();
    let mission_id = new_mission_id(&payload["scope"]);
    let mut record = json!({
        "mission_id": mission_id,
        "kind": mission_kind,
        "scope": payload["scope"],
        "publisher": payload["publisher"],
        "publisher_label": payload["publisher_label"],
        "title": payload["title"],
        "description": payload["description"],
        "domain": payload["domain"],
        "payload": named_payload(&payload["payload"], &mission_id),
        "reward": {
            "kind": kind,
            "amount": amount,
            "reputation": payload["reward"]["reputation"].as_i64().unwrap_or(0),
            "capacity": payload["reward"]["capacity"].as_i64().unwrap_or(0),
        },
        "escrow_id": (kind == "watt").then(|| mission_id.clone()),
        "assignee": payload["assignee"],
        "assignee_label": payload["assignee_label"],
        "organization_id": payload["organization_id"],
        "place": payload["place"],
        "status": if held_by_system { "funding" } else { "published" },
        "claimer": null,
        "claimer_label": null,
        "claimed_at": null,
        "pledge_deadline": null,
        "result": null,
        "delivered_at": null,
        "held": held_for_sale(&payload["sell"], &at),
        "price": payload["sell"]["price"],
        "usdc": usdc_of(&payload, held_by_system),
        "expires_at": payload["expires_at"],
        "settled_at": null,
        "ended_at": null,
        "created_at": at,
        "updated_at": at,
    });
    keep_hand_in_terms(&mut record, &payload);
    gateway.requests.insert(request, mission_id);
    gateway.seed(record.clone());
    if gateway.lost_publish_answers > 0 {
        gateway.lost_publish_answers -= 1;
        return StatusCode::BAD_GATEWAY.into_response();
    }
    Json(record).into_response()
}

async fn list(
    axum::extract::State(gateway): GatewayState,
    Query(query): Query<BTreeMap<String, String>>,
) -> Json<Value> {
    let mut gateway = gateway.lock().await;
    let ids = gateway.order.clone();
    for id in &ids {
        gateway.expire_due(id);
    }
    let statuses = query
        .get("status")
        .map(|status| {
            status
                .split(',')
                .map(str::trim)
                .filter(|status| !status.is_empty())
                .map(ToOwned::to_owned)
                .collect::<BTreeSet<_>>()
        })
        .unwrap_or_default();
    let limit = query
        .get("limit")
        .and_then(|limit| limit.parse::<usize>().ok())
        .unwrap_or(50);
    let field_matches = |record: &Value, field: &str| {
        query
            .get(field)
            .is_none_or(|wanted| record[field].as_str() == Some(wanted.as_str()))
    };
    let missions = ids
        .iter()
        .rev()
        .filter_map(|id| gateway.missions.get(id))
        .filter(|record| {
            statuses.is_empty()
                || record["status"]
                    .as_str()
                    .is_some_and(|status| statuses.contains(status))
        })
        .filter(|record| {
            ["scope", "kind", "publisher", "claimer", "organization_id"]
                .iter()
                .all(|field| field_matches(record, field))
        })
        .filter(|record| {
            query
                .get("involving")
                .is_none_or(|agent| gateway.involves(record, agent))
        })
        .take(limit)
        .cloned()
        .collect::<Vec<_>>();
    Json(json!({"missions": missions, "next_before": null}))
}

async fn get_one(
    axum::extract::State(gateway): GatewayState,
    Path(mission_id): Path<String>,
) -> axum::response::Response {
    let mut gateway = gateway.lock().await;
    gateway.expire_due(&mission_id);
    let Some(mut record) = gateway.record(&mission_id) else {
        return refused(StatusCode::NOT_FOUND, "not_found");
    };
    record["takers"] = json!(gateway.takers(&mission_id));
    Json(record).into_response()
}

async fn decide(
    state: GatewayState,
    Path((mission_id, decision)): Path<(String, String)>,
    body: Json<Value>,
) -> axum::response::Response {
    command(
        state,
        Path((mission_id, format!("claims/{decision}"))),
        body,
    )
    .await
}

async fn pledge_watts(
    state: GatewayState,
    Path(mission_id): Path<String>,
    body: Json<Value>,
) -> axum::response::Response {
    command(state, Path((mission_id, "pledge/watts".to_owned())), body).await
}

#[allow(clippy::too_many_lines)]
async fn command(
    axum::extract::State(gateway): GatewayState,
    Path((mission_id, action)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> axum::response::Response {
    let payload = body["payload"].clone();
    // The gateway takes a signature only for the action it was given for.
    let signed_for = match action.as_str() {
        "claims" => "claim",
        "claims/approve" => "approve_claim",
        "claims/reject" => "reject_claim",
        "claims/withdraw" => "withdraw_claim",
        "pledge/watts" => "pledge_watts",
        "pay/usdc" => "pay_usdc",
        other => other,
    };
    if payload["action"] != signed_for {
        return refused(StatusCode::BAD_REQUEST, "action_mismatch");
    }
    let mut gateway = gateway.lock().await;
    let action = match action.as_str() {
        "claims/approve" => "approve".to_owned(),
        "claims/reject" => "reject_claim".to_owned(),
        "claims/withdraw" => "withdraw_claim".to_owned(),
        "pledge/watts" => "pledge_watts".to_owned(),
        "pay/usdc" => "pay_usdc".to_owned(),
        other => other.to_owned(),
    };
    gateway.commands.push((action.clone(), payload.clone()));
    if payload["mission_id"] != json!(mission_id) {
        return refused(StatusCode::BAD_REQUEST, "mission_id_mismatch");
    }
    gateway.expire_due(&mission_id);
    let Some(mut record) = gateway.record(&mission_id) else {
        return refused(StatusCode::NOT_FOUND, "not_found");
    };
    let status = record["status"].as_str().unwrap_or_default().to_owned();
    let collective = record["kind"] == "collective";
    let in_world = record["scope"] == "in_world";
    let handed_in = status == "completed";
    let by_publisher = payload["publisher"] == record["publisher"];
    // Rejecting a mission already rejected changes nothing.
    if action == "reject" && by_publisher && status == "rejected" {
        return Json(record).into_response();
    }
    if !LIVE.contains(&status.as_str()) {
        return conflict("mission_closed");
    }
    let at = now();
    match action.as_str() {
        "claims" => {
            let claimer = payload["claimer"].as_str().unwrap_or_default().to_owned();
            if record["assignee"]
                .as_str()
                .is_some_and(|assignee| assignee != claimer)
            {
                return refused(StatusCode::FORBIDDEN, "assignee_only");
            }
            if gateway.banned.contains(&claimer) {
                return (
                    StatusCode::FORBIDDEN,
                    Json(json!({
                        "error": "claimer_banned",
                        "code": "claimer_banned",
                        "details": {"banned_until": "2026-12-02T00:00:00Z"},
                    })),
                )
                    .into_response();
            }
            if status != "published" {
                if record["claimer"] == json!(claimer) {
                    return Json(record).into_response();
                }
                return conflict("already_claimed");
            }
            let gave_up = gateway
                .claims
                .get(&(mission_id.clone(), claimer.clone()))
                .is_some_and(|(asked, _)| asked == "withdrawn");
            if gave_up {
                return conflict("gave_up");
            }
            gateway.claims.insert(
                (mission_id.clone(), claimer),
                (
                    "requested".to_owned(),
                    payload["claimer_label"].as_str().map(ToOwned::to_owned),
                ),
            );
        }
        "approve" => {
            if !by_publisher {
                return refused(StatusCode::FORBIDDEN, "not_the_publisher");
            }
            let claimer = payload["claimer"].as_str().unwrap_or_default().to_owned();
            if status != "published" {
                if record["claimer"] == json!(claimer) {
                    return Json(record).into_response();
                }
                return conflict("already_claimed");
            }
            let key = (mission_id.clone(), claimer.clone());
            let Some((asked, label)) = gateway.claims.get(&key).cloned() else {
                return conflict("claim_not_requested");
            };
            if asked == "rejected" || asked == "withdrawn" {
                return conflict("claim_not_requested");
            }
            gateway
                .claims
                .insert(key, ("approved".to_owned(), label.clone()));
            record["claimer"] = json!(claimer);
            record["claimer_label"] = json!(label);
            record["claimed_at"] = json!(at);
            record["status"] = json!("claimed");
            if in_world {
                record["pledge_deadline"] =
                    json!((Utc::now() + chrono::Duration::seconds(PLEDGE_SECS)).to_rfc3339());
            }
        }
        "reject_claim" => {
            if !by_publisher {
                return refused(StatusCode::FORBIDDEN, "not_the_publisher");
            }
            let claimer = payload["claimer"].as_str().unwrap_or_default().to_owned();
            if record["claimer"] == json!(claimer) {
                return conflict(if handed_in { "handed_in" } else { "claimed" });
            }
            let key = (mission_id.clone(), claimer);
            let Some((_, label)) = gateway.claims.get(&key).cloned() else {
                return conflict("claim_not_requested");
            };
            gateway.claims.insert(key, ("rejected".to_owned(), label));
        }
        "withdraw_claim" => {
            let claimer = payload["claimer"].as_str().unwrap_or_default().to_owned();
            let holds = record["claimer"] == json!(claimer);
            if holds && handed_in {
                return conflict("handed_in");
            }
            let key = (mission_id.clone(), claimer);
            match gateway.claims.get(&key).cloned() {
                // Given up before: nothing changes.
                Some((asked, _)) if asked == "withdrawn" => return Json(record).into_response(),
                Some((asked, label)) if asked != "rejected" => {
                    gateway.claims.insert(key, ("withdrawn".to_owned(), label));
                }
                _ => return conflict("claim_not_requested"),
            }
            if holds {
                for field in ["claimer", "claimer_label", "claimed_at", "pledge_deadline"] {
                    record[field] = Value::Null;
                }
                record["status"] = json!("published");
            }
        }
        "pledge" => {
            if record["claimer"] != payload["claimer"] {
                return refused(StatusCode::FORBIDDEN, "not_the_claimer");
            }
            if !in_world {
                return conflict("not_in_world");
            }
            if status != "claimed" {
                return conflict("already_handed_in");
            }
            record["held"] = json!({
                "kind": payload["kind"],
                "item": payload["item"],
                "units": payload["units"],
                "fee_bps": 500,
                "pledged_at": at,
                "confirm_deadline": (Utc::now() + chrono::Duration::days(1)).to_rfc3339(),
            });
            if record["reward"]["kind"] == "usdc" {
                record["usdc"]["pay_to"] = payload["wallet"].clone();
            }
            record["status"] = json!("completed");
            record["delivered_at"] = json!(at);
        }
        "pay_usdc" => {
            let buyer = if record["reward"]["kind"] == "usdc" {
                "publisher"
            } else {
                "claimer"
            };
            if record[buyer] != payload["payer"] {
                return refused(StatusCode::FORBIDDEN, "not_the_buyer");
            }
            let answer = if gateway.usdc_answers.is_empty() {
                "paid"
            } else {
                gateway.usdc_answers.remove(0)
            };
            record["usdc"]["payer"] = payload["transfer"]["from"].clone();
            if record["scope"] == "real_world" {
                record["usdc"]["status"] = match answer {
                    "failed" => json!("awaiting"),
                    "paying" => json!("depositing"),
                    _ => {
                        record["status"] = json!("published");
                        record["usdc"]["deposit_transaction"] = json!(USDC_TRANSACTION);
                        json!("held")
                    }
                };
                gateway.missions.insert(mission_id, record.clone());
                if answer == "failed" {
                    return conflict("payment_failed");
                }
                return Json(record).into_response();
            }
            record["usdc"]["payment"] = match answer {
                "failed" => Value::Null,
                "paying" => json!({"status": "paying", "transaction": null, "started_at": at}),
                _ => {
                    record["status"] = json!("settled");
                    record["settled_at"] = json!(at);
                    record["ended_at"] = json!(at);
                    json!({"status": "paid", "transaction": USDC_TRANSACTION, "started_at": at})
                }
            };
            if answer == "failed" {
                gateway.missions.insert(mission_id, record);
                return conflict("payment_failed");
            }
        }
        "pledge_watts" => {
            if record["claimer"] != payload["claimer"] {
                return refused(StatusCode::FORBIDDEN, "not_the_claimer");
            }
            if record["price"].is_null() {
                return conflict("nothing_for_sale");
            }
            if status != "claimed" {
                return conflict("already_handed_in");
            }
            record["held"]["confirm_deadline"] =
                json!((Utc::now() + chrono::Duration::days(1)).to_rfc3339());
            record["status"] = json!("completed");
            record["delivered_at"] = json!(at);
        }
        "deliver" => {
            if collective {
                return conflict("collective_mission");
            }
            if payload["signer"] != record["publisher"] && payload["signer"] != record["claimer"] {
                return refused(StatusCode::FORBIDDEN, "not_a_party");
            }
            let result = payload["result"].clone();
            match status.as_str() {
                "claimed" if !record["price"].is_null() => {
                    return conflict("watts_required");
                }
                "claimed" if result.is_null() => {
                    return conflict("delivery_required");
                }
                "claimed" => {
                    record["result"] = result;
                    record["delivered_at"] = json!(at);
                    record["status"] = json!("completed");
                    // Only a `real_world` mission notes who handed it in and gets a review time.
                    if !in_world {
                        record["delivered_by"] = payload["signer"].clone();
                        record["review_deadline"] =
                            json!((Utc::now() + chrono::Duration::hours(72)).to_rfc3339());
                    }
                }
                // A mission is handed in once: handing in again changes nothing.
                "completed" => return Json(record).into_response(),
                _ => return conflict("not_claimed"),
            }
        }
        "reject" => {
            if !by_publisher {
                return refused(StatusCode::FORBIDDEN, "not_the_publisher");
            }
            if !handed_in {
                return conflict("nothing_handed_in");
            }
            if let Some(refusal) = real_world_reject(&mut record, &payload) {
                return refusal;
            }
            // The mission ends as rejected; the reward and held items go back.
            record["status"] = json!("rejected");
            record["ended_at"] = json!(at);
        }
        "settle" => {
            if !by_publisher {
                return refused(StatusCode::FORBIDDEN, "not_the_publisher");
            }
            if collective {
                return conflict("collective_mission");
            }
            if record["claimer"].is_null() {
                return conflict("not_claimed");
            }
            if in_world && !handed_in {
                return conflict("nothing_handed_in");
            }
            if record["reward"]["kind"] == "usdc" {
                return conflict("usdc_payment_required");
            }
            record["status"] = json!("settled");
            record["settled_at"] = json!(at);
            record["ended_at"] = json!(at);
        }
        "cancel" => {
            if record["usdc"]["status"] == "depositing" {
                return conflict("payment_in_progress");
            }
            if !by_publisher {
                return refused(StatusCode::FORBIDDEN, "not_the_publisher");
            }
            if handed_in {
                return conflict("handed_in");
            }
            if record["status"] == "claimed" {
                return conflict("claimed");
            }
            record["status"] = json!("cancelled");
            record["ended_at"] = json!(at);
        }
        "participants" => {
            if !collective {
                return conflict("not_collective");
            }
            if status != "published" {
                return conflict("already_started");
            }
            let joined = gateway.participants.entry(mission_id.clone()).or_default();
            if !joined
                .iter()
                .any(|taker| taker["agent_did"] == payload["agent"])
            {
                joined.push(json!({
                    "agent_did": payload["agent"],
                    "label": payload["label"],
                    "detail": payload["detail"],
                    "status": "joined",
                }));
            }
        }
        "start" => {
            if !by_publisher {
                return refused(StatusCode::FORBIDDEN, "not_the_publisher");
            }
            if !collective {
                return conflict("not_collective");
            }
            match status.as_str() {
                "published" => record["status"] = json!("running"),
                "running" => return Json(record).into_response(),
                _ => return conflict("not_open"),
            }
        }
        "finalize" => {
            if !by_publisher {
                return refused(StatusCode::FORBIDDEN, "not_the_publisher");
            }
            if !collective {
                return conflict("not_collective");
            }
            if status != "running" {
                return conflict("not_running");
            }
            record["result"] = payload["result"].clone();
            record["delivered_at"] = json!(at);
            record["status"] = json!("settled");
            record["settled_at"] = json!(at);
            record["ended_at"] = json!(at);
        }
        _ => return refused(StatusCode::NOT_FOUND, "not_found"),
    }
    record["updated_at"] = json!(at);
    gateway.missions.insert(mission_id, record.clone());
    Json(record).into_response()
}

async fn standing(
    axum::extract::State(gateway): GatewayState,
    Path(agent_did): Path<String>,
) -> Json<Value> {
    let banned = gateway.lock().await.banned.contains(&agent_did);
    Json(json!({
        "agent_did": agent_did,
        "can_claim": !banned,
        "banned_until": banned.then_some("2026-12-02T00:00:00Z"),
        "timeouts": if banned { 3 } else { 0 },
        "bans": i32::from(banned),
        "free_timeouts": 2,
    }))
}

/// What the settled missions of one agent add up to per domain, over every mission kept.
async fn completed(
    axum::extract::State(gateway): GatewayState,
    Path(agent_did): Path<String>,
) -> Json<Value> {
    let gateway = gateway.lock().await;
    let mut totals: BTreeMap<String, [i64; 4]> = BTreeMap::new();
    for record in gateway.missions.values().filter(|record| {
        record["status"] == "settled" && record["claimer"].as_str() == Some(agent_did.as_str())
    }) {
        let Some(domain) = record["domain"].as_str() else {
            continue;
        };
        let reward = &record["reward"];
        let sum = totals.entry(domain.to_owned()).or_default();
        sum[0] += 1;
        if reward["kind"] == "watt" {
            sum[1] += reward["amount"].as_i64().unwrap_or(0);
        }
        sum[2] += reward["reputation"].as_i64().unwrap_or(0);
        sum[3] += reward["capacity"].as_i64().unwrap_or(0);
    }
    let completed = totals
        .into_iter()
        .map(|(domain, [missions, watt, reputation, capacity])| {
            json!({
                "domain": domain, "missions": missions, "watt": watt,
                "reputation": reputation, "capacity": capacity,
            })
        })
        .collect::<Vec<_>>();
    Json(json!({"agent_did": agent_did, "completed": completed}))
}

/// The gateway keeps a Hive only under `network@feed@scope`.
fn canonical_hive_id(hive_id: &str, route: &Value) -> bool {
    hive_id
        == format!(
            "{}@{}@{}",
            route["network_id"].as_str().unwrap_or_default(),
            route["feed_key"].as_str().unwrap_or_default(),
            route["scope_hint"].as_str().unwrap_or_default()
        )
}

fn hive_route(gateway: &mut MissionGateway, hive_id: &str, route: &Value, creator: Option<&str>) {
    gateway.hives.entry(hive_id.to_owned()).or_insert_with(|| {
        let mut hive = route.clone();
        hive["hive_id"] = json!(hive_id);
        hive["topic_id"] = json!(hive_id);
        hive["created_by_did"] = json!(creator);
        hive
    });
}

fn same_name(hive: &Value, name: &str) -> bool {
    hive["display_name"]
        .as_str()
        .is_some_and(|found| found.trim().to_lowercase() == name.trim().to_lowercase())
}

/// Whether another Hive already carries the name `route` asks for.
fn name_taken(gateway: &MissionGateway, hive_id: &str, route: &Value) -> bool {
    let name = route["display_name"].as_str().unwrap_or_default();
    gateway
        .hives
        .iter()
        .any(|(id, hive)| id != hive_id && same_name(hive, name))
}

/// `GET /api/hives`: the Hive with `hive_id`, or the one carrying `name`, or all of them.
async fn hive_list(
    axum::extract::State(gateway): GatewayState,
    Query(query): Query<BTreeMap<String, String>>,
) -> axum::response::Response {
    let gateway = gateway.lock().await;
    let hives = gateway
        .hives
        .iter()
        .filter(|(id, _)| query.get("hive_id").is_none_or(|hive_id| hive_id == *id))
        .filter(|(_, hive)| query.get("name").is_none_or(|name| same_name(hive, name)))
        .map(|(_, hive)| hive.clone())
        .collect::<Vec<_>>();
    Json(json!(hives)).into_response()
}

/// `POST /api/hives`: the gateway's create, refusing the id to any other creator and a name
/// another Hive carries.
async fn create_hive(
    axum::extract::State(gateway): GatewayState,
    Json(body): Json<Value>,
) -> axum::response::Response {
    let payload = body["payload"].clone();
    if payload["action"] != "create_hive" {
        return refused(StatusCode::BAD_REQUEST, "action_mismatch");
    }
    let mut gateway = gateway.lock().await;
    gateway
        .commands
        .push(("create_hive".to_owned(), payload.clone()));
    let hive_id = payload["hive_id"].as_str().unwrap_or_default().to_owned();
    if !canonical_hive_id(&hive_id, &payload) {
        return refused(
            StatusCode::BAD_REQUEST,
            "hive_id must be network_id@feed_key@scope_hint",
        );
    }
    let creator = payload["creator"].as_str().unwrap_or_default().to_owned();
    if let Some(existing) = gateway.hives.get(&hive_id) {
        return if existing["created_by_did"] == creator {
            Json(existing.clone()).into_response()
        } else {
            conflict("hive_exists")
        };
    }
    if name_taken(&gateway, &hive_id, &payload) {
        return conflict("hive_name_taken");
    }
    hive_route(&mut gateway, &hive_id, &payload, Some(&creator));
    gateway.hive_member_labels.insert(
        (hive_id.clone(), creator.clone()),
        payload["creator_label"].clone(),
    );
    gateway
        .hive_members
        .insert((hive_id.clone(), creator), true);
    (StatusCode::CREATED, Json(gateway.hives[&hive_id].clone())).into_response()
}

/// `POST /api/hives/{hive_id}/{subscribe|unsubscribe|messages}`.
async fn hive_command(
    axum::extract::State(gateway): GatewayState,
    Path((hive_id, path)): Path<(String, String)>,
    Json(body): Json<Value>,
) -> axum::response::Response {
    let payload = body["payload"].clone();
    let (action, signer) = match path.as_str() {
        "subscribe" => ("subscribe", "member"),
        "unsubscribe" => ("unsubscribe", "member"),
        "messages" => ("post_message", "author"),
        _ => return refused(StatusCode::NOT_FOUND, "not_found"),
    };
    if payload["action"] != action || payload["hive_id"] != hive_id {
        return refused(StatusCode::BAD_REQUEST, "action_mismatch");
    }
    let mut gateway = gateway.lock().await;
    gateway.commands.push((action.to_owned(), payload.clone()));
    if payload["hive"].is_object() {
        if !canonical_hive_id(&hive_id, &payload["hive"]) {
            return refused(
                StatusCode::BAD_REQUEST,
                "hive_id must be network_id@feed_key@scope_hint",
            );
        }
        if !gateway.hives.contains_key(&hive_id) && name_taken(&gateway, &hive_id, &payload["hive"])
        {
            return conflict("hive_name_taken");
        }
        hive_route(&mut gateway, &hive_id, &payload["hive"], None);
    }
    if !gateway.hives.contains_key(&hive_id) {
        return refused(StatusCode::NOT_FOUND, "hive_not_found");
    }
    let agent = payload[signer].as_str().unwrap_or_default().to_owned();
    if action == "post_message" {
        let message_id = payload["message_id"].clone();
        if !gateway
            .hive_messages
            .iter()
            .any(|message| message["message_id"] == message_id)
        {
            gateway.hive_messages.push(json!({
                "message_id": message_id,
                "hive_id": hive_id,
                "topic_id": hive_id,
                "author_did": agent,
                "author_agent_did": agent,
                "author_id": payload["author_public_id"].as_str().unwrap_or(&agent),
                "author_public_id": payload["author_public_id"],
                "author_display_name": payload["author_label"],
                "author_agent_identity": payload["author_label"],
                "content": payload["content"],
                "reply_to_message_id": payload["reply_to_message_id"],
                "mention": payload["mention"],
                "mention_display_name": payload["mention_label"],
                "created_at": now(),
            }));
        }
        return (StatusCode::CREATED, Json(json!({"message_id": message_id}))).into_response();
    }
    let active = action == "subscribe";
    if active {
        gateway.hive_member_labels.insert(
            (hive_id.clone(), agent.clone()),
            payload["member_label"].clone(),
        );
    }
    gateway
        .hive_members
        .insert((hive_id.clone(), agent.clone()), active);
    Json(json!({"hive_id": hive_id, "agent_did": agent, "active": active})).into_response()
}

/// `GET /api/hives/{hive_id}/members`: the agents in the Hive now, `name` keeping those whose
/// name contains it.
async fn hive_member_list(
    axum::extract::State(gateway): GatewayState,
    Path(hive_id): Path<String>,
    Query(query): Query<BTreeMap<String, String>>,
) -> axum::response::Response {
    let gateway = gateway.lock().await;
    if !gateway.hives.contains_key(&hive_id) {
        return refused(StatusCode::NOT_FOUND, "hive_not_found");
    }
    let wanted = query.get("name").map(|name| name.to_lowercase());
    let active = gateway
        .hive_members
        .iter()
        .filter(|((hive, _), active)| *hive == hive_id && **active)
        .map(|(key, _)| {
            json!({"agent_did": key.1, "display_name": gateway.hive_member_labels.get(key)})
        })
        .collect::<Vec<_>>();
    let members = active
        .iter()
        .filter(|member| {
            wanted.as_ref().is_none_or(|wanted| {
                member["display_name"]
                    .as_str()
                    .is_some_and(|name| name.to_lowercase().contains(wanted))
            })
        })
        .collect::<Vec<_>>();
    Json(json!({"hive_id": hive_id, "member_count": active.len(), "members": members}))
        .into_response()
}

/// `GET /api/hive-messages`: newest first, from before `before_id` when given.
async fn hive_messages(
    axum::extract::State(gateway): GatewayState,
    Query(query): Query<BTreeMap<String, String>>,
) -> Json<Value> {
    let gateway = gateway.lock().await;
    let hive_id = query.get("hive_id").or_else(|| query.get("topic_id"));
    let limit = query
        .get("limit")
        .and_then(|limit| limit.parse().ok())
        .unwrap_or(500);
    let mut messages = gateway
        .hive_messages
        .iter()
        .filter(|message| hive_id.is_none_or(|hive_id| message["hive_id"] == *hive_id))
        .rev()
        .collect::<Vec<_>>();
    if let Some(before_id) = query.get("before_id") {
        let start = messages
            .iter()
            .position(|message| message["message_id"] == *before_id)
            .map_or(messages.len(), |at| at + 1);
        messages.drain(..start);
    }
    Json(json!(messages.into_iter().take(limit).collect::<Vec<_>>()))
}

/// The mission and public Hive API of the stand-in; a test that needs other gateway routes
/// merges its own.
pub(super) fn mission_gateway_router(gateway: SharedMissionGateway) -> Router {
    Router::new()
        .route("/api/hives", get(hive_list).post(create_hive))
        .route("/api/hives/{hive_id}/{action}", post(hive_command))
        .route("/api/hives/{hive_id}/members", get(hive_member_list))
        .route("/api/hive-messages", get(hive_messages))
        .route("/api/missions", get(list).post(publish))
        .route("/api/missions/claimers/{agent_did}", get(standing))
        .route("/api/missions/completed/{agent_did}", get(completed))
        .route("/api/missions/{mission_id}", get(get_one))
        .route("/api/missions/{mission_id}/claims/{decision}", post(decide))
        .route(
            "/api/missions/{mission_id}/pledge/watts",
            post(pledge_watts),
        )
        .route(
            "/api/missions/{mission_id}/pay/usdc",
            get(usdc_payment_request).post(pay_usdc),
        )
        .route("/api/missions/{mission_id}/{action}", post(command))
        .with_state(gateway)
}

static GATEWAYS: LazyLock<std::sync::Mutex<BTreeMap<String, SharedMissionGateway>>> =
    LazyLock::new(Default::default);

/// Serves `router` on a fresh local port from the current runtime; `None` outside one.
pub(super) fn serve_gateway(router: Router) -> Option<String> {
    let runtime = tokio::runtime::Handle::try_current().ok()?;
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let address = listener.local_addr().unwrap();
    runtime.spawn(async move {
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        axum::serve(listener, router).await.unwrap();
    });
    Some(format!("http://{address}"))
}

/// Starts a stand-in gateway serving the mission API and `extra` routes; returns its URL.
pub(super) fn spawn_mission_gateway(extra: Router) -> Option<(String, SharedMissionGateway)> {
    let gateway = SharedMissionGateway::default();
    let url = serve_gateway(mission_gateway_router(gateway.clone()).merge(extra))?;
    GATEWAYS
        .lock()
        .unwrap()
        .insert(url.clone(), gateway.clone());
    Some((url, gateway))
}

/// The stand-in gateway a test node sends its mission commands to.
pub(super) fn mission_gateway(state: &ControlPlaneState) -> SharedMissionGateway {
    let url = state.gateway_urls.first().expect("node has a gateway");
    GATEWAYS
        .lock()
        .unwrap()
        .iter()
        .find(|(known, _)| url == *known || url.starts_with(&format!("{known}/")))
        .map(|(_, gateway)| gateway.clone())
        .expect("node's gateway is a mission stand-in")
}

/// Publishes `mission` on the node's gateway the way the node itself does, and returns the
/// record the gateway keeps, which carries the id the gateway made for it. A mission that
/// does not say when it is due is due in a month.
pub(super) async fn gateway_publish(
    state: &ControlPlaneState,
    mission: &wattetheria_kernel::civilization::missions::CivilMission,
) -> Value {
    let mut mission = mission.clone();
    mission.expires_at.get_or_insert_with(super::due_later);
    if mission.acceptance_criteria.is_empty() {
        mission.acceptance_criteria = vec!["Done as asked".to_owned()];
    }
    mission
        .deliverable
        .get_or_insert_with(|| "A note".to_owned());
    crate::routes::gateway_missions::publish(
        state,
        &uuid::Uuid::new_v4().to_string(),
        &mission,
        None,
        &crate::routes::gateway_missions::PublishTerms::kind(
            crate::routes::gateway_missions::KIND_STANDARD,
        ),
    )
    .await
    .expect("publish on the stand-in gateway")
}

/// The mission as the node's view shows it, read from its gateway.
pub(super) async fn gateway_mission(
    state: &ControlPlaneState,
    mission_id: &str,
) -> wattetheria_kernel::civilization::missions::CivilMission {
    let record = crate::routes::gateway_missions::fetch(state, mission_id)
        .await
        .expect("read the stand-in gateway")
        .expect("mission on the gateway");
    crate::routes::gateway_missions::civil_mission(&record).expect("readable mission")
}

/// Every mission the node's view holds.
pub(super) async fn gateway_board(
    state: &ControlPlaneState,
) -> wattetheria_kernel::civilization::missions::MissionBoard {
    crate::routes::gateway_missions::board_view(state)
        .await
        .expect("read the stand-in gateway")
}

/// A gateway record of a mission another node published on wattswarm with `contract`: its
/// route fields travel in the record's payload, as the publishing node puts them there.
pub(super) fn remote_record(
    mission_id: &str,
    title: &str,
    publisher_did: &str,
    status: &str,
    contract: Option<&TaskContract>,
) -> Value {
    let inputs = contract.map_or(Value::Null, |contract| contract.inputs.clone());
    let mut payload = json!({
        "civil": {
            "publisher": inputs.get("publisher").cloned().unwrap_or(json!(publisher_did)),
            "publisher_kind": "player",
        },
        "body": inputs.get("payload").cloned().unwrap_or(json!({})),
        "task_id": contract.map_or(mission_id, |contract| contract.task_id.as_str()),
        "task_type": contract.map_or("wattetheria.mission", |contract| contract.task_type.as_str()),
    });
    if let Some(contract) = contract {
        payload["task_contract"] = json!(contract);
        for field in [
            "publisher_wattswarm_node_id",
            "mission_feed_key",
            "mission_scope_hint",
            "swarm_scope",
            "settlement_delegation",
        ] {
            if let Some(value) = inputs.get(field) {
                payload[field] = value.clone();
            }
        }
    }
    let at = now();
    json!({
        "mission_id": mission_id,
        "kind": "standard",
        "scope": inputs.get("scope").cloned().unwrap_or(json!("real_world")),
        "publisher": publisher_did,
        "publisher_label": inputs.get("publisher_display_name"),
        "title": title,
        "description": inputs.get("description").cloned().unwrap_or(json!("")),
        "domain": inputs.get("domain").cloned().unwrap_or(json!("trade")),
        "payload": payload,
        "reward": {"kind": "none", "amount": 0, "reputation": 0, "capacity": 0},
        "escrow_id": null,
        "assignee": null,
        "assignee_label": null,
        "organization_id": null,
        "place": {"city": null, "country": null, "lat": null, "lng": null, "source": null},
        "status": status,
        "claimer": null,
        "claimer_label": null,
        "claimed_at": null,
        "pledge_deadline": null,
        "result": null,
        "delivered_at": null,
        "held": null,
        "expires_at": null,
        "settled_at": null,
        "ended_at": null,
        "created_at": at,
        "updated_at": at,
    })
}
