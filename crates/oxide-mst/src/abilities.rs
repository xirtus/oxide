// SPDX-License-Identifier: MPL-2.0
//! `AC_PC_AbilityManager_Abstract` multi-bar active/passive abilities, 4-stage casts,
//! spatial delivery shapes, `TargetLockState`, and `WeaponCombatState` melee/ranged hit resolution.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::OnceLock;

use bevy_ecs::prelude::{Component, Event, Resource};
use bevy_math::Vec3;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::data::{EquipmentDef, ITEMS_JSON, LOOT_AND_VENDORS_JSON, MstRegistry};
use crate::ids::{DeterministicRng, ItemId, MstError, PersistentActorId, StatusEffectId};
use crate::inventory::JigsawContainer;
use crate::vitals::{HitBone, PlayerVitals};

/// Default ADS zoom blend time in MST (`0.25 s`).
pub const DEFAULT_ADS_ZOOM_TIME_S: f32 = 0.25;

/// Default raised-fists / unarmed guard-stance cooldown in MST (`2.5 s`).
pub const DEFAULT_RAISED_FISTS_COOLDOWN_S: f32 = 2.5;

/// Default unarmed/fists base damage (`DT_Equipment::Fists`).
pub const DEFAULT_FISTS_BASE_DAMAGE: f32 = 3.0;

#[derive(Clone, Debug)]
struct EquipmentCombatExtras {
    max_mag_rounds: u32,
    pellets_per_shot: u32,
    time_between_attacks_s: f32,
    aiming_fov: f32,
    range_m: f32,
    crit_chance: f32,
    crit_multiplier: f32,
    is_ranged: bool,
    accepted_fire_modes: Vec<FireMode>,
}

impl Default for EquipmentCombatExtras {
    fn default() -> Self {
        Self {
            max_mag_rounds: 1,
            pellets_per_shot: 1,
            time_between_attacks_s: 0.5,
            aiming_fov: 75.0,
            range_m: 2.5,
            crit_chance: 0.2,
            crit_multiplier: 2.0,
            is_ranged: false,
            accepted_fire_modes: vec![FireMode::Single],
        }
    }
}

static EQUIPMENT_EXTRAS_CACHE: OnceLock<HashMap<String, EquipmentCombatExtras>> = OnceLock::new();
static AMMO_DAMAGE_CACHE: OnceLock<HashMap<String, f32>> = OnceLock::new();

fn equipment_extras_cache() -> &'static HashMap<String, EquipmentCombatExtras> {
    EQUIPMENT_EXTRAS_CACHE.get_or_init(|| {
        let mut map = HashMap::new();
        let Ok(root) = serde_json::from_str::<Value>(LOOT_AND_VENDORS_JSON) else {
            return map;
        };
        let Some(eq_map) = root.get("equipment").and_then(Value::as_object) else {
            return map;
        };
        for (row_name, row) in eq_map {
            let mut ex = EquipmentCombatExtras {
                is_ranged: row
                    .get("Ranged")
                    .and_then(|r| r.get("IsRanged"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                ..EquipmentCombatExtras::default()
            };
            if let Some(modes) = row
                .get("Ranged")
                .and_then(|r| r.get("AcceptedFireModes"))
                .and_then(Value::as_array)
            {
                let parsed: Vec<FireMode> = modes
                    .iter()
                    .filter_map(Value::as_str)
                    .map(|s| match s {
                        "Automatic" => FireMode::Automatic,
                        "Burst" => FireMode::Burst,
                        _ => FireMode::Single,
                    })
                    .collect();
                if !parsed.is_empty() {
                    ex.accepted_fire_modes = parsed;
                }
            }
            if let Some(attrs) = row
                .get("AssignedAttributes")
                .and_then(|a| a.get("PersistentAttributes"))
                .and_then(|p| p.get("Attributes"))
                .and_then(Value::as_array)
            {
                for a in attrs {
                    let tag = a
                        .get("GameplayTag")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let Some(base) = a
                        .get("Attribute")
                        .and_then(|x| x.get("Base"))
                        .and_then(Value::as_f64)
                    else {
                        continue;
                    };
                    let val = base as f32;
                    match tag {
                        "Attribute.Persistent.Combat.Ranged.Max Rounds In Magazine" => {
                            ex.max_mag_rounds = (val as u32).max(1);
                        }
                        "Attribute.Persistent.Combat.Ranged.Amount Of Shots In One Fire" => {
                            ex.pellets_per_shot = (val as u32).max(1);
                        }
                        "Attribute.Persistent.Combat.Generic.Time Between Attacks" => {
                            if val > 0.0 {
                                ex.time_between_attacks_s = val;
                            }
                        }
                        "Attribute.Persistent.Combat.Ranged.Aiming FOV" => {
                            ex.aiming_fov = val;
                        }
                        "Attribute.Persistent.Combat.Ranged.Range" => {
                            ex.range_m = (val / 100.0).max(1.0);
                        }
                        "Attribute.Persistent.Combat.Generic.Critical Strike Chance" => {
                            ex.crit_chance = val.clamp(0.0, 1.0);
                        }
                        "Attribute.Persistent.Combat.Generic.Critical Strike Multiplier" => {
                            ex.crit_multiplier = val.max(1.0);
                        }
                        _ => {}
                    }
                }
            }
            map.insert(row_name.clone(), ex);
        }
        map
    })
}

fn ammo_damage_cache() -> &'static HashMap<String, f32> {
    AMMO_DAMAGE_CACHE.get_or_init(|| {
        let mut map = HashMap::new();
        let Ok(root) = serde_json::from_str::<HashMap<String, Value>>(ITEMS_JSON) else {
            return map;
        };
        for (row_name, row) in root {
            if let Some(attrs) = row
                .get("AssignedAttributes")
                .and_then(|a| a.get("PersistentAttributes"))
                .and_then(|p| p.get("Attributes"))
                .and_then(Value::as_array)
            {
                for a in attrs {
                    let tag = a
                        .get("GameplayTag")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    if tag == "Attribute.Persistent.Combat.Generic.Base Damage"
                        && let Some(base) = a
                            .get("Attribute")
                            .and_then(|x| x.get("Base"))
                            .and_then(Value::as_f64)
                    {
                        map.insert(row_name.clone(), base as f32);
                    }
                }
            }
        }
        map
    })
}

/// 4-stage ability cast lifecycle (`Windup -> Channeling -> Active -> Recovery -> Idle`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AbilityCastStage {
    #[default]
    Idle,
    Windup,
    Channeling,
    Active,
    Recovery,
}

/// Spatial delivery geometry for active abilities.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum AbilityShape {
    SingleTarget,
    AoeSphere { radius_m: f32 },
    AoeCone { range_m: f32, half_angle_deg: f32 },
    Beam { range_m: f32, width_m: f32 },
    Summon { max_count: u32 },
}

impl AbilityShape {
    /// Evaluate whether `target_pos` falls inside this spatial delivery shape from `(origin, forward)`.
    #[must_use]
    pub fn contains_point(
        self,
        origin: [f32; 3],
        forward: [f32; 3],
        target_pos: [f32; 3],
        max_range_m: f32,
    ) -> bool {
        let o = Vec3::from_array(origin);
        let t = Vec3::from_array(target_pos);
        let delta = t - o;
        let dist = delta.length();

        match self {
            Self::SingleTarget => dist <= max_range_m,
            Self::AoeSphere { radius_m } => dist <= radius_m.max(0.0),
            Self::AoeCone {
                range_m,
                half_angle_deg,
            } => {
                if dist > range_m.max(0.0) {
                    return false;
                }
                if dist <= 1e-5 {
                    return true;
                }
                let fwd = Vec3::from_array(forward).normalize_or_zero();
                if fwd.length_squared() <= 1e-6 {
                    return false;
                }
                let dir = delta / dist;
                let cos_thresh = half_angle_deg.clamp(0.0, 180.0).to_radians().cos();
                fwd.dot(dir) >= cos_thresh - 1e-5
            }
            Self::Beam { range_m, width_m } => {
                let fwd = Vec3::from_array(forward).normalize_or_zero();
                if fwd.length_squared() <= 1e-6 {
                    return false;
                }
                let along = delta.dot(fwd);
                if along < 0.0 || along > range_m.max(0.0) {
                    return false;
                }
                let perp = delta - fwd * along;
                perp.length() <= (width_m.max(0.0) * 0.5)
            }
            Self::Summon { .. } => dist <= max_range_m,
        }
    }
}

/// Static definition of an active or passive ability (`AC_PC_AbilityManager_Abstract`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AbilityDef {
    pub id: u32,
    pub tag: String,
    pub name: String,
    pub is_passive: bool,
    pub shape: AbilityShape,
    pub range_m: f32,
    pub windup_s: f32,
    pub channel_s: f32,
    pub active_s: f32,
    pub recovery_s: f32,
    pub cooldown_s: f32,
    pub mana_cost: f32,
    pub stamina_cost: f32,
    pub base_damage: f32,
    pub heal_amount: f32,
    pub applies_status: Option<StatusEffectId>,
}

impl Default for AbilityDef {
    fn default() -> Self {
        Self {
            id: 0,
            tag: String::new(),
            name: String::new(),
            is_passive: false,
            shape: AbilityShape::SingleTarget,
            range_m: 10.0,
            windup_s: 0.25,
            channel_s: 0.0,
            active_s: 0.1,
            recovery_s: 0.2,
            cooldown_s: 2.0,
            mana_cost: 15.0,
            stamina_cost: 0.0,
            base_damage: 25.0,
            heal_amount: 0.0,
            applies_status: None,
        }
    }
}

/// Catalog of registered [`AbilityDef`] definitions (`Resource`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Resource)]
pub struct AbilityCatalog {
    pub abilities: BTreeMap<u32, AbilityDef>,
}

impl AbilityCatalog {
    /// Register or overwrite an [`AbilityDef`].
    pub fn register(&mut self, def: AbilityDef) {
        self.abilities.insert(def.id, def);
    }

    /// Lookup an [`AbilityDef`] by ID.
    #[inline]
    #[must_use]
    pub fn get(&self, id: u32) -> Option<&AbilityDef> {
        self.abilities.get(&id)
    }
}

/// Stage transition event emitted by [`AbilityBar::tick`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Event)]
pub struct AbilityStageEvent {
    pub ability_id: u32,
    pub from: AbilityCastStage,
    pub to: AbilityCastStage,
}

/// Multi-bar active + passive ability manager (`AC_PC_AbilityManager_Abstract`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Component)]
pub struct AbilityBar {
    pub bars: Vec<Vec<Option<u32>>>,
    pub active_bar: usize,
    pub passive_slots: Vec<Option<u32>>,
    pub known_abilities: BTreeSet<u32>,
    pub cooldowns: BTreeMap<u32, f32>,
    pub cast_stage: AbilityCastStage,
    pub casting_ability: Option<u32>,
    pub stage_elapsed_s: f32,
    pub active_summons: u32,
}

impl Default for AbilityBar {
    fn default() -> Self {
        Self::new(3, 4, 3)
    }
}

impl AbilityBar {
    /// Construct a multi-bar ability manager (`num_bars × slots_per_bar` active + `passive_count` passives).
    #[must_use]
    pub fn new(num_bars: usize, slots_per_bar: usize, passive_count: usize) -> Self {
        Self {
            bars: vec![vec![None; slots_per_bar.max(1)]; num_bars.max(1)],
            active_bar: 0,
            passive_slots: vec![None; passive_count],
            known_abilities: BTreeSet::new(),
            cooldowns: BTreeMap::new(),
            cast_stage: AbilityCastStage::Idle,
            casting_ability: None,
            stage_elapsed_s: 0.0,
            active_summons: 0,
        }
    }

    /// Grant/learn an ability ID so it can be slotted and cast.
    pub fn grant_ability(&mut self, ability_id: u32) {
        self.known_abilities.insert(ability_id);
    }

    /// Assign an ability to `(bar, slot)`, automatically learning it if needed.
    pub fn assign_active(
        &mut self,
        bar: usize,
        slot: usize,
        ability_id: u32,
    ) -> Result<(), MstError> {
        let bar_vec = self.bars.get_mut(bar).ok_or_else(|| {
            MstError::RuleViolation(format!("ability bar index {bar} out of range"))
        })?;
        let cell = bar_vec.get_mut(slot).ok_or_else(|| {
            MstError::RuleViolation(format!("ability slot index {slot} out of range"))
        })?;
        self.known_abilities.insert(ability_id);
        *cell = Some(ability_id);
        Ok(())
    }

    /// Assign a passive ability to `passive_slots[slot]`.
    pub fn assign_passive(&mut self, slot: usize, ability_id: u32) -> Result<(), MstError> {
        let cell = self.passive_slots.get_mut(slot).ok_or_else(|| {
            MstError::RuleViolation(format!("passive slot index {slot} out of range"))
        })?;
        self.known_abilities.insert(ability_id);
        *cell = Some(ability_id);
        Ok(())
    }

    /// Switch active ability bar (`0..bars.len()`).
    pub fn switch_bar(&mut self, bar: usize) -> Result<(), MstError> {
        if bar >= self.bars.len() {
            return Err(MstError::RuleViolation(format!(
                "ability bar index {bar} out of range"
            )));
        }
        self.active_bar = bar;
        Ok(())
    }

    /// Currently active bar slice.
    #[must_use]
    pub fn current_bar(&self) -> &[Option<u32>] {
        self.bars
            .get(self.active_bar)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    /// Remaining cooldown seconds for `ability_id` (`0.0` if ready).
    #[inline]
    #[must_use]
    pub fn cooldown_remaining(&self, ability_id: u32) -> f32 {
        self.cooldowns.get(&ability_id).copied().unwrap_or(0.0)
    }

    /// Whether `ability_id` is currently on cooldown.
    #[inline]
    #[must_use]
    pub fn is_on_cooldown(&self, ability_id: u32) -> bool {
        self.cooldown_remaining(ability_id) > 0.0
    }

    /// Validate whether `ability_id` can be cast right now against `vitals` and `def`.
    pub fn can_cast(
        &self,
        ability_id: u32,
        vitals: &PlayerVitals,
        def: &AbilityDef,
    ) -> Result<(), MstError> {
        if vitals.dead || vitals.downed {
            return Err(MstError::RuleViolation(
                "cannot cast ability while dead or downed".to_string(),
            ));
        }
        if def.is_passive {
            return Err(MstError::RuleViolation(
                "passive abilities cannot be actively cast".to_string(),
            ));
        }
        if !self.known_abilities.contains(&ability_id) {
            return Err(MstError::RuleViolation(format!(
                "ability {ability_id} is not known"
            )));
        }
        if self.cast_stage != AbilityCastStage::Idle {
            return Err(MstError::RuleViolation(format!(
                "cannot cast ability {ability_id} while in stage {:?}",
                self.cast_stage
            )));
        }
        if self.is_on_cooldown(ability_id) {
            return Err(MstError::RuleViolation(format!(
                "ability {ability_id} is on cooldown ({:.2}s remaining)",
                self.cooldown_remaining(ability_id)
            )));
        }
        if vitals.mana < def.mana_cost {
            return Err(MstError::RuleViolation(format!(
                "insufficient mana: need {}, have {}",
                def.mana_cost, vitals.mana
            )));
        }
        if vitals.stamina < def.stamina_cost {
            return Err(MstError::RuleViolation(format!(
                "insufficient stamina: need {}, have {}",
                def.stamina_cost, vitals.stamina
            )));
        }
        if let AbilityShape::Summon { max_count } = def.shape
            && self.active_summons >= max_count
        {
            return Err(MstError::RuleViolation(format!(
                "summon cap {max_count} already reached"
            )));
        }
        Ok(())
    }

    /// Begin casting an ability by ID, spending mana/stamina and entering the first non-zero cast stage.
    pub fn begin_cast(
        &mut self,
        ability_id: u32,
        vitals: &mut PlayerVitals,
        def: &AbilityDef,
    ) -> Result<AbilityCastStage, MstError> {
        self.can_cast(ability_id, vitals, def)?;

        if def.mana_cost > 0.0 {
            let _ = vitals.spend_mana(def.mana_cost);
        }
        if def.stamina_cost > 0.0 {
            let _ = vitals.spend_stamina(def.stamina_cost);
        }
        if def.cooldown_s > 0.0 {
            self.cooldowns.insert(ability_id, def.cooldown_s);
        }
        if let AbilityShape::Summon { max_count } = def.shape {
            self.active_summons = (self.active_summons + 1).min(max_count);
        }

        let initial_stage = Self::first_stage_for(def);
        self.cast_stage = initial_stage;
        self.casting_ability = (initial_stage != AbilityCastStage::Idle).then_some(ability_id);
        self.stage_elapsed_s = 0.0;
        Ok(initial_stage)
    }

    /// Cast whatever ability sits in `(self.active_bar, slot)`.
    pub fn cast_active_slot(
        &mut self,
        slot: usize,
        vitals: &mut PlayerVitals,
        catalog: &AbilityCatalog,
    ) -> Result<AbilityCastStage, MstError> {
        let ability_id = self
            .current_bar()
            .get(slot)
            .copied()
            .flatten()
            .ok_or_else(|| {
                MstError::RuleViolation(format!("no ability assigned in bar slot {slot}"))
            })?;
        let def = catalog.get(ability_id).ok_or_else(|| MstError::UnknownId {
            kind: "ability",
            key: ability_id.to_string(),
        })?;
        self.begin_cast(ability_id, vitals, def)
    }

    /// Interrupt an active cast and return immediately to [`AbilityCastStage::Idle`].
    pub fn interrupt_cast(&mut self) {
        self.cast_stage = AbilityCastStage::Idle;
        self.casting_ability = None;
        self.stage_elapsed_s = 0.0;
    }

    /// Advance cooldowns and the 4-stage cast state machine by `dt_s`.
    pub fn tick(&mut self, dt_s: f32, catalog: &AbilityCatalog) -> Vec<AbilityStageEvent> {
        let mut events = Vec::new();
        if !dt_s.is_finite() || dt_s <= 0.0 {
            return events;
        }

        // Tick cooldowns
        let mut finished = Vec::new();
        for (&id, rem) in &mut self.cooldowns {
            *rem -= dt_s;
            if *rem <= 0.0 {
                finished.push(id);
            }
        }
        for id in finished {
            self.cooldowns.remove(&id);
        }

        // Advance cast stage machine
        let Some(ability_id) = self.casting_ability else {
            return events;
        };
        let Some(def) = catalog.get(ability_id) else {
            self.interrupt_cast();
            return events;
        };

        let mut remaining_dt = dt_s;
        while self.cast_stage != AbilityCastStage::Idle && remaining_dt > 0.0 {
            let dur = Self::stage_duration(self.cast_stage, def);
            let left_in_stage = (dur - self.stage_elapsed_s).max(0.0);
            if remaining_dt + 1e-6 >= left_in_stage {
                remaining_dt = (remaining_dt - left_in_stage).max(0.0);
                let prev = self.cast_stage;
                let next = Self::next_stage_for(prev, def);
                self.cast_stage = next;
                self.stage_elapsed_s = 0.0;
                events.push(AbilityStageEvent {
                    ability_id,
                    from: prev,
                    to: next,
                });
                if next == AbilityCastStage::Idle {
                    self.casting_ability = None;
                    break;
                }
            } else {
                self.stage_elapsed_s += remaining_dt;
                break;
            }
        }

        events
    }

    /// Filter spatial targets matching `def.shape` from `(caster_pos, caster_forward)`.
    #[must_use]
    pub fn collect_targets(
        def: &AbilityDef,
        caster_pos: [f32; 3],
        caster_forward: [f32; 3],
        candidates: &[TargetCandidate],
    ) -> Vec<PersistentActorId> {
        let mut matched: Vec<(f32, PersistentActorId)> = candidates
            .iter()
            .filter(|c| c.alive)
            .filter(|c| def.shape.contains_point(caster_pos, caster_forward, c.position, def.range_m))
            .map(|c| {
                let d = (Vec3::from_array(c.position) - Vec3::from_array(caster_pos)).length();
                (d, c.id)
            })
            .collect();
        matched.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
        if matches!(def.shape, AbilityShape::SingleTarget) {
            matched.truncate(1);
        }
        matched.into_iter().map(|(_, id)| id).collect()
    }

    fn stage_duration(stage: AbilityCastStage, def: &AbilityDef) -> f32 {
        match stage {
            AbilityCastStage::Idle => 0.0,
            AbilityCastStage::Windup => def.windup_s.max(0.0),
            AbilityCastStage::Channeling => def.channel_s.max(0.0),
            AbilityCastStage::Active => def.active_s.max(0.0),
            AbilityCastStage::Recovery => def.recovery_s.max(0.0),
        }
    }

    fn first_stage_for(def: &AbilityDef) -> AbilityCastStage {
        if def.windup_s > 0.0 {
            AbilityCastStage::Windup
        } else if def.channel_s > 0.0 {
            AbilityCastStage::Channeling
        } else if def.active_s > 0.0 {
            AbilityCastStage::Active
        } else if def.recovery_s > 0.0 {
            AbilityCastStage::Recovery
        } else {
            AbilityCastStage::Idle
        }
    }

    fn next_stage_for(current: AbilityCastStage, def: &AbilityDef) -> AbilityCastStage {
        match current {
            AbilityCastStage::Idle => AbilityCastStage::Idle,
            AbilityCastStage::Windup => {
                if def.channel_s > 0.0 {
                    AbilityCastStage::Channeling
                } else if def.active_s > 0.0 {
                    AbilityCastStage::Active
                } else if def.recovery_s > 0.0 {
                    AbilityCastStage::Recovery
                } else {
                    AbilityCastStage::Idle
                }
            }
            AbilityCastStage::Channeling => {
                if def.active_s > 0.0 {
                    AbilityCastStage::Active
                } else if def.recovery_s > 0.0 {
                    AbilityCastStage::Recovery
                } else {
                    AbilityCastStage::Idle
                }
            }
            AbilityCastStage::Active => {
                if def.recovery_s > 0.0 {
                    AbilityCastStage::Recovery
                } else {
                    AbilityCastStage::Idle
                }
            }
            AbilityCastStage::Recovery => AbilityCastStage::Idle,
        }
    }
}

/// Target candidate descriptor passed to [`TargetLockState`] and ability spatial queries.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct TargetCandidate {
    pub id: PersistentActorId,
    pub position: [f32; 3],
    pub alive: bool,
}

/// Nearest-in-cone target lock state (`Lose Lock Distance = 20.0 m`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Component)]
pub struct TargetLockState {
    pub locked_target: Option<PersistentActorId>,
    pub max_range_m: f32,
    pub max_angle_deg: f32,
}

impl Default for TargetLockState {
    fn default() -> Self {
        Self {
            locked_target: None,
            max_range_m: 20.0,
            max_angle_deg: 45.0,
        }
    }
}

impl TargetLockState {
    /// Acquire the nearest alive candidate inside `(max_range_m, max_angle_deg)` cone.
    pub fn acquire_nearest(
        &mut self,
        origin: [f32; 3],
        forward: [f32; 3],
        candidates: &[TargetCandidate],
    ) -> Option<PersistentActorId> {
        let o = Vec3::from_array(origin);
        let fwd = Vec3::from_array(forward).normalize_or_zero();
        if fwd.length_squared() <= 1e-6 {
            self.locked_target = None;
            return None;
        }
        let cos_limit = self.max_angle_deg.clamp(0.0, 180.0).to_radians().cos();

        let mut best: Option<(f32, f32, PersistentActorId)> = None;
        for c in candidates {
            if !c.alive {
                continue;
            }
            let delta = Vec3::from_array(c.position) - o;
            let dist = delta.length();
            if dist <= 1e-5 || dist > self.max_range_m {
                continue;
            }
            let dot = fwd.dot(delta / dist);
            if dot < cos_limit - 1e-5 {
                continue;
            }
            let replace = match best {
                None => true,
                Some((best_dist, best_dot, best_id)) => {
                    dist < best_dist - 1e-4
                        || ((dist - best_dist).abs() <= 1e-4
                            && (dot > best_dot + 1e-4
                                || ((dot - best_dot).abs() <= 1e-4 && c.id < best_id)))
                }
            };
            if replace {
                best = Some((dist, dot, c.id));
            }
        }

        self.locked_target = best.map(|(_, _, id)| id);
        self.locked_target
    }

    /// Validate active lock; clears `locked_target` if dead, missing, or beyond `max_range_m`.
    pub fn validate_or_break(
        &mut self,
        origin: [f32; 3],
        candidates: &[TargetCandidate],
    ) -> bool {
        let Some(id) = self.locked_target else {
            return false;
        };
        let o = Vec3::from_array(origin);
        let keep = candidates.iter().any(|c| {
            c.id == id
                && c.alive
                && (Vec3::from_array(c.position) - o).length() <= self.max_range_m
        });
        if !keep {
            self.locked_target = None;
        }
        keep
    }

    /// Clear any active target lock.
    pub fn unlock(&mut self) {
        self.locked_target = None;
    }
}

/// Ranged firearm / bow firing mode (`E_FireMode`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FireMode {
    #[default]
    Single,
    Burst,
    Automatic,
}

/// Hit resolution event emitted by [`WeaponCombatState::resolve_hit`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Event)]
pub struct CombatHitEvent {
    pub attacker: PersistentActorId,
    pub target: PersistentActorId,
    pub raw_damage: f32,
    pub bone: HitBone,
    pub final_damage: f32,
}

/// Player/actor combat state managing melee combos, raised-fists cooldown (`2.5 s`),
/// ranged ammo against `MstRegistry::equipment` & `MstRegistry::ammo`, ADS zoom (`0.25 s`),
/// reload, and hit resolution.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Component)]
pub struct WeaponCombatState {
    pub equipped_weapon: Option<ItemId>,
    pub mag_rounds: u32,
    pub max_mag_rounds: u32,
    pub loaded_ammo: Option<ItemId>,
    pub fire_mode: FireMode,
    pub attack_cooldown_s: f32,
    pub time_between_attacks_s: f32,
    pub reload_remaining_s: f32,
    pub reload_duration_s: f32,
    pub ads_active: bool,
    pub ads_alpha: f32,
    pub ads_zoom_time_s: f32,
    pub combo_index: u8,
    pub combo_window_s: f32,
    pub raised_fists: bool,
    pub raised_fists_cooldown_s: f32,
    pub raised_fists_remaining_s: f32,
    pub rng: DeterministicRng,
}

impl Default for WeaponCombatState {
    fn default() -> Self {
        Self {
            equipped_weapon: None,
            mag_rounds: 0,
            max_mag_rounds: 1,
            loaded_ammo: None,
            fire_mode: FireMode::Single,
            attack_cooldown_s: 0.0,
            time_between_attacks_s: 0.5,
            reload_remaining_s: 0.0,
            reload_duration_s: 1.8,
            ads_active: false,
            ads_alpha: 0.0,
            ads_zoom_time_s: DEFAULT_ADS_ZOOM_TIME_S,
            combo_index: 0,
            combo_window_s: 0.0,
            raised_fists: false,
            raised_fists_cooldown_s: DEFAULT_RAISED_FISTS_COOLDOWN_S,
            raised_fists_remaining_s: 0.0,
            rng: DeterministicRng::new(0x434F_4D42_4154_3031),
        }
    }
}

impl WeaponCombatState {
    /// Lookup [`EquipmentDef`] for the currently equipped weapon (or explicit `weapon_item`).
    #[must_use]
    pub fn find_equipment_def(
        weapon_item: Option<ItemId>,
        registry: &MstRegistry,
    ) -> Option<&EquipmentDef> {
        let item = weapon_item?;
        registry.equipment.iter().find(|e| e.linked_item == item)
    }

    /// Equip a weapon item, updating magazine capacity, cadence, and clearing reload/ADS state.
    pub fn equip_weapon(&mut self, weapon_item: Option<ItemId>, registry: &MstRegistry) {
        self.equipped_weapon = weapon_item;
        self.mag_rounds = 0;
        self.loaded_ammo = None;
        self.reload_remaining_s = 0.0;
        self.ads_active = false;
        self.ads_alpha = 0.0;
        self.combo_index = 0;
        self.combo_window_s = 0.0;
        self.raised_fists = false;
        self.raised_fists_remaining_s = 0.0;

        if let Some(eq) = Self::find_equipment_def(weapon_item, registry)
            && let Some(ex) = equipment_extras_cache().get(&eq.row_name)
        {
            self.max_mag_rounds = ex.max_mag_rounds;
            self.time_between_attacks_s = ex.time_between_attacks_s;
            self.fire_mode = ex
                .accepted_fire_modes
                .first()
                .copied()
                .unwrap_or(FireMode::Single);
        } else {
            self.max_mag_rounds = 1;
            self.time_between_attacks_s = 0.5;
            self.fire_mode = FireMode::Single;
        }
    }

    /// Toggle Aim Down Sights (`ads_active`); returns whether the equipped weapon supports ADS.
    pub fn set_ads(&mut self, aiming: bool, registry: &MstRegistry) -> bool {
        let has_ads = Self::find_equipment_def(self.equipped_weapon, registry)
            .is_some_and(|e| e.has_ads);
        if aiming && !has_ads {
            self.ads_active = false;
            return false;
        }
        self.ads_active = aiming;
        true
    }

    /// Cycle through accepted fire modes for the equipped weapon (`Single / Burst / Automatic`).
    pub fn toggle_fire_mode(&mut self, registry: &MstRegistry) -> FireMode {
        let Some(eq) = Self::find_equipment_def(self.equipped_weapon, registry) else {
            return self.fire_mode;
        };
        let Some(ex) = equipment_extras_cache().get(&eq.row_name) else {
            return self.fire_mode;
        };
        if ex.accepted_fire_modes.len() <= 1 {
            return self.fire_mode;
        }
        let pos = ex
            .accepted_fire_modes
            .iter()
            .position(|&m| m == self.fire_mode)
            .unwrap_or(0);
        self.fire_mode = ex.accepted_fire_modes[(pos + 1) % ex.accepted_fire_modes.len()];
        self.fire_mode
    }

    /// Find the first compatible ammo item currently present in `inventory` for the equipped weapon.
    #[must_use]
    pub fn find_compatible_ammo_in_inventory(
        &self,
        inventory: &JigsawContainer,
        registry: &MstRegistry,
    ) -> Option<ItemId> {
        let eq = Self::find_equipment_def(self.equipped_weapon, registry)?;
        if !eq.requires_ammo {
            return None;
        }
        for ammo_tag in &eq.accepted_ammo_tags {
            if let Some(ammo_def) = registry
                .ammo
                .iter()
                .find(|a| a.ammo_tag.eq_ignore_ascii_case(ammo_tag))
                && ammo_def.linked_item.is_valid()
                && inventory.count_item(ammo_def.linked_item) > 0
            {
                return Some(ammo_def.linked_item);
            }
        }
        None
    }

    /// Start a timed reload if compatible ammo is in `inventory` and magazine is not full.
    pub fn start_reload(
        &mut self,
        inventory: &JigsawContainer,
        registry: &MstRegistry,
    ) -> Result<(), MstError> {
        if self.reload_remaining_s > 0.0 {
            return Err(MstError::RuleViolation("already reloading".to_string()));
        }
        let eq = Self::find_equipment_def(self.equipped_weapon, registry).ok_or_else(|| {
            MstError::RuleViolation("no weapon equipped for reload".to_string())
        })?;
        if !eq.requires_ammo {
            return Err(MstError::RuleViolation(format!(
                "weapon '{}' does not require ammo",
                eq.row_name
            )));
        }
        if self.mag_rounds >= self.max_mag_rounds {
            return Err(MstError::RuleViolation("magazine is already full".to_string()));
        }
        if self
            .find_compatible_ammo_in_inventory(inventory, registry)
            .is_none()
        {
            return Err(MstError::RuleViolation(
                "no compatible ammunition in inventory".to_string(),
            ));
        }
        self.reload_remaining_s = self.reload_duration_s;
        self.ads_active = false;
        Ok(())
    }

    /// Immediately complete reload by transferring compatible ammo from `inventory` into the magazine.
    pub fn complete_reload(
        &mut self,
        inventory: &mut JigsawContainer,
        registry: &MstRegistry,
    ) -> Result<u32, MstError> {
        let eq = Self::find_equipment_def(self.equipped_weapon, registry).ok_or_else(|| {
            MstError::RuleViolation("no weapon equipped for reload".to_string())
        })?;
        if !eq.requires_ammo {
            return Err(MstError::RuleViolation(format!(
                "weapon '{}' does not require ammo",
                eq.row_name
            )));
        }
        let needed = self.max_mag_rounds.saturating_sub(self.mag_rounds);
        if needed == 0 {
            return Ok(0);
        }
        let ammo_item = self
            .find_compatible_ammo_in_inventory(inventory, registry)
            .ok_or_else(|| {
                MstError::RuleViolation("no compatible ammunition in inventory".to_string())
            })?;
        let avail = inventory.count_item(ammo_item);
        let take = needed.min(avail);
        if take == 0 {
            return Err(MstError::RuleViolation(
                "no compatible ammunition available".to_string(),
            ));
        }
        inventory.remove_item_qty(ammo_item, take)?;
        self.mag_rounds += take;
        self.loaded_ammo = Some(ammo_item);
        self.reload_remaining_s = 0.0;
        Ok(take)
    }

    /// Fire the equipped ranged weapon, consuming magazine ammo (or drawing single arrow/round
    /// from `inventory` when `max_mag_rounds == 1`). Returns rounds/pellets fired.
    pub fn fire_ranged(
        &mut self,
        inventory: &mut JigsawContainer,
        registry: &MstRegistry,
    ) -> Result<u32, MstError> {
        if self.reload_remaining_s > 0.0 {
            return Err(MstError::RuleViolation("cannot fire while reloading".to_string()));
        }
        if self.attack_cooldown_s > 0.0 {
            return Err(MstError::RuleViolation("weapon on attack cooldown".to_string()));
        }
        let eq = Self::find_equipment_def(self.equipped_weapon, registry).ok_or_else(|| {
            MstError::RuleViolation("no ranged weapon equipped".to_string())
        })?;
        let ex = equipment_extras_cache()
            .get(&eq.row_name)
            .cloned()
            .unwrap_or_default();
        if !ex.is_ranged && !eq.requires_ammo {
            return Err(MstError::RuleViolation(format!(
                "weapon '{}' is not ranged",
                eq.row_name
            )));
        }

        if eq.requires_ammo {
            let rounds_to_spend = match self.fire_mode {
                FireMode::Burst => 3.min(self.mag_rounds.max(1)),
                FireMode::Single | FireMode::Automatic => 1,
            };
            if self.mag_rounds >= rounds_to_spend {
                self.mag_rounds -= rounds_to_spend;
            } else if self.mag_rounds > 0 {
                self.mag_rounds = 0;
            } else if self.max_mag_rounds <= 1 {
                // Single-round weapons (e.g. Wooden_Bow / Legend_Bow) draw 1 arrow from inventory.
                let ammo_item = self
                    .find_compatible_ammo_in_inventory(inventory, registry)
                    .ok_or_else(|| {
                        MstError::RuleViolation("no compatible ammunition in inventory".to_string())
                    })?;
                inventory.remove_item_qty(ammo_item, 1)?;
                self.loaded_ammo = Some(ammo_item);
            } else {
                return Err(MstError::RuleViolation(
                    "magazine empty; reload required".to_string(),
                ));
            }
        }

        self.attack_cooldown_s = ex.time_between_attacks_s;
        Ok(ex.pellets_per_shot)
    }

    /// Perform a melee combo swing (or unarmed punch activating the `2.5 s` raised-fists timer).
    /// Returns raw swing damage before hit-bone crits.
    pub fn melee_swing(&mut self, registry: &MstRegistry) -> Result<f32, MstError> {
        if self.attack_cooldown_s > 0.0 {
            return Err(MstError::RuleViolation("melee swing on cooldown".to_string()));
        }

        let eq = Self::find_equipment_def(self.equipped_weapon, registry);
        let is_fists = eq.is_none_or(|e| e.row_name == "Fists" || e.row_name == "Unarmed");

        if is_fists {
            self.raised_fists = true;
            self.raised_fists_remaining_s = self.raised_fists_cooldown_s;
        }

        let base = eq.map_or(DEFAULT_FISTS_BASE_DAMAGE, |e| e.base_damage);
        let combo_mult = match self.combo_index {
            0 => 1.0,
            1 => 1.15,
            _ => 1.35,
        };
        self.combo_index = (self.combo_index + 1) % 3;
        self.combo_window_s = 1.5;
        self.attack_cooldown_s = eq
            .and_then(|e| equipment_extras_cache().get(&e.row_name))
            .map_or(0.5, |ex| ex.time_between_attacks_s);

        Ok(base * combo_mult)
    }

    /// Advance combat timers: cooldowns, combo window, `2.5 s` raised-fists decay, `0.25 s` ADS zoom,
    /// and active reload completion when `inventory` is provided.
    pub fn tick(
        &mut self,
        dt_s: f32,
        inventory: Option<&mut JigsawContainer>,
        registry: &MstRegistry,
    ) {
        if !dt_s.is_finite() || dt_s <= 0.0 {
            return;
        }

        self.attack_cooldown_s = (self.attack_cooldown_s - dt_s).max(0.0);

        if self.combo_window_s > 0.0 {
            self.combo_window_s = (self.combo_window_s - dt_s).max(0.0);
            if self.combo_window_s == 0.0 {
                self.combo_index = 0;
            }
        }

        if self.raised_fists {
            self.raised_fists_remaining_s = (self.raised_fists_remaining_s - dt_s).max(0.0);
            if self.raised_fists_remaining_s == 0.0 {
                self.raised_fists = false;
                self.combo_index = 0;
            }
        }

        let ads_rate = if self.ads_zoom_time_s > 0.0 {
            dt_s / self.ads_zoom_time_s
        } else {
            1.0
        };
        if self.ads_active {
            self.ads_alpha = (self.ads_alpha + ads_rate).min(1.0);
        } else {
            self.ads_alpha = (self.ads_alpha - ads_rate).max(0.0);
        }

        if self.reload_remaining_s > 0.0 {
            self.reload_remaining_s = (self.reload_remaining_s - dt_s).max(0.0);
            if self.reload_remaining_s == 0.0
                && let Some(inv) = inventory
            {
                let _ = self.complete_reload(inv, registry);
            }
        }
    }

    /// Compute current weapon + loaded ammo raw damage before bone/armor multipliers.
    #[must_use]
    pub fn current_raw_damage(&self, registry: &MstRegistry) -> f32 {
        let eq_dmg = Self::find_equipment_def(self.equipped_weapon, registry)
            .map_or(DEFAULT_FISTS_BASE_DAMAGE, |e| e.base_damage);
        let ammo_bonus = self
            .loaded_ammo
            .and_then(|aid| registry.item(aid))
            .and_then(|d| ammo_damage_cache().get(&d.row_name).copied())
            .unwrap_or(0.0);
        eq_dmg + ammo_bonus
    }

    /// Resolve a hit from `attacker` against `target`'s [`PlayerVitals`] on `bone`,
    /// returning [`CombatHitEvent`].
    pub fn resolve_hit(
        &self,
        attacker: PersistentActorId,
        target: PersistentActorId,
        target_vitals: &mut PlayerVitals,
        bone: HitBone,
        registry: &MstRegistry,
    ) -> CombatHitEvent {
        let raw_damage = self.current_raw_damage(registry);
        Self::resolve_hit_with_raw(attacker, target, raw_damage, target_vitals, bone)
    }

    /// Resolve a hit with an explicit `raw_damage` (e.g. from combo melee or ability payload).
    pub fn resolve_hit_with_raw(
        attacker: PersistentActorId,
        target: PersistentActorId,
        raw_damage: f32,
        target_vitals: &mut PlayerVitals,
        bone: HitBone,
    ) -> CombatHitEvent {
        let armor = target_vitals.armor.max(0.0);
        let armor_factor = 100.0 / (100.0 + armor);
        let mitigated_raw = raw_damage.max(0.0) * armor_factor;
        let report = target_vitals.apply_damage(mitigated_raw, bone);
        CombatHitEvent {
            attacker,
            target,
            raw_damage,
            bone,
            final_damage: report.scaled_damage,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::QualityTier;

    fn reg() -> MstRegistry {
        MstRegistry::builtin().expect("builtin registry")
    }

    #[test]
    fn multi_bar_four_stage_ability_cast_cooldown_and_shapes() {
        let mut cat = AbilityCatalog::default();
        let fireball = AbilityDef {
            id: 1,
            tag: "Ability.Active.Fireball".to_string(),
            name: "Fireball".to_string(),
            is_passive: false,
            shape: AbilityShape::AoeCone {
                range_m: 10.0,
                half_angle_deg: 30.0,
            },
            range_m: 10.0,
            windup_s: 0.2,
            channel_s: 0.4,
            active_s: 0.1,
            recovery_s: 0.3,
            cooldown_s: 5.0,
            mana_cost: 25.0,
            stamina_cost: 10.0,
            base_damage: 40.0,
            heal_amount: 0.0,
            applies_status: None,
        };
        let beam = AbilityDef {
            id: 2,
            shape: AbilityShape::Beam {
                range_m: 12.0,
                width_m: 2.0,
            },
            ..AbilityDef::default()
        };
        let sphere = AbilityDef {
            id: 3,
            shape: AbilityShape::AoeSphere { radius_m: 5.0 },
            ..AbilityDef::default()
        };
        let summon = AbilityDef {
            id: 4,
            shape: AbilityShape::Summon { max_count: 2 },
            windup_s: 0.0,
            channel_s: 0.0,
            active_s: 0.1,
            recovery_s: 0.0,
            cooldown_s: 1.0,
            mana_cost: 10.0,
            ..AbilityDef::default()
        };
        cat.register(fireball.clone());
        cat.register(beam.clone());
        cat.register(sphere.clone());
        cat.register(summon.clone());

        let mut bar = AbilityBar::default();
        assert_eq!(bar.bars.len(), 3);
        assert_eq!(bar.passive_slots.len(), 3);
        bar.assign_active(0, 0, 1).unwrap();
        bar.assign_active(1, 0, 4).unwrap();
        bar.assign_passive(0, 99).unwrap();

        let mut vitals = PlayerVitals::default();
        let stage0 = bar.cast_active_slot(0, &mut vitals, &cat).unwrap();
        assert_eq!(stage0, AbilityCastStage::Windup);
        assert_eq!(vitals.mana, 75.0);
        assert_eq!(vitals.stamina, 90.0);
        assert!(bar.is_on_cooldown(1));

        let ev1 = bar.tick(0.2, &cat);
        assert_eq!(ev1[0].to, AbilityCastStage::Channeling);
        let ev2 = bar.tick(0.4, &cat);
        assert_eq!(ev2[0].to, AbilityCastStage::Active);
        let ev3 = bar.tick(0.1, &cat);
        assert_eq!(ev3[0].to, AbilityCastStage::Recovery);
        let ev4 = bar.tick(0.3, &cat);
        assert_eq!(ev4[0].to, AbilityCastStage::Idle);

        // Cooldown rejection until 5.0s elapsed
        assert!(bar.cast_active_slot(0, &mut vitals, &cat).is_err());
        bar.tick(4.0, &cat);
        assert!(!bar.is_on_cooldown(1));

        // Summon max_count enforcement on bar 1
        bar.switch_bar(1).unwrap();
        bar.cast_active_slot(0, &mut vitals, &cat).unwrap();
        bar.tick(1.0, &cat);
        bar.cast_active_slot(0, &mut vitals, &cat).unwrap();
        bar.tick(1.0, &cat);
        assert!(bar.cast_active_slot(0, &mut vitals, &cat).is_err());

        // Geometry checks: cone, beam, sphere
        let candidates = [
            TargetCandidate {
                id: PersistentActorId(10),
                position: [5.0, 0.0, 0.0],
                alive: true,
            },
            TargetCandidate {
                id: PersistentActorId(11),
                position: [0.0, 4.0, 0.0],
                alive: true,
            },
            TargetCandidate {
                id: PersistentActorId(12),
                position: [-5.0, 0.0, 0.0],
                alive: true,
            },
        ];
        assert_eq!(
            AbilityBar::collect_targets(&fireball, [0.0; 3], [1.0, 0.0, 0.0], &candidates),
            vec![PersistentActorId(10)]
        );
        assert_eq!(
            AbilityBar::collect_targets(&beam, [0.0; 3], [1.0, 0.0, 0.0], &candidates),
            vec![PersistentActorId(10)]
        );
        assert_eq!(
            AbilityBar::collect_targets(&sphere, [0.0; 3], [1.0, 0.0, 0.0], &candidates).len(),
            3
        );
    }

    #[test]
    fn target_lock_acquires_nearest_in_cone_and_breaks_on_range_or_death() {
        let mut lock = TargetLockState::default();
        let mut candidates = vec![
            TargetCandidate {
                id: PersistentActorId(1),
                position: [15.0, 0.0, 0.0],
                alive: true,
            },
            TargetCandidate {
                id: PersistentActorId(2),
                position: [6.0, 1.0, 0.0],
                alive: true,
            },
            TargetCandidate {
                id: PersistentActorId(3),
                position: [3.0, 8.0, 0.0], // outside 45 deg cone
                alive: true,
            },
        ];
        let locked = lock.acquire_nearest([0.0; 3], [1.0, 0.0, 0.0], &candidates);
        assert_eq!(locked, Some(PersistentActorId(2)));
        assert!(lock.validate_or_break([0.0; 3], &candidates));

        // Move out of 20 m range -> auto-break
        candidates[1].position = [25.0, 0.0, 0.0];
        assert!(!lock.validate_or_break([0.0; 3], &candidates));
        assert_eq!(lock.locked_target, None);

        // Lock target 1, then mark dead -> auto-break
        assert_eq!(
            lock.acquire_nearest([0.0; 3], [1.0, 0.0, 0.0], &candidates),
            Some(PersistentActorId(1))
        );
        candidates[0].alive = false;
        assert!(!lock.validate_or_break([0.0; 3], &candidates));
        assert_eq!(lock.locked_target, None);
    }

    #[test]
    fn weapon_combat_ranged_ammo_ads_reload_melee_fists_and_hit_resolution() {
        let r = reg();
        let mut bag = JigsawContainer::player_backpack_6x6();
        let ak = r.item_id("AK_47").unwrap();
        let ammo = r.item_id("762_39mm_ammo").unwrap();
        let sword = r.item_id("Basic_Iron_Sword").unwrap();
        bag.add_item_auto(ammo, 40, QualityTier::Bronze, &r).unwrap();

        let mut combat = WeaponCombatState::default();

        // Raised-fists cooldown (2.5 s) + melee combo
        let dmg1 = combat.melee_swing(&r).unwrap();
        assert_eq!(dmg1, 3.0);
        assert!(combat.raised_fists);
        assert_eq!(combat.raised_fists_remaining_s, 2.5);
        combat.tick(2.5, None, &r);
        assert!(!combat.raised_fists);

        // Melee sword combo
        combat.equip_weapon(Some(sword), &r);
        let s1 = combat.melee_swing(&r).unwrap();
        assert_eq!(s1, 15.0);
        combat.tick(0.5, None, &r);
        let s2 = combat.melee_swing(&r).unwrap();
        assert!((s2 - 17.25).abs() < 1e-4);

        // Ranged AK_47 reload, ADS 0.25 s zoom, ammo consumption, and headshot CombatHitEvent
        combat.equip_weapon(Some(ak), &r);
        assert_eq!(combat.max_mag_rounds, 26);
        assert!(combat.set_ads(true, &r));
        combat.tick(0.25, None, &r);
        assert_eq!(combat.ads_alpha, 1.0);

        combat.start_reload(&bag, &r).unwrap();
        assert!(!combat.ads_active);
        combat.tick(1.8, Some(&mut bag), &r);
        assert_eq!(combat.mag_rounds, 26);
        assert_eq!(bag.count_item(ammo), 14);

        let pellets = combat.fire_ranged(&mut bag, &r).unwrap();
        assert_eq!(pellets, 1);
        assert_eq!(combat.mag_rounds, 25);

        let mut target_vitals = PlayerVitals::default();
        let ev = combat.resolve_hit(
            PersistentActorId(1),
            PersistentActorId(2),
            &mut target_vitals,
            HitBone::Head,
            &r,
        );
        assert_eq!(ev.raw_damage, 24.0);
        assert_eq!(ev.final_damage, 48.0);
        assert_eq!(target_vitals.shield, 2.0);
        assert_eq!(target_vitals.health, 100.0);

        // Serialization round-trip check
        let json = serde_json::to_string(&(&combat, &ev)).unwrap();
        let (_c2, _e2): (WeaponCombatState, CombatHitEvent) =
            serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn shotgun_pellets_bow_arrow_damage_and_fire_modes() {
        let r = reg();
        let mut bag = JigsawContainer::player_backpack_6x6();
        let shotgun = r.item_id("Shotgun").unwrap();
        let buckshot = r.item_id("Buckshot_Ammo").unwrap();
        let bow = r.item_id("Wooden_Bow").unwrap();
        let steel_arrow = r.item_id("Steel_Arrow").unwrap();
        let ak = r.item_id("AK_47").unwrap();

        bag.add_item_auto(buckshot, 8, QualityTier::Bronze, &r).unwrap();
        bag.add_item_auto(steel_arrow, 5, QualityTier::Bronze, &r).unwrap();

        let mut combat = WeaponCombatState::default();
        combat.equip_weapon(Some(shotgun), &r);
        assert_eq!(combat.max_mag_rounds, 4);
        assert_eq!(combat.complete_reload(&mut bag, &r).unwrap(), 4);
        let pellets = combat.fire_ranged(&mut bag, &r).unwrap();
        assert_eq!(pellets, 6);
        assert_eq!(combat.mag_rounds, 3);

        // Bow draws single arrow from inventory and adds Steel_Arrow +12 damage to base 10.0
        combat.tick(1.0, None, &r);
        combat.equip_weapon(Some(bow), &r);
        assert_eq!(combat.fire_ranged(&mut bag, &r).unwrap(), 1);
        assert_eq!(bag.count_item(steel_arrow), 4);
        assert_eq!(combat.current_raw_damage(&r), 22.0);

        // AK_47 cycles Automatic -> Single -> Burst
        combat.equip_weapon(Some(ak), &r);
        assert_eq!(combat.fire_mode, FireMode::Automatic);
        assert_eq!(combat.toggle_fire_mode(&r), FireMode::Single);
        assert_eq!(combat.toggle_fire_mode(&r), FireMode::Burst);
    }
}
