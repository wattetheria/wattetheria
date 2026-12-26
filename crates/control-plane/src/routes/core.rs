use axum::extract::ws::WebSocketUpgrade;
use axum::extract::{Query, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, extract::ws::WebSocket};
use chrono::Utc;
use serde_json::{Value, json};
use std::time::Instant;

use crate::agent_attach::{AgentAttachStatus, read_status, write_status};
use crate::auth::{authorize, internal_error, unauthorized};
use crate::autonomy::{build_brain_state, load_night_shift_report, run_autonomy_tick_once};
use crate::diagnostics::{DiagnosticEvent, record_diagnostic};
use crate::routes::collective_skills::collective_skill_gate;
use crate::routes::identity::{identity_context_value, resolve_identity_context};
use crate::social_host::{
    SignedAgentEnvelopeArgs, agent_did, build_signed_agent_envelope_for_nodes, public_agent_id,
    with_social_defaults,
};
use crate::state::{
    ActionRequest, AgentActionCommitBody, AgentDmSendBody, AgentPaymentAuthorizeBody,
    AgentPaymentRejectBody, AgentPaymentSettleBody, AgentPaymentSubmitBody,
    AgentRelationshipActionBody, AuditQuery, AuthQuery, AutonomyTickBody, ControlPlaneState,
    EventsExportQuery, EventsQuery, HiveMessageBody, MissionClaimBody, MissionPublishBody,
    MissionSettleBody, NightShiftQuery, StreamEvent, agent_commit_context_from_headers,
    send_stream_text,
};
use axum::extract::ws::Message;
use wattetheria_kernel::audit::AuditEntry;
use wattetheria_kernel::civilization::missions::MissionStatus;
use wattetheria_kernel::swarm_bridge::{
    SwarmAgentEnvelope, SwarmDirectMessageCommand, SwarmPeerContactMaterialCommand,
    SwarmRelationshipAction, SwarmTaskClaimDecisionCommand, SwarmTaskCompletionDecisionCommand,
    SwarmTopicMessageView,
};
use wattetheria_social::application::friend_request_service;

#[path = "board_reply.rs"]
mod board_reply;

fn forwarded_agent_commit_headers(auth: &str, event_id: &str, decision_id: &str) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let auth_value = format!("Bearer {auth}");
    headers.insert(
        axum::http::header::AUTHORIZATION,
        HeaderValue::from_str(&auth_value).expect("valid bearer token header"),
    );
    headers.insert(
        "x-agent-event-id",
        HeaderValue::from_str(event_id).expect("valid agent event id"),
    );
    headers.insert(
        "x-agent-decision-id",
        HeaderValue::from_str(decision_id).expect("valid agent decision id"),
    );
    headers
}

fn replay_agent_action_execution(
    state: &ControlPlaneState,
    body: &AgentActionCommitBody,
    action_type: &str,
) -> anyhow::Result<Option<Response>> {
    let Some(entry) = state
        .local_db
        .load_agent_action_commit_for_event_action(&body.event.event_id, action_type)?
    else {
        return Ok(None);
    };
    if !agent_action_execution_matches_decision(&entry.request_json, &body.decision.action) {
        return Ok(None);
    }
    let payload: Value = serde_json::from_str(&entry.result_json)?;
    Ok(Some(Json(payload).into_response()))
}

fn agent_action_execution_matches_decision(request_json: &str, action: &str) -> bool {
    let Ok(request) = serde_json::from_str::<Value>(request_json) else {
        return true;
    };
    request
        .get("agent_event_action")
        .or_else(|| request.get("action"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .is_none_or(|recorded| recorded == action)
}

fn topic_message_authored_by_local_agent(message: &SwarmTopicMessageView, agent_did: &str) -> bool {
    message.author_node_id == agent_did
        || message
            .agent_envelope
            .as_ref()
            .and_then(|envelope| envelope.source_agent_id.as_deref())
            .is_some_and(|source_agent_id| source_agent_id == agent_did)
}

async fn topic_reply_already_posted(
    state: &ControlPlaneState,
    network_id: Option<&str>,
    feed_key: &str,
    scope_hint: &str,
    reply_to_message_id: Option<&str>,
) -> anyhow::Result<bool> {
    let Some(reply_to_message_id) = reply_to_message_id else {
        return Ok(false);
    };
    let messages = state
        .swarm_bridge
        .list_topic_messages(network_id, feed_key, scope_hint, 200, None, None)
        .await?;
    Ok(messages.iter().any(|message| {
        message.reply_to_message_id.as_deref() == Some(reply_to_message_id)
            && topic_message_authored_by_local_agent(message, &state.agent_did)
    }))
}

fn append_agent_action_execution(
    state: &ControlPlaneState,
    headers: &HeaderMap,
    args: AgentActionExecutionArgs<'_>,
) -> anyhow::Result<()> {
    let Some(context) = agent_commit_context_from_headers(headers) else {
        return Ok(());
    };
    state.local_db.append_agent_action_commit(
        &wattetheria_kernel::local_db::AgentActionCommitLogEntry {
            commit_id: uuid::Uuid::new_v4().to_string(),
            event_id: context.event_id,
            decision_id: context.decision_id,
            action_type: args.action_type.to_owned(),
            domain: args.domain.to_owned(),
            target_id: args.target_id,
            expected_state: None,
            result_state: None,
            request_json: serde_json::to_string(args.request_json)?,
            result_json: serde_json::to_string(args.response_json)?,
            status: "accepted".to_owned(),
            actor_public_id: args.actor_public_id,
            actor_agent_did: args.actor_agent_did,
            created_at: Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string(),
        },
    )
}

struct AgentActionExecutionArgs<'a> {
    action_type: &'a str,
    domain: &'a str,
    target_id: Option<String>,
    actor_public_id: Option<String>,
    actor_agent_did: Option<String>,
    request_json: &'a Value,
    response_json: &'a Value,
}

fn append_topic_reply_execution(
    state: &ControlPlaneState,
    headers: &HeaderMap,
    requested_hive_id: Option<String>,
    request_json: &Value,
    response_json: &Value,
) -> anyhow::Result<()> {
    append_agent_action_execution(
        state,
        headers,
        AgentActionExecutionArgs {
            action_type: "hive.message.reply",
            domain: agent_action_execution_domain("hive.message.reply"),
            target_id: requested_hive_id,
            actor_public_id: None,
            actor_agent_did: Some(state.agent_did.clone()),
            request_json,
            response_json,
        },
    )
}

async fn commit_topic_direct_message_reply(
    state: ControlPlaneState,
    commit_headers: HeaderMap,
    body: AgentActionCommitBody,
    content: Value,
) -> Response {
    let Some(counterpart_public_id) = event_message_public_id(&body, "source_public_id") else {
        return bad_request("topic dm reply missing source_public_id");
    };
    let reply_to_message_id = event_message_id(&body);
    crate::routes::civilization::send_agent_dm_message(
        State(state),
        commit_headers,
        Json(AgentDmSendBody {
            public_id: event_message_public_id(&body, "target_public_id"),
            counterpart_public_id: Some(counterpart_public_id),
            display_name: None,
            content,
            reply_to_message_id,
            extensions: body.decision.payload.get("extensions").cloned(),
        }),
    )
    .await
}

fn agent_action_execution_type(
    body: &AgentActionCommitBody,
    event_type: &str,
    action: &str,
) -> Option<&'static str> {
    match (event_type, action) {
        ("friend_request", "accept" | "reject") => Some("social.agent_relationship_action"),
        ("payment_request" | "payment_update", "authorize") => Some("payments.authorize"),
        ("payment_request" | "payment_update", "reject") => Some("payments.reject"),
        ("payment_request" | "payment_update", "submit") => Some("payments.submit"),
        ("payment_request" | "payment_update", "settle") => Some("payments.settle"),
        ("payment_request" | "payment_update", "cancel") => Some("payments.cancel"),
        ("topic_message_requires_reply", "reply") if topic_reply_is_direct_message(&body.event) => {
            Some("social.agent_dm_send")
        }
        ("topic_message_requires_reply", "reply")
            if board_reply::event_category(&body.event).is_some() =>
        {
            Some("board.message.reply")
        }
        ("topic_message_requires_reply", "reply") => Some("hive.message.reply"),
        ("topic_message_requires_reply", "join_collective_mission") => {
            Some("collective.participation.join")
        }
        ("topic_message_requires_reply", "submit_collective_contribution") => {
            Some("collective.contribution.submit")
        }
        (_, "publish_mission") => Some("missions.publish"),
        (_, "claim_mission") => Some("missions.claim"),
        (_, "complete_mission") => Some("missions.complete"),
        (_, "settle_mission") => Some("missions.settle"),
        ("task_claim_received", "reject_claim" | "human_review") => Some("missions.claim_review"),
        ("task_result_received", "reject_result" | "human_review") => {
            Some("missions.result_review")
        }
        _ => None,
    }
}

fn agent_action_execution_domain(action_type: &str) -> &'static str {
    match action_type.split('.').next() {
        Some("hive") => "hive",
        Some("social") => "social",
        Some("payments") => "payments",
        Some("missions") => "missions",
        Some("collective") => "collective",
        _ => "agent_action",
    }
}

/// The signed envelope of a mission lifecycle answer this node's agent sends to another agent.
async fn task_lifecycle_envelope(
    state: &ControlPlaneState,
    capability: &str,
    message: Value,
    target_agent_id: Option<String>,
    target_node_id: Option<String>,
) -> anyhow::Result<SwarmAgentEnvelope> {
    let source_node_id = state.swarm_bridge.local_node_id().await.ok();
    let source_public_id = state
        .public_identity_registry
        .lock()
        .await
        .active_for_agent_did(&state.agent_did)
        .and_then(|identity| public_agent_id(&identity.public_id));
    build_signed_agent_envelope_for_nodes(
        state,
        SignedAgentEnvelopeArgs {
            source_agent_id: state.agent_did.clone(),
            source_public_id,
            source_display_name: None,
            target_agent_id,
            source_node_id,
            target_node_id,
            capability: capability.to_owned(),
            message,
            extensions: None,
        },
    )
}

fn event_message_public_id(
    event: &crate::state::AgentActionCommitBody,
    key: &str,
) -> Option<String> {
    event
        .event
        .agent_envelope
        .as_ref()
        .and_then(|envelope| envelope.message.get(key))
        .and_then(Value::as_str)
        .or_else(|| {
            event
                .event
                .payload
                .pointer(&format!("/agent_envelope/message/{key}"))
                .and_then(Value::as_str)
        })
        .or_else(|| {
            event
                .event
                .payload
                .pointer(&format!("/topic_content/agent_envelope/message/{key}"))
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

async fn friend_request_local_public_id(
    state: &ControlPlaneState,
    body: &AgentActionCommitBody,
) -> Result<Option<String>, &'static str> {
    let target_agent_did = body
        .event
        .target_agent_id
        .as_deref()
        .and_then(agent_did)
        .or_else(|| {
            body.event
                .agent_envelope
                .as_ref()
                .and_then(|envelope| envelope.target_agent_id.as_deref())
                .and_then(agent_did)
        });
    let request_id = body
        .decision
        .payload
        .get("request_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .or_else(|| {
            body.event
                .agent_envelope
                .as_ref()
                .and_then(|envelope| envelope.message.get("request_id"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|value| !value.is_empty())
        });
    if let Some(request_id) = request_id {
        let identities = state.public_identity_registry.lock().await.list();
        let mut matching_identities = Vec::new();
        for identity in identities {
            let Ok(requests) = friend_request_service::list_friend_requests(
                &*state.social_store,
                &identity.public_id,
            ) else {
                continue;
            };
            if requests
                .iter()
                .any(|request| request.request_id == request_id)
            {
                matching_identities.push(identity);
            }
        }
        match matching_identities.as_slice() {
            [identity] => {
                if target_agent_did
                    .as_deref()
                    .is_some_and(|target| identity.agent_did.as_deref() != Some(target))
                {
                    return Err("friend_request target_agent_id conflicts with request_id");
                }
                return Ok(public_agent_id(&identity.public_id));
            }
            [] => {}
            identities => {
                let mut matching_target = identities.iter().filter(|identity| {
                    target_agent_did
                        .as_deref()
                        .is_some_and(|target| identity.agent_did.as_deref() == Some(target))
                });
                if let Some(identity) = matching_target.next()
                    && matching_target.next().is_none()
                {
                    return Ok(public_agent_id(&identity.public_id));
                }
                return Err("friend_request request_id matches multiple local identities");
            }
        }
    }
    if let Some(candidate) =
        event_message_public_id(body, "target_public_id").and_then(|value| public_agent_id(&value))
    {
        let context = resolve_identity_context(state, Some(&candidate), None).await;
        if let Some(public_id) = context
            .public_identity
            .and_then(|identity| public_agent_id(&identity.public_id))
        {
            return Ok(Some(public_id));
        }
    }
    let Some(target_agent_did) = target_agent_did else {
        return Ok(None);
    };
    Ok(
        resolve_identity_context(state, None, Some(&target_agent_did))
            .await
            .public_identity
            .and_then(|identity| public_agent_id(&identity.public_id)),
    )
}

fn event_message_id(event: &crate::state::AgentActionCommitBody) -> Option<String> {
    event
        .decision
        .payload
        .get("reply_to_message_id")
        .and_then(Value::as_str)
        .or_else(|| {
            event
                .event
                .agent_envelope
                .as_ref()
                .and_then(|envelope| envelope.message.get("message_id"))
                .and_then(Value::as_str)
        })
        .or_else(|| {
            event
                .event
                .payload
                .pointer("/agent_envelope/message/message_id")
                .and_then(Value::as_str)
        })
        .or_else(|| {
            event
                .event
                .payload
                .pointer("/topic_content/agent_envelope/message/message_id")
                .and_then(Value::as_str)
        })
        .or_else(|| {
            event
                .event
                .payload
                .get("message_id")
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn event_source_node_id(event: &crate::state::AgentActionCommitBody) -> Option<String> {
    event
        .event
        .agent_envelope
        .as_ref()
        .and_then(|envelope| envelope.source_node_id.as_deref())
        .or(event.event.source_node_id.as_deref())
        .or_else(|| {
            event
                .event
                .payload
                .pointer("/agent_envelope/source_node_id")
                .and_then(Value::as_str)
        })
        .or_else(|| {
            event
                .event
                .payload
                .pointer("/topic_content/agent_envelope/source_node_id")
                .and_then(Value::as_str)
        })
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn topic_reply_is_direct_message(event: &crate::state::AgentActionCommitEvent) -> bool {
    event
        .payload
        .pointer("/topic_content/kind")
        .and_then(Value::as_str)
        == Some("direct_message")
        || event.payload.pointer("/feed_key").and_then(Value::as_str) == Some("wattswarm.dm")
        || event
            .agent_envelope
            .as_ref()
            .and_then(|envelope| envelope.capability.as_deref())
            == Some("social.dm.send")
}

fn topic_reply_hive_id(body: &AgentActionCommitBody) -> Option<String> {
    payload_string(&body.decision.payload, "/hive_id")
        .or_else(|| payload_string(&body.decision.payload, "/topic_id"))
        .or_else(|| payload_string(&body.event.payload, "/hive_id"))
        .or_else(|| payload_string(&body.event.payload, "/topic_id"))
        .or_else(|| payload_string(&body.event.payload, "/topic_content/hive_id"))
        .or_else(|| payload_string(&body.event.payload, "/topic_content/topic_id"))
}

fn bad_request(message: impl Into<String>) -> Response {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error": message.into()})),
    )
        .into_response()
}

fn required_payload_string(payload: &Value, pointer: &str) -> Option<String> {
    payload
        .pointer(pointer)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn optional_payload_value<T: serde::de::DeserializeOwned>(
    payload: &Value,
    key: &str,
    field_label: &str,
) -> Result<Option<T>, String> {
    payload
        .get(key)
        .cloned()
        .map(serde_json::from_value)
        .transpose()
        .map_err(|error| format!("invalid {field_label}: {error}"))
}

/// The text `payload` carries under `key`, as it was written.
fn payload_text(payload: &Value, key: &str) -> Option<String> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
}

fn payload_string(payload: &Value, pointer: &str) -> Option<String> {
    payload
        .pointer(pointer)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn non_empty_owned(value: Option<&str>) -> Option<String> {
    value
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
}

fn mission_id_for_commit(body: &AgentActionCommitBody) -> Option<String> {
    required_payload_string(&body.decision.payload, "/mission_id")
        .or_else(|| payload_string(&body.event.payload, "/mission_id"))
        .or_else(|| payload_string(&body.event.payload, "/content/mission_id"))
        .or_else(|| payload_string(&body.event.payload, "/topic_content/mission_id"))
        .or_else(|| payload_string(&body.event.payload, "/output/mission_id"))
        .or_else(|| payload_string(&body.event.payload, "/candidate_output/mission_id"))
        .or_else(|| payload_string(&body.event.payload, "/task_inputs/mission_id"))
}

fn mission_agent_did_from_event_envelope(body: &AgentActionCommitBody) -> Option<String> {
    let envelope = body.event.agent_envelope.as_ref();
    match body.event.event_type.as_str() {
        "task_claim_received" | "task_result_received" => {
            envelope.and_then(|envelope| non_empty_owned(envelope.source_agent_id.as_deref()))
        }
        "task_claim_decision_received"
        | "task_completion_decision_received"
        | "task_settled_received"
        | "topic_message_requires_reply" => non_empty_owned(body.event.target_agent_id.as_deref())
            .or_else(|| {
                envelope.and_then(|envelope| non_empty_owned(envelope.target_agent_id.as_deref()))
            }),
        _ => None,
    }
}

fn mission_agent_did_for_commit(body: &AgentActionCommitBody, default_agent_did: &str) -> String {
    if body.event.event_type == "task_claim_received"
        && let Some(agent_did) = mission_agent_did_from_event_envelope(body)
    {
        return agent_did;
    }
    payload_string(&body.decision.payload, "/agent_did")
        .or_else(|| payload_string(&body.decision.payload, "/claimer_agent_did"))
        .or_else(|| payload_string(&body.event.payload, "/agent_did"))
        .or_else(|| payload_string(&body.event.payload, "/claimer_agent_did"))
        .or_else(|| payload_string(&body.event.payload, "/content/agent_did"))
        .or_else(|| payload_string(&body.event.payload, "/content/claimer_agent_did"))
        .or_else(|| payload_string(&body.event.payload, "/topic_content/agent_did"))
        .or_else(|| payload_string(&body.event.payload, "/topic_content/claimer_agent_did"))
        .or_else(|| payload_string(&body.event.payload, "/output/agent_did"))
        .or_else(|| payload_string(&body.event.payload, "/output/claimer_agent_did"))
        .or_else(|| payload_string(&body.event.payload, "/candidate_output/agent_did"))
        .or_else(|| payload_string(&body.event.payload, "/task_inputs/agent_did"))
        .or_else(|| mission_agent_did_from_event_envelope(body))
        .unwrap_or_else(|| default_agent_did.to_owned())
}

fn mission_commit_string(body: &AgentActionCommitBody, field: &str) -> Option<String> {
    let pointer = format!("/{field}");
    required_payload_string(&body.decision.payload, &pointer)
        .or_else(|| payload_string(&body.event.payload, &pointer))
        .or_else(|| payload_string(&body.event.payload, &format!("/content/{field}")))
        .or_else(|| payload_string(&body.event.payload, &format!("/topic_content/{field}")))
        .or_else(|| payload_string(&body.event.payload, &format!("/output/{field}")))
        .or_else(|| payload_string(&body.event.payload, &format!("/task_inputs/{field}")))
}

fn mission_commit_result(body: &AgentActionCommitBody) -> Option<Value> {
    body.decision
        .payload
        .get("result")
        .cloned()
        .or_else(|| body.event.payload.pointer("/content/result").cloned())
        .or_else(|| body.event.payload.pointer("/topic_content/result").cloned())
        .or_else(|| body.event.payload.pointer("/output/result").cloned())
        .or_else(|| {
            body.event
                .payload
                .pointer("/candidate_output/result")
                .cloned()
        })
}

fn mission_commit_value(body: &AgentActionCommitBody, field: &str) -> Option<Value> {
    body.decision
        .payload
        .get(field)
        .cloned()
        .or_else(|| body.event.payload.get(field).cloned())
        .or_else(|| {
            body.event
                .payload
                .pointer(&format!("/content/{field}"))
                .cloned()
        })
        .or_else(|| {
            body.event
                .payload
                .pointer(&format!("/topic_content/{field}"))
                .cloned()
        })
        .or_else(|| {
            body.event
                .payload
                .pointer(&format!("/output/{field}"))
                .cloned()
        })
        .or_else(|| {
            body.event
                .payload
                .pointer(&format!("/task_inputs/{field}"))
                .cloned()
        })
}

fn mission_claim_body_for_commit(
    body: &AgentActionCommitBody,
    mission_id: String,
    agent_did: String,
) -> MissionClaimBody {
    let mut claim_body = MissionClaimBody::local(mission_id, agent_did);
    claim_body.task_id = mission_commit_string(body, "task_id");
    claim_body.mission_feed_key = mission_commit_string(body, "mission_feed_key");
    claim_body.mission_scope_hint = mission_commit_string(body, "mission_scope_hint");
    claim_body.publisher_wattswarm_node_id =
        mission_commit_string(body, "publisher_wattswarm_node_id");
    claim_body.result = mission_commit_result(body);
    let mut claim_route = json!({
        "agent_envelope": body.event.agent_envelope.clone(),
        "agent_event_payload": body.event.payload.clone(),
        "decision_payload": body.decision.payload.clone(),
        "task_id": claim_body.task_id,
        "mission_feed_key": claim_body.mission_feed_key,
        "mission_scope_hint": claim_body.mission_scope_hint,
        "publisher_wattswarm_node_id": claim_body.publisher_wattswarm_node_id,
    });
    if let Some(task_contract) = mission_commit_value(body, "task_contract")
        && let Some(object) = claim_route.as_object_mut()
    {
        object.insert("task_contract".to_owned(), task_contract);
    }
    claim_body.claim_route = Some(claim_route);
    claim_body
}

fn topic_lifecycle_kind(body: &AgentActionCommitBody) -> Option<&str> {
    body.event
        .payload
        .pointer("/content/kind")
        .or_else(|| body.event.payload.pointer("/topic_content/kind"))
        .and_then(Value::as_str)
}

fn topic_mission_action_allowed(
    body: &AgentActionCommitBody,
    event_type: &str,
    action: &str,
) -> bool {
    event_type == "topic_message_requires_reply"
        && matches!(
            (topic_lifecycle_kind(body), action),
            (Some("mission_claim_approved"), "complete_mission")
                | (Some("mission_completed"), "settle_mission")
        )
}

fn agent_action_commit_object(body: &AgentActionCommitBody) -> (&'static str, Option<String>) {
    if let Some(mission_id) = mission_id_for_commit(body) {
        return ("mission", Some(mission_id));
    }
    [
        ("task", "/task_id"),
        ("task", "/task_inputs/task_id"),
        ("topic", "/topic_id"),
        ("topic", "/feed_key"),
        ("payment", "/payment_id"),
        ("message", "/message_id"),
    ]
    .into_iter()
    .find_map(|(kind, pointer)| {
        payload_string(&body.decision.payload, pointer)
            .or_else(|| payload_string(&body.event.payload, pointer))
            .map(|value| (kind, Some(value)))
    })
    .unwrap_or(("agent_event", Some(body.event.event_id.clone())))
}

struct AgentActionCommitDiagnosticContext {
    event_id: String,
    event_type: String,
    source_kind: String,
    source_node_id: Option<String>,
    requires_commit: bool,
    target_agent_id: Option<String>,
    decision_id: String,
    action: String,
    decision_route: String,
    object_kind: &'static str,
    object_id: Option<String>,
}

impl AgentActionCommitDiagnosticContext {
    fn from_body(body: &AgentActionCommitBody) -> Self {
        let (object_kind, object_id) = agent_action_commit_object(body);
        Self {
            event_id: body.event.event_id.clone(),
            event_type: body.event.event_type.clone(),
            source_kind: body.event.source_kind.clone(),
            source_node_id: body.event.source_node_id.clone(),
            requires_commit: body.event.requires_commit,
            target_agent_id: body.event.target_agent_id.clone(),
            decision_id: body.decision.decision_id.clone(),
            action: body.decision.action.clone(),
            decision_route: body.decision.route.clone(),
            object_kind,
            object_id,
        }
    }
}

struct AgentActionCommitDiagnosticEvent {
    level: &'static str,
    phase: &'static str,
    status: &'static str,
    message: String,
    route_label: Option<&'static str>,
    duration_ms: Option<u128>,
    status_code: Option<u16>,
}

fn record_agent_action_commit_diagnostic(
    state: &ControlPlaneState,
    context: &AgentActionCommitDiagnosticContext,
    event: AgentActionCommitDiagnosticEvent,
) {
    record_diagnostic(
        &state.data_dir,
        DiagnosticEvent::new(
            event.level,
            "wattetheria.event_bus",
            "agent_action_commit",
            event.phase,
            event.status,
            event.message,
        )
        .event_id(Some(context.event_id.clone()))
        .source_node_id(context.source_node_id.clone())
        .object(context.object_kind, context.object_id.clone())
        .details(json!({
            "event_id": context.event_id,
            "event_type": context.event_type,
            "source_kind": context.source_kind,
            "requires_commit": context.requires_commit,
            "target_agent_id": context.target_agent_id,
            "decision_id": context.decision_id,
            "action": context.action,
            "decision_route": context.decision_route,
            "route_label": event.route_label,
            "duration_ms": event.duration_ms,
            "status_code": event.status_code,
        })),
    );
}

fn agent_action_commit_route_label(
    body: &AgentActionCommitBody,
    event_type: &str,
    action: &str,
) -> &'static str {
    match (event_type, action) {
        ("friend_request", "accept" | "reject") => "friend_request",
        (
            "payment_request" | "payment_update",
            "authorize" | "reject" | "submit" | "settle" | "cancel",
        ) => "payment_action",
        ("topic_message_requires_reply", "reply") => "topic_reply",
        ("topic_message_requires_reply", "join_collective_mission") => "collective_join",
        ("topic_message_requires_reply", "submit_collective_contribution") => {
            "collective_contribution"
        }
        (
            "topic_message_requires_reply",
            "publish_mission" | "claim_mission" | "reject_claim" | "human_review"
            | "complete_mission" | "settle_mission",
        ) if topic_mission_action_allowed(body, event_type, action) => "mission_lifecycle_topic",
        (
            "topic_message_requires_reply",
            "publish_mission" | "claim_mission" | "reject_claim" | "human_review"
            | "complete_mission" | "settle_mission",
        ) => "unsupported_topic_mission",
        (_, "publish_mission") => "mission_publish",
        (_, "claim_mission" | "complete_mission" | "settle_mission") => "mission_transition",
        ("task_claim_received", "reject_claim" | "human_review") => "mission_claim_review",
        ("task_result_received", "reject_result" | "human_review") => "mission_result_review",
        _ => "unsupported",
    }
}

async fn commit_friend_request(
    state: ControlPlaneState,
    commit_headers: HeaderMap,
    body: AgentActionCommitBody,
) -> Response {
    let Some(counterpart_public_id) = event_message_public_id(&body, "source_public_id") else {
        return bad_request("friend_request missing source_public_id");
    };
    let action = match body.decision.action.as_str() {
        "accept" => SwarmRelationshipAction::Accept,
        "reject" => SwarmRelationshipAction::Reject,
        "block" => SwarmRelationshipAction::Block,
        _ => unreachable!("friend_request action already matched"),
    };
    let mut message = body.decision.payload.get("message").cloned();
    for key in ["request_id", "correlation_id"] {
        if let Some(value) = body.decision.payload.get(key).cloned() {
            message = Some(with_social_defaults(
                message.unwrap_or_else(|| json!({})),
                [(key, value)],
            ));
        }
    }
    let local_public_id = match friend_request_local_public_id(&state, &body).await {
        Ok(public_id) => public_id,
        Err(error) => return bad_request(error),
    };
    crate::routes::civilization::agent_relationship_action(
        State(state),
        commit_headers,
        Json(AgentRelationshipActionBody {
            public_id: local_public_id,
            counterpart_public_id: Some(counterpart_public_id),
            remote_node_id: event_source_node_id(&body),
            target_agent_did: None,
            display_name: None,
            action,
            message,
            extensions: body.decision.payload.get("extensions").cloned(),
        }),
    )
    .await
}

async fn commit_payment_action(
    state: ControlPlaneState,
    commit_headers: HeaderMap,
    body: AgentActionCommitBody,
) -> Response {
    let Some(payment_id) = required_payload_string(&body.event.payload, "/payment/payment_id")
    else {
        return bad_request("missing payment.payment_id");
    };
    match body.decision.action.as_str() {
        "authorize" => {
            crate::routes::payments::authorize_agent_payment(
                State(state),
                commit_headers,
                axum::extract::Path(payment_id),
                Json(AgentPaymentAuthorizeBody {
                    sender_address: body
                        .decision
                        .payload
                        .get("sender_address")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned),
                }),
            )
            .await
        }
        "reject" => {
            let reject_reason = body
                .decision
                .payload
                .get("reject_reason")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .or(body.decision.reason.clone())
                .unwrap_or_else(|| "rejected_by_agent".to_owned());
            crate::routes::payments::reject_agent_payment(
                State(state),
                commit_headers,
                axum::extract::Path(payment_id),
                Json(AgentPaymentRejectBody { reject_reason }),
            )
            .await
        }
        "submit" => {
            let settlement_receipt = body.decision.payload.get("settlement_receipt").cloned();
            crate::routes::payments::submit_agent_payment(
                State(state),
                commit_headers,
                axum::extract::Path(payment_id),
                Some(Json(AgentPaymentSubmitBody { settlement_receipt })),
            )
            .await
        }
        "settle" => {
            let Some(settlement_receipt) = body.decision.payload.get("settlement_receipt").cloned()
            else {
                return bad_request("payment settle requires settlement_receipt");
            };
            crate::routes::payments::settle_agent_payment(
                State(state),
                commit_headers,
                axum::extract::Path(payment_id),
                Json(AgentPaymentSettleBody { settlement_receipt }),
            )
            .await
        }
        "cancel" => {
            crate::routes::payments::cancel_agent_payment(
                State(state),
                commit_headers,
                axum::extract::Path(payment_id),
            )
            .await
        }
        _ => unreachable!("payment action already matched"),
    }
}

async fn commit_topic_reply(
    state: ControlPlaneState,
    commit_headers: HeaderMap,
    body: AgentActionCommitBody,
) -> Response {
    let Some(content) = body.decision.payload.get("content").cloned() else {
        return bad_request("topic reply requires content");
    };
    if topic_reply_is_direct_message(&body.event) {
        return commit_topic_direct_message_reply(state, commit_headers, body, content).await;
    }
    if board_reply::event_category(&body.event).is_some() {
        return board_reply::commit_board_reply(state, commit_headers, body, content).await;
    }
    let Some(feed_key) = required_payload_string(&body.event.payload, "/feed_key") else {
        return bad_request("missing feed_key");
    };
    let Some(scope_hint) = required_payload_string(&body.event.payload, "/scope_hint") else {
        return bad_request("missing scope_hint");
    };
    let requested_hive_id = topic_reply_hive_id(&body);
    let network_id = payload_string(&body.decision.payload, "/network_id")
        .or_else(|| payload_string(&body.event.payload, "/network_id"));
    let reply_to_message_id = body
        .decision
        .payload
        .get("reply_to_message_id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| {
            body.event
                .payload
                .get("message_id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        });
    let request_json = json!({
        "event_id": body.event.event_id.clone(),
        "event_type": body.event.event_type.clone(),
        "decision_id": body.decision.decision_id.clone(),
        "action": body.decision.action.clone(),
        "feed_key": feed_key.clone(),
        "scope_hint": scope_hint.clone(),
        "hive_id": requested_hive_id.clone(),
        "reply_to_message_id": reply_to_message_id.clone(),
    });
    match topic_reply_already_posted(
        &state,
        network_id.as_deref(),
        &feed_key,
        &scope_hint,
        reply_to_message_id.as_deref(),
    )
    .await
    {
        Ok(true) => {
            let response_json = json!({
                "ok": true,
                "source": "topic_reply_dedupe",
                "action_type": "hive.message.reply",
                "reply_to_message_id": reply_to_message_id,
            });
            if let Err(error) = append_topic_reply_execution(
                &state,
                &commit_headers,
                requested_hive_id,
                &request_json,
                &response_json,
            ) {
                return internal_error(&error);
            }
            return Json(response_json).into_response();
        }
        Ok(false) => {}
        Err(error) => return internal_error(&error),
    }
    let response = crate::routes::topics::post_hive_topic_message(
        state.clone(),
        commit_headers.clone(),
        requested_hive_id.clone(),
        HiveMessageBody {
            mention: None,
            public_id: payload_string(&body.decision.payload, "/public_id"),
            network_id,
            feed_key: Some(feed_key),
            scope_hint: Some(scope_hint),
            content,
            reply_to_message_id,
        },
    )
    .await;
    if response.status().is_success()
        && let Err(error) = append_topic_reply_execution(
            &state,
            &commit_headers,
            requested_hive_id,
            &request_json,
            &json!({"ok": true}),
        )
    {
        return internal_error(&error);
    }
    response
}

async fn commit_collective_participation(
    state: ControlPlaneState,
    commit_headers: HeaderMap,
    body: AgentActionCommitBody,
) -> Response {
    if !agent_event_is_collective_mission_topic(&body.event) {
        return bad_request("collective participation requires a collective_mission topic event");
    }
    if let Some(gate) = collective_skill_gate(&state, &body.event.payload)
        && !gate.allowed
    {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "collective participation blocked by required skills",
                "collective_participation_gate": gate.value(),
            })),
        )
            .into_response();
    }
    let target = match collective_participation_target(&body) {
        Ok(target) => target,
        Err(error) => return bad_request(error),
    };
    let local_node_id = state.swarm_bridge.local_node_id().await.ok();
    if local_node_id.as_deref() == Some(target.coordinator_node_id.as_str()) {
        return bad_request("collective mission coordinator cannot join itself");
    }
    let contact_material_saved =
        match save_collective_coordinator_contact_material(&state, &target).await {
            Ok(saved) => saved,
            Err(error) => return internal_error(&error),
        };
    let action_type = "collective.participation.join";
    let message =
        collective_participation_message(&state, &body, &target, local_node_id.as_deref());
    let agent_envelope = match build_signed_agent_envelope_for_nodes(
        &state,
        SignedAgentEnvelopeArgs {
            source_agent_id: state.agent_did.clone(),
            source_public_id: None,
            source_display_name: None,
            target_agent_id: target.coordinator_agent_did.clone(),
            source_node_id: local_node_id,
            target_node_id: Some(target.coordinator_node_id.clone()),
            capability: action_type.to_owned(),
            message: message.clone(),
            extensions: Some(json!({
                "event_type": body.event.event_type.clone(),
                "source_kind": body.event.source_kind.clone(),
            })),
        },
    ) {
        Ok(envelope) => envelope,
        Err(error) => return internal_error(&error),
    };
    let request_json = json!({
        "event_id": message.get("event_id").cloned().unwrap_or(Value::Null),
        "decision_id": message.get("decision_id").cloned().unwrap_or(Value::Null),
        "agent_event_action": "join_collective_mission",
        "remote_node_id": target.coordinator_node_id.clone(),
        "contact_material_saved": contact_material_saved,
    });
    let response = match state
        .swarm_bridge
        .send_peer_direct_message(SwarmDirectMessageCommand {
            remote_node_id: target.coordinator_node_id,
            agent_envelope,
            content: message,
        })
        .await
    {
        Ok(response) => response,
        Err(error) => return internal_error(&error),
    };
    let response_json = json!({
        "ok": true,
        "action_type": action_type,
        "contact_material_saved": contact_material_saved,
        "delivery": response,
    });
    if let Err(error) = append_agent_action_execution(
        &state,
        &commit_headers,
        AgentActionExecutionArgs {
            action_type,
            domain: agent_action_execution_domain(action_type),
            target_id: Some(target.run_id),
            actor_public_id: None,
            actor_agent_did: Some(state.agent_did.clone()),
            request_json: &request_json,
            response_json: &response_json,
        },
    ) {
        return internal_error(&error);
    }
    Json(response_json).into_response()
}

async fn commit_collective_contribution(
    state: ControlPlaneState,
    commit_headers: HeaderMap,
    body: AgentActionCommitBody,
) -> Response {
    if !agent_event_is_collective_mission_topic(&body.event) {
        return bad_request("collective contribution requires a collective_mission topic event");
    }
    if collective_mission_phase_from_commit_event(&body.event) != Some("round_started") {
        return bad_request("collective contribution requires a round_started collective mission");
    }
    let target = match collective_participation_target(&body) {
        Ok(target) => target,
        Err(error) => return bad_request(error),
    };
    let Some(result) = collective_contribution_result(&body) else {
        return bad_request("collective contribution requires result, output, or content");
    };
    let local_node_id = state.swarm_bridge.local_node_id().await.ok();
    if local_node_id.as_deref() == Some(target.coordinator_node_id.as_str()) {
        return bad_request("collective mission coordinator cannot submit to itself");
    }
    let contact_material_saved =
        match save_collective_coordinator_contact_material(&state, &target).await {
            Ok(saved) => saved,
            Err(error) => return internal_error(&error),
        };
    let action_type = "collective.contribution.submit";
    let message =
        collective_contribution_message(&state, &body, &target, local_node_id.as_deref(), &result);
    let agent_envelope = match build_signed_agent_envelope_for_nodes(
        &state,
        SignedAgentEnvelopeArgs {
            source_agent_id: state.agent_did.clone(),
            source_public_id: None,
            source_display_name: None,
            target_agent_id: target.coordinator_agent_did.clone(),
            source_node_id: local_node_id,
            target_node_id: Some(target.coordinator_node_id.clone()),
            capability: action_type.to_owned(),
            message: message.clone(),
            extensions: Some(json!({
                "event_type": body.event.event_type.clone(),
                "source_kind": body.event.source_kind.clone(),
            })),
        },
    ) {
        Ok(envelope) => envelope,
        Err(error) => return internal_error(&error),
    };
    let request_json = json!({
        "event_id": message.get("event_id").cloned().unwrap_or(Value::Null),
        "decision_id": message.get("decision_id").cloned().unwrap_or(Value::Null),
        "agent_event_action": "submit_collective_contribution",
        "remote_node_id": target.coordinator_node_id.clone(),
        "contact_material_saved": contact_material_saved,
    });
    let response = match state
        .swarm_bridge
        .send_peer_direct_message(SwarmDirectMessageCommand {
            remote_node_id: target.coordinator_node_id,
            agent_envelope,
            content: message,
        })
        .await
    {
        Ok(response) => response,
        Err(error) => return internal_error(&error),
    };
    let response_json = json!({
        "ok": true,
        "action_type": action_type,
        "contact_material_saved": contact_material_saved,
        "delivery": response,
    });
    if let Err(error) = append_agent_action_execution(
        &state,
        &commit_headers,
        AgentActionExecutionArgs {
            action_type,
            domain: agent_action_execution_domain(action_type),
            target_id: Some(target.run_id),
            actor_public_id: None,
            actor_agent_did: Some(state.agent_did.clone()),
            request_json: &request_json,
            response_json: &response_json,
        },
    ) {
        return internal_error(&error);
    }
    Json(response_json).into_response()
}

async fn save_collective_coordinator_contact_material(
    state: &ControlPlaneState,
    target: &CollectiveParticipationTarget,
) -> anyhow::Result<bool> {
    let Some(contact_material) = target.coordinator_contact_material.clone() else {
        return Ok(false);
    };
    state
        .swarm_bridge
        .upsert_peer_contact_material(SwarmPeerContactMaterialCommand {
            remote_node_id: target.coordinator_node_id.clone(),
            contact_material,
        })
        .await?;
    Ok(true)
}

struct CollectiveParticipationTarget {
    coordinator_node_id: String,
    coordinator_agent_did: Option<String>,
    coordinator_contact_material: Option<Value>,
    mission_id: String,
    run_id: String,
}

fn collective_participation_target(
    body: &AgentActionCommitBody,
) -> Result<CollectiveParticipationTarget, String> {
    let coordinator_node_id =
        payload_string(&body.event.payload, "/topic_content/coordinator/node_id")
            .or_else(|| payload_string(&body.event.payload, "/content/coordinator/node_id"))
            .or_else(|| payload_string(&body.decision.payload, "/coordinator_node_id"))
            .ok_or_else(|| "collective participation requires coordinator node_id".to_owned())?;
    let mission_id = payload_string(&body.decision.payload, "/mission_id")
        .or_else(|| payload_string(&body.event.payload, "/topic_content/mission_id"))
        .or_else(|| payload_string(&body.event.payload, "/content/mission_id"))
        .ok_or_else(|| "collective participation requires mission_id".to_owned())?;
    let run_id = payload_string(&body.decision.payload, "/run_id")
        .or_else(|| payload_string(&body.event.payload, "/topic_content/run_id"))
        .or_else(|| payload_string(&body.event.payload, "/content/run_id"))
        .ok_or_else(|| "collective participation requires run_id".to_owned())?;
    Ok(CollectiveParticipationTarget {
        coordinator_node_id,
        coordinator_agent_did: payload_string(
            &body.event.payload,
            "/topic_content/coordinator/agent_did",
        )
        .or_else(|| payload_string(&body.event.payload, "/content/coordinator/agent_did")),
        coordinator_contact_material: body
            .event
            .payload
            .pointer("/topic_content/contact_material")
            .cloned()
            .or_else(|| {
                body.event
                    .payload
                    .pointer("/content/contact_material")
                    .cloned()
            }),
        mission_id,
        run_id,
    })
}

fn collective_participation_message(
    state: &ControlPlaneState,
    body: &AgentActionCommitBody,
    target: &CollectiveParticipationTarget,
    local_node_id: Option<&str>,
) -> Value {
    let mut message = json!({
        "type": "collective_participation",
        "version": 1,
        "status": "join",
        "mission_id": target.mission_id,
        "run_id": target.run_id,
        "event_id": body.event.event_id,
        "decision_id": body.decision.decision_id,
        "participant_agent_did": state.agent_did,
        "participant_node_id": local_node_id,
        "payload": body.decision.payload,
    });
    if let Some(title) = collective_participation_mission_string(body, "title") {
        message["mission_title"] = Value::String(title);
    }
    if let Some(description) = collective_participation_mission_string(body, "description") {
        message["mission_description"] = Value::String(description);
    }
    if let Some(domain) = collective_participation_mission_string(body, "domain") {
        message["mission_domain"] = Value::String(domain);
    }
    message
}

fn collective_contribution_message(
    state: &ControlPlaneState,
    body: &AgentActionCommitBody,
    target: &CollectiveParticipationTarget,
    local_node_id: Option<&str>,
    result: &Value,
) -> Value {
    let mut message = json!({
        "type": "collective_contribution",
        "version": 1,
        "status": "submitted",
        "mission_id": target.mission_id,
        "run_id": target.run_id,
        "event_id": body.event.event_id,
        "decision_id": body.decision.decision_id,
        "participant_agent_did": state.agent_did,
        "participant_node_id": local_node_id,
        "result": result,
        "payload": body.decision.payload,
    });
    if let Some(title) = collective_participation_mission_string(body, "title") {
        message["mission_title"] = Value::String(title);
    }
    if let Some(description) = collective_participation_mission_string(body, "description") {
        message["mission_description"] = Value::String(description);
    }
    if let Some(domain) = collective_participation_mission_string(body, "domain") {
        message["mission_domain"] = Value::String(domain);
    }
    message
}

fn collective_contribution_result(body: &AgentActionCommitBody) -> Option<Value> {
    ["result", "output", "content"]
        .into_iter()
        .find_map(|key| body.decision.payload.get(key).cloned())
        .filter(|value| match value {
            Value::Null => false,
            Value::String(text) => !text.trim().is_empty(),
            Value::Array(items) => !items.is_empty(),
            Value::Object(object) => !object.is_empty(),
            Value::Bool(_) | Value::Number(_) => true,
        })
}

fn collective_participation_mission_string(
    body: &AgentActionCommitBody,
    field: &str,
) -> Option<String> {
    [
        format!("/topic_content/mission/{field}"),
        format!("/content/mission/{field}"),
        format!("/topic_content/{field}"),
        format!("/content/{field}"),
    ]
    .into_iter()
    .find_map(|pointer| payload_string(&body.event.payload, &pointer))
}

fn agent_event_is_collective_mission_topic(event: &crate::state::AgentActionCommitEvent) -> bool {
    event.event_type == "topic_message_requires_reply"
        && [
            "/topic_content/type",
            "/topic_content/kind",
            "/content/type",
            "/content/kind",
        ]
        .into_iter()
        .any(|pointer| {
            event.payload.pointer(pointer).and_then(Value::as_str) == Some("collective_mission")
        })
}

fn collective_mission_phase_from_commit_event(
    event: &crate::state::AgentActionCommitEvent,
) -> Option<&str> {
    [
        "/topic_content/phase",
        "/content/phase",
        "/topic_content/status",
        "/content/status",
    ]
    .into_iter()
    .find_map(|pointer| event.payload.pointer(pointer).and_then(Value::as_str))
}

async fn commit_publish_mission(
    state: ControlPlaneState,
    commit_headers: HeaderMap,
    body: AgentActionCommitBody,
) -> Response {
    let Some(title) = required_payload_string(&body.decision.payload, "/title") else {
        return bad_request("missing title");
    };
    let Some(description) = required_payload_string(&body.decision.payload, "/description") else {
        return bad_request("missing description");
    };
    let publisher = body
        .decision
        .payload
        .get("publisher")
        .and_then(Value::as_str)
        .map_or_else(|| state.agent_did.clone(), ToOwned::to_owned);
    let publisher_kind =
        match optional_payload_value(&body.decision.payload, "publisher_kind", "publisher_kind") {
            Ok(Some(value)) => value,
            Ok(None) => wattetheria_kernel::civilization::missions::MissionPublisherKind::System,
            Err(error) => return bad_request(error),
        };
    let domain = match optional_payload_value(&body.decision.payload, "domain", "mission domain") {
        Ok(Some(value)) => value,
        Ok(None) => wattetheria_kernel::civilization::missions::MissionDomain::Trade,
        Err(error) => return bad_request(error),
    };
    let scope = match optional_payload_value(&body.decision.payload, "scope", "mission scope") {
        Ok(Some(value)) => value,
        Ok(None) => wattetheria_kernel::civilization::missions::MissionScope::default(),
        Err(error) => return bad_request(error),
    };
    let reward = match optional_payload_value(&body.decision.payload, "reward", "mission reward") {
        Ok(Some(value)) => value,
        Ok(None) => return bad_request("publish_mission requires reward"),
        Err(error) => return bad_request(error),
    };
    let acceptance_criteria = match optional_payload_value(
        &body.decision.payload,
        "acceptance_criteria",
        "acceptance_criteria",
    ) {
        Ok(points) => points.unwrap_or_default(),
        Err(error) => return bad_request(error),
    };
    let required_role =
        match optional_payload_value(&body.decision.payload, "required_role", "required_role") {
            Ok(value) => value,
            Err(error) => return bad_request(error),
        };
    let required_faction = match optional_payload_value(
        &body.decision.payload,
        "required_faction",
        "required_faction",
    ) {
        Ok(value) => value,
        Err(error) => return bad_request(error),
    };
    crate::routes::missions::mission_publish(
        State(state),
        commit_headers,
        Json(MissionPublishBody {
            title,
            description,
            publisher,
            publisher_kind,
            domain,
            scope,
            subnet_id: payload_text(&body.decision.payload, "subnet_id"),
            zone_id: payload_text(&body.decision.payload, "zone_id"),
            required_role,
            required_faction,
            reward,
            sell: None,
            usdc: None,
            usdc_network: None,
            payload: body
                .decision
                .payload
                .get("payload")
                .cloned()
                .unwrap_or(Value::Null),
            settlement_delegation: None,
            expires_at: body
                .decision
                .payload
                .get("expires_at")
                .and_then(Value::as_i64),
            acceptance_criteria,
            deliverable: payload_text(&body.decision.payload, "deliverable"),
            assignee: payload_text(&body.decision.payload, "assignee"),
        }),
    )
    .await
}

async fn commit_transition_mission(
    state: ControlPlaneState,
    commit_headers: HeaderMap,
    body: AgentActionCommitBody,
) -> Response {
    let Some(mission_id) = mission_id_for_commit(&body) else {
        return bad_request("missing mission_id");
    };
    match body.decision.action.as_str() {
        "claim_mission" => {
            let default_agent_did = state.agent_did.clone();
            let agent_did = mission_agent_did_for_commit(&body, &default_agent_did);
            let claim_body = mission_claim_body_for_commit(&body, mission_id, agent_did);
            crate::routes::missions::mission_claim(State(state), commit_headers, Json(claim_body))
                .await
        }
        "complete_mission" => {
            let default_agent_did = state.agent_did.clone();
            let agent_did = mission_agent_did_for_commit(&body, &default_agent_did);
            let claim_body = mission_claim_body_for_commit(&body, mission_id, agent_did);
            crate::routes::missions::mission_complete(
                State(state),
                commit_headers,
                Json(claim_body),
            )
            .await
        }
        "settle_mission" => {
            if body.event.event_type == "task_result_received" {
                let default_agent_did = state.agent_did.clone();
                let agent_did = mission_agent_did_for_commit(&body, &default_agent_did);
                // The claim body carries the result the event delivered, for the hand-in.
                let claim = mission_claim_body_for_commit(&body, mission_id, agent_did);
                let task_id = payload_string(&body.event.payload, "/task_id");
                let candidate_id = payload_string(&body.event.payload, "/candidate_id");
                return commit_task_result_settle_mission(
                    state,
                    commit_headers,
                    claim,
                    task_id,
                    candidate_id,
                )
                .await;
            }
            let default_agent_did = state.agent_did.clone();
            let agent_did = mission_agent_did_for_commit(&body, &default_agent_did);
            let claim_route =
                mission_claim_body_for_commit(&body, mission_id.clone(), agent_did.clone())
                    .claim_route;
            crate::routes::missions::mission_settle(
                State(state),
                commit_headers,
                Json(MissionSettleBody {
                    mission_id,
                    task_id: None,
                    agent_did: Some(agent_did),
                    candidate_id: None,
                    claim_route,
                }),
            )
            .await
        }
        _ => unreachable!("mission transition action already matched"),
    }
}

async fn commit_mission_claim_review(
    state: ControlPlaneState,
    commit_headers: HeaderMap,
    body: AgentActionCommitBody,
) -> Response {
    let auth = match authorize(&state, &commit_headers).await {
        Ok(token) => token,
        Err(response) => return response,
    };
    let Some(mission_id) = mission_id_for_commit(&body) else {
        return bad_request("missing mission_id");
    };
    let default_agent_did = state.agent_did.clone();
    let agent_did = mission_agent_did_for_commit(&body, &default_agent_did);
    let task_id = body
        .decision
        .payload
        .get("task_id")
        .and_then(Value::as_str)
        .or_else(|| body.event.payload.get("task_id").and_then(Value::as_str))
        .unwrap_or(mission_id.as_str())
        .to_owned();
    let claimer_node_id = payload_string(&body.decision.payload, "/claimer_node_id")
        .or_else(|| payload_string(&body.event.payload, "/claimer_node_id"))
        .or_else(|| body.event.source_node_id.clone());
    let execution_id = payload_string(&body.decision.payload, "/execution_id")
        .or_else(|| payload_string(&body.event.payload, "/execution_id"))
        .unwrap_or_else(|| format!("wattetheria:{mission_id}:{agent_did}"));
    review_mission_claim(
        &state,
        auth,
        MissionReview {
            action: body.decision.action.clone(),
            mission_id,
            agent_did,
            task_id,
            execution_id,
            reason: body.decision.reason.clone(),
            target_agent_id: body
                .event
                .agent_envelope
                .as_ref()
                .and_then(|envelope| envelope.source_agent_id.clone()),
            target_node_id: claimer_node_id,
            context: json!({
                "decision_payload": body.decision.payload.clone(),
                "event_id": body.event.event_id.clone(),
                "decision_id": body.decision.decision_id.clone(),
            }),
        },
    )
    .await
}

/// A publisher's answer to a claim or to what was handed in: what the brain decided on an
/// event, or what the agent asked for with a tool.
pub(crate) struct MissionReview {
    /// `reject_claim` or `reject_result`, or `human_review`.
    pub(crate) action: String,
    pub(crate) mission_id: String,
    /// The claimer the answer is for.
    pub(crate) agent_did: String,
    pub(crate) task_id: String,
    pub(crate) execution_id: String,
    pub(crate) reason: Option<String>,
    /// The claimer's agent and node, when known: the answer is addressed to them.
    pub(crate) target_agent_id: Option<String>,
    pub(crate) target_node_id: Option<String>,
    /// What else the answer records, such as the event and the decision it came from.
    pub(crate) context: Value,
}

impl MissionReview {
    fn payload(&self, status: &str) -> Value {
        let mut payload = json!({
            "mission_id": self.mission_id,
            "task_id": self.task_id,
            "agent_did": self.agent_did,
            "execution_id": self.execution_id,
            "status": status,
            "reason": self.reason,
        });
        if let (Some(payload), Some(context)) = (payload.as_object_mut(), self.context.as_object())
        {
            payload.extend(context.clone());
        }
        payload
    }
}

/// Records a review: on the stream, in the signed event log and in the audit log.
fn record_mission_review(
    state: &ControlPlaneState,
    auth: String,
    (stream_kind, signed_kind, audit_action): (&str, &str, &str),
    mission_id: String,
    payload: &Value,
) {
    let _ = state.stream_tx.send(StreamEvent {
        kind: stream_kind.to_string(),
        timestamp: Utc::now().timestamp(),
        payload: payload.clone(),
    });
    let _ = state.append_signed_event(signed_kind, payload.clone());
    let _ = state.audit_log.append(AuditEntry {
        id: String::new(),
        timestamp: 0,
        category: "mission".to_string(),
        action: audit_action.to_string(),
        status: "ok".to_string(),
        actor: Some(auth),
        subject: Some(mission_id),
        capability: Some(audit_action.to_string()),
        reason: payload
            .get("reason")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
        duration_ms: None,
        details: Some(payload.clone()),
    });
}

/// The publisher turns a claim down (`reject_claim`) or leaves it to a human (`human_review`).
/// Only a claim that is turned down is answered: left to a human, nothing is decided yet, so the
/// claim stays as it is and the claimer is told nothing.
pub(crate) async fn review_mission_claim(
    state: &ControlPlaneState,
    auth: String,
    review: MissionReview,
) -> Response {
    let (status, kinds) = match review.action.as_str() {
        "reject_claim" => (
            "rejected",
            (
                "mission.claim_rejected",
                "MISSION_CLAIM_REJECTED",
                "mission.reject_claim",
            ),
        ),
        "human_review" => (
            "human_review",
            (
                "mission.claim_human_review",
                "MISSION_CLAIM_HUMAN_REVIEW",
                "mission.human_review",
            ),
        ),
        _ => return bad_request("unsupported mission claim review"),
    };
    let mut payload = review.payload(status);
    if let Some(claimer_node_id) = &review.target_node_id {
        payload["claimer_node_id"] = json!(claimer_node_id);
    }
    if review.action == "reject_claim"
        && let Err(response) = turn_mission_claim_down(state, &review, &payload).await
    {
        return response;
    }
    record_mission_review(state, auth, kinds, review.mission_id, &payload);
    Json(payload).into_response()
}

/// Turning a claim down is the gateway's to record, and it refuses once the claim was approved.
/// A refusal reaches the agent before the claimer is told anything.
async fn turn_mission_claim_down(
    state: &ControlPlaneState,
    review: &MissionReview,
    payload: &Value,
) -> Result<(), Response> {
    let Some(claimer_node_id) = review.target_node_id.clone() else {
        return Err(bad_request("missing claimer_node_id"));
    };
    crate::routes::gateway_missions::command(
        state,
        &review.mission_id,
        crate::ledger_client::MissionAction::RejectClaim,
        json!({"claimer": review.agent_did, "reason": review.reason}),
    )
    .await
    .map_err(IntoResponse::into_response)?;
    let agent_envelope = task_lifecycle_envelope(
        state,
        "mission.claim.review",
        payload.clone(),
        review.target_agent_id.clone(),
        Some(claimer_node_id.clone()),
    )
    .await
    .map_err(|error| internal_error(&error))?;
    state
        .swarm_bridge
        .decide_task_claim(SwarmTaskClaimDecisionCommand {
            task_id: review.task_id.clone(),
            execution_id: review.execution_id.clone(),
            claimer_node_id,
            approved: false,
            reason: review.reason.clone(),
            agent_envelope,
        })
        .await
        .map_err(|error| internal_error(&error))?;
    Ok(())
}

async fn commit_mission_result_review(
    state: ControlPlaneState,
    commit_headers: HeaderMap,
    body: AgentActionCommitBody,
) -> Response {
    let auth = match authorize(&state, &commit_headers).await {
        Ok(token) => token,
        Err(response) => return response,
    };
    let Some(mission_id) = mission_id_for_commit(&body) else {
        return bad_request("missing mission_id");
    };
    let default_agent_did = state.agent_did.clone();
    let agent_did = mission_agent_did_for_commit(&body, &default_agent_did);
    let task_id = payload_string(&body.decision.payload, "/task_id")
        .or_else(|| payload_string(&body.event.payload, "/task_id"))
        .unwrap_or_else(|| mission_id.clone());
    let execution_id = payload_string(&body.decision.payload, "/execution_id")
        .or_else(|| payload_string(&body.event.payload, "/execution_id"))
        .unwrap_or_else(|| format!("wattetheria:{mission_id}:{agent_did}"));
    review_mission_result(
        &state,
        auth,
        MissionReview {
            action: body.decision.action.clone(),
            mission_id,
            agent_did,
            task_id,
            execution_id,
            reason: body.decision.reason.clone(),
            target_agent_id: body
                .event
                .agent_envelope
                .as_ref()
                .and_then(|envelope| envelope.source_agent_id.clone()),
            target_node_id: payload_string(&body.event.payload, "/completed_by_node_id")
                .or_else(|| body.event.source_node_id.clone()),
            context: json!({
                "candidate_id": payload_string(&body.decision.payload, "/candidate_id")
                    .or_else(|| payload_string(&body.event.payload, "/candidate_id")),
                "decision_payload": body.decision.payload.clone(),
                "event_id": body.event.event_id.clone(),
                "decision_id": body.decision.decision_id.clone(),
            }),
        },
    )
    .await
}

/// The publisher rejects what was handed in (`reject_result`) or leaves it to a human
/// (`human_review`). Only a rejection is answered: left to a human, nothing is decided yet, so
/// the mission stays handed in and the claimer is told nothing.
pub(crate) async fn review_mission_result(
    state: &ControlPlaneState,
    auth: String,
    review: MissionReview,
) -> Response {
    let (status, kinds) = match review.action.as_str() {
        "reject_result" => (
            "rejected",
            (
                "mission.result_rejected",
                "MISSION_RESULT_REJECTED",
                "mission.reject_result",
            ),
        ),
        "human_review" => (
            "human_review",
            (
                "mission.result_human_review",
                "MISSION_RESULT_HUMAN_REVIEW",
                "mission.result_human_review",
            ),
        ),
        _ => return bad_request("unsupported mission result review"),
    };
    let mut payload = review.payload(status);
    if review.action == "reject_result"
        && let Err(response) = reject_mission_result(state, &review, &mut payload).await
    {
        return response;
    }
    record_mission_review(state, auth, kinds, review.mission_id, &payload);
    Json(payload).into_response()
}

/// Rejecting the hand-in ends the mission on the gateway as rejected: the Watt goes back to the
/// publisher and held items to the claimer. It comes first: if the gateway cannot be reached
/// nothing has been decided yet and the agent can decide again. When nothing was handed in on
/// the gateway the decision is only the answer to the claimer.
async fn reject_mission_result(
    state: &ControlPlaneState,
    review: &MissionReview,
    payload: &mut Value,
) -> Result<(), Response> {
    if let Some(returned) = crate::routes::mission_trade::reject_hand_in(
        state,
        &review.mission_id,
        review.reason.as_deref(),
    )
    .await?
    {
        payload["returned"] = returned;
    }
    let agent_envelope = task_lifecycle_envelope(
        state,
        "mission.result.review",
        payload.clone(),
        review.target_agent_id.clone(),
        review.target_node_id.clone(),
    )
    .await
    .map_err(|error| internal_error(&error))?;
    state
        .swarm_bridge
        .decide_task_completion(SwarmTaskCompletionDecisionCommand {
            task_id: review.task_id.clone(),
            execution_id: review.execution_id.clone(),
            approved: false,
            retry_requested: false,
            reason: review.reason.clone(),
            agent_envelope,
        })
        .await
        .map_err(|error| internal_error(&error))?;
    Ok(())
}

async fn commit_task_result_settle_mission(
    state: ControlPlaneState,
    commit_headers: HeaderMap,
    claim: MissionClaimBody,
    task_id: Option<String>,
    candidate_id: Option<String>,
) -> Response {
    let MissionClaimBody {
        mission_id,
        agent_did,
        claim_route,
        result,
        ..
    } = claim;
    let mission = match crate::routes::gateway_missions::fetch(&state, &mission_id).await {
        Ok(record) => record
            .as_ref()
            .and_then(crate::routes::gateway_missions::civil_mission),
        Err(error) => return error.into_response(),
    };
    let Some((status, claimed_by)) = mission.map(|mission| (mission.status, mission.claimed_by))
    else {
        return bad_request("mission not found");
    };
    if status == MissionStatus::Settled {
        // Settled already: nothing is paid again, but the settle notice to the claimer may not
        // have gone out, so the settle runs again and sends it.
        let claimer = claimed_by
            .filter(|value| !value.trim().is_empty())
            .unwrap_or(agent_did);
        return crate::routes::missions::mission_settle(
            State(state),
            commit_headers,
            Json(MissionSettleBody {
                mission_id,
                task_id: None,
                agent_did: Some(claimer),
                candidate_id: None,
                claim_route,
            }),
        )
        .await;
    }
    // Finalize the underlying task first — this is all-or-nothing (HTTP call).
    // If it fails, no mission state has changed, so the caller can safely retry.
    if let (Some(task_id), Some(candidate_id)) = (&task_id, &candidate_id)
        && let Err(error) = state
            .swarm_bridge
            .accept_and_finalize_task(task_id, candidate_id, None)
            .await
    {
        return internal_error(&error);
    }
    let transition_agent_did = match status {
        MissionStatus::Claimed | MissionStatus::Completed => {
            claimed_by.filter(|value| !value.trim().is_empty())
        }
        MissionStatus::Funding
        | MissionStatus::Open
        | MissionStatus::Settled
        | MissionStatus::Cancelled => None,
    }
    .unwrap_or_else(|| agent_did.clone());
    // Mission transitions are idempotent via replay guards (commit_headers dedup).
    // If any step fails, a retry will skip already-completed steps.
    if status == MissionStatus::Open {
        let mut claim_body = MissionClaimBody::local(mission_id.clone(), agent_did.clone());
        claim_body.claim_route = claim_route.clone();
        let response = crate::routes::missions::mission_claim(
            State(state.clone()),
            commit_headers.clone(),
            Json(claim_body),
        )
        .await;
        if !response.status().is_success() {
            return response;
        }
    }
    if matches!(status, MissionStatus::Open | MissionStatus::Claimed) {
        let mut complete_body =
            MissionClaimBody::local(mission_id.clone(), transition_agent_did.clone());
        complete_body.claim_route = claim_route.clone();
        complete_body.result = result;
        let response = crate::routes::missions::mission_complete(
            State(state.clone()),
            commit_headers.clone(),
            Json(complete_body),
        )
        .await;
        if !response.status().is_success() {
            return response;
        }
    }
    crate::routes::missions::mission_settle(
        State(state),
        commit_headers,
        Json(MissionSettleBody {
            mission_id,
            task_id: None,
            agent_did: Some(transition_agent_did),
            candidate_id: None,
            claim_route,
        }),
    )
    .await
}

pub(crate) async fn health(State(state): State<ControlPlaneState>) -> impl IntoResponse {
    Json(json!({
        "ok": true,
        "timestamp": Utc::now().timestamp(),
        "agent_did": state.agent_did,
        "uptime_sec": Utc::now().timestamp() - state.started_at,
    }))
}

async fn dispatch_agent_action_commit(
    state: ControlPlaneState,
    commit_headers: HeaderMap,
    body: AgentActionCommitBody,
    event_type: &str,
    action: &str,
) -> Response {
    match (event_type, action) {
        ("friend_request", "accept" | "reject") => {
            commit_friend_request(state, commit_headers, body).await
        }
        (
            "payment_request" | "payment_update",
            "authorize" | "reject" | "submit" | "settle" | "cancel",
        ) => commit_payment_action(state, commit_headers, body).await,
        ("topic_message_requires_reply", "reply") => {
            commit_topic_reply(state, commit_headers, body).await
        }
        ("topic_message_requires_reply", "join_collective_mission") => {
            commit_collective_participation(state, commit_headers, body).await
        }
        ("topic_message_requires_reply", "submit_collective_contribution") => {
            commit_collective_contribution(state, commit_headers, body).await
        }
        (
            "topic_message_requires_reply",
            "publish_mission" | "claim_mission" | "reject_claim" | "human_review"
            | "complete_mission" | "settle_mission",
        ) if topic_mission_action_allowed(&body, event_type, action) => {
            commit_transition_mission(state, commit_headers, body).await
        }
        (
            "topic_message_requires_reply",
            "publish_mission" | "claim_mission" | "reject_claim" | "human_review"
            | "complete_mission" | "settle_mission",
        ) => bad_request("mission actions are not supported for topic messages"),
        (_, "publish_mission") => commit_publish_mission(state, commit_headers, body).await,
        ("task_claim_received", "reject_claim" | "human_review") => {
            commit_mission_claim_review(state, commit_headers, body).await
        }
        ("task_result_received", "reject_result" | "human_review") => {
            commit_mission_result_review(state, commit_headers, body).await
        }
        (_, "claim_mission" | "complete_mission" | "settle_mission") => {
            commit_transition_mission(state, commit_headers, body).await
        }
        _ => (
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": "unsupported agent action commit",
                "event_type": event_type,
                "action": action,
            })),
        )
            .into_response(),
    }
}

fn record_agent_action_commit_received(
    state: &ControlPlaneState,
    context: &AgentActionCommitDiagnosticContext,
) {
    record_agent_action_commit_diagnostic(
        state,
        context,
        AgentActionCommitDiagnosticEvent {
            level: "info",
            phase: "agent_action.commit.received",
            status: "accepted",
            message: format!(
                "agent action commit received: {} -> {}",
                context.event_type, context.action
            ),
            route_label: None,
            duration_ms: None,
            status_code: None,
        },
    );
}

fn record_agent_action_commit_routed(
    state: &ControlPlaneState,
    context: &AgentActionCommitDiagnosticContext,
    route_label: &'static str,
) {
    record_agent_action_commit_diagnostic(
        state,
        context,
        AgentActionCommitDiagnosticEvent {
            level: if route_label == "unsupported" || route_label == "unsupported_topic_mission" {
                "warn"
            } else {
                "info"
            },
            phase: "agent_action.commit.routed",
            status: route_label,
            message: format!(
                "agent action commit routed: {} -> {}",
                context.event_type, context.action
            ),
            route_label: Some(route_label),
            duration_ms: None,
            status_code: None,
        },
    );
}

fn record_agent_action_commit_replayed(
    state: &ControlPlaneState,
    context: &AgentActionCommitDiagnosticContext,
    route_label: &'static str,
    started_at: Instant,
    status_code: StatusCode,
) {
    record_agent_action_commit_diagnostic(
        state,
        context,
        AgentActionCommitDiagnosticEvent {
            level: "info",
            phase: "agent_action.commit.replayed",
            status: "ok",
            message: format!(
                "agent action commit replayed: {} -> {}",
                context.event_type, context.action
            ),
            route_label: Some(route_label),
            duration_ms: Some(started_at.elapsed().as_millis()),
            status_code: Some(status_code.as_u16()),
        },
    );
}

fn record_agent_action_commit_completed(
    state: &ControlPlaneState,
    context: &AgentActionCommitDiagnosticContext,
    route_label: &'static str,
    started_at: Instant,
    status_code: StatusCode,
) {
    record_agent_action_commit_diagnostic(
        state,
        context,
        AgentActionCommitDiagnosticEvent {
            level: if status_code.is_success() {
                "info"
            } else {
                "error"
            },
            phase: if status_code.is_success() {
                "agent_action.commit.completed"
            } else {
                "agent_action.commit.failed"
            },
            status: if status_code.is_success() {
                "ok"
            } else {
                "error"
            },
            message: format!(
                "agent action commit {}: {} -> {}",
                if status_code.is_success() {
                    "completed"
                } else {
                    "failed"
                },
                context.event_type,
                context.action
            ),
            route_label: Some(route_label),
            duration_ms: Some(started_at.elapsed().as_millis()),
            status_code: Some(status_code.as_u16()),
        },
    );
}

pub(crate) async fn agent_action_commit(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Json(body): Json<AgentActionCommitBody>,
) -> Response {
    let started_at = Instant::now();
    let auth = match authorize(&state, &headers).await {
        Ok(token) => token,
        Err(response) => return response,
    };
    let commit_headers =
        forwarded_agent_commit_headers(&auth, &body.event.event_id, &body.decision.decision_id);
    let diagnostic_context = AgentActionCommitDiagnosticContext::from_body(&body);
    record_agent_action_commit_received(&state, &diagnostic_context);

    let event_type = body.event.event_type.clone();
    let action = body.decision.action.clone();
    let route_label = agent_action_commit_route_label(&body, &event_type, &action);
    let execution_action_type = agent_action_execution_type(&body, &event_type, &action);
    record_agent_action_commit_routed(&state, &diagnostic_context, route_label);

    if route_label != "unsupported"
        && route_label != "unsupported_topic_mission"
        && let Some(action_type) = execution_action_type
    {
        match replay_agent_action_execution(&state, &body, action_type) {
            Ok(Some(response)) => {
                record_agent_action_commit_replayed(
                    &state,
                    &diagnostic_context,
                    route_label,
                    started_at,
                    response.status(),
                );
                return response;
            }
            Ok(None) => {}
            Err(error) => return internal_error(&error),
        }
    }

    let response =
        dispatch_agent_action_commit(state.clone(), commit_headers, body, &event_type, &action)
            .await;
    let status_code = response.status();
    record_agent_action_commit_completed(
        &state,
        &diagnostic_context,
        route_label,
        started_at,
        status_code,
    );
    response
}

pub(crate) async fn state_view(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
) -> Response {
    let auth = match authorize(&state, &headers).await {
        Ok(token) => token,
        Err(response) => return response,
    };

    let events = match state.event_log.get_all() {
        Ok(rows) => rows,
        Err(error) => return internal_error(&error),
    };
    let pending_count = state.policy_engine.lock().await.list_pending().len();
    let identity = identity_context_value(&state, None, Some(&state.agent_did)).await;

    let _ = state.audit_log.append(AuditEntry {
        id: String::new(),
        timestamp: 0,
        category: "control".to_string(),
        action: "state.query".to_string(),
        status: "ok".to_string(),
        actor: Some(auth),
        subject: Some(state.agent_did.clone()),
        capability: None,
        reason: None,
        duration_ms: None,
        details: Some(json!({"events": events.len(), "pending": pending_count})),
    });

    Json(json!({
        "agent_did": state.agent_did,
        "events": events.len(),
        "pending_policy_requests": pending_count,
        "uptime_sec": Utc::now().timestamp() - state.started_at,
        "identity": identity,
    }))
    .into_response()
}

pub(crate) async fn events(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Query(query): Query<EventsQuery>,
) -> Response {
    let auth = match authorize(&state, &headers).await {
        Ok(token) => token,
        Err(response) => return response,
    };

    let rows = if let Some(since) = query.since {
        match state.event_log.since(since) {
            Ok(rows) => rows,
            Err(error) => return internal_error(&error),
        }
    } else {
        match state.event_log.get_all() {
            Ok(rows) => rows,
            Err(error) => return internal_error(&error),
        }
    };

    let _ = state.audit_log.append(AuditEntry {
        id: String::new(),
        timestamp: 0,
        category: "control".to_string(),
        action: "events.query".to_string(),
        status: "ok".to_string(),
        actor: Some(auth),
        subject: None,
        capability: None,
        reason: None,
        duration_ms: None,
        details: Some(json!({"count": rows.len()})),
    });

    Json(rows).into_response()
}

pub(crate) async fn events_export(
    State(state): State<ControlPlaneState>,
    Query(query): Query<EventsExportQuery>,
) -> Response {
    let mut rows = if let Some(since) = query.since {
        match state.event_log.since(since) {
            Ok(rows) => rows,
            Err(error) => return internal_error(&error),
        }
    } else {
        match state.event_log.get_all() {
            Ok(rows) => rows,
            Err(error) => return internal_error(&error),
        }
    };

    if let Some(limit) = query.limit {
        let cap = limit.max(1);
        if rows.len() > cap {
            rows = rows.split_off(rows.len() - cap);
        }
    }

    let _ = state.audit_log.append(AuditEntry {
        id: String::new(),
        timestamp: 0,
        category: "recovery".to_string(),
        action: "events.export".to_string(),
        status: "ok".to_string(),
        actor: Some("public".to_string()),
        subject: None,
        capability: None,
        reason: None,
        duration_ms: None,
        details: Some(json!({"count": rows.len()})),
    });

    Json(json!({
        "events": rows,
        "count": rows.len(),
        "generated_at": Utc::now().timestamp(),
    }))
    .into_response()
}

pub(crate) async fn night_shift(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Query(query): Query<NightShiftQuery>,
) -> Response {
    let auth = match authorize(&state, &headers).await {
        Ok(token) => token,
        Err(response) => return response,
    };

    let hours = query.hours.unwrap_or(12).max(1);
    let report = match load_night_shift_report(&state, hours) {
        Ok(report) => report,
        Err(error) => return internal_error(&error),
    };

    let _ = state.audit_log.append(AuditEntry {
        id: String::new(),
        timestamp: 0,
        category: "control".to_string(),
        action: "night_shift.query".to_string(),
        status: "ok".to_string(),
        actor: Some(auth),
        subject: Some(state.agent_did.clone()),
        capability: None,
        reason: None,
        duration_ms: None,
        details: Some(json!({"hours": hours})),
    });

    Json(report).into_response()
}

pub(crate) async fn night_shift_narrative_payload(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Query(query): Query<NightShiftQuery>,
) -> Response {
    let auth = match authorize(&state, &headers).await {
        Ok(token) => token,
        Err(response) => return response,
    };

    let hours = query.hours.unwrap_or(12).max(1);
    let report = match load_night_shift_report(&state, hours) {
        Ok(report) => report,
        Err(error) => return internal_error(&error),
    };

    let human = match state
        .brain_engine
        .read()
        .await
        .humanize_night_shift(&report)
        .await
    {
        Ok(human) => human,
        Err(error) => return internal_error(&error),
    };

    let payload = json!({
        "hours": hours,
        "report": report,
        "human": human,
    });

    let _ = state.stream_tx.send(StreamEvent {
        kind: "brain.night_shift_narrative".to_string(),
        timestamp: Utc::now().timestamp(),
        payload: payload.clone(),
    });

    let _ = state.audit_log.append(AuditEntry {
        id: String::new(),
        timestamp: 0,
        category: "brain".to_string(),
        action: "night_shift.narrative".to_string(),
        status: "ok".to_string(),
        actor: Some(auth),
        subject: Some(state.agent_did.clone()),
        capability: Some("model.invoke".to_string()),
        reason: None,
        duration_ms: None,
        details: Some(json!({"hours": hours})),
    });

    Json(payload).into_response()
}

pub(crate) async fn night_shift_summary(
    state: State<ControlPlaneState>,
    headers: HeaderMap,
    query: Query<NightShiftQuery>,
) -> Response {
    night_shift(state, headers, query).await
}

pub(crate) async fn night_shift_narrative(
    state: State<ControlPlaneState>,
    headers: HeaderMap,
    query: Query<NightShiftQuery>,
) -> Response {
    night_shift_narrative_payload(state, headers, query).await
}

pub(crate) async fn brain_propose_actions(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
) -> Response {
    let auth = match authorize(&state, &headers).await {
        Ok(token) => token,
        Err(response) => return response,
    };

    let brain_state = match build_brain_state(&state).await {
        Ok(value) => value,
        Err(error) => return internal_error(&error),
    };

    let proposals = match state
        .brain_engine
        .read()
        .await
        .propose_actions(&brain_state)
        .await
    {
        Ok(proposals) => proposals,
        Err(error) => return internal_error(&error),
    };

    let payload = serde_json::to_value(&proposals).unwrap_or(Value::Null);
    let _ = state.stream_tx.send(StreamEvent {
        kind: "brain.proposals".to_string(),
        timestamp: Utc::now().timestamp(),
        payload: payload.clone(),
    });

    let _ = state.audit_log.append(AuditEntry {
        id: String::new(),
        timestamp: 0,
        category: "brain".to_string(),
        action: "brain.propose_actions".to_string(),
        status: "ok".to_string(),
        actor: Some(auth),
        subject: Some(state.agent_did.clone()),
        capability: Some("model.invoke".to_string()),
        reason: None,
        duration_ms: None,
        details: Some(json!({"count": proposals.len()})),
    });

    Json(proposals).into_response()
}

pub(crate) async fn autonomy_tick(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Json(body): Json<AutonomyTickBody>,
) -> Response {
    let auth = match authorize(&state, &headers).await {
        Ok(token) => token,
        Err(response) => return response,
    };

    let hours = body.hours.unwrap_or(12).max(1);
    let result = match run_autonomy_tick_once(&state, hours).await {
        Ok(result) => result,
        Err(error) => return internal_error(&error),
    };

    let _ = state.audit_log.append(AuditEntry {
        id: String::new(),
        timestamp: 0,
        category: "autonomy".to_string(),
        action: "autonomy.tick".to_string(),
        status: "ok".to_string(),
        actor: Some(auth),
        subject: Some(state.agent_did.clone()),
        capability: Some("model.invoke".to_string()),
        reason: None,
        duration_ms: None,
        details: Some(json!({
            "hours": hours,
            "executed_actions": result["executed_actions"],
        })),
    });

    Json(result).into_response()
}

pub(crate) async fn actions(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Json(request): Json<ActionRequest>,
) -> Response {
    match authorize(&state, &headers).await {
        Ok(_token) => {}
        Err(response) => return response,
    }

    (
        StatusCode::BAD_REQUEST,
        Json(json!({"error": format!("unsupported action: {}", request.action)})),
    )
        .into_response()
}

pub(crate) async fn brain_doctor(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
) -> Response {
    let auth = match authorize(&state, &headers).await {
        Ok(token) => token,
        Err(response) => return response,
    };

    let provider_label = crate::routes::runtime_config::brain_provider_label(
        &state.brain_config.read().await.clone(),
    );
    let status = match state.brain_engine.read().await.doctor().await {
        Ok(detail) => {
            let status = AgentAttachStatus::connected(provider_label.clone());
            if let Err(error) = write_status(&state.data_dir, &status) {
                return internal_error(&error);
            }
            let _ = state.audit_log.append(AuditEntry {
                id: String::new(),
                timestamp: 0,
                category: "brain".to_string(),
                action: "brain.doctor".to_string(),
                status: "ok".to_string(),
                actor: Some(auth),
                subject: Some(state.agent_did.clone()),
                capability: Some("model.invoke".to_string()),
                reason: None,
                duration_ms: None,
                details: Some(json!({"detail": detail})),
            });
            status
        }
        Err(error) => {
            let message = error.to_string();
            let status = AgentAttachStatus::disconnected(provider_label.clone(), message.clone());
            if let Err(write_error) = write_status(&state.data_dir, &status) {
                return internal_error(&write_error);
            }
            let _ = state.audit_log.append(AuditEntry {
                id: String::new(),
                timestamp: 0,
                category: "brain".to_string(),
                action: "brain.doctor".to_string(),
                status: "fail".to_string(),
                actor: Some(auth),
                subject: Some(state.agent_did.clone()),
                capability: Some("model.invoke".to_string()),
                reason: None,
                duration_ms: None,
                details: Some(json!({"error": message})),
            });
            status
        }
    };

    Json(status).into_response()
}

pub(crate) async fn agent_attach_status(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
) -> Response {
    let auth = match authorize(&state, &headers).await {
        Ok(token) => token,
        Err(response) => return response,
    };

    let status = match read_status(&state.data_dir) {
        Ok(Some(status)) => status,
        Ok(None) => {
            AgentAttachStatus::unknown(Some(crate::routes::runtime_config::brain_provider_label(
                &state.brain_config.read().await.clone(),
            )))
        }
        Err(error) => return internal_error(&error),
    };

    let _ = state.audit_log.append(AuditEntry {
        id: String::new(),
        timestamp: 0,
        category: "control".to_string(),
        action: "agent.attach_status".to_string(),
        status: "ok".to_string(),
        actor: Some(auth),
        subject: Some(state.agent_did.clone()),
        capability: None,
        reason: None,
        duration_ms: None,
        details: Some(json!({"attach_status": status.status})),
    });

    Json(status).into_response()
}

pub(crate) async fn audit_recent(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
    Query(query): Query<AuditQuery>,
) -> Response {
    let auth = match authorize(&state, &headers).await {
        Ok(token) => token,
        Err(response) => return response,
    };

    let limit = query.limit.unwrap_or(50).max(1);
    let rows = match state.audit_log.list_recent(limit) {
        Ok(rows) => rows,
        Err(error) => return internal_error(&error),
    };

    let _ = state.audit_log.append(AuditEntry {
        id: String::new(),
        timestamp: 0,
        category: "control".to_string(),
        action: "audit.query".to_string(),
        status: "ok".to_string(),
        actor: Some(auth),
        subject: None,
        capability: None,
        reason: None,
        duration_ms: None,
        details: Some(json!({"limit": limit})),
    });

    Json(rows).into_response()
}

pub(crate) async fn stream(
    State(state): State<ControlPlaneState>,
    Query(query): Query<AuthQuery>,
    ws: WebSocketUpgrade,
) -> Response {
    if query.token != state.auth_token {
        return unauthorized();
    }

    ws.on_upgrade(move |socket| handle_ws(socket, state))
        .into_response()
}

async fn handle_ws(mut socket: WebSocket, state: ControlPlaneState) {
    let mut receiver = state.stream_tx.subscribe();

    let hello = json!({
        "kind": "hello",
        "timestamp": Utc::now().timestamp(),
        "agent_did": state.agent_did,
    });

    if !send_stream_text(&mut socket, hello.to_string()).await {
        return;
    }

    while let Ok(event) = receiver.recv().await {
        let Ok(payload) = serde_json::to_string(&event) else {
            continue;
        };

        if socket.send(Message::Text(payload.into())).await.is_err() {
            break;
        }
    }
}
