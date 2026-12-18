// SPDX-License-Identifier: MPL-2.0
//! MST Pro `E_Production_State` fuel combustion (`AC_Production_State` / `BP_Production_Base`)
//! and `AC_Crafting` 6-slot station crafting across all `177` `DT_CraftingRecipes`.

use std::collections::{BTreeMap, BTreeSet, HashSet};

use bevy_ecs::prelude::Resource;
use serde::{Deserialize, Serialize};

use crate::data::{ItemQty, MstRegistry};
use crate::ids::{ItemId, MstError, PersistentActorId, RecipeId, SkillId, StationId};

/// Canonical MST fuel timer tick period (`AC_Production_State::Fuel Timer = 0.01 s`).
pub const FUEL_TICK_S: f32 = 0.01;
/// Default fuel combustion rate multiplier (`Combustion Rate Multiplier = 1.0`).
pub const DEFAULT_COMBUSTION_RATE_MULT: f32 = 1.0;
/// Default fuel preservation flag when restarting (`Use Old Fuel On Restart = true`).
pub const DEFAULT_USE_OLD_FUEL_ON_RESTART: bool = true;
/// Maximum concurrent queued craft orders per station (`AC_Crafting` 6-slot queue).
pub const MAX_CRAFT_QUEUE_SLOTS: usize = 6;
/// Default maximum stack amount per craft order (`100`).
pub const DEFAULT_MAX_CRAFT_AMOUNT: u32 = 100;

/// Exact MST fuel priority order and burn times in seconds.
pub const ACCEPTED_FUEL_PRIORITY: [(&str, f32); 4] = [
    ("Coal_Ore", 60.0),
    ("Wooden_Log", 60.0),
    ("Wooden_Plank", 35.0),
    ("Stick", 15.0),
];

/// Exact Rust mirror of MST's `E_Production_State` enum.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ProductionState {
    TurnedOn,
    #[default]
    TurnedOff,
    Idle,
}

/// One queued crafting order inside a station's `6`-slot queue.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CraftOrder {
    pub recipe_id: RecipeId,
    pub remaining_count: u32,
    pub total_count: u32,
    pub elapsed_s: f32,
    pub craft_time_s: f32,
}

/// Event emitted when one item unit finishes crafting on a station.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CompletedCraft {
    pub station_actor_id: PersistentActorId,
    pub station_id: StationId,
    pub recipe_id: RecipeId,
    pub outputs: Vec<ItemQty>,
    pub xp_rewards: Vec<(SkillId, f32)>,
}

/// Trait abstracting player/team unlocked recipe sets (`BTreeSet<RecipeId>`, `HashSet<RecipeId>`, slices).
pub trait RecipeKnowledge {
    /// Returns `true` if `recipe_id` has been explicitly learned/unlocked.
    fn knows(&self, recipe_id: RecipeId) -> bool;
}

impl RecipeKnowledge for BTreeSet<RecipeId> {
    fn knows(&self, recipe_id: RecipeId) -> bool {
        self.contains(&recipe_id)
    }
}

impl RecipeKnowledge for HashSet<RecipeId> {
    fn knows(&self, recipe_id: RecipeId) -> bool {
        self.contains(&recipe_id)
    }
}

impl RecipeKnowledge for [RecipeId] {
    fn knows(&self, recipe_id: RecipeId) -> bool {
        self.contains(&recipe_id)
    }
}

impl RecipeKnowledge for Vec<RecipeId> {
    fn knows(&self, recipe_id: RecipeId) -> bool {
        self.contains(&recipe_id)
    }
}

/// Normalize a station name, buildable tag, or recipe station tag to its canonical
/// `DT_CraftingRecipes::CraftingLocations` tag string.
#[must_use]
pub fn canonical_station_tag(name_or_tag: &str) -> &str {
    match name_or_tag {
        "Campfire" | "Items.Structure.Food.Campfire" | "CraftingStations.Primitive.Campfire" => {
            "CraftingStations.Primitive.Campfire"
        }
        "Cooking_Pot"
        | "CookingPot"
        | "Items.Structure.Food.Cooking_Pot"
        | "CraftingStations.Primitive.CookingPot" => "CraftingStations.Primitive.CookingPot",
        "Forge" | "Items.Structure.Crafting.Forge" | "CraftingStations.Primitive.Forge" => {
            "CraftingStations.Primitive.Forge"
        }
        "Smelter" | "Items.Structure.Crafting.Smelter" | "CraftingStations.Primitive.Smelter" => {
            "CraftingStations.Primitive.Smelter"
        }
        "Workbench"
        | "Items.Structure.Crafting.Workbench"
        | "CraftingStations.Primitive.Workbench" => "CraftingStations.Primitive.Workbench",
        "Field_Workbench"
        | "FieldWorkbench"
        | "CraftingStations.Primitive.FieldWorkbench" => {
            "CraftingStations.Primitive.FieldWorkbench"
        }
        "Alchemy_Lab"
        | "AlchemyLab"
        | "Items.Structure.Crafting.Alchemy_Lab"
        | "CraftingStations.Primitive.AlchemyLab" => "CraftingStations.Primitive.AlchemyLab",
        "Mortar_And_Pestle"
        | "MortarAndPestle"
        | "Items.Structure.Crafting.Mortar_And_Pestle"
        | "CraftingStations.Primitive.MortarAndPestle" => {
            "CraftingStations.Primitive.MortarAndPestle"
        }
        "Tanning_Rack"
        | "TanningRack"
        | "Items.Structure.Crafting.Tanning_Rack"
        | "CraftingStations.Primitive.TanningRack" => "CraftingStations.Primitive.TanningRack",
        "Compost_Bin"
        | "CompostBin"
        | "Items.Structure.Farming.Food.Compost_Bin"
        | "CraftingStations.Primitive.CompostBin" => "CraftingStations.Primitive.CompostBin",
        "Player" | "InventoryTypes.Player" | "CraftingStations.Player" => "InventoryTypes.Player",
        "Workshop" | "CraftingStations.GameDevelopmentSuite.Workshop" => {
            "CraftingStations.GameDevelopmentSuite.Workshop"
        }
        other => other,
    }
}

/// Whether a canonical MST station requires combustible fuel and extinguishes in uncovered rain.
#[must_use]
pub fn station_requires_fuel_and_rain_extinguish(canonical_tag: &str) -> bool {
    matches!(
        canonical_tag,
        "CraftingStations.Primitive.Campfire"
            | "CraftingStations.Primitive.CookingPot"
            | "CraftingStations.Primitive.Forge"
            | "CraftingStations.Primitive.Smelter"
    )
}

/// Burn duration in seconds for an accepted combustible fuel item (`Coal_Ore 60s`, `Wooden_Log 60s`,
/// `Wooden_Plank 35s`, `Stick 15s`).
#[must_use]
pub fn fuel_burn_seconds(item_id: ItemId, registry: &MstRegistry) -> Option<f32> {
    let item = registry.item(item_id)?;
    for &(row, secs) in &ACCEPTED_FUEL_PRIORITY {
        if item.row_name == row {
            return Some(secs);
        }
    }
    item.fuel_burn_seconds.filter(|&s| s > 0.0)
}

/// Server-authoritative crafting & fuel-combustion station (`AC_Production_State` + `AC_Crafting`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CraftingStation {
    pub id: PersistentActorId,
    pub station_id: StationId,
    pub station_tag: String,
    pub state: ProductionState,
    pub requires_fuel: bool,
    pub extinguish_in_rain: bool,
    pub is_sheltered: bool,
    pub combustion_rate_mult: f32,
    pub use_old_fuel_on_restart: bool,
    pub active_fuel_remaining_s: f32,
    #[serde(default)]
    exact_fuel_s: f64,
    pub active_fuel_item: Option<ItemId>,
    pub fuel_slots: Vec<ItemQty>,
    pub queue: Vec<CraftOrder>,
    pub max_craft_amount: u32,
    pub dirty: bool,
}

impl CraftingStation {
    /// Create a [`CraftingStation`] from a station name, buildable tag, or recipe station tag.
    pub fn new(
        id: PersistentActorId,
        station_name_or_tag: &str,
        is_sheltered: bool,
        registry: &MstRegistry,
    ) -> Result<Self, MstError> {
        let canon = canonical_station_tag(station_name_or_tag);
        let station_id = registry
            .station_id(canon)
            .ok_or_else(|| MstError::UnknownId {
                kind: "crafting_station",
                key: station_name_or_tag.to_string(),
            })?;
        let fuel_station = station_requires_fuel_and_rain_extinguish(canon);
        Ok(Self {
            id,
            station_id,
            station_tag: canon.to_string(),
            state: if fuel_station {
                ProductionState::TurnedOff
            } else {
                ProductionState::Idle
            },
            requires_fuel: fuel_station,
            extinguish_in_rain: fuel_station,
            is_sheltered,
            combustion_rate_mult: DEFAULT_COMBUSTION_RATE_MULT,
            use_old_fuel_on_restart: DEFAULT_USE_OLD_FUEL_ON_RESTART,
            active_fuel_remaining_s: 0.0,
            exact_fuel_s: 0.0,
            active_fuel_item: None,
            fuel_slots: Vec::new(),
            queue: Vec::new(),
            max_craft_amount: DEFAULT_MAX_CRAFT_AMOUNT,
            dirty: true,
        })
    }

    /// Add combustible fuel to `fuel_slots`, stacking identical `ItemId`s.
    pub fn add_fuel(
        &mut self,
        item: ItemId,
        amount: u32,
        registry: &MstRegistry,
    ) -> Result<(), MstError> {
        if amount == 0 {
            return Err(MstError::RuleViolation(
                "Fuel amount must be at least 1".to_string(),
            ));
        }
        if fuel_burn_seconds(item, registry).is_none() {
            return Err(MstError::RuleViolation(format!(
                "Item {} is not an accepted combustible fuel",
                item.0
            )));
        }
        if let Some(slot) = self.fuel_slots.iter_mut().find(|s| s.item == item) {
            slot.amount = slot.amount.saturating_add(amount);
        } else {
            self.fuel_slots.push(ItemQty { item, amount });
        }
        self.dirty = true;
        Ok(())
    }

    /// Whether any accepted combustible fuel remains in `fuel_slots` or active combustion.
    #[must_use]
    pub fn has_available_fuel(&self, registry: &MstRegistry) -> bool {
        self.active_fuel_remaining_s > 0.0 || self.has_fuel_in_slots(registry)
    }

    #[must_use]
    fn has_fuel_in_slots(&self, registry: &MstRegistry) -> bool {
        self.fuel_slots
            .iter()
            .any(|s| s.amount > 0 && fuel_burn_seconds(s.item, registry).is_some())
    }

    /// Consume 1 unit of highest-priority fuel (`Coal_Ore -> Wooden_Log -> Wooden_Plank -> Stick`).
    fn consume_next_fuel(&mut self, registry: &MstRegistry) -> Option<(ItemId, f32)> {
        // 1. Exact priority order
        for &(row, burn_s) in &ACCEPTED_FUEL_PRIORITY {
            if let Some(target_id) = registry.item_id(row)
                && let Some(idx) = self
                    .fuel_slots
                    .iter()
                    .position(|s| s.item == target_id && s.amount > 0)
            {
                self.fuel_slots[idx].amount -= 1;
                if self.fuel_slots[idx].amount == 0 {
                    self.fuel_slots.remove(idx);
                }
                self.active_fuel_item = Some(target_id);
                self.sync_exact_fuel();
                self.exact_fuel_s += f64::from(burn_s);
                self.active_fuel_remaining_s = self.exact_fuel_s as f32;
                self.dirty = true;
                return Some((target_id, burn_s));
            }
        }
        // 2. Fallback for modded combustible items
        let mut fallback_idx = None;
        for (idx, s) in self.fuel_slots.iter().enumerate() {
            if s.amount > 0 && fuel_burn_seconds(s.item, registry).is_some() {
                fallback_idx = Some(idx);
                break;
            }
        }
        if let Some(idx) = fallback_idx {
            let item = self.fuel_slots[idx].item;
            let burn_s = fuel_burn_seconds(item, registry)?;
            self.fuel_slots[idx].amount -= 1;
            if self.fuel_slots[idx].amount == 0 {
                self.fuel_slots.remove(idx);
            }
            self.active_fuel_item = Some(item);
            self.sync_exact_fuel();
            self.exact_fuel_s += f64::from(burn_s);
            self.active_fuel_remaining_s = self.exact_fuel_s as f32;
            self.dirty = true;
            return Some((item, burn_s));
        }
        None
    }

    /// Turn the station ON (`TurnedOn`), enforcing rain shelter & fuel rules.
    ///
    /// Returns `Ok(true)` if turned on, `Ok(false)` if blocked by rain (stays `TurnedOff`)
    /// or missing fuel (moves to `Idle`).
    pub fn turn_on(&mut self, is_raining: bool, registry: &MstRegistry) -> Result<bool, MstError> {
        if self.requires_fuel {
            if is_raining && self.extinguish_in_rain && !self.is_sheltered {
                self.state = ProductionState::TurnedOff;
                self.dirty = true;
                return Ok(false);
            }
            self.sync_exact_fuel();
            if !self.use_old_fuel_on_restart {
                self.active_fuel_remaining_s = 0.0;
                self.exact_fuel_s = 0.0;
                self.active_fuel_item = None;
            }
            if self.active_fuel_remaining_s <= 0.0 && self.consume_next_fuel(registry).is_none() {
                self.state = ProductionState::Idle;
                self.dirty = true;
                return Ok(false);
            }
            self.state = ProductionState::TurnedOn;
            self.dirty = true;
            Ok(true)
        } else {
            self.state = if self.queue.is_empty() {
                ProductionState::Idle
            } else {
                ProductionState::TurnedOn
            };
            self.dirty = true;
            Ok(self.state == ProductionState::TurnedOn)
        }
    }

    /// Turn the station OFF manually (`TurnedOff`), preserving active fuel when
    /// `use_old_fuel_on_restart == true`.
    pub fn turn_off(&mut self) {
        if !self.use_old_fuel_on_restart {
            self.active_fuel_remaining_s = 0.0;
            self.exact_fuel_s = 0.0;
            self.active_fuel_item = None;
        }
        self.state = ProductionState::TurnedOff;
        self.dirty = true;
    }

    fn sync_exact_fuel(&mut self) {
        if (self.exact_fuel_s as f32 - self.active_fuel_remaining_s).abs() > 1e-4 {
            self.exact_fuel_s = f64::from(self.active_fuel_remaining_s);
        }
    }

    /// Validate and enqueue `count` units of `recipe_id` on this station.
    pub fn enqueue_recipe(
        &mut self,
        recipe_id: RecipeId,
        count: u32,
        known_recipes: &impl RecipeKnowledge,
        registry: &MstRegistry,
    ) -> Result<(), MstError> {
        enqueue_recipe(self, recipe_id, count, known_recipes, registry)
    }

    /// Advance fuel combustion (`0.01 s` cadence / exact continuous integral) and crafting queue.
    pub fn tick(
        &mut self,
        dt_s: f32,
        is_raining: bool,
        registry: &MstRegistry,
    ) -> Vec<CompletedCraft> {
        let mut completed = Vec::new();
        if dt_s < 0.0 || !dt_s.is_finite() {
            return completed;
        }

        // Weather extinguish rule for uncovered fuel stations
        if is_raining && self.requires_fuel && self.extinguish_in_rain && !self.is_sheltered {
            if self.state != ProductionState::TurnedOff {
                if !self.use_old_fuel_on_restart {
                    self.active_fuel_remaining_s = 0.0;
                    self.exact_fuel_s = 0.0;
                    self.active_fuel_item = None;
                }
                self.state = ProductionState::TurnedOff;
                self.dirty = true;
            }
            return completed;
        }

        if self.state != ProductionState::TurnedOn {
            return completed;
        }

        if !self.requires_fuel && self.queue.is_empty() {
            self.state = ProductionState::Idle;
            self.dirty = true;
            return completed;
        }

        let mut remaining_dt = dt_s;
        let rate = self.combustion_rate_mult.max(0.0);

        // Guard loop against degenerate zero-time recipes
        let mut safety_iters = 0_u32;
        while remaining_dt > 1e-6 && self.state == ProductionState::TurnedOn {
            safety_iters += 1;
            if safety_iters > 100_000 {
                break;
            }

            if !self.requires_fuel {
                self.advance_queue(remaining_dt, registry, &mut completed);
                if self.queue.is_empty() {
                    self.state = ProductionState::Idle;
                    self.dirty = true;
                }
                break;
            }

            // Fuel-burning station
            self.sync_exact_fuel();
            if self.active_fuel_remaining_s <= 0.0 && self.consume_next_fuel(registry).is_none() {
                self.state = ProductionState::Idle;
                self.dirty = true;
                break;
            }

            let fuel_dt = if rate > 0.0 {
                (self.exact_fuel_s / f64::from(rate)) as f32
            } else {
                f32::INFINITY
            };

            let next_item_dt = self
                .queue
                .first()
                .map(|o| (o.craft_time_s - o.elapsed_s).max(0.0))
                .unwrap_or(f32::INFINITY);

            let step_dt = remaining_dt.min(fuel_dt).min(next_item_dt);
            if step_dt > 0.0 && rate > 0.0 {
                self.sync_exact_fuel();
                let burn = f64::from(step_dt) * f64::from(rate);
                let new_rem = (self.exact_fuel_s - burn).max(0.0);
                self.exact_fuel_s = if new_rem <= 1e-5 { 0.0 } else { new_rem };
                self.active_fuel_remaining_s = self.exact_fuel_s as f32;
                self.dirty = true;
            }

            let had_work = !self.queue.is_empty();
            if had_work {
                self.advance_queue(step_dt, registry, &mut completed);
            }

            remaining_dt -= step_dt;

            if had_work && self.queue.is_empty() {
                self.state = ProductionState::Idle;
                self.dirty = true;
                break;
            }

            if self.active_fuel_remaining_s <= 0.0 && !self.has_fuel_in_slots(registry) {
                self.state = ProductionState::Idle;
                self.dirty = true;
                break;
            }
        }

        completed
    }

    fn advance_queue(
        &mut self,
        mut dt: f32,
        registry: &MstRegistry,
        completed: &mut Vec<CompletedCraft>,
    ) {
        while dt >= 0.0 && !self.queue.is_empty() {
            let head = &mut self.queue[0];
            let needed = (head.craft_time_s - head.elapsed_s).max(0.0);
            if dt + 1e-5 >= needed {
                dt = (dt - needed).max(0.0);
                head.elapsed_s = 0.0;
                head.remaining_count = head.remaining_count.saturating_sub(1);
                let rid = head.recipe_id;
                if let Some(recipe) = registry.recipe(rid) {
                    completed.push(CompletedCraft {
                        station_actor_id: self.id,
                        station_id: self.station_id,
                        recipe_id: rid,
                        outputs: recipe.outputs.clone(),
                        xp_rewards: recipe.xp_rewards.clone(),
                    });
                }
                if head.remaining_count == 0 {
                    self.queue.remove(0);
                }
                self.dirty = true;
                if dt <= 1e-6 {
                    break;
                }
            } else {
                head.elapsed_s += dt;
                self.dirty = true;
                break;
            }
        }
    }
}

/// Validate station compatibility, recipe knowledge, `<= 6` queue capacity, and `<= 100`
/// craft count, then push a [`CraftOrder`] onto `station.queue`.
pub fn enqueue_recipe(
    station: &mut CraftingStation,
    recipe_id: RecipeId,
    count: u32,
    known_recipes: &impl RecipeKnowledge,
    registry: &MstRegistry,
) -> Result<(), MstError> {
    if count == 0 || count > station.max_craft_amount {
        return Err(MstError::RuleViolation(format!(
            "Craft count {count} out of range 1..={}",
            station.max_craft_amount
        )));
    }
    if station.queue.len() >= MAX_CRAFT_QUEUE_SLOTS {
        return Err(MstError::RuleViolation(format!(
            "Crafting station {} queue is full ({MAX_CRAFT_QUEUE_SLOTS} slots max)",
            station.id.0
        )));
    }
    let recipe = registry
        .recipe(recipe_id)
        .ok_or_else(|| MstError::UnknownId {
            kind: "recipe",
            key: recipe_id.0.to_string(),
        })?;

    let station_matches = (station.station_id.is_valid()
        && recipe.stations.contains(&station.station_id))
        || recipe
            .station_tags
            .iter()
            .any(|t| canonical_station_tag(t) == canonical_station_tag(&station.station_tag));

    if !station_matches {
        return Err(MstError::RuleViolation(format!(
            "Recipe '{}' cannot be crafted at station '{}'",
            recipe.row_name, station.station_tag
        )));
    }

    if !recipe.known_by_default && !known_recipes.knows(recipe_id) {
        return Err(MstError::Unauthorized(format!(
            "Recipe '{}' is not unlocked/known yet",
            recipe.row_name
        )));
    }

    station.queue.push(CraftOrder {
        recipe_id,
        remaining_count: count,
        total_count: count,
        elapsed_s: 0.0,
        craft_time_s: recipe.craft_time_s.max(0.01),
    });

    if station.state == ProductionState::Idle
        && (!station.requires_fuel || station.has_available_fuel(registry))
    {
        station.state = ProductionState::TurnedOn;
    }
    station.dirty = true;
    Ok(())
}

/// Complete server-authoritative crafting & fuel production world (`Resource`, `Serialize, Deserialize`).
#[derive(Clone, Debug, PartialEq, Resource, Serialize, Deserialize)]
pub struct ProductionWorld {
    pub stations: BTreeMap<PersistentActorId, CraftingStation>,
    pub next_station_actor_id: u32,
}

impl Default for ProductionWorld {
    fn default() -> Self {
        Self::new()
    }
}

impl ProductionWorld {
    /// Create an empty [`ProductionWorld`].
    #[must_use]
    pub fn new() -> Self {
        Self {
            stations: BTreeMap::new(),
            next_station_actor_id: 1,
        }
    }

    /// Spawn and register a [`CraftingStation`] by name or tag.
    pub fn spawn_station(
        &mut self,
        station_name_or_tag: &str,
        is_sheltered: bool,
        registry: &MstRegistry,
    ) -> Result<PersistentActorId, MstError> {
        let id = PersistentActorId(self.next_station_actor_id);
        self.next_station_actor_id = self.next_station_actor_id.wrapping_add(1).max(1);
        let station = CraftingStation::new(id, station_name_or_tag, is_sheltered, registry)?;
        self.stations.insert(id, station);
        Ok(id)
    }

    /// Insert a pre-constructed [`CraftingStation`].
    pub fn insert_station(&mut self, station: CraftingStation) {
        self.next_station_actor_id = self
            .next_station_actor_id
            .max(station.id.0.saturating_add(1));
        self.stations.insert(station.id, station);
    }

    /// Lookup an immutable station reference.
    #[must_use]
    pub fn station(&self, id: PersistentActorId) -> Option<&CraftingStation> {
        self.stations.get(&id)
    }

    /// Lookup a mutable station reference.
    pub fn station_mut(&mut self, id: PersistentActorId) -> Option<&mut CraftingStation> {
        self.stations.get_mut(&id)
    }

    /// Add fuel to a station.
    pub fn add_fuel(
        &mut self,
        station_actor_id: PersistentActorId,
        item: ItemId,
        amount: u32,
        registry: &MstRegistry,
    ) -> Result<(), MstError> {
        let st = self
            .stations
            .get_mut(&station_actor_id)
            .ok_or_else(|| MstError::UnknownId {
                kind: "station_actor",
                key: station_actor_id.0.to_string(),
            })?;
        st.add_fuel(item, amount, registry)
    }

    /// Turn a station on.
    pub fn turn_on(
        &mut self,
        station_actor_id: PersistentActorId,
        is_raining: bool,
        registry: &MstRegistry,
    ) -> Result<bool, MstError> {
        let st = self
            .stations
            .get_mut(&station_actor_id)
            .ok_or_else(|| MstError::UnknownId {
                kind: "station_actor",
                key: station_actor_id.0.to_string(),
            })?;
        st.turn_on(is_raining, registry)
    }

    /// Turn a station off.
    pub fn turn_off(&mut self, station_actor_id: PersistentActorId) -> Result<(), MstError> {
        let st = self
            .stations
            .get_mut(&station_actor_id)
            .ok_or_else(|| MstError::UnknownId {
                kind: "station_actor",
                key: station_actor_id.0.to_string(),
            })?;
        st.turn_off();
        Ok(())
    }

    /// Enqueue a recipe on a station by `PersistentActorId`.
    pub fn enqueue_recipe(
        &mut self,
        station_actor_id: PersistentActorId,
        recipe_id: RecipeId,
        count: u32,
        known_recipes: &impl RecipeKnowledge,
        registry: &MstRegistry,
    ) -> Result<(), MstError> {
        let st = self
            .stations
            .get_mut(&station_actor_id)
            .ok_or_else(|| MstError::UnknownId {
                kind: "station_actor",
                key: station_actor_id.0.to_string(),
            })?;
        enqueue_recipe(st, recipe_id, count, known_recipes, registry)
    }

    /// Advance all stations for `dt_s` and emit all completed craft events.
    pub fn tick(
        &mut self,
        dt_s: f32,
        is_raining: bool,
        registry: &MstRegistry,
    ) -> Vec<CompletedCraft> {
        let mut all_completed = Vec::new();
        for station in self.stations.values_mut() {
            let mut done = station.tick(dt_s, is_raining, registry);
            all_completed.append(&mut done);
        }
        all_completed
    }

    /// Collect and clear dirty flags across stations for delta replication / persistence.
    pub fn drain_dirty_stations(&mut self) -> Vec<PersistentActorId> {
        let mut dirty = Vec::new();
        for (id, st) in &mut self.stations {
            if st.dirty {
                st.dirty = false;
                dirty.push(*id);
            }
        }
        dirty
    }
}

// ---------------------------------------------------------------------------
// Comprehensive Unit Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fuel_burn_times_priority_order_and_use_old_fuel_on_restart() {
        let reg = MstRegistry::builtin().unwrap();
        let coal = reg.item_id("Coal_Ore").unwrap();
        let log = reg.item_id("Wooden_Log").unwrap();
        let plank = reg.item_id("Wooden_Plank").unwrap();
        let stick = reg.item_id("Stick").unwrap();

        let expected = [(coal, 60.0), (log, 60.0), (plank, 35.0), (stick, 15.0)];
        for (fuel_item, burn_s) in expected {
            let mut world = ProductionWorld::new();
            let campfire = world.spawn_station("Campfire", false, &reg).unwrap();
            world.add_fuel(campfire, fuel_item, 1, &reg).unwrap();
            assert!(world.turn_on(campfire, false, &reg).unwrap());
            assert_eq!(world.station(campfire).unwrap().active_fuel_remaining_s, burn_s);

            // Step via canonical 0.01s ticks up to just before expiry
            let steps = ((burn_s - 0.1) / FUEL_TICK_S).round() as usize;
            for _ in 0..steps {
                world.tick(FUEL_TICK_S, false, &reg);
            }
            assert_eq!(world.station(campfire).unwrap().state, ProductionState::TurnedOn);

            // Final 0.1s exhausts fuel -> Idle
            world.tick(0.1, false, &reg);
            assert_eq!(world.station(campfire).unwrap().state, ProductionState::Idle);
            assert_eq!(world.station(campfire).unwrap().active_fuel_remaining_s, 0.0);
        }

        // Verify priority order: Stick added before Coal_Ore still burns Coal_Ore first!
        let mut st = CraftingStation::new(PersistentActorId(10), "Campfire", false, &reg).unwrap();
        st.add_fuel(stick, 1, &reg).unwrap();
        st.add_fuel(plank, 1, &reg).unwrap();
        st.add_fuel(log, 1, &reg).unwrap();
        st.add_fuel(coal, 1, &reg).unwrap();

        assert!(st.turn_on(false, &reg).unwrap());
        assert_eq!(st.active_fuel_item, Some(coal));
        assert_eq!(st.active_fuel_remaining_s, 60.0);

        // Verify use_old_fuel_on_restart = true preserves partial fuel across off/on
        st.tick(20.0, false, &reg);
        assert!((st.active_fuel_remaining_s - 40.0).abs() < 1e-3);
        st.turn_off();
        assert_eq!(st.state, ProductionState::TurnedOff);
        assert!(st.turn_on(false, &reg).unwrap());
        assert!((st.active_fuel_remaining_s - 40.0).abs() < 1e-3);
        assert_eq!(st.active_fuel_item, Some(coal));

        // Exhaust coal, verify next consumed in priority is Wooden_Log -> Wooden_Plank -> Stick
        st.tick(40.1, false, &reg);
        assert_eq!(st.active_fuel_item, Some(log));
        st.tick(60.0, false, &reg);
        assert_eq!(st.active_fuel_item, Some(plank));
        st.tick(35.0, false, &reg);
        assert_eq!(st.active_fuel_item, Some(stick));
        st.tick(15.0, false, &reg);
        assert_eq!(st.state, ProductionState::Idle);
    }

    #[test]
    fn rain_extinguishes_uncovered_campfire_while_sheltered_forge_keeps_burning() {
        let reg = MstRegistry::builtin().unwrap();
        let coal = reg.item_id("Coal_Ore").unwrap();
        let log = reg.item_id("Wooden_Log").unwrap();

        let mut world = ProductionWorld::new();
        let campfire = world.spawn_station("Campfire", false, &reg).unwrap();
        let forge = world.spawn_station("Forge", true, &reg).unwrap();

        assert!(world.station(campfire).unwrap().extinguish_in_rain);
        assert!(world.station(forge).unwrap().extinguish_in_rain);

        world.add_fuel(campfire, log, 1, &reg).unwrap();
        world.add_fuel(forge, coal, 1, &reg).unwrap();

        assert!(world.turn_on(campfire, false, &reg).unwrap());
        assert!(world.turn_on(forge, false, &reg).unwrap());

        // Rain begins: uncovered Campfire turns off (saving remaining fuel), sheltered Forge keeps burning
        world.tick(5.0, true, &reg);
        let cf = world.station(campfire).unwrap();
        let fg = world.station(forge).unwrap();
        assert_eq!(cf.state, ProductionState::TurnedOff);
        assert_eq!(cf.active_fuel_remaining_s, 60.0);
        assert_eq!(fg.state, ProductionState::TurnedOn);
        assert!((fg.active_fuel_remaining_s - 55.0).abs() < 1e-3);

        // Trying to re-ignite uncovered Campfire during rain fails
        assert!(!world.turn_on(campfire, true, &reg).unwrap());
        assert_eq!(world.station(campfire).unwrap().state, ProductionState::TurnedOff);
    }

    #[test]
    fn six_slot_queue_limit_max_craft_amount_and_known_recipe_gating() {
        let mut reg = MstRegistry::builtin().unwrap();
        let iron_ingot_id = *reg.recipe_by_row.get("Iron_Ingot").unwrap();
        let steel_ingot_id = *reg.recipe_by_row.get("Steel_Ingot").unwrap();
        let plank_id = *reg.recipe_by_row.get("Wooden_Plank").unwrap();

        // Gate Steel_Ingot behind unlock discovery
        reg.recipes[steel_ingot_id.as_usize()].known_by_default = false;

        let mut smelter = CraftingStation::new(PersistentActorId(1), "Smelter", true, &reg).unwrap();
        let mut known = BTreeSet::new();

        // Wrong station rejected (Workbench Wooden_Plank on Smelter)
        assert!(enqueue_recipe(&mut smelter, plank_id, 1, &known, &reg).is_err());
        // Locked recipe rejected when not in known_recipes
        assert!(matches!(
            enqueue_recipe(&mut smelter, steel_ingot_id, 1, &known, &reg),
            Err(MstError::Unauthorized(_))
        ));
        // Count 0 or > 100 rejected
        assert!(enqueue_recipe(&mut smelter, iron_ingot_id, 0, &known, &reg).is_err());
        assert!(enqueue_recipe(&mut smelter, iron_ingot_id, 101, &known, &reg).is_err());

        // Unlock Steel_Ingot and fill all 6 queue slots
        known.insert(steel_ingot_id);
        for slot in 0..6 {
            let rid = if slot % 2 == 0 {
                iron_ingot_id
            } else {
                steel_ingot_id
            };
            enqueue_recipe(&mut smelter, rid, 100, &known, &reg).unwrap();
        }
        assert_eq!(smelter.queue.len(), 6);
        // 7th slot must fail
        assert!(enqueue_recipe(&mut smelter, iron_ingot_id, 1, &known, &reg).is_err());
    }

    #[test]
    fn real_builtin_recipes_craft_on_smelter_workbench_player_and_campfire() {
        let reg = MstRegistry::builtin().unwrap();
        let known = BTreeSet::new();
        let coal = reg.item_id("Coal_Ore").unwrap();
        let stick = reg.item_id("Stick").unwrap();

        let iron_ingot_r = *reg.recipe_by_row.get("Iron_Ingot").unwrap();
        let wooden_plank_r = *reg.recipe_by_row.get("Wooden_Plank").unwrap();
        let stone_hatchet_r = *reg.recipe_by_row.get("Stone_Hatchet").unwrap();
        let cooked_meat_r = *reg.recipe_by_row.get("Cooked_Meat").unwrap();

        let mut world = ProductionWorld::new();
        let smelter = world.spawn_station("Smelter", true, &reg).unwrap();
        let workbench = world.spawn_station("Workbench", true, &reg).unwrap();
        let player = world.spawn_station("Player", true, &reg).unwrap();
        let campfire = world.spawn_station("Campfire", true, &reg).unwrap();

        world.add_fuel(smelter, coal, 1, &reg).unwrap();
        world.add_fuel(campfire, stick, 1, &reg).unwrap();

        world
            .enqueue_recipe(smelter, iron_ingot_r, 2, &known, &reg)
            .unwrap();
        world
            .enqueue_recipe(workbench, wooden_plank_r, 1, &known, &reg)
            .unwrap();
        world
            .enqueue_recipe(player, stone_hatchet_r, 1, &known, &reg)
            .unwrap();
        world
            .enqueue_recipe(campfire, cooked_meat_r, 1, &known, &reg)
            .unwrap();

        world.turn_on(smelter, false, &reg).unwrap();
        world.turn_on(campfire, false, &reg).unwrap();

        // Workbench & Player auto-started on enqueue; Smelter & Campfire are TurnedOn
        // Each recipe default craft_time_s = 5.0s -> tick 10.0s finishes 2x Iron_Ingot + 1x Plank + 1x Hatchet + 1x Cooked_Meat
        let completed = world.tick(10.0, false, &reg);
        assert_eq!(completed.len(), 5);

        // Verify Smelter crafted 2 Iron_Ingot with Smithing XP and conserved 50.0s of Coal_Ore!
        let iron_ingot_item = reg.item_id("Iron_Ingot").unwrap();
        let smithing = reg.skill_id("Skill.Smithing").unwrap();
        let smelter_done: Vec<_> = completed
            .iter()
            .filter(|c| c.station_actor_id == smelter)
            .collect();
        assert_eq!(smelter_done.len(), 2);
        assert_eq!(smelter_done[0].outputs, vec![ItemQty { item: iron_ingot_item, amount: 1 }]);
        assert_eq!(smelter_done[0].xp_rewards, vec![(smithing, 7.5)]);
        assert_eq!(world.station(smelter).unwrap().state, ProductionState::Idle);
        assert!((world.station(smelter).unwrap().active_fuel_remaining_s - 50.0).abs() < 1e-3);

        // Verify Workbench output 4 Wooden_Plank & Construction XP
        let plank_item = reg.item_id("Wooden_Plank").unwrap();
        let wb_done = completed
            .iter()
            .find(|c| c.station_actor_id == workbench)
            .unwrap();
        assert_eq!(wb_done.outputs, vec![ItemQty { item: plank_item, amount: 4 }]);
        assert_eq!(world.station(workbench).unwrap().state, ProductionState::Idle);

        // Verify Player output 1 Stone_Hatchet
        let hatchet_item = reg.item_id("Stone_Hatchet").unwrap();
        let pl_done = completed
            .iter()
            .find(|c| c.station_actor_id == player)
            .unwrap();
        assert_eq!(pl_done.outputs, vec![ItemQty { item: hatchet_item, amount: 1 }]);

        // Verify Campfire output 1 Cooked_Meat & saved 10.0s of Stick fuel
        let meat_item = reg.item_id("Cooked_Meat").unwrap();
        let cf_done = completed
            .iter()
            .find(|c| c.station_actor_id == campfire)
            .unwrap();
        assert_eq!(cf_done.outputs, vec![ItemQty { item: meat_item, amount: 1 }]);
        assert_eq!(world.station(campfire).unwrap().state, ProductionState::Idle);
        assert!((world.station(campfire).unwrap().active_fuel_remaining_s - 10.0).abs() < 1e-3);

        // Verify GlobalSave Serialize/Deserialize roundtrip
        let saved = serde_json::to_string(&world).unwrap();
        let restored: ProductionWorld = serde_json::from_str(&saved).unwrap();
        assert_eq!(world, restored);
    }

    #[test]
    fn cooking_pot_forge_all_fuel_stations_rain_and_combustion_rate_mult() {
        let reg = MstRegistry::builtin().unwrap();
        let coal = reg.item_id("Coal_Ore").unwrap();
        let stick = reg.item_id("Stick").unwrap();
        let cooked_fish_r = *reg.recipe_by_row.get("Cooked_Fish").unwrap();
        let iron_sword_r = *reg.recipe_by_row.get("Basic_Iron_Sword").unwrap();

        let mut world = ProductionWorld::new();
        let pot = world.spawn_station("Cooking_Pot", false, &reg).unwrap();
        let forge = world.spawn_station("Forge", true, &reg).unwrap();
        assert!(world.station(pot).unwrap().extinguish_in_rain);
        assert!(world.station(forge).unwrap().extinguish_in_rain);

        world.add_fuel(pot, stick, 1, &reg).unwrap();
        world.add_fuel(forge, coal, 1, &reg).unwrap();
        world.station_mut(forge).unwrap().combustion_rate_mult = 2.0;

        let known = HashSet::new();
        world.enqueue_recipe(pot, cooked_fish_r, 1, &known, &reg).unwrap();
        world.enqueue_recipe(forge, iron_sword_r, 1, &known, &reg).unwrap();
        world.turn_on(pot, false, &reg).unwrap();
        world.turn_on(forge, false, &reg).unwrap();

        // Rain extinguishes uncovered Cooking_Pot immediately while sheltered Forge crafts & burns at 2.0x
        let done = world.tick(5.0, true, &reg);
        assert_eq!(world.station(pot).unwrap().state, ProductionState::TurnedOff);
        assert_eq!(done.len(), 1);
        assert_eq!(done[0].recipe_id, iron_sword_r);
        assert!((world.station(forge).unwrap().active_fuel_remaining_s - 50.0).abs() < 1e-3);

        // Test use_old_fuel_on_restart = false discards partial fuel on off/on
        let f_mut = world.station_mut(forge).unwrap();
        f_mut.use_old_fuel_on_restart = false;
        f_mut.turn_off();
        assert_eq!(f_mut.active_fuel_remaining_s, 0.0);
        assert!(!f_mut.turn_on(false, &reg).unwrap());
    }
}
