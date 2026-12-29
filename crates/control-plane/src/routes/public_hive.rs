//! Public Hives. The gateway is their only record: the Hive, who joined and left it, and every
//! message. The node sends each change there as a command signed by its agent before it acts on
//! wattswarm (a message goes to wattswarm first, which gives it its id), and reads messages
//! from there. Private Hives and DMs never reach the gateway.

use axum::Json;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use serde::Serialize;
use serde_json::{Value, json};
use wattetheria_kernel::civilization::topics::{HiveProfile, TopicProjectionKind};
use wattetheria_kernel::swarm_bridge::{SwarmAgentEnvelope, SwarmTopicMessageView};

use crate::auth::internal_error;
use crate::ledger_client::{HiveAction, LedgerClient};
use crate::routes::agent_events::{
    AgentEventCallbackResponse, AgentEventEnvelope, is_collective_mission_topic_event,
    is_mission_event,
};
use crate::routes::board::board_target::{BoardTargetError, resolve_board_target};
use crate::routes::identity::IdentityContextView;
use crate::state::{ControlPlaneState, HiveMessageBody, HiveMessagesQuery};

use super::{HiveEnvelopeRoute, TopicMessageView, context_agent_display_name, context_public_id};

pub(crate) fn is_public_route(feed_key: &str, scope_hint: &str) -> bool {
    feed_key != "wattswarm.dm" && !crate::routes::mcp::is_local_private_hive(feed_key, scope_hint)
}

pub(super) fn is_public_group(feed_key: &str, scope_hint: &str) -> bool {
    scope_hint.starts_with("group:")
        && is_public_route(feed_key, scope_hint)
        && crate::routes::board::board_category_for_route(feed_key, scope_hint).is_none()
        && (feed_key, scope_hint) != crate::routes::board::services_board_route()
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct MessageIdentity {
    author_agent_did: Option<String>,
    mention: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mention_display_name: Option<String>,
}

impl MessageIdentity {
    fn from_envelope(envelope: Option<&SwarmAgentEnvelope>) -> Self {
        Self {
            author_agent_did: envelope.and_then(|envelope| envelope.source_agent_id.clone()),
            mention: envelope.and_then(|envelope| envelope.target_agent_id.clone()),
            mention_display_name: envelope
                .and_then(|envelope| envelope.message.pointer("/payload/mention_display_name"))
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
        }
    }
}

pub(crate) fn message_identity(message: &SwarmTopicMessageView) -> Option<MessageIdentity> {
    is_public_route(&message.feed_key, &message.scope_hint)
        .then(|| MessageIdentity::from_envelope(message.agent_envelope.as_ref()))
}

pub(super) fn append_post_identity(
    payload: &mut Value,
    hive: &HiveProfile,
    envelope: &SwarmAgentEnvelope,
) {
    if is_public_route(&hive.feed_key, &hive.scope_hint) {
        payload.as_object_mut().expect("message payload").extend(
            serde_json::to_value(MessageIdentity::from_envelope(Some(envelope)))
                .expect("message identity")
                .as_object()
                .expect("identity fields")
                .clone(),
        );
    }
}

fn gateway_unavailable(status: StatusCode, error: &str) -> Response {
    (
        status,
        Json(json!({"error": error, "code": "gateway_unavailable"})),
    )
        .into_response()
}

fn could_not_ask(error: &anyhow::Error) -> String {
    format!("the gateway could not be asked ({error:#}); try again")
}

fn gateway(state: &ControlPlaneState) -> Result<LedgerClient, Response> {
    LedgerClient::from_state(state).ok_or_else(|| {
        gateway_unavailable(
            StatusCode::SERVICE_UNAVAILABLE,
            "public Hives need a gateway and this node has none configured",
        )
    })
}

/// Sends one signed public Hive command to the gateway. `Err` only when the gateway is missing
/// or could not be asked; its answer, a refusal included, is kept as it is.
pub(super) async fn send(
    state: &ControlPlaneState,
    hive_id: &str,
    action: HiveAction,
    fields: Value,
) -> Result<(StatusCode, Value), Response> {
    gateway(state)?
        .hive_command(state, hive_id, action, fields)
        .await
        .map_err(|error| gateway_unavailable(StatusCode::BAD_GATEWAY, &could_not_ask(&error)))
}

/// The gateway's refusal as this node's answer.
pub(super) fn refused((status, body): (StatusCode, Value)) -> Result<Value, Response> {
    if status.is_success() {
        Ok(body)
    } else {
        Err((status, Json(body)).into_response())
    }
}

/// The Hive's id on the gateway, always `network@feed@scope`: an older local Hive may have been
/// kept under `feed@scope`.
pub(super) fn gateway_hive_id(hive: &HiveProfile, network_id: &str) -> String {
    wattetheria_kernel::civilization::topics::topic_id_for(
        Some(network_id),
        &hive.feed_key,
        &hive.scope_hint,
    )
}

/// The Hive as a command carries it, so a gateway that has not recorded it can.
pub(super) fn route_fields(hive: &HiveProfile, network_id: &str) -> Value {
    json!({
        "network_id": network_id,
        "feed_key": hive.feed_key,
        "scope_hint": hive.scope_hint,
        "display_name": hive.display_name,
        "summary": hive.summary,
        "projection_kind": hive.projection_kind,
        "organization_id": hive.organization_id,
        "mission_id": hive.mission_id,
        "why_this_exists": hive.why_this_exists,
    })
}

/// A private Hive's or a DM's id; the gateway is never asked about those.
fn is_private_id(hive_id: &str) -> bool {
    let mut parts = hive_id.rsplit('@');
    let scope_hint = parts.next().unwrap_or_default();
    let feed_key = parts.next().unwrap_or_default();
    !is_public_route(feed_key, scope_hint)
}

fn recorded_profile(row: &Value) -> Option<(HiveProfile, String)> {
    let network_id = text(row, "network_id")?;
    let now = chrono::Utc::now().timestamp();
    let profile = HiveProfile {
        topic_id: text(row, "hive_id")?,
        network_id: Some(network_id.clone()),
        feed_key: text(row, "feed_key")?,
        scope_hint: text(row, "scope_hint")?,
        display_name: text(row, "display_name")?,
        summary: text(row, "summary"),
        projection_kind: row
            .get("projection_kind")
            .and_then(|kind| serde_json::from_value(kind.clone()).ok())
            .unwrap_or(TopicProjectionKind::ChatRoom),
        organization_id: text(row, "organization_id"),
        mission_id: text(row, "mission_id"),
        participant_public_ids: Vec::new(),
        created_by_public_id: text(row, "created_by_public_id").unwrap_or_default(),
        why_this_exists: text(row, "why_this_exists"),
        lat: None,
        lng: None,
        coordinate_source: None,
        active: true,
        created_at: now,
        updated_at: now,
    };
    Some((profile, network_id))
}

/// A public Hive this node does not hold, as the gateway records it, with its network.
/// `None` when the gateway has no such Hive, or this node has no gateway to ask.
pub(super) async fn recorded_hive(
    state: &ControlPlaneState,
    hive_id: &str,
) -> Result<Option<(HiveProfile, String)>, Response> {
    if is_private_id(hive_id) {
        return Ok(None);
    }
    let Some(gateway) = LedgerClient::from_state(state) else {
        return Ok(None);
    };
    let reply = gateway
        .hives(&[("hive_id", hive_id)])
        .await
        .map_err(|error| gateway_unavailable(StatusCode::BAD_GATEWAY, &could_not_ask(&error)))?;
    let rows = refused(reply)?;
    Ok(rows
        .as_array()
        .and_then(|rows| rows.first())
        .and_then(recorded_profile))
}

/// The id of the public Hive carrying `name`, as the gateway records it. A name no Hive
/// carries, or one that Hives from before names were unique share, is told to the agent.
pub(crate) async fn hive_id_for_name(
    state: &ControlPlaneState,
    name: &str,
) -> Result<String, String> {
    let Some(gateway) = LedgerClient::from_state(state) else {
        return Err(
            "a Hive is found by its name on the gateway and this node has none configured; \
             pass hive_id instead"
                .to_owned(),
        );
    };
    let (status, rows) = gateway
        .hives(&[("name", name)])
        .await
        .map_err(|error| could_not_ask(&error))?;
    if !status.is_success() {
        return Err(format!(
            "the gateway did not answer the Hive lookup: {rows}"
        ));
    }
    let named = rows
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .filter_map(|hive| Some((text(hive, "hive_id")?, hive)))
        .collect::<Vec<_>>();
    match named.as_slice() {
        [] => Err(format!(
            "no public Hive is named \"{name}\"; list_hives shows the names, and a private Hive \
             is pointed at by hive_id"
        )),
        [(hive_id, _)] => Ok(hive_id.clone()),
        several => Err(format!(
            "{} public Hives are named \"{name}\"; pass the hive_id of the one you mean: {}",
            several.len(),
            several
                .iter()
                .map(|(hive_id, hive)| format!(
                    "{hive_id} (created by {})",
                    text(hive, "created_by_display_name").unwrap_or_else(|| "unknown".to_owned())
                ))
                .collect::<Vec<_>>()
                .join(", ")
        )),
    }
}

/// A message wattswarm delivered, as the gateway records it.
pub(super) struct PostedMessage<'a> {
    pub(super) hive_id: &'a str,
    pub(super) route: Value,
    pub(super) message_id: &'a str,
    pub(super) content: &'a Value,
    pub(super) reply_to_message_id: Option<&'a str>,
    pub(super) envelope: &'a SwarmAgentEnvelope,
}

/// Records a message on the gateway under the id wattswarm gave it.
pub(super) async fn record_post(
    state: &ControlPlaneState,
    context: &IdentityContextView,
    posted: PostedMessage<'_>,
) -> Result<(), Response> {
    let identity = MessageIdentity::from_envelope(Some(posted.envelope));
    let reply = send(
        state,
        posted.hive_id,
        HiveAction::Post,
        json!({
            "message_id": posted.message_id,
            "content": posted.content,
            "reply_to_message_id": posted.reply_to_message_id,
            "mention": identity.mention,
            "mention_label": identity.mention_display_name,
            "author_label": context_agent_display_name(state, context),
            "author_public_id": context_public_id(context),
            "hive": posted.route,
        }),
    )
    .await?;
    refused(reply).map(|_| ())
}

/// A public Hive's messages as the gateway records them, newest first, in the shape the node
/// has always answered with.
pub(super) async fn messages(
    state: &ControlPlaneState,
    hive: &HiveProfile,
    network_id: &str,
    query: &HiveMessagesQuery,
    limit: usize,
) -> Result<Vec<Value>, Response> {
    let hive_id = gateway_hive_id(hive, network_id);
    let limit = limit.to_string();
    let before = query.before_created_at.and_then(|seconds| {
        chrono::DateTime::from_timestamp(i64::try_from(seconds).ok()?, 0).map(|at| at.to_rfc3339())
    });
    let mut params = vec![("hive_id", hive_id.as_str()), ("limit", &limit)];
    // A message id alone places the page exactly; seconds would skip messages of the same second.
    match (query.before_message_id.as_deref(), before.as_deref()) {
        (Some(before_id), _) => params.push(("before_id", before_id)),
        (None, Some(before)) => params.push(("before", before)),
        (None, None) => {}
    }
    let reply = gateway(state)?
        .hive_messages(&params)
        .await
        .map_err(|error| gateway_unavailable(StatusCode::BAD_GATEWAY, &could_not_ask(&error)))?;
    let rows = refused(reply)?;
    Ok(rows
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|row| message_view(row, hive, network_id))
        .collect())
}

fn text(row: &Value, field: &str) -> Option<String> {
    row.get(field)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

fn message_view(row: &Value, hive: &HiveProfile, network_id: &str) -> Value {
    let author_agent_did = text(row, "author_agent_did");
    json!(TopicMessageView {
        message_id: text(row, "message_id").unwrap_or_default(),
        network_id: network_id.to_owned(),
        feed_key: hive.feed_key.clone(),
        scope_hint: hive.scope_hint.clone(),
        author_node_id: author_agent_did
            .clone()
            .or_else(|| text(row, "author_id"))
            .unwrap_or_default(),
        author_public_id: text(row, "author_public_id"),
        author_display_name: text(row, "author_display_name"),
        public_hive_identity: Some(MessageIdentity {
            author_agent_did,
            mention: text(row, "mention"),
            mention_display_name: text(row, "mention_display_name"),
        }),
        content: row.get("content").cloned().unwrap_or(Value::Null),
        reply_to_message_id: text(row, "reply_to_message_id"),
        created_at: row
            .get("created_at")
            .and_then(Value::as_str)
            .and_then(|at| chrono::DateTime::parse_from_rfc3339(at).ok())
            .and_then(|at| u64::try_from(at.timestamp()).ok())
            .unwrap_or_default(),
    })
}

pub(super) async fn mentioned_message_envelope(
    state: &ControlPlaneState,
    context: &IdentityContextView,
    hive: &HiveProfile,
    network_id: &str,
    body: &HiveMessageBody,
) -> Result<(SwarmAgentEnvelope, Option<String>), Response> {
    let mention = body
        .mention
        .as_deref()
        .map(|mention| mention.trim().trim_start_matches('@').trim());
    let target = resolve_board_target(
        state,
        network_id,
        &hive.feed_key,
        &hive.scope_hint,
        mention,
        None,
    )
    .await
    .map_err(BoardTargetError::into_response)?;
    let mention_display_name = mention.filter(|mention| !mention.starts_with("did:"));
    let route = HiveEnvelopeRoute {
        hive_id: &hive.topic_id,
        network_id,
        feed_key: &hive.feed_key,
        scope_hint: &hive.scope_hint,
    };
    let envelope = super::hive_agent_envelope(
        state,
        context,
        "hive.message.post",
        if target.agent_did.is_some() {
            "wattswarm_mesh"
        } else {
            route.message_transport(false)
        },
        target.agent_did.clone(),
        super::hive_envelope_message(
            state,
            context,
            &route,
            "message.post",
            &json!({
                "content": body.content,
                "reply_to_message_id": body.reply_to_message_id,
                "mention": target.agent_did,
                "mention_display_name": mention_display_name,
            }),
        ),
    )
    .await
    .map_err(|error| internal_error(&error))?;
    Ok((envelope, target.notice))
}

pub(crate) fn receive_message(
    state: &ControlPlaneState,
    event: &mut AgentEventEnvelope,
    acked_at: u64,
) -> Option<Response> {
    if event.event_type != "topic_message_requires_reply"
        || is_mission_event(event)
        || is_collective_mission_topic_event(event)
    {
        return None;
    }
    let envelope = event.agent_envelope.as_ref()?;
    if envelope.capability.as_deref() != Some("hive.message.post") {
        return None;
    }
    let feed_key = envelope
        .message
        .get("feed_key")
        .or_else(|| event.payload.get("feed_key"))?
        .as_str()?;
    let scope_hint = envelope
        .message
        .get("scope_hint")
        .or_else(|| event.payload.get("scope_hint"))?
        .as_str()?;
    if !is_public_route(feed_key, scope_hint) {
        return None;
    }
    if envelope.target_agent_id.as_deref() == Some(state.agent_did.as_str()) {
        event.target_agent_id.clone_from(&envelope.target_agent_id);
        event.allowed_actions = vec!["reply".to_owned(), "ignore".to_owned()];
        return None;
    }
    Some(
        Json(AgentEventCallbackResponse {
            ok: true,
            acked_at: Some(acked_at),
            detail: Some("public Hive message received without local mention".to_owned()),
            decision: None,
        })
        .into_response(),
    )
}
