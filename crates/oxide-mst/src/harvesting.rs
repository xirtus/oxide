// SPDX-License-Identifier: MPL-2.0
//! MST Pro harvesting, ISM-to-actor swapping, tree cutting, mineable rocks,
//! interactive foliage / berry picking, and `PDA_Respawn` resource respawning.
//!
//! Data-driven from `crates/oxide-mst/data/harvesting.json` (extracted from
//! `HyperMultiplayerSurvivalT` UE 5.9 Blueprints and DataAssets).

use std::collections::BTreeMap;

use bevy_ecs::prelude::Resource;
use bevy_math::Vec3;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::data::{HARVESTING_JSON, MstRegistry};
use crate::ids::{DeterministicRng, ItemId, MstError, PersistentActorId};

/// Default trunk damage required to fell/destroy a tree (`BP_Treecutting_Master` & `BP_MaterialBased_ChoppableTree_Base`).
pub const TREE_DAMAGE_REQUIRED_DEFAULT: f32 = 100.0;
/// Angular fall velocity cap (`deg/s`) for material-WPO trees (`verified_formulas`).
pub const MATERIAL_TREE_FALL_VEL_CAP_DEG_S: f32 = 60.0;
/// Ground downward trace distance in cm (`verified_formulas`).
pub const MATERIAL_TREE_GROUND_TRACE_CM: f32 = 100.0;
/// Ground velocity check period in seconds (`verified_formulas`).
pub const MATERIAL_TREE_GROUND_TRACE_INTERVAL_S: f32 = 0.025;
/// Instant-breakable tree HP (`BP_InstantBreakableTree_Master`).
pub const INSTANT_TREE_HP: f32 = 1.0;
/// Instant-breakable tree stick spawn roll count (`Amount Of Item Spawn Chances`).
pub const INSTANT_TREE_SPAWN_CHANCES: u32 = 3;
/// Instant-breakable tree stick drop probability (`BP_Pickup_Stick_C`).
pub const INSTANT_TREE_STICK_CHANCE: f32 = 0.8;

/// Default staged rock health (`BP_MineableRock_Staged_Iron` `AC_Actor_Health`).
pub const STAGED_ROCK_DEFAULT_HP: f32 = 500.0;
/// Default staged fracture thresholds (`Stage 1/2/3 threshold factor`).
pub const STAGED_ROCK_DEFAULT_THRESHOLDS: [f32; 3] = [0.7, 0.4, 0.1];
/// Stones/ore spawned per crossed layer in staged rock child configs.
pub const STAGED_ROCK_DEFAULT_STONES_PER_LAYER: u32 = 3;

/// Total interaction sockets on a berry bush (`BP_Interactive_BerryPicking-1`).
pub const BERRY_BUSH_SOCKET_COUNT: usize = 8;
/// Initial spawned berry count across the 8 sockets (`AmountToSpawn = 4`).
pub const BERRY_BUSH_SPAWN_COUNT: usize = 4;

/// Default `PDA_Respawn` respawn timer in seconds.
pub const RESPAWN_DEFAULT_TIME_S: f32 = 240.0;
/// Default `PDA_Respawn` scatter/proximity radius in meters (`1000.0 cm`).
pub const RESPAWN_DEFAULT_RADIUS_M: f32 = 10.0;
/// Default `PDA_Respawn` max inactivity override in seconds.
pub const RESPAWN_DEFAULT_MAX_INACTIVITY_S: f32 = 480.0;

// ---------------------------------------------------------------------------
// MeshToActorSwapSystem (F_RepNotify_AddOrRemove_ISM)
// ---------------------------------------------------------------------------

/// Unique identifier for one Instanced Static Mesh (ISM) instance in a foliage/world group.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct IsmInstanceKey {
    pub mesh_group_id: u32,
    pub instance_index: u32,
}

/// Replicated ISM add/remove delta (`F_RepNotify_AddOrRemove_ISM`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct IsmSwapDelta {
    pub key: IsmInstanceKey,
    pub removed: bool,
    pub world_pos: Vec3,
    pub rep_seq: u64,
}

/// Registered ISM foliage/resource entry awaiting server hit-to-actor swap.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IsmInstanceEntry {
    pub key: IsmInstanceKey,
    pub world_pos: Vec3,
    pub removed: bool,
    pub actor_id: Option<PersistentActorId>,
}

mod ism_key_map {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::IsmInstanceKey;

    pub fn serialize<S, V>(map: &BTreeMap<IsmInstanceKey, V>, s: S) -> Result<S::Ok, S::Error>
    where
        S: Serializer,
        V: Serialize,
    {
        let entries: Vec<(&IsmInstanceKey, &V)> = map.iter().collect();
        entries.serialize(s)
    }

    pub fn deserialize<'de, D, V>(d: D) -> Result<BTreeMap<IsmInstanceKey, V>, D::Error>
    where
        D: Deserializer<'de>,
        V: Deserialize<'de>,
    {
        let entries = Vec::<(IsmInstanceKey, V)>::deserialize(d)?;
        Ok(entries.into_iter().collect())
    }
}

/// Server-authoritative `AC_CH_MeshToActorSwapper_Abstract` / `BP_ISM_Proxy_Manager_Abstract` tracker.
///
/// Atomically removes an ISM instance on first valid hit, records `IsmSwapDelta` in a monotonic
/// replication log (`rep_seq`), binds it to a live `PersistentActorId`, and restores the ISM
/// instance when `RespawnActorManager` resets the node.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct MeshToActorSwapSystem {
    #[serde(with = "ism_key_map")]
    pub instances: BTreeMap<IsmInstanceKey, IsmInstanceEntry>,
    #[serde(with = "ism_key_map")]
    pub swapped_actors: BTreeMap<IsmInstanceKey, PersistentActorId>,
    pub delta_log: Vec<IsmSwapDelta>,
    pub next_rep_seq: u64,
}

impl MeshToActorSwapSystem {
    /// Create an empty ISM swap tracker.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Pre-register an ISM instance at `world_pos`.
    pub fn register_instance(&mut self, key: IsmInstanceKey, world_pos: Vec3) {
        self.instances.insert(
            key,
            IsmInstanceEntry {
                key,
                world_pos,
                removed: false,
                actor_id: None,
            },
        );
    }

    /// Whether an ISM instance has already been removed/swapped to a live actor.
    #[must_use]
    pub fn is_removed(&self, key: IsmInstanceKey) -> bool {
        self.instances
            .get(&key)
            .is_some_and(|entry| entry.removed)
            || self.swapped_actors.contains_key(&key)
    }

    /// Atomically remove an ISM instance, record [`IsmSwapDelta`], and bind `actor_id`.
    ///
    /// Rejects duplicate swap attempts while the instance is already removed/swapped so two
    /// simultaneous hits cannot spawn duplicate harvestable actors.
    pub fn try_swap_ism_to_actor(
        &mut self,
        key: IsmInstanceKey,
        world_pos: Vec3,
        actor_id: PersistentActorId,
    ) -> Result<IsmSwapDelta, MstError> {
        if self.is_removed(key) {
            return Err(MstError::RuleViolation(format!(
                "ISM instance ({}, {}) is already swapped/removed",
                key.mesh_group_id, key.instance_index
            )));
        }
        self.next_rep_seq = self.next_rep_seq.wrapping_add(1);
        let delta = IsmSwapDelta {
            key,
            removed: true,
            world_pos,
            rep_seq: self.next_rep_seq,
        };
        self.instances.insert(
            key,
            IsmInstanceEntry {
                key,
                world_pos,
                removed: true,
                actor_id: Some(actor_id),
            },
        );
        self.swapped_actors.insert(key, actor_id);
        self.delta_log.push(delta);
        Ok(delta)
    }

    /// Restore an ISM instance (`removed = false`), clearing any bound actor and emitting a delta.
    pub fn restore_ism(
        &mut self,
        key: IsmInstanceKey,
        world_pos: Vec3,
    ) -> Result<IsmSwapDelta, MstError> {
        if !self.is_removed(key) && !self.instances.contains_key(&key) {
            return Err(MstError::RuleViolation(format!(
                "ISM instance ({}, {}) is unknown",
                key.mesh_group_id, key.instance_index
            )));
        }
        self.next_rep_seq = self.next_rep_seq.wrapping_add(1);
        let delta = IsmSwapDelta {
            key,
            removed: false,
            world_pos,
            rep_seq: self.next_rep_seq,
        };
        self.swapped_actors.remove(&key);
        self.instances.insert(
            key,
            IsmInstanceEntry {
                key,
                world_pos,
                removed: false,
                actor_id: None,
            },
        );
        self.delta_log.push(delta);
        Ok(delta)
    }

    /// Fetch all deltas strictly newer than `last_rep_seq`.
    #[must_use]
    pub fn deltas_since(&self, last_rep_seq: u64) -> Vec<IsmSwapDelta> {
        self.delta_log
            .iter()
            .copied()
            .filter(|d| d.rep_seq > last_rep_seq)
            .collect()
    }
}

// ---------------------------------------------------------------------------
// Shared Loot Drop & Tool Tag Helpers
// ---------------------------------------------------------------------------

/// Item drop emitted when a tree, rock, berry bush, or foliage pickup is harvested.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarvestDrop {
    pub item_row: String,
    pub item: ItemId,
    pub amount: u32,
    pub actor_class: Option<String>,
}

fn resolve_drop(
    row_name: &str,
    amount: u32,
    actor_class: Option<String>,
    registry: &MstRegistry,
) -> HarvestDrop {
    HarvestDrop {
        item_row: row_name.to_string(),
        item: registry.item_id(row_name).unwrap_or(ItemId::INVALID),
        amount,
        actor_class,
    }
}

fn tag_matches_prefix(tool_tag: &str, prefix: &str) -> bool {
    if tool_tag.eq_ignore_ascii_case(prefix) {
        return true;
    }
    if tool_tag.len() > prefix.len()
        && tool_tag[..prefix.len()].eq_ignore_ascii_case(prefix)
        && tool_tag.as_bytes()[prefix.len()] == b'.'
    {
        return true;
    }
    // Accept exact leaf matches like "Hatchet", "Stone_Hatchet", "Flint", "Pickaxe", "PowerBuilder".
    let leaf = prefix.rsplit('.').next().unwrap_or(prefix);
    let tool_leaf = tool_tag.rsplit('.').next().unwrap_or(tool_tag);
    tool_leaf.eq_ignore_ascii_case(leaf)
        || (leaf.eq_ignore_ascii_case("Hatchet")
            && tool_leaf.to_ascii_lowercase().ends_with("hatchet")
            && !tool_leaf.eq_ignore_ascii_case("Legend_Dual_Hatchet"))
        || (leaf.eq_ignore_ascii_case("Pickaxe")
            && tool_leaf.to_ascii_lowercase().ends_with("pickaxe"))
}

fn is_melee_short_alias(tool_tag: &str) -> bool {
    let lower = tool_tag.to_ascii_lowercase();
    lower == "melee"
        || lower.ends_with("hatchet")
        || lower.ends_with("pickaxe")
        || lower.ends_with("sword")
        || lower.ends_with("dagger")
        || lower.ends_with("spear")
}

// ---------------------------------------------------------------------------
// TreeCutting (3 Modes + 19 Decoded Species Loot Maps)
// ---------------------------------------------------------------------------

/// Tree harvesting mode matching MST's 3 `TreeCutting` blueprint hierarchies.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum TreeMode {
    Chaos {
        mass_required: f32,
        force_mult: f32,
        log_spawn_delay_s: f32,
    },
    MaterialOffset {
        mask_height_cm: f32,
        fall_vel_deg_s: f32,
    },
    InstantBreakable,
}

impl TreeMode {
    /// Validate whether `tool_tag` can inflict damage on this tree mode.
    #[must_use]
    pub fn accepts_tool_tag(&self, tool_tag: &str) -> bool {
        match self {
            Self::Chaos { .. } => {
                tag_matches_prefix(tool_tag, "Items.Equipment.Melee.Hatchet")
                    || tag_matches_prefix(
                        tool_tag,
                        "Items.Equipment.Melee.Dual Heavy Melee.Legend_Dual_Hatchet",
                    )
                    || tag_matches_prefix(tool_tag, "Items.Equipment.Tool.PowerBuilder")
            }
            Self::MaterialOffset { .. } => {
                tag_matches_prefix(tool_tag, "Items.Equipment.Melee.Hatchet")
                    || tag_matches_prefix(
                        tool_tag,
                        "Items.Equipment.Melee.Dual Heavy Melee.Legend_Dual_Hatchet",
                    )
                    || tag_matches_prefix(tool_tag, "Items.Equipment.Tool.PowerBuilder")
                    || tag_matches_prefix(tool_tag, "Items.Resource.Organic Resource.Flint")
            }
            Self::InstantBreakable => {
                tag_matches_prefix(tool_tag, "Items.Equipment.Melee")
                    || tag_matches_prefix(tool_tag, "Items.Resource.Organic Resource.Flint")
                    || is_melee_short_alias(tool_tag)
            }
        }
    }

    /// Validate whether an inventory item (`ItemId`) can inflict damage on this tree mode.
    #[must_use]
    pub fn accepts_item(&self, item_id: ItemId, registry: &MstRegistry) -> bool {
        let Some(item) = registry.item(item_id) else {
            return false;
        };
        self.accepts_tool_tag(&item.row_name)
            || item.tags.iter().any(|t| self.accepts_tool_tag(t))
    }
}

/// Lifecycle phase of a choppable tree.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TreePhase {
    #[default]
    Standing,
    Falling,
    Destroyed,
}

/// One decoded container-removal loot map entry from `harvesting.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DecodedTreeLootMap {
    pub key: String,
    pub entries: Vec<(String, f32)>,
    pub removed: Vec<String>,
}

/// Configuration for one of MST's tree species (`6` Chaos + `13` Material + `3` Instant).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TreeSpeciesConfig {
    pub name: String,
    pub asset_path: String,
    pub mode: TreeMode,
    pub damage_required: f32,
    pub log_count: u32,
    pub log_chance: f32,
    pub species_log_class: Option<String>,
    pub stick_chances: u32,
    pub stick_chance: f32,
    pub edge_falloff: f32,
    pub impulse_factor: f32,
}

/// Result returned from hitting a tree.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct TreeHitOutcome {
    pub phase: TreePhase,
    pub remaining_trunk_hp: f32,
    pub chopped_mass: f32,
    pub felled_this_hit: bool,
    pub destroyed_this_hit: bool,
    pub drops: Vec<HarvestDrop>,
}

/// Live server-side choppable tree instance.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TreeCutting {
    pub id: PersistentActorId,
    pub ism_key: Option<IsmInstanceKey>,
    pub species_name: String,
    pub species_log_class: Option<String>,
    pub mode: TreeMode,
    pub phase: TreePhase,
    pub position: Vec3,
    pub damage_required: f32,
    pub trunk_hp: f32,
    pub chopped_mass: f32,
    pub log_count: u32,
    pub log_chance: f32,
    pub stick_chances: u32,
    pub stick_chance: f32,
    pub fall_elapsed_s: f32,
    pub fall_angle_deg: f32,
    pub loot_emitted: bool,
    pub respawn_preset: RespawnPreset,
}

impl TreeCutting {
    /// Exact Chaos tree/rock damage multiplier from `harvesting.json::verified_formulas`.
    #[inline]
    #[must_use]
    pub fn chaos_break_multiplier(damage: f32) -> f32 {
        (damage * 0.1) + 1.0
    }

    /// Construct a [`TreeCutting`] node from a parsed [`TreeSpeciesConfig`].
    #[must_use]
    pub fn from_config(
        id: PersistentActorId,
        ism_key: Option<IsmInstanceKey>,
        position: Vec3,
        cfg: &TreeSpeciesConfig,
        respawn_preset: RespawnPreset,
    ) -> Self {
        Self {
            id,
            ism_key,
            species_name: cfg.name.clone(),
            species_log_class: cfg.species_log_class.clone(),
            mode: cfg.mode,
            phase: TreePhase::Standing,
            position,
            damage_required: cfg.damage_required,
            trunk_hp: cfg.damage_required,
            chopped_mass: 0.0,
            log_count: cfg.log_count,
            log_chance: cfg.log_chance,
            stick_chances: cfg.stick_chances,
            stick_chance: cfg.stick_chance,
            fall_elapsed_s: 0.0,
            fall_angle_deg: 0.0,
            loot_emitted: false,
            respawn_preset,
        }
    }

    /// Apply a melee/tool hit using an [`ItemId`] resolved from `MstRegistry`.
    pub fn apply_hit_item(
        &mut self,
        tool_item: ItemId,
        damage: f32,
        rng: &mut DeterministicRng,
        registry: &MstRegistry,
    ) -> Result<TreeHitOutcome, MstError> {
        let item = registry.item(tool_item).ok_or_else(|| MstError::UnknownId {
            kind: "item",
            key: tool_item.0.to_string(),
        })?;
        let tag = item
            .tags
            .iter()
            .find(|t| self.mode.accepts_tool_tag(t))
            .map(String::as_str)
            .unwrap_or(&item.row_name);
        self.apply_hit(tag, damage, rng, registry)
    }

    /// Apply a melee/tool hit with `tool_tag` and raw `damage`.
    pub fn apply_hit(
        &mut self,
        tool_tag: &str,
        damage: f32,
        rng: &mut DeterministicRng,
        registry: &MstRegistry,
    ) -> Result<TreeHitOutcome, MstError> {
        if damage <= 0.0 || !damage.is_finite() {
            return Err(MstError::RuleViolation(
                "Tree hit damage must be positive and finite".to_string(),
            ));
        }
        if self.phase == TreePhase::Destroyed {
            return Err(MstError::RuleViolation(format!(
                "Tree {} ({}) is already destroyed",
                self.id.0, self.species_name
            )));
        }
        if !self.mode.accepts_tool_tag(tool_tag) {
            return Err(MstError::RuleViolation(format!(
                "Tool '{tool_tag}' cannot damage tree '{}' ({:?})",
                self.species_name, self.mode
            )));
        }

        let mut outcome = TreeHitOutcome {
            phase: self.phase,
            remaining_trunk_hp: self.trunk_hp,
            chopped_mass: self.chopped_mass,
            felled_this_hit: false,
            destroyed_this_hit: false,
            drops: Vec::new(),
        };

        match self.mode {
            TreeMode::Chaos {
                mass_required,
                force_mult,
                log_spawn_delay_s,
            } => {
                if self.phase == TreePhase::Standing {
                    let mult = Self::chaos_break_multiplier(damage);
                    self.chopped_mass += damage * mult * force_mult;
                    self.trunk_hp = (self.trunk_hp - damage).max(0.0);
                    if self.chopped_mass >= mass_required {
                        self.phase = TreePhase::Falling;
                        self.fall_elapsed_s = 0.0;
                        outcome.felled_this_hit = true;
                        if log_spawn_delay_s <= 0.0 {
                            self.finish_destruction(&mut outcome.drops, rng, registry);
                            outcome.destroyed_this_hit = true;
                        } else {
                            // Fallen trunk starts with fresh trunk HP if player chops it before delay.
                            self.trunk_hp = self.damage_required;
                        }
                    }
                } else if self.phase == TreePhase::Falling {
                    self.trunk_hp = (self.trunk_hp - damage).max(0.0);
                    if self.trunk_hp <= 0.0 {
                        self.finish_destruction(&mut outcome.drops, rng, registry);
                        outcome.destroyed_this_hit = true;
                    }
                }
            }
            TreeMode::MaterialOffset { .. } => {
                if self.phase == TreePhase::Standing {
                    self.trunk_hp = (self.trunk_hp - damage).max(0.0);
                    if self.trunk_hp <= 0.0 {
                        self.phase = TreePhase::Falling;
                        self.fall_elapsed_s = 0.0;
                        self.fall_angle_deg = 0.0;
                        self.trunk_hp = self.damage_required;
                        outcome.felled_this_hit = true;
                    }
                } else if self.phase == TreePhase::Falling {
                    self.trunk_hp = (self.trunk_hp - damage).max(0.0);
                    if self.trunk_hp <= 0.0 {
                        self.finish_destruction(&mut outcome.drops, rng, registry);
                        outcome.destroyed_this_hit = true;
                    }
                }
            }
            TreeMode::InstantBreakable => {
                self.trunk_hp = (self.trunk_hp - damage).max(0.0);
                if self.trunk_hp <= 0.0 {
                    outcome.felled_this_hit = true;
                    self.finish_destruction(&mut outcome.drops, rng, registry);
                    outcome.destroyed_this_hit = true;
                }
            }
        }

        outcome.phase = self.phase;
        outcome.remaining_trunk_hp = self.trunk_hp;
        outcome.chopped_mass = self.chopped_mass;
        Ok(outcome)
    }

    /// Advance falling tree animation/timers and emit trunk loot once the fallen tree breaks.
    pub fn tick(
        &mut self,
        dt_s: f32,
        rng: &mut DeterministicRng,
        registry: &MstRegistry,
    ) -> Vec<HarvestDrop> {
        if self.phase != TreePhase::Falling || dt_s < 0.0 {
            return Vec::new();
        }
        let mut drops = Vec::new();
        self.fall_elapsed_s += dt_s;
        match self.mode {
            TreeMode::Chaos {
                log_spawn_delay_s, ..
            } => {
                if self.fall_elapsed_s >= log_spawn_delay_s {
                    self.finish_destruction(&mut drops, rng, registry);
                }
            }
            TreeMode::MaterialOffset { fall_vel_deg_s, .. } => {
                let effective_vel = fall_vel_deg_s.clamp(0.1, MATERIAL_TREE_FALL_VEL_CAP_DEG_S);
                self.fall_angle_deg = (self.fall_angle_deg + effective_vel * dt_s).min(90.0);
                if self.fall_angle_deg >= 90.0 {
                    self.finish_destruction(&mut drops, rng, registry);
                }
            }
            TreeMode::InstantBreakable => {
                self.finish_destruction(&mut drops, rng, registry);
            }
        }
        drops
    }

    fn finish_destruction(
        &mut self,
        out_drops: &mut Vec<HarvestDrop>,
        rng: &mut DeterministicRng,
        registry: &MstRegistry,
    ) {
        self.phase = TreePhase::Destroyed;
        if self.loot_emitted {
            return;
        }
        self.loot_emitted = true;

        let mut logs_rolled = 0_u32;
        for _ in 0..self.log_count {
            if self.log_chance >= 1.0 || rng.next_f32() < self.log_chance {
                logs_rolled += 1;
            }
        }
        if logs_rolled > 0 {
            out_drops.push(resolve_drop(
                "Wooden_Log",
                logs_rolled,
                self.species_log_class.clone(),
                registry,
            ));
        }

        let mut sticks_rolled = 0_u32;
        for _ in 0..self.stick_chances {
            if self.stick_chance > 0.0
                && (self.stick_chance >= 1.0 || rng.next_f32() < self.stick_chance)
            {
                sticks_rolled += 1;
            }
        }
        if sticks_rolled > 0 {
            out_drops.push(resolve_drop(
                "Stick",
                sticks_rolled,
                Some("BP_Pickup_Stick_C".to_string()),
                registry,
            ));
        }
    }
}

// ---------------------------------------------------------------------------
// MineableRocks (2 Modes × 7 Ores)
// ---------------------------------------------------------------------------

/// The 7 MST ore/stone deposit types.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum OreKind {
    Coal,
    Copper,
    Gold,
    Iron,
    Silver,
    Stone,
    Uranium,
}

impl OreKind {
    /// All 7 MST ore variants in deterministic catalog order.
    pub const ALL: [Self; 7] = [
        Self::Coal,
        Self::Copper,
        Self::Gold,
        Self::Iron,
        Self::Silver,
        Self::Stone,
        Self::Uranium,
    ];

    /// Exact `DT_Items` row name yielded by this ore deposit.
    #[must_use]
    pub const fn item_row(self) -> &'static str {
        match self {
            Self::Coal => "Coal_Ore",
            Self::Copper => "Copper_Ore",
            Self::Gold => "Gold_Ore",
            Self::Iron => "Iron_Ore",
            Self::Silver => "Silver_Ore",
            Self::Stone => "Stone",
            Self::Uranium => "Uranium_Ore",
        }
    }

    /// Short suffix used in `BP_StoneCutting_Config_*` and `BP_MineableRock_Staged_*`.
    #[must_use]
    pub const fn config_suffix(self) -> &'static str {
        match self {
            Self::Coal => "Coal",
            Self::Copper => "Copper",
            Self::Gold => "Gold",
            Self::Iron => "Iron",
            Self::Silver => "Silver",
            Self::Stone => "Stone",
            Self::Uranium => "Uranium",
        }
    }
}

/// Mining mode matching MST's Chaos and Staged rock blueprints.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum RockMode {
    Chaos {
        mass_required: f32,
        ore_count: u32,
        force_mult: f32,
    },
    Staged {
        stage_thresholds: [f32; 3],
        stones_per_layer: u32,
        triggered_stages: u8,
    },
}

/// Parsed configuration for a rock deposit (`7` Chaos + `7` Staged configs).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RockConfig {
    pub ore: OreKind,
    pub mode: RockMode,
    pub max_hp: f32,
    pub respawn_preset: RespawnPreset,
}

/// Result returned when hitting a mineable rock with a pickaxe.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RockHitOutcome {
    pub remaining_hp: f32,
    pub chopped_mass: f32,
    pub triggered_stages: u8,
    pub destroyed_this_hit: bool,
    pub drops: Vec<HarvestDrop>,
}

/// Live server-side mineable rock actor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MineableRock {
    pub id: PersistentActorId,
    pub ism_key: Option<IsmInstanceKey>,
    pub ore: OreKind,
    pub mode: RockMode,
    pub position: Vec3,
    pub max_hp: f32,
    pub current_hp: f32,
    pub chopped_mass: f32,
    pub destroyed: bool,
    pub respawn_preset: RespawnPreset,
}

impl MineableRock {
    /// Whether `tool_tag` is an accepted pickaxe (`Items.Equipment.Melee.Pickaxe`).
    #[must_use]
    pub fn accepts_tool_tag(tool_tag: &str) -> bool {
        tag_matches_prefix(tool_tag, "Items.Equipment.Melee.Pickaxe")
    }

    /// Whether an inventory item (`ItemId`) is an accepted pickaxe.
    #[must_use]
    pub fn accepts_item(item_id: ItemId, registry: &MstRegistry) -> bool {
        let Some(item) = registry.item(item_id) else {
            return false;
        };
        Self::accepts_tool_tag(&item.row_name)
            || item.tags.iter().any(|t| Self::accepts_tool_tag(t))
    }

    /// Construct a rock instance from a [`RockConfig`].
    #[must_use]
    pub fn from_config(
        id: PersistentActorId,
        ism_key: Option<IsmInstanceKey>,
        position: Vec3,
        cfg: &RockConfig,
    ) -> Self {
        Self {
            id,
            ism_key,
            ore: cfg.ore,
            mode: cfg.mode,
            position,
            max_hp: cfg.max_hp,
            current_hp: cfg.max_hp,
            chopped_mass: 0.0,
            destroyed: false,
            respawn_preset: cfg.respawn_preset,
        }
    }

    /// Apply pickaxe damage using an [`ItemId`] resolved from `MstRegistry`.
    pub fn apply_hit_item(
        &mut self,
        tool_item: ItemId,
        damage: f32,
        registry: &MstRegistry,
    ) -> Result<RockHitOutcome, MstError> {
        let item = registry.item(tool_item).ok_or_else(|| MstError::UnknownId {
            kind: "item",
            key: tool_item.0.to_string(),
        })?;
        let tag = item
            .tags
            .iter()
            .find(|t| Self::accepts_tool_tag(t))
            .map(String::as_str)
            .unwrap_or(&item.row_name);
        self.apply_hit(tag, damage, registry)
    }

    /// Apply pickaxe damage and emit staged or Chaos ore drops deterministically.
    pub fn apply_hit(
        &mut self,
        tool_tag: &str,
        damage: f32,
        registry: &MstRegistry,
    ) -> Result<RockHitOutcome, MstError> {
        if damage <= 0.0 || !damage.is_finite() {
            return Err(MstError::RuleViolation(
                "Rock hit damage must be positive and finite".to_string(),
            ));
        }
        if self.destroyed {
            return Err(MstError::RuleViolation(format!(
                "Rock {} ({:?}) is already depleted",
                self.id.0, self.ore
            )));
        }
        if !Self::accepts_tool_tag(tool_tag) {
            return Err(MstError::RuleViolation(format!(
                "Tool '{tool_tag}' cannot mine {:?} rock (requires Pickaxe)",
                self.ore
            )));
        }

        let mut drops = Vec::new();
        let ore_row = self.ore.item_row();

        match &mut self.mode {
            RockMode::Staged {
                stage_thresholds,
                stones_per_layer,
                triggered_stages,
            } => {
                self.current_hp = (self.current_hp - damage).max(0.0);
                let hp_ratio = if self.max_hp > 0.0 {
                    self.current_hp / self.max_hp
                } else {
                    0.0
                };
                while (*triggered_stages as usize) < stage_thresholds.len() {
                    let idx = *triggered_stages as usize;
                    if hp_ratio <= stage_thresholds[idx] + 1e-6 {
                        *triggered_stages += 1;
                        if *stones_per_layer > 0 {
                            drops.push(resolve_drop(ore_row, *stones_per_layer, None, registry));
                        }
                    } else {
                        break;
                    }
                }
                if self.current_hp <= 0.0 {
                    self.destroyed = true;
                }
            }
            RockMode::Chaos {
                mass_required,
                ore_count,
                force_mult,
            } => {
                let mult = TreeCutting::chaos_break_multiplier(damage);
                self.chopped_mass += damage * mult * *force_mult;
                self.current_hp = (self.current_hp - damage).max(0.0);
                if self.chopped_mass >= *mass_required {
                    self.destroyed = true;
                    if *ore_count > 0 {
                        drops.push(resolve_drop(ore_row, *ore_count, None, registry));
                    }
                }
            }
        }

        let triggered = match self.mode {
            RockMode::Staged {
                triggered_stages, ..
            } => triggered_stages,
            RockMode::Chaos { .. } => 0,
        };

        Ok(RockHitOutcome {
            remaining_hp: self.current_hp,
            chopped_mass: self.chopped_mass,
            triggered_stages: triggered,
            destroyed_this_hit: self.destroyed,
            drops,
        })
    }
}

// ---------------------------------------------------------------------------
// InteractiveFoliage & Berry Picking
// ---------------------------------------------------------------------------

/// The 5 MST berry bush colors (`DT_Items` rows).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum BerryColor {
    Black,
    Blue,
    Purple,
    Red,
    Yellow,
}

impl BerryColor {
    /// All 5 berry color variants.
    pub const ALL: [Self; 5] = [
        Self::Black,
        Self::Blue,
        Self::Purple,
        Self::Red,
        Self::Yellow,
    ];

    /// Exact `DT_Items` row name yielded by this berry bush.
    #[must_use]
    pub const fn item_row(self) -> &'static str {
        match self {
            Self::Black => "Blackberry",
            Self::Blue => "Blueberry",
            Self::Purple => "Purpleberry",
            Self::Red => "Redberry",
            Self::Yellow => "Yellowberry",
        }
    }
}

/// Interactive berry bush with `8` sockets and `4` initially spawned berries.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BerryBush {
    pub id: PersistentActorId,
    pub ism_key: Option<IsmInstanceKey>,
    pub color: BerryColor,
    pub position: Vec3,
    pub sockets: [bool; BERRY_BUSH_SOCKET_COUNT],
    pub respawn_preset: RespawnPreset,
}

impl BerryBush {
    /// Create a berry bush with `4` of `8` sockets populated deterministically via `rng`.
    #[must_use]
    pub fn new(
        id: PersistentActorId,
        ism_key: Option<IsmInstanceKey>,
        color: BerryColor,
        position: Vec3,
        respawn_preset: RespawnPreset,
        rng: &mut DeterministicRng,
    ) -> Self {
        let mut bush = Self {
            id,
            ism_key,
            color,
            position,
            sockets: [false; BERRY_BUSH_SOCKET_COUNT],
            respawn_preset,
        };
        bush.refill(rng);
        bush
    }

    /// Number of unplucked berries remaining (`0..=8`).
    #[must_use]
    pub fn active_berries(&self) -> u32 {
        self.sockets.iter().filter(|&&has| has).count() as u32
    }

    /// Populate `4` unique random sockets out of `8`.
    pub fn refill(&mut self, rng: &mut DeterministicRng) {
        self.sockets = [false; BERRY_BUSH_SOCKET_COUNT];
        let mut indices = [0_usize, 1, 2, 3, 4, 5, 6, 7];
        for i in (1..indices.len()).rev() {
            let j = rng.range_u32_inclusive(0, i as u32) as usize;
            indices.swap(i, j);
        }
        for &idx in &indices[..BERRY_BUSH_SPAWN_COUNT] {
            self.sockets[idx] = true;
        }
    }

    /// Pluck one berry from `socket_index` (or the first active socket when `None`).
    pub fn pluck(
        &mut self,
        socket_index: Option<usize>,
        registry: &MstRegistry,
    ) -> Result<HarvestDrop, MstError> {
        let idx = match socket_index {
            Some(i) => {
                if i >= BERRY_BUSH_SOCKET_COUNT {
                    return Err(MstError::RuleViolation(format!(
                        "Berry socket index {i} out of bounds (0..{BERRY_BUSH_SOCKET_COUNT})"
                    )));
                }
                if !self.sockets[i] {
                    return Err(MstError::RuleViolation(format!(
                        "Berry socket {i} on bush {} is empty",
                        self.id.0
                    )));
                }
                i
            }
            None => self.sockets.iter().position(|&b| b).ok_or_else(|| {
                MstError::RuleViolation(format!("Berry bush {} has no berries left", self.id.0))
            })?,
        };
        self.sockets[idx] = false;
        Ok(resolve_drop(self.color.item_row(), 1, None, registry))
    }
}

/// The 8 MST-only `BP_Pickup_Child_Foliage_InRadius_*` ground pickups.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum FoliagePickupKind {
    AloeVera,
    Feather,
    Fiber,
    Heather,
    Leaves,
    Stone,
    Stick,
    Sulfur,
}

impl FoliagePickupKind {
    /// All 8 MST foliage pickup types.
    pub const ALL: [Self; 8] = [
        Self::AloeVera,
        Self::Feather,
        Self::Fiber,
        Self::Heather,
        Self::Leaves,
        Self::Stone,
        Self::Stick,
        Self::Sulfur,
    ];

    /// Exact `RowName` from `mst_only_inradius_pickups` in `harvesting.json`.
    #[must_use]
    pub const fn item_row(self) -> &'static str {
        match self {
            Self::AloeVera => "Aloe_Vera",
            Self::Feather => "Feather",
            Self::Fiber => "Fiber",
            Self::Heather => "Heather",
            Self::Leaves => "Leaves",
            Self::Stone => "Stone",
            Self::Stick => "Stick",
            Self::Sulfur => "Sulfur",
        }
    }

    /// Parse from blueprint path or `RowName` in `harvesting.json`.
    #[must_use]
    pub fn from_row_name(row: &str) -> Option<Self> {
        match row {
            "Aloe_Vera" | "AloeVera" => Some(Self::AloeVera),
            "Feather" => Some(Self::Feather),
            "Fiber" => Some(Self::Fiber),
            "Heather" => Some(Self::Heather),
            "Leaves" => Some(Self::Leaves),
            "Stone" | "Rock" => Some(Self::Stone),
            "Stick" => Some(Self::Stick),
            "Sulfur" => Some(Self::Sulfur),
            _ => None,
        }
    }
}

/// Live interactive foliage pickup actor (`Damageable` / `swapped`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FoliagePickup {
    pub id: PersistentActorId,
    pub ism_key: Option<IsmInstanceKey>,
    pub kind: FoliagePickupKind,
    pub position: Vec3,
    pub collected: bool,
    pub respawn_preset: RespawnPreset,
}

impl FoliagePickup {
    /// Collect this ground foliage pickup once, emitting its item drop.
    pub fn collect(&mut self, registry: &MstRegistry) -> Result<HarvestDrop, MstError> {
        if self.collected {
            return Err(MstError::RuleViolation(format!(
                "Foliage pickup {} ({:?}) already collected",
                self.id.0, self.kind
            )));
        }
        self.collected = true;
        Ok(resolve_drop(self.kind.item_row(), 1, None, registry))
    }
}

// ---------------------------------------------------------------------------
// RespawnActorManager (PDA_Respawn)
// ---------------------------------------------------------------------------

/// `PDA_Respawn` / `DA_Respawn_*` preset configurations from `harvesting.json`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum RespawnPreset {
    #[default]
    Default,
    Moderate,
    Quick,
    QuickInRadius,
    QuickTesting,
    Long,
}

/// Concrete respawn parameters derived from a [`RespawnPreset`] or DataAsset override.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct RespawnSettings {
    pub respawn_time_s: f32,
    pub scatter_radius_m: f32,
    pub block_radius_m: f32,
    pub max_inactivity_s: f32,
    pub use_inactivity_timer: bool,
    pub random_point_in_radius: bool,
    pub do_not_respawn_if_base_destroyed: bool,
}

impl RespawnPreset {
    /// Resolve exact MST `PDA_Respawn` / `DA_Respawn_*` timings and scatter settings.
    #[must_use]
    pub const fn settings(self) -> RespawnSettings {
        match self {
            Self::Default | Self::Long => RespawnSettings {
                respawn_time_s: RESPAWN_DEFAULT_TIME_S,
                scatter_radius_m: RESPAWN_DEFAULT_RADIUS_M,
                block_radius_m: RESPAWN_DEFAULT_RADIUS_M,
                max_inactivity_s: RESPAWN_DEFAULT_MAX_INACTIVITY_S,
                use_inactivity_timer: true,
                random_point_in_radius: false,
                do_not_respawn_if_base_destroyed: false,
            },
            Self::Moderate => RespawnSettings {
                respawn_time_s: 120.0,
                scatter_radius_m: RESPAWN_DEFAULT_RADIUS_M,
                block_radius_m: RESPAWN_DEFAULT_RADIUS_M,
                max_inactivity_s: RESPAWN_DEFAULT_MAX_INACTIVITY_S,
                use_inactivity_timer: true,
                random_point_in_radius: true,
                do_not_respawn_if_base_destroyed: false,
            },
            Self::Quick => RespawnSettings {
                respawn_time_s: 30.0,
                scatter_radius_m: RESPAWN_DEFAULT_RADIUS_M,
                block_radius_m: RESPAWN_DEFAULT_RADIUS_M,
                max_inactivity_s: RESPAWN_DEFAULT_MAX_INACTIVITY_S,
                use_inactivity_timer: true,
                random_point_in_radius: true,
                do_not_respawn_if_base_destroyed: false,
            },
            Self::QuickInRadius => RespawnSettings {
                respawn_time_s: 10.0,
                scatter_radius_m: RESPAWN_DEFAULT_RADIUS_M,
                block_radius_m: RESPAWN_DEFAULT_RADIUS_M,
                max_inactivity_s: RESPAWN_DEFAULT_MAX_INACTIVITY_S,
                use_inactivity_timer: true,
                random_point_in_radius: true,
                do_not_respawn_if_base_destroyed: false,
            },
            Self::QuickTesting => RespawnSettings {
                respawn_time_s: 10.0,
                scatter_radius_m: RESPAWN_DEFAULT_RADIUS_M,
                block_radius_m: RESPAWN_DEFAULT_RADIUS_M,
                max_inactivity_s: 30.0,
                use_inactivity_timer: true,
                random_point_in_radius: false,
                do_not_respawn_if_base_destroyed: false,
            },
        }
    }
}

/// Template used to reconstruct a harvested resource node upon respawn.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum RespawnTemplate {
    Tree {
        species_name: String,
        species_log_class: Option<String>,
        mode: TreeMode,
        damage_required: f32,
        log_count: u32,
        log_chance: f32,
        stick_chances: u32,
        stick_chance: f32,
    },
    Rock {
        ore: OreKind,
        mode: RockMode,
        max_hp: f32,
    },
    BerryBush {
        color: BerryColor,
    },
    FoliagePickup {
        kind: FoliagePickupKind,
    },
}

/// Queued resource respawn managed by `PDA_Respawn`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PendingRespawn {
    pub actor_id: PersistentActorId,
    pub ism_key: Option<IsmInstanceKey>,
    pub origin: Vec3,
    pub template: RespawnTemplate,
    pub preset: RespawnPreset,
    pub settings: RespawnSettings,
    pub elapsed_s: f32,
    pub base_mesh_destroyed: bool,
}

/// Emitted when a queued node finishes its respawn timer and clears proximity suppression.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RespawnedNode {
    pub actor_id: PersistentActorId,
    pub ism_key: Option<IsmInstanceKey>,
    pub position: Vec3,
    pub template: RespawnTemplate,
    pub preset: RespawnPreset,
    pub forced_by_inactivity: bool,
}

/// Server `AC_Respawn_Actor_Base` / `PDA_Respawn` manager with proximity suppression & scatter.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct RespawnActorManager {
    pub pending: Vec<PendingRespawn>,
}

impl RespawnActorManager {
    /// Create an empty respawn queue.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Schedule a depleted/harvested node for respawn.
    pub fn schedule(&mut self, entry: PendingRespawn) {
        if entry.settings.do_not_respawn_if_base_destroyed && entry.base_mesh_destroyed {
            return;
        }
        self.pending.push(entry);
    }

    /// Advance all pending respawn timers and emit ready nodes not blocked by nearby players.
    ///
    /// Proximity suppression rule:
    /// - Node can only respawn once `elapsed_s >= respawn_time_s`
    /// - AND either no player is within `block_radius_m` of `origin`
    /// - OR `use_inactivity_timer && elapsed_s >= max_inactivity_s` (forced respawn).
    pub fn tick(
        &mut self,
        dt_s: f32,
        player_positions: &[Vec3],
        rng: &mut DeterministicRng,
    ) -> Vec<RespawnedNode> {
        if dt_s < 0.0 {
            return Vec::new();
        }
        let mut respawned = Vec::new();
        let mut remaining = Vec::with_capacity(self.pending.len());

        for mut entry in self.pending.drain(..) {
            if entry.settings.do_not_respawn_if_base_destroyed && entry.base_mesh_destroyed {
                continue;
            }
            entry.elapsed_s += dt_s;

            if entry.elapsed_s + 1e-6 < entry.settings.respawn_time_s {
                remaining.push(entry);
                continue;
            }

            let block_r2 = entry.settings.block_radius_m * entry.settings.block_radius_m;
            let blocked_by_player = player_positions.iter().any(|p| {
                let d = *p - entry.origin;
                (d.x * d.x + d.y * d.y + d.z * d.z) <= block_r2
            });

            let forced = entry.settings.use_inactivity_timer
                && entry.elapsed_s + 1e-6 >= entry.settings.max_inactivity_s;

            if blocked_by_player && !forced {
                remaining.push(entry);
                continue;
            }

            let pos = if entry.settings.random_point_in_radius && entry.settings.scatter_radius_m > 0.0
            {
                let angle = rng.range_f32(0.0, std::f32::consts::TAU);
                let dist = entry.settings.scatter_radius_m * rng.next_f32().sqrt();
                Vec3::new(
                    entry.origin.x + dist * angle.cos(),
                    entry.origin.y + dist * angle.sin(),
                    entry.origin.z,
                )
            } else {
                entry.origin
            };

            respawned.push(RespawnedNode {
                actor_id: entry.actor_id,
                ism_key: entry.ism_key,
                position: pos,
                template: entry.template,
                preset: entry.preset,
                forced_by_inactivity: blocked_by_player && forced,
            });
        }

        self.pending = remaining;
        respawned
    }
}

// ---------------------------------------------------------------------------
// HarvestingCatalog (Parsed directly from harvesting.json)
// ---------------------------------------------------------------------------

/// Parsed catalog of all MST tree configs, 19 decoded tree loot maps, 7×2 rock configs,
/// 8 foliage pickup types, and respawn data assets from `harvesting.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HarvestingCatalog {
    pub tree_loot_maps: Vec<DecodedTreeLootMap>,
    pub tree_species: Vec<TreeSpeciesConfig>,
    pub chaos_rocks: Vec<RockConfig>,
    pub staged_rocks: Vec<RockConfig>,
    pub foliage_pickups: Vec<FoliagePickupKind>,
    pub respawn_presets: BTreeMap<String, RespawnSettings>,
}

impl HarvestingCatalog {
    /// Parse the built-in embedded `crates/oxide-mst/data/harvesting.json`.
    pub fn builtin() -> Result<Self, MstError> {
        Self::from_json(HARVESTING_JSON)
    }

    /// Parse a `harvesting.json` document into typed configs.
    pub fn from_json(json_str: &str) -> Result<Self, MstError> {
        let root: Value = serde_json::from_str(json_str)?;
        let mut tree_loot_maps = Vec::new();
        let mut loot_by_asset_prop: BTreeMap<String, Vec<(String, f32)>> = BTreeMap::new();

        let tc = root
            .get("tree_cutting")
            .ok_or_else(|| MstError::RuleViolation("Missing tree_cutting section".to_string()))?;

        if let Some(maps) = tc
            .get("decoded_container_removals_loot_maps")
            .and_then(Value::as_object)
        {
            for (k, v) in maps {
                let mut entries = Vec::new();
                if let Some(arr) = v.get("entries").and_then(Value::as_array) {
                    for pair in arr {
                        if let Some(pair_arr) = pair.as_array()
                            && pair_arr.len() >= 2
                        {
                            let raw_class = pair_arr[0].as_str().unwrap_or("");
                            let clean_class = strip_ue_export_prefix(raw_class);
                            let chance = pair_arr[1].as_f64().unwrap_or(1.0) as f32;
                            entries.push((clean_class, chance));
                        }
                    }
                }
                let removed = v
                    .get("removed")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(strip_ue_export_prefix)
                            .collect()
                    })
                    .unwrap_or_default();

                loot_by_asset_prop.insert(k.clone(), entries.clone());
                tree_loot_maps.push(DecodedTreeLootMap {
                    key: k.clone(),
                    entries,
                    removed,
                });
            }
        }

        let mut tree_species = Vec::new();

        // 1. Chaos trees (6 configs)
        let chaos_master = tc.get("chaos_master");
        let chaos_default_dmg =
            f32_field(chaos_master, "Damage required to destroy trunk").unwrap_or(100.0);
        let chaos_default_logs = u32_field(chaos_master, "Amount of logs to spawn").unwrap_or(4);
        let chaos_default_delay =
            f32_field(chaos_master, "Duration Before Logs Spawning").unwrap_or(4.5);
        let chaos_default_force = f32_field(chaos_master, "Force Mutliplier").unwrap_or(1.0);

        if let Some(chaos_cfgs) = tc.get("chaos_configs").and_then(Value::as_object) {
            for (asset_path, obj) in chaos_cfgs {
                let name = asset_stem(asset_path);
                let mass_required =
                    f32_field(Some(obj), "Mass required to be chopped before falling")
                        .unwrap_or(200.0);
                let force_mult =
                    f32_field(Some(obj), "Force Mutliplier").unwrap_or(chaos_default_force);
                let log_spawn_delay_s = f32_field(Some(obj), "Duration Before Logs Spawning")
                    .unwrap_or(chaos_default_delay);
                let log_count =
                    u32_field(Some(obj), "Amount of logs to spawn").unwrap_or(chaos_default_logs);

                let (species_log_class, log_chance) =
                    resolve_tree_log_loot(asset_path, &loot_by_asset_prop);

                tree_species.push(TreeSpeciesConfig {
                    name,
                    asset_path: asset_path.clone(),
                    mode: TreeMode::Chaos {
                        mass_required,
                        force_mult,
                        log_spawn_delay_s,
                    },
                    damage_required: chaos_default_dmg,
                    log_count,
                    log_chance,
                    species_log_class: Some(species_log_class),
                    stick_chances: 1,
                    stick_chance: 0.2,
                    edge_falloff: 0.0,
                    impulse_factor: 1.0,
                });
            }
        }

        // 2. Material-offset trees (13 configs)
        let mat_master = tc.get("material_based_master");
        let mat_default_dmg =
            f32_field(mat_master, "Damage required to destroy trunk").unwrap_or(100.0);
        let mat_default_logs =
            u32_field(mat_master, "Amount Of Item Spawn Chances").unwrap_or(6);
        let mat_default_mask = f32_field(mat_master, "Mask_Height").unwrap_or(115.0);
        let mat_default_edge = f32_field(mat_master, "Edge_Fallof").unwrap_or(20.0);
        let mat_default_impulse =
            f32_field(mat_master, "Impulse factor after break").unwrap_or(10000.0);
        let fall_vel_cap = tc
            .get("verified_formulas")
            .and_then(|v| f32_field(Some(v), "material_tree_fall_angular_velocity_cap_deg_per_sec"))
            .unwrap_or(MATERIAL_TREE_FALL_VEL_CAP_DEG_S);

        if let Some(mat_cfgs) = tc.get("material_based_configs").and_then(Value::as_object) {
            for (asset_path, obj) in mat_cfgs {
                let name = asset_stem(asset_path);
                let mask_height_cm =
                    f32_field(Some(obj), "Mask_Height").unwrap_or(mat_default_mask);
                let edge_falloff =
                    f32_field(Some(obj), "Edge_Fallof").unwrap_or(mat_default_edge);
                let impulse_factor = f32_field(Some(obj), "Impulse factor after break")
                    .unwrap_or(mat_default_impulse);

                let (species_log_class, log_chance) =
                    resolve_tree_log_loot(asset_path, &loot_by_asset_prop);

                tree_species.push(TreeSpeciesConfig {
                    name,
                    asset_path: asset_path.clone(),
                    mode: TreeMode::MaterialOffset {
                        mask_height_cm,
                        fall_vel_deg_s: fall_vel_cap,
                    },
                    damage_required: mat_default_dmg,
                    log_count: mat_default_logs,
                    log_chance,
                    species_log_class: Some(species_log_class),
                    stick_chances: 1,
                    stick_chance: 0.2,
                    edge_falloff,
                    impulse_factor,
                });
            }
        }

        // 3. Instant breakable trees (3 configs)
        let inst_master = tc.get("instant_breakable_master");
        let inst_chances = u32_field(inst_master, "Amount Of Item Spawn Chances")
            .unwrap_or(INSTANT_TREE_SPAWN_CHANCES);
        let inst_impulse = f32_field(inst_master, "Impulse factor after break").unwrap_or(100.0);
        let inst_stick_chance = loot_by_asset_prop
            .get("TreeCutting/Blueprints/InstantBreakableTree/Master/BP_InstantBreakableTree_Base.uasset::Items To Spawn Chance")
            .and_then(|v| v.first())
            .map(|(_, c)| *c)
            .unwrap_or(INSTANT_TREE_STICK_CHANCE);

        if let Some(inst_cfgs) = tc
            .get("instant_breakable_configs")
            .and_then(Value::as_object)
        {
            for (asset_path, _) in inst_cfgs {
                let name = asset_stem(asset_path);
                tree_species.push(TreeSpeciesConfig {
                    name,
                    asset_path: asset_path.clone(),
                    mode: TreeMode::InstantBreakable,
                    damage_required: INSTANT_TREE_HP,
                    log_count: 0,
                    log_chance: 0.0,
                    species_log_class: None,
                    stick_chances: inst_chances,
                    stick_chance: inst_stick_chance,
                    edge_falloff: 0.0,
                    impulse_factor: inst_impulse,
                });
            }
        }

        // 4. Mineable Rocks (7 Chaos + 7 Staged)
        let mr = root
            .get("mineable_rocks")
            .ok_or_else(|| MstError::RuleViolation("Missing mineable_rocks section".to_string()))?;
        let rock_chaos_master = mr.get("chaos_master");
        let default_chaos_ores =
            u32_field(rock_chaos_master, "Amount of ores to spawn").unwrap_or(5);
        let default_chaos_dmg =
            f32_field(rock_chaos_master, "Damage required to destroy base mesh").unwrap_or(100.0);

        let mut chaos_rocks = Vec::new();
        if let Some(rc) = mr.get("chaos_configs").and_then(Value::as_object) {
            for ore in OreKind::ALL {
                let suffix = ore.config_suffix();
                let key_suffix = format!("BP_StoneCutting_Config_{suffix}.uasset");
                let obj = rc
                    .iter()
                    .find(|(k, _)| k.ends_with(&key_suffix))
                    .map(|(_, v)| v);
                let mass_required =
                    f32_field(obj, "Mass required to be chopped before breaking").unwrap_or(17000.0);
                let ore_count =
                    u32_field(obj, "Amount of ores to spawn").unwrap_or(default_chaos_ores);
                let force_mult = f32_field(obj, "Force Mutliplier").unwrap_or(1.25);
                chaos_rocks.push(RockConfig {
                    ore,
                    mode: RockMode::Chaos {
                        mass_required,
                        ore_count,
                        force_mult,
                    },
                    max_hp: default_chaos_dmg,
                    respawn_preset: RespawnPreset::Default,
                });
            }
        }

        let staged_master = mr.get("staged_master");
        let t1 = f32_field(staged_master, "Stage 1 threshold factor").unwrap_or(0.7);
        let t2 = f32_field(staged_master, "Stage 2 threshold factor").unwrap_or(0.4);
        let t3 = f32_field(staged_master, "Stage 3 threshold factor").unwrap_or(0.1);
        let default_stones_layer =
            u32_field(staged_master, "max stones spawned per layer").unwrap_or(2);

        let mut staged_rocks = Vec::new();
        if let Some(sc) = mr.get("staged_configs").and_then(Value::as_object) {
            let iron_hp = sc
                .iter()
                .find(|(k, _)| k.ends_with("BP_MineableRock_Staged_Iron.uasset"))
                .and_then(|(_, v)| v.get("ich").and_then(Value::as_array))
                .and_then(|ich| {
                    ich.iter()
                        .find(|c| c.get("scs_var_name").and_then(Value::as_str) == Some("AC_Actor_Health"))
                })
                .and_then(|c| c.get("template_props"))
                .and_then(|tp| f32_field(Some(tp), "Max Health"))
                .unwrap_or(STAGED_ROCK_DEFAULT_HP);

            for ore in OreKind::ALL {
                let suffix = ore.config_suffix();
                let key_suffix = format!("BP_MineableRock_Staged_{suffix}.uasset");
                let entry = sc
                    .iter()
                    .find(|(k, _)| k.ends_with(&key_suffix))
                    .map(|(_, v)| v);
                let cdo = entry.and_then(|e| e.get("cdo"));
                let stones_per_layer =
                    u32_field(cdo, "max stones spawned per layer").unwrap_or(default_stones_layer);
                let max_hp = entry
                    .and_then(|e| e.get("ich").and_then(Value::as_array))
                    .and_then(|ich| {
                        ich.iter().find(|c| {
                            c.get("scs_var_name").and_then(Value::as_str) == Some("AC_Actor_Health")
                        })
                    })
                    .and_then(|c| c.get("template_props"))
                    .and_then(|tp| f32_field(Some(tp), "Max Health"))
                    .unwrap_or(iron_hp);

                staged_rocks.push(RockConfig {
                    ore,
                    mode: RockMode::Staged {
                        stage_thresholds: [t1, t2, t3],
                        stones_per_layer,
                        triggered_stages: 0,
                    },
                    max_hp,
                    respawn_preset: RespawnPreset::Moderate,
                });
            }
        }

        // 5. Foliage Pickups (8)
        let mut foliage_pickups = Vec::new();
        if let Some(pickups) = root
            .get("interactive_foliage_and_respawn")
            .and_then(|f| f.get("mst_only_inradius_pickups"))
            .and_then(Value::as_object)
        {
            for (_, v) in pickups {
                if let Some(row) = v
                    .get("Inventory Item")
                    .and_then(|ii| ii.get("Item"))
                    .and_then(|it| it.get("RowName"))
                    .and_then(Value::as_str)
                    && let Some(kind) = FoliagePickupKind::from_row_name(row)
                {
                    foliage_pickups.push(kind);
                }
            }
        }

        // 6. Respawn Presets
        let mut respawn_presets = BTreeMap::new();
        respawn_presets.insert("PDA_Respawn".to_string(), RespawnPreset::Default.settings());
        respawn_presets.insert("DA_Respawn_Long".to_string(), RespawnPreset::Long.settings());
        respawn_presets.insert(
            "DA_Respawn_Moderate".to_string(),
            RespawnPreset::Moderate.settings(),
        );
        respawn_presets.insert("DA_Respawn_Quick".to_string(), RespawnPreset::Quick.settings());
        respawn_presets.insert(
            "DA_Respawn_Quick_InRadius".to_string(),
            RespawnPreset::QuickInRadius.settings(),
        );
        respawn_presets.insert(
            "DA_Respawn_Quick_Testing".to_string(),
            RespawnPreset::QuickTesting.settings(),
        );

        Ok(Self {
            tree_loot_maps,
            tree_species,
            chaos_rocks,
            staged_rocks,
            foliage_pickups,
            respawn_presets,
        })
    }

    /// Lookup a tree species config by asset name (e.g. `"BP_Config_ScotsPine"`, `"ScotsPine"`, `"Birch_01"`).
    #[must_use]
    pub fn tree_config(&self, name_or_alias: &str) -> Option<&TreeSpeciesConfig> {
        let norm = name_or_alias.trim_end_matches(".uasset");
        self.tree_species.iter().find(|cfg| {
            cfg.name.eq_ignore_ascii_case(norm)
                || cfg.asset_path.eq_ignore_ascii_case(name_or_alias)
                || cfg
                    .name
                    .trim_start_matches("BP_Config_")
                    .trim_start_matches("BP_MaterialBased_ChoppableTree_Base_")
                    .trim_start_matches("BP_MaterialBased_ChoppableTree_")
                    .trim_start_matches("BP_MaterialBased_Choppapable_Tree_Base_")
                    .trim_start_matches("BP_InstantBreakableTree_Config_")
                    .eq_ignore_ascii_case(norm)
        })
    }

    /// Lookup a Chaos rock config for `ore`.
    #[must_use]
    pub fn chaos_rock(&self, ore: OreKind) -> Option<&RockConfig> {
        self.chaos_rocks.iter().find(|r| r.ore == ore)
    }

    /// Lookup a Staged rock config for `ore`.
    #[must_use]
    pub fn staged_rock(&self, ore: OreKind) -> Option<&RockConfig> {
        self.staged_rocks.iter().find(|r| r.ore == ore)
    }
}

fn strip_ue_export_prefix(raw: &str) -> String {
    let without_idx = raw.split_once('.').map(|(_, rest)| rest).unwrap_or(raw);
    without_idx
        .split_once('(')
        .map(|(cls, _)| cls)
        .unwrap_or(without_idx)
        .to_string()
}

fn asset_stem(path: &str) -> String {
    path.rsplit('/')
        .next()
        .unwrap_or(path)
        .trim_end_matches(".uasset")
        .to_string()
}

fn resolve_tree_log_loot(
    asset_path: &str,
    loot_maps: &BTreeMap<String, Vec<(String, f32)>>,
) -> (String, f32) {
    let trunk_key = format!("{asset_path}::Spawn these items when trunk is destroyed");
    let items_key = format!("{asset_path}::Items To Spawn Chance");
    let chosen = loot_maps
        .get(&trunk_key)
        .or_else(|| loot_maps.get(&items_key))
        .and_then(|v| v.first());

    match chosen {
        Some((cls, chance)) => {
            if cls.starts_with("BP_Config_") {
                // Follow configuration redirect (e.g. BP_MaterialBased_ChoppableTree_Base_Hilltree -> BP_Config_HillTree_C)
                let target_stem = cls.trim_end_matches("_C");
                let redirect_key = format!(
                    "TreeCutting/Blueprints/Chaos_Based_ChoppableTrees/Child_Configurations/{target_stem}.uasset::Items To Spawn Chance"
                );
                if let Some((log_cls, log_chance)) =
                    loot_maps.get(&redirect_key).and_then(|v| v.first())
                {
                    return (log_cls.clone(), *log_chance);
                }
            }
            (cls.clone(), *chance)
        }
        None => ("BP_Pickup_Log_C".to_string(), 1.0),
    }
}

// ---------------------------------------------------------------------------
// HarvestingWorld (ECS Resource + Serializable World Envelope)
// ---------------------------------------------------------------------------

/// Event emitted when any node completes harvesting/respawning in [`HarvestingWorld::tick`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct HarvestingTickEvents {
    pub tree_drops: Vec<(PersistentActorId, Vec<HarvestDrop>)>,
    pub respawned: Vec<RespawnedNode>,
}

/// Complete server-authoritative harvesting world state (`Resource`, `Serialize, Deserialize`).
#[derive(Clone, Debug, PartialEq, Resource, Serialize, Deserialize)]
pub struct HarvestingWorld {
    pub rng: DeterministicRng,
    pub next_actor_id: u32,
    pub ism_swap: MeshToActorSwapSystem,
    pub trees: BTreeMap<PersistentActorId, TreeCutting>,
    pub rocks: BTreeMap<PersistentActorId, MineableRock>,
    pub berry_bushes: BTreeMap<PersistentActorId, BerryBush>,
    pub foliage_pickups: BTreeMap<PersistentActorId, FoliagePickup>,
    pub respawn_manager: RespawnActorManager,
}

impl Default for HarvestingWorld {
    fn default() -> Self {
        Self::new(0x4F58_4944_455F_4856)
    }
}

impl HarvestingWorld {
    /// Create a new seeded [`HarvestingWorld`].
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self {
            rng: DeterministicRng::new(seed),
            next_actor_id: 1,
            ism_swap: MeshToActorSwapSystem::new(),
            trees: BTreeMap::new(),
            rocks: BTreeMap::new(),
            berry_bushes: BTreeMap::new(),
            foliage_pickups: BTreeMap::new(),
            respawn_manager: RespawnActorManager::new(),
        }
    }

    fn alloc_actor_id(&mut self) -> PersistentActorId {
        let id = PersistentActorId(self.next_actor_id);
        self.next_actor_id = self.next_actor_id.wrapping_add(1).max(1);
        id
    }

    /// Atomically swap any ISM instance to a live harvestable actor described by [`RespawnTemplate`].
    pub fn try_swap_ism_to_actor(
        &mut self,
        key: IsmInstanceKey,
        world_pos: Vec3,
        template: &RespawnTemplate,
        respawn_preset: RespawnPreset,
    ) -> Result<PersistentActorId, MstError> {
        let actor_id = self.alloc_actor_id();
        self.ism_swap.try_swap_ism_to_actor(key, world_pos, actor_id)?;
        match template {
            RespawnTemplate::Tree {
                species_name,
                species_log_class,
                mode,
                damage_required,
                log_count,
                log_chance,
                stick_chances,
                stick_chance,
            } => {
                self.trees.insert(
                    actor_id,
                    TreeCutting {
                        id: actor_id,
                        ism_key: Some(key),
                        species_name: species_name.clone(),
                        species_log_class: species_log_class.clone(),
                        mode: *mode,
                        phase: TreePhase::Standing,
                        position: world_pos,
                        damage_required: *damage_required,
                        trunk_hp: *damage_required,
                        chopped_mass: 0.0,
                        log_count: *log_count,
                        log_chance: *log_chance,
                        stick_chances: *stick_chances,
                        stick_chance: *stick_chance,
                        fall_elapsed_s: 0.0,
                        fall_angle_deg: 0.0,
                        loot_emitted: false,
                        respawn_preset,
                    },
                );
            }
            RespawnTemplate::Rock { ore, mode, max_hp } => {
                self.rocks.insert(
                    actor_id,
                    MineableRock {
                        id: actor_id,
                        ism_key: Some(key),
                        ore: *ore,
                        mode: *mode,
                        position: world_pos,
                        max_hp: *max_hp,
                        current_hp: *max_hp,
                        chopped_mass: 0.0,
                        destroyed: false,
                        respawn_preset,
                    },
                );
            }
            RespawnTemplate::BerryBush { color } => {
                let bush = BerryBush::new(
                    actor_id,
                    Some(key),
                    *color,
                    world_pos,
                    respawn_preset,
                    &mut self.rng,
                );
                self.berry_bushes.insert(actor_id, bush);
            }
            RespawnTemplate::FoliagePickup { kind } => {
                self.foliage_pickups.insert(
                    actor_id,
                    FoliagePickup {
                        id: actor_id,
                        ism_key: Some(key),
                        kind: *kind,
                        position: world_pos,
                        collected: false,
                        respawn_preset,
                    },
                );
            }
        }
        Ok(actor_id)
    }

    /// Atomically swap an ISM instance to a live choppable tree actor and record `IsmSwapDelta`.
    pub fn try_swap_ism_to_tree(
        &mut self,
        key: IsmInstanceKey,
        world_pos: Vec3,
        species: &TreeSpeciesConfig,
        respawn_preset: RespawnPreset,
    ) -> Result<PersistentActorId, MstError> {
        let actor_id = self.alloc_actor_id();
        self.ism_swap.try_swap_ism_to_actor(key, world_pos, actor_id)?;
        let tree = TreeCutting::from_config(actor_id, Some(key), world_pos, species, respawn_preset);
        self.trees.insert(actor_id, tree);
        Ok(actor_id)
    }

    /// Atomically swap an ISM instance to a live mineable rock actor and record `IsmSwapDelta`.
    pub fn try_swap_ism_to_rock(
        &mut self,
        key: IsmInstanceKey,
        world_pos: Vec3,
        rock_cfg: &RockConfig,
    ) -> Result<PersistentActorId, MstError> {
        let actor_id = self.alloc_actor_id();
        self.ism_swap.try_swap_ism_to_actor(key, world_pos, actor_id)?;
        let rock = MineableRock::from_config(actor_id, Some(key), world_pos, rock_cfg);
        self.rocks.insert(actor_id, rock);
        Ok(actor_id)
    }

    /// Atomically swap an ISM instance to a live berry bush (`4/8` sockets) and record `IsmSwapDelta`.
    pub fn try_swap_ism_to_berry_bush(
        &mut self,
        key: IsmInstanceKey,
        world_pos: Vec3,
        color: BerryColor,
        respawn_preset: RespawnPreset,
    ) -> Result<PersistentActorId, MstError> {
        let actor_id = self.alloc_actor_id();
        self.ism_swap.try_swap_ism_to_actor(key, world_pos, actor_id)?;
        let bush = BerryBush::new(
            actor_id,
            Some(key),
            color,
            world_pos,
            respawn_preset,
            &mut self.rng,
        );
        self.berry_bushes.insert(actor_id, bush);
        Ok(actor_id)
    }

    /// Atomically swap an ISM instance to a live foliage ground pickup and record `IsmSwapDelta`.
    pub fn try_swap_ism_to_foliage(
        &mut self,
        key: IsmInstanceKey,
        world_pos: Vec3,
        kind: FoliagePickupKind,
        respawn_preset: RespawnPreset,
    ) -> Result<PersistentActorId, MstError> {
        let actor_id = self.alloc_actor_id();
        self.ism_swap.try_swap_ism_to_actor(key, world_pos, actor_id)?;
        self.foliage_pickups.insert(
            actor_id,
            FoliagePickup {
                id: actor_id,
                ism_key: Some(key),
                kind,
                position: world_pos,
                collected: false,
                respawn_preset,
            },
        );
        Ok(actor_id)
    }

    /// Spawn a standalone live tree actor (no ISM key).
    pub fn spawn_tree(
        &mut self,
        world_pos: Vec3,
        species: &TreeSpeciesConfig,
        respawn_preset: RespawnPreset,
    ) -> PersistentActorId {
        let actor_id = self.alloc_actor_id();
        let tree = TreeCutting::from_config(actor_id, None, world_pos, species, respawn_preset);
        self.trees.insert(actor_id, tree);
        actor_id
    }

    /// Spawn a standalone live mineable rock actor (no ISM key).
    pub fn spawn_rock(&mut self, world_pos: Vec3, rock_cfg: &RockConfig) -> PersistentActorId {
        let actor_id = self.alloc_actor_id();
        let rock = MineableRock::from_config(actor_id, None, world_pos, rock_cfg);
        self.rocks.insert(actor_id, rock);
        actor_id
    }

    /// Spawn a standalone live berry bush (`4/8` active sockets).
    pub fn spawn_berry_bush(
        &mut self,
        world_pos: Vec3,
        color: BerryColor,
        respawn_preset: RespawnPreset,
    ) -> PersistentActorId {
        let actor_id = self.alloc_actor_id();
        let bush = BerryBush::new(
            actor_id,
            None,
            color,
            world_pos,
            respawn_preset,
            &mut self.rng,
        );
        self.berry_bushes.insert(actor_id, bush);
        actor_id
    }

    /// Spawn a standalone foliage ground pickup.
    pub fn spawn_foliage_pickup(
        &mut self,
        world_pos: Vec3,
        kind: FoliagePickupKind,
        respawn_preset: RespawnPreset,
    ) -> PersistentActorId {
        let actor_id = self.alloc_actor_id();
        self.foliage_pickups.insert(
            actor_id,
            FoliagePickup {
                id: actor_id,
                ism_key: None,
                kind,
                position: world_pos,
                collected: false,
                respawn_preset,
            },
        );
        actor_id
    }

    /// Hit a live tree by `actor_id`; schedules respawn automatically if destroyed on this hit.
    pub fn hit_tree(
        &mut self,
        actor_id: PersistentActorId,
        tool_tag: &str,
        damage: f32,
        registry: &MstRegistry,
    ) -> Result<TreeHitOutcome, MstError> {
        let mut rng = self.rng;
        let outcome = {
            let tree = self.trees.get_mut(&actor_id).ok_or_else(|| MstError::UnknownId {
                kind: "tree_actor",
                key: actor_id.0.to_string(),
            })?;
            tree.apply_hit(tool_tag, damage, &mut rng, registry)?
        };
        self.rng = rng;

        if outcome.destroyed_this_hit {
            self.queue_tree_respawn(actor_id);
        }
        Ok(outcome)
    }

    /// Hit a live tree by `actor_id` using an [`ItemId`]; schedules respawn if destroyed.
    pub fn hit_tree_item(
        &mut self,
        actor_id: PersistentActorId,
        tool_item: ItemId,
        damage: f32,
        registry: &MstRegistry,
    ) -> Result<TreeHitOutcome, MstError> {
        let mut rng = self.rng;
        let outcome = {
            let tree = self.trees.get_mut(&actor_id).ok_or_else(|| MstError::UnknownId {
                kind: "tree_actor",
                key: actor_id.0.to_string(),
            })?;
            tree.apply_hit_item(tool_item, damage, &mut rng, registry)?
        };
        self.rng = rng;

        if outcome.destroyed_this_hit {
            self.queue_tree_respawn(actor_id);
        }
        Ok(outcome)
    }

    /// Hit a live mineable rock by `actor_id` using an [`ItemId`]; schedules respawn if depleted.
    pub fn hit_rock_item(
        &mut self,
        actor_id: PersistentActorId,
        tool_item: ItemId,
        damage: f32,
        registry: &MstRegistry,
    ) -> Result<RockHitOutcome, MstError> {
        let outcome = {
            let rock = self.rocks.get_mut(&actor_id).ok_or_else(|| MstError::UnknownId {
                kind: "rock_actor",
                key: actor_id.0.to_string(),
            })?;
            rock.apply_hit_item(tool_item, damage, registry)?
        };

        if outcome.destroyed_this_hit {
            self.queue_rock_respawn(actor_id);
        }
        Ok(outcome)
    }

    /// Hit a live mineable rock by `actor_id`; schedules respawn automatically if depleted.
    pub fn hit_rock(
        &mut self,
        actor_id: PersistentActorId,
        tool_tag: &str,
        damage: f32,
        registry: &MstRegistry,
    ) -> Result<RockHitOutcome, MstError> {
        let outcome = {
            let rock = self.rocks.get_mut(&actor_id).ok_or_else(|| MstError::UnknownId {
                kind: "rock_actor",
                key: actor_id.0.to_string(),
            })?;
            rock.apply_hit(tool_tag, damage, registry)?
        };

        if outcome.destroyed_this_hit {
            self.queue_rock_respawn(actor_id);
        }
        Ok(outcome)
    }

    /// Pluck a berry from a berry bush; schedules respawn once all 4 berries are picked.
    pub fn pluck_berry(
        &mut self,
        actor_id: PersistentActorId,
        socket_index: Option<usize>,
        registry: &MstRegistry,
    ) -> Result<HarvestDrop, MstError> {
        let (drop, empty) = {
            let bush = self
                .berry_bushes
                .get_mut(&actor_id)
                .ok_or_else(|| MstError::UnknownId {
                    kind: "berry_bush",
                    key: actor_id.0.to_string(),
                })?;
            let drop = bush.pluck(socket_index, registry)?;
            (drop, bush.active_berries() == 0)
        };
        if empty {
            self.queue_berry_respawn(actor_id);
        }
        Ok(drop)
    }

    /// Collect a ground foliage pickup; schedules respawn.
    pub fn collect_foliage(
        &mut self,
        actor_id: PersistentActorId,
        registry: &MstRegistry,
    ) -> Result<HarvestDrop, MstError> {
        let drop = {
            let pickup =
                self.foliage_pickups
                    .get_mut(&actor_id)
                    .ok_or_else(|| MstError::UnknownId {
                        kind: "foliage_pickup",
                        key: actor_id.0.to_string(),
                    })?;
            pickup.collect(registry)?
        };
        self.queue_foliage_respawn(actor_id);
        Ok(drop)
    }

    fn queue_tree_respawn(&mut self, actor_id: PersistentActorId) {
        if let Some(tree) = self.trees.remove(&actor_id) {
            self.respawn_manager.schedule(PendingRespawn {
                actor_id,
                ism_key: tree.ism_key,
                origin: tree.position,
                template: RespawnTemplate::Tree {
                    species_name: tree.species_name,
                    species_log_class: tree.species_log_class,
                    mode: tree.mode,
                    damage_required: tree.damage_required,
                    log_count: tree.log_count,
                    log_chance: tree.log_chance,
                    stick_chances: tree.stick_chances,
                    stick_chance: tree.stick_chance,
                },
                preset: tree.respawn_preset,
                settings: tree.respawn_preset.settings(),
                elapsed_s: 0.0,
                base_mesh_destroyed: false,
            });
        }
    }

    fn queue_rock_respawn(&mut self, actor_id: PersistentActorId) {
        if let Some(rock) = self.rocks.remove(&actor_id) {
            let reset_mode = match rock.mode {
                RockMode::Staged {
                    stage_thresholds,
                    stones_per_layer,
                    ..
                } => RockMode::Staged {
                    stage_thresholds,
                    stones_per_layer,
                    triggered_stages: 0,
                },
                other => other,
            };
            self.respawn_manager.schedule(PendingRespawn {
                actor_id,
                ism_key: rock.ism_key,
                origin: rock.position,
                template: RespawnTemplate::Rock {
                    ore: rock.ore,
                    mode: reset_mode,
                    max_hp: rock.max_hp,
                },
                preset: rock.respawn_preset,
                settings: rock.respawn_preset.settings(),
                elapsed_s: 0.0,
                base_mesh_destroyed: false,
            });
        }
    }

    fn queue_berry_respawn(&mut self, actor_id: PersistentActorId) {
        if let Some(bush) = self.berry_bushes.remove(&actor_id) {
            self.respawn_manager.schedule(PendingRespawn {
                actor_id,
                ism_key: bush.ism_key,
                origin: bush.position,
                template: RespawnTemplate::BerryBush { color: bush.color },
                preset: bush.respawn_preset,
                settings: bush.respawn_preset.settings(),
                elapsed_s: 0.0,
                base_mesh_destroyed: false,
            });
        }
    }

    fn queue_foliage_respawn(&mut self, actor_id: PersistentActorId) {
        if let Some(pickup) = self.foliage_pickups.remove(&actor_id) {
            self.respawn_manager.schedule(PendingRespawn {
                actor_id,
                ism_key: pickup.ism_key,
                origin: pickup.position,
                template: RespawnTemplate::FoliagePickup { kind: pickup.kind },
                preset: pickup.respawn_preset,
                settings: pickup.respawn_preset.settings(),
                elapsed_s: 0.0,
                base_mesh_destroyed: false,
            });
        }
    }

    /// Advance falling trees and `PDA_Respawn` timers, restoring ISM instances or spawning fresh actors.
    pub fn tick(
        &mut self,
        dt_s: f32,
        player_positions: &[Vec3],
        registry: &MstRegistry,
    ) -> HarvestingTickEvents {
        let mut events = HarvestingTickEvents::default();
        if dt_s < 0.0 {
            return events;
        }

        // 1. Advance falling trees
        let mut destroyed_trees = Vec::new();
        let tree_ids: Vec<PersistentActorId> = self.trees.keys().copied().collect();
        for id in tree_ids {
            if let Some(tree) = self.trees.get_mut(&id) {
                let drops = tree.tick(dt_s, &mut self.rng, registry);
                if !drops.is_empty() {
                    events.tree_drops.push((id, drops));
                }
                if tree.phase == TreePhase::Destroyed {
                    destroyed_trees.push(id);
                }
            }
        }
        for id in destroyed_trees {
            self.queue_tree_respawn(id);
        }

        // 2. Advance RespawnActorManager
        let ready = self
            .respawn_manager
            .tick(dt_s, player_positions, &mut self.rng);
        for node in ready {
            if let Some(ism_key) = node.ism_key {
                // Restore ISM instance (emits IsmSwapDelta with removed = false).
                let _ = self.ism_swap.restore_ism(ism_key, node.position);
            } else {
                // Re-spawn live actor directly in the world.
                let new_id = node.actor_id;
                match &node.template {
                    RespawnTemplate::Tree {
                        species_name,
                        species_log_class,
                        mode,
                        damage_required,
                        log_count,
                        log_chance,
                        stick_chances,
                        stick_chance,
                    } => {
                        self.trees.insert(
                            new_id,
                            TreeCutting {
                                id: new_id,
                                ism_key: None,
                                species_name: species_name.clone(),
                                species_log_class: species_log_class.clone(),
                                mode: *mode,
                                phase: TreePhase::Standing,
                                position: node.position,
                                damage_required: *damage_required,
                                trunk_hp: *damage_required,
                                chopped_mass: 0.0,
                                log_count: *log_count,
                                log_chance: *log_chance,
                                stick_chances: *stick_chances,
                                stick_chance: *stick_chance,
                                fall_elapsed_s: 0.0,
                                fall_angle_deg: 0.0,
                                loot_emitted: false,
                                respawn_preset: node.preset,
                            },
                        );
                    }
                    RespawnTemplate::Rock { ore, mode, max_hp } => {
                        self.rocks.insert(
                            new_id,
                            MineableRock {
                                id: new_id,
                                ism_key: None,
                                ore: *ore,
                                mode: *mode,
                                position: node.position,
                                max_hp: *max_hp,
                                current_hp: *max_hp,
                                chopped_mass: 0.0,
                                destroyed: false,
                                respawn_preset: node.preset,
                            },
                        );
                    }
                    RespawnTemplate::BerryBush { color } => {
                        let bush = BerryBush::new(
                            new_id,
                            None,
                            *color,
                            node.position,
                            node.preset,
                            &mut self.rng,
                        );
                        self.berry_bushes.insert(new_id, bush);
                    }
                    RespawnTemplate::FoliagePickup { kind } => {
                        self.foliage_pickups.insert(
                            new_id,
                            FoliagePickup {
                                id: new_id,
                                ism_key: None,
                                kind: *kind,
                                position: node.position,
                                collected: false,
                                respawn_preset: node.preset,
                            },
                        );
                    }
                }
            }
            events.respawned.push(node);
        }

        events
    }
}

fn f32_field(obj: Option<&Value>, key: &str) -> Option<f32> {
    obj?.get(key)?.as_f64().map(|v| v as f32)
}

fn u32_field(obj: Option<&Value>, key: &str) -> Option<u32> {
    obj?
        .get(key)
        .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f.max(0.0) as u64)))
        .map(|v| v as u32)
}

// ---------------------------------------------------------------------------
// Comprehensive Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harvesting_catalog_loads_exact_19_tree_loot_maps_7_ores_and_8_pickups() {
        let cat = HarvestingCatalog::builtin().expect("harvesting.json must parse");
        assert_eq!(cat.tree_loot_maps.len(), 19, "19 decoded container loot maps");
        // 6 Chaos + 13 Material + 3 Instant = 22 tree configs
        assert_eq!(cat.tree_species.len(), 22);
        assert_eq!(
            cat.tree_species
                .iter()
                .filter(|t| matches!(t.mode, TreeMode::Chaos { .. }))
                .count(),
            6
        );
        assert_eq!(
            cat.tree_species
                .iter()
                .filter(|t| matches!(t.mode, TreeMode::MaterialOffset { .. }))
                .count(),
            13
        );
        assert_eq!(
            cat.tree_species
                .iter()
                .filter(|t| matches!(t.mode, TreeMode::InstantBreakable))
                .count(),
            3
        );

        assert_eq!(cat.chaos_rocks.len(), 7);
        assert_eq!(cat.staged_rocks.len(), 7);
        assert_eq!(cat.foliage_pickups.len(), 8);

        // Verify Gold Chaos mass 14000 vs Iron 17000
        let gold = cat.chaos_rock(OreKind::Gold).unwrap();
        assert_eq!(
            gold.mode,
            RockMode::Chaos {
                mass_required: 14000.0,
                ore_count: 3,
                force_mult: 1.2
            }
        );
        let stone = cat.chaos_rock(OreKind::Stone).unwrap();
        assert_eq!(
            stone.mode,
            RockMode::Chaos {
                mass_required: 17000.0,
                ore_count: 8,
                force_mult: 1.25
            }
        );
    }

    #[test]
    fn ism_swap_is_atomic_records_replicated_delta_and_restores_cleanly() {
        let cat = HarvestingCatalog::builtin().unwrap();
        let scots = cat.tree_config("BP_Config_ScotsPine").unwrap();
        let mut world = HarvestingWorld::new(42);
        let key = IsmInstanceKey {
            mesh_group_id: 7,
            instance_index: 123,
        };
        let pos = Vec3::new(12.0, 34.0, 0.0);
        world.ism_swap.register_instance(key, pos);

        let actor_id = world
            .try_swap_ism_to_tree(key, pos, scots, RespawnPreset::Default)
            .expect("first ISM swap must succeed");
        assert!(world.ism_swap.is_removed(key));
        assert_eq!(world.ism_swap.delta_log.len(), 1);
        assert_eq!(
            world.ism_swap.delta_log[0],
            IsmSwapDelta {
                key,
                removed: true,
                world_pos: pos,
                rep_seq: 1,
            }
        );
        assert!(world.trees.contains_key(&actor_id));

        // Second swap of same ISM key must fail atomically.
        assert!(world
            .try_swap_ism_to_tree(key, pos, scots, RespawnPreset::Default)
            .is_err());
        assert_eq!(world.ism_swap.delta_log.len(), 1);

        // Restoring emits removed = false with incremented rep_seq.
        let restore_delta = world.ism_swap.restore_ism(key, pos).unwrap();
        assert!(!restore_delta.removed);
        assert_eq!(restore_delta.rep_seq, 2);
        assert!(!world.ism_swap.is_removed(key));
    }

    #[test]
    fn tree_cutting_all_three_modes_tool_validation_and_species_loot() {
        let reg = MstRegistry::builtin().unwrap();
        let cat = HarvestingCatalog::builtin().unwrap();
        let mut rng = DeterministicRng::new(1337);
        let log_id = reg.item_id("Wooden_Log").unwrap();
        let stick_id = reg.item_id("Stick").unwrap();

        // 1. Chaos mode: ScotsPineTall (mass 550, force 1.15, delay 6.0s, 6 logs)
        let pine_tall = cat.tree_config("BP_Config_ScotsPineTall").unwrap();
        let mut chaos_tree = TreeCutting::from_config(
            PersistentActorId(1),
            None,
            Vec3::ZERO,
            pine_tall,
            RespawnPreset::Default,
        );
        assert_eq!(
            chaos_tree.species_log_class.as_deref(),
            Some("BP_Pickup_Log_ScotsPineTall_C")
        );
        // Reject Pickaxe and Flint on Chaos trees
        assert!(chaos_tree
            .apply_hit("Items.Equipment.Melee.Pickaxe.Iron_Pickaxe", 25.0, &mut rng, &reg)
            .is_err());
        assert!(chaos_tree
            .apply_hit("Items.Resource.Organic Resource.Flint", 25.0, &mut rng, &reg)
            .is_err());
        // Accept Hatchet; damage 40 => mult 5.0 => 40 * 5.0 * 1.15 = 230.0 mass/hit => 3 hits = 690 >= 550
        let h1 = chaos_tree
            .apply_hit("Items.Equipment.Melee.Hatchet.Iron_Hatchet", 40.0, &mut rng, &reg)
            .unwrap();
        assert_eq!(h1.phase, TreePhase::Standing);
        let h2 = chaos_tree
            .apply_hit("Items.Equipment.Melee.Hatchet.Iron_Hatchet", 40.0, &mut rng, &reg)
            .unwrap();
        assert_eq!(h2.phase, TreePhase::Standing);
        let h3 = chaos_tree
            .apply_hit("Items.Equipment.Melee.Hatchet.Iron_Hatchet", 40.0, &mut rng, &reg)
            .unwrap();
        assert!(h3.felled_this_hit);
        assert_eq!(h3.phase, TreePhase::Falling);
        assert!(h3.drops.is_empty());

        // Wait 6.0s delay -> trunk breaks and emits 6 ScotsPineTall logs (Wooden_Log)
        assert!(chaos_tree.tick(5.0, &mut rng, &reg).is_empty());
        let chaos_drops = chaos_tree.tick(1.0, &mut rng, &reg);
        assert_eq!(chaos_tree.phase, TreePhase::Destroyed);
        assert_eq!(chaos_drops[0].item, log_id);
        assert_eq!(chaos_drops[0].amount, 6);
        assert_eq!(
            chaos_drops[0].actor_class.as_deref(),
            Some("BP_Pickup_Log_ScotsPineTall_C")
        );

        // 2. MaterialOffset mode: Pine_Large_01 (mask 125 cm, 60 deg/s cap, 100 dmg, 6 logs, accepts Flint)
        let large_01 = cat
            .tree_config("BP_MaterialBased_ChoppableTree_Pine_Large_01")
            .unwrap();
        let mut mat_tree = TreeCutting::from_config(
            PersistentActorId(2),
            None,
            Vec3::ZERO,
            large_01,
            RespawnPreset::Default,
        );
        let m_hit = mat_tree
            .apply_hit("Flint", 100.0, &mut rng, &reg)
            .unwrap();
        assert!(m_hit.felled_this_hit);
        assert_eq!(m_hit.phase, TreePhase::Falling);
        // At 60 deg/s cap, 90 degrees takes 1.5s
        assert!(mat_tree.tick(1.0, &mut rng, &reg).is_empty());
        let mat_drops = mat_tree.tick(0.5, &mut rng, &reg);
        assert_eq!(mat_tree.phase, TreePhase::Destroyed);
        assert_eq!(mat_drops[0].item, log_id);
        assert_eq!(mat_drops[0].amount, 6);
        assert_eq!(
            mat_drops[0].actor_class.as_deref(),
            Some("BP_Pickup_Log_PineLarge_C")
        );

        // 3. InstantBreakable mode: 1.0 HP, 3 chances of Stick @ 0.8
        let small_a = cat
            .tree_config("BP_InstantBreakableTree_Config_Pine_Small_a")
            .unwrap();
        let mut saw_sticks = 0;
        for seed in 1..=20_u64 {
            let mut r = DeterministicRng::new(seed);
            let mut inst = TreeCutting::from_config(
                PersistentActorId(10 + seed as u32),
                None,
                Vec3::ZERO,
                small_a,
                RespawnPreset::Quick,
            );
            let res = inst
                .apply_hit("Items.Equipment.Melee.Sword.Basic_Iron_Sword", 1.0, &mut r, &reg)
                .unwrap();
            assert!(res.destroyed_this_hit);
            assert_eq!(inst.phase, TreePhase::Destroyed);
            for d in &res.drops {
                assert_eq!(d.item, stick_id);
                assert!(d.amount <= 3);
                saw_sticks += d.amount;
            }
        }
        assert!(saw_sticks > 0, "InstantBreakable should drop sticks at 0.8");
    }

    #[test]
    fn staged_iron_rock_500hp_drops_3_ore_per_stage_at_07_04_01() {
        let reg = MstRegistry::builtin().unwrap();
        let cat = HarvestingCatalog::builtin().unwrap();
        let iron_cfg = cat.staged_rock(OreKind::Iron).unwrap();
        let iron_ore = reg.item_id("Iron_Ore").unwrap();
        assert_eq!(iron_cfg.max_hp, 500.0);

        let mut world = HarvestingWorld::new(77);
        let rock_id = world.spawn_rock(Vec3::new(5.0, 5.0, 0.0), iron_cfg);

        // Hatchet rejected on mineable rocks
        assert!(world
            .hit_rock(rock_id, "Items.Equipment.Melee.Hatchet.Iron_Hatchet", 150.0, &reg)
            .is_err());

        // Hit 1: 500 -> 350 (0.70 threshold) => 3 Iron_Ore
        let r1 = world
            .hit_rock(rock_id, "Items.Equipment.Melee.Pickaxe.Iron_Pickaxe", 150.0, &reg)
            .unwrap();
        assert_eq!(r1.remaining_hp, 350.0);
        assert_eq!(r1.triggered_stages, 1);
        assert!(!r1.destroyed_this_hit);
        assert_eq!(r1.drops.len(), 1);
        assert_eq!(r1.drops[0].item, iron_ore);
        assert_eq!(r1.drops[0].amount, 3);

        // Hit 2: 350 -> 200 (0.40 threshold) => 3 Iron_Ore
        let r2 = world
            .hit_rock(rock_id, "Items.Equipment.Melee.Pickaxe.Iron_Pickaxe", 150.0, &reg)
            .unwrap();
        assert_eq!(r2.remaining_hp, 200.0);
        assert_eq!(r2.triggered_stages, 2);
        assert_eq!(r2.drops[0].amount, 3);

        // Hit 3: 200 -> 50 (0.10 threshold) => 3 Iron_Ore
        let r3 = world
            .hit_rock(rock_id, "Items.Equipment.Melee.Pickaxe.Iron_Pickaxe", 150.0, &reg)
            .unwrap();
        assert_eq!(r3.remaining_hp, 50.0);
        assert_eq!(r3.triggered_stages, 3);
        assert_eq!(r3.drops[0].amount, 3);

        // Hit 4: 50 -> 0 => destroyed & queued for 120.0s respawn (Moderate)
        let r4 = world
            .hit_rock(rock_id, "Items.Equipment.Melee.Pickaxe.Iron_Pickaxe", 50.0, &reg)
            .unwrap();
        assert!(r4.destroyed_this_hit);
        assert!(r4.drops.is_empty());
        assert_eq!(world.respawn_manager.pending.len(), 1);
        assert_eq!(
            world.respawn_manager.pending[0].settings.respawn_time_s,
            120.0
        );
    }

    #[test]
    fn berry_bush_4_of_8_plucking_and_8_foliage_pickups() {
        let reg = MstRegistry::builtin().unwrap();
        let mut world = HarvestingWorld::new(99);
        let bush_id =
            world.spawn_berry_bush(Vec3::ZERO, BerryColor::Purple, RespawnPreset::Quick);
        assert_eq!(world.berry_bushes[&bush_id].active_berries(), 4);

        let purple_id = reg.item_id("Purpleberry").unwrap();
        for expected_left in (0_u32..4).rev() {
            let drop = world.pluck_berry(bush_id, None, &reg).unwrap();
            assert_eq!(drop.item, purple_id);
            assert_eq!(drop.amount, 1);
            if expected_left > 0 {
                assert_eq!(world.berry_bushes[&bush_id].active_berries(), expected_left);
            }
        }
        // Once all 4 berries plucked, bush enters respawn queue
        assert!(!world.berry_bushes.contains_key(&bush_id));
        assert_eq!(world.respawn_manager.pending.len(), 1);

        // Verify all 8 foliage pickups
        for kind in FoliagePickupKind::ALL {
            let fid = world.spawn_foliage_pickup(Vec3::ONE, kind, RespawnPreset::Quick);
            let drop = world.collect_foliage(fid, &reg).unwrap();
            assert_eq!(drop.item_row, kind.item_row());
            assert_eq!(drop.amount, 1);
            // Re-collecting fails because it's removed into respawn queue
            assert!(world.collect_foliage(fid, &reg).is_err());
        }
    }

    #[test]
    fn pda_respawn_proximity_suppression_and_inactivity_force_override() {
        let reg = MstRegistry::builtin().unwrap();
        let cat = HarvestingCatalog::builtin().unwrap();
        let debris = cat.tree_config("BP_Config_Debris").unwrap();

        let mut world = HarvestingWorld::new(2026);
        let key = IsmInstanceKey {
            mesh_group_id: 1,
            instance_index: 5,
        };
        let origin = Vec3::new(100.0, 200.0, 0.0);
        let actor_id = world
            .try_swap_ism_to_tree(key, origin, debris, RespawnPreset::Default)
            .unwrap();

        // Debris has delay 0.0s & mass 100.0 -> 1 hit destroys immediately & schedules 240s/480s Default respawn
        let hit = world
            .hit_tree(actor_id, "Hatchet", 50.0, &reg)
            .unwrap();
        assert!(hit.destroyed_this_hit);
        assert_eq!(world.respawn_manager.pending.len(), 1);

        // Player stands 4m away (within 10m block radius) for 250s -> suppressed past 240s!
        let blocking_player = [Vec3::new(104.0, 200.0, 0.0)];
        let ev1 = world.tick(250.0, &blocking_player, &reg);
        assert!(ev1.respawned.is_empty(), "player within 10m must suppress respawn");
        assert!(world.ism_swap.is_removed(key));

        // Still blocked at 470s...
        let ev2 = world.tick(220.0, &blocking_player, &reg);
        assert!(ev2.respawned.is_empty());

        // At 480s (max_inactivity_s = 480.0), inactivity timer forces respawn and restores ISM!
        let ev3 = world.tick(10.0, &blocking_player, &reg);
        assert_eq!(ev3.respawned.len(), 1);
        assert!(ev3.respawned[0].forced_by_inactivity);
        assert_eq!(ev3.respawned[0].ism_key, Some(key));
        assert!(!world.ism_swap.is_removed(key));

        // Also test scatter within 10m when unblocked on Moderate (120s, random_point_in_radius=true)
        let iron = cat.staged_rock(OreKind::Iron).unwrap();
        let rock_id = world.spawn_rock(origin, iron);
        world
            .hit_rock(rock_id, "Pickaxe", 500.0, &reg)
            .unwrap();
        let far_player = [Vec3::new(150.0, 200.0, 0.0)]; // 50m away
        let ev4 = world.tick(120.0, &far_player, &reg);
        assert_eq!(ev4.respawned.len(), 1);
        assert!(!ev4.respawned[0].forced_by_inactivity);
        let dist = (ev4.respawned[0].position - origin).length();
        assert!(dist <= 10.0 + 1e-4, "scattered respawn {dist}m must stay within 10m");

        // Verify GlobalSave Serialize/Deserialize roundtrip
        let saved = serde_json::to_string(&world).unwrap();
        let restored: HarvestingWorld = serde_json::from_str(&saved).unwrap();
        assert_eq!(world, restored);
    }

    #[test]
    fn chaos_and_staged_rocks_all_7_ores_plus_multistage_crossing_and_item_ids() {
        let reg = MstRegistry::builtin().unwrap();
        let cat = HarvestingCatalog::builtin().unwrap();
        let iron_pickaxe = reg.item_id("Iron_Pickaxe").unwrap();
        let iron_hatchet = reg.item_id("Iron_Hatchet").unwrap();

        // Verify all 7 ores resolve cleanly in DT_Items and both rock catalogs
        for ore in OreKind::ALL {
            assert!(reg.item_id(ore.item_row()).is_some());
            assert!(cat.chaos_rock(ore).is_some());
            assert!(cat.staged_rock(ore).is_some());
        }

        // Chaos Gold rock: mass 14000, force 1.2, 3 Gold_Ore
        let gold_cfg = cat.chaos_rock(OreKind::Gold).unwrap();
        let mut world = HarvestingWorld::new(333);
        let gold_id = world.spawn_rock(Vec3::ZERO, gold_cfg);
        assert!(world.hit_rock_item(gold_id, iron_hatchet, 100.0, &reg).is_err());

        // damage 100 => break_mult 11.0 => mass/hit = 100 * 11 * 1.2 = 1320 => 11 hits reaches 14520 >= 14000
        let mut gold_drops = Vec::new();
        for _ in 0..11 {
            let out = world.hit_rock_item(gold_id, iron_pickaxe, 100.0, &reg).unwrap();
            gold_drops.extend(out.drops);
        }
        assert_eq!(gold_drops.len(), 1);
        assert_eq!(gold_drops[0].item, reg.item_id("Gold_Ore").unwrap());
        assert_eq!(gold_drops[0].amount, 3);

        // Single huge hit crossing all 3 thresholds (0.7, 0.4, 0.1) emits 3 × 3 = 9 ore
        let copper_cfg = cat.staged_rock(OreKind::Copper).unwrap();
        let copper_id = world.spawn_rock(Vec3::X, copper_cfg);
        let out = world.hit_rock_item(copper_id, iron_pickaxe, 450.0, &reg).unwrap();
        assert_eq!(out.triggered_stages, 3);
        assert_eq!(out.drops.len(), 3);
        let total_copper: u32 = out.drops.iter().map(|d| d.amount).sum();
        assert_eq!(total_copper, 9);
    }

    #[test]
    fn all_five_berry_colors_and_all_five_respawn_presets() {
        let reg = MstRegistry::builtin().unwrap();
        let mut world = HarvestingWorld::new(555);
        for color in BerryColor::ALL {
            assert!(reg.item_id(color.item_row()).is_some());
            let bid = world.spawn_berry_bush(Vec3::ZERO, color, RespawnPreset::QuickInRadius);
            let active_idx = world.berry_bushes[&bid]
                .sockets
                .iter()
                .position(|&s| s)
                .unwrap();
            let empty_idx = world.berry_bushes[&bid]
                .sockets
                .iter()
                .position(|&s| !s)
                .unwrap();
            assert!(world.pluck_berry(bid, Some(empty_idx), &reg).is_err());
            let drop = world.pluck_berry(bid, Some(active_idx), &reg).unwrap();
            assert_eq!(drop.item_row, color.item_row());
            assert_eq!(world.berry_bushes[&bid].active_berries(), 3);
        }

        assert_eq!(RespawnPreset::Default.settings().respawn_time_s, 240.0);
        assert_eq!(RespawnPreset::Default.settings().max_inactivity_s, 480.0);
        assert_eq!(RespawnPreset::Moderate.settings().respawn_time_s, 120.0);
        assert_eq!(RespawnPreset::Quick.settings().respawn_time_s, 30.0);
        assert_eq!(RespawnPreset::QuickInRadius.settings().respawn_time_s, 10.0);
        assert!(RespawnPreset::QuickInRadius.settings().random_point_in_radius);
        assert_eq!(RespawnPreset::QuickTesting.settings().respawn_time_s, 10.0);
        assert_eq!(RespawnPreset::QuickTesting.settings().max_inactivity_s, 30.0);
    }
}
