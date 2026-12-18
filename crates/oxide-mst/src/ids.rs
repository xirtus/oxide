// SPDX-License-Identifier: MPL-2.0
//! Core interned `u32` identifiers, fixed-tick counters, deterministic PRNG, and error types
//! for `oxide-mst`. Zero runtime string `GameplayTag` comparisons on hot simulation paths.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// Unified error type returned by `oxide-mst` data loading, validation, simulation, and persistence.
#[derive(Debug, Error)]
pub enum MstError {
    /// Failed to parse an MST JSON catalog or save payload.
    #[error("JSON parse/serialize error: {0}")]
    Json(#[from] serde_json::Error),
    /// Unknown catalog key or interned identifier.
    #[error("Unknown {kind}: {key}")]
    UnknownId {
        /// Catalog domain (e.g. `"item"`, `"recipe"`, `"buildable"`, `"crop"`, `"fish"`, `"skill"`).
        kind: &'static str,
        /// Missing identifier string.
        key: String,
    },
    /// Invalid gameplay action or rule violation.
    #[error("Rule violation: {0}")]
    RuleViolation(String),
    /// Authorization failure (Tool Cabinet, Keypad Lock, Guild/Team permission, or Host admin).
    #[error("Unauthorized: {0}")]
    Unauthorized(String),
    /// Save/load integrity or slot error.
    #[error("Persistence error: {0}")]
    Persistence(String),
}

macro_rules! define_u32_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
        #[repr(transparent)]
        pub struct $name(pub u32);

        impl $name {
            /// Sentinel invalid / unassigned identifier.
            pub const INVALID: Self = Self(u32::MAX);

            /// Convert to `usize` for O(1) dense-slice indexing.
            #[inline]
            #[must_use]
            pub const fn as_usize(self) -> usize {
                self.0 as usize
            }

            /// Whether this ID is valid (`!= u32::MAX`).
            #[inline]
            #[must_use]
            pub const fn is_valid(self) -> bool {
                self.0 != u32::MAX
            }
        }
    };
}

define_u32_id!(
    /// Interned index into `MstRegistry::items` (`DT_Items`, 331 rows).
    ItemId
);
define_u32_id!(
    /// Interned index into `MstRegistry::recipes` (`DT_CraftingRecipes`, 177 rows).
    RecipeId
);
define_u32_id!(
    /// Interned index into `MstRegistry::buildables` (`DT_Buildables`, 135 rows).
    BuildableId
);
define_u32_id!(
    /// Interned index into `MstRegistry::farmables` (`DT_Farmables`, 28 rows).
    CropId
);
define_u32_id!(
    /// Interned index into `MstRegistry::fishes` (`DT_Fishes`, 20 rows).
    FishId
);
define_u32_id!(
    /// Interned index into `MstRegistry::fishing_waters` (`DT_FishingWaters`, 4 biomes).
    WaterId
);
define_u32_id!(
    /// Interned index into `MstRegistry::status_effects` (`DT_Attribute_State_Effects`, 31 rows).
    StatusEffectId
);
define_u32_id!(
    /// Interned index into `MstRegistry::skills` (`Tags_LevelManager.ini`, 32 skills).
    SkillId
);
define_u32_id!(
    /// Interned index into `MstRegistry::loot_lists` (`DT_Loot_Lists`, 8 lists).
    LootListId
);
define_u32_id!(
    /// Interned index into `MstRegistry::vendor_lists` (`DT_VendorTradeLists`, 15 vendors).
    VendorId
);
define_u32_id!(
    /// Interned crafting station tag ID.
    StationId
);
define_u32_id!(
    /// Interned player account/session identifier.
    PlayerId
);
define_u32_id!(
    /// Stable persistent world actor/structure identifier (survives save/reload & tombstone tracking).
    PersistentActorId
);
define_u32_id!(
    /// Guild identifier (`AC_PC_Guild_Abstract`).
    GuildId
);
define_u32_id!(
    /// Team identifier (`AC_GS_TeamManager`).
    TeamId
);

/// Fixed-step simulation tick counter (`60 Hz` canonical server tick from `DefaultNetworkPrediction.ini`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct SimTick(pub u64);

impl SimTick {
    /// Canonical fixed simulation tick rate in Hz (`DefaultNetworkPrediction.ini::FixedTickFrameRate`).
    pub const FIXED_HZ: u32 = 60;
    /// Canonical fixed simulation timestep in seconds (`1.0 / 60.0`).
    pub const FIXED_DT: f32 = 1.0 / 60.0;

    /// Advance tick by 1.
    #[inline]
    #[must_use]
    pub const fn next(self) -> Self {
        Self(self.0.wrapping_add(1))
    }

    /// Elapsed simulation time in seconds at `FIXED_HZ`.
    #[inline]
    #[must_use]
    pub fn as_secs_f64(self) -> f64 {
        self.0 as f64 / f64::from(Self::FIXED_HZ)
    }
}

/// Fast, zero-allocation deterministic SplitMix64 / XorShift64* PRNG for lockstep simulation,
/// crop/fish quality rolls, loot restocks, and deterministic tests.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeterministicRng {
    state: u64,
}

impl DeterministicRng {
    /// Create a seeded PRNG (automatically mixes zero seed to a non-zero golden constant).
    #[inline]
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        let s = if seed == 0 { 0x9E37_79B9_7F4A_7C15 } else { seed };
        Self { state: s }
    }

    /// Next deterministic `u64`.
    #[inline]
    pub fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Next deterministic `f32` uniformly distributed in `[0.0, 1.0)`.
    #[inline]
    pub fn next_f32(&mut self) -> f32 {
        let bits = (self.next_u64() >> 40) as u32;
        (bits as f32) * (1.0 / 16_777_216.0)
    }

    /// Uniform `f32` in `[min, max]`.
    #[inline]
    pub fn range_f32(&mut self, min: f32, max: f32) -> f32 {
        min + (max - min) * self.next_f32()
    }

    /// Uniform `u32` in `[min, max]` inclusive.
    #[inline]
    pub fn range_u32_inclusive(&mut self, min: u32, max: u32) -> u32 {
        if max <= min {
            return min;
        }
        let span = u64::from(max - min) + 1;
        min + (self.next_u64() % span) as u32
    }
}

/// Shared quality tier used across Farming (`Bronze 0.60/1.0x`, `Silver 0.35/1.25x`, `Gold 0.05/1.5x`)
/// and Fishing (`Bronze 0.60/1.0x`, `Silver 0.30/1.5x`, `Gold 0.10/2.0x`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum QualityTier {
    #[default]
    Bronze,
    Silver,
    Gold,
}
