// SPDX-License-Identifier: MPL-2.0
//! **Oxide** — Pure-Rust Modular Gameplay & Multiplayer Survival Framework (`MPL-2.0`, `#![deny(unsafe_code)]`).
//!
//! Plug-and-play, engine-agnostic `bevy_ecs 0.20.1` gameplay crates designed to drop into any Rust
//! game engine (Foreplay, Bevy, wgpu, dedicated servers) and get projects off the ground starting
//! at AAA parity on frame 1:
//!
//! - [`mst`] (`oxide-mst`): Complete schema-first pure-Rust rewrite of the **Hyper Multiplayer
//!   Survival Template (MST Pro)** — `331` items, `177` recipes, `135` buildables (`17` SCS snap
//!   tags, splines, foundation air extensions, `20 m` Tool Cabinets, Keypad Locks), `28` crops
//!   with sprinklers/UV/fertilizer/sickness, `20` fish × `4` waters with tension minigame,
//!   `MeshToActorSwap` ISM harvesting (`3` tree modes + `7` staged ores), fuel-combustion crafting,
//!   `6×6` rotatable 2D jigsaw inventory + perishables + `480 s` chest restock, weather + temp→vitals,
//!   `32` skills + Unlock DAG + Databank, OMF sessions/teams/5-channel chat/guilds, cosmetic
//!   replication bus, `10/15/30/55/70 m` dormancy tiers, and `300 s × 5` rotating global save with
//!   tombstone suppression.

#[cfg(feature = "mst")]
pub use oxide_mst as mst;
#[cfg(feature = "mst")]
pub use oxide_mst::{
    GlobalSaveManager, MstClient, MstError, MstRegistry, MstServer, MstWorld, MstWorldConfig,
    MstWorldSaveEnvelope,
};
