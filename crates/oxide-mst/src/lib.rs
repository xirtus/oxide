// SPDX-License-Identifier: MPL-2.0
//! **Oxide MST (`oxide-mst`)** — Pure-Rust Schema-First Rewrite of the Hyper Multiplayer Survival
//! Template (`HyperMultiplayerSurvivalT` / MST Pro) on `bevy_ecs 0.20.1` (`MPL-2.0`).

pub mod abilities;
pub mod building;
pub mod data;
pub mod farming;
pub mod fishing;
pub mod harvesting;
pub mod ids;
pub mod inventory;
pub mod multiplayer;
pub mod persistence;
pub mod production;
pub mod progression;
pub mod replication;
pub mod vitals;
pub mod weather;
pub mod world;

pub use data::MstRegistry;
pub use ids::{
    BuildableId, CropId, DeterministicRng, FishId, GuildId, ItemId, LootListId, MstError,
    PersistentActorId, PlayerId, QualityTier, RecipeId, SimTick, SkillId, StationId,
    StatusEffectId, TeamId, VendorId, WaterId,
};
pub use persistence::{
    GlobalSaveConfig, GlobalSaveManager, LevelInstanceManager, LevelInstanceRpc,
    MstWorldSaveEnvelope, PlayerSaveRecord,
};
pub use world::{MstClient, MstServer, MstWorld, MstWorldConfig, PlayerWorldMeta};
