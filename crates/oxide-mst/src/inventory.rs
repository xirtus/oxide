// SPDX-License-Identifier: MPL-2.0
//! 2D rotatable jigsaw inventory grids, hotbar, equipment/attachment loadouts, perishables,
//! starter kit grants, and deterministic `AC_Item_Allocator` chest restocking for `oxide-mst`.

use std::collections::HashMap;
use std::sync::OnceLock;

use bevy_ecs::prelude::{Component, Event, Resource};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::data::{ITEMS_JSON, ItemDef, LOOT_AND_VENDORS_JSON, MstRegistry};
use crate::ids::{DeterministicRng, ItemId, LootListId, MstError, QualityTier};

/// Maximum single split-stack size in MST (`split_stack`).
pub const MAX_SPLIT_QUANTITY: u32 = 100;

/// Default stack size for stackable MST items whose DataTable row omits `StackableAttributes`.
pub const DEFAULT_STACK_SIZE: u32 = 100;

/// Default player inventory weight capacity (`Attribute.Persistent.Character.Maximum Inventory Weight`).
pub const DEFAULT_PLAYER_MAX_WEIGHT: f32 = 250.0;

/// Default `AC_Item_Allocator` reallocation interval in seconds (`480.0 s`).
pub const DEFAULT_ALLOCATOR_REALLOCATE_TIME_S: f32 = 480.0;

/// Default `AC_Item_Allocator` full reset interval in seconds (`600.0 s`).
pub const DEFAULT_ALLOCATOR_RESET_TIME_S: f32 = 600.0;

/// Default `AC_Item_Allocator` global item cap (`200`).
pub const DEFAULT_ALLOCATOR_MAX_ITEMS: u32 = 200;

#[derive(Clone, Debug)]
struct ItemJsonMeta {
    stackable: bool,
    max_stack: u32,
    has_durability: bool,
    has_repair_recipe: bool,
    is_perishable: bool,
    bonus_max_weight: f32,
    armor: f32,
}

static ITEM_META_CACHE: OnceLock<HashMap<String, ItemJsonMeta>> = OnceLock::new();
static LOOT_CATEGORY_CACHE: OnceLock<HashMap<String, Vec<String>>> = OnceLock::new();

fn item_meta_cache() -> &'static HashMap<String, ItemJsonMeta> {
    ITEM_META_CACHE.get_or_init(|| {
        let mut map = HashMap::new();
        let Ok(root) = serde_json::from_str::<HashMap<String, Value>>(ITEMS_JSON) else {
            return map;
        };
        for (row_name, row) in root {
            let stk = row.get("StackableAttributes");
            let stackable = stk
                .and_then(|s| s.get("Stackable").or_else(|| s.get("IsStackable")))
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let max_stack = if stackable {
                stk.and_then(|s| s.get("Maxstacksize").or_else(|| s.get("MaxStackSize")))
                    .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f.max(1.0) as u64)))
                    .map(|v| (v as u32).max(1))
                    .unwrap_or(DEFAULT_STACK_SIZE)
            } else {
                1
            };

            let dur = row.get("DurabilityAttributes");
            let has_durability = dur
                .and_then(|d| d.get("HasDurability"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let has_repair_recipe = dur
                .and_then(|d| d.get("Itemsrequiredtorepair"))
                .and_then(Value::as_array)
                .is_some_and(|arr| {
                    arr.iter()
                        .any(|entry| entry.get("Item").and_then(|i| i.get("RowName")).is_some())
                });
            let is_perishable = dur
                .and_then(|d| d.get("Hasautomaticdecayininventory"))
                .and_then(Value::as_bool)
                .unwrap_or(false);

            let mut bonus_max_weight = 0.0_f32;
            let mut armor = 0.0_f32;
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
                    let attr_obj = entry.get("Attribute");
                    let val = attr_obj
                        .and_then(|a| a.get("Added").or_else(|| a.get("Base")))
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0) as f32;
                    if tag == "Attribute.Persistent.Character.Maximum Inventory Weight" {
                        bonus_max_weight += val;
                    } else if tag == "Attribute.Persistent.Combat.Generic.Armor" {
                        armor += val;
                    }
                }
            }

            map.insert(
                row_name,
                ItemJsonMeta {
                    stackable,
                    max_stack,
                    has_durability,
                    has_repair_recipe,
                    is_perishable,
                    bonus_max_weight,
                    armor,
                },
            );
        }
        map
    })
}

fn loot_category_cache() -> &'static HashMap<String, Vec<String>> {
    LOOT_CATEGORY_CACHE.get_or_init(|| {
        let mut map = HashMap::new();
        let Ok(root) = serde_json::from_str::<Value>(LOOT_AND_VENDORS_JSON) else {
            return map;
        };
        let Some(lists) = root.get("loot_lists").and_then(Value::as_object) else {
            return map;
        };
        for (row_name, row) in lists {
            let mut cats = Vec::new();
            if let Some(arr) = row
                .get("Categoriestoautomaticlyincludeinthelootlist")
                .and_then(Value::as_array)
            {
                for entry in arr {
                    if let Some(c) = entry.get("Categorytoinclude").and_then(Value::as_str) {
                        cats.push(c.to_string());
                    }
                }
            }
            if !cats.is_empty() {
                map.insert(row_name.clone(), cats);
            }
        }
        map
    })
}

/// Effective stackability and maximum stack size for an [`ItemDef`].
#[must_use]
pub fn effective_stack_cap(def: &ItemDef) -> (bool, u32) {
    if def.stackable {
        return (true, def.max_stack.max(1));
    }
    if let Some(meta) = item_meta_cache().get(&def.row_name) {
        return (meta.stackable, meta.max_stack.max(1));
    }
    (false, 1)
}

/// Whether an item supports repair in MST (`is_repairable` or equipment durability with non-perishable wear).
#[must_use]
pub fn is_item_repairable(def: &ItemDef) -> bool {
    if def.is_repairable {
        return true;
    }
    if def.perishable_seconds.is_some() {
        return false;
    }
    item_meta_cache()
        .get(&def.row_name)
        .is_some_and(|m| !m.is_perishable && (m.has_repair_recipe || m.has_durability))
}

/// Concrete runtime item stack stored inside a [`JigsawContainer`] or [`EquipmentLoadout`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ItemInstance {
    pub uid: u64,
    pub item: ItemId,
    pub quantity: u32,
    pub durability: f32,
    pub spoil_remaining_s: Option<f32>,
    pub quality: QualityTier,
}

impl ItemInstance {
    /// Construct a new [`ItemInstance`] initialized from `registry` defaults.
    #[must_use]
    pub fn new(uid: u64, item: ItemId, quantity: u32, registry: &MstRegistry) -> Self {
        Self::with_quality(uid, item, quantity, QualityTier::Bronze, registry)
    }

    /// Construct a new [`ItemInstance`] with an explicit [`QualityTier`].
    #[must_use]
    pub fn with_quality(
        uid: u64,
        item: ItemId,
        quantity: u32,
        quality: QualityTier,
        registry: &MstRegistry,
    ) -> Self {
        let def = registry.item(item);
        Self {
            uid,
            item,
            quantity,
            durability: def.map_or(100.0, |d| d.max_durability),
            spoil_remaining_s: def.and_then(|d| d.perishable_seconds),
            quality,
        }
    }
}

/// Single placed item stack in a 2D rotatable jigsaw grid container.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct JigsawPlacement {
    pub x: u8,
    pub y: u8,
    pub rotated: bool,
    pub instance: ItemInstance,
}

impl JigsawPlacement {
    /// Occupied `(width, height)` footprint in grid cells taking rotation into account.
    #[must_use]
    pub fn footprint(&self, registry: &MstRegistry) -> (u8, u8) {
        JigsawContainer::item_dims(self.instance.item, self.rotated, registry)
    }
}

/// Event emitted when a perishable stack expires inside [`JigsawContainer::tick_perishables`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Event)]
pub struct SpoiledItemEvent {
    pub uid: u64,
    pub original_item: ItemId,
    pub spoiled_into: ItemId,
    pub quantity: u32,
}

/// 2D rotatable jigsaw inventory container (`6×6` player backpack, chests, preserving bin, worn backpack).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Component)]
pub struct JigsawContainer {
    pub width: u8,
    pub height: u8,
    pub decay_multiplier: f32,
    pub max_weight: f32,
    pub placements: Vec<JigsawPlacement>,
    pub dirty: bool,
}

impl Default for JigsawContainer {
    fn default() -> Self {
        Self::player_backpack_6x6()
    }
}

impl JigsawContainer {
    /// Standard MST `6×6` (`36`-cell) player backpack with `250.0` weight threshold.
    #[must_use]
    pub fn player_backpack_6x6() -> Self {
        Self {
            width: 6,
            height: 6,
            decay_multiplier: 1.0,
            max_weight: DEFAULT_PLAYER_MAX_WEIGHT,
            placements: Vec::new(),
            dirty: false,
        }
    }

    /// Small storage chest (`4×3 = 12` cells).
    #[must_use]
    pub fn chest_small() -> Self {
        Self {
            width: 4,
            height: 3,
            decay_multiplier: 1.0,
            max_weight: 10_000.0,
            placements: Vec::new(),
            dirty: false,
        }
    }

    /// Medium storage chest (`6×4 = 24` cells).
    #[must_use]
    pub fn chest_medium() -> Self {
        Self {
            width: 6,
            height: 4,
            decay_multiplier: 1.0,
            max_weight: 10_000.0,
            placements: Vec::new(),
            dirty: false,
        }
    }

    /// Large storage chest (`6×6 = 36` cells).
    #[must_use]
    pub fn chest_large() -> Self {
        Self {
            width: 6,
            height: 6,
            decay_multiplier: 1.0,
            max_weight: 10_000.0,
            placements: Vec::new(),
            dirty: false,
        }
    }

    /// Preserving bin (`6×6 = 36` cells, `0.25×` perishable decay rate = `4×` spoil extension).
    #[must_use]
    pub fn preserving_bin() -> Self {
        Self {
            width: 6,
            height: 6,
            decay_multiplier: 0.25,
            max_weight: 10_000.0,
            placements: Vec::new(),
            dirty: false,
        }
    }

    /// Equippable `Backpack` sub-container (`4×4 = 16` cells).
    #[must_use]
    pub fn backpack_item() -> Self {
        Self {
            width: 4,
            height: 4,
            decay_multiplier: 1.0,
            max_weight: 100.0,
            placements: Vec::new(),
            dirty: false,
        }
    }

    /// Total cell capacity (`width * height`).
    #[inline]
    #[must_use]
    pub const fn slot_capacity(&self) -> usize {
        (self.width as usize) * (self.height as usize)
    }

    /// Resolve an item's `(width, height)` footprint, swapping axes when `rotated == true`.
    #[must_use]
    pub fn item_dims(item: ItemId, rotated: bool, registry: &MstRegistry) -> (u8, u8) {
        let (w, h) = registry
            .item(item)
            .map_or((1, 1), |d| (d.grid_w.max(1), d.grid_h.max(1)));
        if rotated { (h, w) } else { (w, h) }
    }

    /// Next unique instance UID strictly greater than all existing placement UIDs.
    #[must_use]
    pub fn next_uid(&self) -> u64 {
        self.placements
            .iter()
            .map(|p| p.instance.uid)
            .max()
            .unwrap_or(0)
            .saturating_add(1)
    }

    /// Build a row-major `width × height` occupancy grid storing occupying `uid` per cell.
    #[must_use]
    pub fn occupancy_grid(&self, registry: &MstRegistry) -> Vec<Option<u64>> {
        let w = usize::from(self.width);
        let h = usize::from(self.height);
        let mut grid = vec![None; w * h];
        for p in &self.placements {
            let (pw, ph) = p.footprint(registry);
            for dy in 0..usize::from(ph) {
                for dx in 0..usize::from(pw) {
                    let cx = usize::from(p.x) + dx;
                    let cy = usize::from(p.y) + dy;
                    if cx < w && cy < h {
                        grid[cy * w + cx] = Some(p.instance.uid);
                    }
                }
            }
        }
        grid
    }

    /// Exact 2D occupancy collision check against grid bounds and all other placements.
    #[must_use]
    pub fn fits_at(
        &self,
        x: u8,
        y: u8,
        w: u8,
        h: u8,
        ignore_uid: Option<u64>,
        registry: &MstRegistry,
    ) -> bool {
        Self::fits_in_slice(&self.placements, self.width, self.height, x, y, w, h, ignore_uid, registry)
    }

    #[allow(clippy::too_many_arguments)]
    fn fits_in_slice(
        placements: &[JigsawPlacement],
        grid_w: u8,
        grid_h: u8,
        x: u8,
        y: u8,
        w: u8,
        h: u8,
        ignore_uid: Option<u64>,
        registry: &MstRegistry,
    ) -> bool {
        if w == 0 || h == 0 {
            return false;
        }
        let x_end = u16::from(x) + u16::from(w);
        let y_end = u16::from(y) + u16::from(h);
        if x_end > u16::from(grid_w) || y_end > u16::from(grid_h) {
            return false;
        }

        for p in placements {
            if ignore_uid == Some(p.instance.uid) {
                continue;
            }
            let (pw, ph) = Self::item_dims(p.instance.item, p.rotated, registry);
            let px0 = u16::from(p.x);
            let py0 = u16::from(p.y);
            let px1 = px0 + u16::from(pw);
            let py1 = py0 + u16::from(ph);
            let overlaps = u16::from(x) < px1
                && px0 < x_end
                && u16::from(y) < py1
                && py0 < y_end;
            if overlaps {
                return false;
            }
        }
        true
    }

    /// Find the first valid `(x, y, rotated)` placement: tries unrotated across the grid first,
    /// then 90° rotated if needed.
    #[must_use]
    pub fn find_fit(&self, item: ItemId, registry: &MstRegistry) -> Option<(u8, u8, bool)> {
        Self::find_fit_in_slice(&self.placements, self.width, self.height, item, None, registry)
    }

    fn find_fit_in_slice(
        placements: &[JigsawPlacement],
        grid_w: u8,
        grid_h: u8,
        item: ItemId,
        ignore_uid: Option<u64>,
        registry: &MstRegistry,
    ) -> Option<(u8, u8, bool)> {
        let (uw, uh) = Self::item_dims(item, false, registry);
        for y in 0..grid_h {
            for x in 0..grid_w {
                if Self::fits_in_slice(placements, grid_w, grid_h, x, y, uw, uh, ignore_uid, registry)
                {
                    return Some((x, y, false));
                }
            }
        }
        if uw != uh {
            let (rw, rh) = (uh, uw);
            for y in 0..grid_h {
                for x in 0..grid_w {
                    if Self::fits_in_slice(
                        placements,
                        grid_w,
                        grid_h,
                        x,
                        y,
                        rw,
                        rh,
                        ignore_uid,
                        registry,
                    ) {
                        return Some((x, y, true));
                    }
                }
            }
        }
        None
    }

    /// Explicitly place an [`ItemInstance`] at `(x, y)` with rotation flag after collision validation.
    pub fn place_at(
        &mut self,
        x: u8,
        y: u8,
        rotated: bool,
        instance: ItemInstance,
        registry: &MstRegistry,
    ) -> Result<(), MstError> {
        if instance.quantity == 0 {
            return Err(MstError::RuleViolation(
                "cannot place zero-quantity item".to_string(),
            ));
        }
        if registry.item(instance.item).is_none() {
            return Err(MstError::UnknownId {
                kind: "item",
                key: instance.item.0.to_string(),
            });
        }
        let (w, h) = Self::item_dims(instance.item, rotated, registry);
        if !self.fits_at(x, y, w, h, None, registry) {
            return Err(MstError::RuleViolation(format!(
                "item {:?} ({w}x{h}) does not fit at ({x}, {y}) in {}x{} container",
                instance.item, self.width, self.height
            )));
        }
        self.placements.push(JigsawPlacement {
            x,
            y,
            rotated,
            instance,
        });
        self.dirty = true;
        Ok(())
    }

    /// Atomically add `quantity` units of `item`: merges into existing compatible stacks first,
    /// then allocates new unrotated or 90°-rotated placements. Returns all created/updated UIDs.
    pub fn add_item_auto(
        &mut self,
        item: ItemId,
        quantity: u32,
        quality: QualityTier,
        registry: &MstRegistry,
    ) -> Result<Vec<u64>, MstError> {
        if quantity == 0 {
            return Err(MstError::RuleViolation(
                "cannot add zero quantity".to_string(),
            ));
        }
        let def = registry.item(item).ok_or_else(|| MstError::UnknownId {
            kind: "item",
            key: item.0.to_string(),
        })?;
        let (stackable, max_stack) = effective_stack_cap(def);
        let max_stack = if stackable { max_stack } else { 1 };

        let mut working = self.placements.clone();
        let mut next_uid = self.next_uid();
        let mut remaining = quantity;
        let mut affected = Vec::new();

        if stackable && max_stack > 1 {
            for p in &mut working {
                if remaining == 0 {
                    break;
                }
                if p.instance.item == item
                    && p.instance.quality == quality
                    && p.instance.quantity < max_stack
                {
                    let room = max_stack - p.instance.quantity;
                    let take = remaining.min(room);
                    p.instance.quantity += take;
                    remaining -= take;
                    affected.push(p.instance.uid);
                }
            }
        }

        while remaining > 0 {
            let Some((x, y, rotated)) =
                Self::find_fit_in_slice(&working, self.width, self.height, item, None, registry)
            else {
                return Err(MstError::RuleViolation(format!(
                    "insufficient jigsaw grid space for item '{}'",
                    def.row_name
                )));
            };
            let chunk = remaining.min(max_stack);
            let uid = next_uid;
            next_uid = next_uid.saturating_add(1);
            let instance = ItemInstance::with_quality(uid, item, chunk, quality, registry);
            working.push(JigsawPlacement {
                x,
                y,
                rotated,
                instance,
            });
            affected.push(uid);
            remaining -= chunk;
        }

        self.placements = working;
        self.dirty = true;
        Ok(affected)
    }

    /// Move and/or rotate an existing placed item (`uid`) inside the grid.
    pub fn move_or_rotate(
        &mut self,
        uid: u64,
        new_x: u8,
        new_y: u8,
        new_rotated: bool,
        registry: &MstRegistry,
    ) -> Result<(), MstError> {
        let idx = self
            .placements
            .iter()
            .position(|p| p.instance.uid == uid)
            .ok_or_else(|| MstError::UnknownId {
                kind: "item_instance",
                key: uid.to_string(),
            })?;
        let item = self.placements[idx].instance.item;
        let (w, h) = Self::item_dims(item, new_rotated, registry);
        if !self.fits_at(new_x, new_y, w, h, Some(uid), registry) {
            return Err(MstError::RuleViolation(format!(
                "cannot move/rotate uid {uid} to ({new_x}, {new_y}) rotated={new_rotated}"
            )));
        }
        let p = &mut self.placements[idx];
        p.x = new_x;
        p.y = new_y;
        p.rotated = new_rotated;
        self.dirty = true;
        Ok(())
    }

    /// Split `split_qty` (`1..=100` and `< source.quantity`) into a newly fitted placement,
    /// returning the new stack's `uid`.
    pub fn split_stack(
        &mut self,
        uid: u64,
        split_qty: u32,
        registry: &MstRegistry,
    ) -> Result<u64, MstError> {
        if split_qty == 0 || split_qty > MAX_SPLIT_QUANTITY {
            return Err(MstError::RuleViolation(format!(
                "split quantity {split_qty} must be in 1..={MAX_SPLIT_QUANTITY}"
            )));
        }
        let idx = self
            .placements
            .iter()
            .position(|p| p.instance.uid == uid)
            .ok_or_else(|| MstError::UnknownId {
                kind: "item_instance",
                key: uid.to_string(),
            })?;
        let src_qty = self.placements[idx].instance.quantity;
        if split_qty >= src_qty {
            return Err(MstError::RuleViolation(format!(
                "split quantity {split_qty} must be strictly less than stack quantity {src_qty}"
            )));
        }

        let item = self.placements[idx].instance.item;
        let Some((x, y, rotated)) = self.find_fit(item, registry) else {
            return Err(MstError::RuleViolation(
                "no free jigsaw space available for split stack".to_string(),
            ));
        };

        let new_uid = self.next_uid();
        let mut new_inst = self.placements[idx].instance.clone();
        new_inst.uid = new_uid;
        new_inst.quantity = split_qty;
        self.placements[idx].instance.quantity -= split_qty;
        self.placements.push(JigsawPlacement {
            x,
            y,
            rotated,
            instance: new_inst,
        });
        self.dirty = true;
        Ok(new_uid)
    }

    /// Total quantity of `item` across all placements in this container.
    #[must_use]
    pub fn count_item(&self, item: ItemId) -> u32 {
        self.placements
            .iter()
            .filter(|p| p.instance.item == item)
            .map(|p| p.instance.quantity)
            .sum()
    }

    /// Lookup an [`ItemInstance`] by `uid`.
    #[must_use]
    pub fn get_instance(&self, uid: u64) -> Option<&ItemInstance> {
        self.placements
            .iter()
            .find(|p| p.instance.uid == uid)
            .map(|p| &p.instance)
    }

    /// Remove and return a single placed [`ItemInstance`] by `uid`.
    pub fn remove_instance(&mut self, uid: u64) -> Option<ItemInstance> {
        let idx = self
            .placements
            .iter()
            .position(|p| p.instance.uid == uid)?;
        self.dirty = true;
        Some(self.placements.remove(idx).instance)
    }

    /// Atomically remove `qty` units of `item` from matching placements.
    pub fn remove_item_qty(&mut self, item: ItemId, qty: u32) -> Result<u32, MstError> {
        if qty == 0 {
            return Err(MstError::RuleViolation(
                "cannot remove zero quantity".to_string(),
            ));
        }
        let available = self.count_item(item);
        if available < qty {
            return Err(MstError::RuleViolation(format!(
                "insufficient quantity of {:?}: requested {qty}, available {available}",
                item
            )));
        }

        let mut remaining = qty;
        for p in &mut self.placements {
            if remaining == 0 {
                break;
            }
            if p.instance.item == item {
                let take = remaining.min(p.instance.quantity);
                p.instance.quantity -= take;
                remaining -= take;
            }
        }
        self.placements.retain(|p| p.instance.quantity > 0);
        self.dirty = true;
        Ok(qty)
    }

    /// Subtract `amount` durability from `uid`, clamping at `0.0`. Returns `true` if broken (`<= 0.0`).
    pub fn consume_durability(
        &mut self,
        uid: u64,
        amount: f32,
        _registry: &MstRegistry,
    ) -> Result<bool, MstError> {
        if !amount.is_finite() || amount < 0.0 {
            return Err(MstError::RuleViolation(
                "durability consumption amount must be finite and >= 0".to_string(),
            ));
        }
        let inst = self
            .placements
            .iter_mut()
            .find(|p| p.instance.uid == uid)
            .map(|p| &mut p.instance)
            .ok_or_else(|| MstError::UnknownId {
                kind: "item_instance",
                key: uid.to_string(),
            })?;
        inst.durability = (inst.durability - amount).max(0.0);
        self.dirty = true;
        Ok(inst.durability <= 0.0)
    }

    /// Repair `uid` by `amount`, capped at `ItemDef::max_durability`. Returns updated durability.
    pub fn repair_item(
        &mut self,
        uid: u64,
        amount: f32,
        registry: &MstRegistry,
    ) -> Result<f32, MstError> {
        if !amount.is_finite() || amount < 0.0 {
            return Err(MstError::RuleViolation(
                "repair amount must be finite and >= 0".to_string(),
            ));
        }
        let idx = self
            .placements
            .iter()
            .position(|p| p.instance.uid == uid)
            .ok_or_else(|| MstError::UnknownId {
                kind: "item_instance",
                key: uid.to_string(),
            })?;
        let item = self.placements[idx].instance.item;
        let def = registry.item(item).ok_or_else(|| MstError::UnknownId {
            kind: "item",
            key: item.0.to_string(),
        })?;
        if !is_item_repairable(def) {
            return Err(MstError::RuleViolation(format!(
                "item '{}' is not repairable",
                def.row_name
            )));
        }
        let inst = &mut self.placements[idx].instance;
        inst.durability = (inst.durability + amount).min(def.max_durability);
        self.dirty = true;
        Ok(inst.durability)
    }

    /// Total carried weight across all placed stacks using `ItemDef::weight`.
    #[must_use]
    pub fn total_weight(&self, registry: &MstRegistry) -> f32 {
        self.placements
            .iter()
            .map(|p| {
                let unit_w = registry.item(p.instance.item).map_or(0.0, |d| d.weight);
                unit_w * (p.instance.quantity as f32)
            })
            .sum()
    }

    /// Whether total carried weight strictly exceeds `self.max_weight`.
    #[must_use]
    pub fn is_encumbered(&self, registry: &MstRegistry) -> bool {
        self.total_weight(registry) > self.max_weight
    }

    /// Advance perishable timers by `dt_s * self.decay_multiplier` (`0.25×` inside Preserving Bin),
    /// converting expired perishables into `item.spoils_into_row` (defaulting to `Spoiled_Meat`).
    pub fn tick_perishables(&mut self, dt_s: f32, registry: &MstRegistry) -> Vec<SpoiledItemEvent> {
        let mut events = Vec::new();
        if !dt_s.is_finite() || dt_s <= 0.0 || self.decay_multiplier <= 0.0 {
            return events;
        }
        let effective_dt = dt_s * self.decay_multiplier;
        let fallback_spoiled = registry.item_id("Spoiled_Meat");

        for p in &mut self.placements {
            let Some(rem) = &mut p.instance.spoil_remaining_s else {
                continue;
            };
            *rem -= effective_dt;
            if *rem <= 0.0 {
                let orig = p.instance.item;
                let target = registry
                    .item(orig)
                    .and_then(|d| d.spoils_into_row.as_deref())
                    .and_then(|row| registry.item_id(row))
                    .or(fallback_spoiled);
                if let Some(spoiled_id) = target {
                    p.instance.item = spoiled_id;
                    let target_def = registry.item(spoiled_id);
                    p.instance.spoil_remaining_s =
                        target_def.and_then(|d| d.perishable_seconds);
                    p.instance.durability = target_def.map_or(100.0, |d| d.max_durability);
                    events.push(SpoiledItemEvent {
                        uid: p.instance.uid,
                        original_item: orig,
                        spoiled_into: spoiled_id,
                        quantity: p.instance.quantity,
                    });
                } else {
                    *rem = 0.0;
                }
                self.dirty = true;
            }
        }
        events
    }
}

/// Binding stored in one of the `5` MST hotbar slots.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotbarSlot {
    pub uid: u64,
    pub item: ItemId,
}

/// `5`-slot player hotbar (`active_slot` in `0..5`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Component)]
pub struct Hotbar {
    pub slots: [Option<HotbarSlot>; 5],
    pub active_slot: u8,
}

impl Hotbar {
    /// Total number of hotbar slots (`5`).
    pub const SLOT_COUNT: usize = 5;

    /// Assign an item instance to hotbar slot `0..5`.
    pub fn assign(&mut self, slot: u8, uid: u64, item: ItemId) -> Result<(), MstError> {
        let idx = usize::from(slot);
        if idx >= Self::SLOT_COUNT {
            return Err(MstError::RuleViolation(format!(
                "hotbar slot {slot} out of range 0..{}",
                Self::SLOT_COUNT
            )));
        }
        self.slots[idx] = Some(HotbarSlot { uid, item });
        Ok(())
    }

    /// Clear a hotbar slot `0..5`.
    pub fn clear(&mut self, slot: u8) -> Result<(), MstError> {
        let idx = usize::from(slot);
        if idx >= Self::SLOT_COUNT {
            return Err(MstError::RuleViolation(format!(
                "hotbar slot {slot} out of range 0..{}",
                Self::SLOT_COUNT
            )));
        }
        self.slots[idx] = None;
        Ok(())
    }

    /// Select active hotbar slot `0..5`.
    pub fn select(&mut self, slot: u8) -> Result<(), MstError> {
        if usize::from(slot) >= Self::SLOT_COUNT {
            return Err(MstError::RuleViolation(format!(
                "hotbar slot {slot} out of range 0..{}",
                Self::SLOT_COUNT
            )));
        }
        self.active_slot = slot;
        Ok(())
    }

    /// Currently active hotbar binding, if assigned.
    #[must_use]
    pub fn active(&self) -> Option<HotbarSlot> {
        self.slots.get(usize::from(self.active_slot)).copied().flatten()
    }
}

/// `11` character equipment slots matching MST loadout layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum EquipmentSlot {
    Head = 0,
    Chest = 1,
    Legs = 2,
    Feet = 3,
    Hands = 4,
    Back = 5,
    PrimaryWeapon = 6,
    SecondaryWeapon = 7,
    Tool = 8,
    Ring = 9,
    Amulet = 10,
}

impl EquipmentSlot {
    /// Total number of character equipment slots (`11`).
    pub const COUNT: usize = 11;

    /// Canonical iteration order over all 11 equipment slots.
    pub const ALL: [Self; Self::COUNT] = [
        Self::Head,
        Self::Chest,
        Self::Legs,
        Self::Feet,
        Self::Hands,
        Self::Back,
        Self::PrimaryWeapon,
        Self::SecondaryWeapon,
        Self::Tool,
        Self::Ring,
        Self::Amulet,
    ];

    /// Dense array index `0..11`.
    #[inline]
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// `8` modular weapon attachment slot types (`E_Attachment_Type` + Silencer).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum AttachmentType {
    Scope = 0,
    Stock = 1,
    Underbarrel = 2,
    Muzzle = 3,
    Silencer = 4,
    Magazine = 5,
    Flashlight = 6,
    Laser = 7,
}

impl AttachmentType {
    /// Total number of weapon attachment slots (`8`).
    pub const COUNT: usize = 8;

    /// Canonical iteration order over all 8 attachment types.
    pub const ALL: [Self; Self::COUNT] = [
        Self::Scope,
        Self::Stock,
        Self::Underbarrel,
        Self::Muzzle,
        Self::Silencer,
        Self::Magazine,
        Self::Flashlight,
        Self::Laser,
    ];

    /// Dense array index `0..8`.
    #[inline]
    #[must_use]
    pub const fn index(self) -> usize {
        self as usize
    }
}

/// Equipped character gear (`11` [`EquipmentSlot`]s) + `8` [`AttachmentType`] weapon slots.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Component)]
pub struct EquipmentLoadout {
    pub slots: [Option<ItemInstance>; EquipmentSlot::COUNT],
    pub attachments: [Option<ItemInstance>; AttachmentType::COUNT],
}

impl EquipmentLoadout {
    /// Inspect the item currently equipped in `slot`.
    #[must_use]
    pub fn get(&self, slot: EquipmentSlot) -> Option<&ItemInstance> {
        self.slots[slot.index()].as_ref()
    }

    /// Check whether an item definition is compatible with `slot`.
    #[must_use]
    pub fn is_slot_compatible(slot: EquipmentSlot, def: &ItemDef) -> bool {
        let row = def.row_name.as_str();
        let has_cat = |c: &str| def.categories.iter().any(|x| x.eq_ignore_ascii_case(c));
        let has_tag_part = |s: &str| def.tags.iter().any(|t| t.contains(s));

        // Reject clearly non-equippable resources/consumables/structures unless explicitly tagged Equipment.
        let is_gear = has_cat("Equipment")
            || has_cat("Weapon")
            || has_cat("Tool")
            || has_cat("Armor")
            || has_cat("Clothing")
            || has_cat("Jewelry")
            || has_tag_part("Items.Equipment.");
        if !is_gear {
            return false;
        }

        match slot {
            EquipmentSlot::Head => {
                row.starts_with("Head_") || row.contains("Hat") || has_tag_part("Head")
            }
            EquipmentSlot::Chest => row.starts_with("Body_") || has_tag_part("Body"),
            EquipmentSlot::Legs => row.starts_with("Legs_") || has_tag_part("Legs"),
            EquipmentSlot::Feet => row.starts_with("Feet_") || has_tag_part("Feet"),
            EquipmentSlot::Hands => row.starts_with("Hands_") || has_tag_part("Hands"),
            EquipmentSlot::Back => row.contains("Backpack") || has_tag_part("Backpack"),
            EquipmentSlot::Ring => row.contains("Ring") || has_tag_part("Ring"),
            EquipmentSlot::Amulet => {
                row.contains("Necklace") || row.contains("Amulet") || has_tag_part("Necklace")
            }
            EquipmentSlot::PrimaryWeapon => {
                has_cat("Primary Weapon")
                    || has_cat("Weapon")
                    || has_tag_part("Melee.")
                    || has_tag_part("Rifle.")
                    || has_tag_part("Bow.")
                    || has_tag_part("Shotgun.")
                    || has_tag_part("Sniper.")
                    || has_tag_part("Throwable.")
            }
            EquipmentSlot::SecondaryWeapon => {
                has_cat("Secondary Weapon")
                    || has_cat("Weapon")
                    || has_tag_part("Pistol.")
                    || has_tag_part("Shield.")
                    || row == "Torch"
            }
            EquipmentSlot::Tool => {
                has_cat("Tool")
                    || has_tag_part("Hammer")
                    || has_tag_part("Building")
                    || has_tag_part("Farming")
                    || has_tag_part("Fishing")
                    || has_tag_part("Hatchet")
                    || has_tag_part("Pickaxe")
                    || row == "Torch"
            }
        }
    }

    /// Equip `instance` into `slot`, validating compatibility and returning any swapped-out item.
    pub fn equip(
        &mut self,
        slot: EquipmentSlot,
        instance: ItemInstance,
        registry: &MstRegistry,
    ) -> Result<Option<ItemInstance>, MstError> {
        let def = registry.item(instance.item).ok_or_else(|| MstError::UnknownId {
            kind: "item",
            key: instance.item.0.to_string(),
        })?;
        if !Self::is_slot_compatible(slot, def) {
            return Err(MstError::RuleViolation(format!(
                "item '{}' cannot be equipped in slot {:?}",
                def.row_name, slot
            )));
        }
        Ok(self.slots[slot.index()].replace(instance))
    }

    /// Unequip and return the item from `slot`.
    pub fn unequip(&mut self, slot: EquipmentSlot) -> Option<ItemInstance> {
        self.slots[slot.index()].take()
    }

    /// Attach an attachment instance into one of the `8` [`AttachmentType`] slots, returning any displaced attachment.
    pub fn attach(
        &mut self,
        kind: AttachmentType,
        attachment: ItemInstance,
    ) -> Option<ItemInstance> {
        self.attachments[kind.index()].replace(attachment)
    }

    /// Detach and return the attachment in `kind`.
    pub fn detach(&mut self, kind: AttachmentType) -> Option<ItemInstance> {
        self.attachments[kind.index()].take()
    }

    /// Inspect an attachment slot.
    #[must_use]
    pub fn get_attachment(&self, kind: AttachmentType) -> Option<&ItemInstance> {
        self.attachments[kind.index()].as_ref()
    }

    /// Sum bonus carry weight granted by equipped gear (e.g. `Backpack` `+100.0`).
    #[must_use]
    pub fn bonus_max_weight(&self, registry: &MstRegistry) -> f32 {
        let cache = item_meta_cache();
        self.slots
            .iter()
            .flatten()
            .filter_map(|inst| registry.item(inst.item))
            .filter_map(|def| cache.get(&def.row_name))
            .map(|m| m.bonus_max_weight)
            .sum()
    }

    /// Sum total armor rating across all equipped slots.
    #[must_use]
    pub fn total_armor(&self, registry: &MstRegistry) -> f32 {
        let cache = item_meta_cache();
        self.slots
            .iter()
            .flatten()
            .filter_map(|inst| registry.item(inst.item))
            .filter_map(|def| cache.get(&def.row_name))
            .map(|m| m.armor)
            .sum()
    }
}

/// Grant the verified MST starter kit (`Stick×10, Stone×10, Wooden_Log×5, Health_Potion×2,
/// Cooked_Meat×2, Fiber×5`) atomically into `container`.
pub fn grant_mst_startkit(
    container: &mut JigsawContainer,
    registry: &MstRegistry,
) -> Result<Vec<u64>, MstError> {
    const KIT: [(&str, u32); 6] = [
        ("Stick", 10),
        ("Stone", 10),
        ("Wooden_Log", 5),
        ("Health_Potion", 2),
        ("Cooked_Meat", 2),
        ("Fiber", 5),
    ];

    let mut resolved = Vec::with_capacity(KIT.len());
    for (row, qty) in KIT {
        let id = registry.item_id(row).ok_or_else(|| MstError::UnknownId {
            kind: "item",
            key: row.to_string(),
        })?;
        resolved.push((id, qty));
    }

    let snapshot = container.clone();
    let mut uids = Vec::with_capacity(KIT.len());
    for (id, qty) in resolved {
        match container.add_item_auto(id, qty, QualityTier::Bronze, registry) {
            Ok(added) => uids.extend(added),
            Err(e) => {
                *container = snapshot;
                return Err(e);
            }
        }
    }
    Ok(uids)
}

/// Tick output returned by [`ItemAllocator::tick`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllocatorTickEvents {
    pub reallocate_due: bool,
    pub reset_due: bool,
}

/// Deterministic MST loot allocator (`AC_Item_Allocator`: `480 s` reallocate, `600 s` reset, `200` max items).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Resource)]
pub struct ItemAllocator {
    pub reallocate_time_s: f32,
    pub reset_time_s: f32,
    pub max_items: u32,
    pub elapsed_reallocate_s: f32,
    pub elapsed_reset_s: f32,
    pub total_allocated_items: u32,
    pub rng: DeterministicRng,
}

impl Default for ItemAllocator {
    fn default() -> Self {
        Self::new(0x4D53_545F_4C4F_4F54)
    }
}

impl ItemAllocator {
    /// Create a seeded [`ItemAllocator`] with MST CDO defaults (`480 s`, `600 s`, `200`).
    #[must_use]
    pub const fn new(seed: u64) -> Self {
        Self {
            reallocate_time_s: DEFAULT_ALLOCATOR_REALLOCATE_TIME_S,
            reset_time_s: DEFAULT_ALLOCATOR_RESET_TIME_S,
            max_items: DEFAULT_ALLOCATOR_MAX_ITEMS,
            elapsed_reallocate_s: 0.0,
            elapsed_reset_s: 0.0,
            total_allocated_items: 0,
            rng: DeterministicRng::new(seed),
        }
    }

    /// Advance reallocation (`480 s`) and reset (`600 s`) timers.
    pub fn tick(&mut self, dt_s: f32) -> AllocatorTickEvents {
        if !dt_s.is_finite() || dt_s <= 0.0 {
            return AllocatorTickEvents::default();
        }
        self.elapsed_reallocate_s += dt_s;
        self.elapsed_reset_s += dt_s;

        let mut events = AllocatorTickEvents::default();
        if self.reallocate_time_s > 0.0 && self.elapsed_reallocate_s >= self.reallocate_time_s {
            self.elapsed_reallocate_s %= self.reallocate_time_s;
            events.reallocate_due = true;
        }
        if self.reset_time_s > 0.0 && self.elapsed_reset_s >= self.reset_time_s {
            self.elapsed_reset_s %= self.reset_time_s;
            self.total_allocated_items = 0;
            events.reset_due = true;
        }
        events
    }

    /// Reset allocator counters (and optionally clear a chest prior to full restock).
    pub fn reset(&mut self, chest: Option<&mut JigsawContainer>) {
        self.elapsed_reallocate_s = 0.0;
        self.elapsed_reset_s = 0.0;
        self.total_allocated_items = 0;
        if let Some(c) = chest {
            c.placements.clear();
            c.dirty = true;
        }
    }

    /// Deterministically restock `chest` from one of `MstRegistry::loot_lists` (`8` MST loot lists),
    /// respecting `max_stock`, `spawn_chance`, `max_items`, and 2D jigsaw capacity. Returns units added.
    pub fn restock_chest(
        &mut self,
        chest: &mut JigsawContainer,
        loot_list: LootListId,
        registry: &MstRegistry,
    ) -> Result<u32, MstError> {
        let list = registry
            .loot_lists
            .get(loot_list.as_usize())
            .ok_or_else(|| MstError::UnknownId {
                kind: "loot_list",
                key: loot_list.0.to_string(),
            })?;

        let mut added_total = 0_u32;

        if !list.entries.is_empty() {
            for entry in &list.entries {
                if self.total_allocated_items >= self.max_items {
                    break;
                }
                if !entry.item.is_valid() || registry.item(entry.item).is_none() {
                    continue;
                }
                if self.rng.next_f32() > entry.spawn_chance {
                    continue;
                }
                let current = chest.count_item(entry.item);
                let stock_headroom = entry.max_stock.saturating_sub(current);
                if stock_headroom == 0 {
                    continue;
                }
                let rolled = self
                    .rng
                    .range_u32_inclusive(entry.min_restock, entry.max_restock);
                let budget_left = self.max_items - self.total_allocated_items;
                let want = rolled.min(stock_headroom).min(budget_left);
                if want == 0 {
                    continue;
                }
                let added = Self::try_add_up_to(chest, entry.item, want, registry);
                self.total_allocated_items += added;
                added_total += added;
            }
        }

        // Category-only loot lists (e.g. `PotionLoot`) draw deterministically from matching non-excluded items.
        if added_total == 0
            && self.total_allocated_items < self.max_items
            && let Some(cats) = loot_category_cache().get(&list.row_name)
        {
            let candidates: Vec<ItemId> = registry
                .items
                .iter()
                .filter(|d| {
                    cats.iter()
                        .any(|c| d.categories.iter().any(|dc| dc.eq_ignore_ascii_case(c)))
                        && !list
                            .excluded_categories
                            .iter()
                            .any(|ex| d.categories.iter().any(|dc| dc.eq_ignore_ascii_case(ex)))
                })
                .map(|d| d.id)
                .collect();

            if !candidates.is_empty() {
                let draws = self
                    .rng
                    .range_u32_inclusive(1, 3)
                    .min(self.max_items - self.total_allocated_items);
                for _ in 0..draws {
                    if self.total_allocated_items >= self.max_items {
                        break;
                    }
                    let idx = self.rng.range_u32_inclusive(0, (candidates.len() - 1) as u32)
                        as usize;
                    let added = Self::try_add_up_to(chest, candidates[idx], 1, registry);
                    self.total_allocated_items += added;
                    added_total += added;
                }
            }
        }

        Ok(added_total)
    }

    fn try_add_up_to(
        chest: &mut JigsawContainer,
        item: ItemId,
        want: u32,
        registry: &MstRegistry,
    ) -> u32 {
        if chest.add_item_auto(item, want, QualityTier::Bronze, registry).is_ok() {
            return want;
        }
        let mut added = 0_u32;
        for _ in 0..want {
            if chest
                .add_item_auto(item, 1, QualityTier::Bronze, registry)
                .is_ok()
            {
                added += 1;
            } else {
                break;
            }
        }
        added
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reg() -> MstRegistry {
        MstRegistry::builtin().expect("builtin registry")
    }

    #[test]
    fn container_presets_match_mst_dimensions_and_rates() {
        let bp = JigsawContainer::player_backpack_6x6();
        assert_eq!((bp.width, bp.height, bp.slot_capacity()), (6, 6, 36));
        assert_eq!(bp.max_weight, 250.0);

        let small = JigsawContainer::chest_small();
        assert_eq!((small.width, small.height, small.slot_capacity()), (4, 3, 12));

        let med = JigsawContainer::chest_medium();
        assert_eq!((med.width, med.height, med.slot_capacity()), (6, 4, 24));

        let large = JigsawContainer::chest_large();
        assert_eq!((large.width, large.height, large.slot_capacity()), (6, 6, 36));

        let bin = JigsawContainer::preserving_bin();
        assert_eq!((bin.width, bin.height, bin.slot_capacity()), (6, 6, 36));
        assert_eq!(bin.decay_multiplier, 0.25);

        let item_bp = JigsawContainer::backpack_item();
        assert_eq!(
            (item_bp.width, item_bp.height, item_bp.slot_capacity()),
            (4, 4, 16)
        );
    }

    #[test]
    fn startkit_fits_cleanly_and_reports_weight() {
        let r = reg();
        let mut bag = JigsawContainer::player_backpack_6x6();
        let uids = grant_mst_startkit(&mut bag, &r).expect("startkit must fit in 6x6 backpack");
        assert_eq!(uids.len(), 6);
        assert!(bag.dirty);

        assert_eq!(bag.count_item(r.item_id("Stick").unwrap()), 10);
        assert_eq!(bag.count_item(r.item_id("Stone").unwrap()), 10);
        assert_eq!(bag.count_item(r.item_id("Wooden_Log").unwrap()), 5);
        assert_eq!(bag.count_item(r.item_id("Health_Potion").unwrap()), 2);
        assert_eq!(bag.count_item(r.item_id("Cooked_Meat").unwrap()), 2);
        assert_eq!(bag.count_item(r.item_id("Fiber").unwrap()), 5);

        // Weight: 10*0.5 + 10*1.0 + 5*4.0 + 2*0.5 + 2*0.25 + 5*0.25 = 37.75
        let w = bag.total_weight(&r);
        assert!((w - 37.75).abs() < 1e-4, "unexpected startkit weight: {w}");
        assert!(!bag.is_encumbered(&r));
    }

    #[test]
    fn jigsaw_rotation_collision_split_and_move_work() {
        let r = reg();
        let log = r.item_id("Wooden_Log").unwrap(); // 2x6 upright
        let stick = r.item_id("Stick").unwrap(); // 1x2 upright

        // Medium chest is 6x4: Wooden_Log (2x6) cannot fit upright, MUST rotate 90deg to 6x2!
        let mut chest = JigsawContainer::chest_medium();
        let uids = chest
            .add_item_auto(log, 1, QualityTier::Bronze, &r)
            .expect("rotated Wooden_Log must fit in 6x4 chest");
        assert_eq!(uids.len(), 1);
        assert!(chest.placements[0].rotated);

        // Adding Stick (1x2) succeeds below the rotated log at y=2..4
        let stick_uids = chest
            .add_item_auto(stick, 10, QualityTier::Bronze, &r)
            .expect("stick fits");
        let stick_uid = stick_uids[0];

        // Overlap rejection at (0, 0) where rotated log sits
        let dup_inst = ItemInstance::new(999, stick, 1, &r);
        assert!(chest.place_at(0, 0, false, dup_inst, &r).is_err());

        // Split stack <= 100
        let split_uid = chest.split_stack(stick_uid, 4, &r).expect("split 4");
        assert_eq!(chest.get_instance(stick_uid).unwrap().quantity, 6);
        assert_eq!(chest.get_instance(split_uid).unwrap().quantity, 4);
        assert!(chest.split_stack(stick_uid, 101, &r).is_err());

        // Move & rotate Stick into (2, 2) rotated (2x1)
        chest
            .move_or_rotate(split_uid, 2, 2, true, &r)
            .expect("move and rotate valid");
        let p = chest
            .placements
            .iter()
            .find(|x| x.instance.uid == split_uid)
            .unwrap();
        assert_eq!((p.x, p.y, p.rotated), (2, 2, true));

        // Stack merge on add_item_auto
        chest
            .add_item_auto(stick, 5, QualityTier::Bronze, &r)
            .expect("merge into existing stick stack");
        assert_eq!(chest.count_item(stick), 15);
    }

    #[test]
    fn encumbered_durability_repair_and_preserving_bin_decay() {
        let r = reg();
        let mut bag = JigsawContainer::player_backpack_6x6();
        let stone = r.item_id("Stone").unwrap();
        let pick = r.item_id("Iron_Pickaxe").unwrap();
        let meat = r.item_id("Cooked_Meat").unwrap();
        let spoiled = r.item_id("Spoiled_Meat").unwrap();

        // Exceed 250.0 weight: 260 stones (3 stacks: 100 + 100 + 60) -> 260.0 weight
        bag.add_item_auto(stone, 260, QualityTier::Bronze, &r)
            .expect("stones fit in 3 2x2 stacks");
        assert!(bag.is_encumbered(&r));

        let pick_uid = bag.add_item_auto(pick, 1, QualityTier::Bronze, &r).unwrap()[0];
        let broken = bag.consume_durability(pick_uid, 100.0, &r).unwrap();
        assert!(broken);
        let repaired = bag.repair_item(pick_uid, 45.0, &r).unwrap();
        assert!((repaired - 45.0).abs() < 1e-4);

        // Perishable decay: 600s normal vs 2400s in 0.25x Preserving Bin
        let mut bin = JigsawContainer::preserving_bin();
        let mut normal = JigsawContainer::chest_large();
        bin.add_item_auto(meat, 2, QualityTier::Bronze, &r).unwrap();
        normal
            .add_item_auto(meat, 2, QualityTier::Bronze, &r)
            .unwrap();

        let ev_normal = normal.tick_perishables(600.0, &r);
        assert_eq!(ev_normal.len(), 1);
        assert_eq!(ev_normal[0].spoiled_into, spoiled);
        assert_eq!(normal.count_item(spoiled), 2);

        let ev_bin_600 = bin.tick_perishables(600.0, &r);
        assert!(ev_bin_600.is_empty(), "preserving bin extends spoil 4x");
        assert!((bin.placements[0].instance.spoil_remaining_s.unwrap() - 450.0).abs() < 1e-3);

        let ev_bin_2400 = bin.tick_perishables(1800.0, &r);
        assert_eq!(ev_bin_2400.len(), 1);
        assert_eq!(bin.count_item(spoiled), 2);
    }

    #[test]
    fn hotbar_equipment_and_item_allocator_all_loot_lists() {
        let r = reg();
        let mut hb = Hotbar::default();
        let ak = r.item_id("AK_47").unwrap();
        hb.assign(0, 10, ak).unwrap();
        hb.select(0).unwrap();
        assert_eq!(hb.active(), Some(HotbarSlot { uid: 10, item: ak }));

        let mut eq = EquipmentLoadout::default();
        assert_eq!(eq.slots.len(), 11);
        assert_eq!(eq.attachments.len(), 8);
        let ak_inst = ItemInstance::new(10, ak, 1, &r);
        eq.equip(EquipmentSlot::PrimaryWeapon, ak_inst, &r).unwrap();
        let bp_id = r.item_id("Backpack").unwrap();
        eq.equip(EquipmentSlot::Back, ItemInstance::new(11, bp_id, 1, &r), &r)
            .unwrap();
        assert_eq!(eq.bonus_max_weight(&r), 100.0);

        let scope_inst = ItemInstance::new(12, r.item_id("Stick").unwrap(), 1, &r);
        assert!(eq.attach(AttachmentType::Scope, scope_inst).is_none());
        assert!(eq.get_attachment(AttachmentType::Scope).is_some());

        // Test ItemAllocator across all 8 MST loot lists deterministically
        let mut alloc_a = ItemAllocator::new(42);
        assert_eq!(alloc_a.reallocate_time_s, 480.0);
        assert_eq!(alloc_a.reset_time_s, 600.0);
        assert_eq!(alloc_a.max_items, 200);

        let ev1 = alloc_a.tick(480.0);
        assert!(ev1.reallocate_due && !ev1.reset_due);
        let ev2 = alloc_a.tick(120.0);
        assert!(ev2.reset_due);

        assert_eq!(r.loot_lists.len(), 8);
        for list in &r.loot_lists {
            let mut per_a = ItemAllocator::new(42);
            let mut per_b = ItemAllocator::new(42);
            let mut chest_a = JigsawContainer::chest_large();
            let mut chest_b = JigsawContainer::chest_large();
            let a_n = per_a.restock_chest(&mut chest_a, list.id, &r).unwrap();
            let b_n = per_b.restock_chest(&mut chest_b, list.id, &r).unwrap();
            assert_eq!(a_n, b_n);
            assert_eq!(chest_a, chest_b);
            assert!(a_n > 0, "loot list '{}' should yield deterministic items", list.row_name);
            assert!(per_a.total_allocated_items <= per_a.max_items);
        }

        // Verify 200-item global cap & 600 s reset restoration
        let mut capped = ItemAllocator::new(7);
        let hq = r.loot_by_row["HighQualityLoot"];
        let mut c1 = JigsawContainer::chest_large();
        let mut c2 = JigsawContainer::chest_large();
        let _ = capped.restock_chest(&mut c1, hq, &r).unwrap();
        let _ = capped.restock_chest(&mut c2, hq, &r).unwrap();
        assert!(capped.total_allocated_items <= 200);
        let ev_reset = capped.tick(600.0);
        assert!(ev_reset.reset_due);
        assert_eq!(capped.total_allocated_items, 0);

        // Serialization round-trip check
        let json = serde_json::to_string(&(&hb, &eq, &alloc_a)).unwrap();
        let (_hb2, _eq2, _al2): (Hotbar, EquipmentLoadout, ItemAllocator) =
            serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn atomic_remove_incompatibility_and_serialization_roundtrip() {
        let r = reg();
        let mut bag = JigsawContainer::player_backpack_6x6();
        let stick = r.item_id("Stick").unwrap();
        let meat = r.item_id("Cooked_Meat").unwrap();
        let ak = r.item_id("AK_47").unwrap();

        bag.add_item_auto(stick, 120, QualityTier::Silver, &r).unwrap();
        assert_eq!(bag.count_item(stick), 120);
        // Atomic overdraft rejection leaves container unchanged
        assert!(bag.remove_item_qty(stick, 121).is_err());
        assert_eq!(bag.count_item(stick), 120);
        assert_eq!(bag.remove_item_qty(stick, 110).unwrap(), 110);
        assert_eq!(bag.count_item(stick), 10);

        // Equipment compatibility checks
        let mut eq = EquipmentLoadout::default();
        assert!(
            eq.equip(
                EquipmentSlot::Chest,
                ItemInstance::new(1, meat, 1, &r),
                &r
            )
            .is_err()
        );
        assert!(
            eq.equip(EquipmentSlot::Head, ItemInstance::new(2, ak, 1, &r), &r)
                .is_err()
        );

        // Container GlobalSave round-trip
        let json = serde_json::to_string(&bag).unwrap();
        let restored: JigsawContainer = serde_json::from_str(&json).unwrap();
        assert_eq!(bag, restored);
    }
}
