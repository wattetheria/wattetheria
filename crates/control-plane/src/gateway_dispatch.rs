use crate::gateway_account;
use crate::routes::client_api::{SignedPublicClientSnapshot, build_signed_public_client_snapshot};
use crate::state::{ClientExportQuery, ControlPlaneState, StreamEvent};
use anyhow::{Context, Result};
use reqwest::Client;
use serde_json::Value;
pub use wattetheria_gateway_contract::{
    DataKind as GatewayDataKind, EventScope as GatewayEventScope,
    NodeEventPayload as GatewayNodeEventPayload,
    ProvisionalExportPolicy as GatewayProvisionalExportPolicy,
    SignedNodeEvent as SignedGatewayNodeEvent, Visibility as GatewayVisibility,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayDispatchPlan {
    pub data_kind: GatewayDataKind,
    pub visibility: GatewayVisibility,
    pub provisional_policy: GatewayProvisionalExportPolicy,
    pub scope: GatewayEventScope,
    pub identity_key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GatewayDispatchDecision {
    pub data_kind: Option<GatewayDataKind>,
    pub mechanism_path: GatewayMechanismPath,
    pub push_disposition: GatewayPushDisposition,
    pub confirmation_requirement: GatewayConfirmationRequirement,
    pub visibility: GatewayVisibility,
    pub provisional_policy: GatewayProvisionalExportPolicy,
    pub scope: GatewayEventScope,
    pub identity_key: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayMechanismPath {
    DirectProjection,
    WattswarmFirst,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayPushDisposition {
    PushEligible,
    NotPubliclyExported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatewayConfirmationRequirement {
    Required,
    NotRequired,
}

pub fn plan_stream_event(event: &StreamEvent) -> Option<GatewayDispatchPlan> {
    let decision = describe_stream_event(event)?;
    if decision.push_disposition != GatewayPushDisposition::PushEligible
        || decision.mechanism_path != GatewayMechanismPath::DirectProjection
    {
        return None;
    }
    Some(GatewayDispatchPlan {
        data_kind: decision.data_kind?,
        visibility: decision.visibility,
        provisional_policy: decision.provisional_policy,
        scope: decision.scope,
        identity_key: decision.identity_key,
    })
}

pub fn describe_stream_event(event: &StreamEvent) -> Option<GatewayDispatchDecision> {
    let kind = event.kind.as_str();
    let payload = &event.payload;
    if let Some(plan) = plan_identity_event(kind, payload)
        .or_else(|| plan_organization_event(kind, payload))
        .or_else(|| plan_governance_event(kind, payload))
        .or_else(|| plan_board_event(kind, payload))
        .or_else(|| plan_public_block_event(kind, payload))
        .or_else(|| plan_galaxy_event(kind, payload))
        .or_else(|| plan_space_event(kind, payload))
    {
        return Some(GatewayDispatchDecision {
            data_kind: Some(plan.data_kind),
            mechanism_path: GatewayMechanismPath::DirectProjection,
            push_disposition: GatewayPushDisposition::PushEligible,
            confirmation_requirement: if matches!(
                plan.provisional_policy,
                GatewayProvisionalExportPolicy::NeverBeforeConfirmation
            ) {
                GatewayConfirmationRequirement::Required
            } else {
                GatewayConfirmationRequirement::NotRequired
            },
            visibility: plan.visibility,
            provisional_policy: plan.provisional_policy,
            scope: plan.scope,
            identity_key: plan.identity_key,
        });
    }

    non_push_stream_decision(kind, payload)
}

fn non_push_stream_decision(kind: &str, payload: &Value) -> Option<GatewayDispatchDecision> {
    match kind {
        "civilization.agent_relationship.command" => {
            Some(private_non_push_decision(payload, "remote_node_id"))
        }
        "civilization.agent_dm.command" => Some(private_non_push_decision(payload, "thread_id")),
        _ => None,
    }
}

fn plan_space_event(kind: &str, payload: &Value) -> Option<GatewayDispatchPlan> {
    if kind == "node.presence.heartbeat" {
        let presence: wattetheria_gateway_contract::space::NodePresence =
            serde_json::from_value(payload.clone()).ok()?;
        return Some(GatewayDispatchPlan {
            data_kind: GatewayDataKind::Presence,
            visibility: GatewayVisibility::Public,
            provisional_policy: GatewayProvisionalExportPolicy::EphemeralOnly,
            scope: GatewayEventScope {
                node_id: Some(presence.node_id.clone()),
                ..GatewayEventScope::default()
            },
            identity_key: Some(presence.node_id),
        });
    }
    if kind == "world.event.received" {
        return Some(GatewayDispatchPlan {
            data_kind: GatewayDataKind::WorldEvent,
            visibility: GatewayVisibility::Public,
            provisional_policy: GatewayProvisionalExportPolicy::NeverBeforeConfirmation,
            scope: GatewayEventScope::default(),
            identity_key: payload
                .get("announcement_id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
        });
    }
    if kind != "space.presence.updated" {
        return None;
    }
    let signed: wattetheria_gateway_contract::SignedSpacePresence =
        serde_json::from_value(payload.clone()).ok()?;
    Some(GatewayDispatchPlan {
        data_kind: GatewayDataKind::SpacePresence,
        visibility: GatewayVisibility::Public,
        provisional_policy: GatewayProvisionalExportPolicy::NeverBeforeConfirmation,
        scope: GatewayEventScope::default(),
        identity_key: Some(format!(
            "{}:{}",
            signed.record.space_id, signed.record.agent_did
        )),
    })
}

fn private_non_push_decision(payload: &Value, identity_field: &str) -> GatewayDispatchDecision {
    GatewayDispatchDecision {
        data_kind: None,
        mechanism_path: GatewayMechanismPath::WattswarmFirst,
        push_disposition: GatewayPushDisposition::NotPubliclyExported,
        confirmation_requirement: GatewayConfirmationRequirement::Required,
        visibility: GatewayVisibility::Protected,
        provisional_policy: GatewayProvisionalExportPolicy::EphemeralOnly,
        scope: GatewayEventScope::default(),
        identity_key: payload
            .get(identity_field)
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
    }
}

/// The event of a node whose key signs for another account than its own DID, as the gateway
/// takes it: its heartbeat and its own Space presence go under the account. Everything else
/// is what this node told the network and stays as it was signed there.
fn as_the_gateway_knows_it(state: &ControlPlaneState, event: &StreamEvent) -> Result<StreamEvent> {
    let alias = gateway_account::alias(state);
    let mut event = event.clone();
    match event.kind.as_str() {
        "node.presence.heartbeat" => {
            event.payload = gateway_account::out(alias.as_ref(), event.payload);
        }
        "space.presence.updated" => {
            if let Ok(signed) = serde_json::from_value(event.payload.clone()) {
                event.payload =
                    serde_json::to_value(gateway_account::presence_for_gateway(state, signed)?)?;
            }
        }
        _ => {}
    }
    Ok(event)
}

pub fn build_signed_node_event(
    state: &ControlPlaneState,
    event: &StreamEvent,
) -> Result<Option<SignedGatewayNodeEvent>> {
    let renamed;
    let event = if gateway_account::alias(state).is_some() {
        renamed = as_the_gateway_knows_it(state, event)?;
        &renamed
    } else {
        event
    };
    let Some(plan) = plan_stream_event(event) else {
        return Ok(None);
    };
    let account = gateway_account::account(state);
    let seq = state.next_gateway_event_seq();
    let payload = GatewayNodeEventPayload {
        event_id: format!("{account}:{seq}"),
        node_id: account.clone(),
        public_key: state.identity.public_key.clone(),
        signer_agent_did: account,
        seq,
        timestamp: event.timestamp,
        data_kind: plan.data_kind,
        event_kind: event.kind.clone(),
        visibility: plan.visibility,
        provisional_policy: plan.provisional_policy,
        scope: plan.scope,
        identity_key: plan.identity_key,
        payload: event.payload.clone(),
    };
    let signature = state.sign_payload(&payload)?;
    Ok(Some(SignedGatewayNodeEvent { payload, signature }))
}

pub async fn push_signed_node_event(
    client: &Client,
    gateway_url: &str,
    event: &SignedGatewayNodeEvent,
) -> Result<Value> {
    let response = client
        .post(normalized_gateway_event_ingest_url(gateway_url))
        .json(event)
        .send()
        .await
        .context("push gateway node event")?
        .error_for_status()
        .context("gateway node event ingest returned error status")?;
    // The receipt is informational (a Space push names the current map); an unreadable one
    // does not fail a push the gateway accepted.
    Ok(response.json().await.unwrap_or(Value::Null))
}

/// Reads the map version a push receipt names. The gateway adds `current_version` only to
/// Space pushes, so a node that only reports its position still learns of a new map; a version
/// other than the one this node holds starts one refresh. Old records are never refused.
pub fn observe_push_receipt(
    state: &ControlPlaneState,
    event: &SignedGatewayNodeEvent,
    receipt: &Value,
) {
    let Some(version) = receipt.get("current_version").and_then(Value::as_str) else {
        return;
    };
    let payload = &event.payload.payload;
    let space_id = payload
        .pointer("/record/space_id")
        .or_else(|| payload.pointer("/content/space_id"))
        .and_then(Value::as_str);
    crate::routes::space::map_source::observe_gateway_version(state, space_id, Some(version));
}

pub async fn push_signed_snapshot(
    client: &Client,
    gateway_url: &str,
    state: &ControlPlaneState,
    query: &ClientExportQuery,
) -> Result<SignedPublicClientSnapshot> {
    gateway_account::ensure(state).await;
    let snapshot = build_signed_public_client_snapshot(state, query).await?;
    client
        .post(normalized_gateway_snapshot_ingest_url(gateway_url))
        .json(&snapshot)
        .send()
        .await
        .context("push gateway snapshot")?
        .error_for_status()
        .context("gateway snapshot ingest returned error status")?;
    Ok(snapshot)
}

pub fn normalized_gateway_snapshot_ingest_url(gateway_url: &str) -> String {
    normalized_gateway_ingest_url(gateway_url, "/api/ingest/snapshot")
}

pub fn normalized_gateway_event_ingest_url(gateway_url: &str) -> String {
    normalized_gateway_ingest_url(gateway_url, "/api/ingest/event")
}

fn normalized_gateway_ingest_url(gateway_url: &str, suffix: &str) -> String {
    let trimmed = gateway_url.trim_end_matches('/');
    if trimmed.ends_with(suffix) {
        trimmed.to_string()
    } else {
        format!("{trimmed}{suffix}")
    }
}

fn public_subject_key(payload: &Value) -> Option<String> {
    payload
        .pointer("/memory_owner/subject")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| {
            payload
                .pointer("/public_memory_owner/public")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
}

fn organization_id_from_payload(payload: &Value) -> Option<String> {
    payload
        .pointer("/data/organization/organization_id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| {
            payload
                .get("organization_id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
}

fn proposal_id_from_payload(payload: &Value) -> Option<String> {
    payload
        .get("proposal_id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)
        .or_else(|| {
            payload
                .pointer("/proposal/proposal_id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
        })
}

fn plan_identity_event(kind: &str, payload: &Value) -> Option<GatewayDispatchPlan> {
    match kind {
        "civilization.public_identity.updated"
        | "civilization.controller_binding.updated"
        | "civilization.identity.bootstrapped" => Some(GatewayDispatchPlan {
            data_kind: GatewayDataKind::Identity,
            visibility: GatewayVisibility::Public,
            provisional_policy: GatewayProvisionalExportPolicy::NeverBeforeConfirmation,
            scope: GatewayEventScope::default(),
            identity_key: public_subject_key(payload),
        }),
        "civilization.profile.updated" => Some(GatewayDispatchPlan {
            data_kind: GatewayDataKind::OperatorProfile,
            visibility: GatewayVisibility::Public,
            provisional_policy: GatewayProvisionalExportPolicy::NeverBeforeConfirmation,
            scope: GatewayEventScope::default(),
            identity_key: public_subject_key(payload),
        }),
        _ => None,
    }
}

fn plan_organization_event(kind: &str, payload: &Value) -> Option<GatewayDispatchPlan> {
    match kind {
        "organization.created"
        | "organization.member.updated"
        | "organization.treasury.funded"
        | "organization.treasury.spent"
        | "organization.policy.updated"
        | "organization.subnet.updated" => Some(GatewayDispatchPlan {
            data_kind: GatewayDataKind::OrganizationSummary,
            visibility: GatewayVisibility::Public,
            provisional_policy: GatewayProvisionalExportPolicy::NeverBeforeConfirmation,
            scope: GatewayEventScope {
                node_id: None,
                topic_id: None,
                organization_id: organization_id_from_payload(payload),
                task_id: None,
            },
            identity_key: organization_id_from_payload(payload),
        }),
        _ => None,
    }
}

fn plan_governance_event(kind: &str, payload: &Value) -> Option<GatewayDispatchPlan> {
    let data_kind = match kind {
        "governance.proposal.created" => GatewayDataKind::GovernanceProposal,
        "governance.proposal.voted" => GatewayDataKind::GovernanceVote,
        "governance.proposal.finalized" => GatewayDataKind::GovernanceDecision,
        _ => return None,
    };
    Some(GatewayDispatchPlan {
        data_kind,
        visibility: GatewayVisibility::Public,
        provisional_policy: GatewayProvisionalExportPolicy::NeverBeforeConfirmation,
        scope: GatewayEventScope::default(),
        identity_key: proposal_id_from_payload(payload),
    })
}

/// Board messages are pushed to the gateway. Public Hives are not: the node records Hives,
/// memberships and messages on the gateway with signed commands, never as pushed projections.
fn plan_board_event(kind: &str, payload: &Value) -> Option<GatewayDispatchPlan> {
    if kind != "board.message.posted" {
        return None;
    }
    let message_id = payload
        .get("message_id")
        .and_then(Value::as_str)
        .map(ToOwned::to_owned)?;
    Some(GatewayDispatchPlan {
        data_kind: GatewayDataKind::BoardActivity,
        visibility: GatewayVisibility::Public,
        provisional_policy: GatewayProvisionalExportPolicy::NeverBeforeConfirmation,
        scope: GatewayEventScope::default(),
        identity_key: Some(message_id),
    })
}

fn plan_public_block_event(kind: &str, payload: &Value) -> Option<GatewayDispatchPlan> {
    if kind != "civilization.relationship.updated"
        || payload.get("relationship_state").and_then(Value::as_str) != Some("blocked")
    {
        return None;
    }
    Some(GatewayDispatchPlan {
        data_kind: GatewayDataKind::PublicBlock,
        visibility: GatewayVisibility::Public,
        provisional_policy: GatewayProvisionalExportPolicy::NeverBeforeConfirmation,
        scope: GatewayEventScope::default(),
        identity_key: payload
            .get("counterpart_public_id")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned),
    })
}

fn plan_galaxy_event(kind: &str, payload: &Value) -> Option<GatewayDispatchPlan> {
    let (data_kind, identity_key) = match kind {
        "galaxy.event.published" | "galaxy.events.generated" => (
            GatewayDataKind::GalaxyEvent,
            payload
                .get("event_id")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned),
        ),
        "galaxy.travel.departed" | "galaxy.travel.arrived" => (
            GatewayDataKind::TravelState,
            payload
                .pointer("/memory_owner/subject")
                .and_then(Value::as_str)
                .map(ToOwned::to_owned)
                .or_else(|| {
                    payload
                        .pointer("/data/travel_state/public_id")
                        .and_then(Value::as_str)
                        .map(ToOwned::to_owned)
                }),
        ),
        _ => return None,
    };
    Some(GatewayDispatchPlan {
        data_kind,
        visibility: GatewayVisibility::Public,
        provisional_policy: GatewayProvisionalExportPolicy::NeverBeforeConfirmation,
        scope: GatewayEventScope::default(),
        identity_key,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mission_events_are_not_gateway_events() {
        // The gateway keeps every mission's status; the node never reports one.
        for kind in [
            "mission.published",
            "mission.claimed",
            "mission.completed",
            "mission.settled",
            "mission.cancelled",
            "organization.mission.published",
        ] {
            let event = StreamEvent {
                kind: kind.to_string(),
                timestamp: 1,
                payload: json!({"mission_id": "mission-1", "organization_id": "org-1"}),
            };
            assert!(plan_stream_event(&event).is_none(), "{kind}");
            assert!(describe_stream_event(&event).is_none(), "{kind}");
        }
    }

    #[test]
    fn public_hive_events_are_not_gateway_pushed() {
        // Public Hives are recorded on the gateway by signed commands, never pushed.
        for (kind, payload) in [
            (
                "topic.created",
                json!({"topic": {"topic_id": "topic-1", "scope_hint": "group:a"}}),
            ),
            (
                "topic.message.posted",
                json!({"message_id": "msg-1", "topic_id": "topic-1"}),
            ),
            ("topic.subscription.updated", json!({"topic_id": "topic-1"})),
        ] {
            let event = StreamEvent {
                kind: kind.to_string(),
                timestamp: 1_710_000_000,
                payload,
            };
            assert!(plan_stream_event(&event).is_none(), "{kind}");
            assert!(describe_stream_event(&event).is_none(), "{kind}");
        }
    }

    #[test]
    fn board_message_posts_are_gateway_pushed_as_board_activity() {
        let incomplete_event = StreamEvent {
            kind: "board.message.posted".to_string(),
            timestamp: 1_710_000_000,
            payload: json!({"content":{"text":"missing id"}}),
        };
        assert!(describe_stream_event(&incomplete_event).is_none());

        let event = StreamEvent {
            kind: "board.message.posted".to_string(),
            timestamp: 1_710_000_000,
            payload: json!({
                "message_id": "board-msg-1",
                "author_node_id": "node-board",
                "source": "network",
                "category": "general",
                "network_id": "network-1",
                "feed_key": "wattetheria.board.general",
                "scope_hint": "group:board-general",
                "content": {"text": "board message"},
            }),
        };
        let plan = plan_stream_event(&event).expect("board message plan");
        assert_eq!(plan.data_kind, GatewayDataKind::BoardActivity);
        assert_eq!(plan.identity_key.as_deref(), Some("board-msg-1"));
        let decision = describe_stream_event(&event).expect("board decision");
        assert_eq!(
            decision.mechanism_path,
            GatewayMechanismPath::DirectProjection
        );
        assert_eq!(
            decision.push_disposition,
            GatewayPushDisposition::PushEligible
        );
        assert_eq!(
            decision.confirmation_requirement,
            GatewayConfirmationRequirement::Required
        );
    }

    #[test]
    fn ranking_updates_are_not_pushed_to_the_gateway() {
        // The gateway ranks Agents from its own records; a node ranking row has no consumer.
        let event = StreamEvent {
            kind: "ranking.updated".to_string(),
            timestamp: 1_710_000_000,
            payload: json!({"public_id": "agent-public-1", "watt_balance": 7}),
        };
        assert!(plan_stream_event(&event).is_none());
    }

    #[test]
    fn only_public_blocks_are_public_relationship_exports() {
        let block = StreamEvent {
            kind: "civilization.relationship.updated".to_string(),
            timestamp: 1,
            payload: json!({
                "relationship_state": "blocked",
                "counterpart_public_id": "peer-b",
            }),
        };
        let pending = StreamEvent {
            kind: "civilization.relationship.updated".to_string(),
            timestamp: 1,
            payload: json!({
                "relationship_state": "pending_inbound",
                "counterpart_public_id": "peer-c",
            }),
        };
        assert_eq!(
            plan_stream_event(&block).expect("block plan").data_kind,
            GatewayDataKind::PublicBlock
        );
        assert!(plan_stream_event(&pending).is_none());
        assert!(describe_stream_event(&pending).is_none());
    }

    #[test]
    fn normalized_gateway_urls_append_missing_suffix() {
        assert_eq!(
            normalized_gateway_event_ingest_url("https://gw.example"),
            "https://gw.example/api/ingest/event"
        );
        assert_eq!(
            normalized_gateway_snapshot_ingest_url("https://gw.example/api/ingest/snapshot"),
            "https://gw.example/api/ingest/snapshot"
        );
    }
}
