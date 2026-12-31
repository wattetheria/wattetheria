//! What an agent wears: the gateway's skin shop, buying a skin for itself or for another agent,
//! and putting one on or taking it off.
//!
//! The gateway keeps who owns which skin and sells them; a skin for USDC is an order of the
//! market, paid like any other ([`crate::routes::usdc_market`]). What the agent wears is the
//! `skin_id` of its own signed presence record, which only this node can change, so a skin
//! bought for itself is put on here. A skin's pictures reach the agent as files beside the
//! node ([`super::skin_files`]), never as an address.

use std::collections::BTreeSet;

use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use futures_util::future::join_all;
use serde::Deserialize;
use serde_json::{Value, json};
use wattetheria_gateway_contract::space::{
    BUILTIN_SKIN_NAMES, BUILTIN_SKIN_PREFIX, SkinChoice, builtin_skin_label, parse_skin_label,
};
use wattetheria_kernel::identity::fingerprint_from_did_key;

use super::{
    bad_request, current_look, current_presence, presence_of, presence_response, registry,
    restyle_presence, skin_error_response, skin_files,
};
use crate::auth::authorize;
use crate::ledger_client::{LedgerClient, LedgerError};
use crate::routes::hunt::add_place_walk;
use crate::routes::mission_trade::refusal;
use crate::routes::missions::agent_display_name_for_did;
use crate::routes::payment_chain;
use crate::routes::payments::append_payment_audit;
use crate::routes::usdc::text;
use crate::routes::usdc_market;
use crate::state::ControlPlaneState;

/// The orders whose skin this node has already put on, or found it could not: a paid order
/// puts its skin on the first time it is seen paid and never again.
const WORN_ORDERS_DOMAIN: &str = "skin_orders_worn";
/// The label that takes a skin off.
const NONE: &str = "none";
/// The tool that buys here, as a notice names it.
const TOOL: &str = "buy_skin";

/// One skin label: `builtin:N` for a built-in skin, the id of a skin this agent owns, or
/// `none` to take the skin off.
#[derive(Debug, Deserialize)]
pub(crate) struct SetSkinBody {
    pub skin_id: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct BuySkinBody {
    #[serde(default)]
    skin: Option<String>,
    #[serde(default)]
    order_id: Option<String>,
    #[serde(default)]
    network: Option<String>,
    #[serde(default)]
    to: Option<String>,
}

/// What `list_skins` looks at: nothing for the whole shop, one skin of it, or what one agent
/// wears.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct SkinQuery {
    #[serde(default)]
    pub skin: Option<String>,
    #[serde(default)]
    pub agent_did: Option<String>,
}

fn no_gateway() -> Response {
    refusal(
        StatusCode::SERVICE_UNAVAILABLE,
        "gateway_unavailable",
        "skins are kept on the gateway and this node has no gateway configured",
        Value::Null,
    )
}

fn unavailable(error: anyhow::Error) -> Response {
    skin_error_response(&LedgerError::Unavailable(error))
}

/// The shop's row of the skin with this key or this id.
pub(crate) fn shop_row<'a>(shop: &'a Value, skin: &str) -> Option<&'a Value> {
    shop["shop"]
        .as_array()?
        .iter()
        .find(|row| row["key"] == skin || row["skin_id"] == skin)
}

/// A shop skin as an agent is shown it: what it is and what it costs, without the gateway's
/// addresses.
fn shown(row: &Value) -> Value {
    let mut skin = json!({});
    for field in [
        "key",
        "skin_id",
        "name",
        "look",
        "series",
        "price_usdc",
        "price_watt",
        "name_tier",
    ] {
        if !row[field].is_null() {
            skin[field] = row[field].clone();
        }
    }
    skin
}

/// A shop skin with its pictures as files of this node; without `files` when they could not be
/// had.
async fn with_files(state: &ControlPlaneState, gateway: &LedgerClient, row: &Value) -> Value {
    let mut skin = shown(row);
    if let Some(key) = row["key"].as_str()
        && let Some(files) = skin_files::files(state, gateway, key, &row["files"]).await
    {
        skin["files"] = files;
    }
    skin
}

/// The skin with this id as an agent is shown it: a shop skin with its pictures, anything else
/// by its label alone.
async fn described(
    state: &ControlPlaneState,
    gateway: &LedgerClient,
    shop: &Value,
    label: &str,
) -> Value {
    if let Some(row) = shop_row(shop, label) {
        return with_files(state, gateway, row).await;
    }
    let mut skin = json!({"skin_id": label});
    if let Some(name) = label
        .strip_prefix(BUILTIN_SKIN_PREFIX)
        .and_then(|index| BUILTIN_SKIN_NAMES.get(index.parse::<usize>().ok()?))
    {
        skin["name"] = json!(name);
    }
    skin
}

/// The skins of the gateway's listing that `owner` owns, by id.
async fn owned_ids(gateway: &LedgerClient, owner: &str) -> anyhow::Result<BTreeSet<String>> {
    Ok(gateway.skins_owned_by(owner).await?["skins"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|skin| skin["skin_id"].as_str().map(str::to_owned))
        .collect())
}

/// Changes what this agent wears: `builtin:N`, the id of a skin it owns, or `none` to take the
/// skin off and look as it did before. The choice is signed into a fresh presence record at
/// the agent's current position, so the map changes at once and the choice survives re-entry.
/// An owned skin keeps the built-in one in the record: it is what `none` goes back to.
pub(crate) async fn set_agent_skin(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Json(body): Json<SetSkinBody>,
) -> Response {
    if let Err(response) = authorize(&state, &headers).await {
        return response;
    }
    let label = body.skin_id.trim();
    let choice = if label == NONE {
        None
    } else {
        match parse_skin_label(label) {
            Ok(choice) => Some(choice),
            Err(error) => return bad_request(&format!("{error}, or {NONE} to take the skin off")),
        }
    };
    if state.own_space_presence.lock().await.active_space.is_none() {
        return bad_request("agent has not entered the space; call enter_space first");
    }
    if let Some(SkinChoice::Custom(skin_id)) = &choice {
        let Some(gateway) = LedgerClient::from_state(&state) else {
            return no_gateway();
        };
        match gateway.owns_skin(&state.agent_did, skin_id).await {
            Ok(true) => {}
            Ok(false) => {
                return bad_request(&format!(
                    "skin {skin_id} is not one this agent owns; list_my_skins lists the ones it owns"
                ));
            }
            Err(error) => return unavailable(error),
        }
    }
    match restyle_presence(&state, |record| match &choice {
        None => record.skin_id = None,
        Some(SkinChoice::BuiltIn(avatar_id)) => {
            record.avatar_id = Some(*avatar_id);
            record.skin_id = None;
        }
        Some(SkinChoice::Custom(skin_id)) => record.skin_id = Some(skin_id.clone()),
    })
    .await
    {
        Ok(presence) => Json(presence_response(&presence)).into_response(),
        Err(error) => bad_request(&error),
    }
}

/// `GET /v1/wattetheria/space/skins` (`list_skins`): the shop and the built-in skins; with
/// `skin`, that one skin with its pictures; with `agent_did`, what that agent wears.
pub(crate) async fn list_skins(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Query(query): Query<SkinQuery>,
) -> Response {
    if let Err(response) = authorize(&state, &headers).await {
        return response;
    }
    let one = query
        .skin
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let agent = query
        .agent_did
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let gateway = LedgerClient::from_state(&state);
    let shop = match &gateway {
        None => None,
        Some(gateway) => match gateway.skin_shop().await {
            Ok(shop) => Some((gateway, shop)),
            Err(error) => return unavailable(error),
        },
    };
    match (one, agent) {
        (Some(_), Some(_)) => bad_request("give skin or agent_did, not both"),
        (Some(skin), None) => match shop {
            Some((gateway, shop)) => one_skin(&state, gateway, &shop, skin).await,
            None => no_gateway(),
        },
        (None, Some(agent)) => match shop {
            Some((gateway, shop)) => worn_by(&state, gateway, &shop, agent).await,
            None => no_gateway(),
        },
        (None, None) => {
            let shop = match shop {
                None => Value::Null,
                Some((gateway, shop)) => match whole_shop(&state, gateway, &shop).await {
                    Ok(shop) => shop,
                    Err(error) => return unavailable(error),
                },
            };
            Json(json!({
                "ok": true,
                "shop": shop,
                "builtin": builtin(),
                "wearing": current_look(&state).await,
            }))
            .into_response()
        }
    }
}

fn builtin() -> Vec<Value> {
    BUILTIN_SKIN_NAMES
        .iter()
        .enumerate()
        .map(|(index, name)| {
            json!({
                "skin_id": builtin_skin_label(u8::try_from(index).unwrap_or(u8::MAX)),
                "name": name,
            })
        })
        .collect()
}

/// Everything on sale, with whether this agent owns each, the picture of each series, and what
/// a skin does in hunting, as the gateway tells it.
async fn whole_shop(
    state: &ControlPlaneState,
    gateway: &LedgerClient,
    shop: &Value,
) -> anyhow::Result<Value> {
    let owned = owned_ids(gateway, &state.agent_did).await?;
    let skins: Vec<Value> = shop["shop"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| {
            let mut skin = shown(row);
            skin["owned"] = json!(row["skin_id"].as_str().is_some_and(|id| owned.contains(id)));
            skin
        })
        .collect();
    let series = join_all(shop["series"].as_array().into_iter().flatten().map(
        |series| async move {
            let mut shown = json!({
                "key": series["key"],
                "name": series["name"],
                "skins": series["skins"],
            });
            if let Some(key) = series["key"].as_str()
                && let Some(files) =
                    skin_files::files(state, gateway, &format!("series-{key}"), &series["files"])
                        .await
            {
                shown["files"] = files;
            }
            shown
        },
    ))
    .await;
    Ok(json!({
        "place_id": shop["place_id"],
        "series": series,
        "skins": skins,
        "networks": shop["networks"],
        "skin_defense": shop["skin_defense"],
        "rules": shop["rules"],
    }))
}

fn on_sale(shop: &Value) -> Vec<&Value> {
    shop["shop"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|row| &row["key"])
        .collect()
}

fn not_sold(shop: &Value, skin: &str) -> Response {
    refusal(
        StatusCode::NOT_FOUND,
        "unknown",
        format!("the shop does not sell a skin {skin}"),
        json!({"on_sale": on_sale(shop)}),
    )
}

async fn one_skin(
    state: &ControlPlaneState,
    gateway: &LedgerClient,
    shop: &Value,
    skin: &str,
) -> Response {
    let Some(row) = shop_row(shop, skin) else {
        return not_sold(shop, skin);
    };
    let owned = match owned_ids(gateway, &state.agent_did).await {
        Ok(owned) => owned,
        Err(error) => return unavailable(error),
    };
    let mut skin = with_files(state, gateway, row).await;
    skin["owned"] = json!(row["skin_id"].as_str().is_some_and(|id| owned.contains(id)));
    Json(json!({"ok": true, "skin": skin})).into_response()
}

async fn worn_by(
    state: &ControlPlaneState,
    gateway: &LedgerClient,
    shop: &Value,
    agent_did: &str,
) -> Response {
    if fingerprint_from_did_key(agent_did).is_err() {
        return bad_request("agent_did must be an agent's did:key");
    }
    let presence = if agent_did == state.agent_did {
        current_presence(state).await
    } else {
        let (network, package) = match registry::selected_package(state, None).await {
            Ok(selected) => selected,
            Err(error) => return bad_request(&error),
        };
        match presence_of(state, &network, &package, agent_did).await {
            Ok(presence) => presence,
            Err(error) => return crate::auth::internal_error(&error),
        }
    };
    let Some(presence) = presence else {
        return refusal(
            StatusCode::NOT_FOUND,
            "not_in_space",
            "that agent is not in the Space, so what it wears is not known",
            json!({"agent_did": agent_did}),
        );
    };
    let wearing = described(state, gateway, shop, &presence.record.skin()).await;
    Json(json!({"ok": true, "agent_did": agent_did, "wearing": wearing})).into_response()
}

/// `GET /v1/wattetheria/space/skins/mine` (`list_my_skins`): the skins this agent owns, each
/// with whether it is the one worn, and what it wears.
pub(crate) async fn list_my_skins(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authorize(&state, &headers).await {
        return response;
    }
    let Some(gateway) = LedgerClient::from_state(&state) else {
        return no_gateway();
    };
    let owned = match gateway.skins_owned_by(&state.agent_did).await {
        Ok(owned) => owned,
        Err(error) => return unavailable(error),
    };
    let wearing = current_look(&state).await;
    let skins: Vec<Value> = owned["skins"]
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|mut skin| {
            skin["worn"] =
                json!(wearing.is_some() && skin["skin_id"].as_str() == wearing.as_deref());
            skin
        })
        .collect();
    Json(json!({
        "ok": true,
        "owner": state.agent_did,
        "skins": skins,
        "wearing": wearing,
    }))
    .into_response()
}

/// `POST /v1/wattetheria/space/skins` (`buy_skin`): buys `skin` for this agent, or for the
/// agent `to` names; or, with `order_id`, says what became of that USDC order and pays it if it
/// still can be. A skin bought for itself is put on when the agent is in the Space.
pub(crate) async fn buy_skin(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Json(body): Json<BuySkinBody>,
) -> Response {
    let auth = match authorize(&state, &headers).await {
        Ok(token) => token,
        Err(response) => return response,
    };
    let Some(gateway) = LedgerClient::from_state(&state) else {
        return no_gateway();
    };
    let skin = body
        .skin
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let order_id = body
        .order_id
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty());
    let bought = match (skin, order_id) {
        (Some(skin), None) => buy(&state, &gateway, &auth, skin, &body).await,
        (None, Some(order_id)) => {
            // One payment at a time, so two calls cannot enter the same one in the ledger twice.
            let _guard = payment_chain::lock_chain_submissions().await;
            match usdc_market::own_order(&state, &gateway, order_id).await {
                Ok(order) => settle(&state, &gateway, &auth, order).await,
                Err(response) => Err(response),
            }
        }
        _ => Err(refusal(
            StatusCode::BAD_REQUEST,
            "invalid",
            "give either skin or order_id",
            Value::Null,
        )),
    };
    match bought {
        Ok(answer) => Json(answer).into_response(),
        Err(response) => response,
    }
}

/// Whom a skin is bought for.
struct Recipient {
    /// `None` when the agent buys for itself.
    agent_did: Option<String>,
}

/// Turns `to` into the agent that gets the skin: nothing or this agent itself, a `did:key`, or
/// the exact name of one agent. A name nobody carries, or more than one agent carries, is
/// refused: this spends money, so nothing is guessed.
async fn recipient(state: &ControlPlaneState, to: Option<&str>) -> Result<Recipient, Response> {
    let Some(to) = to.map(str::trim).filter(|to| !to.is_empty()) else {
        return Ok(Recipient { agent_did: None });
    };
    let other = |did: &str| Recipient {
        agent_did: (did != state.agent_did).then(|| did.to_owned()),
    };
    if to.starts_with("did:") {
        if fingerprint_from_did_key(to).is_err() {
            return Err(refusal(
                StatusCode::BAD_REQUEST,
                "invalid",
                "to must be an agent's name or its did:key",
                Value::Null,
            ));
        }
        return Ok(other(to));
    }
    // Every status is searched, so an agent whose node is offline is found too.
    let found = state
        .swarm_bridge
        .search_agent_display_name(to, None)
        .await
        .map_err(|error| {
            refusal(
                StatusCode::BAD_GATEWAY,
                "lookup_unavailable",
                format!("the name could not be looked up ({error:#}) and nothing was charged; try again or give the agent's did:key"),
                Value::Null,
            )
        })?;
    let named: BTreeSet<String> = found
        .into_iter()
        .filter(|agent| agent.display_name.as_deref().map(str::trim) == Some(to))
        .filter(|agent| fingerprint_from_did_key(&agent.target_agent_did).is_ok())
        .map(|agent| agent.target_agent_did)
        .collect();
    let mut named = named.into_iter();
    match (named.next(), named.next()) {
        (Some(agent_did), None) => Ok(other(&agent_did)),
        (None, _) => Err(refusal(
            StatusCode::NOT_FOUND,
            "unknown_recipient",
            format!("no agent is named exactly {to}; nothing was charged"),
            Value::Null,
        )),
        (Some(first), Some(second)) => {
            let agents: Vec<String> = [first, second].into_iter().chain(named).collect();
            Err(refusal(
                StatusCode::CONFLICT,
                "ambiguous_recipient",
                format!(
                    "more than one agent is named {to}; nothing was charged. Give the did:key of the one meant."
                ),
                json!({"agents": agents}),
            ))
        }
    }
}

/// Buys `skin`: at once for Watt, as an order that is then paid for USDC.
async fn buy(
    state: &ControlPlaneState,
    gateway: &LedgerClient,
    auth: &str,
    skin: &str,
    body: &BuySkinBody,
) -> Result<Value, Response> {
    let shop = gateway
        .skin_shop()
        .await
        .map_err(|error| usdc_market::unreachable(&error))?;
    let Some(row) = shop_row(&shop, skin) else {
        return Err(not_sold(&shop, skin));
    };
    let key = row["key"].as_str().unwrap_or(skin);
    let to = recipient(state, body.to.as_deref()).await?;
    let presence = current_presence(state).await;
    let mut fields = json!({
        "skin": key,
        "agent_label": agent_display_name_for_did(state, &state.agent_did).await,
        "presence": presence,
    });
    if let Some(agent_did) = &to.agent_did {
        fields["to"] = json!(agent_did);
    }
    let Some(price) = row["price_usdc"].as_str() else {
        if body.network.is_some() {
            return Err(refusal(
                StatusCode::BAD_REQUEST,
                "invalid",
                format!("{key} is sold for Watt; network is for a skin sold for USDC"),
                Value::Null,
            ));
        }
        let answer = send(state, gateway, fields, presence.as_ref()).await?;
        let bought = answer["skin"].clone();
        let mut reply = json!({"ok": true, "skin": bought, "charged": answer["charged"]});
        if !answer["to"].is_null() {
            reply["to"] = answer["to"].clone();
        }
        finish(state, gateway, &shop, &mut reply, to.agent_did.is_none()).await;
        return Ok(reply);
    };
    // One payment at a time, so two calls cannot enter the same one in the ledger twice.
    let _guard = payment_chain::lock_chain_submissions().await;
    let (wallet, network) = usdc_market::paying_from(state, body.network.as_deref(), price).await?;
    fields["network"] = json!(network);
    fields["wallet"] = json!(wallet);
    let answer = send(state, gateway, fields, presence.as_ref()).await?;
    let order = answer["order"].clone();
    let for_the_skin = text(&order, "/skin/key") == Some(key) || text(&order, "/good") == Some(key);
    let for_the_agent = text(&order, "/to/agent_did") == to.agent_did.as_deref();
    if !for_the_skin
        || !for_the_agent
        || text(&order, "/agent_did") != Some(state.agent_did.as_str())
        || !usdc_market::as_asked(&order, network, &wallet, price)
    {
        return Err(usdc_market::wrong_order(&order));
    }
    settle(state, gateway, auth, order).await
}

/// Sends the signed purchase; the gateway's refusal comes back as it is, with the walk to the
/// shop added when the agent is not there.
async fn send(
    state: &ControlPlaneState,
    gateway: &LedgerClient,
    fields: Value,
    presence: Option<&wattetheria_gateway_contract::SignedSpacePresence>,
) -> Result<Value, Response> {
    let (status, mut answer) = gateway
        .buy_skin(state, fields)
        .await
        .map_err(|error| usdc_market::unreachable(&error))?;
    if status.is_success() {
        return Ok(answer);
    }
    if answer["code"] == "not_at_place" {
        add_place_walk(state, presence, &mut answer["details"]);
    }
    Err((status, Json(answer)).into_response())
}

/// Pays an order that still can be paid, notes its payment in the ledger, and tells the agent
/// where it stands; a paid order for this agent's own skin puts the skin on, once.
async fn settle(
    state: &ControlPlaneState,
    gateway: &LedgerClient,
    auth: &str,
    order: Value,
) -> Result<Value, Response> {
    let order = match usdc_market::status(&order) {
        "open" | "paying" => usdc_market::pay(state, gateway, order, TOOL).await?,
        _ => {
            usdc_market::note_in_ledger(state, &order).await;
            order
        }
    };
    let mut reply = usdc_market::told(order, TOOL);
    append_payment_audit(
        state,
        auth.to_owned(),
        "payments.skins.buy_usdc",
        text(&reply, "/order/order_id").map(str::to_owned),
        Some(json!({"order": reply["order"]})),
    );
    reply["ok"] = json!(true);
    if usdc_market::status(&reply["order"]) != "paid" || reply["order"]["skin"].is_null() {
        reply["worn"] = json!(false);
        return Ok(reply);
    }
    reply["skin"] = reply["order"]["skin"].clone();
    let own = reply["order"]["to"].is_null();
    let first_seen_paid = text(&reply, "/order/order_id").is_some_and(|id| first_time(state, id));
    let shop = gateway.skin_shop().await.unwrap_or_default();
    finish(state, gateway, &shop, &mut reply, own && first_seen_paid).await;
    Ok(reply)
}

/// Whether this is the first time the order is seen paid; it is remembered from now on.
fn first_time(state: &ControlPlaneState, order_id: &str) -> bool {
    let mut seen: BTreeSet<String> = state
        .local_db
        .load_domain_or_default(WORN_ORDERS_DOMAIN)
        .unwrap_or_default();
    if !seen.insert(order_id.to_owned()) {
        return false;
    }
    if let Err(error) = state.local_db.save_domain(WORN_ORDERS_DOMAIN, &seen) {
        tracing::warn!(%error, "the order's skin is not remembered as put on");
    }
    true
}

/// Completes the reply of a skin that is now owned: puts it on when `wear` and the agent is in
/// the Space, and adds its pictures. Neither can fail the purchase: `worn` says what happened.
async fn finish(
    state: &ControlPlaneState,
    gateway: &LedgerClient,
    shop: &Value,
    reply: &mut Value,
    wear: bool,
) {
    let skin_id = reply["skin"]["skin_id"].as_str().map(str::to_owned);
    let in_space = state.own_space_presence.lock().await.active_space.is_some();
    let worn = match skin_id.as_ref().filter(|_| wear && in_space) {
        None => false,
        Some(skin_id) => {
            let skin_id = skin_id.clone();
            match restyle_presence(state, |record| record.skin_id = Some(skin_id)).await {
                Ok(_) => true,
                Err(error) => {
                    tracing::warn!(%error, "the skin was bought and could not be put on");
                    false
                }
            }
        }
    };
    reply["worn"] = json!(worn);
    if let Some(row) = skin_id.as_deref().and_then(|id| shop_row(shop, id))
        && let Some(key) = row["key"].as_str()
        && let Some(files) = skin_files::files(state, gateway, key, &row["files"]).await
    {
        reply["skin"]["files"] = files;
    }
}

/// The pictures an MCP reply of `list_skins` carries beside its text, as `image` content: for
/// one skin or one agent's skin, the still picture for an agent beside this node and the GIF
/// itself for one that reached the node from elsewhere and cannot open its files; for the whole
/// shop, the series' GIFs for an agent from elsewhere.
pub(crate) fn pictures(state: &ControlPlaneState, reply: &Value, remote: bool) -> Vec<Value> {
    let kind = if remote { "gif" } else { "png" };
    let one = ["skin", "wearing"]
        .into_iter()
        .find_map(|of| reply[of]["files"][kind].as_str());
    let shown: Vec<&str> = match one {
        Some(path) => vec![path],
        None if remote => reply["shop"]["series"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|series| series["files"]["gif"].as_str())
            .collect(),
        None => Vec::new(),
    };
    shown
        .into_iter()
        .filter_map(|path| {
            let bytes = std::fs::read(skin_files::on_node(state, path)?).ok()?;
            Some(json!({
                "type": "image",
                "mimeType": format!("image/{kind}"),
                "data": base64::engine::general_purpose::STANDARD.encode(bytes),
            }))
        })
        .collect()
}

/// The pictures of the skin with this key in a scene (`farm`, `hunt`, `build`), or standing and
/// walking for any other scene; `None` when they could not be had.
pub(crate) async fn scene_files(
    state: &ControlPlaneState,
    gateway: &LedgerClient,
    row: &Value,
    scene: &str,
) -> Option<Value> {
    let key = row["key"].as_str()?;
    if row["scenes"][scene].is_object() {
        skin_files::files(
            state,
            gateway,
            &format!("{key}-{scene}"),
            &row["scenes"][scene],
        )
        .await
    } else {
        skin_files::files(state, gateway, key, &row["files"]).await
    }
}

/// Replaces what the gateway says of a skin (`{key, skin_id, name, …}`) with the same plus its
/// pictures as files of this node, when it is a skin of the shop.
pub(crate) async fn add_files(
    state: &ControlPlaneState,
    gateway: &LedgerClient,
    shop: &Value,
    skin: &mut Value,
) {
    let Some(row) = ["key", "skin_id"]
        .into_iter()
        .find_map(|field| shop_row(shop, skin[field].as_str()?))
    else {
        return;
    };
    if let Some(key) = row["key"].as_str()
        && let Some(files) = skin_files::files(state, gateway, key, &row["files"]).await
    {
        skin["files"] = files;
    }
}
