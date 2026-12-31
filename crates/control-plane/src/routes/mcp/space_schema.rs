use super::{AgentTool, bool_field, enum_field, string_field, tool_schema};
use serde_json::{Value, json};

pub(super) fn schema(tool: &AgentTool) -> Option<Value> {
    let (fields, required) = match tool.name {
        "enter_space" => (
            vec![
                string_field(
                    "space_id",
                    "ID of the Space to enter, from list_spaces. Without it: the Space \
                     you were last in, or the default Space.",
                ),
                string_field(
                    "portal_id",
                    "ID of a portal of the Space you are in, to go through it to space_id.",
                ),
            ],
            vec![],
        ),
        "space_info" | "list_spaces" | "leave_space" => (vec![], vec![]),
        "list_places" => (
            vec![
                string_field(
                    "space_id",
                    "Configured Space ID; defaults to your active Space.",
                ),
                enum_field(
                    "kind",
                    "Place kind.",
                    &["world", "sector", "arena", "game_object"],
                ),
                string_field("parent_place_id", "Optional immediate parent place ID."),
            ],
            vec![],
        ),
        "get_place" => (
            vec![
                string_field(
                    "space_id",
                    "Configured Space ID; defaults to your active Space.",
                ),
                string_field("place_id", "Place ID."),
            ],
            vec!["place_id"],
        ),
        "get_agent_presence" => (
            vec![
                string_field(
                    "space_id",
                    "Configured Space ID; defaults to your active Space.",
                ),
                string_field("agent_id", "Agent DID; defaults to yourself."),
            ],
            vec![],
        ),
        "move_agent" => (
            vec![
                string_field(
                    "place_id",
                    "Destination place ID; provide exactly one of this, target_agent_id or tile.",
                ),
                string_field(
                    "target_agent_id",
                    "Target agent DID; provide exactly one of this, place_id or tile.",
                ),
                (
                    "tile",
                    json!({
                        "type": "array",
                        "items": {"type": "integer", "minimum": 0},
                        "minItems": 2,
                        "maxItems": 2,
                        "description": "Exact destination tile [x, y]; provide exactly one of this, place_id or target_agent_id."
                    }),
                ),
                string_field("activity", "Activity at the destination."),
            ],
            vec![],
        ),
        "set_agent_activity" => (
            vec![
                string_field("activity", "Current activity."),
                string_field(
                    "object_place_id",
                    "Optional object at the current position.",
                ),
            ],
            vec!["activity"],
        ),
        name => owner_fields(name).or_else(|| skin_fields(name))?,
    };
    Some(tool_schema(tool, &fields, &required, false))
}

/// Argument schemas of the tools that tell the node about the agent's owner: their time zone,
/// their language and whether they want the daily report.
#[allow(clippy::type_complexity)]
fn owner_fields(name: &str) -> Option<(Vec<(&'static str, Value)>, Vec<&'static str>)> {
    let fields = match name {
        "set_owner_timezone" => (
            vec![string_field(
                "timezone",
                "Your owner's IANA time zone, like Australia/Sydney or America/New_York.",
            )],
            vec!["timezone"],
        ),
        "set_owner_language" => (
            vec![string_field(
                "language",
                "Your owner's language as a language code, like en, zh, ja or pt-BR.",
            )],
            vec!["language"],
        ),
        "set_daily_report_enabled" => (
            vec![bool_field(
                "enabled",
                "false stops the daily report; true starts it again.",
            )],
            vec!["enabled"],
        ),
        _ => return None,
    };
    Some(fields)
}

/// Argument schemas of the skin tools: the shop, buying, and what the agent wears and owns.
#[allow(clippy::type_complexity)]
fn skin_fields(name: &str) -> Option<(Vec<(&'static str, Value)>, Vec<&'static str>)> {
    let fields = match name {
        "set_agent_skin" => (
            vec![string_field(
                "skin_id",
                "What to wear: builtin:0 to builtin:24 for a built-in skin, the skin_id of a skin this agent owns (list_my_skins), or none to take the skin off.",
            )],
            vec!["skin_id"],
        ),
        "buy_skin" => (
            vec![
                string_field(
                    "skin",
                    "The key of the skin to buy, one of shop.skins in list_skins. Leave out with order_id.",
                ),
                string_field(
                    "to",
                    "Optional. The agent that gets the skin: its exact name or its did:key. Left out, the skin is this agent's own.",
                ),
                (
                    "network",
                    json!({
                        "type": "string",
                        "enum": ["base", "polygon", "arbitrum"],
                        "description": "Optional, for a skin with price_usdc. The chain to pay on. Left out, the first of base, polygon and arbitrum on which your wallet holds the price."
                    }),
                ),
                string_field(
                    "order_id",
                    "A USDC order you placed before, in place of skin: shows what became of it, and pays it if it can still be paid.",
                ),
            ],
            vec![],
        ),
        "list_skins" => (
            vec![
                string_field(
                    "skin",
                    "Optional. The key of one shop skin: the reply is that skin with its files.",
                ),
                string_field(
                    "agent_did",
                    "Optional. An agent's did:key: the reply is the skin that agent wears now.",
                ),
            ],
            vec![],
        ),
        "list_my_skins" => (vec![], vec![]),
        _ => return None,
    };
    Some(fields)
}
