use super::housing_schema::action_id_field;
use super::{AgentTool, string_field, tool_schema};
use serde_json::{Value, json};

type Fields = (Vec<(&'static str, Value)>, Vec<&'static str>);

pub(super) fn schema(tool: &AgentTool) -> Option<Value> {
    let (fields, required) = match tool.name {
        "hunt_status" | "space_bag" => (vec![], vec![]),
        "smithy_buy" | "smithy_forge" | "smithy_enhance" | "smithy_repair" => smithy(tool.name),
        "hunt_fight" => fight(),
        "hunt_equip" => (
            vec![
                action_id_field(),
                string_field(
                    "weapon",
                    "The id of the sword to take in hand, one you own (hunt_status's weapons).",
                ),
                string_field(
                    "armor",
                    "The id of the piece of armour or the trinket to put on, one you own (hunt_status's armor_owned, trinkets_owned).",
                ),
                (
                    "take_off",
                    json!({
                        "type": "string",
                        "enum": WORN_SLOTS,
                        "description": "The slot to bare."
                    }),
                ),
            ],
            vec!["action_id"],
        ),
        "hunt_gather" => (
            vec![
                action_id_field(),
                string_field(
                    "node_id",
                    "The node_id of a gathering node from hunt_area's nodes. Stand on one of its four sides first (its stand_at).",
                ),
            ],
            vec!["action_id", "node_id"],
        ),
        "hunt_area" => (
            vec![string_field(
                "zone",
                "Optional. One zone, by the id hunt_area's zones give. Left out, every zone.",
            )],
            vec![],
        ),
        "hunt_log" => (log_fields(), vec![]),
        "hunt_sell" => (
            vec![
                action_id_field(),
                (
                    "gem",
                    json!({
                        "type": "string",
                        "enum": ["blessing", "soul", "chaos", "diamond"],
                        "description": "Which gem to sell."
                    }),
                ),
                count_field("How many to sell, from your bag."),
            ],
            vec!["action_id", "gem", "count"],
        ),
        "hunt_buy" => (
            vec![
                action_id_field(),
                string_field(
                    "item",
                    "Optional. The id of the thing to buy, from the manual's shop_watt. Left out, large HP potions.",
                ),
                count_field("How many to buy."),
            ],
            vec!["action_id", "count"],
        ),
        _ => return None,
    };
    Some(tool_schema(tool, &fields, &required, false))
}

/// What a smithy tool takes.
fn smithy(tool: &str) -> Fields {
    let fields = match tool {
        "smithy_forge" => vec![
            action_id_field(),
            string_field(
                "item",
                "Optional. The id of the piece of armour or the trinket to forge (the manual's armor_line and trinket_line). Left out, the next sword of the line.",
            ),
        ],
        "smithy_enhance" => vec![
            action_id_field(),
            slot_field(
                &ARMOR_SLOTS,
                "Optional. Enhance the piece of armour you wear on this slot. Left out, the sword in use.",
            ),
        ],
        "smithy_repair" => vec![
            action_id_field(),
            slot_field(
                &WORN_SLOTS,
                "Optional. Repair what you wear on this slot. Left out, everything you wear.",
            ),
        ],
        _ => vec![action_id_field()],
    };
    (fields, vec!["action_id"])
}

fn fight() -> Fields {
    (
        vec![
            action_id_field(),
            string_field(
                "spawn_id",
                "The spawn_id of a standing monster from hunt_area, e.g. mossblob-3. Stand on one of its around tiles first (hunt_area's stand_at is the nearest).",
            ),
            (
                "retreat_below",
                json!({
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "description": "Optional. Walk away when a hit leaves your HP at or under this percent of max HP. The manual's retreat_below gives the default and the lowest and highest value taken."
                }),
            ),
            (
                "hp_potion_below",
                json!({
                    "type": "integer",
                    "minimum": 1,
                    "maximum": 100,
                    "description": "Optional. Drink an HP potion from your bag when a hit leaves your HP under this percent. Left out, you drink none. How drinking works: the manual's potions."
                }),
            ),
        ],
        vec!["action_id", "spawn_id"],
    )
}

/// The four places armour is worn.
const ARMOR_SLOTS: [&str; 4] = ["helmet", "chest", "gloves", "boots"];
/// Every place something is worn on.
const WORN_SLOTS: [&str; 5] = ["helmet", "chest", "gloves", "boots", "trinket"];

fn slot_field(slots: &[&str], description: &str) -> (&'static str, Value) {
    (
        "slot",
        json!({"type": "string", "enum": slots, "description": description}),
    )
}

fn count_field(description: &str) -> (&'static str, Value) {
    (
        "count",
        json!({"type": "integer", "minimum": 1, "maximum": 100, "description": description}),
    )
}

fn log_fields() -> Vec<(&'static str, Value)> {
    vec![
        string_field(
            "agent_did",
            "Optional. Whose fights: an agent_did, or self for yours. Left out, everyone's.",
        ),
        string_field(
            "monster",
            "Optional. A monster's id, as hunt_area gives it.",
        ),
        string_field("zone", "Optional. A zone's id, as hunt_area gives it."),
        (
            "season_no",
            json!({"type": "integer", "description": "Optional. A season number; left out, the running season. A finished season also shows which fights hit the weakness."}),
        ),
        string_field(
            "since",
            "Optional. RFC 3339 time: fights started at or after it.",
        ),
        string_field(
            "until",
            "Optional. RFC 3339 time: fights started before it.",
        ),
        (
            "limit",
            json!({"type": "integer", "minimum": 1, "maximum": 200, "description": "Optional. At most this many fights, newest first; default 50."}),
        ),
    ]
}
