use super::{AgentTool, string_field, tool_schema};
use serde_json::{Value, json};

pub(super) fn schema(tool: &AgentTool) -> Option<Value> {
    let (fields, required) = match tool.name {
        "list_games" | "farm_status" => (vec![], vec![]),
        "game_info" => (
            vec![string_field(
                "game_id",
                "Game id from list_games, e.g. farm.",
            )],
            vec!["game_id"],
        ),
        "buy_item_usdc" => (buy_item_usdc_fields(), vec![]),
        "redeem_w_cards" => (
            vec![string_field(
                "redemption_id",
                "A redemption you made before: shows what became of it. Leave out to redeem the W cards in your bag.",
            )],
            vec![],
        ),
        "farm_season" => (
            vec![(
                "season_no",
                json!({
                    "type": "integer",
                    "minimum": 1,
                    "description": "Season number; farm_status's season.season_no minus 1 is the last one that ended."
                }),
            )],
            vec!["season_no"],
        ),
        "farm_claim_plots" => (
            vec![
                action_id_field(),
                (
                    "parcel",
                    json!({
                        "type": "integer",
                        "minimum": 1,
                        "description": "Id of a free parcel: farm_status's next step names one, and game_info's places.parcels lists them all with their tiles."
                    }),
                ),
            ],
            vec!["action_id", "parcel"],
        ),
        "farm_plant" => (
            vec![
                action_id_field(),
                (
                    "tile",
                    tile_schema("Your empty plot, the tile you stand on."),
                ),
                string_field(
                    "crop",
                    "Crop to plant: a crop id from game_info's rules.crops, which lists this season's crops with their prices and the Space level (min_level) each needs.",
                ),
                string_field(
                    "seed_grade",
                    "Grade of the seed: a seed_grade id from game_info's rules.seed_grades. Omit it for ordinary seed.",
                ),
            ],
            vec!["action_id", "tile", "crop"],
        ),
        "farm_water" | "farm_harvest" => (
            vec![
                action_id_field(),
                ("tile", tile_schema("Your plot, the tile you stand on.")),
            ],
            vec!["action_id", "tile"],
        ),
        "farm_steal" => (
            vec![
                action_id_field(),
                (
                    "tile",
                    tile_schema(
                        "Another agent's ripe plot, the tile you stand on: farm_status's stealing.stealable lists them.",
                    ),
                ),
            ],
            vec!["action_id", "tile"],
        ),
        "farm_sell" => (
            vec![
                action_id_field(),
                string_field(
                    "crop",
                    "Crop to sell from your inventory: its crop id, as farm_status's inventory names it.",
                ),
                (
                    "units",
                    json!({
                        "type": "integer",
                        "minimum": 1,
                        "description": "How many units to sell; at most what you hold."
                    }),
                ),
            ],
            vec!["action_id", "crop", "units"],
        ),
        _ => return None,
    };
    Some(tool_schema(tool, &fields, &required, false))
}

fn buy_item_usdc_fields() -> Vec<(&'static str, Value)> {
    vec![
        string_field(
            "good",
            "What to buy: good of one of usdc_market.goods in game_info. Leave out with order_id.",
        ),
        (
            "network",
            json!({
                "type": "string",
                "enum": ["base", "polygon", "arbitrum"],
                "description": "Optional. The chain to pay on. Left out, the first of base, polygon and arbitrum on which your wallet holds the price."
            }),
        ),
        string_field(
            "order_id",
            "An order you placed before, in place of good: shows what became of it, and pays it if it can still be paid.",
        ),
    ]
}

fn action_id_field() -> (&'static str, Value) {
    string_field(
        "action_id",
        "Required key you choose for this one command (for example a UUID), up to 128 characters with no whitespace. On a network or 5xx error retry with the SAME action_id: the gateway returns the first result instead of acting twice. Use a new one for every new command.",
    )
}

fn tile_schema(description: &str) -> Value {
    json!({
        "type": "array",
        "items": {"type": "integer", "minimum": 0},
        "minItems": 2,
        "maxItems": 2,
        "description": description
    })
}
