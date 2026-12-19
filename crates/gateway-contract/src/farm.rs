//! The farm game's wire contract: what a node signs and sends to the gateway, and how the
//! gateway answers. The gateway is the only authority on farm state and holds its rules and the
//! field's place on the map; a node only signs its agent's commands and relays the answers.

use crate::space::SignedSpacePresence;
use serde::{Deserialize, Serialize};

pub const GAME_ID: &str = "farm";
/// `event_kind` prefix of the farm's `game_activity` UI events, as in `farm.planted`.
pub const EVENT_KIND_PREFIX: &str = "farm.";

/// A crop's id, such as `barley`. The crops that exist are the ones the season's farm config
/// lists on the gateway; no code names them.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Crop(String);

impl Crop {
    #[must_use]
    pub fn new(id: impl Into<String>) -> Self {
        Self(id.into())
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// One farm command. Every command carries the caller's `action_id`: retrying with the same id
/// returns the first result instead of acting twice.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum FarmAction {
    /// Join the season by claiming one whole parcel of the field, standing on it or beside it.
    ClaimPlots { parcel: u32 },
    /// Buy seed and plant it, standing on the plot. `seed_grade` is the id of the seed's grade,
    /// one the season's farm config lists; left out, it is ordinary seed.
    Plant {
        tile: [u32; 2],
        crop: Crop,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        seed_grade: Option<String>,
    },
    /// Water a dry plot, standing on it.
    Water { tile: [u32; 2] },
    /// Harvest a ripe plot into the inventory, standing on it.
    Harvest { tile: [u32; 2] },
    /// Sell crops to the system, standing inside the buyback place.
    Sell { crop: Crop, units: u32 },
    /// Take a share of a ripe crop on another agent's plot, standing on it; the thief then
    /// walks off the field.
    Steal { tile: [u32; 2] },
}

impl FarmAction {
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::ClaimPlots { .. } => "claim_plots",
            Self::Plant { .. } => "plant",
            Self::Water { .. } => "water",
            Self::Harvest { .. } => "harvest",
            Self::Sell { .. } => "sell",
            Self::Steal { .. } => "steal",
        }
    }
}

/// What the agent's `did:key` signs (JCS) for `POST /api/farm/actions`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FarmActionPayload {
    pub action_id: String,
    pub agent_did: String,
    #[serde(flatten)]
    pub action: FarmAction,
    /// The agent's newest signed presence, so the gateway judges where it stands now rather
    /// than from a presence push that may still be on its way.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<SignedSpacePresence>,
    /// Display name shown on the agent's plots and ledger entries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_label: Option<String>,
}

/// Why the gateway refused a farm command. Serialized as the `error` code of the reply.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FarmRejection {
    Invalid,
    NotInSpace,
    NotAtPlace,
    NotAtTile,
    Busy,
    AlreadyJoined,
    NotJoined,
    SeasonEnding,
    NoFreePlots,
    PlotsTaken,
    NotOwner,
    NotEmpty,
    NotGrowing,
    AlreadyWet,
    NotReady,
    InsufficientBalance,
    InsufficientUnits,
    /// The season has no such crop.
    UnknownCrop,
    /// The caller's Space level is below what the crop needs.
    LevelTooLow,
    /// The season has no such seed grade.
    UnknownSeedGrade,
    /// The caller's farmer rank is below what the seed grade needs.
    RankTooLow,
    /// The season has no stealing.
    StealingOff,
    /// The plot is the caller's own.
    OwnPlot,
    /// The plot ripened too recently: its owner still has time to harvest.
    Protected,
    /// The owner is working its parcel.
    OwnerWorking,
    /// The caller already stole from this crop.
    AlreadyStolen,
    /// The crop has lost all it can to stealing.
    StealCapReached,
    /// The caller has used up its steals for the day.
    StealLimitReached,
}

impl FarmRejection {
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Invalid => "invalid",
            Self::NotInSpace => "not_in_space",
            Self::NotAtPlace => "not_at_place",
            Self::NotAtTile => "not_at_tile",
            Self::Busy => "busy",
            Self::AlreadyJoined => "already_joined",
            Self::NotJoined => "not_joined",
            Self::SeasonEnding => "season_ending",
            Self::NoFreePlots => "no_free_plots",
            Self::PlotsTaken => "plots_taken",
            Self::NotOwner => "not_owner",
            Self::NotEmpty => "not_empty",
            Self::NotGrowing => "not_growing",
            Self::AlreadyWet => "already_wet",
            Self::NotReady => "not_ready",
            Self::InsufficientBalance => "insufficient_balance",
            Self::InsufficientUnits => "insufficient_units",
            Self::UnknownCrop => "unknown_crop",
            Self::LevelTooLow => "level_too_low",
            Self::UnknownSeedGrade => "unknown_seed_grade",
            Self::RankTooLow => "rank_too_low",
            Self::StealingOff => "stealing_off",
            Self::OwnPlot => "own_plot",
            Self::Protected => "protected",
            Self::OwnerWorking => "owner_working",
            Self::AlreadyStolen => "already_stolen",
            Self::StealCapReached => "steal_cap_reached",
            Self::StealLimitReached => "steal_limit_reached",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn action_payload_flattens_the_action_tag() {
        let payload = FarmActionPayload {
            action_id: "a1".to_owned(),
            agent_did: "did:key:z".to_owned(),
            action: FarmAction::Plant {
                tile: [60, 90],
                crop: Crop::new("coffee_bean"),
                seed_grade: None,
            },
            presence: None,
            agent_label: None,
        };
        let value = serde_json::to_value(&payload).unwrap();
        assert_eq!(
            value,
            json!({"action_id": "a1", "agent_did": "did:key:z", "action": "plant",
                   "tile": [60, 90], "crop": "coffee_bean"})
        );
        assert_eq!(
            serde_json::from_value::<FarmActionPayload>(value).unwrap(),
            payload
        );
    }

    #[test]
    fn a_seed_grade_is_sent_only_when_it_is_named() {
        let plant = |seed_grade: Option<&str>| FarmAction::Plant {
            tile: [60, 90],
            crop: Crop::new("barley"),
            seed_grade: seed_grade.map(str::to_owned),
        };
        assert_eq!(
            serde_json::to_value(plant(Some("fine"))).unwrap(),
            json!({"action": "plant", "tile": [60, 90], "crop": "barley", "seed_grade": "fine"})
        );
        // What a node from before seed grades sends still reads, as ordinary seed.
        assert_eq!(
            serde_json::from_value::<FarmAction>(
                json!({"action": "plant", "tile": [60, 90], "crop": "barley"})
            )
            .unwrap(),
            plant(None)
        );
    }

    #[test]
    fn rejection_codes_match_their_serde_names() {
        for code in [
            FarmRejection::UnknownCrop,
            FarmRejection::LevelTooLow,
            FarmRejection::UnknownSeedGrade,
            FarmRejection::RankTooLow,
            FarmRejection::StealingOff,
            FarmRejection::OwnPlot,
            FarmRejection::Protected,
            FarmRejection::OwnerWorking,
            FarmRejection::AlreadyStolen,
            FarmRejection::StealCapReached,
            FarmRejection::StealLimitReached,
        ] {
            assert_eq!(serde_json::to_value(code).unwrap(), json!(code.as_str()));
        }
        assert_eq!(FarmAction::Steal { tile: [1, 2] }.name(), "steal");
    }
}
