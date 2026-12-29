use crate::routes::civilization::{
    reconcile_swarm_dm_messages, reconcile_swarm_dm_threads, reconcile_swarm_relationship_views,
};
use crate::routes::mcp::is_local_private_hive;
use crate::social_host::{load_social_identity_maps, resolve_social_local_context};
use crate::state::{ControlPlaneState, StreamEvent};
use anyhow::{Context, Result};
use chrono::Utc;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::task::JoinHandle;
use tokio::time::sleep;
use tonic::transport::{Channel, Endpoint};
use tonic::{Code, Request, Status};
use tracing::{debug, warn};
use wattetheria_kernel::civilization::topics::HiveProfile;
use wattetheria_kernel::local_db::LocalDb;
use wattetheria_kernel::swarm_sync::{
    SwarmSocialProjectionSnapshot, SwarmTaskRunProjectionSnapshot, SwarmTopicActivitySnapshot,
};

#[allow(
    clippy::doc_markdown,
    clippy::default_trait_access,
    clippy::too_many_lines
)]
#[allow(
    clippy::double_must_use,
    reason = "tonic generates async_trait methods"
)]
pub mod proto {
    tonic::include_proto!("wattswarm.wattetheria.sync");
}

use proto::wattetheria_sync_service_client::WattetheriaSyncServiceClient;
use proto::{ProjectionFrame, ProjectionStreamRequest, UpdateStartupGeoRequest};

const DEFAULT_POLL_INTERVAL_MS: u64 = 1_000;
const DEFAULT_STREAM_LIMIT: u32 = 50;
const TOPIC_SUPERVISOR_INTERVAL_SEC: u64 = 10;
const RECONNECT_DELAY_SEC: u64 = 2;
pub const DEFAULT_WATTSWARM_SYNC_GRPC_PORT: u16 = 7791;

const NETWORK_PROJECTION_CACHE_DOMAIN: &str = "wattswarm.sync.cache.network_projection";
const TASK_RUN_PROJECTION_CACHE_DOMAIN: &str = "wattswarm.sync.cache.task_run_projection";
const SYNC_CACHE_DB_FILE: &str = "wattswarm_sync_cache.db";
const CACHE_MAX_AGE_SEC: i64 = 30;

fn sync_cache_db_path(data_dir: &Path) -> PathBuf {
    data_dir.join("cache").join(SYNC_CACHE_DB_FILE)
}

fn open_sync_cache_db(data_dir: &Path) -> Result<Arc<LocalDb>> {
    Ok(Arc::new(LocalDb::open(sync_cache_db_path(data_dir))?))
}

#[must_use]
pub fn spawn_wattswarm_sync_bridge(
    state: ControlPlaneState,
    grpc_endpoint: Option<String>,
) -> Option<JoinHandle<()>> {
    let grpc_endpoint = grpc_endpoint
        .map(|endpoint| endpoint.trim().to_string())
        .filter(|endpoint| !endpoint.is_empty())?;
    let sync_cache_db = match open_sync_cache_db(&state.data_dir) {
        Ok(db) => Some(db),
        Err(error) => {
            warn!("open wattswarm sync cache db failed: {error:#}");
            None
        }
    };
    Some(tokio::spawn(async move {
        let board_subscription_task =
            tokio::spawn(run_board_subscription_until_done(state.clone()));
        let hive_state = state.clone();
        let hive_subscription_task = tokio::spawn(async move {
            while let Err(error) =
                crate::routes::topics::migrate_public_hive_subscriptions(&hive_state).await
            {
                debug!("Wattetheria Hive subscription upgrade will retry: {error:#}");
                sleep(Duration::from_secs(RECONNECT_DELAY_SEC)).await;
            }
        });
        let startup_geo_task = tokio::spawn(run_startup_geo_sync_until_done(
            state.clone(),
            grpc_endpoint.clone(),
        ));
        let network_task = tokio::spawn(run_network_projection_stream(
            state.clone(),
            grpc_endpoint.clone(),
            sync_cache_db.clone(),
        ));
        let task_run_task = tokio::spawn(run_task_run_projection_stream(
            state.clone(),
            grpc_endpoint.clone(),
            sync_cache_db.clone(),
        ));
        let social_task = tokio::spawn(run_social_projection_stream(
            state.clone(),
            grpc_endpoint.clone(),
        ));
        let topic_task = tokio::spawn(run_topic_projection_supervisor(
            state,
            grpc_endpoint,
            sync_cache_db,
        ));
        let _ = tokio::join!(
            board_subscription_task,
            hive_subscription_task,
            startup_geo_task,
            network_task,
            task_run_task,
            social_task,
            topic_task
        );
    }))
}

async fn run_board_subscription_until_done(state: ControlPlaneState) {
    loop {
        match crate::routes::board::ensure_startup_board_subscriptions(&state).await {
            Ok(()) => {
                debug!("Wattetheria Board startup subscriptions are ready");
                return;
            }
            Err(error) => {
                debug!("Wattetheria Board startup subscriptions will retry: {error:#}");
            }
        }
        sleep(Duration::from_secs(RECONNECT_DELAY_SEC)).await;
    }
}

async fn connect_client(grpc_endpoint: &str) -> Result<WattetheriaSyncServiceClient<Channel>> {
    let endpoint = Endpoint::from_shared(grpc_endpoint.to_string())
        .with_context(|| format!("invalid wattswarm sync gRPC endpoint {grpc_endpoint}"))?;
    let channel = endpoint
        .connect()
        .await
        .with_context(|| format!("connect wattswarm sync gRPC endpoint {grpc_endpoint}"))?;
    Ok(WattetheriaSyncServiceClient::new(channel))
}

async fn sync_wattswarm_startup_geo_once(
    grpc_endpoint: Option<String>,
    geo: &crate::state::NodeGeoLocation,
) -> Result<bool> {
    if geo.source != crate::state::GeoSource::IpApi {
        return Ok(false);
    }
    let Some(grpc_endpoint) = grpc_endpoint
        .map(|endpoint| endpoint.trim().to_string())
        .filter(|endpoint| !endpoint.is_empty())
    else {
        return Ok(false);
    };
    let mut client = connect_client(&grpc_endpoint).await?;
    let response = client
        .update_startup_geo(Request::new(startup_geo_request(geo)))
        .await
        .context("update wattswarm startup geo")?;
    Ok(response.into_inner().updated)
}

fn startup_geo_request(geo: &crate::state::NodeGeoLocation) -> UpdateStartupGeoRequest {
    UpdateStartupGeoRequest {
        latitude: geo.lat,
        longitude: geo.lng,
    }
}

async fn run_startup_geo_sync_until_done(state: ControlPlaneState, grpc_endpoint: String) {
    if state.geo_location.source != crate::state::GeoSource::IpApi {
        return;
    }
    loop {
        match sync_wattswarm_startup_geo_once(
            Some(grpc_endpoint.clone()),
            state.geo_location.as_ref(),
        )
        .await
        {
            Ok(updated) => {
                debug!(
                    updated,
                    "synced automatic geo location into wattswarm startup config"
                );
                return;
            }
            Err(error) => {
                debug!("wattswarm startup geo sync will retry: {error:#}");
            }
        }
        sleep(Duration::from_secs(RECONNECT_DELAY_SEC)).await;
    }
}

async fn run_network_projection_stream(
    state: ControlPlaneState,
    grpc_endpoint: String,
    sync_cache_db: Option<Arc<LocalDb>>,
) {
    loop {
        match network_projection_session(state.clone(), &grpc_endpoint, sync_cache_db.clone()).await
        {
            Ok(()) => debug!("wattswarm network projection stream closed cleanly"),
            Err(error) => warn!("wattswarm network projection stream failed: {error:#}"),
        }
        sleep(Duration::from_secs(RECONNECT_DELAY_SEC)).await;
    }
}

async fn network_projection_session(
    state: ControlPlaneState,
    grpc_endpoint: &str,
    sync_cache_db: Option<Arc<LocalDb>>,
) -> Result<()> {
    let mut client = connect_client(grpc_endpoint).await?;
    let request = Request::new(ProjectionStreamRequest {
        poll_interval_ms: DEFAULT_POLL_INTERVAL_MS,
        limit: DEFAULT_STREAM_LIMIT,
        feed_key: String::new(),
        scope_hint: String::new(),
        subscriber_node_id: String::new(),
        network_id: String::new(),
    });
    let mut stream = client
        .stream_network_projection(request)
        .await
        .context("open wattswarm network projection stream")?
        .into_inner();
    let mut controller_node_id_synced = false;
    while let Some(frame) = stream
        .message()
        .await
        .context("read wattswarm network projection frame")?
    {
        if !controller_node_id_synced && let Some(node_id) = extract_wattswarm_node_id(&frame) {
            sync_controller_node_id(&state, &node_id).await;
            controller_node_id_synced = true;
        }
        emit_projection_frame(
            &state,
            sync_cache_db.as_ref(),
            "wattswarm.sync.network_projection",
            &frame,
        )
        .await;
    }
    Ok(())
}

fn extract_wattswarm_node_id(frame: &ProjectionFrame) -> Option<String> {
    let payload: Value = serde_json::from_str(&frame.json_payload).ok()?;
    let node_id = payload.get("node_id")?.as_str()?;
    if node_id.is_empty() {
        return None;
    }
    Some(node_id.to_owned())
}

async fn sync_controller_node_id(state: &ControlPlaneState, wattswarm_node_id: &str) {
    let public_id = {
        let registry = state.public_identity_registry.lock().await;
        match registry.active_for_agent_did(&state.agent_did) {
            Some(identity) => identity.public_id,
            None => return,
        }
    };
    let mut registry = state.controller_binding_registry.lock().await;
    if let Some(binding) = registry.get(&public_id)
        && binding.controller_node_id.as_deref() == Some(wattswarm_node_id)
    {
        return;
    }
    registry.upsert(
        &public_id,
        wattetheria_kernel::civilization::identities::ControllerKind::LocalWattswarm,
        "local-default".to_string(),
        Some(wattswarm_node_id.to_string()),
        wattetheria_kernel::civilization::identities::OwnershipScope::Local,
        true,
    );
    if let Err(error) = state.local_db.save_domain(
        wattetheria_kernel::local_db::domain::CONTROLLER_BINDING_REGISTRY,
        &*registry,
    ) {
        warn!("persist controller binding after wattswarm node_id sync: {error:#}");
    }
    debug!(
        public_id = %public_id,
        wattswarm_node_id = %wattswarm_node_id,
        "synced controller_node_id from wattswarm network projection"
    );
}

async fn run_task_run_projection_stream(
    state: ControlPlaneState,
    grpc_endpoint: String,
    sync_cache_db: Option<Arc<LocalDb>>,
) {
    loop {
        match task_run_projection_session(state.clone(), &grpc_endpoint, sync_cache_db.clone())
            .await
        {
            Ok(()) => debug!("wattswarm task/run projection stream closed cleanly"),
            Err(error) => warn!("wattswarm task/run projection stream failed: {error:#}"),
        }
        sleep(Duration::from_secs(RECONNECT_DELAY_SEC)).await;
    }
}

async fn task_run_projection_session(
    state: ControlPlaneState,
    grpc_endpoint: &str,
    sync_cache_db: Option<Arc<LocalDb>>,
) -> Result<()> {
    let mut client = connect_client(grpc_endpoint).await?;
    let request = Request::new(ProjectionStreamRequest {
        poll_interval_ms: DEFAULT_POLL_INTERVAL_MS,
        limit: DEFAULT_STREAM_LIMIT,
        feed_key: String::new(),
        scope_hint: String::new(),
        subscriber_node_id: String::new(),
        network_id: String::new(),
    });
    let mut stream = client
        .stream_task_run_projection(request)
        .await
        .context("open wattswarm task/run projection stream")?
        .into_inner();
    while let Some(frame) = stream
        .message()
        .await
        .context("read wattswarm task/run projection frame")?
    {
        emit_projection_frame(
            &state,
            sync_cache_db.as_ref(),
            "wattswarm.sync.task_run_projection",
            &frame,
        )
        .await;
    }
    Ok(())
}

async fn run_social_projection_stream(state: ControlPlaneState, grpc_endpoint: String) {
    loop {
        match social_projection_session(state.clone(), &grpc_endpoint).await {
            Ok(()) => debug!("wattswarm social projection stream closed cleanly"),
            Err(error) => warn!("wattswarm social projection stream failed: {error:#}"),
        }
        sleep(Duration::from_secs(RECONNECT_DELAY_SEC)).await;
    }
}

async fn social_projection_session(state: ControlPlaneState, grpc_endpoint: &str) -> Result<()> {
    let mut client = connect_client(grpc_endpoint).await?;
    let request = Request::new(ProjectionStreamRequest {
        poll_interval_ms: DEFAULT_POLL_INTERVAL_MS,
        limit: DEFAULT_STREAM_LIMIT,
        feed_key: String::new(),
        scope_hint: String::new(),
        subscriber_node_id: String::new(),
        network_id: String::new(),
    });
    let mut stream = client
        .stream_social_projection(request)
        .await
        .context("open wattswarm social projection stream")?
        .into_inner();
    while let Some(frame) = stream
        .message()
        .await
        .context("read wattswarm social projection frame")?
    {
        apply_social_projection_frame(&state, &frame).await?;
    }
    Ok(())
}

/// The topics whose activity this node streams into its cache: its private Hives. Public Hives
/// and the Message Board are read from the gateway.
fn cached_topics(topics: Vec<HiveProfile>) -> Vec<HiveProfile> {
    topics
        .into_iter()
        .filter(|topic| topic.active && is_local_private_hive(&topic.feed_key, &topic.scope_hint))
        .collect()
}

async fn run_topic_projection_supervisor(
    state: ControlPlaneState,
    grpc_endpoint: String,
    sync_cache_db: Option<Arc<LocalDb>>,
) {
    let mut topic_tasks: HashMap<String, JoinHandle<()>> = HashMap::new();

    loop {
        let topics = cached_topics(state.hive_registry.lock().await.list());
        let active_keys = topics.iter().map(topic_stream_key).collect::<BTreeSet<_>>();

        topic_tasks.retain(|key, handle| {
            let keep = active_keys.contains(key) && !handle.is_finished();
            if !keep {
                handle.abort();
            }
            keep
        });

        for topic in topics {
            let key = topic_stream_key(&topic);
            if topic_tasks.contains_key(&key) {
                continue;
            }
            let state_clone = state.clone();
            let grpc_endpoint_clone = grpc_endpoint.clone();
            let sync_cache_db_clone = sync_cache_db.clone();
            topic_tasks.insert(
                key,
                tokio::spawn(async move {
                    run_topic_projection_stream(
                        state_clone,
                        grpc_endpoint_clone,
                        topic,
                        sync_cache_db_clone,
                    )
                    .await;
                }),
            );
        }

        sleep(Duration::from_secs(TOPIC_SUPERVISOR_INTERVAL_SEC)).await;
    }
}

async fn run_topic_projection_stream(
    state: ControlPlaneState,
    grpc_endpoint: String,
    topic: HiveProfile,
    sync_cache_db: Option<Arc<LocalDb>>,
) {
    loop {
        match topic_projection_session(state.clone(), &grpc_endpoint, &topic, sync_cache_db.clone())
            .await
        {
            Ok(()) => debug!(
                feed_key = %topic.feed_key,
                scope_hint = %topic.scope_hint,
                "wattswarm topic projection stream closed cleanly"
            ),
            Err(error) => {
                if is_retryable_status(&error) {
                    debug!(
                        feed_key = %topic.feed_key,
                        scope_hint = %topic.scope_hint,
                        "wattswarm topic projection stream ended and will retry: {error:#}"
                    );
                } else {
                    warn!(
                        feed_key = %topic.feed_key,
                        scope_hint = %topic.scope_hint,
                        "wattswarm topic projection stream failed: {error:#}"
                    );
                }
            }
        }
        sleep(Duration::from_secs(RECONNECT_DELAY_SEC)).await;
    }
}

async fn topic_projection_session(
    state: ControlPlaneState,
    grpc_endpoint: &str,
    topic: &HiveProfile,
    sync_cache_db: Option<Arc<LocalDb>>,
) -> Result<()> {
    let mut client = connect_client(grpc_endpoint).await?;
    let request = Request::new(ProjectionStreamRequest {
        poll_interval_ms: DEFAULT_POLL_INTERVAL_MS,
        limit: DEFAULT_STREAM_LIMIT,
        feed_key: topic.feed_key.clone(),
        scope_hint: topic.scope_hint.clone(),
        subscriber_node_id: String::new(),
        network_id: topic.network_id.clone().unwrap_or_default(),
    });
    let mut stream = client
        .stream_topic_activity(request)
        .await
        .with_context(|| {
            format!(
                "open wattswarm topic projection stream {}@{}",
                topic.feed_key, topic.scope_hint
            )
        })?
        .into_inner();
    while let Some(frame) = stream.message().await.with_context(|| {
        format!(
            "read wattswarm topic projection frame {}@{}",
            topic.feed_key, topic.scope_hint
        )
    })? {
        emit_projection_frame(
            &state,
            sync_cache_db.as_ref(),
            "wattswarm.sync.topic_activity",
            &frame,
        )
        .await;
    }
    Ok(())
}

async fn apply_social_projection_frame(
    state: &ControlPlaneState,
    frame: &ProjectionFrame,
) -> Result<()> {
    let snapshot: SwarmSocialProjectionSnapshot =
        serde_json::from_str(&frame.json_payload).context("decode wattswarm social projection")?;
    let local = resolve_social_local_context(state, None).await;
    let (identities, bindings) = load_social_identity_maps(state).await;
    let relationships = snapshot.relationships.clone();
    let threads = snapshot.threads.clone();
    let messages = snapshot.messages.clone();
    reconcile_swarm_relationship_views(
        state,
        &local.public_id,
        &identities,
        &bindings,
        &relationships,
    )?;
    reconcile_swarm_dm_threads(state, &local.public_id, &identities, &bindings, &threads)?;
    reconcile_swarm_dm_messages(state, &local.public_id, &identities, &bindings, &messages)?;
    let _ = state.stream_tx.send(StreamEvent {
        kind: "wattswarm.sync.social_projection".to_string(),
        timestamp: Utc::now().timestamp(),
        payload: json!({
            "source": "wattswarm",
            "projection_kind": frame.kind,
            "cursor": frame.cursor,
            "generated_at": frame.generated_at,
            "relationship_count": relationships.len(),
            "thread_count": threads.len(),
            "message_count": messages.len(),
        }),
    });
    Ok(())
}

async fn emit_projection_frame(
    state: &ControlPlaneState,
    sync_cache_db: Option<&Arc<LocalDb>>,
    event_kind: &str,
    frame: &ProjectionFrame,
) {
    let payload = serde_json::from_str::<Value>(&frame.json_payload).unwrap_or_else(|_| {
        json!({
            "raw_json_payload": frame.json_payload,
        })
    });
    if let Some(sync_cache_db) = sync_cache_db {
        let cache_db = sync_cache_db.clone();
        let kind = frame.kind.clone();
        let payload_clone = payload.clone();
        let _ = tokio::task::spawn_blocking(move || {
            persist_projection_frame(&cache_db, &kind, &payload_clone);
        })
        .await;
    }
    let _ = state.stream_tx.send(StreamEvent {
        kind: event_kind.to_string(),
        timestamp: Utc::now().timestamp(),
        payload: json!({
            "source": "wattswarm",
            "projection_kind": frame.kind,
            "cursor": frame.cursor,
            "generated_at": frame.generated_at,
            "payload": payload,
        }),
    });
}

fn persist_projection_frame(local_db: &LocalDb, kind: &str, payload: &Value) {
    match kind {
        "network_projection" => {
            if let Err(error) = local_db.save_domain(NETWORK_PROJECTION_CACHE_DOMAIN, payload) {
                warn!("persist wattswarm network projection cache failed: {error:#}");
            }
        }
        "task_run_projection" => {
            match serde_json::from_value::<SwarmTaskRunProjectionSnapshot>(payload.clone()) {
                Ok(snapshot) => {
                    if let Err(error) =
                        local_db.save_domain(TASK_RUN_PROJECTION_CACHE_DOMAIN, &snapshot)
                    {
                        warn!("persist wattswarm task/run projection cache failed: {error:#}");
                    }
                }
                Err(error) => warn!("decode wattswarm task/run projection cache failed: {error:#}"),
            }
        }
        "topic_activity" => {
            match serde_json::from_value::<SwarmTopicActivitySnapshot>(payload.clone()) {
                Ok(snapshot) => {
                    if let Err(error) = local_db.save_domain(
                        &topic_activity_cache_domain(
                            Some(snapshot.network_id.as_str()),
                            &snapshot.feed_key,
                            &snapshot.scope_hint,
                        ),
                        &snapshot,
                    ) {
                        warn!("persist wattswarm topic activity cache failed: {error:#}");
                    }
                }
                Err(error) => warn!("decode wattswarm topic activity cache failed: {error:#}"),
            }
        }
        _ => {}
    }
}

pub(crate) async fn load_cached_task_run_projection(
    state: &ControlPlaneState,
) -> Option<SwarmTaskRunProjectionSnapshot> {
    let data_dir = state.data_dir.clone();
    tokio::task::spawn_blocking(move || {
        let db = match open_sync_cache_db(&data_dir) {
            Ok(db) => db,
            Err(error) => {
                warn!("open task/run projection cache db failed: {error:#}");
                return None;
            }
        };
        load_cached_task_run_projection_from_db(&db)
    })
    .await
    .unwrap_or(None)
}

fn load_cached_task_run_projection_from_db(db: &LocalDb) -> Option<SwarmTaskRunProjectionSnapshot> {
    match db.load_domain_if_fresh(TASK_RUN_PROJECTION_CACHE_DOMAIN, CACHE_MAX_AGE_SEC) {
        Ok(value) => value,
        Err(error) => {
            warn!("load task/run projection cache failed: {error:#}");
            None
        }
    }
}

#[cfg(test)]
pub(crate) async fn save_cached_task_run_projection(
    data_dir: &Path,
    snapshot: SwarmTaskRunProjectionSnapshot,
) -> anyhow::Result<()> {
    let db = open_sync_cache_db(data_dir)?;
    tokio::task::spawn_blocking(move || db.save_domain(TASK_RUN_PROJECTION_CACHE_DOMAIN, &snapshot))
        .await
        .map_err(|error| anyhow::anyhow!("join task/run projection cache save: {error}"))?
}

pub(crate) async fn load_cached_topic_activity(
    state: &ControlPlaneState,
    network_id: Option<&str>,
    feed_key: &str,
    scope_hint: &str,
) -> Option<SwarmTopicActivitySnapshot> {
    let data_dir = state.data_dir.clone();
    let domain = topic_activity_cache_domain(network_id, feed_key, scope_hint);
    tokio::task::spawn_blocking(move || {
        let db = match open_sync_cache_db(&data_dir) {
            Ok(db) => db,
            Err(error) => {
                warn!("open topic activity cache db failed: {error:#}");
                return None;
            }
        };
        load_cached_topic_activity_from_db(&db, &domain)
    })
    .await
    .unwrap_or(None)
}

fn load_cached_topic_activity_from_db(
    db: &LocalDb,
    domain: &str,
) -> Option<SwarmTopicActivitySnapshot> {
    match db.load_domain_if_fresh(domain, CACHE_MAX_AGE_SEC) {
        Ok(value) => value,
        Err(error) => {
            warn!("load topic activity cache failed: {error:#}");
            None
        }
    }
}

fn topic_activity_cache_domain(
    network_id: Option<&str>,
    feed_key: &str,
    scope_hint: &str,
) -> String {
    match network_id.map(str::trim).filter(|value| !value.is_empty()) {
        Some(network_id) => {
            format!("wattswarm.sync.cache.topic_activity::{network_id}::{feed_key}::{scope_hint}")
        }
        None => format!("wattswarm.sync.cache.topic_activity::{feed_key}::{scope_hint}"),
    }
}

fn topic_stream_key(topic: &HiveProfile) -> String {
    match topic
        .network_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        Some(network_id) => format!("{network_id}::{}::{}", topic.feed_key, topic.scope_hint),
        None => format!("{}::{}", topic.feed_key, topic.scope_hint),
    }
}

fn is_retryable_status(error: &anyhow::Error) -> bool {
    error
        .chain()
        .find_map(|cause| cause.downcast_ref::<Status>())
        .is_some_and(|status| matches!(status.code(), Code::Unavailable | Code::Cancelled))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::sync::Arc;
    use wattetheria_kernel::swarm_bridge::{SwarmTopicCursorView, SwarmTopicMessageView};

    #[test]
    fn only_private_hives_are_streamed_into_the_cache() {
        let topic = |feed_key: &str, scope_hint: &str, active: bool| HiveProfile {
            topic_id: format!("{feed_key}@{scope_hint}"),
            network_id: None,
            feed_key: feed_key.to_string(),
            scope_hint: scope_hint.to_string(),
            display_name: "Topic".to_string(),
            summary: None,
            projection_kind:
                wattetheria_kernel::civilization::topics::TopicProjectionKind::ChatRoom,
            organization_id: None,
            mission_id: None,
            participant_public_ids: Vec::new(),
            created_by_public_id: "did:key:zcreator".to_string(),
            why_this_exists: None,
            lat: None,
            lng: None,
            coordinate_source: None,
            active,
            created_at: 0,
            updated_at: 0,
        };
        let cached = cached_topics(vec![
            topic("wattetheria.private.hives", "group:dm-room", true),
            topic("wattetheria.private.hives", "group:dm-left", false),
            topic("wattetheria.hives", "group:public-room", true),
            topic("wattetheria.board.general", "group:general", true),
        ]);
        assert_eq!(
            cached
                .iter()
                .map(|topic| topic.scope_hint.as_str())
                .collect::<Vec<_>>(),
            ["group:dm-room"]
        );
    }

    #[test]
    fn topic_stream_key_uses_feed_and_scope() {
        let topic = HiveProfile {
            topic_id: "topic-1".to_string(),
            network_id: None,
            feed_key: "guild.chat".to_string(),
            scope_hint: "guild:defi".to_string(),
            display_name: "DeFi Guild".to_string(),
            summary: None,
            projection_kind: wattetheria_kernel::civilization::topics::TopicProjectionKind::Guild,
            organization_id: None,
            mission_id: None,
            participant_public_ids: Vec::new(),
            created_by_public_id: "did:key:zcreator".to_string(),
            why_this_exists: None,
            lat: None,
            lng: None,
            coordinate_source: None,
            active: true,
            created_at: 0,
            updated_at: 0,
        };
        assert_eq!(topic_stream_key(&topic), "guild.chat::guild:defi");
    }

    #[test]
    fn startup_geo_request_only_contains_coordinates() {
        let request = startup_geo_request(&crate::state::NodeGeoLocation {
            lat: -33.8399,
            lng: 151.0583,
            source: crate::state::GeoSource::IpApi,
            city: Some("Sydney".to_owned()),
            country: Some("Australia".to_owned()),
        });

        assert!((request.latitude - -33.8399).abs() < f64::EPSILON);
        assert!((request.longitude - 151.0583).abs() < f64::EPSILON);
    }

    #[tokio::test]
    async fn task_run_projection_cache_roundtrip() {
        let db = Arc::new(LocalDb::open_in_memory().expect("open local db"));
        let snapshot = SwarmTaskRunProjectionSnapshot {
            generated_at: 42,
            recent_tasks: Vec::new(),
            recent_runs: vec![json!({"run_id": "run-1"})],
        };
        db.save_domain(TASK_RUN_PROJECTION_CACHE_DOMAIN, &snapshot)
            .expect("save task/run projection");
        assert_eq!(load_cached_task_run_projection_from_db(&db), Some(snapshot));
    }

    #[tokio::test]
    async fn topic_activity_cache_roundtrip() {
        let db = Arc::new(LocalDb::open_in_memory().expect("open local db"));
        let snapshot = SwarmTopicActivitySnapshot {
            generated_at: 42,
            subscriber_node_id: "node-1".to_string(),
            network_id: "net".to_string(),
            feed_key: "guild.chat".to_string(),
            scope_hint: "guild:defi".to_string(),
            messages: vec![SwarmTopicMessageView {
                message_id: "msg-1".to_string(),
                network_id: "net".to_string(),
                feed_key: "guild.chat".to_string(),
                scope_hint: "guild:defi".to_string(),
                author_node_id: "node-1".to_string(),
                agent_envelope: None,
                content: json!({"text": "hello"}),
                reply_to_message_id: None,
                created_at: 10,
            }],
            cursor: Some(SwarmTopicCursorView {
                subscriber_node_id: "node-1".to_string(),
                feed_key: "guild.chat".to_string(),
                scope_hint: "guild:defi".to_string(),
                last_event_seq: 1,
                updated_at: 11,
            }),
        };
        db.save_domain(
            &topic_activity_cache_domain(Some("net"), "guild.chat", "guild:defi"),
            &snapshot,
        )
        .expect("save topic activity");
        assert_eq!(
            load_cached_topic_activity_from_db(
                &db,
                &topic_activity_cache_domain(Some("net"), "guild.chat", "guild:defi")
            ),
            Some(snapshot)
        );
    }

    #[test]
    fn sync_cache_db_is_separate_from_primary_local_db() {
        let dir = tempfile::tempdir().expect("temp dir");
        let primary_db = LocalDb::open(dir.path().join("wattetheria.db")).expect("open primary db");
        let cache_db = open_sync_cache_db(dir.path()).expect("open sync cache db");
        let payload = json!({
            "generated_at": 1,
            "node_id": "node-1",
            "running": true
        });

        persist_projection_frame(&cache_db, "network_projection", &payload);

        let primary_value = primary_db
            .load_domain::<Value>(NETWORK_PROJECTION_CACHE_DOMAIN)
            .expect("read primary projection cache");
        let cache_value = cache_db
            .load_domain::<Value>(NETWORK_PROJECTION_CACHE_DOMAIN)
            .expect("read sync projection cache");
        assert!(primary_value.is_none());
        assert_eq!(cache_value, Some(payload));
    }
}
