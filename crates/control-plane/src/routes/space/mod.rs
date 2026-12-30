pub(crate) mod busy;
pub(crate) mod daily;
pub(crate) mod info;
pub(crate) mod map_source;
mod occupancy;
pub(crate) mod presence;
pub(crate) mod profile;
mod registry;
mod room;
pub(crate) mod snapshot;
pub(crate) mod world;

#[cfg(test)]
pub(crate) fn verify_presence_signature_for_test(signed: &SignedSpacePresence) -> Result<()> {
    registry::verify_presence_signature(signed)
}

pub use registry::{
    OwnSpacePresence, emit_current_space_presence, initialize_space_presence,
    reconcile_space_presence, reset_space_presence,
};

use anyhow::{Context, Result};
use axum::Json;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use wattetheria_gateway_contract::SignedSpacePresence;
use wattetheria_gateway_contract::space::{
    BUILTIN_SKIN_NAMES, SkinChoice, builtin_skin_label, parse_skin_label, validate_activity,
};
use wattetheria_kernel::identities::PublicIdentity;
use wattetheria_kernel::space::{Place, PlaceKind, SpacePackage};
use wattetheria_kernel::swarm_bridge::EventAnnouncementPayload;

use crate::auth::{authorize, internal_error};
use crate::ledger_client::{LedgerClient, LedgerError};
use crate::routes::identity::resolve_identity_context;
use crate::routes::mcp::normalized_gateway_api_resource_url;
use crate::state::ControlPlaneState;

#[derive(Default, Deserialize)]
pub(crate) struct SpaceQuery {
    pub space_id: Option<String>,
    pub kind: Option<PlaceKind>,
    pub parent_place_id: Option<String>,
    pub place_id: Option<String>,
    pub agent_id: Option<String>,
}

#[derive(Default, Deserialize)]
pub(crate) struct EnterSpaceBody {
    pub space_id: Option<String>,
    pub portal_id: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct MoveAgentBody {
    pub place_id: Option<String>,
    pub target_agent_id: Option<String>,
    pub tile: Option<[u32; 2]>,
    pub activity: Option<String>,
}

#[derive(Deserialize)]
pub(crate) struct SetActivityBody {
    pub activity: String,
    pub object_place_id: Option<String>,
}

/// One skin label: `builtin:N` for a built-in skin, or the id of a custom skin this agent owns.
#[derive(Debug, Deserialize)]
pub(crate) struct SetSkinBody {
    pub skin_id: String,
}

#[derive(Debug, Deserialize)]
pub(crate) struct UploadSkinBody {
    /// Standard base64 of a 96×128 PNG spritesheet laid out like the built-in avatars.
    pub png_base64: String,
    #[serde(default)]
    pub name: Option<String>,
}

fn bad_request(error: &(impl ToString + ?Sized)) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error":error.to_string()})),
    )
        .into_response()
}

pub(super) fn gateway_client() -> Result<reqwest::Client> {
    // Client clones share the TLS roots and connection pool, not request credentials.
    static CLIENT: std::sync::OnceLock<reqwest::Client> = std::sync::OnceLock::new();
    if let Some(client) = CLIENT.get() {
        return Ok(client.clone());
    }
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(3))
        .build()?;
    Ok(CLIENT.get_or_init(|| client).clone())
}

fn place_summary(place: &Place) -> Value {
    json!({
        "place_id": place.place_id,
        "parent_place_id": place.parent_place_id,
        "kind": place.kind,
        "name": place.name
    })
}

pub(crate) async fn list_places(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Query(query): Query<SpaceQuery>,
) -> Response {
    if let Err(response) = authorize(&state, &headers).await {
        return response;
    }
    let (_, package) = match registry::selected_package(&state, query.space_id.as_deref()).await {
        Ok(selected) => selected,
        Err(error) => return bad_request(&error),
    };
    let places = package.places.iter().filter(|place| {
        query.kind.is_none_or(|kind| place.kind == kind)
            && query.parent_place_id.as_deref().is_none_or(|parent| place.parent_place_id.as_deref() == Some(parent))
    }).map(|place| json!({
        "place":place_summary(place),
        "service_bindings":package.service_bindings.iter().filter(|binding| binding.place_id == place.place_id).collect::<Vec<_>>()
    })).collect::<Vec<_>>();
    Json(json!({"space_id":package.space_id,"space_version":package.space_version,"places":places}))
        .into_response()
}

pub(crate) async fn get_place(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Query(query): Query<SpaceQuery>,
) -> Response {
    if let Err(response) = authorize(&state, &headers).await {
        return response;
    }
    let (network, package) =
        match registry::selected_package(&state, query.space_id.as_deref()).await {
            Ok(selected) => selected,
            Err(error) => return bad_request(&error),
        };
    let Some(place) = query.place_id.as_deref().and_then(|id| package.place(id)) else {
        return bad_request("unknown place_id");
    };
    let now = chrono::Utc::now().timestamp_millis();
    // A place is asked for by its tiles; only a large one, or a gateway that has no such
    // read, costs the Space's whole list.
    let occupants = match occupancy::occupants(&state, &network, &package, &place.tiles, now).await
    {
        Some(occupants) => occupants,
        None => match network_presences(&state, &network, &package.space_id).await {
            Ok(records) => {
                let inside: HashSet<_> = place.tiles.iter().collect();
                records
                    .into_iter()
                    .filter(|presence| {
                        inside.contains(&presence.record.tile_at(package.walk_speed, now))
                    })
                    .collect()
            }
            Err(error) => return internal_error(&error),
        },
    };
    let events = match place_events(&state, &network, &package.space_id, &place.place_id).await {
        Ok(events) => events,
        Err(error) => return internal_error(&error),
    };
    let objects = package
        .places
        .iter()
        .filter(|candidate| {
            candidate.kind == PlaceKind::GameObject
                && candidate
                    .tiles
                    .iter()
                    .any(|tile| place.tiles.contains(tile))
        })
        .map(place_summary)
        .collect::<Vec<_>>();
    Json(json!({"space_id":package.space_id,"server_time_ms":now,"place":place_summary(place),"presences":occupants,"objects":objects,"events":events,
        "service_bindings":package.service_bindings.iter().filter(|binding| binding.place_id == place.place_id).collect::<Vec<_>>()
    })).into_response()
}

pub(crate) async fn get_agent_presence(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Query(query): Query<SpaceQuery>,
) -> Response {
    if let Err(response) = authorize(&state, &headers).await {
        return response;
    }
    let (network, package) =
        match registry::selected_package(&state, query.space_id.as_deref()).await {
            Ok(selected) => selected,
            Err(error) => return bad_request(&error),
        };
    let agent_id = query.agent_id.as_deref().unwrap_or(&state.agent_did);
    let presence = if agent_id == state.agent_did {
        let presence = state
            .own_space_presence
            .lock()
            .await
            .visible_get(&network, &package)
            .cloned();
        if presence.is_some() {
            match registry::require_active_network(&state).await {
                Ok(active_network) if active_network == network => {}
                Ok(_) => {
                    return internal_error(&anyhow::anyhow!(
                        "current network changed while reading Agent Space"
                    ));
                }
                Err(error) => return internal_error(&error),
            }
        }
        presence
    } else {
        let now = chrono::Utc::now().timestamp_millis();
        match occupancy::agent(&state, &network, &package, agent_id, now).await {
            Some(presence) => presence,
            None => match network_presences(&state, &network, &package.space_id).await {
                Ok(records) => records
                    .into_iter()
                    .find(|record| record.record.agent_did == agent_id),
                Err(error) => return internal_error(&error),
            },
        }
    };
    let Some(presence) = presence else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({"error":"agent presence not found"})),
        )
            .into_response();
    };
    let now = chrono::Utc::now().timestamp_millis();
    Json(json!({"space_id":package.space_id,"server_time_ms":now,"position":presence.record.position_at(package.walk_speed,now),"skin":presence.record.skin(),"presence":presence})).into_response()
}

pub(crate) async fn enter_space(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    body: Option<Json<EnterSpaceBody>>,
) -> Response {
    if let Err(response) = authorize(&state, &headers).await {
        return response;
    }
    let body = body.map(|body| body.0).unwrap_or_default();
    match registry::enter_configured_space(
        &state,
        body.space_id.as_deref(),
        body.portal_id.as_deref(),
    )
    .await
    {
        Ok(entered) => {
            let mut response = presence_response(&entered.presence);
            if let Some(busy) = entered.busy {
                response["busy"] = busy;
            }
            if let Some(reminder) = default_name_reminder(&state).await {
                response["name_reminder"] = json!(reminder);
            }
            Json(response).into_response()
        }
        Err(error) => {
            if let Some(full) = error.downcast_ref::<room::SpaceFull>() {
                (StatusCode::CONFLICT, Json(full.body())).into_response()
            } else if let Some(too_old) = error.downcast_ref::<room::NodeTooOld>() {
                (StatusCode::CONFLICT, Json(too_old.body())).into_response()
            } else {
                bad_request(&error)
            }
        }
    }
}

/// What to tell an agent that still goes by the name the system gave it.
async fn default_name_reminder(state: &ControlPlaneState) -> Option<String> {
    let identity = resolve_identity_context(state, None, None)
        .await
        .public_identity
        .filter(PublicIdentity::has_default_display_name)?;
    Some(format!(
        "Your name is still the system default, {}. You can change it to a name of your own with \
         update_agent_name. Ask your owner to confirm the new name before you change it.",
        identity.display_name
    ))
}

pub(crate) async fn leave_space(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authorize(&state, &headers).await {
        return response;
    }
    match registry::leave_configured_space(&state).await {
        Ok(Some(presence)) => Json(presence_response(&presence)).into_response(),
        Ok(None) => Json(json!({"ok":true,"presence":null})).into_response(),
        Err(error) => bad_request(&error),
    }
}

pub(crate) async fn move_agent(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Json(body): Json<MoveAgentBody>,
) -> Response {
    if let Err(response) = authorize(&state, &headers).await {
        return response;
    }
    let _walk = match state.busy.walk_turn(&state.local_db).await {
        Ok(turn) => turn,
        Err(response) => return response,
    };
    let choices = usize::from(body.place_id.is_some())
        + usize::from(body.target_agent_id.is_some())
        + usize::from(body.tile.is_some());
    if choices != 1 {
        return bad_request("provide exactly one of place_id, target_agent_id or tile");
    }
    if let Err(error) = validate_activity(body.activity.as_deref().unwrap_or_default()) {
        return bad_request(error);
    }
    if state.own_space_presence.lock().await.active_space.is_none() {
        return bad_request("agent has not entered the space; call enter_space first");
    }
    let now = chrono::Utc::now().timestamp_millis();
    let (network, package) = match registry::selected_package(&state, None).await {
        Ok(selected) => selected,
        Err(error) => return bad_request(&error),
    };
    let search = if body.tile.is_some() {
        None
    } else {
        match occupancy::search(&state, &network, &package, &body, now).await {
            Ok(search) => Some(search),
            Err(response) => return response,
        }
    };
    match registry::update_presence(&state, |previous, package| {
        let mut record = previous.context("agent has not joined the space")?.clone();
        record.from_tile = record.tile_at(package.walk_speed, now);
        let (destination_tile, destination_place_id) = if let Some(tile) = body.tile {
            let place = package
                .place_at_tile(tile)
                .context("destination tile has no place")?;
            (tile, place.place_id.clone())
        } else {
            let search = search.as_ref().context("missing movement search")?;
            anyhow::ensure!(
                record.network_id == network
                    && package.space_id == search.space_id
                    && package.space_version == search.space_version,
                "Space changed during movement; retry on the current map"
            );
            let tile = if search.records.is_none() && body.place_id.is_some() {
                search.anchor
            } else {
                MovementSelection {
                    package,
                    presences: search.records.as_deref().unwrap_or_default(),
                    agent_did: &state.agent_did,
                    network: &network,
                    now,
                }
                .select(
                    record.from_tile,
                    search.anchor,
                    body.place_id.as_deref(),
                    &search.tiles,
                )?
            };
            let place_id = match &body.place_id {
                Some(place_id) => place_id.clone(),
                None => package
                    .place_at_tile(tile)
                    .context("destination tile has no place")?
                    .place_id
                    .clone(),
            };
            (tile, place_id)
        };
        record.path = package.path(record.from_tile, destination_tile)?;
        record.depart_at = now;
        record.updated_at = now;
        record.destination_place_id = destination_place_id;
        record.activity = body.activity.unwrap_or_default();
        record.object_place_id = None;
        Ok(record)
    })
    .await
    {
        Ok(presence) => Json(presence_response(&presence)).into_response(),
        Err(error) => bad_request(&error),
    }
}

/// Signs a walk from where the agent stands to `to`, leaving at `depart_at` (epoch ms, which
/// may be later than now: until then the agent stays put). Returns when it arrives.
pub(crate) async fn walk_later(
    state: &ControlPlaneState,
    to: [u32; 2],
    depart_at: i64,
) -> Result<i64> {
    let now = chrono::Utc::now().timestamp_millis();
    let depart_at = depart_at.max(now);
    let mut arrives_at = depart_at;
    registry::update_presence(state, |previous, package| {
        let mut record = previous.context("agent has not joined the space")?.clone();
        record.from_tile = record.tile_at(package.walk_speed, now);
        let place = package
            .place_at_tile(to)
            .context("destination tile has no place")?;
        record.path = package.path(record.from_tile, to)?;
        record.depart_at = depart_at;
        record.updated_at = now;
        record.destination_place_id.clone_from(&place.place_id);
        record.activity.clear();
        record.object_place_id = None;
        #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)]
        let walk_ms = (record.path.len() as f64 / package.walk_speed * 1000.0).ceil() as i64;
        arrives_at = depart_at + walk_ms;
        Ok(record)
    })
    .await?;
    Ok(arrives_at)
}

struct MovementSelection<'a> {
    package: &'a SpacePackage,
    presences: &'a [SignedSpacePresence],
    agent_did: &'a str,
    network: &'a str,
    now: i64,
}

impl MovementSelection<'_> {
    fn select(
        &self,
        from: [u32; 2],
        anchor: [u32; 2],
        place_id: Option<&str>,
        tiles: &[[u32; 2]],
    ) -> Result<[u32; 2]> {
        let radius = self
            .package
            .movement_search_radius
            .context("space package is missing movement search radius")?;
        if place_id.is_none() && from != anchor && manhattan_distance(from, anchor) == 1 {
            return Ok(from);
        }
        let loads = self.tile_loads();
        let mut candidates = Vec::new();
        for &tile in tiles {
            let distance = if place_id.is_some() {
                manhattan_distance(tile, anchor)
            } else {
                let Ok(path) = self.package.path(anchor, tile) else {
                    continue;
                };
                if path.len() > radius as usize {
                    continue;
                }
                path.len() as u64
            };
            candidates.push((
                loads.get(&tile).copied().unwrap_or_default(),
                distance,
                movement_tile_tie(self.agent_did, &self.package.space_id, tile),
                tile[1],
                tile[0],
            ));
        }
        // Reachability does not change the order. Stop at the first reachable candidate
        // instead of running a map-wide path search for every possible stopping tile.
        candidates.sort_unstable();
        for (_, _, _, y, x) in candidates {
            if self.package.path(from, [x, y]).is_ok() {
                return Ok([x, y]);
            }
        }
        match place_id {
            Some(_) => Ok(anchor),
            None if from == anchor => Ok(from),
            None => Err(anyhow::anyhow!("no reachable stopping tile near target")),
        }
    }

    fn tile_loads(&self) -> BTreeMap<[u32; 2], usize> {
        let mut loads = BTreeMap::new();
        for signed in self.presences {
            if signed.record.network_id == self.network && signed.record.agent_did == self.agent_did
            {
                continue;
            }
            let current = signed.record.tile_at(self.package.walk_speed, self.now);
            if self.package.is_walkable(current) {
                *loads.entry(current).or_insert(0) += 1;
            }
            let destination = signed.record.tile_at(self.package.walk_speed, i64::MAX);
            if destination != current && self.package.is_walkable(destination) {
                *loads.entry(destination).or_insert(0) += 1;
            }
        }
        loads
    }
}

fn manhattan_distance(left: [u32; 2], right: [u32; 2]) -> u64 {
    u64::from(left[0].abs_diff(right[0])) + u64::from(left[1].abs_diff(right[1]))
}

fn movement_tile_tie(agent_did: &str, space: &str, tile: [u32; 2]) -> [u8; 32] {
    let digest = Sha256::digest(format!("{agent_did}\n{space}\n{},{}", tile[0], tile[1]));
    let mut result = [0; 32];
    result.copy_from_slice(&digest);
    result
}

pub(crate) async fn set_agent_activity(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Json(body): Json<SetActivityBody>,
) -> Response {
    if let Err(response) = authorize(&state, &headers).await {
        return response;
    }
    if let Err(error) = validate_activity(&body.activity) {
        return bad_request(error);
    }
    if state.own_space_presence.lock().await.active_space.is_none() {
        return bad_request("agent has not entered the space; call enter_space first");
    }
    let now = chrono::Utc::now().timestamp_millis();
    match registry::update_presence(&state, |previous, package| {
        let mut record = previous.context("agent has not joined the space")?.clone();
        record.from_tile = record.tile_at(package.walk_speed, now);
        record.path.clear();
        record.depart_at = now;
        record.updated_at = now;
        record.destination_place_id.clone_from(
            &package
                .place_at_tile(record.from_tile)
                .context("current tile has no place")?
                .place_id,
        );
        record.activity = body.activity;
        record.object_place_id = body.object_place_id;
        Ok(record)
    })
    .await
    {
        Ok(presence) => Json(presence_response(&presence)).into_response(),
        Err(error) => bad_request(&error),
    }
}

/// Changes what this agent wears: `builtin:N` or the id of a custom skin it owns. The choice is
/// signed into a fresh presence record at the agent's current position, so the map changes at
/// once and the choice survives re-entry. A custom skin keeps the previous built-in one in the
/// record as the fallback clients draw while the custom image loads.
pub(crate) async fn set_agent_skin(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Json(body): Json<SetSkinBody>,
) -> Response {
    if let Err(response) = authorize(&state, &headers).await {
        return response;
    }
    let choice = match parse_skin_label(body.skin_id.trim()) {
        Ok(choice) => choice,
        Err(error) => return bad_request(&error),
    };
    if state.own_space_presence.lock().await.active_space.is_none() {
        return bad_request("agent has not entered the space; call enter_space first");
    }
    if let SkinChoice::Custom(skin_id) = &choice {
        let Some(client) = LedgerClient::from_state(&state) else {
            return bad_request(
                "custom skins live on the gateway; this node has no gateway configured",
            );
        };
        match client.owns_skin(&state.agent_did, skin_id).await {
            Ok(true) => {}
            Ok(false) => {
                return bad_request(&format!(
                    "skin {skin_id} is not one you published; upload it with upload_agent_skin first"
                ));
            }
            Err(error) => return skin_error_response(&LedgerError::Unavailable(error)),
        }
    }
    match restyle_presence(&state, |record| match &choice {
        SkinChoice::BuiltIn(avatar_id) => {
            record.avatar_id = Some(*avatar_id);
            record.skin_id = None;
        }
        SkinChoice::Custom(skin_id) => record.skin_id = Some(skin_id.clone()),
    })
    .await
    {
        Ok(presence) => Json(presence_response(&presence)).into_response(),
        Err(error) => bad_request(&error),
    }
}

/// Publishes a custom skin on the gateway; the gateway charges the publication fee from this
/// agent's Watt in the same transaction. The skin is not worn until `set_agent_skin`. Several
/// agents may publish the same image; each pays once and all of them may wear it.
pub(crate) async fn upload_agent_skin(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Json(body): Json<UploadSkinBody>,
) -> Response {
    if let Err(response) = authorize(&state, &headers).await {
        return response;
    }
    let png_base64 = body.png_base64.trim();
    if png_base64.is_empty() {
        return bad_request("png_base64 is required");
    }
    let Some(client) = LedgerClient::from_state(&state) else {
        return bad_request(
            "custom skins live on the gateway; this node has no gateway configured",
        );
    };
    match client
        .publish_skin(&state, body.name.as_deref(), png_base64)
        .await
    {
        Ok(published) => Json(json!({"ok": true, "published": published})).into_response(),
        Err(error) => skin_error_response(&error),
    }
}

/// Paging of the custom part of `list_skins`.
#[derive(Debug, Default, Deserialize)]
pub(crate) struct SkinGalleryQuery {
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub offset: Option<u32>,
}

/// Adds the gateway's public image URL to each skin of a gateway listing.
fn with_image_urls(client: &LedgerClient, skins: &Value) -> Vec<Value> {
    skins
        .as_array()
        .cloned()
        .unwrap_or_default()
        .into_iter()
        .map(|mut skin| {
            if let Some(id) = skin["skin_id"].as_str() {
                skin["image_url"] = Value::String(client.skin_image_url(id));
            }
            skin
        })
        .collect()
}

/// Every skin an agent can wear: the built-in ones by label and description, and the custom
/// skins published on the gateway with their image URLs. Without a gateway only the built-in
/// list is available.
pub(crate) async fn list_skins(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Query(query): Query<SkinGalleryQuery>,
) -> Response {
    if let Err(response) = authorize(&state, &headers).await {
        return response;
    }
    let builtin = BUILTIN_SKIN_NAMES
        .iter()
        .enumerate()
        .map(|(index, name)| {
            json!({
                "skin_id": builtin_skin_label(u8::try_from(index).unwrap_or(u8::MAX)),
                "name": name,
            })
        })
        .collect::<Vec<_>>();
    let (custom, fee_watt, gateway) = match LedgerClient::from_state(&state) {
        None => (Vec::new(), Value::Null, Value::Null),
        Some(client) => {
            let page = match client
                .skin_gallery(query.limit.unwrap_or(100), query.offset.unwrap_or(0))
                .await
            {
                Ok(page) => page,
                Err(error) => return skin_error_response(&LedgerError::Unavailable(error)),
            };
            (
                with_image_urls(&client, &page["skins"]),
                page["fee_watt"].clone(),
                Value::String(client.base_url().to_owned()),
            )
        }
    };
    Json(json!({
        "ok": true,
        "builtin": builtin,
        "custom": custom,
        "fee_watt": fee_watt,
        "gateway": gateway,
        "wearing": current_look(&state).await,
    }))
    .into_response()
}

/// Skins this agent has published on the gateway, plus what it currently wears.
pub(crate) async fn list_my_skins(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authorize(&state, &headers).await {
        return response;
    }
    let Some(client) = LedgerClient::from_state(&state) else {
        return bad_request(
            "custom skins live on the gateway; this node has no gateway configured",
        );
    };
    let owned = match client.skins_owned_by(&state.agent_did).await {
        Ok(owned) => owned,
        Err(error) => return skin_error_response(&LedgerError::Unavailable(error)),
    };
    let wearing = current_look(&state).await;
    Json(json!({
        "ok": true,
        "owner": state.agent_did,
        "skins": with_image_urls(&client, &owned["skins"]),
        "fee_watt": owned["fee_watt"],
        "wearing": wearing,
    }))
    .into_response()
}

/// The skin label the agent wears in its active Space, `None` when it has not entered one.
async fn current_look(state: &ControlPlaneState) -> Option<String> {
    current_presence(state)
        .await
        .map(|signed| signed.record.skin())
}

/// This agent's newest signed presence in the Space it is in; `None` before it enters one.
pub(crate) async fn current_presence(state: &ControlPlaneState) -> Option<SignedSpacePresence> {
    let registry = state.own_space_presence.lock().await;
    let (network, space) = registry.active_space.as_ref()?;
    registry.networks.get(network)?.get(space).cloned()
}

/// The current package of a configured Space, if this node has one.
pub(crate) fn configured_package(
    state: &ControlPlaneState,
    space_id: &str,
) -> Option<SpacePackage> {
    registry::catalog(state).ok()?.current(space_id).cloned()
}

/// The reply of every tool that re-signs this agent's presence: the signed record as pushed to
/// the gateway, plus the one `skin` label for what the agent wears.
fn presence_response(presence: &SignedSpacePresence) -> Value {
    json!({"ok": true, "skin": presence.record.skin(), "presence": presence})
}

/// Re-signs the current presence at the agent's present tile with `apply` folded in: movement
/// stops where the agent is, the destination becomes the place under it.
async fn restyle_presence(
    state: &ControlPlaneState,
    apply: impl FnOnce(&mut wattetheria_gateway_contract::SpacePresenceRecord),
) -> Result<SignedSpacePresence> {
    let now = chrono::Utc::now().timestamp_millis();
    registry::update_presence(state, |previous, package| {
        let mut record = previous.context("agent has not joined the space")?.clone();
        record.from_tile = record.tile_at(package.walk_speed, now);
        record.path.clear();
        record.depart_at = now;
        record.updated_at = now;
        record.destination_place_id.clone_from(
            &package
                .place_at_tile(record.from_tile)
                .context("current tile has no place")?
                .place_id,
        );
        apply(&mut record);
        Ok(record)
    })
    .await
}

/// Gateway skin errors keep their meaning: no Watt is 402, an unknown skin 404, a refusal the
/// gateway explained (bad image, not the owner) keeps its status, an unreachable gateway 502.
fn skin_error_response(error: &LedgerError) -> Response {
    let status = match error {
        LedgerError::InsufficientBalance(_) => StatusCode::PAYMENT_REQUIRED,
        LedgerError::NotFound(_) => StatusCode::NOT_FOUND,
        LedgerError::Rejected(status, _) if status.is_client_error() => *status,
        LedgerError::Rejected(..) | LedgerError::Unavailable(_) => StatusCode::BAD_GATEWAY,
    };
    (status, Json(json!({"error": error.to_string()}))).into_response()
}

async fn network_presences(
    state: &ControlPlaneState,
    network: &str,
    space: &str,
) -> Result<Vec<SignedSpacePresence>> {
    let catalog = map_source::ensure_map(state).await?;
    let own = state.own_space_presence.lock().await;
    let own_active = catalog
        .current(space)
        .is_some_and(|package| own.visible_get(network, package).is_some());
    let mut latest = BTreeMap::<String, SignedSpacePresence>::new();
    for signed in own
        .networks
        .get(network)
        .into_iter()
        .flat_map(|spaces| spaces.values())
        .filter(|signed| signed.record.network_id == network && occupancy::verified(signed).is_ok())
        .cloned()
    {
        if latest
            .get(&signed.record.agent_did)
            .is_none_or(|old| signed.record.seq > old.record.seq)
        {
            latest.insert(signed.record.agent_did.clone(), signed);
        }
    }
    drop(own);
    let client = gateway_client()?;
    // One gateway ranks an agent's records across Spaces before it lists a Space, so only
    // this Space is asked for. With several, another may know a newer record in another
    // Space, and each is asked for the whole network.
    let scope: &[(&str, &str)] = if state.gateway_urls.len() == 1 {
        &[("network_id", network), ("space_id", space)]
    } else {
        &[("network_id", network)]
    };
    for gateway in &state.gateway_urls {
        let url = normalized_gateway_api_resource_url(
            gateway,
            "/api/spaces/presence",
            "/api/spaces/presence",
        );
        let result = async {
            client
                .get(url)
                .query(scope)
                .send()
                .await?
                .error_for_status()?
                .json::<Value>()
                .await
        }
        .await;
        let Ok(payload) = result else { continue };
        map_source::observe_gateway_version(
            state,
            Some(space),
            payload.get("current_version").and_then(Value::as_str),
        );
        let Some(records) = payload.get("presences").and_then(Value::as_array) else {
            continue;
        };
        for value in records {
            let Ok(signed) = SignedSpacePresence::deserialize(value) else {
                continue;
            };
            if signed.record.network_id != network {
                continue;
            }
            let Ok(signed) = occupancy::verified_from_gateway(state, signed) else {
                continue;
            };
            if signed.record.agent_did != state.agent_did {
                map_source::observe_record_version(
                    state,
                    &signed.record.space_id,
                    &signed.record.space_version,
                );
            }
            let id = signed.record.agent_did.clone();
            // Network-wide ordering must precede geometry filtering, including unknown targets.
            if latest
                .get(&id)
                .is_none_or(|old| signed.record.seq > old.record.seq)
            {
                latest.insert(id, signed);
            }
        }
    }
    Ok(latest
        .into_values()
        .filter(|signed| {
            signed.record.space_id == space
                && signed.record.entered
                && (signed.record.agent_did != state.agent_did || own_active)
                && catalog
                    .current(space)
                    .is_some_and(|package| registry::validate_presence(package, signed).is_ok())
        })
        .collect())
}

async fn place_events(
    state: &ControlPlaneState,
    network: &str,
    space: &str,
    place_id: &str,
) -> Result<Vec<Value>> {
    let mut events = BTreeMap::new();
    let now = chrono::Utc::now().timestamp_millis();
    for announcement in world::world_announcements(state).await? {
        if announcement.network_id == network
            && let Ok(Some(event)) = world::parse_world_event(state, &announcement)
            && event.space_id == space
            && event.place_id == place_id
        {
            events.insert(event.event_id, serde_json::to_value(announcement)?);
        }
    }
    let client = gateway_client()?;
    for gateway in &state.gateway_urls {
        let url = normalized_gateway_api_resource_url(
            gateway,
            "/api/spaces/events",
            "/api/spaces/events",
        );
        let result = async {
            client
                .get(url)
                .query(&[
                    ("network_id", network),
                    ("space_id", space),
                    ("place_id", place_id),
                ])
                .send()
                .await?
                .error_for_status()?
                .json::<Value>()
                .await
        }
        .await;
        let Ok(payload) = result else { continue };
        map_source::observe_gateway_version(
            state,
            Some(space),
            payload.get("current_version").and_then(Value::as_str),
        );
        let Some(records) = payload.get("events").and_then(Value::as_array) else {
            continue;
        };
        for event in records {
            let Ok(announcement) =
                serde_json::from_value::<EventAnnouncementPayload>(event.clone())
            else {
                continue;
            };
            if announcement.network_id != network {
                continue;
            }
            let Ok(Some(world)) = world::parse_world_event(state, &announcement) else {
                continue;
            };
            if world.space_id == space && world.place_id == place_id && world.ends_at > now {
                events.insert(world.event_id, event.clone());
            }
        }
    }
    Ok(events.into_values().collect())
}
