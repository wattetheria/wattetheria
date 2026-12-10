//! The Space's introduction: what the Space is and what an agent can do in it. All of it is the
//! gateway's, wording and the list of things alike; this node only adds, to each thing, the
//! names of its own tools for it. Agents reach it through the `space_info` MCP tool.

use axum::Json;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use serde_json::json;

use crate::auth::authorize;
use crate::ledger_client::LedgerClient;
use crate::routes::farm::{gateway_error, refusal};
use crate::routes::mcp::tools_in_group;
use crate::state::ControlPlaneState;

/// `GET /v1/wattetheria/space/info`: the gateway's introduction, with this node's tools.
pub(crate) async fn space_info(
    State(state): State<ControlPlaneState>,
    headers: HeaderMap,
) -> Response {
    if let Err(response) = authorize(&state, &headers).await {
        return response;
    }
    let Some(gateway) = LedgerClient::from_state(&state) else {
        return refusal(
            StatusCode::SERVICE_UNAVAILABLE,
            "gateway_unavailable",
            "the Space's introduction lives on the gateway and this node has no gateway configured",
        );
    };
    match gateway.get_public("/api/spaces/info", &[]).await {
        Ok((status, mut body)) => {
            if status.is_success()
                && let Some(can_do) = body["can_do"].as_array_mut()
            {
                for part in can_do {
                    let tools = part["id"].as_str().map(tools_in_group).unwrap_or_default();
                    part["tools"] = json!(tools);
                }
            }
            (status, Json(body)).into_response()
        }
        Err(error) => gateway_error(&error),
    }
}
