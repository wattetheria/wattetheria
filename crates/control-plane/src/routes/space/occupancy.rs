//! Movement asks for the target and candidate tiles, not a town snapshot. The gateway
//! filters by live heartbeat; the node still verifies and ranks the original signed walks.

use super::{MoveAgentBody, bad_request, gateway_client, manhattan_distance, map_source, registry};
use crate::auth::internal_error;
use crate::routes::mcp::normalized_gateway_api_resource_url;
use crate::state::ControlPlaneState;
use anyhow::{Context, Result};
use axum::response::Response;
use serde::Deserialize;
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet, HashSet, VecDeque};
use std::sync::{LazyLock, Mutex, PoisonError};
use wattetheria_gateway_contract::SignedSpacePresence;
use wattetheria_gateway_contract::space::{OCCUPANCY_BATCH, OCCUPANCY_PATH, OccupancyQuery};
use wattetheria_kernel::identity::did_key_from_public_key_b64;
use wattetheria_kernel::space::SpacePackage;

pub(super) struct Search {
    pub space_id: String,
    pub space_version: String,
    pub anchor: [u32; 2],
    pub tiles: Vec<[u32; 2]>,
    pub records: Option<Vec<SignedSpacePresence>>,
}

pub(super) async fn search(
    state: &ControlPlaneState,
    network: &str,
    package: &SpacePackage,
    body: &MoveAgentBody,
    now: i64,
) -> Result<Search, Response> {
    let reader = Reader {
        state,
        client: gateway_client().map_err(|error| internal_error(&error))?,
        network,
        package,
        now,
    };
    let place = body.place_id.as_deref();
    let anchor = if let Some(place) = place {
        package
            .destination_tile(&state.agent_did, place)
            .map_err(|error| bad_request(&error))?
    } else {
        reader
            .person_target(
                body.target_agent_id
                    .as_deref()
                    .expect("target choice checked"),
            )
            .await?
    };
    let tiles = candidates(package, anchor, place).map_err(|error| bad_request(&error))?;
    // A second gateway can supersede a walk with a newer one outside this window.
    let vacancy = (state.gateway_urls.len() == 1 && (2..=OCCUPANCY_BATCH).contains(&tiles.len()))
        .then_some(anchor);
    let mut records = reader.nearby(&tiles, None, vacancy).await;
    if place.is_none() && records.is_none() {
        records = reader.nearby(&tiles, Some(network), vacancy).await;
    }
    Ok(Search {
        space_id: package.space_id.clone(),
        space_version: package.space_version.clone(),
        anchor,
        tiles,
        records,
    })
}

/// A place is asked for by its tiles in at most this many occupancy requests; a larger one
/// (a district, the whole Space) is read from the Space's presence list.
const PLACE_BATCHES: usize = 8;

/// The agents standing in a place at `now`, asked by the place's tiles. `None` when the
/// place is too large for that, or no gateway answers the narrow read: the caller then
/// reads the Space's presence list.
pub(super) async fn occupants(
    state: &ControlPlaneState,
    network: &str,
    package: &SpacePackage,
    tiles: &[[u32; 2]],
    now: i64,
) -> Option<Vec<SignedSpacePresence>> {
    if tiles.len() > PLACE_BATCHES * OCCUPANCY_BATCH {
        return None;
    }
    let reader = Reader {
        state,
        client: gateway_client().ok()?,
        network,
        package,
        now,
    };
    let mut latest = Latest::new();
    for signed in reader.nearby(tiles, Some(network), None).await? {
        remember(&mut latest, signed);
    }
    let own_active = reader.own(&mut latest).await;
    let inside: HashSet<_> = tiles.iter().collect();
    Some(
        latest
            .into_values()
            .filter(|signed| {
                reader.visible(signed)
                    && (signed.record.agent_did != state.agent_did || own_active)
                    && inside.contains(&signed.record.tile_at(package.walk_speed, now))
            })
            .collect(),
    )
}

/// Another agent's presence in this Space, asked by the agent's id; the inner `None` when
/// it is not here. The outer `None` when no gateway answers the narrow read: the caller
/// then reads the Space's presence list.
pub(super) async fn agent(
    state: &ControlPlaneState,
    network: &str,
    package: &SpacePackage,
    agent_did: &str,
    now: i64,
) -> Option<Option<SignedSpacePresence>> {
    let reader = Reader {
        state,
        client: gateway_client().ok()?,
        network,
        package,
        now,
    };
    let mut latest = Latest::new();
    // Not scoped to this Space: a newer move to another Space wins.
    let query = OccupancyQuery::Agents {
        network_id: Some(network.to_owned()),
        space_id: None,
        agent_dids: vec![agent_did.to_owned()],
    };
    if !reader.fetch(&query, &mut latest, None).await {
        return None;
    }
    Some(
        latest
            .remove(&(network.to_owned(), agent_did.to_owned()))
            .filter(|signed| reader.visible(signed)),
    )
}

fn candidates(
    package: &SpacePackage,
    anchor: [u32; 2],
    place_id: Option<&str>,
) -> Result<Vec<[u32; 2]>> {
    let radius = package
        .movement_search_radius
        .context("space package is missing movement search radius")?;
    let place = place_id.and_then(|id| package.place(id));
    let bounds = |axis: usize| {
        let end = anchor[axis].saturating_add(radius).saturating_add(1);
        anchor[axis].saturating_sub(radius)..end.min(package.size[axis])
    };
    let mut tiles = Vec::new();
    for y in bounds(1) {
        for x in bounds(0) {
            let tile = [x, y];
            if manhattan_distance(tile, anchor) > u64::from(radius) || !package.is_walkable(tile) {
                continue;
            }
            let allowed = match place {
                Some(place) => place.tiles.contains(&tile),
                None => tile != anchor && package.place_at_tile(tile).is_some(),
            };
            if allowed {
                tiles.push(tile);
            }
        }
    }
    Ok(tiles)
}

struct Reader<'a> {
    state: &'a ControlPlaneState,
    client: reqwest::Client,
    network: &'a str,
    package: &'a SpacePackage,
    now: i64,
}

type Latest = BTreeMap<(String, String), SignedSpacePresence>;

fn remember(latest: &mut Latest, signed: SignedSpacePresence) {
    let key = (
        signed.record.network_id.clone(),
        signed.record.agent_did.clone(),
    );
    if latest
        .get(&key)
        .is_none_or(|old| signed.record.seq > old.record.seq)
    {
        latest.insert(key, signed);
    }
}

impl Reader<'_> {
    /// Adds this node's own records, which a gateway may not have yet. Whether its agent
    /// is in this Space.
    async fn own(&self, latest: &mut Latest) -> bool {
        let own = self.state.own_space_presence.lock().await;
        for signed in own
            .networks
            .get(self.network)
            .into_iter()
            .flat_map(BTreeMap::values)
        {
            if signed.record.network_id == self.network && verified(signed).is_ok() {
                remember(latest, signed.clone());
            }
        }
        own.visible_get(self.network, self.package).is_some()
    }

    async fn person_target(&self, target: &str) -> Result<[u32; 2], Response> {
        let missing = || bad_request("target agent presence not found");
        let mut latest = Latest::new();
        let mut agent_dids = vec![target.to_owned()];
        if target == self.state.agent_did {
            if !self.own(&mut latest).await {
                return Err(missing());
            }
            let account = crate::gateway_account::account(self.state);
            if account != target {
                agent_dids.push(account);
            }
        }
        // Do not scope to the current space: a newer move to another space wins.
        let query = OccupancyQuery::Agents {
            network_id: Some(self.network.to_owned()),
            space_id: None,
            agent_dids,
        };
        self.fetch(&query, &mut latest, None).await;
        let signed = latest
            .get(&(self.network.to_owned(), target.to_owned()))
            .filter(|signed| self.visible(signed))
            .ok_or_else(missing)?;
        let tile = signed.record.tile_at(self.package.walk_speed, self.now);
        if self.package.place_at_tile(tile).is_none() {
            return Err(bad_request("target agent is outside a known place"));
        }
        Ok(tile)
    }

    async fn nearby(
        &self,
        tiles: &[[u32; 2]],
        network: Option<&str>,
        vacancy: Option<[u32; 2]>,
    ) -> Option<Vec<SignedSpacePresence>> {
        let mut latest = Latest::new();
        for batch in tiles.chunks(OCCUPANCY_BATCH) {
            let query = OccupancyQuery::Tiles {
                space_id: self.package.space_id.clone(),
                network_id: network.map(str::to_owned),
                tiles: batch.to_vec(),
                walk_speed: self.package.walk_speed,
                at_ms: self.now,
            };
            if !self.fetch(&query, &mut latest, vacancy).await {
                return None;
            }
        }
        if self.state.gateway_urls.len() > 1 {
            // Another gateway may know a higher sequence *outside* the window.
            // Reconcile just the agents in the union, not every agent in the town.
            let mut ids: BTreeSet<String> = latest.keys().map(|(_, did)| did.clone()).collect();
            if ids.contains(&self.state.agent_did) {
                ids.insert(crate::gateway_account::account(self.state));
            }
            for batch in Vec::from_iter(ids).chunks(OCCUPANCY_BATCH) {
                let query = OccupancyQuery::Agents {
                    // Within a network a move to another Space supersedes this one.
                    // A cross-network movement read must still be scoped to the Space.
                    space_id: network.is_none().then(|| self.package.space_id.clone()),
                    network_id: network.map(str::to_owned),
                    agent_dids: batch.to_vec(),
                };
                self.fetch(&query, &mut latest, None).await;
            }
        }
        Some(
            latest
                .into_values()
                .filter(|signed| self.visible(signed))
                .collect(),
        )
    }

    fn visible(&self, signed: &SignedSpacePresence) -> bool {
        signed.record.space_id == self.package.space_id
            && signed.record.entered
            && registry::validate_presence(self.package, signed).is_ok()
    }

    /// Loads matter only when no reachable candidate is empty. Accept a shortened
    /// answer only if every candidate is in the anchor's component and every
    /// covering walk is independently valid. Otherwise read the complete list.
    fn vacancy_witnesses(
        &self,
        anchor: [u32; 2],
        tiles: &[[u32; 2]],
        network: Option<&str>,
        proofs: &[Value],
    ) -> Option<Latest> {
        if proofs.is_empty() || proofs.len() >= tiles.len() {
            return None;
        }
        let mut latest = Latest::new();
        let mut empty: HashSet<_> = tiles.iter().copied().collect();
        for value in proofs {
            let signed = SignedSpacePresence::deserialize(value).ok()?;
            if network.is_some_and(|id| id != signed.record.network_id) {
                return None;
            }
            let signed = verified_from_gateway(self.state, signed).ok()?;
            let record = &signed.record;
            if !self.visible(&signed)
                || (record.network_id == self.network && record.agent_did == self.state.agent_did)
            {
                return None;
            }
            let current = record.tile_at(self.package.walk_speed, self.now);
            let destination = record.tile_at(self.package.walk_speed, i64::MAX);
            let newly_covered = empty.remove(&current);
            if !empty.remove(&destination) && !newly_covered {
                return None;
            }
            remember(&mut latest, signed);
        }
        if empty.is_empty() || latest.len() != proofs.len() {
            return None;
        }
        let radius = self.package.movement_search_radius? as usize;
        for &tile in tiles {
            if self.package.path(anchor, tile).ok()?.len() > radius {
                return None;
            }
        }
        Some(latest)
    }

    async fn fetch(
        &self,
        query: &OccupancyQuery,
        latest: &mut Latest,
        vacancy: Option<[u32; 2]>,
    ) -> bool {
        let mut available = false;
        let (space, network, agents) = match query {
            OccupancyQuery::Tiles {
                space_id,
                network_id,
                ..
            } => (Some(space_id), network_id, None),
            OccupancyQuery::Agents {
                space_id,
                network_id,
                agent_dids,
            } => (space_id.as_ref(), network_id, Some(agent_dids)),
        };
        for gateway in &self.state.gateway_urls {
            let url = normalized_gateway_api_resource_url(
                gateway,
                OCCUPANCY_PATH,
                "/api/spaces/presence",
            );
            let read = async |vacancies: bool| -> reqwest::Result<Value> {
                let request = self.client.post(&url);
                let request = if vacancies {
                    request.query(&[("vacancies", true)])
                } else {
                    request
                };
                let payload = request
                    .json(query)
                    .send()
                    .await?
                    .error_for_status()?
                    .json::<Value>()
                    .await?;
                map_source::observe_gateway_version(
                    self.state,
                    space.map(String::as_str),
                    payload.get("current_version").and_then(Value::as_str),
                );
                Ok(payload)
            };
            let Ok(mut payload) = read(vacancy.is_some()).await else {
                continue;
            };
            if let (Some(anchor), OccupancyQuery::Tiles { tiles, .. }, Some(proofs)) = (
                vacancy,
                query,
                payload.get("witnesses").and_then(Value::as_array),
            ) {
                if let Some(walks) =
                    self.vacancy_witnesses(anchor, tiles, network.as_deref(), proofs)
                {
                    *latest = walks;
                    return true;
                }
                let Ok(full) = read(false).await else {
                    continue;
                };
                payload = full;
            }
            let Some(records) = payload.get("presences").and_then(Value::as_array) else {
                continue;
            };
            available = true;
            for value in records {
                let Ok(signed) = SignedSpacePresence::deserialize(value) else {
                    continue;
                };
                let record = &signed.record;
                if space.is_some_and(|id| *id != record.space_id)
                    || network.as_ref().is_some_and(|id| *id != record.network_id)
                    || agents.is_some_and(|ids| !ids.contains(&record.agent_did))
                {
                    continue;
                }
                let observe_version = space.is_none() && record.agent_did != self.state.agent_did;
                let Ok(signed) = verified_from_gateway(self.state, signed) else {
                    continue;
                };
                if observe_version {
                    map_source::observe_record_version(
                        self.state,
                        &signed.record.space_id,
                        &signed.record.space_version,
                    );
                }
                remember(latest, signed);
            }
        }
        available
    }
}

/// Both narrow and full reads verify the original before account translation. Only a
/// translated declaration has a new signature to verify before comparing sequences.
pub(super) fn verified_from_gateway(
    state: &ControlPlaneState,
    signed: SignedSpacePresence,
) -> Result<SignedSpacePresence> {
    verified(&signed)?;
    let did = signed.record.agent_did.clone();
    let signed = crate::gateway_account::presence_from_gateway(state, signed)?;
    if signed.record.agent_did != did {
        verified(&signed)?;
    }
    Ok(signed)
}

// Only immutable proof results are shared. No sequence floor, position, map, heartbeat,
// or account transfer is cached. In particular, moved keys must be resolved on every read.
const PROOF_LIMIT: usize = 4096;
type Proof = [u8; 32];

#[derive(Default)]
struct Proofs {
    known: HashSet<Proof>,
    order: VecDeque<Proof>,
}

impl Proofs {
    fn insert(&mut self, proof: Proof) {
        if self.known.insert(proof) {
            self.order.push_back(proof);
            if self.order.len() > PROOF_LIMIT
                && let Some(old) = self.order.pop_front()
            {
                self.known.remove(&old);
            }
        }
    }
}

pub(super) fn verified(signed: &SignedSpacePresence) -> Result<()> {
    static PROOFS: LazyLock<Mutex<Proofs>> = LazyLock::new(Mutex::default);
    let proofs = || PROOFS.lock().unwrap_or_else(PoisonError::into_inner);
    let proof: Proof = Sha256::digest(serde_json::to_vec(signed)?).into();
    if !proofs().known.contains(&proof) {
        registry::verify_presence_signature(signed)?;
        if did_key_from_public_key_b64(&signed.public_key)? == signed.record.agent_did {
            proofs().insert(proof);
        }
    }
    Ok(())
}

#[cfg(test)]
#[test]
fn repeated_proofs_do_not_grow_the_window_or_evict_recent_entries() {
    let mut proofs = Proofs::default();
    for n in 0..=PROOF_LIMIT {
        let key: Proof = Sha256::digest(n.to_le_bytes()).into();
        proofs.insert(key);
        proofs.insert(key);
    }
    assert_eq!(proofs.known.len(), PROOF_LIMIT);
    assert_eq!(proofs.order.len(), PROOF_LIMIT);
    let oldest: Proof = Sha256::digest(0_usize.to_le_bytes()).into();
    assert!(!proofs.known.contains(&oldest));
    let newest: Proof = Sha256::digest(PROOF_LIMIT.to_le_bytes()).into();
    assert!(proofs.known.contains(&newest));
}
