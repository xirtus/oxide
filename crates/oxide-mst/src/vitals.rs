// SPDX-License-Identifier: MPL-2.0
//! Survival vitals (`0.25 s` fixed step), all `31` `DT_Attribute_State_Effects` rules,
//! fall damage (`> 13.0 m/s`), hit-bone crit multipliers, shield absorption, consumables, and
//! `ActorHealth` for `oxide-mst`.

use std::collections::{BTreeMap, HashMap};
use std::sync::OnceLock;

use bevy_ecs::prelude::Component;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::data::{ITEMS_JSON, ItemDef, MstRegistry, STATUS_EFFECTS_JSON};
use crate::ids::{DeterministicRng, MstError, StatusEffectId};

/// Fixed MST vital update interval (`AC_CH_Attribute_Manager_Abstract::Update Rate = 0.25 s`).
pub const VITALS_FIXED_STEP_S: f32 = 0.25;

/// Fall impact speed threshold in m/s (`1300 cm/s = 13.0 m/s`).
pub const FALL_DAMAGE_THRESHOLD_MPS: f32 = 13.0;

/// MST fall damage multiplier (`0.017` applied to excess speed in `cm/s`).
pub const FALL_DAMAGE_MULTIPLIER: f32 = 0.017;

/// Skeletal hit-bone damage multiplier (`AC_CH_Attribute_Manager_Base::Bone Damage Multiplier`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum HitBone {
    Head,
    Neck,
    Clavicle,
    UpperArm,
    LowerArm,
    #[default]
    Torso,
    Thigh,
    Calf,
    Foot,
}

impl HitBone {
    /// Exact MST damage multiplier for this skeletal hit zone.
    #[inline]
    #[must_use]
    pub const fn multiplier(self) -> f32 {
        match self {
            Self::Head => 2.0,
            Self::Neck => 1.5,
            Self::Clavicle | Self::UpperArm | Self::LowerArm | Self::Torso | Self::Thigh => 1.0,
            Self::Calf => 0.6,
            Self::Foot => 0.5,
        }
    }
}

/// Compute exact MST fall damage (`> 13.0 m/s => (v - 13.0) * 100.0 * 0.017`, matching `1300 cm/s`).
#[inline]
#[must_use]
pub fn compute_fall_damage(impact_speed_mps: f32) -> f32 {
    if !impact_speed_mps.is_finite() || impact_speed_mps <= FALL_DAMAGE_THRESHOLD_MPS {
        0.0
    } else {
        (impact_speed_mps - FALL_DAMAGE_THRESHOLD_MPS) * 100.0 * FALL_DAMAGE_MULTIPLIER
    }
}

/// Simple world/prop/NPC health component (`AC_Actor_Health_Abstract`: `100.0 / 100.0` default).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Component)]
pub struct ActorHealth {
    pub current: f32,
    pub max: f32,
}

impl Default for ActorHealth {
    fn default() -> Self {
        Self {
            current: 100.0,
            max: 100.0,
        }
    }
}

impl ActorHealth {
    /// Construct an [`ActorHealth`] initialized at full `max`.
    #[must_use]
    pub const fn new(max: f32) -> Self {
        Self { current: max, max }
    }

    /// Apply `amount` damage clamped to `>= 0.0`. Returns `true` if `current` reached `0.0`.
    pub fn apply_damage(&mut self, amount: f32) -> bool {
        if amount.is_finite() && amount > 0.0 {
            self.current = (self.current - amount).max(0.0);
        }
        self.current <= 0.0
    }

    /// Restore `amount` health clamped to `self.max`.
    pub fn heal(&mut self, amount: f32) {
        if amount.is_finite() && amount > 0.0 && self.current > 0.0 {
            self.current = (self.current + amount).min(self.max);
        }
    }

    /// Whether `current <= 0.0`.
    #[inline]
    #[must_use]
    pub fn is_dead(&self) -> bool {
        self.current <= 0.0
    }

    /// Normalized `[0.0, 1.0]` health fraction.
    #[inline]
    #[must_use]
    pub fn fraction(&self) -> f32 {
        if self.max <= 0.0 {
            0.0
        } else {
            (self.current / self.max).clamp(0.0, 1.0)
        }
    }
}

#[derive(Clone, Debug, Default)]
struct StatusEffectRule {
    duration_s: Option<f32>,
    max_auto_recover_s: Option<f32>,
    auto_recover_chance: Option<f32>,
    early_recover_s: Option<f32>,
    dot_damage: f32,
    dot_interval_s: Option<f32>,
    heal_amount: f32,
    heal_interval_s: Option<f32>,
    cancels_tags: Vec<String>,
    on_removed_tags: Vec<String>,
    health_regen_delta: f32,
    stamina_regen_delta: f32,
    stamina_drain_delta: f32,
    max_stamina_delta: f32,
    energy_drain_delta: f32,
    energy_regen_delta: f32,
    food_drain_delta: f32,
    hydration_drain_delta: f32,
    chill_temp_penalty: f32,
    speed_multiplier: Option<f32>,
    base_damage_bonus: f32,
    attack_interval_delta: f32,
}

#[derive(Clone, Debug, Default)]
struct ConsumableMeta {
    health_delta: f32,
    food_delta: f32,
    hydration_delta: f32,
    stamina_delta: f32,
    energy_delta: f32,
    mana_delta: f32,
    effects_to_add: Vec<String>,
    effects_to_remove: Vec<String>,
}

struct StaticStatusCatalog {
    rules_by_row: HashMap<String, StatusEffectRule>,
    id_by_tag: HashMap<String, StatusEffectId>,
    row_by_id: Vec<String>,
}

static STATUS_CATALOG_CACHE: OnceLock<StaticStatusCatalog> = OnceLock::new();
static CONSUMABLE_CACHE: OnceLock<HashMap<String, ConsumableMeta>> = OnceLock::new();

fn status_catalog() -> &'static StaticStatusCatalog {
    STATUS_CATALOG_CACHE.get_or_init(|| {
        let mut rules_by_row = HashMap::new();
        let mut id_by_tag = HashMap::new();
        let mut row_by_id = Vec::new();

        if let Ok(map) = serde_json::from_str::<BTreeMap<String, Value>>(STATUS_EFFECTS_JSON) {
            for (row_name, row) in map {
                let id = StatusEffectId(row_by_id.len() as u32);
                let state_tag = row
                    .get("EffectState")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                    .unwrap_or_else(|| format!("State Effect.{row_name}"));

                let duration_s = row
                    .get("Duration")
                    .and_then(Value::as_f64)
                    .map(|v| v as f32)
                    .filter(|&v| v > 0.0);
                let max_auto_recover_s = row
                    .get("Recoversautomaticlyafterthistimeifautorecoverwasnotsuceeded")
                    .and_then(Value::as_f64)
                    .map(|v| v as f32)
                    .filter(|&v| v > 0.0);
                let has_auto = row
                    .get("Hasaautorecoverchance")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let auto_recover_chance = if has_auto {
                    row.get("Chanceforautorecover")
                        .and_then(Value::as_f64)
                        .map(|v| v as f32)
                } else {
                    None
                };
                let early_recover_s = if has_auto {
                    row.get("Timetoautorecover")
                        .and_then(Value::as_f64)
                        .map(|v| v as f32)
                } else {
                    None
                };

                let apply_dot = row
                    .get("ApplyIntervalDamage?")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let dot_damage = if apply_dot {
                    row.get("IntervalDamage")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0) as f32
                } else {
                    0.0
                };
                let dot_interval_s = if apply_dot {
                    row.get("IntervalDamageInterval")
                        .and_then(Value::as_f64)
                        .map(|v| v as f32)
                        .filter(|&v| v > 0.0)
                } else {
                    None
                };

                let apply_heal = row
                    .get("ApplyIntervalHeal?")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let heal_amount = if apply_heal {
                    row.get("IntervalHeal")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0) as f32
                } else {
                    0.0
                };
                let heal_interval_s = if apply_heal {
                    row.get("IntervalHealInterval")
                        .and_then(Value::as_f64)
                        .map(|v| v as f32)
                        .filter(|&v| v > 0.0)
                } else {
                    None
                };

                let cancels_tags = json_str_list(row.get("Onactivatedremovetheseeffects"));
                let on_removed_tags = json_str_list(row.get("Onremovedactivatetheseeffects"));

                let mut rule = StatusEffectRule {
                    duration_s,
                    max_auto_recover_s,
                    auto_recover_chance,
                    early_recover_s,
                    dot_damage,
                    dot_interval_s,
                    heal_amount,
                    heal_interval_s,
                    cancels_tags,
                    on_removed_tags,
                    ..StatusEffectRule::default()
                };

                if let Some(attrs) = row
                    .get("AssignedAttributes")
                    .and_then(|a| a.get("PersistentAttributes"))
                    .and_then(|p| p.get("Attributes"))
                    .and_then(Value::as_array)
                {
                    for entry in attrs {
                        let tag = entry
                            .get("GameplayTag")
                            .and_then(Value::as_str)
                            .unwrap_or_default();
                        let val = entry
                            .get("Attribute")
                            .and_then(|a| a.get("Added").or_else(|| a.get("Base")))
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0) as f32;
                        match tag {
                            "Attribute.Persistent.Character.Health Regeneration Rate" => {
                                rule.health_regen_delta += val;
                            }
                            "Attribute.Persistent.Character.Stamina Regeneration Rate" => {
                                rule.stamina_regen_delta += val;
                            }
                            "Attribute.Persistent.Character.Stamina Consumption Rate" => {
                                rule.stamina_drain_delta += val;
                            }
                            "Attribute.Persistent.Character.Maximum Stamina" => {
                                rule.max_stamina_delta += val;
                            }
                            "Attribute.Persistent.Survival.Energy Consumption Rate" => {
                                rule.energy_drain_delta += val;
                            }
                            "Attribute.Persistent.Survival.Energy Regeneration Rate" => {
                                rule.energy_regen_delta += val;
                            }
                            "Attribute.Persistent.Survival.Food Consumption Rate" => {
                                rule.food_drain_delta += val;
                            }
                            "Attribute.Persistent.Survival.Hydration Consumption Rate" => {
                                rule.hydration_drain_delta += val;
                            }
                            "Attribute.Persistent.Survival.Chill Temperature Penalty" => {
                                rule.chill_temp_penalty += val;
                            }
                            "Attribute.Persistent.Character.Movement Speed Multiplier" => {
                                rule.speed_multiplier = Some(
                                    rule.speed_multiplier.map_or(val, |cur| cur * val),
                                );
                            }
                            "Attribute.Persistent.Combat.Generic.Base Damage" => {
                                rule.base_damage_bonus += val;
                            }
                            "Attribute.Persistent.Combat.Generic.Time Between Attacks" => {
                                rule.attack_interval_delta += val;
                            }
                            _ => {}
                        }
                    }
                }

                id_by_tag.insert(state_tag, id);
                row_by_id.push(row_name.clone());
                rules_by_row.insert(row_name, rule);
            }
        }

        StaticStatusCatalog {
            rules_by_row,
            id_by_tag,
            row_by_id,
        }
    })
}

fn consumable_cache() -> &'static HashMap<String, ConsumableMeta> {
    CONSUMABLE_CACHE.get_or_init(|| {
        let mut map = HashMap::new();
        let Ok(root) = serde_json::from_str::<HashMap<String, Value>>(ITEMS_JSON) else {
            return map;
        };
        for (row_name, row) in root {
            let Some(aa) = row.get("AssignedAttributes") else {
                continue;
            };
            let mut meta = ConsumableMeta::default();
            if let Some(vals) = aa
                .get("Non-PersistentAttributes")
                .and_then(|n| n.get("Values"))
                .and_then(Value::as_array)
            {
                for v in vals {
                    let tag = v
                        .get("GameplayTag")
                        .and_then(Value::as_str)
                        .unwrap_or_default();
                    let val = v.get("Value").and_then(Value::as_f64).unwrap_or(0.0) as f32;
                    if tag.ends_with(".Health") {
                        meta.health_delta += val;
                    } else if tag.ends_with(".Food") {
                        meta.food_delta += val;
                    } else if tag.ends_with(".Hydration") {
                        meta.hydration_delta += val;
                    } else if tag.ends_with(".Stamina") {
                        meta.stamina_delta += val;
                    } else if tag.ends_with(".Energy") {
                        meta.energy_delta += val;
                    } else if tag.ends_with(".Mana") {
                        meta.mana_delta += val;
                    }
                }
            }
            meta.effects_to_add = json_str_list(aa.get("StateEffectsToAdd"));
            meta.effects_to_remove = json_str_list(aa.get("StateEffectsToRemove"));
            map.insert(row_name, meta);
        }
        map
    })
}

fn json_str_list(val: Option<&Value>) -> Vec<String> {
    val.and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// Active instance of one `DT_Attribute_State_Effects` status effect.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActiveStatusInstance {
    pub id: StatusEffectId,
    pub row_name: String,
    pub elapsed_s: f32,
    pub remaining_s: Option<f32>,
    pub next_pulse_s: Option<f32>,
}

/// Aggregated modifiers derived from all currently active [`ActiveStatusEffects`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StatusEffectModifiers {
    pub health_regen_delta: f32,
    pub stamina_regen_delta: f32,
    pub stamina_drain_delta: f32,
    pub max_stamina_delta: f32,
    pub energy_drain_delta: f32,
    pub energy_regen_delta: f32,
    pub food_drain_delta: f32,
    pub hydration_drain_delta: f32,
    pub chill_temp_penalty: f32,
    pub speed_multiplier: f32,
    pub base_damage_bonus: f32,
    pub attack_interval_delta: f32,
}

impl Default for StatusEffectModifiers {
    fn default() -> Self {
        Self {
            health_regen_delta: 0.0,
            stamina_regen_delta: 0.0,
            stamina_drain_delta: 0.0,
            max_stamina_delta: 0.0,
            energy_drain_delta: 0.0,
            energy_regen_delta: 0.0,
            food_drain_delta: 0.0,
            hydration_drain_delta: 0.0,
            chill_temp_penalty: 0.0,
            speed_multiplier: 1.0,
            base_damage_bonus: 0.0,
            attack_interval_delta: 0.0,
        }
    }
}

/// Container tracking all active MST `DT_Attribute_State_Effects` (`31` rows) with bitmask O(1) queries.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct ActiveStatusEffects {
    pub active: Vec<ActiveStatusInstance>,
    pub active_mask: u64,
}

impl ActiveStatusEffects {
    /// Whether `id` is currently active.
    #[inline]
    #[must_use]
    pub fn has(&self, id: StatusEffectId) -> bool {
        if id.0 >= 64 {
            return self.active.iter().any(|e| e.id == id);
        }
        (self.active_mask & (1_u64 << id.0)) != 0
    }

    /// Whether a status effect by `DT_Attribute_State_Effects` row name (e.g. `"Bleeding"`) is active.
    #[must_use]
    pub fn has_row(&self, row_name: &str, registry: &MstRegistry) -> bool {
        registry
            .status_id(row_name)
            .is_some_and(|id| self.has(id))
    }

    /// Number of currently active status effects.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        self.active.len()
    }

    /// Whether zero status effects are active.
    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.active.is_empty()
    }

    /// Activate or refresh a status effect by [`StatusEffectId`].
    pub fn apply(&mut self, id: StatusEffectId, registry: &MstRegistry) -> Result<(), MstError> {
        let def = registry.status_effect(id).ok_or_else(|| MstError::UnknownId {
            kind: "status_effect",
            key: id.0.to_string(),
        })?;
        self.apply_named(id, &def.row_name, None, Some(registry));
        Ok(())
    }

    /// Activate or refresh a status effect by row name (e.g. `"Bleeding"`, `"OnFire"`).
    pub fn apply_row(
        &mut self,
        row_name: &str,
        registry: &MstRegistry,
    ) -> Result<StatusEffectId, MstError> {
        let id = registry.status_id(row_name).ok_or_else(|| MstError::UnknownId {
            kind: "status_effect",
            key: row_name.to_string(),
        })?;
        self.apply(id, registry)?;
        Ok(id)
    }

    /// Activate `Bleeding` with MST's deterministic `0.75` early auto-recovery (`10 s` vs `120 s`).
    pub fn apply_bleeding_with_autorecover(
        &mut self,
        rng: &mut DeterministicRng,
        registry: &MstRegistry,
    ) -> Result<(), MstError> {
        let id = registry.status_id("Bleeding").ok_or_else(|| MstError::UnknownId {
            kind: "status_effect",
            key: "Bleeding".to_string(),
        })?;
        let rule = status_catalog().rules_by_row.get("Bleeding");
        let chance = rule.and_then(|r| r.auto_recover_chance).unwrap_or(0.75);
        let early = rule.and_then(|r| r.early_recover_s).unwrap_or(10.0);
        let max_s = rule.and_then(|r| r.max_auto_recover_s).unwrap_or(120.0);
        let duration = if rng.next_f32() < chance { early } else { max_s };
        self.apply_named(id, "Bleeding", Some(duration), Some(registry));
        Ok(())
    }

    /// Remove an active status effect by [`StatusEffectId`], triggering any `Onremovedactivatetheseeffects`
    /// successor (e.g. `Wet -> Damp`). Returns `true` if the effect was active.
    pub fn remove(&mut self, id: StatusEffectId, registry: &MstRegistry) -> bool {
        self.remove_internal(id, true, Some(registry))
    }

    /// Remove an active status effect by row name, triggering any successor.
    pub fn remove_row(&mut self, row_name: &str, registry: &MstRegistry) -> bool {
        let Some(id) = registry.status_id(row_name) else {
            return false;
        };
        self.remove(id, registry)
    }

    fn apply_named(
        &mut self,
        id: StatusEffectId,
        row_name: &str,
        override_duration_s: Option<f32>,
        registry: Option<&MstRegistry>,
    ) {
        let cat = status_catalog();
        let rule = cat.rules_by_row.get(row_name);

        // Cancel effects listed in Onactivatedremovetheseeffects without spawning their removal successors.
        if let Some(r) = rule {
            for tag in &r.cancels_tags {
                let cancel_id = registry
                    .and_then(|reg| reg.status_by_tag.get(tag).copied())
                    .or_else(|| cat.id_by_tag.get(tag).copied());
                if let Some(cid) = cancel_id
                    && cid != id
                {
                    self.remove_internal(cid, false, registry);
                }
            }
        }

        let remaining_s = override_duration_s.or_else(|| {
            rule.and_then(|r| r.duration_s.or(r.max_auto_recover_s))
        });
        let next_pulse_s = rule.and_then(|r| r.dot_interval_s.or(r.heal_interval_s));

        if let Some(existing) = self.active.iter_mut().find(|e| e.id == id) {
            existing.elapsed_s = 0.0;
            existing.remaining_s = remaining_s;
            if existing.next_pulse_s.is_none() {
                existing.next_pulse_s = next_pulse_s;
            }
        } else {
            self.active.push(ActiveStatusInstance {
                id,
                row_name: row_name.to_string(),
                elapsed_s: 0.0,
                remaining_s,
                next_pulse_s,
            });
            if id.0 < 64 {
                self.active_mask |= 1_u64 << id.0;
            }
        }
    }

    fn apply_tag_static(&mut self, tag: &str, registry: Option<&MstRegistry>) {
        let cat = status_catalog();
        let id = registry
            .and_then(|r| r.status_by_tag.get(tag).copied())
            .or_else(|| cat.id_by_tag.get(tag).copied());
        if let Some(id) = id {
            let row = registry
                .and_then(|r| r.status_effect(id).map(|d| d.row_name.as_str()))
                .or_else(|| cat.row_by_id.get(id.as_usize()).map(String::as_str))
                .unwrap_or_default();
            if !row.is_empty() {
                self.apply_named(id, row, None, registry);
            }
        }
    }

    fn remove_tag_static(&mut self, tag: &str, registry: Option<&MstRegistry>) {
        let cat = status_catalog();
        let id = registry
            .and_then(|r| r.status_by_tag.get(tag).copied())
            .or_else(|| cat.id_by_tag.get(tag).copied());
        if let Some(id) = id {
            self.remove_internal(id, true, registry);
        }
    }

    fn remove_internal(
        &mut self,
        id: StatusEffectId,
        trigger_successor: bool,
        registry: Option<&MstRegistry>,
    ) -> bool {
        let Some(idx) = self.active.iter().position(|e| e.id == id) else {
            return false;
        };
        let removed = self.active.remove(idx);
        if id.0 < 64 {
            self.active_mask &= !(1_u64 << id.0);
        }

        if trigger_successor
            && let Some(rule) = status_catalog().rules_by_row.get(&removed.row_name)
        {
            for tag in &rule.on_removed_tags {
                self.apply_tag_static(tag, registry);
            }
        }
        true
    }

    /// Aggregate all active attribute modifiers across currently active status effects.
    #[must_use]
    pub fn modifiers(&self) -> StatusEffectModifiers {
        let mut mods = StatusEffectModifiers::default();
        let rules = &status_catalog().rules_by_row;
        for inst in &self.active {
            let Some(r) = rules.get(&inst.row_name) else {
                continue;
            };
            mods.health_regen_delta += r.health_regen_delta;
            mods.stamina_regen_delta += r.stamina_regen_delta;
            mods.stamina_drain_delta += r.stamina_drain_delta;
            mods.max_stamina_delta += r.max_stamina_delta;
            mods.energy_drain_delta += r.energy_drain_delta;
            mods.energy_regen_delta += r.energy_regen_delta;
            mods.food_drain_delta += r.food_drain_delta;
            mods.hydration_drain_delta += r.hydration_drain_delta;
            mods.chill_temp_penalty += r.chill_temp_penalty;
            if let Some(sm) = r.speed_multiplier {
                mods.speed_multiplier *= sm;
            }
            mods.base_damage_bonus += r.base_damage_bonus;
            mods.attack_interval_delta += r.attack_interval_delta;
        }
        mods
    }

    /// Advance all active timers by `dt_s`, returning `(dot_damage, heal_amount)` fired this step.
    /// Coincident pulse & expiration applies the pulse BEFORE expiring the effect.
    pub fn step_timers(&mut self, dt_s: f32, registry: Option<&MstRegistry>) -> (f32, f32) {
        if dt_s <= 0.0 || self.active.is_empty() {
            return (0.0, 0.0);
        }
        const EPS: f32 = 1e-5;
        let rules = &status_catalog().rules_by_row;
        let mut total_dot = 0.0_f32;
        let mut total_heal = 0.0_f32;
        let mut expired = Vec::new();

        for inst in &mut self.active {
            inst.elapsed_s += dt_s;
            let rule = rules.get(&inst.row_name);

            if let Some(next_p) = &mut inst.next_pulse_s {
                *next_p -= dt_s;
                while *next_p <= EPS {
                    if let Some(r) = rule {
                        if r.dot_damage > 0.0 {
                            total_dot += r.dot_damage;
                        }
                        if r.heal_amount > 0.0 {
                            total_heal += r.heal_amount;
                        }
                        if let Some(interval) = r.dot_interval_s.or(r.heal_interval_s) {
                            *next_p += interval;
                        } else {
                            break;
                        }
                    } else {
                        break;
                    }
                }
            }

            if let Some(rem) = &mut inst.remaining_s {
                *rem -= dt_s;
                if *rem <= EPS {
                    expired.push(inst.id);
                }
            }
        }

        for id in expired {
            self.remove_internal(id, true, registry);
        }

        (total_dot, total_heal)
    }
}

/// Outcome of [`PlayerVitals::apply_damage`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct DamageReport {
    pub raw_damage: f32,
    pub scaled_damage: f32,
    pub shield_absorbed: f32,
    pub health_damage: f32,
    pub downed_damage: f32,
    pub entered_downed: bool,
    pub died: bool,
}

/// Summary returned by [`PlayerVitals::tick`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct VitalsTickReport {
    pub fixed_steps: u32,
    pub status_damage_taken: f32,
    pub status_healing_received: f32,
    pub passive_regen_received: f32,
}

/// Complete MST player survival vitals (`Component`, `Serialize, Deserialize`) updated on a fixed `0.25 s` cadence.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Component)]
pub struct PlayerVitals {
    pub health: f32,
    pub max_health: f32,
    pub downed_health: f32,
    pub downed_max_health: f32,
    pub revive_health: f32,
    pub revive_time_s: f32,
    pub revive_progress_s: f32,
    pub health_regen_per_s: f32,
    pub health_regen_delay_s: f32,
    pub time_since_damage_s: f32,
    pub low_health_threshold: f32,

    pub stamina: f32,
    pub max_stamina: f32,
    pub stamina_sprint_drain_per_s: f32,
    pub stamina_regen_per_s: f32,
    pub jump_stamina_cost: f32,
    pub low_stamina_threshold: f32,
    pub stamina_food_hyd_mult: f32,

    pub food: f32,
    pub max_food: f32,
    pub food_drain_per_s: f32,
    pub hungry_threshold: f32,

    pub hydration: f32,
    pub max_hydration: f32,
    pub hydration_drain_per_s: f32,
    pub thirsty_threshold: f32,

    pub energy: f32,
    pub max_energy: f32,
    pub energy_drain_per_s: f32,
    pub energy_regen_per_s: f32,
    pub low_energy_threshold: f32,

    pub oxygen: f32,
    pub max_oxygen: f32,
    pub oxygen_submerged_drain_per_s: f32,
    pub oxygen_surface_regen_per_s: f32,
    pub low_oxygen_threshold: f32,

    pub mana: f32,
    pub max_mana: f32,
    pub mana_drain_per_s: f32,
    pub mana_regen_per_s: f32,
    pub low_mana_threshold: f32,

    pub shield: f32,
    pub max_shield: f32,
    pub shield_absorption: f32,

    pub ambient_temp_c: f32,
    pub wetness: f32,
    pub armor: f32,
    pub move_speed_multiplier: f32,

    pub encumbered: bool,
    pub submerged: bool,
    pub sprinting: bool,
    pub resting: bool,
    pub channeling_mana: bool,
    pub can_be_downed: bool,
    pub downed: bool,
    pub dead: bool,

    pub status_effects: ActiveStatusEffects,
    pub accumulator_s: f32,
}

impl Default for PlayerVitals {
    fn default() -> Self {
        Self {
            health: 100.0,
            max_health: 100.0,
            downed_health: 50.0,
            downed_max_health: 50.0,
            revive_health: 30.0,
            revive_time_s: 2.8,
            revive_progress_s: 0.0,
            health_regen_per_s: 0.2,
            health_regen_delay_s: 5.0,
            time_since_damage_s: 5.0,
            low_health_threshold: 10.0,

            stamina: 100.0,
            max_stamina: 100.0,
            stamina_sprint_drain_per_s: 15.0,
            stamina_regen_per_s: 10.0,
            jump_stamina_cost: 10.0,
            low_stamina_threshold: 10.0,
            stamina_food_hyd_mult: 0.0025,

            food: 100.0,
            max_food: 100.0,
            food_drain_per_s: 0.1,
            hungry_threshold: 5.0,

            hydration: 100.0,
            max_hydration: 100.0,
            hydration_drain_per_s: 0.12,
            thirsty_threshold: 10.0,

            energy: 100.0,
            max_energy: 100.0,
            energy_drain_per_s: 0.05,
            energy_regen_per_s: 2.5,
            low_energy_threshold: 5.0,

            oxygen: 100.0,
            max_oxygen: 100.0,
            oxygen_submerged_drain_per_s: 4.0,
            oxygen_surface_regen_per_s: 30.0,
            low_oxygen_threshold: 10.0,

            mana: 100.0,
            max_mana: 100.0,
            mana_drain_per_s: 7.5,
            mana_regen_per_s: 5.0,
            low_mana_threshold: 10.0,

            shield: 50.0,
            max_shield: 50.0,
            shield_absorption: 1.0,

            ambient_temp_c: 20.0,
            wetness: 0.0,
            armor: 0.0,
            move_speed_multiplier: 1.0,

            encumbered: false,
            submerged: false,
            sprinting: false,
            resting: false,
            channeling_mana: false,
            can_be_downed: true,
            downed: false,
            dead: false,

            status_effects: ActiveStatusEffects::default(),
            accumulator_s: 0.0,
        }
    }
}

impl PlayerVitals {
    /// Spend stamina for a jump (`jump_stamina_cost = 10.0`). Returns `false` if unavailable.
    pub fn try_jump(&mut self) -> bool {
        if self.dead || self.downed || self.stamina < self.jump_stamina_cost {
            return false;
        }
        self.spend_stamina(self.jump_stamina_cost)
    }

    /// Deduct `amount` stamina (and proportional food/hydration via `stamina_food_hyd_mult`).
    pub fn spend_stamina(&mut self, amount: f32) -> bool {
        if self.dead || !amount.is_finite() || amount < 0.0 || self.stamina < amount {
            return false;
        }
        self.stamina -= amount;
        let metabolic = amount * self.stamina_food_hyd_mult;
        self.food = (self.food - metabolic).max(0.0);
        self.hydration = (self.hydration - metabolic).max(0.0);
        true
    }

    /// Deduct `amount` mana if available.
    pub fn spend_mana(&mut self, amount: f32) -> bool {
        if self.dead || !amount.is_finite() || amount < 0.0 || self.mana < amount {
            return false;
        }
        self.mana -= amount;
        true
    }

    /// Advance downed revive progress (`2.8 s`), reviving to `revive_health` (`30.0`) when complete.
    pub fn try_revive(&mut self, dt_s: f32) -> bool {
        if !self.downed || self.dead || !dt_s.is_finite() || dt_s <= 0.0 {
            return false;
        }
        self.revive_progress_s += dt_s;
        if self.revive_progress_s + 1e-5 >= self.revive_time_s {
            self.downed = false;
            self.revive_progress_s = 0.0;
            self.downed_health = self.downed_max_health;
            self.health = self.revive_health.clamp(1.0, self.max_health);
            self.time_since_damage_s = 0.0;
            return true;
        }
        false
    }

    /// Apply incoming damage scaled by [`HitBone::multiplier`], absorbing via `shield` first.
    pub fn apply_damage(&mut self, amount: f32, bone: HitBone) -> DamageReport {
        if self.dead || !amount.is_finite() || amount <= 0.0 {
            return DamageReport::default();
        }
        let scaled = amount * bone.multiplier();
        let absorption = self.shield_absorption.clamp(0.0, 1.0);
        let shield_absorbed = if !self.downed && self.shield > 0.0 && absorption > 0.0 {
            let absorbed = (scaled * absorption).min(self.shield);
            self.shield -= absorbed;
            absorbed
        } else {
            0.0
        };
        let remaining = (scaled - shield_absorbed).max(0.0);
        if scaled > 0.0 {
            self.time_since_damage_s = 0.0;
        }

        let mut report = DamageReport {
            raw_damage: amount,
            scaled_damage: scaled,
            shield_absorbed,
            ..DamageReport::default()
        };

        if !self.downed {
            let hp_dmg = remaining.min(self.health);
            self.health -= hp_dmg;
            report.health_damage = hp_dmg;
            let overflow = remaining - hp_dmg;
            if self.health <= 0.0 {
                self.health = 0.0;
                if self.can_be_downed {
                    self.downed = true;
                    report.entered_downed = true;
                    if overflow > 0.0 {
                        let dd = overflow.min(self.downed_health);
                        self.downed_health -= dd;
                        report.downed_damage = dd;
                        if self.downed_health <= 0.0 {
                            self.downed_health = 0.0;
                            self.downed = false;
                            self.dead = true;
                            report.died = true;
                        }
                    }
                } else {
                    self.dead = true;
                    report.died = true;
                }
            }
        } else {
            let dd = remaining.min(self.downed_health);
            self.downed_health -= dd;
            report.downed_damage = dd;
            if self.downed_health <= 0.0 {
                self.downed_health = 0.0;
                self.downed = false;
                self.dead = true;
                report.died = true;
            }
        }

        report
    }

    /// Apply direct internal/DOT health damage (bypasses shield).
    fn apply_internal_health_damage(&mut self, amount: f32) {
        if self.dead || amount <= 0.0 {
            return;
        }
        self.time_since_damage_s = 0.0;
        if !self.downed {
            self.health = (self.health - amount).max(0.0);
            if self.health <= 0.0 {
                if self.can_be_downed {
                    self.downed = true;
                } else {
                    self.dead = true;
                }
            }
        } else {
            self.downed_health = (self.downed_health - amount).max(0.0);
            if self.downed_health <= 0.0 {
                self.downed = false;
                self.dead = true;
            }
        }
    }

    /// Heal health by `amount`, clamped to `self.max_health`. Returns actual amount healed.
    pub fn heal(&mut self, amount: f32) -> f32 {
        if self.dead || !amount.is_finite() || amount <= 0.0 {
            return 0.0;
        }
        let prev = self.health;
        self.health = (self.health + amount).min(self.max_health);
        self.health - prev
    }

    /// Consume an [`ItemDef`], applying vital deltas (`Health`, `Food`, `Hydration`, `Stamina`,
    /// `Energy`, `Mana`) and authored `StateEffectsToAdd` / `StateEffectsToRemove`.
    pub fn consume_item(&mut self, item_def: &ItemDef) {
        self.consume_item_inner(item_def, None);
    }

    /// Consume an [`ItemDef`] using an explicit custom [`MstRegistry`] for status effect lookup.
    pub fn consume_item_with_registry(&mut self, item_def: &ItemDef, registry: &MstRegistry) {
        self.consume_item_inner(item_def, Some(registry));
    }

    fn consume_item_inner(&mut self, item_def: &ItemDef, registry: Option<&MstRegistry>) {
        if self.dead {
            return;
        }
        let fallback = consumable_cache().get(&item_def.row_name);

        let health_d = if item_def.health_delta != 0.0 {
            item_def.health_delta
        } else {
            fallback.map_or(0.0, |m| m.health_delta)
        };
        let food_d = if item_def.food_delta != 0.0 {
            item_def.food_delta
        } else {
            fallback.map_or(0.0, |m| m.food_delta)
        };
        let hyd_d = if item_def.hydration_delta != 0.0 {
            item_def.hydration_delta
        } else {
            fallback.map_or(0.0, |m| m.hydration_delta)
        };
        let stam_d = if item_def.stamina_delta != 0.0 {
            item_def.stamina_delta
        } else {
            fallback.map_or(0.0, |m| m.stamina_delta)
        };
        let energy_d = fallback.map_or(0.0, |m| m.energy_delta);
        let mana_d = fallback.map_or(0.0, |m| m.mana_delta);

        self.health = (self.health + health_d).clamp(0.0, self.max_health);
        self.food = (self.food + food_d).clamp(0.0, self.max_food);
        self.hydration = (self.hydration + hyd_d).clamp(0.0, self.max_hydration);
        self.stamina = (self.stamina + stam_d).clamp(0.0, self.max_stamina);
        self.energy = (self.energy + energy_d).clamp(0.0, self.max_energy);
        self.mana = (self.mana + mana_d).clamp(0.0, self.max_mana);

        if let Some(meta) = fallback {
            for tag in &meta.effects_to_remove {
                self.status_effects.remove_tag_static(tag, registry);
            }
            for tag in &meta.effects_to_add {
                self.status_effects.apply_tag_static(tag, registry);
            }
        }
    }

    /// Advance vitals using a fixed `0.25 s` accumulator step (`VITALS_FIXED_STEP_S`).
    pub fn tick(&mut self, dt_s: f32, registry: &MstRegistry) -> VitalsTickReport {
        let mut report = VitalsTickReport::default();
        if !dt_s.is_finite() || dt_s <= 0.0 {
            return report;
        }
        self.accumulator_s += dt_s;
        while self.accumulator_s + 1e-6 >= VITALS_FIXED_STEP_S {
            self.accumulator_s = (self.accumulator_s - VITALS_FIXED_STEP_S).max(0.0);
            report.fixed_steps += 1;
            self.step_fixed(VITALS_FIXED_STEP_S, registry, &mut report);
        }
        report
    }

    fn step_fixed(
        &mut self,
        step_s: f32,
        registry: &MstRegistry,
        report: &mut VitalsTickReport,
    ) {
        if self.dead {
            self.move_speed_multiplier = 0.0;
            return;
        }

        // 1. Water immersion & Wet / OnFire / Damp sync
        if self.submerged {
            self.wetness = 1.0;
            let _ = self.status_effects.remove_row("OnFire", registry);
            let _ = self.status_effects.apply_row("Wet", registry);
        } else {
            self.wetness = (self.wetness - 0.05 * step_s).max(0.0);
            if self.wetness <= 0.0 {
                // Removing Wet auto-activates Damp (10 s) via Onremovedactivatetheseeffects.
                self.status_effects.remove_row("Wet", registry);
            }
        }

        // 2. Encumbrance status sync
        if self.encumbered {
            let _ = self.status_effects.apply_row("Encumbered", registry);
        } else {
            self.status_effects.remove_row("Encumbered", registry);
        }

        // 3. Temperature status classification (with chill penalty / OnFire +900 offset)
        let pre_mods = self.status_effects.modifiers();
        let effective_temp = self.ambient_temp_c + pre_mods.chill_temp_penalty;
        let temp_row = if effective_temp < -1.0 {
            "VeryCold"
        } else if effective_temp < 7.0 {
            "Cold"
        } else if effective_temp > 35.0 {
            "VeryHot"
        } else if effective_temp > 28.0 {
            "Hot"
        } else {
            "NormalTemperature"
        };
        let _ = self.status_effects.apply_row(temp_row, registry);

        // 4. Recompute modifiers after temperature/wet/encumbered sync
        let mods = self.status_effects.modifiers();
        self.move_speed_multiplier = mods.speed_multiplier;

        // 5. Continuous meter updates
        let food_drain = (self.food_drain_per_s + mods.food_drain_delta).max(0.0);
        self.food = (self.food - food_drain * step_s).clamp(0.0, self.max_food);

        let hyd_drain = (self.hydration_drain_per_s + mods.hydration_drain_delta).max(0.0);
        self.hydration = (self.hydration - hyd_drain * step_s).clamp(0.0, self.max_hydration);

        let net_energy_rate = if self.resting {
            self.energy_regen_per_s + mods.energy_regen_delta - mods.energy_drain_delta
        } else {
            -(self.energy_drain_per_s + mods.energy_drain_delta)
        };
        self.energy = (self.energy + net_energy_rate * step_s).clamp(0.0, self.max_energy);

        if self.submerged {
            self.oxygen =
                (self.oxygen - self.oxygen_submerged_drain_per_s * step_s).clamp(0.0, self.max_oxygen);
        } else {
            self.oxygen =
                (self.oxygen + self.oxygen_surface_regen_per_s * step_s).clamp(0.0, self.max_oxygen);
        }

        let net_mana_rate = if self.channeling_mana {
            -self.mana_drain_per_s
        } else {
            self.mana_regen_per_s
        };
        self.mana = (self.mana + net_mana_rate * step_s).clamp(0.0, self.max_mana);

        let eff_max_stamina = (self.max_stamina + mods.max_stamina_delta).max(1.0);
        if self.sprinting && !self.downed {
            if self.stamina > 0.0 {
                let drain_rate =
                    (self.stamina_sprint_drain_per_s + mods.stamina_drain_delta).max(0.0);
                let spent = (drain_rate * step_s).min(self.stamina);
                self.stamina -= spent;
                let metabolic = spent * self.stamina_food_hyd_mult;
                self.food = (self.food - metabolic).max(0.0);
                self.hydration = (self.hydration - metabolic).max(0.0);
            }
        } else {
            let regen_rate = (self.stamina_regen_per_s + mods.stamina_regen_delta).max(0.0);
            self.stamina = (self.stamina + regen_rate * step_s).clamp(0.0, eff_max_stamina);
        }

        // 6. Threshold status sync (Hungry/Starving, Thirsty/Dehydrated, LowEnergy, LowOxygen/Suffocating, LowHealth)
        self.sync_threshold_effect("Hungry", self.food <= self.hungry_threshold, registry);
        self.sync_threshold_effect("Starving", self.food <= 0.0, registry);
        self.sync_threshold_effect("Thirsty", self.hydration <= self.thirsty_threshold, registry);
        self.sync_threshold_effect("Dehydrated", self.hydration <= 0.0, registry);
        self.sync_threshold_effect("Lowenergy", self.energy <= self.low_energy_threshold, registry);
        self.sync_threshold_effect("LowOxygen", self.oxygen <= self.low_oxygen_threshold, registry);
        self.sync_threshold_effect("Suffocating", self.oxygen <= 0.0, registry);
        self.sync_threshold_effect("LowHealth", self.health <= self.low_health_threshold, registry);

        // 7. Process active status interval DOTs, heals, and expirations
        let (dot, heal) = self.status_effects.step_timers(step_s, Some(registry));
        if dot > 0.0 {
            self.apply_internal_health_damage(dot);
            report.status_damage_taken += dot;
        }
        if heal > 0.0 && !self.dead && !self.downed {
            let gained = self.heal(heal);
            report.status_healing_received += gained;
        }

        // 8. Passive health regen after 5.0 s delay without damage
        if !self.dead
            && !self.downed
            && self.time_since_damage_s + 1e-6 >= self.health_regen_delay_s
            && self.health < self.max_health
        {
            let net_hp_regen = (self.health_regen_per_s + mods.health_regen_delta).max(0.0);
            let gained = self.heal(net_hp_regen * step_s);
            report.passive_regen_received += gained;
        }
        self.time_since_damage_s += step_s;
    }

    fn sync_threshold_effect(&mut self, row: &str, active: bool, registry: &MstRegistry) {
        if active {
            if !self.status_effects.has_row(row, registry) {
                let _ = self.status_effects.apply_row(row, registry);
            }
        } else {
            self.status_effects.remove_row(row, registry);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg() -> MstRegistry {
        MstRegistry::builtin().expect("builtin registry")
    }

    #[test]
    fn defaults_fall_damage_and_bone_crits_match_mst() {
        let mut v = PlayerVitals::default();
        assert_eq!((v.health, v.max_health, v.shield), (100.0, 100.0, 50.0));
        assert_eq!((v.food, v.hydration, v.energy, v.oxygen, v.mana), (100.0, 100.0, 100.0, 100.0, 100.0));
        assert_eq!(v.ambient_temp_c, 20.0);

        // Fall damage <= 13 m/s is 0, > 13 m/s matches (v - 13) * 100 * 0.017
        assert_eq!(compute_fall_damage(13.0), 0.0);
        assert!((compute_fall_damage(20.0) - 11.9).abs() < 1e-4);

        // Bone multipliers & shield absorption
        assert_eq!(HitBone::Head.multiplier(), 2.0);
        assert_eq!(HitBone::Neck.multiplier(), 1.5);
        assert_eq!(HitBone::Torso.multiplier(), 1.0);
        assert_eq!(HitBone::Calf.multiplier(), 0.6);
        assert_eq!(HitBone::Foot.multiplier(), 0.5);

        let r1 = v.apply_damage(30.0, HitBone::Head); // scaled 60.0 -> 50 shield, 10 hp
        assert_eq!(r1.scaled_damage, 60.0);
        assert_eq!(r1.shield_absorbed, 50.0);
        assert_eq!(r1.health_damage, 10.0);
        assert_eq!(v.shield, 0.0);
        assert_eq!(v.health, 90.0);

        // ActorHealth default
        let mut prop = ActorHealth::default();
        assert_eq!((prop.current, prop.max), (100.0, 100.0));
        assert!(prop.apply_damage(100.0));
        assert!(prop.is_dead());
    }

    #[test]
    fn fixed_quarter_second_rates_swimming_starving_and_regen() {
        let r = reg();
        // 10 s sprint: 15/s drain -> stamina hits 0, food/hyd lose 0.1/s & 0.12/s + metabolic
        let mut v = PlayerVitals {
            sprinting: true,
            ..PlayerVitals::default()
        };
        let rep = v.tick(10.0, &r);
        assert_eq!(rep.fixed_steps, 40);
        assert_eq!(v.stamina, 0.0);
        // 100 stamina spent * 0.0025 = 0.25 metabolic drain + 1.0 normal food drain = 1.25
        assert!((v.food - 98.75).abs() < 1e-3, "food={}", v.food);
        assert!((v.hydration - 98.55).abs() < 1e-3, "hyd={}", v.hydration);

        // Submerge for 25s -> oxygen drains 4.0/s -> 0.0, then suffocates 4 dmg/s
        v.sprinting = false;
        v.submerged = true;
        v.tick(25.0, &r);
        assert_eq!(v.oxygen, 0.0);
        assert!(v.status_effects.has_row("Suffocating", &r));
        assert!(v.status_effects.has_row("Wet", &r));

        let hp_before_suff = v.health;
        v.tick(2.0, &r); // 2 full 1s suffocation pulses -> 8.0 dmg
        assert!((v.health - (hp_before_suff - 8.0)).abs() < 1e-3);

        // Surface: O2 regens 30/s, Wet transitions to Damp
        v.submerged = false;
        v.wetness = 0.0;
        v.tick(4.0, &r);
        assert_eq!(v.oxygen, 100.0);
        assert!(v.status_effects.has_row("Damp", &r));

        // Starving & Dehydrated DOTs (2 dmg / 1.25 s each)
        let mut starver = PlayerVitals {
            food: 0.0,
            hydration: 0.0,
            ..PlayerVitals::default()
        };
        starver.tick(1.25, &r);
        assert!(starver.status_effects.has_row("Starving", &r));
        assert!(starver.status_effects.has_row("Dehydrated", &r));
        assert!((starver.health - 96.0).abs() < 1e-3, "hp={}", starver.health);

        // Delayed health regen: 5s delay then 0.2/s
        let mut healer = PlayerVitals {
            health: 80.0,
            time_since_damage_s: 0.0,
            ..PlayerVitals::default()
        };
        healer.tick(4.75, &r);
        assert_eq!(healer.health, 80.0);
        healer.tick(5.25, &r); // finishes 5s delay at step 20, regens for 5s => +1.0
        assert!((healer.health - 81.0).abs() < 1e-3, "hp={}", healer.health);
    }

    #[test]
    fn all_31_status_effects_dot_rules_and_consumables_work() {
        let r = reg();
        assert_eq!(r.status_effects.len(), 31);

        // Every one of the 31 status effects can be applied & queried cleanly
        let mut effects = ActiveStatusEffects::default();
        for def in &r.status_effects {
            effects.apply(def.id, &r).expect("apply status");
            assert!(effects.has(def.id));
        }

        // Exact DOT rates: Bleeding 2/5s, Infected 5/7s, Poisoned 9/5s, OnFire 15/2s (+900 chill)
        let mut v_bleed = PlayerVitals::default();
        v_bleed.status_effects.apply_row("Bleeding", &r).unwrap();
        v_bleed.tick(5.0, &r);
        assert!((v_bleed.health - 98.0).abs() < 1e-3);

        let mut v_inf = PlayerVitals::default();
        v_inf.status_effects.apply_row("Infected", &r).unwrap();
        v_inf.tick(7.0, &r);
        assert!((v_inf.health - 95.0).abs() < 1e-3);

        let mut v_pois = PlayerVitals::default();
        v_pois.status_effects.apply_row("Poisoned", &r).unwrap();
        v_pois.tick(5.0, &r);
        assert!((v_pois.health - 91.0).abs() < 1e-3);

        let mut v_fire = PlayerVitals {
            ambient_temp_c: -10.0,
            ..PlayerVitals::default()
        };
        v_fire.status_effects.apply_row("OnFire", &r).unwrap();
        v_fire.tick(2.0, &r);
        assert!((v_fire.health - 85.0).abs() < 1e-3);
        assert!(v_fire.status_effects.has_row("VeryHot", &r), "OnFire +900 chill overrides -10C");

        // Encumbered drains +1.0/s extra energy & applies 0.7x speed
        let mut v_enc = PlayerVitals {
            encumbered: true,
            ..PlayerVitals::default()
        };
        v_enc.tick(10.0, &r);
        assert!((v_enc.move_speed_multiplier - 0.7).abs() < 1e-4);
        assert!((v_enc.energy - (100.0 - 10.5)).abs() < 1e-3);

        // Consumables: Bandage heals +15 & cures Bleeding/Wounded, Health_Potion +65
        v_bleed.consume_item(r.item(r.item_id("Bandage").unwrap()).unwrap());
        assert!(!v_bleed.status_effects.has_row("Bleeding", &r));
        assert_eq!(v_bleed.health, 100.0);

        v_fire.consume_item(r.item(r.item_id("Health_Potion").unwrap()).unwrap());
        assert_eq!(v_fire.health, 100.0);

        // Downed & Revive (2.8 s -> 30 HP)
        let mut v_down = PlayerVitals {
            shield: 0.0,
            ..PlayerVitals::default()
        };
        let drep = v_down.apply_damage(100.0, HitBone::Torso);
        assert!(drep.entered_downed && v_down.downed && !v_down.dead);
        assert!(!v_down.try_revive(1.5));
        assert!(v_down.try_revive(1.3));
        assert!(!v_down.downed && v_down.health == 30.0);

        // Overflow damage past downed kills cleanly & GlobalSave round-trip
        let kill_rep = v_down.apply_damage(100.0, HitBone::Torso);
        assert!(kill_rep.died && v_down.dead && !v_down.downed);

        let raw_meat = r.item(r.item_id("Raw_Meat").unwrap()).unwrap();
        let antidote = r.item(r.item_id("Antidote").unwrap()).unwrap();
        let mut v_food = PlayerVitals::default();
        v_food.consume_item(raw_meat);
        assert!(v_food.status_effects.has_row("Sick", &r));
        v_food.status_effects.apply_row("Poisoned", &r).unwrap();
        v_food.consume_item(antidote);
        assert!(!v_food.status_effects.has_row("Poisoned", &r));

        let json = serde_json::to_string(&(&v_food, &ActorHealth::default())).unwrap();
        let (_vf2, _ah2): (PlayerVitals, ActorHealth) = serde_json::from_str(&json).unwrap();
    }
}
