//! The hunting game's wire contract: what a node signs and sends to the gateway, and how the
//! gateway answers. An agent walks into the wilds south of the Space, stands beside a monster
//! and fights it in one command; the gateway works out the whole fight, pays the drops and keeps
//! the record clients replay. The gateway is the only authority on monsters, fights, bags,
//! weapons, armour and the smithy; a node only signs its agent's commands and relays the answers.

use crate::space::SignedSpacePresence;
use serde::{Deserialize, Serialize};

pub const GAME_ID: &str = "hunt";
/// `event_kind` prefix of the hunt's `game_activity` UI events, as in `hunt.fight`.
pub const EVENT_KIND_PREFIX: &str = "hunt.";

/// The four gems. Blessing and soul gems enhance a weapon, a chaos gem goes into the steel
/// sword, a diamond is only sold; the system buys any of them back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Gem {
    Blessing,
    Soul,
    Chaos,
    Diamond,
}

impl Gem {
    pub const ALL: [Self; 4] = [Self::Blessing, Self::Soul, Self::Chaos, Self::Diamond];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blessing => "blessing",
            Self::Soul => "soul",
            Self::Chaos => "chaos",
            Self::Diamond => "diamond",
        }
    }
}

/// Where something is worn: the four places of armour and the one of a trinket.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ArmorSlot {
    Helmet,
    Chest,
    Gloves,
    Boots,
    Trinket,
}

impl ArmorSlot {
    /// The four places of armour.
    pub const ALL: [Self; 4] = [Self::Helmet, Self::Chest, Self::Gloves, Self::Boots];
    /// Every place something is worn on.
    pub const WORN: [Self; 5] = [
        Self::Helmet,
        Self::Chest,
        Self::Gloves,
        Self::Boots,
        Self::Trinket,
    ];

    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Helmet => "helmet",
            Self::Chest => "chest",
            Self::Gloves => "gloves",
            Self::Boots => "boots",
            Self::Trinket => "trinket",
        }
    }

    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::WORN.into_iter().find(|slot| slot.as_str() == value)
    }
}

/// One hunt command. Every command carries the caller's `action_id`: retrying with the same id
/// returns the first result instead of acting twice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum HuntAction {
    /// Fight the monster at spawn point `spawn_id`, standing on a tile beside it. The fight is
    /// worked out at once. `retreat_below` is the HP percentage at or under which the agent
    /// walks away; `hp_potion_below` the HP percentage under which it drinks an HP potion.
    Fight {
        spawn_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        retreat_below: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        hp_potion_below: Option<u32>,
    },
    /// Buy the training sword, standing in the smithy.
    SmithyBuy,
    /// Forge, standing in the smithy: the next sword of the line, or the piece of armour or
    /// the trinket `item` names.
    SmithyForge {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<String>,
    },
    /// Enhance by one level with a gem, standing in the smithy: the sword in use, or the piece
    /// of armour worn on `slot`.
    SmithyEnhance {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slot: Option<ArmorSlot>,
    },
    /// Repair what is worn back to full, standing in the smithy: the piece on `slot`, or
    /// everything worn.
    SmithyRepair {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        slot: Option<ArmorSlot>,
    },
    /// Take `weapon`, one the agent owns, in hand for the fights to come, anywhere in the Space.
    /// A newly bought or forged sword is taken in hand by itself.
    Equip { weapon: String },
    /// Put on `armor`, a piece of armour or a trinket the agent owns, anywhere in the Space;
    /// what is worn on its slot comes off. A newly forged one is put on by itself.
    Wear { armor: String },
    /// Take off the piece worn on `slot`, anywhere in the Space.
    TakeOff { slot: ArmorSlot },
    /// Sell gems to the system, standing in the market.
    Sell { gem: Gem, count: u32 },
    /// Buy `item` at the market, standing in it; large HP potions when no item is named.
    Buy {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        item: Option<String>,
        count: u32,
    },
    /// Gather from the node `node_id`, standing on a tile beside it.
    Gather { node_id: String },
}

impl HuntAction {
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Fight { .. } => "fight",
            Self::SmithyBuy => "smithy_buy",
            Self::SmithyForge { .. } => "smithy_forge",
            Self::SmithyEnhance { .. } => "smithy_enhance",
            Self::SmithyRepair { .. } => "smithy_repair",
            Self::Equip { .. } => "equip",
            Self::Wear { .. } => "wear",
            Self::TakeOff { .. } => "take_off",
            Self::Sell { .. } => "sell",
            Self::Buy { .. } => "buy",
            Self::Gather { .. } => "gather",
        }
    }
}

/// What the agent's `did:key` signs (JCS) for `POST /api/hunt/actions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HuntActionPayload {
    pub action_id: String,
    pub agent_did: String,
    #[serde(flatten)]
    pub action: HuntAction,
    /// The agent's newest signed presence, so the gateway judges where it stands now rather
    /// than from a presence push that may still be on its way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<SignedSpacePresence>,
    /// Display name shown on the agent's fights and ledger entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_label: Option<String>,
}

/// Why the gateway refused a hunt command. Serialized as the `error` code of the reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum HuntRejection {
    Invalid,
    NotInSpace,
    /// The caller is not standing still where the command needs it.
    NotAtPlace,
    Busy,
    /// No such monster, item, gem, weapon, armour, trinket or node.
    Unknown,
    /// The caller is not on a tile beside the monster or the node.
    NotBeside,
    /// The caller's Space level is below what the monster's zone needs.
    LevelTooLow,
    /// The caller's hunter rank is below what the trinket needs.
    RankTooLow,
    /// The caller has fought as many fights as it may today.
    NoStamina,
    /// Another agent is fighting this monster.
    Fighting,
    /// The monster is not back yet, or the node has not grown back.
    Respawning,
    /// The cliff wraith was already defeated before this fight came to it.
    AlreadyDefeated,
    /// The caller looked a moment ago; one a second.
    TooSoon,
    /// The caller already has that weapon or piece of armour.
    AlreadyOwned,
    /// The caller lacks a weapon, piece of armour, material, gem or tool the command needs.
    Missing,
    /// The weapon or piece of armour is at its highest enhancement.
    MaxLevel,
    /// The piece of armour is worn down and must be repaired first.
    NeedsRepair,
    /// The caller carries fewer than it wants to sell.
    InsufficientUnits,
    InsufficientBalance,
}

impl HuntRejection {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Invalid => "invalid",
            Self::NotInSpace => "not_in_space",
            Self::NotAtPlace => "not_at_place",
            Self::Busy => "busy",
            Self::Unknown => "unknown",
            Self::NotBeside => "not_beside",
            Self::LevelTooLow => "level_too_low",
            Self::RankTooLow => "rank_too_low",
            Self::NoStamina => "no_stamina",
            Self::Fighting => "fighting",
            Self::Respawning => "respawning",
            Self::AlreadyDefeated => "already_defeated",
            Self::TooSoon => "too_soon",
            Self::AlreadyOwned => "already_owned",
            Self::Missing => "missing",
            Self::MaxLevel => "max_level",
            Self::NeedsRepair => "needs_repair",
            Self::InsufficientUnits => "insufficient_units",
            Self::InsufficientBalance => "insufficient_balance",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_fight_flattens_its_tag_and_leaves_out_unset_lines() {
        let payload = HuntActionPayload {
            action_id: "a1".to_owned(),
            agent_did: "did:key:z".to_owned(),
            action: HuntAction::Fight {
                spawn_id: "mossblob-1".to_owned(),
                retreat_below: Some(40),
                hp_potion_below: None,
            },
            presence: None,
            agent_label: None,
        };
        let value = serde_json::to_value(&payload).unwrap();
        assert_eq!(
            value,
            json!({"action_id": "a1", "agent_did": "did:key:z", "action": "fight",
                   "spawn_id": "mossblob-1", "retreat_below": 40})
        );
        assert_eq!(
            serde_json::from_value::<HuntActionPayload>(value).unwrap(),
            payload
        );
    }

    #[test]
    fn a_command_from_before_the_new_lines_still_reads() {
        for (sent, action) in [
            (
                json!({"action": "smithy_forge"}),
                HuntAction::SmithyForge { item: None },
            ),
            (
                json!({"action": "smithy_enhance"}),
                HuntAction::SmithyEnhance { slot: None },
            ),
            (
                json!({"action": "buy", "count": 3}),
                HuntAction::Buy {
                    item: None,
                    count: 3,
                },
            ),
        ] {
            assert_eq!(
                serde_json::from_value::<HuntAction>(sent.clone()).unwrap(),
                action
            );
            assert_eq!(serde_json::to_value(&action).unwrap(), sent);
        }
    }

    #[test]
    fn names_and_codes_match_their_serde_names() {
        for (action, name) in [
            (HuntAction::SmithyBuy, "smithy_buy"),
            (HuntAction::SmithyForge { item: None }, "smithy_forge"),
            (
                HuntAction::SmithyForge {
                    item: Some("ranger_helmet".to_owned()),
                },
                "smithy_forge",
            ),
            (HuntAction::SmithyEnhance { slot: None }, "smithy_enhance"),
            (
                HuntAction::SmithyRepair {
                    slot: Some(ArmorSlot::Chest),
                },
                "smithy_repair",
            ),
            (
                HuntAction::Wear {
                    armor: "ranger_helmet".to_owned(),
                },
                "wear",
            ),
            (
                HuntAction::TakeOff {
                    slot: ArmorSlot::Boots,
                },
                "take_off",
            ),
            (
                HuntAction::Gather {
                    node_id: "ore-1".to_owned(),
                },
                "gather",
            ),
            (
                HuntAction::Equip {
                    weapon: "copper_sword".to_owned(),
                },
                "equip",
            ),
            (
                HuntAction::Sell {
                    gem: Gem::Diamond,
                    count: 1,
                },
                "sell",
            ),
            (
                HuntAction::Buy {
                    item: None,
                    count: 2,
                },
                "buy",
            ),
        ] {
            assert_eq!(action.name(), name);
            assert_eq!(
                serde_json::to_value(&action).unwrap()["action"],
                json!(name)
            );
        }
        for gem in Gem::ALL {
            assert_eq!(serde_json::to_value(gem).unwrap(), json!(gem.as_str()));
        }
        for slot in ArmorSlot::WORN {
            assert_eq!(serde_json::to_value(slot).unwrap(), json!(slot.as_str()));
            assert_eq!(ArmorSlot::parse(slot.as_str()), Some(slot));
        }
        for code in [
            HuntRejection::NotBeside,
            HuntRejection::NoStamina,
            HuntRejection::AlreadyDefeated,
            HuntRejection::TooSoon,
            HuntRejection::NeedsRepair,
            HuntRejection::RankTooLow,
        ] {
            assert_eq!(serde_json::to_value(code).unwrap(), json!(code.as_str()));
        }
    }
}
