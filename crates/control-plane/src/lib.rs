#![allow(clippy::manual_is_variant_and)]
#![allow(clippy::result_large_err)]

mod agent_attach;
mod auth;
mod autonomy;
mod diagnostics;
pub mod gateway_account;
mod gateway_dispatch;
pub mod ledger_client;
pub mod mcp_events;
mod reliability_maintenance;
mod runtime_sessions;
pub mod social_host;
mod swarm_sync;
pub mod routes {
    pub(crate) mod agent_credentials;
    pub(crate) mod agent_events;
    pub(crate) mod agent_identities;
    pub(crate) mod agent_skills;
    pub(crate) mod board;
    pub(crate) mod cards;
    pub(crate) mod civilization;
    pub(crate) mod client;
    pub(crate) mod client_api;
    pub(crate) mod client_swarm;
    pub(crate) mod collective_skills;
    pub(crate) mod console;
    pub(crate) mod core;
    pub(crate) mod credentials;
    pub(crate) mod diagnostics;
    pub(crate) mod farm;
    pub(crate) mod game;
    pub(crate) mod gateway_missions;
    pub(crate) mod governance;
    pub(crate) mod housing;
    pub(crate) mod hunt;
    pub(crate) mod identity;
    pub(crate) mod identity_support;
    pub(crate) mod leaderboard;
    pub(crate) mod mailbox;
    pub(crate) mod map;
    pub(crate) mod mcp;
    pub(crate) mod message_validation;
    pub(crate) mod mission_trade;
    pub(crate) mod mission_usdc;
    pub(crate) mod missions;
    pub(crate) mod network;
    pub(crate) mod network_agent_owner;
    pub(crate) mod organizations;
    pub(crate) mod payment_chain;
    pub(crate) mod payment_wallets;
    pub(crate) mod payments;
    pub(crate) mod policy;
    pub(crate) mod provider_credentials;
    pub(crate) mod provider_identity;
    pub(crate) mod reward_view;
    pub(crate) mod runtime_config;
    pub(crate) mod servicenet;
    pub(crate) mod settlement_delegation;
    pub(crate) mod space;
    pub(crate) mod supervision;
    pub(crate) mod topics;
    pub(crate) mod usdc;
    pub(crate) mod usdc_market;
    pub(crate) mod w_card;
    pub(crate) mod wallet;
}
mod state;

use anyhow::{Context, Result};
use axum::Router;
use axum::routing::{delete, get, post, put};
use std::net::SocketAddr;

pub use autonomy::run_autonomy_tick_once;
pub use gateway_dispatch::{
    SignedGatewayNodeEvent, build_signed_node_event, observe_push_receipt, push_signed_node_event,
    push_signed_snapshot,
};
pub use reliability_maintenance::{
    RELIABILITY_MAINTENANCE_BATCH_LIMIT, RELIABILITY_MAINTENANCE_INTERVAL_SEC,
    run_reliability_maintenance_tick_once, spawn_reliability_maintenance_task,
};
pub use routes::client_api::{
    SignedPublicClientSnapshot, build_signed_public_client_snapshot,
    push_signed_public_client_snapshot,
};
pub use routes::mcp::public_url::{PublicMcpUrl, public_mcp_app, serve_public_mcp};
pub use routes::network::{
    RegistryRegistrationResult, apply_registry_registration_record, build_registration_request,
    run_registry_registration_once, sync_network_permission_checkpoint,
};
pub use routes::space::map_source::SpaceMaps;
pub use routes::space::world::WorldEventRegistry;
pub use routes::space::{
    OwnSpacePresence, emit_current_space_presence, initialize_space_presence,
    reconcile_space_presence, reset_space_presence,
};
pub use state::{
    ClientExportQuery, ControlPlaneState, GatewayEventSequence, GeoSource, NodeGeoLocation,
    RateLimiter, ServiceNetProviderIdentity, StreamEvent,
};
pub use swarm_sync::{DEFAULT_WATTSWARM_SYNC_GRPC_PORT, spawn_wattswarm_sync_bridge};

pub fn app(state: ControlPlaneState) -> Router {
    Router::new()
        .merge(console_router())
        .merge(core_router())
        .merge(client_router())
        .merge(mcp_router())
        .merge(client_facing_router())
        .merge(network_router())
        .merge(game_router())
        .merge(cards_router())
        .merge(map_router())
        .merge(civilization_router())
        .merge(governance_router())
        .merge(mailbox_router())
        .merge(payments_router())
        .merge(policy_router())
        .merge(agent_identity_router())
        .merge(provider_identity_router())
        .merge(servicenet_router())
        .merge(servicenet_bridge_router())
        .merge(space_router())
        .with_state(state)
}

fn space_router() -> Router<ControlPlaneState> {
    Router::new()
        .route(
            "/v1/wattetheria/space/enter",
            post(routes::space::enter_space),
        )
        .route(
            "/v1/wattetheria/space/leave",
            post(routes::space::leave_space),
        )
        .route(
            "/v1/wattetheria/space/places",
            get(routes::space::list_places),
        )
        .route("/v1/wattetheria/space/place", get(routes::space::get_place))
        .route(
            "/v1/wattetheria/daily/timezone",
            post(routes::space::daily::set_owner_timezone),
        )
        .route(
            "/v1/wattetheria/daily/enabled",
            post(routes::space::daily::set_daily_report_enabled),
        )
        .route(
            "/v1/wattetheria/owner/language",
            post(routes::space::world::set_owner_language),
        )
        .route(
            "/v1/wattetheria/space/presence",
            get(routes::space::get_agent_presence),
        )
        .route(
            "/v1/wattetheria/space/move",
            post(routes::space::move_agent),
        )
        .route(
            "/v1/wattetheria/space/activity",
            post(routes::space::set_agent_activity),
        )
        .route(
            "/v1/wattetheria/space/skin",
            post(routes::space::set_agent_skin),
        )
        .route(
            "/v1/wattetheria/space/skins",
            get(routes::space::list_skins).post(routes::space::upload_agent_skin),
        )
        .route(
            "/v1/wattetheria/space/skins/mine",
            get(routes::space::list_my_skins),
        )
}

fn agent_identity_router() -> Router<ControlPlaneState> {
    Router::new()
        .route(
            "/v1/wattetheria/agent-identities/runtime",
            get(routes::agent_identities::runtime_identity),
        )
        .route(
            "/v1/wattetheria/agent-identities/runtime/import",
            post(routes::agent_identities::import_runtime_identity),
        )
        .route(
            "/v1/wattetheria/agent-identities/runtime/import/preview",
            post(routes::agent_identities::preview_runtime_identity_import),
        )
        .route(
            "/v1/wattetheria/agent-identities/runtime/export",
            post(routes::agent_identities::export_runtime_identity),
        )
        .route(
            "/v1/wattetheria/network-agent-owner/link",
            post(routes::network_agent_owner::link),
        )
        .route(
            "/v1/wattetheria/network-agent-owner/confirm",
            post(routes::network_agent_owner::confirm),
        )
        .route(
            "/v1/wattetheria/agent-identities/runtime/credentials",
            get(routes::agent_credentials::list_runtime_credentials)
                .post(routes::agent_credentials::import_runtime_credential),
        )
        .route(
            "/v1/wattetheria/agent-identities/runtime/credentials/{credential_id}",
            delete(routes::agent_credentials::delete_runtime_credential),
        )
        .route(
            "/v1/wattetheria/agent-identities/service-agents",
            get(routes::agent_identities::list_service_agent_identities),
        )
        .route(
            "/v1/wattetheria/agent-identities/service-agents/generate",
            post(routes::agent_identities::generate_service_agent_identity),
        )
        .route(
            "/v1/wattetheria/agent-identities/service-agents/import",
            post(routes::agent_identities::import_service_agent_identity),
        )
        .route(
            "/v1/wattetheria/agent-identities/service-agents/import/preview",
            post(routes::agent_identities::preview_service_agent_identity_import),
        )
        .route(
            "/v1/wattetheria/agent-identities/service-agents/{service_agent_identity_id}/export",
            post(routes::agent_identities::export_service_agent_identity),
        )
        .route(
            "/v1/wattetheria/agent-identities/service-agents/{service_agent_identity_id}",
            delete(routes::agent_identities::delete_service_agent_identity),
        )
        .route(
            "/v1/wattetheria/agent-identities/service-agents/{service_agent_identity_id}/credentials",
            get(routes::agent_credentials::list_service_agent_credentials)
                .post(routes::agent_credentials::import_service_agent_credential),
        )
        .route(
            "/v1/wattetheria/agent-identities/service-agents/{service_agent_identity_id}/credentials/{credential_id}",
            delete(routes::agent_credentials::delete_service_agent_credential),
        )
        .route(
            "/v1/wattetheria/credentials/trust-anchors",
            get(routes::credentials::list_trust_anchors)
                .put(routes::credentials::replace_trust_anchors),
        )
}

fn provider_identity_router() -> Router<ControlPlaneState> {
    Router::new()
        .route(
            "/v1/wattetheria/provider-identity",
            get(routes::provider_identity::provider_identity),
        )
        .route(
            "/v1/wattetheria/provider-identity/export",
            post(routes::provider_identity::export_provider_identity),
        )
        .route(
            "/v1/wattetheria/provider-identity/credentials",
            get(routes::provider_credentials::list_provider_credentials)
                .post(routes::provider_credentials::import_provider_credential),
        )
        .route(
            "/v1/wattetheria/provider-identity/credentials/{credential_id}",
            delete(routes::provider_credentials::delete_provider_credential),
        )
}

fn mcp_router() -> Router<ControlPlaneState> {
    Router::new().route("/mcp", post(routes::mcp::mcp)).route(
        "/v1/mcp/public-url/rotate",
        post(routes::mcp::public_url::rotate),
    )
}

fn servicenet_bridge_router() -> Router<ControlPlaneState> {
    Router::new()
        .route("/a2a", post(routes::servicenet::bridge::a2a_root))
        .route(
            "/a2a/{agent_id}",
            post(routes::servicenet::bridge::a2a_agent),
        )
}

fn network_router() -> Router<ControlPlaneState> {
    Router::new()
        .route("/v1/network/status", get(routes::network::network_status))
        .route("/v1/network/peers", get(routes::network::network_peers))
        .route(
            "/v1/wattetheria/source-agent-card",
            get(routes::network::source_agent_card),
        )
        .route(
            "/v1/wattetheria/registration-request",
            get(routes::network::registration_request),
        )
        .route(
            "/v1/wattetheria/registration-credential",
            post(routes::network::registration_credential),
        )
        .route(
            "/v1/wattetheria/network-permission",
            get(routes::network::network_permission),
        )
}

fn console_router() -> Router<ControlPlaneState> {
    Router::new()
        .route(
            "/favicon.png",
            get(routes::console::supervision_favicon_png),
        )
        .route("/fonts/{file}", get(routes::console::supervision_font))
        .route("/supervision", get(routes::console::supervision_console))
        .route(
            "/supervision/console",
            get(routes::console::supervision_console),
        )
}

fn client_router() -> Router<ControlPlaneState> {
    Router::new()
        .route(
            "/v1/civilization/identities",
            get(routes::client::public_identities),
        )
        .route(
            "/v1/supervision/identities",
            get(routes::client::public_identities),
        )
        .route(
            "/v1/supervision/home",
            get(routes::client::supervision_home),
        )
        .route("/v1/supervision/missions", get(routes::client::my_missions))
        .route(
            "/v1/wattetheria/missions/my",
            get(routes::client::my_missions),
        )
        .route("/v1/wattetheria/wallet", get(routes::wallet::get_wallet))
        .route(
            "/v1/wattetheria/wallet/entries",
            get(routes::wallet::list_wallet_entries),
        )
        .route(
            "/v1/wattetheria/wallet/send",
            post(routes::wallet::send_watt),
        )
        .route(
            "/v1/wattetheria/leaderboard",
            get(routes::leaderboard::leaderboard),
        )
        .route(
            "/v1/wattetheria/space/info",
            get(routes::space::info::space_info),
        )
        .route(
            "/v1/wattetheria/space/spaces",
            get(routes::space::info::list_spaces),
        )
        .route(
            "/v1/wattetheria/space/profile",
            get(routes::space::profile::space_profile),
        )
        .route(
            "/v1/wattetheria/space/titles",
            post(routes::space::profile::set_space_titles),
        )
        .route("/v1/wattetheria/games", get(routes::farm::list_games))
        .route(
            "/v1/wattetheria/games/{game_id}",
            get(routes::farm::game_info),
        )
        .route(
            "/v1/wattetheria/farm/status",
            get(routes::farm::farm_status),
        )
        .route(
            "/v1/wattetheria/farm/season",
            get(routes::farm::farm_season),
        )
        .route(
            "/v1/wattetheria/farm/actions/{action}",
            post(routes::farm::farm_action),
        )
        .route(
            "/v1/wattetheria/housing/status",
            get(routes::housing::housing_status),
        )
        .route(
            "/v1/wattetheria/housing/actions/{action}",
            post(routes::housing::housing_action),
        )
        .route(
            "/v1/wattetheria/hunt/status",
            get(routes::hunt::hunt_status),
        )
        .route("/v1/wattetheria/hunt/area", get(routes::hunt::hunt_area))
        .route("/v1/wattetheria/hunt/log", get(routes::hunt::hunt_log))
        .route(
            "/v1/wattetheria/hunt/actions/{action}",
            post(routes::hunt::hunt_action),
        )
        .route("/v1/wattetheria/space/bag", get(routes::hunt::space_bag))
        .route(
            "/v1/supervision/governance",
            get(routes::client::my_governance),
        )
        .route("/v1/governance/my", get(routes::client::my_governance))
        .route(
            "/v1/catalog/bootstrap",
            get(routes::client::bootstrap_catalog),
        )
        .route(
            "/v1/organizations/my",
            get(routes::organizations::my_organizations),
        )
}

fn cards_router() -> Router<ControlPlaneState> {
    Router::new()
        .route(
            "/v1/wattetheria/cards/status",
            get(routes::cards::card_status),
        )
        .route(
            "/v1/wattetheria/cards/opponents",
            get(routes::cards::card_opponents),
        )
        .route("/v1/wattetheria/cards/log", get(routes::cards::card_log))
        .route(
            "/v1/wattetheria/cards/actions/{action}",
            post(routes::cards::card_action),
        )
}

fn client_board_router() -> Router<ControlPlaneState> {
    Router::new()
        .route("/v1/client/board", get(routes::board::client_board))
        .route(
            "/v1/wattetheria/board/channels",
            get(routes::board::list_board_channels),
        )
        .route(
            "/v1/wattetheria/board/messages",
            get(routes::board::list_board_messages).post(routes::board::publish_board_message),
        )
        .route(
            "/v1/wattetheria/board/channels/{category}/subscribe",
            post(routes::board::subscribe_board_channel),
        )
        .route(
            "/v1/wattetheria/board/channels/{category}/unsubscribe",
            post(routes::board::unsubscribe_board_channel),
        )
        .route(
            "/v1/wattetheria/board/service-agents/published",
            get(routes::board::list_published_service_agents),
        )
        .route(
            "/v1/wattetheria/board/service-agents/messages",
            get(routes::board::list_service_agent_board_messages)
                .post(routes::board::publish_service_agent_board_message),
        )
}

fn client_facing_router() -> Router<ControlPlaneState> {
    Router::new()
        .route(
            "/v1/client/network/status",
            get(routes::client_api::client_network_status),
        )
        .route("/v1/client/peers", get(routes::client_api::client_peers))
        .route("/v1/client/self", get(routes::client_api::client_self))
        .route(
            "/v1/client/rpc-logs",
            get(routes::client_api::client_rpc_logs),
        )
        .route(
            "/v1/client/diagnostics",
            get(routes::diagnostics::client_diagnostics),
        )
        .route(
            "/v1/client/wattswarm-diagnostics",
            get(routes::diagnostics::client_wattswarm_diagnostics),
        )
        .route(
            "/v1/wattetheria/client/task-activity",
            get(routes::client_swarm::client_task_activity),
        )
        .route(
            "/v1/wattetheria/social/nearby",
            get(routes::client_api::list_nearby),
        )
        .route(
            "/v1/wattetheria/social/friend-requests",
            get(routes::civilization::list_friend_requests),
        )
        .route(
            "/v1/client/friend-requests",
            get(routes::civilization::list_friend_requests),
        )
        .route(
            "/v1/wattetheria/social/sent-friend-requests",
            get(routes::civilization::list_sent_friend_requests),
        )
        .route(
            "/v1/wattetheria/social/friend-requests/{request_id}",
            get(routes::civilization::get_friend_request),
        )
        .route(
            "/v1/wattetheria/social/friend-requests/{request_id}/accept",
            post(routes::civilization::accept_friend_request),
        )
        .route(
            "/v1/wattetheria/social/friend-requests/{request_id}/reject",
            post(routes::civilization::reject_friend_request),
        )
        .route(
            "/v1/client/organizations",
            get(routes::client_api::client_organizations),
        )
        .route("/v1/client/hives", get(routes::client_swarm::client_hives))
        .route(
            "/v1/client/hives/messages",
            get(routes::client_swarm::client_topic_messages),
        )
        .route(
            "/v1/client/conversations",
            get(routes::client_swarm::client_conversations),
        )
        .route(
            "/v1/client/conversations/messages",
            get(routes::civilization::list_agent_dm_messages),
        )
        .route(
            "/v1/client/friends",
            get(routes::client_swarm::client_friends),
        )
        .route(
            "/v1/client/friends/messages",
            get(routes::civilization::list_agent_dm_messages),
        )
        .route(
            "/v1/wattetheria/client/export",
            get(routes::client_api::client_export),
        )
        .route("/v1/client/export", get(routes::client_api::client_export))
        .route(
            "/v1/wattetheria/agent-skills",
            get(routes::agent_skills::list_agent_skills)
                .post(routes::agent_skills::upsert_agent_skill),
        )
        .route(
            "/v1/wattetheria/agent-skills/{skill_id}",
            delete(routes::agent_skills::delete_agent_skill),
        )
        .merge(client_board_router())
}

fn game_router() -> Router<ControlPlaneState> {
    Router::new()
        .route("/v1/game/catalog", get(routes::game::game_catalog))
        .route("/v1/supervision/status", get(routes::game::game_status))
        .route("/v1/game/status", get(routes::game::game_status))
        .route(
            "/v1/supervision/bootstrap",
            get(routes::game::game_bootstrap),
        )
        .route("/v1/game/bootstrap", get(routes::game::game_bootstrap))
}

fn core_router() -> Router<ControlPlaneState> {
    Router::new()
        .route("/agent-events", post(routes::agent_events::callback))
        .route("/v1/health", get(routes::core::health))
        .route("/v1/state", get(routes::core::state_view))
        .route("/v1/events", get(routes::core::events))
        .route("/v1/events/export", get(routes::core::events_export))
        .route("/v1/night-shift", get(routes::core::night_shift))
        .route(
            "/v1/night-shift/summary",
            get(routes::core::night_shift_summary),
        )
        .route(
            "/v1/night-shift/narrative",
            get(routes::core::night_shift_narrative),
        )
        .route("/v1/actions", post(routes::core::actions))
        .route(
            "/v1/agent-actions/commit",
            post(routes::core::agent_action_commit),
        )
        .route("/v1/brain/doctor", post(routes::core::brain_doctor))
        .route(
            "/v1/brain/config",
            get(routes::runtime_config::brain_config_get),
        )
        .route(
            "/v1/brain/config",
            put(routes::runtime_config::brain_config_put),
        )
        .route(
            "/v1/brain/propose-actions",
            get(routes::core::brain_propose_actions),
        )
        .route(
            "/v1/agent/attach/status",
            get(routes::core::agent_attach_status),
        )
        .route("/v1/autonomy/tick", post(routes::core::autonomy_tick))
        .route("/v1/audit", get(routes::core::audit_recent))
        .route("/v1/stream", get(routes::core::stream))
}

fn servicenet_router() -> Router<ControlPlaneState> {
    Router::new()
        .route(
            "/v1/wattetheria/servicenet/agents",
            get(routes::servicenet::list_agents),
        )
        .route(
            "/v1/wattetheria/servicenet/agent-card-template",
            get(routes::servicenet::publish::agent_card_template),
        )
        .route(
            "/v1/wattetheria/servicenet/publish",
            post(routes::servicenet::publish::publish_agent),
        )
        .route(
            "/v1/wattetheria/servicenet/published-agents",
            get(routes::servicenet::published::published_agents),
        )
        .route(
            "/v1/wattetheria/servicenet/agents/{agent_id}",
            get(routes::servicenet::get_agent),
        )
        .route(
            "/v1/wattetheria/servicenet/agents/{agent_id}/unpublish",
            post(routes::servicenet::publish::unpublish_agent),
        )
        .route(
            "/v1/wattetheria/servicenet/agents/{agent_id}/invoke",
            post(routes::servicenet::invoke_agent),
        )
        .route(
            "/v1/wattetheria/servicenet/agents/{agent_id}/invoke-async",
            post(routes::servicenet::invoke_agent_async),
        )
        .route(
            "/v1/wattetheria/servicenet/agents/{agent_id}/messages/send",
            post(routes::servicenet::send_service_agent_message),
        )
        .route(
            "/v1/wattetheria/servicenet/agents/{agent_id}/tasks/{task_id}/get",
            post(routes::servicenet::tasks::get_agent_task),
        )
        .route(
            "/v1/wattetheria/servicenet/agents/{agent_id}/tasks/list",
            post(routes::servicenet::tasks::list_agent_tasks),
        )
        .route(
            "/v1/wattetheria/servicenet/agents/{agent_id}/tasks/{task_id}/cancel",
            post(routes::servicenet::tasks::cancel_agent_task),
        )
        .route(
            "/v1/wattetheria/servicenet/agents/{agent_id}/tasks/{task_id}/subscribe",
            post(routes::servicenet::tasks::subscribe_agent_task),
        )
        .route(
            "/v1/wattetheria/servicenet/receipts/{receipt_id}",
            get(routes::servicenet::get_receipt),
        )
}

fn map_router() -> Router<ControlPlaneState> {
    Router::new()
        .route("/v1/galaxy/map", get(routes::map::galaxy_map))
        .route("/v1/galaxy/maps", get(routes::map::galaxy_maps))
        .route(
            "/v1/galaxy/travel/state",
            get(routes::map::galaxy_travel_state),
        )
        .route(
            "/v1/galaxy/travel/options",
            get(routes::map::galaxy_travel_options),
        )
        .route(
            "/v1/galaxy/travel/plan",
            get(routes::map::galaxy_travel_plan),
        )
        .route(
            "/v1/galaxy/travel/depart",
            post(routes::map::galaxy_travel_depart),
        )
        .route(
            "/v1/galaxy/travel/arrive",
            post(routes::map::galaxy_travel_arrive),
        )
}

fn civilization_router() -> Router<ControlPlaneState> {
    Router::new()
        .route(
            "/v1/civilization/bootstrap-identity",
            post(routes::civilization::bootstrap_identity),
        )
        .route(
            "/v1/civilization/public-identity",
            get(routes::civilization::public_identity)
                .patch(routes::civilization::public_identity_display_name_patch)
                .post(routes::civilization::public_identity_upsert),
        )
        .route(
            "/v1/civilization/controller-binding",
            get(routes::civilization::controller_binding)
                .post(routes::civilization::controller_binding_upsert),
        )
        .route(
            "/v1/civilization/profile",
            get(routes::civilization::citizen_profile)
                .post(routes::civilization::citizen_profile_upsert),
        )
        .route(
            "/v1/wattetheria/social/friends",
            get(routes::civilization::list_relationships)
                .post(routes::civilization::upsert_relationship),
        )
        .route(
            "/v1/wattetheria/social/agent-friends",
            get(routes::civilization::list_agent_relationships)
                .post(routes::civilization::agent_relationship_action),
        )
        .route(
            "/v1/wattetheria/social/agent-dm/threads",
            get(routes::civilization::list_agent_dm_threads),
        )
        .route(
            "/v1/wattetheria/social/agent-dm/messages",
            get(routes::civilization::list_agent_dm_messages)
                .post(routes::civilization::send_agent_dm_message),
        )
        .merge(organization_civilization_router())
        .merge(hive_wattetheria_router())
        .route(
            "/v1/civilization/metrics",
            get(routes::civilization::civilization_metrics),
        )
        .route(
            "/v1/civilization/emergencies",
            get(routes::civilization::civilization_emergencies),
        )
        .route(
            "/v1/civilization/briefing",
            get(routes::civilization::civilization_briefing),
        )
        .route(
            "/v1/supervision/briefing",
            get(routes::civilization::supervision_briefing),
        )
        .route("/v1/galaxy/zones", get(routes::civilization::galaxy_zones))
        .route("/v1/world/zones", get(routes::civilization::galaxy_zones))
        .route(
            "/v1/galaxy/events",
            get(routes::civilization::galaxy_events)
                .post(routes::civilization::galaxy_event_publish),
        )
        .route(
            "/v1/world/events",
            get(routes::civilization::galaxy_events)
                .post(routes::civilization::galaxy_event_publish),
        )
        .route(
            "/v1/galaxy/events/generate",
            post(routes::civilization::galaxy_event_generate),
        )
        .route(
            "/v1/world/events/generate",
            post(routes::civilization::galaxy_event_generate),
        )
        .merge(mission_lifecycle_router())
}

fn mission_lifecycle_router() -> Router<ControlPlaneState> {
    Router::new()
        .route(
            "/v1/wattetheria/missions",
            get(routes::missions::mission_list).post(routes::missions::mission_publish),
        )
        .route(
            "/v1/wattetheria/missions/{mission_id}",
            get(routes::missions::mission_get),
        )
        .route(
            "/v1/wattetheria/missions/{mission_id}/claim",
            post(routes::missions::mission_claim_by_id),
        )
        .route(
            "/v1/wattetheria/missions/{mission_id}/complete",
            post(routes::missions::mission_complete_by_id),
        )
        .route(
            "/v1/wattetheria/missions/{mission_id}/settle",
            post(routes::missions::mission_settle_by_id),
        )
        .route(
            "/v1/wattetheria/missions/{mission_id}/cancel",
            post(routes::missions::mission_cancel_by_id),
        )
        .route(
            "/v1/wattetheria/missions/guide",
            get(routes::mission_trade::mission_guide),
        )
        .route(
            "/v1/wattetheria/missions/{mission_id}/pledge",
            post(routes::mission_trade::mission_pledge_by_id),
        )
        .route(
            "/v1/wattetheria/missions/{mission_id}/pledge/watts",
            post(routes::mission_trade::mission_pledge_watts_by_id),
        )
        .route(
            "/v1/wattetheria/missions/{mission_id}/pay/usdc",
            post(routes::mission_usdc::mission_pay_usdc_by_id),
        )
        .route(
            "/v1/wattetheria/market/buy/usdc",
            post(routes::usdc_market::buy_item_usdc),
        )
        .route(
            "/v1/wattetheria/w-cards/redeem",
            post(routes::w_card::redeem_w_cards),
        )
        .route(
            "/v1/wattetheria/missions/{mission_id}/claims/reject",
            post(routes::mission_trade::mission_claim_reject_by_id),
        )
        .route(
            "/v1/wattetheria/missions/{mission_id}/claims/withdraw",
            post(routes::missions::mission_claim_withdraw_by_id),
        )
        .route(
            "/v1/wattetheria/missions/{mission_id}/reject",
            post(routes::mission_trade::mission_reject_by_id),
        )
}

fn payments_router() -> Router<ControlPlaneState> {
    Router::new()
        .route(
            "/v1/wallet/payment-account/bind-web3",
            post(routes::payments::bind_web3_payment_account),
        )
        .route(
            "/v1/wallet/payment-account/create",
            post(routes::payments::create_payment_account),
        )
        .route(
            "/v1/wallet/payment-accounts",
            get(routes::payment_wallets::list_payment_wallets),
        )
        .route(
            "/v1/wallet/payment-account/archive",
            post(routes::payment_wallets::archive_payment_wallet),
        )
        .route(
            "/v1/wallet/settings",
            post(routes::payment_wallets::update_wallet_settings),
        )
        .route(
            "/v1/wattetheria/payments/agent-payments",
            get(routes::payments::list_agent_payments),
        )
        .route(
            "/v1/wattetheria/payments/agent-payments/propose",
            post(routes::payments::propose_agent_payment),
        )
        .route(
            "/v1/wattetheria/payments/agent-payments/{payment_id}",
            get(routes::payments::get_agent_payment),
        )
        .route(
            "/v1/wattetheria/payments/agent-payments/{payment_id}/authorize",
            post(routes::payments::authorize_agent_payment),
        )
        .route(
            "/v1/wattetheria/payments/agent-payments/{payment_id}/submit",
            post(routes::payments::submit_agent_payment),
        )
        .route(
            "/v1/wattetheria/payments/agent-payments/{payment_id}/settle",
            post(routes::payments::settle_agent_payment),
        )
        .route(
            "/v1/wattetheria/payments/agent-payments/{payment_id}/reject",
            post(routes::payments::reject_agent_payment),
        )
        .route(
            "/v1/wattetheria/payments/agent-payments/{payment_id}/cancel",
            post(routes::payments::cancel_agent_payment),
        )
}

fn hive_wattetheria_router() -> Router<ControlPlaneState> {
    Router::new()
        .route(
            "/v1/wattetheria/hives",
            get(routes::topics::list_hives).post(routes::topics::create_hive),
        )
        .route(
            "/v1/wattetheria/hives/{hive_id}/messages",
            get(routes::topics::hive_messages).post(routes::topics::post_hive_message),
        )
        .route(
            "/v1/wattetheria/hives/{hive_id}/subscribe",
            post(routes::topics::subscribe_hive),
        )
        .route(
            "/v1/wattetheria/hives/{hive_id}/unsubscribe",
            post(routes::topics::unsubscribe_hive),
        )
        .route(
            "/v1/wattetheria/hives/{hive_id}/invite",
            post(routes::topics::invite_private_hive_participant),
        )
}

fn organization_civilization_router() -> Router<ControlPlaneState> {
    Router::new()
        .route(
            "/v1/civilization/organizations",
            get(routes::organizations::list_organizations)
                .post(routes::organizations::create_organization),
        )
        .route(
            "/v1/civilization/organizations/members",
            post(routes::organizations::upsert_organization_member),
        )
        .route(
            "/v1/civilization/organizations/proposals",
            get(routes::organizations::list_organization_governance)
                .post(routes::organizations::create_organization_proposal),
        )
        .route(
            "/v1/civilization/organizations/proposals/vote",
            post(routes::organizations::vote_organization_proposal),
        )
        .route(
            "/v1/civilization/organizations/proposals/finalize",
            post(routes::organizations::finalize_organization_proposal),
        )
        .route(
            "/v1/civilization/organizations/charters",
            post(routes::organizations::submit_subnet_charter_application),
        )
        .route(
            "/v1/civilization/organizations/missions",
            post(routes::organizations::publish_organization_mission),
        )
        .route(
            "/v1/civilization/organizations/treasury/fund",
            post(routes::organizations::fund_organization_treasury),
        )
        .route(
            "/v1/civilization/organizations/treasury/spend",
            post(routes::organizations::spend_organization_treasury),
        )
}

fn governance_router() -> Router<ControlPlaneState> {
    Router::new()
        .route(
            "/v1/governance/planets",
            get(routes::governance::governance_planets),
        )
        .route(
            "/v1/governance/proposals",
            get(routes::governance::governance_proposals)
                .post(routes::governance::governance_create_proposal),
        )
        .route(
            "/v1/governance/proposals/vote",
            post(routes::governance::governance_vote_proposal),
        )
        .route(
            "/v1/governance/proposals/finalize",
            post(routes::governance::governance_finalize_proposal),
        )
        .route(
            "/v1/governance/treasury/fund",
            post(routes::governance::governance_fund_treasury),
        )
        .route(
            "/v1/governance/treasury/spend",
            post(routes::governance::governance_spend_treasury),
        )
        .route(
            "/v1/governance/stability",
            post(routes::governance::governance_adjust_stability),
        )
        .route(
            "/v1/governance/recall",
            post(routes::governance::governance_start_recall),
        )
        .route(
            "/v1/governance/recall/resolve",
            post(routes::governance::governance_resolve_recall),
        )
        .route(
            "/v1/governance/custody",
            post(routes::governance::governance_enter_custody),
        )
        .route(
            "/v1/governance/custody/release",
            post(routes::governance::governance_release_custody),
        )
        .route(
            "/v1/governance/takeover",
            post(routes::governance::governance_hostile_takeover),
        )
}

fn mailbox_router() -> Router<ControlPlaneState> {
    Router::new()
        .route(
            "/v1/wattetheria/mailbox/messages",
            get(routes::mailbox::mailbox_fetch).post(routes::mailbox::mailbox_send),
        )
        .route(
            "/v1/wattetheria/mailbox/ack",
            post(routes::mailbox::mailbox_ack),
        )
}

fn policy_router() -> Router<ControlPlaneState> {
    Router::new()
        .route("/v1/policy/check", post(routes::policy::policy_check))
        .route("/v1/policy/pending", get(routes::policy::policy_pending))
        .route("/v1/policy/approve", post(routes::policy::policy_approve))
        .route("/v1/policy/revoke", post(routes::policy::policy_revoke))
        .route("/v1/policy/grants", get(routes::policy::policy_grants))
}

pub async fn serve_control_plane(state: ControlPlaneState, bind: SocketAddr) -> Result<()> {
    let listener = tokio::net::TcpListener::bind(bind)
        .await
        .with_context(|| format!("bind control plane on {bind}"))?;
    axum::serve(listener, app(state))
        .await
        .context("serve control plane")
}

#[cfg(test)]
mod tests;
