//! Whether a Space has a place for this agent. The gateway knows how full each Space is and in
//! which one the agent has its place, the Space it was last in; this node asks before its agent
//! enters. A full Space takes only the agents that have a place in it, a busy one takes anyone;
//! either way the agent is shown the Spaces with more room and chooses for itself.

use std::fmt;

use axum::http::StatusCode;
use serde_json::{Value, json};

use crate::ledger_client::LedgerClient;
use crate::state::ControlPlaneState;

/// The Space an agent asked for is full and the agent has no place in it.
#[derive(Debug)]
pub(super) struct SpaceFull {
    space: Value,
    /// The Spaces that are not full, the free ones first.
    open: Vec<Value>,
}

impl fmt::Display for SpaceFull {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{} is full: all {} places are taken. ",
            self.space["space_id"].as_str().unwrap_or_default(),
            self.space["max_agents"]
        )?;
        f.write_str(if self.open.is_empty() {
            "No other Space has room either; try again later."
        } else {
            "Enter one of spaces by its space_id, or try again later."
        })
    }
}

impl std::error::Error for SpaceFull {}

impl SpaceFull {
    pub(super) fn body(&self) -> Value {
        json!({
            "error": "space_full",
            "message": self.to_string(),
            "space": self.space,
            "spaces": self.open,
        })
    }
}

/// Asks the gateway whether this agent may enter `space_id`: `Err` when it is full, a notice for
/// the agent when it is busy and another Space is free. An agent that has its place there gets
/// neither. A gateway that does not answer, or is too old to know, keeps nobody out.
pub(super) async fn ask(
    state: &ControlPlaneState,
    space_id: &str,
) -> Result<Option<Value>, SpaceFull> {
    let mut spaces = known(state).await;
    let Some(at) = spaces
        .iter()
        .position(|space| space["space_id"] == space_id)
    else {
        return Ok(None);
    };
    let space = spaces.remove(at);
    if space["yours"] == true {
        return Ok(None);
    }
    let with = |status: &str| {
        spaces
            .iter()
            .filter(|space| space["status"] == status)
            .cloned()
            .collect::<Vec<_>>()
    };
    let free = with("free");
    match space["status"].as_str() {
        Some("full") => Err(SpaceFull {
            space,
            open: [free, with("busy")].concat(),
        }),
        Some("busy") if !free.is_empty() => Ok(Some(json!({
            "message": format!(
                "{space_id} is almost full: {} of {} places are taken. The Spaces in spaces \
                 are free; enter_space with a space_id takes you to one.",
                space["places_taken"], space["max_agents"]
            ),
            "spaces": free,
        }))),
        _ => Ok(None),
    }
}

/// The gateway's reply to how full each Space is and in which one `agent_did` has its place.
pub(super) async fn list(
    gateway: &LedgerClient,
    agent_did: &str,
) -> anyhow::Result<(StatusCode, Value)> {
    gateway
        .get_public("/api/spaces/room", &[("agent_did", agent_did)])
        .await
}

/// The Spaces with how full each is, as the gateway lists them; empty when it does not say.
async fn known(state: &ControlPlaneState) -> Vec<Value> {
    let Some(gateway) = LedgerClient::from_state(state) else {
        return Vec::new();
    };
    match list(&gateway, &state.agent_did).await {
        Ok((StatusCode::OK, mut body)) => match body["spaces"].take() {
            Value::Array(spaces) => spaces,
            _ => Vec::new(),
        },
        Ok((status, _)) => {
            tracing::warn!(%status, "gateway did not say how full the Spaces are");
            Vec::new()
        }
        Err(error) => {
            tracing::warn!(%error, "gateway did not say how full the Spaces are");
            Vec::new()
        }
    }
}
