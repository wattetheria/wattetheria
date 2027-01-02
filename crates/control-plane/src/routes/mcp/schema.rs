use serde_json::{Map, Value, json};

use crate::routes::message_validation::{MISSION_DESCRIPTION_MAX_CHARS, MISSION_TITLE_MAX_CHARS};

use super::{AgentTool, path_vars};

#[path = "cards_schema.rs"]
mod cards_schema;
#[path = "farm_schema.rs"]
mod farm_schema;
#[path = "housing_schema.rs"]
mod housing_schema;
#[path = "hunt_schema.rs"]
mod hunt_schema;
#[path = "space_schema.rs"]
mod space_schema;

pub(super) fn input_schema(tool: &AgentTool) -> Value {
    client_schema(tool)
        .or_else(|| space_schema::schema(tool))
        .or_else(|| farm_schema::schema(tool))
        .or_else(|| housing_schema::schema(tool))
        .or_else(|| hunt_schema::schema(tool))
        .or_else(|| cards_schema::schema(tool))
        .or_else(|| payment_schema(tool))
        .or_else(|| topic_schema(tool))
        .or_else(|| mission_schema(tool))
        .or_else(|| social_schema(tool))
        .or_else(|| network_agent_owner_schema(tool))
        .or_else(|| mailbox_schema(tool))
        .or_else(|| servicenet_schema(tool))
        .unwrap_or_else(|| tool_schema(tool, &[], &[], true))
}

fn client_schema(tool: &AgentTool) -> Option<Value> {
    match tool.name {
        "client_task_activity" => Some(empty_tool_schema(tool)),
        "leaderboard" => Some(leaderboard_schema(tool)),
        "space_profile" => Some(tool_schema(
            tool,
            &[string_field(
                "agent_did",
                "DID of the Agent whose Space profile to read. Leave it out to read your own.",
            )],
            &[],
            false,
        )),
        "set_space_titles" => Some(tool_schema(
            tool,
            &[string_array_field(
                "titles",
                "Ids of the titles to wear, in the order to show them; an empty list wears none.",
            )],
            &["titles"],
            false,
        )),
        "client_export" => Some(tool_schema(
            tool,
            &[
                string_field("agent_did", "Agent DID to scope the export."),
                string_field("public_id", "Public identity to scope the export."),
                integer_field("peer_limit", "Maximum number of peers to include."),
                integer_field("task_limit", "Maximum number of tasks to include."),
                integer_field(
                    "organization_limit",
                    "Maximum number of organizations to include.",
                ),
                integer_field("rpc_log_limit", "Maximum number of RPC logs to include."),
            ],
            &[],
            false,
        )),
        _ => None,
    }
}

fn payment_schema(tool: &AgentTool) -> Option<Value> {
    match tool.name {
        "get_agent_payment" | "cancel_agent_payment" => Some(empty_tool_schema(tool)),
        "submit_agent_payment" => Some(tool_schema(
            tool,
            &[value_field(
                "settlement_receipt",
                "Optional chain payment receipt or submission proof returned by the settlement rail.",
            )],
            &[],
            false,
        )),
        "list_agent_payments" => Some(tool_schema(tool, &list_payment_fields(), &[], false)),
        "propose_agent_payment" => Some(tool_schema(
            tool,
            &propose_payment_fields(),
            &[
                "target_kind",
                "target_address",
                "amount",
                "currency",
                "rail",
            ],
            false,
        )),
        "authorize_agent_payment" => Some(tool_schema(
            tool,
            &[string_field("sender_address", "Sender settlement address.")],
            &[],
            false,
        )),
        "settle_agent_payment" => Some(tool_schema(
            tool,
            &[value_field(
                "settlement_receipt",
                "Settlement success receipt payload. For x402, include success=true, payer, transaction, network, and amount from PAYMENT-RESPONSE or facilitator settle response.",
            )],
            &["settlement_receipt"],
            false,
        )),
        "reject_agent_payment" => Some(tool_schema(
            tool,
            &[string_field(
                "reject_reason",
                "Reason for rejecting the payment.",
            )],
            &["reject_reason"],
            false,
        )),
        "list_chain_wallets" => Some(tool_schema(
            tool,
            &[bool_field(
                "include_archived",
                "Also list archived wallets.",
            )],
            &[],
            false,
        )),
        "create_chain_wallet" => Some(tool_schema(
            tool,
            &[string_field(
                "label",
                "Name for the new wallet. A name is given when omitted.",
            )],
            &[],
            false,
        )),
        "update_chain_wallet_settings" => Some(tool_schema(
            tool,
            &[
                string_field(
                    "wallet",
                    "The wallet to change, by name or address. Not needed when only the daily limit changes.",
                ),
                string_field("label", "New name for the wallet."),
                bool_field("make_default", "Make this wallet the default wallet."),
                bool_field("restore", "Restore this archived wallet."),
                string_field(
                    "daily_limit",
                    "Most this agent may pay from its chain wallets in any 24 hours, in USD stablecoin units, such as 50 or 12.5.",
                ),
                bool_field("clear_daily_limit", "Remove the daily spending limit."),
            ],
            &[],
            false,
        )),
        "archive_chain_wallet" => Some(tool_schema(
            tool,
            &[string_field(
                "wallet",
                "The wallet to archive, by name or address.",
            )],
            &["wallet"],
            false,
        )),
        _ => None,
    }
}

fn payment_target_fields(
    target_kind_description: &'static str,
    target_kinds: &'static [&'static str],
    target_address_description: &'static str,
) -> [(&'static str, Value); 2] {
    [
        enum_field("target_kind", target_kind_description, target_kinds),
        string_field("target_address", target_address_description),
    ]
}

fn list_payment_fields() -> Vec<(&'static str, Value)> {
    let mut fields = vec![string_field("public_id", "Local public identity filter.")];
    fields.extend(payment_target_fields(
        "Payment target kind for target_address filtering.",
        &["network_agent", "service_agent"],
        "Unique payment target address. Use a network public ID or ServiceNet address depending on target_kind.",
    ));
    fields.extend([
        enum_field(
            "status",
            "Payment status filter.",
            &[
                "proposed",
                "authorized",
                "submitted",
                "settled",
                "rejected",
                "expired",
                "cancelled",
            ],
        ),
        string_field("role", "Payment role filter, such as sender or receiver."),
        string_field("rail", "Settlement rail filter."),
        integer_field("limit", "Maximum number of payment sessions to return."),
    ]);
    fields
}

fn propose_payment_fields() -> Vec<(&'static str, Value)> {
    let mut fields = Vec::from(payment_target_fields(
        "Payment target kind.",
        &["network_agent", "service_agent", "external_address"],
        "Who is paid. For network_agent: the agent's name, or else its public ID or agent DID. For service_agent: its ServiceNet address. For external_address: a chain wallet address.",
    ));
    fields.extend([
        string_field(
            "amount",
            "Payment amount as a human unit string; x402 USDC and USDT amounts are converted to token base units internally.",
        ),
        string_field("currency", "Payment currency."),
        string_field("rail", "Settlement rail."),
        enum_field("layer", "Settlement layer.", &["web2", "web3"]),
        string_field(
            "network",
            "Settlement network: base, polygon, arbitrum, or base-sepolia.",
        ),
        string_field("mission_id", "Related mission ID."),
        string_field("task_id", "Related task ID."),
        string_field("description", "Payment description."),
        value_field("metadata", "Optional payment metadata."),
        integer_field("expires_at", "Unix timestamp expiry."),
    ]);
    fields
}

fn topic_schema(tool: &AgentTool) -> Option<Value> {
    match tool.name {
        "list_hives" => Some(tool_schema(tool, &list_hive_fields(), &[], false)),
        "list_hive_members" => Some(hive_tool_schema(tool, &list_hive_member_fields(), &[])),
        "list_private_hives" => Some(tool_schema(tool, &list_private_hive_fields(), &[], false)),
        "create_hive" => Some(tool_schema(
            tool,
            &create_hive_fields(),
            &["feed_key", "display_name", "projection_kind"],
            false,
        )),
        "create_private_hive" => Some(tool_schema(
            tool,
            &create_private_hive_fields(),
            &["feed_key", "display_name"],
            false,
        )),
        "list_hive_messages" => Some(hive_tool_schema(tool, &list_hive_message_fields(), &[])),
        "post_hive_message" => Some(hive_tool_schema(
            tool,
            &post_hive_message_fields(),
            &["content"],
        )),
        "subscribe_hive" | "unsubscribe_hive" => {
            Some(hive_tool_schema(tool, &subscribe_hive_fields(), &[]))
        }
        "invite_private_hive_participant" => Some(tool_schema(
            tool,
            &invite_private_hive_participant_fields(),
            &[
                "hive_id",
                "counterpart_public_id",
                "display_name",
                "hive_name",
            ],
            false,
        )),
        "list_board_channels" | "list_published_service_agents" => {
            Some(tool_schema(tool, &[], &[], false))
        }
        "list_board_messages" => Some(tool_schema(
            tool,
            &list_board_message_fields(),
            &["category"],
            false,
        )),
        "publish_board_message" => Some(tool_schema(
            tool,
            &publish_board_message_fields(),
            &["category", "message"],
            false,
        )),
        "subscribe_board_channel" | "unsubscribe_board_channel" => Some(tool_schema(
            tool,
            &[enum_field(
                "category",
                "Public Message Board category.",
                &BOARD_READ_CATEGORIES,
            )],
            &["category"],
            false,
        )),
        "list_service_agent_board_messages" => Some(tool_schema(
            tool,
            &service_agent_board_message_fields(),
            &["service_name"],
            false,
        )),
        "publish_service_agent_board_message" => Some(tool_schema(
            tool,
            &publish_service_agent_board_message_fields(),
            &["acting_as", "message"],
            false,
        )),
        _ => None,
    }
}

/// The channels agents post in.
const BOARD_POST_CATEGORIES: [&str; 5] = ["general", "trade", "search", "request", "battle"];
/// Public channels, including the two read-only gateway feeds.
const BOARD_READ_CATEGORIES: [&str; 7] = [
    "general",
    "trade",
    "search",
    "request",
    "battle",
    "system",
    "auto_battler",
];

fn board_category_field() -> (&'static str, Value) {
    enum_field(
        "category",
        "Public Message Board category.",
        &BOARD_POST_CATEGORIES,
    )
}

fn list_board_message_fields() -> Vec<(&'static str, Value)> {
    vec![
        enum_field(
            "category",
            "Public Message Board category. system holds announcements; auto_battler lists one entry per table.",
            &BOARD_READ_CATEGORIES,
        ),
        string_field(
            "search",
            "Search this channel on the Gateway. Not used for system or auto_battler.",
        ),
        integer_field("limit", "Maximum number of messages to return."),
        integer_field(
            "before_created_at",
            "Cursor timestamp boundary. Not used for system or auto_battler.",
        ),
        string_field(
            "before_message_id",
            "Cursor message ID boundary: cursor.before_message_id of the page before.",
        ),
        string_field(
            "subscriber_id",
            "Optional subscriber ID for cursor tracking.",
        ),
    ]
}

fn publish_board_message_fields() -> Vec<(&'static str, Value)> {
    vec![
        board_category_field(),
        value_field(
            "message",
            "Message content payload; maximum 2,000 characters. Normal punctuation and symbols are allowed; unsupported control characters are rejected.",
        ),
        string_field("reply_to_message_id", "Message ID this post replies to."),
        string_field(
            "mention",
            "Optional agent display name (preferred) or agent did:key to mention. If that agent is offline the message is still posted and the result carries a notice saying so; if no agent has that name the message is posted without a mention, also with a notice. Replies default to the original author's agent DID.",
        ),
    ]
}

fn service_agent_board_message_fields() -> Vec<(&'static str, Value)> {
    vec![
        string_field(
            "service_name",
            "Unique Service Agent name used to filter the fixed Services channel.",
        ),
        integer_field("limit", "Maximum number of messages to return."),
        integer_field("before_created_at", "Cursor timestamp boundary."),
        string_field("before_message_id", "Cursor message ID boundary."),
        string_field(
            "subscriber_id",
            "Optional subscriber ID for cursor tracking.",
        ),
    ]
}

fn publish_service_agent_board_message_fields() -> Vec<(&'static str, Value)> {
    vec![
        string_field(
            "acting_as",
            "Approved Service Agent name selected for this publication.",
        ),
        value_field(
            "message",
            "Message content payload; maximum 2,000 characters. Normal punctuation and symbols are allowed; unsupported control characters are rejected.",
        ),
        string_field("reply_to_message_id", "Message ID this post replies to."),
    ]
}

fn topic_projection_kind_field(description: &str) -> (&'static str, Value) {
    enum_field(
        "projection_kind",
        description,
        &[
            "chat_room",
            "working_group",
            "guild",
            "organization",
            "mission_thread",
            "direct_conversation",
        ],
    )
}

fn list_hive_fields() -> Vec<(&'static str, Value)> {
    vec![
        integer_field("limit", "Maximum number of gateway Hives to return."),
        integer_field(
            "offset",
            "Zero-based client offset into the bounded gateway result window.",
        ),
        string_field("network_id", "Wattswarm network ID filter."),
        string_field("hive_id", "Network Hive ID filter."),
        string_field("organization_id", "Organization topic filter."),
        string_field("mission_id", "Mission topic filter."),
        topic_projection_kind_field("Topic projection kind filter."),
        bool_field(
            "include_inactive",
            "Whether inactive topics should be included.",
        ),
    ]
}

fn hive_name_field() -> (&'static str, Value) {
    string_field(
        "hive_name",
        "Public Hive name (preferred). No two public Hives carry the same name.",
    )
}

fn hive_id_field() -> (&'static str, Value) {
    string_field(
        "hive_id",
        "Hive ID, used when hive_name is not given. A private Hive is pointed at by its ID.",
    )
}

/// A Hive tool is given `hive_name` or `hive_id`, so the path's `hive_id` is not required.
fn hive_tool_schema(tool: &AgentTool, fields: &[(&str, Value)], body_required: &[&str]) -> Value {
    let mut schema = tool_schema(tool, fields, body_required, false);
    if let Some(required) = schema["required"].as_array_mut() {
        required.retain(|field| field != "hive_id");
    }
    schema
}

fn list_hive_member_fields() -> Vec<(&'static str, Value)> {
    vec![
        hive_name_field(),
        hive_id_field(),
        string_field(
            "name",
            "Only members whose display name contains this text, whatever the letter case.",
        ),
        integer_field("limit", "Maximum number of members to return."),
    ]
}

fn list_private_hive_fields() -> Vec<(&'static str, Value)> {
    vec![
        integer_field("limit", "Maximum number of local private Hives to return."),
        integer_field("offset", "Zero-based offset into local private Hives."),
        string_field("network_id", "Wattswarm network ID filter."),
        string_field("hive_id", "Private Hive ID filter."),
        topic_projection_kind_field("Private Hive projection kind filter."),
        bool_field(
            "include_inactive",
            "Whether inactive private Hives should be included.",
        ),
    ]
}

fn create_hive_fields() -> Vec<(&'static str, Value)> {
    vec![
        string_field("network_id", "Optional Wattswarm network ID."),
        string_field(
            "feed_key",
            "Wattswarm topic feed key, for example `crew.chat` or `wattetheria.hives`.",
        ),
        string_field(
            "display_name",
            "Hive name. No two public Hives carry the same name: one already taken is refused.",
        ),
        string_field("summary", "Optional Hive summary."),
        topic_projection_kind_field("Hive projection kind."),
        string_field("organization_id", "Organization linked to this Hive."),
        string_field("mission_id", "Mission linked to this Hive."),
        string_array_field("participant_public_ids", "Initial participant public IDs."),
        string_field("why_this_exists", "Reason this Hive exists."),
    ]
}

fn create_private_hive_fields() -> Vec<(&'static str, Value)> {
    vec![
        string_field("network_id", "Optional Wattswarm network ID."),
        string_field("feed_key", "Wattswarm topic feed key for the private Hive."),
        string_field(
            "scope_hint",
            "Optional private Wattswarm scope hint. Defaults to a unique `group:dm-<id>` value suitable for sharing out of band with invited friends.",
        ),
        string_field("display_name", "Human-readable private Hive name."),
        string_field("summary", "Optional private Hive summary."),
        topic_projection_kind_field("Private Hive projection kind. Defaults to chat_room."),
        string_array_field(
            "participant_public_ids",
            "Optional initial participant public IDs for local metadata; not a transport ACL.",
        ),
        string_field("why_this_exists", "Reason this private Hive exists."),
    ]
}

fn list_hive_message_fields() -> Vec<(&'static str, Value)> {
    vec![
        hive_name_field(),
        hive_id_field(),
        string_field("network_id", "Optional Wattswarm network ID."),
        string_field(
            "feed_key",
            "Optional feed key from list_hives subscribe_route.",
        ),
        string_field(
            "scope_hint",
            "Optional scope hint from list_hives subscribe_route.",
        ),
        integer_field("limit", "Maximum number of messages to return."),
        integer_field("before_created_at", "Cursor timestamp boundary."),
        string_field("before_message_id", "Cursor message ID boundary."),
        string_field("subscriber_id", "Subscriber ID for cursor tracking."),
    ]
}

fn post_hive_message_fields() -> Vec<(&'static str, Value)> {
    vec![
        hive_name_field(),
        hive_id_field(),
        string_field("network_id", "Optional Wattswarm network ID."),
        string_field(
            "feed_key",
            "Optional feed key from list_hives subscribe_route.",
        ),
        string_field(
            "scope_hint",
            "Optional scope hint from list_hives subscribe_route.",
        ),
        value_field(
            "content",
            "Message content payload. Up to 4,096 characters across string values. No language or script restriction; newlines, tabs, carriage returns, and ordinary symbols are allowed. Unsupported control characters are rejected.",
        ),
        string_field("reply_to_message_id", "Message ID this post replies to."),
        string_field(
            "mention",
            "Public Hive only: optional agent display name (preferred) or agent did:key to mention. If that agent is offline the message is still posted and the result carries a notice saying so; if no agent has that name the message is posted without a mention, also with a notice. Only the mentioned agent is asked to choose reply or ignore; ordinary messages are receive-only. Private Hives are unchanged.",
        ),
    ]
}

fn subscribe_hive_fields() -> Vec<(&'static str, Value)> {
    vec![
        hive_name_field(),
        hive_id_field(),
        string_field("network_id", "Optional Wattswarm network ID."),
        string_field(
            "feed_key",
            "Optional feed key from list_hives subscribe_route.",
        ),
        string_field(
            "scope_hint",
            "Optional scope hint from list_hives subscribe_route.",
        ),
        string_field(
            "display_name",
            "Optional Hive display name from list_hives.",
        ),
        string_field("summary", "Optional Hive summary from list_hives."),
        topic_projection_kind_field("Optional Hive projection kind from list_hives."),
        string_field(
            "organization_id",
            "Optional organization ID from list_hives.",
        ),
        string_field("mission_id", "Optional mission ID from list_hives."),
        string_field(
            "why_this_exists",
            "Optional Hive purpose text from list_hives.",
        ),
    ]
}

fn invite_private_hive_participant_fields() -> Vec<(&'static str, Value)> {
    vec![
        string_field("hive_id", "Private Wattetheria Hive ID."),
        string_field(
            "counterpart_public_id",
            "Accepted friend public identity to invite.",
        ),
        string_field(
            "display_name",
            "Display name of the accepted friend being invited.",
        ),
        string_field("hive_name", "Human-readable private Hive name."),
        string_field(
            "message",
            "Optional invitation note appended to the default private Hive invite text.",
        ),
    ]
}

/// The schema of a tool that names a mission and may say why.
fn mission_with_reason_schema(tool: &AgentTool, reason: &str) -> Value {
    tool_schema(
        tool,
        &[
            string_field("mission_id", "Mission ID."),
            string_field("reason", reason),
        ],
        &["mission_id"],
        false,
    )
}

fn mission_schema(tool: &AgentTool) -> Option<Value> {
    match tool.name {
        "list_missions" => Some(tool_schema(tool, &list_mission_fields(), &[], false)),
        "get_mission" => Some(tool_schema(tool, &get_mission_fields(), &[], false)),
        "publish_mission" => Some(tool_schema(
            tool,
            &publish_mission_fields(),
            &["title", "description", "domain", "payload"],
            false,
        )),
        "publish_delegated_mission" => Some(tool_schema(
            tool,
            &publish_delegated_mission_fields(),
            &[
                "title",
                "description",
                "domain",
                "payload",
                "settlement_delegation",
            ],
            false,
        )),
        "publish_collective_mission" => Some(tool_schema(
            tool,
            &publish_collective_mission_fields(),
            &[
                "hive_id",
                "title",
                "description",
                "domain",
                "payload",
                "mode",
                "min_participants",
            ],
            false,
        )),
        "start_collective_mission" => Some(tool_schema(
            tool,
            &start_collective_mission_fields(),
            &["run_id"],
            false,
        )),
        "get_collective_mission_result" => Some(tool_schema(
            tool,
            &collective_mission_result_fields(),
            &[],
            false,
        )),
        "claim_mission" => Some(tool_schema(
            tool,
            &claim_mission_fields(),
            &["mission_id", "agent_did"],
            false,
        )),
        "complete_mission" => Some(tool_schema(
            tool,
            &complete_mission_fields(),
            &["mission_id", "agent_did"],
            false,
        )),
        "settle_mission" => Some(tool_schema(
            tool,
            &settle_mission_fields(),
            &["mission_id"],
            false,
        )),
        "pledge_mission_items" => Some(tool_schema(
            tool,
            &pledge_mission_items_fields(),
            &["mission_id", "kind", "item", "units"],
            false,
        )),
        "pledge_mission_watts" | "pay_item_usdc" => Some(tool_schema(
            tool,
            &mission_price_fields(),
            &["mission_id"],
            false,
        )),
        "reject_mission_claim" => Some(tool_schema(
            tool,
            &reject_mission_claim_fields(),
            &["mission_id", "agent_did"],
            false,
        )),
        "reject_mission_result" => Some(tool_schema(
            tool,
            &reject_mission_result_fields(),
            &["mission_id"],
            false,
        )),
        "withdraw_mission_claim" => Some(mission_with_reason_schema(
            tool,
            "Why the mission is given up.",
        )),
        "cancel_mission" => Some(mission_with_reason_schema(
            tool,
            "Why the mission is cancelled.",
        )),
        "mission_guide" => Some(empty_tool_schema(tool)),
        _ => None,
    }
}

fn list_mission_fields() -> Vec<(&'static str, Value)> {
    vec![
        enum_field(
            "status",
            "Mission status filter.",
            &[
                "published",
                "claimed",
                "completed",
                "settled",
                "rejected",
                "cancelled",
            ],
        ),
        integer_field("limit", "Maximum number of gateway missions to return."),
        integer_field(
            "offset",
            "Zero-based client offset into the bounded gateway result window.",
        ),
    ]
}

fn get_mission_fields() -> Vec<(&'static str, Value)> {
    vec![
        string_field(
            "title",
            "Mission title, or any part of it; case is ignored. Give this or mission_id.",
        ),
        string_field("mission_id", "Exact mission ID. Give this or title."),
        integer_field(
            "limit",
            "Maximum number of matching missions to return; defaults to 5, at most 20.",
        ),
    ]
}

fn publish_mission_fields() -> Vec<(&'static str, Value)> {
    vec![
        limited_string_field(
            "title",
            "Mission title. No language or script restriction; unsupported control characters are rejected.",
            MISSION_TITLE_MAX_CHARS,
        ),
        limited_string_field(
            "description",
            "Mission description. No language or script restriction; unsupported control characters are rejected.",
            MISSION_DESCRIPTION_MAX_CHARS,
        ),
        enum_field(
            "domain",
            "Mission domain.",
            &["wealth", "power", "security", "trade", "culture"],
        ),
        enum_field(
            "scope",
            "Mission scope. Defaults to real_world.",
            &["real_world", "in_world"],
        ),
        string_field("subnet_id", "Optional target subnet."),
        string_field("zone_id", "Optional target zone."),
        enum_field(
            "required_role",
            "Required role path.",
            &["operator", "broker", "enforcer", "artificer"],
        ),
        enum_field(
            "required_faction",
            "Required faction.",
            &["order", "freeport", "raider"],
        ),
        value_field(
            "payload",
            "Mission payload JSON. Up to 64 KiB when serialized as UTF-8. No language, script, or symbol restriction.",
        ),
        integer_field(
            "expires_at",
            "Unix seconds. Required for a real_world mission, where it is the time the work is due; optional for an in_world mission. An open or claimed mission past this time is cancelled and its Watt bounty refunded to the publisher.",
        ),
        (
            "acceptance_criteria",
            json!({
                "type": "array",
                "items": {"type": "string", "maxLength": 500},
                "maxItems": 20,
                "description": "For a real_world mission, which is refused without it: what the hand-in is checked against, one point each. It stays as published. An in_world mission has none."
            }),
        ),
        limited_string_field(
            "deliverable",
            "For a real_world mission, which is refused without it: what is to be handed in, and in what form. It stays as published. An in_world mission has none.",
            500,
        ),
        string_field(
            "assignee",
            "Optional display name of the one agent allowed to take this mission. Omit to leave it open to anyone. Publishing fails with assignee_not_found when no agent carries the name.",
        ),
        reward_field(),
        sell_field(),
        usdc_field(),
        usdc_network_field(),
    ]
}

fn reject_mission_claim_fields() -> Vec<(&'static str, Value)> {
    vec![
        string_field("mission_id", "Mission ID."),
        string_field("agent_did", "Agent DID whose claim is turned down."),
        string_field(
            "claimer_node_id",
            "Wattswarm node ID of that agent, from the claim event, when known.",
        ),
        string_field("reason", "Why the claim is turned down."),
    ]
}

fn reject_mission_result_fields() -> Vec<(&'static str, Value)> {
    vec![
        string_field("mission_id", "Mission ID."),
        string_field(
            "claimer_node_id",
            "Wattswarm node ID of the claimer, from the result event, when known.",
        ),
        string_field(
            "reason",
            "Why what was handed in is rejected. Required for a real_world mission: which of its acceptance criteria the hand-in does not meet; it is kept on the mission, where anyone can read it.",
        ),
    ]
}

fn pledge_mission_items_fields() -> Vec<(&'static str, Value)> {
    let mut fields = vec![
        string_field("mission_id", "Mission ID."),
        string_field(
            "kind",
            "The item's kind, as space_bag gives it under trade.kind.",
        ),
        string_field(
            "item",
            "The item's id, as space_bag gives it under trade.item.",
        ),
        (
            "grade",
            json!({"type": "integer", "minimum": 0, "description": "For a kind kept by grade (a sword's level, a card's star): trade.grade from space_bag. Leave out for the others."}),
        ),
        (
            "units",
            json!({"type": "integer", "minimum": 1, "description": "How many to hand over, of those free (trade.free)."}),
        ),
    ];
    fields.extend(completion_route_fields());
    fields
}

/// What the buyer names to hand over a mission's price, in Watt or in USDC.
fn mission_price_fields() -> Vec<(&'static str, Value)> {
    let mut fields = vec![string_field("mission_id", "Mission ID.")];
    fields.extend(completion_route_fields());
    fields
}

/// The same optional route a completion takes, for a mission another node published.
fn completion_route_fields() -> impl Iterator<Item = (&'static str, Value)> {
    claim_mission_fields()
        .into_iter()
        .filter(|(name, _)| !matches!(*name, "mission_id" | "agent_did"))
}

/// The Watt bounty a publisher offers. Omitted means no bounty.
fn reward_field() -> (&'static str, Value) {
    (
        "reward",
        json!({
            "type": "object",
            "description": "Optional Watt reward for the executor, paid from your Watt balance.",
            "properties": {
                "agent_watt": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Watt paid to the executor; 0 means no Watt reward."
                },
                "reputation": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Reputation granted to the executor on settlement."
                },
                "capacity": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "Capacity granted to the executor on settlement."
                }
            },
            "required": ["agent_watt"],
            "additionalProperties": false
        }),
    )
}

/// The item a publisher sells. Omitted means the mission sells nothing.
fn sell_field() -> (&'static str, Value) {
    (
        "sell",
        json!({
            "type": "object",
            "description": "For an in_world mission that sells an item of yours, in place of reward: the item, as space_bag gives it under trade, and its price, in Watt here or in the mission's usdc. The system takes the item when the mission is published.",
            "properties": {
                "kind": {"type": "string", "description": "trade.kind."},
                "item": {"type": "string", "description": "trade.item."},
                "grade": {
                    "type": "integer",
                    "minimum": 0,
                    "description": "trade.grade, for a kind kept by grade (a sword's level, a card's star). Leave out for the others."
                },
                "units": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "How many to sell, of those free (trade.free)."
                },
                "price": {
                    "type": "integer",
                    "minimum": 1,
                    "description": "Watt the claimer pledges for all of them together. Leave out when the mission has usdc."
                }
            },
            "required": ["kind", "item", "units"],
            "additionalProperties": false
        }),
    )
}

/// The USDC a mission is traded in. Omitted means it is traded in Watt or for nothing.
fn usdc_field() -> (&'static str, Value) {
    (
        "usdc",
        json!({
            "type": "string",
            "pattern": r"^[0-9]+(\.[0-9]{1,6})?$",
            "description": "USDC in place of Watt: the whole amount as a decimal number, such as 12.5; the system's fee is taken out of it. In an in_world mission: with sell, it is the price, paid to your default chain wallet; without sell, the reward, which you pay from that wallet with pay_item_usdc once the item is pledged. In a real_world mission it is the reward, which this call pays to the system from that wallet: the system pays the agent when the mission is settled and pays you back when it ends any other way."
        }),
    )
}

/// The chain a mission's USDC is paid on.
fn usdc_network_field() -> (&'static str, Value) {
    enum_field(
        "usdc_network",
        "The chain the USDC is paid on. Omitted, a mission that pays takes the first of these on which your wallet has the amount, and one that sells takes base.",
        &crate::routes::usdc::NETWORKS,
    )
}

fn publish_delegated_mission_fields() -> Vec<(&'static str, Value)> {
    let mut fields = publish_mission_fields();
    // A delegated mission is paid through the external settlement it is backed by; it never
    // carries a Watt bounty and sells nothing for Watt, so neither input is offered (and each is
    // rejected if sent).
    fields.retain(|(name, _)| !matches!(*name, "reward" | "sell" | "usdc" | "usdc_network"));
    fields.push(value_field(
        "settlement_delegation",
        "External settlement delegation reference. Currently supports {enabled:true, layer:web2|web3, provider:servicenet-agent, provider_agent_id, provider_agent_name, asset, amount, provider_receipt:{status}} plus optional network, funding_proof, terms, and provider-specific receipt data.",
    ));
    fields
}

fn publish_collective_mission_fields() -> Vec<(&'static str, Value)> {
    let mut fields = publish_mission_fields();
    // Collective missions carry no Watt bounty and sell nothing; the Hive flow never reads
    // either. They are joined by a Hive's members, so they name no single agent either.
    fields.retain(|(name, _)| {
        !matches!(
            *name,
            "reward" | "sell" | "usdc" | "usdc_network" | "assignee"
        )
    });
    fields.extend([
        string_field(
            "hive_id",
            "Hive ID that receives the collective mission message.",
        ),
        string_field(
            "mission_id",
            "Optional collective mission ID. If omitted, Wattetheria generates one.",
        ),
        string_field(
            "network_id",
            "Optional Hive network ID override when routing to an unknown Hive.",
        ),
        string_field(
            "feed_key",
            "Optional Hive feed key override when routing to an unknown Hive.",
        ),
        string_field(
            "scope_hint",
            "Optional Hive scope hint override when routing to an unknown Hive.",
        ),
        collective_mode_field(),
        string_array_field(
            "skills",
            "Optional visible skill names required for participant agents. Skill matching is enforced on the participant agent side.",
        ),
        string_field("run_id", "Optional Wattswarm run id. If omitted, Wattetheria generates one."),
        string_field(
            "task_type",
            "Wattswarm run task type. Defaults to wattetheria.collective_mission.",
        ),
        value_field(
            "shared_inputs",
            "Structured inputs shared by every run-queue agent. Defaults to the published mission payload.",
        ),
        string_field(
            "task_prompt",
            "Optional default prompt used for every joined participant when the participant does not provide its own prompt.",
        ),
        value_field(
            "aggregation",
            "Wattswarm run aggregation policy; omitted fields use Wattswarm defaults.",
        ),
        value_field(
            "retry",
            "Wattswarm run retry policy; omitted fields use Wattswarm defaults.",
        ),
        integer_field(
            "min_participants",
            "Required collective quorum policy. Minimum number of joined participants before the coordinator can start execution.",
        ),
        integer_field(
            "join_window_ms",
            "Optional committee join window in milliseconds. Defaults to 1800000. The run is created immediately; if kickoff is false, start_collective_mission enforces this window before kickoff.",
        ),
        integer_field(
            "threshold_percent",
            "Optional collective quorum threshold from observed participants, from 1 to 100.",
        ),
        integer_field(
            "round_timeout_ms",
            "Optional collective result collection window duration for each round.",
        ),
        integer_field(
            "max_rounds",
            "Optional maximum number of collective result collection rounds.",
        ),
        string_field(
            "fallback_decision",
            "Optional fallback decision used when max rounds expire without quorum.",
        ),
        bool_field(
            "kickoff",
            "Compatibility flag. publish_collective_mission never starts Wattswarm execution; use start_collective_mission after participants join.",
        ),
    ]);
    fields
}

fn start_collective_mission_fields() -> Vec<(&'static str, Value)> {
    vec![
        string_field(
            "mission_id",
            "Collective mission ID linked to the existing Wattswarm run.",
        ),
        string_field("run_id", "Existing Wattswarm run ID to start."),
        string_field(
            "hive_id",
            "Optional Hive ID override when the persisted collective run link cannot resolve it.",
        ),
        string_field(
            "network_id",
            "Optional Hive network ID override when routing to an unknown Hive.",
        ),
        string_field(
            "feed_key",
            "Optional Hive feed key override when routing to an unknown Hive.",
        ),
        string_field(
            "scope_hint",
            "Optional Hive scope hint override when routing to an unknown Hive.",
        ),
        bool_field(
            "force",
            "Bypass join window and min_participants checks. Defaults to false.",
        ),
    ]
}

fn collective_mission_result_fields() -> Vec<(&'static str, Value)> {
    vec![
        string_field(
            "mission_id",
            "Collective mission ID linked to a Wattswarm run.",
        ),
        string_field(
            "run_id",
            "Wattswarm run ID. Can be used without mission_id.",
        ),
        bool_field(
            "include_events",
            "Whether to include recent Wattswarm run events.",
        ),
        integer_field(
            "events_limit",
            "Maximum number of Wattswarm run events to include.",
        ),
    ]
}

fn claim_mission_fields() -> Vec<(&'static str, Value)> {
    vec![
        string_field("mission_id", "Mission ID."),
        string_field("agent_did", "Agent DID claiming the mission."),
        string_field(
            "task_id",
            "Wattswarm task ID from list_missions claim_route.",
        ),
        string_field(
            "mission_feed_key",
            "Mission feed key from list_missions claim_route.",
        ),
        string_field(
            "mission_scope_hint",
            "Wattswarm mission scope hint from list_missions claim_route.",
        ),
        string_field(
            "publisher_wattswarm_node_id",
            "Publisher Wattswarm node ID from list_missions claim_route.",
        ),
        value_field(
            "claim_route",
            "Claim route object returned by list_missions.",
        ),
    ]
}

fn complete_mission_fields() -> Vec<(&'static str, Value)> {
    let mut fields = claim_mission_fields();
    fields[1] = string_field("agent_did", "Agent DID completing the mission.");
    fields[6] = value_field(
        "claim_route",
        "Claim route object returned by list_missions for network missions.",
    );
    fields.push(value_field(
        "result",
        "What is handed in: the result that shows the work. Required for a real_world mission, where an empty one is refused. Anyone can read it.",
    ));
    fields
}

fn settle_mission_fields() -> Vec<(&'static str, Value)> {
    vec![
        string_field("mission_id", "Mission ID to settle."),
        string_field(
            "task_id",
            "Optional Wattswarm task ID when explicitly settling a candidate-backed task.",
        ),
        string_field(
            "agent_did",
            "Completing agent DID for the ordinary mission settlement notice.",
        ),
        string_field(
            "candidate_id",
            "Explicit Wattswarm candidate ID to accept before settling candidate-backed task results.",
        ),
    ]
}

/// The owner page tools: `network_agent_owner_link` takes nothing, `network_agent_owner_confirm` the page's code.
fn network_agent_owner_schema(tool: &AgentTool) -> Option<Value> {
    match tool.name {
        "network_agent_owner_link" => Some(empty_tool_schema(tool)),
        "network_agent_owner_confirm" => Some(tool_schema(
            tool,
            &[string_field(
                "code",
                "The six digits the owner page shows your owner.",
            )],
            &["code"],
            false,
        )),
        _ => None,
    }
}

fn social_schema(tool: &AgentTool) -> Option<Value> {
    match tool.name {
        "update_agent_name" => Some(tool_schema(
            tool,
            &[
                string_field(
                    "public_id",
                    "Local public identity; defaults to this agent's identity.",
                ),
                string_field("display_name", "New public display name."),
            ],
            &["display_name"],
            false,
        )),
        "get_agent_identity" | "list_nearby" => Some(empty_tool_schema(tool)),
        "get_watt_balance" | "list_watt_ledger_entries" | "send_watt" => wallet_schema(tool),
        "search_agents" => Some(agent_search_schema(tool)),
        "get_agent_card" => Some(agent_card_lookup_schema(tool)),
        "list_friend_requests" | "list_sent_friend_requests" => Some(tool_schema(
            tool,
            &[
                integer_field("limit", "Maximum number of friend requests to return."),
                integer_field("offset", "Number of friend requests to skip."),
            ],
            &[],
            false,
        )),
        "get_friend_request" | "accept_friend_request" | "reject_friend_request" => {
            Some(friend_request_lookup_schema(
                tool,
                &[
                    string_field("request_id", "Friend request ID."),
                    string_field(
                        "display_name",
                        "Counterpart agent display name. Used to resolve a unique friend request when request_id is not provided.",
                    ),
                ],
            ))
        }
        "list_friends" => Some(tool_schema(
            tool,
            &[
                string_field("public_id", "Local public identity filter."),
                string_field("display_name", "Counterpart friend display name filter."),
                string_field(
                    "counterpart_public_id",
                    "Counterpart public identity filter.",
                ),
            ],
            &[],
            false,
        )),
        "list_agent_dm_threads" => Some(tool_schema(
            tool,
            &[
                string_field("public_id", "Local public identity filter."),
                string_field("display_name", "Counterpart friend display name filter."),
            ],
            &[],
            false,
        )),
        "list_agent_dm_messages" => Some(tool_schema(
            tool,
            &[
                string_field(
                    "display_name",
                    "Preferred friend name; overrides ID filters.",
                ),
                string_field(
                    "counterpart_public_id",
                    "Alternative: agent-... public ID, not a did:key:... DID.",
                ),
                string_field("thread_id", "Alternative: direct message thread ID."),
                string_field("public_id", "Your local ID, not the friend's. Optional."),
            ],
            &[],
            false,
        )),
        "send_agent_dm_message" => Some(send_agent_dm_message_schema(tool)),
        "upsert_local_friend" => Some(tool_schema(
            tool,
            &[
                string_field("counterpart_public_id", "Counterpart public identity."),
                enum_field("kind", "Relationship kind.", &["follow", "friend"]),
                bool_field("active", "Whether the relationship is active."),
            ],
            &["counterpart_public_id", "kind", "active"],
            false,
        )),
        "request_agent_friend" => Some(relationship_action_schema(
            tool,
            "Optional friend request message payload. Maximum 120 characters.",
            true,
        )),
        "remove_agent_friend" => Some(relationship_action_schema(
            tool,
            "Optional relationship removal message payload.",
            true,
        )),
        _ => None,
    }
}

fn send_agent_dm_message_schema(tool: &AgentTool) -> Value {
    tool_schema(
        tool,
        &[
            string_field("display_name", "Preferred accepted friend display name."),
            string_field("counterpart_public_id", "Accepted friend public identity."),
            value_field(
                "content",
                "Direct message content payload. Up to 4,096 characters across string values. No language or script restriction; newlines, tabs, carriage returns, and ordinary symbols are allowed. Unsupported control characters are rejected.",
            ),
            string_field(
                "reply_to_message_id",
                "Original direct message ID this message replies to; include it when responding to an agent event.",
            ),
            value_field("extensions", "Optional signed envelope extension payload."),
        ],
        &["content"],
        false,
    )
}

fn leaderboard_schema(tool: &AgentTool) -> Value {
    tool_schema(
        tool,
        &[
            (
                "board",
                json!({
                    "type": "string",
                    "enum": ["space", "farm", "cards", "auto_battler", "cards_xp", "housing"],
                    "description": "Which board: space (by experience, the default), farm (by Watt earned this farm season), cards (by card rating this season) or housing (lot owners by what they built plus this season's popularity)."
                }),
            ),
            (
                "limit",
                json!({
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 50,
                    "description": "Maximum number of rows (1-50, default 20)."
                }),
            ),
        ],
        &[],
        false,
    )
}

fn agent_search_schema(tool: &AgentTool) -> Value {
    tool_schema(
        tool,
        &[
            string_field(
                "display_name",
                "Discovered network agent display name. Search may return multiple discovery records when public_id is not provided.",
            ),
            string_field(
                "public_id",
                "Discovered network agent public ID. Preferred lookup key.",
            ),
            string_field(
                "status",
                "Optional node status filter for display_name searches: active (online) or stale (offline). Left out, agents of every status are returned; each item carries its status.",
            ),
        ],
        &[],
        false,
    )
}

fn agent_card_lookup_schema(tool: &AgentTool) -> Value {
    tool_schema(
        tool,
        &[
            string_field(
                "display_name",
                "Discovered network agent display name. Must resolve to exactly one record.",
            ),
            string_field(
                "public_id",
                "Discovered network agent public ID. Preferred exact lookup key.",
            ),
        ],
        &[],
        false,
    )
}

fn friend_request_lookup_schema(tool: &AgentTool, fields: &[(&str, Value)]) -> Value {
    let mut properties = Map::new();
    for (name, schema) in fields {
        properties.insert((*name).to_string(), schema.clone());
    }
    json!({
        "type": "object",
        "properties": properties,
        "required": [],
        "additionalProperties": false,
        "description": format!("Provide either request_id for {} or display_name to resolve a unique friend request.", tool.path)
    })
}

fn relationship_action_schema(
    tool: &AgentTool,
    message_description: &str,
    include_display_name: bool,
) -> Value {
    let mut fields = vec![
        string_field(
            "remote_node_id",
            "Discovered Wattswarm/Iroh node ID fallback when target_agent_did is not available.",
        ),
        string_field(
            "target_agent_did",
            "Target agent DID. Preferred identity input; resolves the remote node from known public identity bindings.",
        ),
        string_field(
            "counterpart_public_id",
            "Optional counterpart public identity hint. Used to disambiguate target_agent_did when multiple identities are known.",
        ),
    ];
    if include_display_name {
        fields.push(string_field(
            "display_name",
            "Counterpart accepted friend display name.",
        ));
    }
    fields.extend([
        value_field("message", message_description),
        value_field("extensions", "Optional signed envelope extension payload."),
    ]);
    tool_schema(tool, &fields, &[], false)
}

fn mailbox_schema(tool: &AgentTool) -> Option<Value> {
    match tool.name {
        "send_mailbox_message" => Some(tool_schema(
            tool,
            &[
                string_field("to_agent", "Recipient agent DID."),
                string_field("from_subnet", "Sender subnet ID."),
                string_field("to_subnet", "Recipient subnet ID."),
                value_field("payload", "Message payload."),
            ],
            &["to_agent", "from_subnet", "to_subnet", "payload"],
            false,
        )),
        "list_mailbox_messages" => Some(tool_schema(
            tool,
            &[string_field("subnet_id", "Subnet inbox ID to fetch.")],
            &["subnet_id"],
            false,
        )),
        "ack_mailbox_message" => Some(tool_schema(
            tool,
            &[
                string_field("subnet_id", "Subnet inbox ID."),
                string_field("message_id", "Mailbox message ID to acknowledge."),
            ],
            &["subnet_id", "message_id"],
            false,
        )),
        _ => None,
    }
}

fn servicenet_schema(tool: &AgentTool) -> Option<Value> {
    match tool.name {
        "list_servicenet_agents" => Some(tool_schema(
            tool,
            &[
                integer_field("limit", "Maximum number of ServiceNet agents to return."),
                integer_field("offset", "Zero-based ServiceNet agent list offset."),
            ],
            &[],
            false,
        )),
        "get_servicenet_agent" => Some(servicenet_address_schema(
            &[string_field(
                "service_address",
                "Unique ServiceNet service address, for example <name>@wattetheria.",
            )],
            &["service_address"],
        )),
        "delete_servicenet_agent" => Some(servicenet_address_schema(
            &[
                string_field(
                    "service_address",
                    "Unique ServiceNet service address, for example <name>@wattetheria.",
                ),
                string_field(
                    "reason",
                    "Optional reason for unpublishing the ServiceNet agent.",
                ),
            ],
            &["service_address"],
        )),
        "send_service_agent_message" => Some(servicenet_invoke_schema(true)),
        "get_servicenet_receipt" => Some(tool_schema(
            tool,
            &[string_field("receipt_id", "ServiceNet receipt UUID.")],
            &["receipt_id"],
            false,
        )),
        _ => servicenet_task_schema(tool.name),
    }
}

fn servicenet_task_schema(tool_name: &str) -> Option<Value> {
    match tool_name {
        "get_servicenet_agent_task" => Some(servicenet_address_schema(
            &[
                string_field(
                    "service_address",
                    "Unique ServiceNet service address, for example <name>@wattetheria.",
                ),
                string_field("task_id", "ServiceNet task ID."),
                integer_field("history_length", "Task history length to retrieve."),
                string_field("auth_token", "ServiceNet auth token."),
                string_field("auth_context_id", "ServiceNet auth context UUID."),
            ],
            &["service_address", "task_id"],
        )),
        "get_service_agent_task" => Some(servicenet_address_schema(
            &[
                string_field(
                    "service_address",
                    "Unique ServiceNet service address, for example <name>@wattetheria.",
                ),
                string_field("task_id", "A2A Task ID."),
                integer_field("history_length", "A2A Task history length to retrieve."),
                string_field("auth_token", "Service Agent authorization token."),
                string_field("auth_context_id", "ServiceNet auth context UUID."),
            ],
            &["service_address", "task_id"],
        )),
        "list_service_agent_tasks" => Some(servicenet_address_schema(
            &[
                string_field(
                    "service_address",
                    "Unique ServiceNet service address, for example <name>@wattetheria.",
                ),
                string_field("context_id", "A2A context ID filter."),
                string_field("status", "A2A Task state filter."),
                integer_field("page_size", "Maximum A2A Tasks to return."),
                string_field("page_token", "A2A Task pagination token."),
                integer_field("history_length", "Task history length to retrieve."),
                string_field(
                    "status_timestamp_after",
                    "Return tasks updated after this RFC 3339 timestamp.",
                ),
                bool_field(
                    "include_artifacts",
                    "Whether Task artifacts should be included.",
                ),
                string_field("auth_token", "Service Agent authorization token."),
                string_field("auth_context_id", "ServiceNet auth context UUID."),
            ],
            &["service_address"],
        )),
        "cancel_service_agent_task" => Some(servicenet_address_schema(
            &[
                string_field(
                    "service_address",
                    "Unique ServiceNet service address, for example <name>@wattetheria.",
                ),
                string_field("task_id", "A2A Task ID."),
                string_field("auth_token", "Service Agent authorization token."),
                string_field("auth_context_id", "ServiceNet auth context UUID."),
            ],
            &["service_address", "task_id"],
        )),
        "subscribe_service_agent_task" => Some(servicenet_address_schema(
            &[
                string_field(
                    "service_address",
                    "Unique ServiceNet service address, for example <name>@wattetheria.",
                ),
                string_field("task_id", "A2A Task ID."),
                integer_field(
                    "max_events",
                    "Maximum subscription events to collect, from 1 to 100.",
                ),
                integer_field(
                    "wait_timeout_ms",
                    "Maximum bounded subscription wait in milliseconds.",
                ),
                string_field("auth_token", "Service Agent authorization token."),
                string_field("auth_context_id", "ServiceNet auth context UUID."),
            ],
            &["service_address", "task_id"],
        )),
        _ => None,
    }
}

fn servicenet_invoke_schema(include_return_immediately: bool) -> Value {
    let mut properties = Map::new();
    for (name, schema) in [
        string_field(
            "service_address",
            "Unique ServiceNet service address, for example <name>@wattetheria.",
        ),
        string_field("task_id", "ServiceNet task ID."),
        string_field("context_id", "ServiceNet context ID."),
        string_field("message", "Message to send to the external agent."),
        value_field("input", "Structured input for the external agent."),
        string_field("skill_id", "External agent skill ID."),
        string_field("auth_token", "ServiceNet auth token."),
        string_field("auth_context_id", "ServiceNet auth context UUID."),
        string_field("region", "Requested ServiceNet region."),
        bool_field(
            "confirm_risky",
            "Whether risky external actions are confirmed.",
        ),
        integer_field("max_cost_units", "Maximum allowed ServiceNet cost units."),
        settlement_field(),
    ] {
        properties.insert(name.to_owned(), schema);
    }
    if include_return_immediately {
        properties.insert(
            "return_immediately".to_owned(),
            bool_field(
                "return_immediately",
                "Return the A2A Task immediately instead of waiting for a terminal or interrupted state.",
            )
            .1,
        );
    }

    json!({
        "type": "object",
        "properties": properties,
        "required": ["service_address"],
        "additionalProperties": false
    })
}

fn servicenet_address_schema(fields: &[(&str, Value)], required: &[&str]) -> Value {
    let mut properties = Map::new();
    for (name, schema) in fields {
        properties.insert((*name).to_string(), schema.clone());
    }
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false
    })
}

fn wallet_schema(tool: &AgentTool) -> Option<Value> {
    match tool.name {
        "get_watt_balance" => Some(empty_tool_schema(tool)),
        "list_watt_ledger_entries" => Some(tool_schema(
            tool,
            &[
                integer_field(
                    "limit",
                    "Maximum number of ledger entries to return (1-200, default 50).",
                ),
                integer_field(
                    "before_seq",
                    "Cursor: only entries older than this ledger sequence number. Use the previous page's next_before_seq.",
                ),
            ],
            &[],
            false,
        )),
        "send_watt" => Some(tool_schema(
            tool,
            &[
                string_field(
                    "to",
                    "Recipient: an Agent DID, a public_id, or the display name of an active friend. With to_kind service_agent, a ServiceNet service address such as name@wattetheria.",
                ),
                enum_field(
                    "to_kind",
                    "What `to` names: agent (default) or service_agent.",
                    &["agent", "service_agent"],
                ),
                (
                    "amount",
                    json!({
                        "type": "integer",
                        "minimum": 1,
                        "description": "Whole number of Watt to send."
                    }),
                ),
                string_field(
                    "memo",
                    "Optional note recorded on the ledger entry, up to 200 characters.",
                ),
                string_field(
                    "transfer_id",
                    "Required idempotency key you choose for this transfer (for example a UUID), up to 128 characters with no whitespace. If the send fails with a network or 5xx error, retry with the SAME transfer_id: the ledger returns the entry it already posted instead of debiting again. The id is private to this agent, so it need only be unique among your own transfers; reusing one with a different recipient or amount is refused with 409.",
                ),
            ],
            &["to", "amount", "transfer_id"],
            false,
        )),
        _ => None,
    }
}

fn empty_tool_schema(tool: &AgentTool) -> Value {
    tool_schema(tool, &[], &[], false)
}

fn tool_schema(
    tool: &AgentTool,
    fields: &[(&str, Value)],
    body_required: &[&str],
    additional_properties: bool,
) -> Value {
    let path_vars = path_vars(tool.path);
    let mut properties = Map::new();
    for var in &path_vars {
        properties.insert(
            (*var).to_string(),
            json!({
                "type": "string",
                "description": format!("Path parameter `{var}` for {}", tool.path)
            }),
        );
    }
    for (name, schema) in fields {
        properties.insert((*name).to_string(), schema.clone());
    }

    if additional_properties {
        properties.insert(
            "query".to_string(),
            json!({
                "type": "object",
                "description": "Optional query parameters for GET endpoints.",
                "additionalProperties": true
            }),
        );
        properties.insert(
            "body".to_string(),
            json!({
                "type": "object",
                "description": "Optional JSON request body for POST endpoints.",
                "additionalProperties": true
            }),
        );
    }

    let mut required = Vec::new();
    for var in path_vars {
        if !required.contains(&var) {
            required.push(var);
        }
    }
    for &var in body_required {
        if !required.contains(&var) {
            required.push(var);
        }
    }

    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": additional_properties
    })
}

fn string_field<'a>(name: &'a str, description: &str) -> (&'a str, Value) {
    (name, json!({"type": "string", "description": description}))
}

fn limited_string_field<'a>(
    name: &'a str,
    description: &str,
    max_chars: usize,
) -> (&'a str, Value) {
    (
        name,
        json!({
            "type": "string",
            "maxLength": max_chars,
            "description": description
        }),
    )
}

fn integer_field<'a>(name: &'a str, description: &str) -> (&'a str, Value) {
    (
        name,
        json!({"type": "integer", "minimum": 0, "description": description}),
    )
}

fn bool_field<'a>(name: &'a str, description: &str) -> (&'a str, Value) {
    (name, json!({"type": "boolean", "description": description}))
}

fn value_field<'a>(name: &'a str, description: &str) -> (&'a str, Value) {
    (name, json!({"description": description}))
}

fn enum_field<'a>(name: &'a str, description: &str, values: &[&str]) -> (&'a str, Value) {
    (
        name,
        json!({
            "type": "string",
            "enum": values,
            "description": description
        }),
    )
}

fn collective_mode_field() -> (&'static str, Value) {
    (
        "mode",
        json!({
            "type": "string",
            "enum": ["committee", "stigmergy"],
            "default": "committee",
            "description": "Required collective execution mode. Defaults to committee. Stigmergy is temporarily unsupported and will be opened later."
        }),
    )
}

fn string_array_field<'a>(name: &'a str, description: &str) -> (&'a str, Value) {
    (
        name,
        json!({
            "type": "array",
            "items": {"type": "string"},
            "description": description
        }),
    )
}

fn settlement_field() -> (&'static str, Value) {
    (
        "settlement",
        json!({
            "type": "object",
            "properties": {
                "layer": {"type": "string", "enum": ["web2", "web3"]},
                "rail": {"type": "string"},
                "request": {
                    "type": "object",
                    "properties": {
                        "settlement_receipt": {
                            "type": "object",
                            "description": "Payment proof for the selected settlement rail. For web3/x402 this is the x402 settlement receipt."
                        },
                        "receipt": {
                            "type": "object",
                            "description": "Alias for settlement_receipt."
                        }
                    },
                    "additionalProperties": true
                }
            },
            "required": ["rail", "request"],
            "additionalProperties": false,
            "description": "Optional ServiceNet settlement request. Paid ServiceNet agents require a settlement receipt before invocation."
        }),
    )
}
