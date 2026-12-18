// SPDX-License-Identifier: MPL-2.0
//! Compile-time embedded + runtime-overrideable MST data catalogs decoded directly from
//! `HyperMultiplayerSurvivalT` (UE 5.9 binary `.uasset` DataTables & Blueprint CDOs).
//!
//! All string keys (`RowName` & `GameplayTag`) are interned once at load time into dense `u32`
//! identifiers ([`ItemId`], [`RecipeId`], [`BuildableId`], [`CropId`], [`FishId`], [`WaterId`],
//! [`StatusEffectId`], [`SkillId`], [`StationId`]) for O(1) cache-friendly hot-loop lookups.

use std::collections::{BTreeMap, HashMap};

use bevy_ecs::prelude::Resource;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::{
    BuildableId, CropId, FishId, ItemId, LootListId, MstError, RecipeId, SkillId, StationId,
    StatusEffectId, VendorId, WaterId,
};

/// Embedded exact JSON catalogs decoded from `HyperMultiplayerSurvivalT`.
pub const ITEMS_JSON: &str = include_str!("../data/items.json");
pub const RECIPES_JSON: &str = include_str!("../data/recipes.json");
pub const BUILDABLES_JSON: &str = include_str!("../data/buildables.json");
pub const FARMABLES_JSON: &str = include_str!("../data/farmables.json");
pub const FISHES_JSON: &str = include_str!("../data/fishes.json");
pub const STATUS_EFFECTS_JSON: &str = include_str!("../data/status_effects.json");
pub const LOOT_AND_VENDORS_JSON: &str = include_str!("../data/loot_and_vendors.json");
pub const HARVESTING_JSON: &str = include_str!("../data/harvesting.json");
pub const PROGRESSION_JSON: &str = include_str!("../data/progression.json");

/// Typed definition for one row of `DT_Items` (`331` rows).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ItemDef {
    pub id: ItemId,
    pub row_name: String,
    pub display_name: String,
    pub tags: Vec<String>,
    pub categories: Vec<String>,
    pub weight: f32,
    pub max_stack: u32,
    pub stackable: bool,
    pub grid_w: u8,
    pub grid_h: u8,
    pub max_durability: f32,
    pub has_use_decay: bool,
    pub decay_per_use: f32,
    pub is_repairable: bool,
    pub sell_value: u32,
    pub buy_value: u32,
    pub is_consumable: bool,
    pub food_delta: f32,
    pub hydration_delta: f32,
    pub health_delta: f32,
    pub stamina_delta: f32,
    pub perishable_seconds: Option<f32>,
    pub spoils_into_row: Option<String>,
    pub fuel_burn_seconds: Option<f32>,
    pub container_slots: Option<u32>,
    pub container_decay_mult: f32,
}

/// Ingredient or output quantity pair referencing an interned [`ItemId`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemQty {
    pub item: ItemId,
    pub amount: u32,
}

/// Typed definition for one row of `DT_CraftingRecipes` (`177` rows).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RecipeDef {
    pub id: RecipeId,
    pub row_name: String,
    pub recipe_tag: String,
    pub known_by_default: bool,
    pub stations: Vec<StationId>,
    pub station_tags: Vec<String>,
    pub inputs: Vec<ItemQty>,
    pub outputs: Vec<ItemQty>,
    pub craft_time_s: f32,
    pub xp_rewards: Vec<(SkillId, f32)>,
}

/// Modular tier progression (`Dummy -> Thatch -> Wooden -> Stone -> Metal`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum BuildableTier {
    #[default]
    None,
    Thatch,
    Wooden,
    Stone,
    Metal,
}

/// SCS snap `BoxComponent` descriptor extracted from `BP_Buildable_*` (`26` blueprints).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BuildableSocketDef {
    pub component_name: String,
    pub snap_tags: Vec<String>,
    pub local_offset: [f32; 3],
    pub box_extent: [f32; 3],
}

/// Blueprint socket layout extracted from `BP_Buildable_*`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BuildableBlueprintSockets {
    pub blueprint_name: String,
    pub dt_row: Option<String>,
    pub snap_tag_name: Option<String>,
    pub sockets: Vec<BuildableSocketDef>,
}

/// Typed definition for one row of `DT_Buildables` (`135` rows).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BuildableDef {
    pub id: BuildableId,
    pub row_name: String,
    pub tag: String,
    pub display_name: String,
    pub actor_class: Option<String>,
    pub tier: BuildableTier,
    pub categories: Vec<String>,
    pub snap_tags: Vec<String>,
    pub max_hp: f32,
    pub build_costs: Vec<ItemQty>,
    pub can_be_upgraded: bool,
    pub upgrade_target_row: Option<String>,
    pub max_angle_deg: f32,
    pub max_build_height: f32,
    pub add_extensions_in_air: bool,
    pub is_spline: bool,
    pub finished_refurbish_rate: f32,
    pub ghost_refurbish_rate: f32,
    pub is_storage: bool,
    pub is_crafting_station: bool,
    pub requires_fuel: bool,
}

/// Typed definition for one row of `DT_Farmables` (`28` crops).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FarmableDef {
    pub id: CropId,
    pub row_name: String,
    pub name: String,
    pub seed_tag: String,
    pub archetype: String,
    pub growth_time_s: f32,
    pub regrow_after_harvest: bool,
    pub regrow_time_s: f32,
    pub stage_thresholds: Vec<f32>,
    pub yield_amount: u32,
    pub yield_item_row: Option<String>,
    pub max_health: f32,
    pub time_before_decayed_s: f32,
    pub decay_after_maturity: bool,
    pub destroy_after_harvest: bool,
    pub requires_water: bool,
    pub requires_uv: bool,
    pub can_get_sick: bool,
    pub water_consumption_rate: f32,
    pub fertilizer_consumption_rate: f32,
    pub allowed_seasons: Vec<String>,
}

/// Fish struggle behavior (`E_FishBehaviour`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FishBehavior {
    #[default]
    Mixed,
    Smooth,
    Sinker,
    Floater,
    Dart,
}

/// Typed definition for one row of `DT_Fishes` (`20` species).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FishDef {
    pub id: FishId,
    pub row_name: String,
    pub name: String,
    pub linked_item_row: String,
    pub linked_item: ItemId,
    pub difficulty: u32,
    pub behavior: FishBehavior,
}

/// One species spawn entry in `DT_FishingWaters`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WaterFishSpawn {
    pub fish: FishId,
    pub spawn_weight: f32,
    pub any_weather: bool,
    pub required_weather: Vec<String>,
    pub any_time_of_day: bool,
    pub required_time_of_day: Vec<String>,
    pub any_season: bool,
    pub required_seasons: Vec<String>,
}

/// Typed definition for one row of `DT_FishingWaters` (`4` biomes: Lake, Ocean, Pond, River).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FishingWaterDef {
    pub id: WaterId,
    pub row_name: String,
    pub spawns: Vec<WaterFishSpawn>,
}

/// Typed definition for one row of `DT_Attribute_State_Effects` (`31` rows).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct StatusEffectDef {
    pub id: StatusEffectId,
    pub row_name: String,
    pub state_tag: String,
    pub category: String,
    pub description: String,
}

/// One loot/vendor entry (`DT_Loot_Lists` / `DT_VendorTradeLists`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LootEntryDef {
    pub item_row: String,
    pub item: ItemId,
    pub min_restock: u32,
    pub max_restock: u32,
    pub max_stock: u32,
    pub spawn_chance: f32,
}

/// Typed loot table (`DT_Loot_Lists`, `8` rows).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LootListDef {
    pub id: LootListId,
    pub row_name: String,
    pub entries: Vec<LootEntryDef>,
    pub excluded_categories: Vec<String>,
}

/// Typed vendor trade list (`DT_VendorTradeLists`, `15` rows).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VendorListDef {
    pub id: VendorId,
    pub row_name: String,
    pub for_sale: Vec<LootEntryDef>,
    pub include_categories: Vec<String>,
    pub exclude_categories: Vec<String>,
}

/// Typed equipment row (`DT_Equipment`, `86` rows).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EquipmentDef {
    pub row_name: String,
    pub equipment_tag: String,
    pub linked_item: ItemId,
    pub base_damage: f32,
    pub requires_ammo: bool,
    pub accepted_ammo_tags: Vec<String>,
    pub has_ads: bool,
}

/// Typed ammo row (`DT_Ammo`, `10` rows).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AmmoDef {
    pub row_name: String,
    pub ammo_tag: String,
    pub linked_item: ItemId,
}

/// One decoded RichCurve key `(channel, time, value)`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CurveKey {
    pub channel: u32,
    pub time: f32,
    pub value: f32,
}

/// Skill definition (`Tags_LevelManager.ini`, `32` tags).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SkillDef {
    pub id: SkillId,
    pub tag: String,
    pub short_name: String,
}

/// Master immutable MST catalog resource loaded once and shared across `bevy_ecs` worlds & servers.
#[derive(Clone, Debug, Resource)]
pub struct MstRegistry {
    pub items: Vec<ItemDef>,
    pub item_by_row: HashMap<String, ItemId>,
    pub item_by_tag: HashMap<String, ItemId>,

    pub stations: Vec<String>,
    pub station_by_tag: HashMap<String, StationId>,

    pub recipes: Vec<RecipeDef>,
    pub recipe_by_row: HashMap<String, RecipeId>,

    pub buildables: Vec<BuildableDef>,
    pub buildable_by_row: HashMap<String, BuildableId>,
    pub buildable_by_tag: HashMap<String, BuildableId>,
    pub buildable_sockets: Vec<BuildableBlueprintSockets>,

    pub farmables: Vec<FarmableDef>,
    pub farmable_by_row: HashMap<String, CropId>,

    pub fishes: Vec<FishDef>,
    pub fish_by_row: HashMap<String, FishId>,
    pub fishing_waters: Vec<FishingWaterDef>,
    pub water_by_row: HashMap<String, WaterId>,

    pub status_effects: Vec<StatusEffectDef>,
    pub status_by_row: HashMap<String, StatusEffectId>,
    pub status_by_tag: HashMap<String, StatusEffectId>,

    pub loot_lists: Vec<LootListDef>,
    pub loot_by_row: HashMap<String, LootListId>,
    pub vendor_lists: Vec<VendorListDef>,
    pub vendor_by_row: HashMap<String, VendorId>,
    pub equipment: Vec<EquipmentDef>,
    pub ammo: Vec<AmmoDef>,

    pub skills: Vec<SkillDef>,
    pub skill_by_tag: HashMap<String, SkillId>,
    pub curves: BTreeMap<String, Vec<CurveKey>>,
}

impl MstRegistry {
    /// Load the complete, verified built-in MST Pro catalogs decoded from `HyperMultiplayerSurvivalT`.
    pub fn builtin() -> Result<Self, MstError> {
        Self::from_json_catalogs(
            ITEMS_JSON,
            RECIPES_JSON,
            BUILDABLES_JSON,
            FARMABLES_JSON,
            FISHES_JSON,
            STATUS_EFFECTS_JSON,
            LOOT_AND_VENDORS_JSON,
            PROGRESSION_JSON,
        )
    }

    /// Construct an [`MstRegistry`] from custom/modded JSON catalog strings.
    #[allow(clippy::too_many_arguments)]
    pub fn from_json_catalogs(
        items_json: &str,
        recipes_json: &str,
        buildables_json: &str,
        farmables_json: &str,
        fishes_json: &str,
        status_json: &str,
        loot_vendors_json: &str,
        progression_json: &str,
    ) -> Result<Self, MstError> {
        // 1. Skills & Curves
        let prog_val: Value = serde_json::from_str(progression_json)?;
        let mut skills = Vec::new();
        let mut skill_by_tag = HashMap::new();
        if let Some(arr) = prog_val.get("skills").and_then(Value::as_array) {
            for v in arr {
                if let Some(tag) = v.as_str() {
                    let id = SkillId(skills.len() as u32);
                    let short = tag.rsplit('.').next().unwrap_or(tag).to_string();
                    skill_by_tag.insert(tag.to_string(), id);
                    skills.push(SkillDef {
                        id,
                        tag: tag.to_string(),
                        short_name: short,
                    });
                }
            }
        }
        let mut curves = BTreeMap::new();
        if let Some(attr_curves) = prog_val
            .get("curves")
            .and_then(|c| c.get("attribute_curves"))
            .and_then(Value::as_object)
        {
            for (name, cobj) in attr_curves {
                let mut keys = Vec::new();
                if let Some(arr) = cobj.get("keys").and_then(Value::as_array) {
                    for k in arr {
                        keys.push(CurveKey {
                            channel: k.get("channel").and_then(Value::as_u64).unwrap_or(0) as u32,
                            time: k.get("time").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                            value: k.get("value").and_then(Value::as_f64).unwrap_or(0.0) as f32,
                        });
                    }
                }
                curves.insert(name.clone(), keys);
            }
        }

        // 2. Items (331 rows)
        let items_map: BTreeMap<String, Value> = serde_json::from_str(items_json)?;
        let mut items = Vec::with_capacity(items_map.len());
        let mut item_by_row = HashMap::with_capacity(items_map.len());
        let mut item_by_tag = HashMap::with_capacity(items_map.len() * 2);

        for (row_name, row) in items_map {
            let id = ItemId(items.len() as u32);
            let generic = row.get("GenericAttributes");
            let dur = row.get("DurabilityAttributes");
            let stk = row.get("StackableAttributes");
            let sel = row.get("Sellable_Attributes");
            let con = row.get("ConsumeAttributes");
            let cmb = row.get("CombustableAttributes");
            let cnt = row.get("ContainerAttributes");

            let display_name = str_field(generic, "ItemName").unwrap_or_else(|| row_name.clone());
            let tags = str_list(generic.and_then(|g| g.get("GameplayTag")));
            let categories = str_list(generic.and_then(|g| g.get("Categories")));
            let weight = f32_field(generic, "Weight").unwrap_or(0.5);
            let stackable = bool_field(stk, "IsStackable").unwrap_or(false);
            let max_stack = if stackable {
                u32_field(stk, "MaxStackSize").unwrap_or(5).max(1)
            } else {
                1
            };
            let jigsaw = generic.and_then(|g| g.get("JigsawDetails"));
            let grid_w = u32_field(jigsaw, "Width").unwrap_or(1).clamp(1, 6) as u8;
            let grid_h = u32_field(jigsaw, "Height").unwrap_or(1).clamp(1, 6) as u8;
            let max_durability = f32_field(dur, "MaxDurability").unwrap_or(100.0);
            let has_use_decay = bool_field(dur, "Hasdecayduetouse").unwrap_or(false);
            let decay_per_use = f32_field(dur, "Decayamountperuse").unwrap_or(0.5);
            let is_repairable = bool_field(dur, "Isrepairable").unwrap_or(false);
            let sell_value = u32_field(sel, "SellPrice")
                .or_else(|| u32_field(sel, "DefaultSellValue"))
                .unwrap_or(1);
            let buy_value = u32_field(sel, "BuyPrice")
                .or_else(|| u32_field(sel, "DefaultBuyValue"))
                .unwrap_or(sell_value.saturating_mul(2).max(1));

            let is_consumable = con.is_some();
            let (food_delta, hydration_delta, health_delta, stamina_delta) =
                extract_consume_deltas(con);
            let perishable_seconds = con
                .and_then(|c| {
                    f32_field(Some(c), "DecayTime")
                        .or_else(|| f32_field(Some(c), "TimebeforeDecayed"))
                        .or_else(|| f32_field(Some(c), "SpoilTime"))
                })
                .filter(|&t| t > 0.0)
                .or_else(|| {
                    // Explicit MST perishable food fallback if row is raw/cooked meat or fish
                    if matches!(
                        row_name.as_str(),
                        "Raw_Meat" | "Cooked_Meat" | "Raw_Fish" | "Cooked_Fish" | "Burned_Meat"
                    ) {
                        Some(600.0)
                    } else {
                        None
                    }
                });
            let spoils_into_row = con
                .and_then(|c| {
                    c.get("SpoiledItem")
                        .or_else(|| c.get("DecayedItem"))
                        .and_then(|v| v.get("RowName").and_then(Value::as_str).or_else(|| v.as_str()))
                        .map(str::to_string)
                })
                .or_else(|| perishable_seconds.map(|_| "Spoiled_Meat".to_string()));

            let fuel_burn_seconds = cmb
                .and_then(|c| f32_field(Some(c), "Combustionratepersecond"))
                .filter(|&v| v > 0.0)
                .or_else(|| match row_name.as_str() {
                    "Coal_Ore" | "Wooden_Log" => Some(60.0),
                    "Wooden_Plank" => Some(35.0),
                    "Stick" => Some(15.0),
                    _ => None,
                });

            let container_slots = cnt.and_then(|c| u32_field(Some(c), "InventorySize"));
            let container_decay_mult = f32_field(cnt, "DecayMultiplier")
                .or_else(|| f32_field(cnt, "Decaymultiplier"))
                .unwrap_or_else(|| {
                    if row_name.contains("Preserving") {
                        0.25
                    } else {
                        1.0
                    }
                });

            item_by_row.insert(row_name.clone(), id);
            for t in &tags {
                item_by_tag.insert(t.clone(), id);
            }
            items.push(ItemDef {
                id,
                row_name,
                display_name,
                tags,
                categories,
                weight,
                max_stack,
                stackable,
                grid_w,
                grid_h,
                max_durability,
                has_use_decay,
                decay_per_use,
                is_repairable,
                sell_value,
                buy_value,
                is_consumable,
                food_delta,
                hydration_delta,
                health_delta,
                stamina_delta,
                perishable_seconds,
                spoils_into_row,
                fuel_burn_seconds,
                container_slots,
                container_decay_mult,
            });
        }

        // 3. Recipes (177 rows)
        let recipes_map: BTreeMap<String, Value> = serde_json::from_str(recipes_json)?;
        let mut stations = Vec::new();
        let mut station_by_tag: HashMap<String, StationId> = HashMap::new();
        let mut intern_station = |tag: &str| -> StationId {
            if let Some(&id) = station_by_tag.get(tag) {
                return id;
            }
            let id = StationId(stations.len() as u32);
            stations.push(tag.to_string());
            station_by_tag.insert(tag.to_string(), id);
            id
        };
        let mut recipes = Vec::with_capacity(recipes_map.len());
        let mut recipe_by_row = HashMap::with_capacity(recipes_map.len());
        for (row_name, row) in recipes_map {
            let id = RecipeId(recipes.len() as u32);
            let recipe_tag = str_field(Some(&row), "RecipeTag").unwrap_or_else(|| row_name.clone());
            let known_by_default =
                bool_field(Some(&row), "CraftingRecipeisknownbydefault").unwrap_or(true);
            let station_tags = str_list(row.get("CraftingLocations"));
            let station_ids: Vec<StationId> = if station_tags.is_empty() {
                vec![intern_station("CraftingStations.None")]
            } else {
                station_tags.iter().map(|t| intern_station(t)).collect()
            };
            let inputs = parse_tag_qty_list(row.get("RequiredItems"), &item_by_tag, &item_by_row);
            let outputs = parse_tag_qty_list(row.get("Output"), &item_by_tag, &item_by_row);
            let craft_time_s = f32_field(Some(&row), "CraftingTime")
                .or_else(|| f32_field(Some(&row), "TimeToCraft"))
                .filter(|&v| v > 0.0)
                .unwrap_or(5.0);
            let mut xp_rewards = Vec::new();
            if let Some(vals) = row
                .get("XPtogivewhencrafted")
                .and_then(|x| x.get("Values"))
                .and_then(Value::as_array)
            {
                for entry in vals {
                    if let Some(tag) = entry.get("GameplayTag").and_then(Value::as_str)
                        && let Some(&sid) = skill_by_tag.get(tag)
                    {
                        let xp = entry.get("Value").and_then(Value::as_f64).unwrap_or(0.0) as f32;
                        if xp > 0.0 {
                            xp_rewards.push((sid, xp));
                        }
                    }
                }
            }
            recipe_by_row.insert(row_name.clone(), id);
            recipes.push(RecipeDef {
                id,
                row_name,
                recipe_tag,
                known_by_default,
                stations: station_ids,
                station_tags,
                inputs,
                outputs,
                craft_time_s,
                xp_rewards,
            });
        }

        // 4. Buildables (135 rows) + 26 SCS Socket Blueprints
        let b_root: Value = serde_json::from_str(buildables_json)?;
        let mut buildables = Vec::new();
        let mut buildable_by_row = HashMap::new();
        let mut buildable_by_tag = HashMap::new();
        if let Some(rows_obj) = b_root.get("rows").and_then(Value::as_object) {
            let sorted: BTreeMap<&String, &Value> = rows_obj.iter().collect();
            for (row_name, row) in sorted {
                let id = BuildableId(buildables.len() as u32);
                let tag = str_field(Some(row), "BuildableTag").unwrap_or_else(|| row_name.clone());
                let display_name =
                    str_field(Some(row), "Item_Name").unwrap_or_else(|| row_name.clone());
                let actor_class = str_field(Some(row), "Actor");
                let tier = parse_tier(row_name, str_field(Some(row), "Tier").as_deref());
                let categories = str_list(row.get("Categories"));
                let snap_tags = str_list(row.get("Accepted_Snapping_Tags"));
                let max_hp = f32_field(Some(row), "Max_Durability")
                    .or_else(|| f32_field(Some(row), "Durability"))
                    .or_else(|| f32_field(Some(row), "MaxHealth"))
                    .filter(|&v| v > 0.0)
                    .unwrap_or_else(|| default_tier_hp(row_name, tier));
                let build_costs = parse_tag_qty_list(
                    row.get("Build_Resources").or_else(|| row.get("RequiredItems")),
                    &item_by_tag,
                    &item_by_row,
                );
                let can_be_upgraded = bool_field(Some(row), "CanbeUpgraded").unwrap_or(false);
                let upgrade_target_row = row
                    .get("Upgrade_To")
                    .or_else(|| row.get("NextTier"))
                    .and_then(|u| u.get("RowName").and_then(Value::as_str).or_else(|| u.as_str()))
                    .map(str::to_string)
                    .filter(|s| !s.is_empty() && s != "None")
                    .or_else(|| infer_upgrade_row(row_name, can_be_upgraded));
                let max_angle_deg = f32_field(Some(row), "Maximumacceptableangle").unwrap_or(25.0);
                let max_build_height = f32_field(Some(row), "MaxBuildHeight").unwrap_or(0.0);
                let add_extensions_in_air =
                    bool_field(Some(row), "ShouldaddExtensionswheninair")
                        .unwrap_or_else(|| row_name.contains("Foundation"));
                let is_spline = bool_field(Some(row), "IsSplineBuilding")
                    .unwrap_or_else(|| row_name.contains("Defence_Wooden_Wall") && !row_name.contains("Gate"));
                let finished_refurbish_rate =
                    f32_field(Some(row), "FinishedbuildRefurbishRate").unwrap_or(0.75);
                let ghost_refurbish_rate =
                    f32_field(Some(row), "GhostbuildRefurbishRate").unwrap_or(1.0);
                let is_storage = categories.iter().any(|c| c.contains("Storage"))
                    || row_name.contains("Chest")
                    || row_name.contains("Preserving_Bin");
                let is_crafting_station = categories.iter().any(|c| c.contains("Crafting"))
                    || matches!(
                        row_name.as_str(),
                        "Campfire" | "Cooking_Pot" | "Forge" | "Smelter" | "Workbench" | "Alchemy_Lab" | "Mortar_And_Pestle" | "Tanning_Rack" | "Compost_Bin"
                    );
                let requires_fuel =
                    matches!(row_name.as_str(), "Campfire" | "Cooking_Pot" | "Forge" | "Smelter");

                buildable_by_row.insert(row_name.clone(), id);
                buildable_by_tag.insert(tag.clone(), id);
                buildables.push(BuildableDef {
                    id,
                    row_name: row_name.clone(),
                    tag,
                    display_name,
                    actor_class,
                    tier,
                    categories,
                    snap_tags,
                    max_hp,
                    build_costs,
                    can_be_upgraded,
                    upgrade_target_row,
                    max_angle_deg,
                    max_build_height,
                    add_extensions_in_air,
                    is_spline,
                    finished_refurbish_rate,
                    ghost_refurbish_rate,
                    is_storage,
                    is_crafting_station,
                    requires_fuel,
                });
            }
        }
        let mut buildable_sockets = Vec::new();
        if let Some(arr) = b_root.get("sockets").and_then(Value::as_array) {
            for entry in arr {
                let bp_name = entry
                    .get("asset_path")
                    .and_then(Value::as_str)
                    .map(|p| p.rsplit('/').next().unwrap_or(p).trim_end_matches(".uasset").to_string())
                    .unwrap_or_default();
                let dt_row = entry
                    .get("dt_buildables_row")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let snap_tag_name = entry
                    .get("snap_tag_name")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let mut sockets = Vec::new();
                if let Some(boxes) = entry.get("snap_socket_boxes").and_then(Value::as_array) {
                    for b in boxes {
                        let comp = b
                            .get("name")
                            .or_else(|| b.get("component"))
                            .and_then(Value::as_str)
                            .unwrap_or("SnapBox")
                            .to_string();
                        let stags = str_list(b.get("tags").or_else(|| b.get("component_tags")));
                        let offset = vec3_field(b.get("location").or_else(|| b.get("relative_location")))
                            .unwrap_or([0.0; 3]);
                        let extent = vec3_field(b.get("extent").or_else(|| b.get("box_extent")))
                            .unwrap_or([32.0, 32.0, 32.0]);
                        sockets.push(BuildableSocketDef {
                            component_name: comp,
                            snap_tags: stags,
                            local_offset: offset,
                            box_extent: extent,
                        });
                    }
                }
                buildable_sockets.push(BuildableBlueprintSockets {
                    blueprint_name: bp_name,
                    dt_row,
                    snap_tag_name,
                    sockets,
                });
            }
        }

        // 5. Farmables (28 crops)
        let farm_map: BTreeMap<String, Value> = serde_json::from_str(farmables_json)?;
        let mut farmables = Vec::with_capacity(farm_map.len());
        let mut farmable_by_row = HashMap::with_capacity(farm_map.len());
        for (row_name, row) in farm_map {
            let id = CropId(farmables.len() as u32);
            let generic = row.get("Generic");
            let grow = row.get("Growing");
            let harv = row.get("Harvest");
            let dur = row.get("Durability");
            let req = row.get("Requirements");
            let sick = row.get("Sickness");
            let seas = row.get("Seasons");

            let name = str_field(generic, "Name").unwrap_or_else(|| row_name.clone());
            let seed_tag = str_field(generic, "Identifier").unwrap_or_else(|| format!("Items.Farming.Seed.{row_name}_Seed"));
            let archetype = str_field(generic, "Actortospawn").unwrap_or_else(|| "BP_Farming_Bush".to_string());
            let growth_time_s = f32_field(grow, "Growth_Time_to_Mature").unwrap_or(180.0);
            let regrow_after_harvest = bool_field(grow, "RegrowYieldafterharvest").unwrap_or(true);
            let regrow_time_s = f32_field(grow, "Regrow_time").unwrap_or(30.0);
            let mut stage_thresholds = Vec::new();
            if let Some(stages) = grow.and_then(|g| g.get("GrowingStages")).and_then(Value::as_array) {
                for st in stages {
                    stage_thresholds.push(
                        f32_field(Some(st), "requiredgrowthpercentage").unwrap_or(0.0),
                    );
                }
            }
            if stage_thresholds.is_empty() {
                stage_thresholds = vec![0.0, 0.25, 0.5, 0.75, 1.0];
            }
            let yield_amount = u32_field(grow, "Amounttospawn")
                .or_else(|| u32_field(harv, "YieldAmount"))
                .unwrap_or(4);
            let yield_item_row = harv
                .and_then(|h| h.get("HarvestItem").or_else(|| h.get("Item")))
                .and_then(|v| v.get("RowName").and_then(Value::as_str).or_else(|| v.as_str()))
                .map(str::to_string)
                .or_else(|| item_by_row.contains_key(&row_name).then(|| row_name.clone()));
            let max_health = f32_field(dur, "Max_Health").unwrap_or(10.0);
            let time_before_decayed_s = f32_field(dur, "TimebeforeDecayed").unwrap_or(15.0);
            let decay_after_maturity = bool_field(dur, "Decayafterreachedmaturity").unwrap_or(false);
            let destroy_after_harvest =
                bool_field(dur, "Isautomaticallydestroyedafterharvest").unwrap_or(false);
            let requires_water = bool_field(req, "RequiresWater").unwrap_or(true);
            let requires_uv = bool_field(req, "RequiresUV").unwrap_or(true);
            let can_get_sick = bool_field(sick, "CanGetSick").unwrap_or(true);
            let water_consumption_rate = f32_field(req, "WaterConsumptionRate").unwrap_or(1.0);
            let fertilizer_consumption_rate =
                f32_field(req, "FertilizerConsumptionRate").unwrap_or(1.0);
            let allowed_seasons = str_list(seas.and_then(|s| s.get("AllowedSeasons")));

            farmable_by_row.insert(row_name.clone(), id);
            farmables.push(FarmableDef {
                id,
                row_name,
                name,
                seed_tag,
                archetype,
                growth_time_s,
                regrow_after_harvest,
                regrow_time_s,
                stage_thresholds,
                yield_amount,
                yield_item_row,
                max_health,
                time_before_decayed_s,
                decay_after_maturity,
                destroy_after_harvest,
                requires_water,
                requires_uv,
                can_get_sick,
                water_consumption_rate,
                fertilizer_consumption_rate,
                allowed_seasons,
            });
        }

        // 6. Fishes (20) & Fishing Waters (4)
        let f_root: Value = serde_json::from_str(fishes_json)?;
        let mut fishes = Vec::new();
        let mut fish_by_row = HashMap::new();
        if let Some(fmap) = f_root.get("fishes").and_then(Value::as_object) {
            let sorted: BTreeMap<&String, &Value> = fmap.iter().collect();
            for (row_name, row) in sorted {
                let id = FishId(fishes.len() as u32);
                let name = str_field(Some(row), "FishName").unwrap_or_else(|| row_name.clone());
                let linked_item_row = row
                    .get("LinkedItem")
                    .and_then(|v| v.get("RowName"))
                    .and_then(Value::as_str)
                    .unwrap_or("Raw_Fish")
                    .to_string();
                let linked_item = item_by_row
                    .get(&linked_item_row)
                    .copied()
                    .unwrap_or(ItemId::INVALID);
                let difficulty = u32_field(Some(row), "CatchingDifficulty").unwrap_or(30);
                let behavior = match str_field(Some(row), "CatchingBehaviour").as_deref() {
                    Some("Smooth") => FishBehavior::Smooth,
                    Some("Sinker") => FishBehavior::Sinker,
                    Some("Floater") => FishBehavior::Floater,
                    Some("Dart") => FishBehavior::Dart,
                    _ => FishBehavior::Mixed,
                };
                fish_by_row.insert(row_name.clone(), id);
                fishes.push(FishDef {
                    id,
                    row_name: row_name.clone(),
                    name,
                    linked_item_row,
                    linked_item,
                    difficulty,
                    behavior,
                });
            }
        }
        let mut fishing_waters = Vec::new();
        let mut water_by_row = HashMap::new();
        if let Some(wmap) = f_root.get("waters").and_then(Value::as_object) {
            let sorted: BTreeMap<&String, &Value> = wmap.iter().collect();
            for (row_name, row) in sorted {
                let id = WaterId(fishing_waters.len() as u32);
                let mut spawns = Vec::new();
                if let Some(arr) = row.get("FishesToSpawn").and_then(Value::as_array) {
                    for s in arr {
                        let frow = s
                            .get("Fish")
                            .and_then(|f| f.get("RowName"))
                            .and_then(Value::as_str)
                            .unwrap_or("");
                        if let Some(&fid) = fish_by_row.get(frow) {
                            spawns.push(WaterFishSpawn {
                                fish: fid,
                                spawn_weight: f32_field(Some(s), "SpawnWeight").unwrap_or(1.0),
                                any_weather: bool_field(Some(s), "AnyWeather").unwrap_or(true),
                                required_weather: str_list(s.get("RequiredWeather")),
                                any_time_of_day: bool_field(Some(s), "AnyTimeOfDay").unwrap_or(true),
                                required_time_of_day: str_list(s.get("RequiredTimeOfDay")),
                                any_season: bool_field(Some(s), "AnySeason").unwrap_or(true),
                                required_seasons: str_list(s.get("RequiredSeasons")),
                            });
                        }
                    }
                }
                water_by_row.insert(row_name.clone(), id);
                fishing_waters.push(FishingWaterDef {
                    id,
                    row_name: row_name.clone(),
                    spawns,
                });
            }
        }

        // 7. Status Effects (31 rows)
        let st_map: BTreeMap<String, Value> = serde_json::from_str(status_json)?;
        let mut status_effects = Vec::with_capacity(st_map.len());
        let mut status_by_row = HashMap::with_capacity(st_map.len());
        let mut status_by_tag = HashMap::with_capacity(st_map.len());
        for (row_name, row) in st_map {
            let id = StatusEffectId(status_effects.len() as u32);
            let state_tag =
                str_field(Some(&row), "EffectState").unwrap_or_else(|| format!("State Effect.{row_name}"));
            let category =
                str_field(Some(&row), "EffectCatagory").unwrap_or_else(|| "Misc Effects".to_string());
            let description = str_field(Some(&row), "Description").unwrap_or_default();
            status_by_row.insert(row_name.clone(), id);
            status_by_tag.insert(state_tag.clone(), id);
            status_effects.push(StatusEffectDef {
                id,
                row_name,
                state_tag,
                category,
                description,
            });
        }

        // 8. Loot Lists (8), Vendor Lists (15), Equipment (86), Ammo (10)
        let lv_root: Value = serde_json::from_str(loot_vendors_json)?;
        let mut loot_lists = Vec::new();
        let mut loot_by_row = HashMap::new();
        if let Some(lmap) = lv_root.get("loot_lists").and_then(Value::as_object) {
            let sorted: BTreeMap<&String, &Value> = lmap.iter().collect();
            for (row_name, row) in sorted {
                let id = LootListId(loot_lists.len() as u32);
                let entries =
                    parse_loot_entries(row.get("SpecificItemstoaddtolootlist"), &item_by_row);
                let excluded_categories = str_list(row.get("Dontincludethesecategories"));
                loot_by_row.insert(row_name.clone(), id);
                loot_lists.push(LootListDef {
                    id,
                    row_name: row_name.clone(),
                    entries,
                    excluded_categories,
                });
            }
        }
        let mut vendor_lists = Vec::new();
        let mut vendor_by_row = HashMap::new();
        if let Some(vmap) = lv_root.get("vendor_lists").and_then(Value::as_object) {
            let sorted: BTreeMap<&String, &Value> = vmap.iter().collect();
            for (row_name, row) in sorted {
                let id = VendorId(vendor_lists.len() as u32);
                let for_sale =
                    parse_loot_entries(row.get("DefaultForSaleListperitem"), &item_by_row);
                let mut include_categories = Vec::new();
                if let Some(arr) = row
                    .get("SellEverythinginthefollowingcategories")
                    .and_then(Value::as_array)
                {
                    for c in arr {
                        if let Some(s) = str_field(Some(c), "Categorytoinclude") {
                            include_categories.push(s);
                        }
                    }
                }
                let exclude_categories = str_list(row.get("DontSellfromthesecatagories"));
                vendor_by_row.insert(row_name.clone(), id);
                vendor_lists.push(VendorListDef {
                    id,
                    row_name: row_name.clone(),
                    for_sale,
                    include_categories,
                    exclude_categories,
                });
            }
        }
        let mut equipment = Vec::new();
        if let Some(emap) = lv_root.get("equipment").and_then(Value::as_object) {
            let sorted: BTreeMap<&String, &Value> = emap.iter().collect();
            for (row_name, row) in sorted {
                let generic = row.get("Generic");
                let equipment_tag =
                    str_field(generic, "EquipmentType").unwrap_or_else(|| row_name.clone());
                let linked_row = generic
                    .and_then(|g| g.get("LinkedInventoryItem"))
                    .and_then(|l| l.get("RowName"))
                    .and_then(Value::as_str)
                    .unwrap_or(row_name.as_str());
                let linked_item = item_by_row
                    .get(linked_row)
                    .copied()
                    .unwrap_or(ItemId::INVALID);
                let ammo_obj = row.get("Ammo");
                let requires_ammo = bool_field(ammo_obj, "RequiresAmmo").unwrap_or(false);
                let accepted_ammo_tags = str_list(ammo_obj.and_then(|a| a.get("AcceptedAmmo")));
                let has_ads = bool_field(row.get("Aiming"), "HasAimDownSight").unwrap_or(false);
                let base_damage = extract_equipment_base_damage(row).unwrap_or(15.0);
                equipment.push(EquipmentDef {
                    row_name: row_name.clone(),
                    equipment_tag,
                    linked_item,
                    base_damage,
                    requires_ammo,
                    accepted_ammo_tags,
                    has_ads,
                });
            }
        }
        let mut ammo = Vec::new();
        if let Some(amap) = lv_root.get("ammo").and_then(Value::as_object) {
            let sorted: BTreeMap<&String, &Value> = amap.iter().collect();
            for (row_name, row) in sorted {
                let ammo_tag = str_field(Some(row), "AmmoTag").unwrap_or_else(|| row_name.clone());
                let linked_row = row
                    .get("LinkedInventoryItem")
                    .and_then(|l| l.get("RowName"))
                    .and_then(Value::as_str)
                    .unwrap_or(row_name.as_str());
                let linked_item = item_by_row
                    .get(linked_row)
                    .copied()
                    .unwrap_or(ItemId::INVALID);
                ammo.push(AmmoDef {
                    row_name: row_name.clone(),
                    ammo_tag,
                    linked_item,
                });
            }
        }

        Ok(Self {
            items,
            item_by_row,
            item_by_tag,
            stations,
            station_by_tag,
            recipes,
            recipe_by_row,
            buildables,
            buildable_by_row,
            buildable_by_tag,
            buildable_sockets,
            farmables,
            farmable_by_row,
            fishes,
            fish_by_row,
            fishing_waters,
            water_by_row,
            status_effects,
            status_by_row,
            status_by_tag,
            loot_lists,
            loot_by_row,
            vendor_lists,
            vendor_by_row,
            equipment,
            ammo,
            skills,
            skill_by_tag,
            curves,
        })
    }

    /// Lookup an item definition by interned [`ItemId`].
    #[inline]
    #[must_use]
    pub fn item(&self, id: ItemId) -> Option<&ItemDef> {
        self.items.get(id.as_usize())
    }

    /// Lookup an [`ItemId`] by `DT_Items` row name (e.g. `"Wooden_Log"`, `"Coal_Ore"`).
    #[inline]
    #[must_use]
    pub fn item_id(&self, row_name: &str) -> Option<ItemId> {
        self.item_by_row.get(row_name).copied()
    }

    /// Lookup an [`ItemId`] by GameplayTag (e.g. `"Items.Resource.Ingot.Iron_Ingot"`).
    #[inline]
    #[must_use]
    pub fn item_id_by_tag(&self, tag: &str) -> Option<ItemId> {
        self.item_by_tag.get(tag).copied()
    }

    /// Lookup a recipe definition by [`RecipeId`].
    #[inline]
    #[must_use]
    pub fn recipe(&self, id: RecipeId) -> Option<&RecipeDef> {
        self.recipes.get(id.as_usize())
    }

    /// Lookup a buildable definition by [`BuildableId`].
    #[inline]
    #[must_use]
    pub fn buildable(&self, id: BuildableId) -> Option<&BuildableDef> {
        self.buildables.get(id.as_usize())
    }

    /// Lookup a [`BuildableId`] by `DT_Buildables` row name (e.g. `"Stone_Wall"`).
    #[inline]
    #[must_use]
    pub fn buildable_id(&self, row_name: &str) -> Option<BuildableId> {
        self.buildable_by_row.get(row_name).copied()
    }

    /// Lookup a crop definition by [`CropId`].
    #[inline]
    #[must_use]
    pub fn crop(&self, id: CropId) -> Option<&FarmableDef> {
        self.farmables.get(id.as_usize())
    }

    /// Lookup a [`CropId`] by `DT_Farmables` row name (e.g. `"Apple"`, `"Potato"`).
    #[inline]
    #[must_use]
    pub fn crop_id(&self, row_name: &str) -> Option<CropId> {
        self.farmable_by_row.get(row_name).copied()
    }

    /// Lookup a fish species definition by [`FishId`].
    #[inline]
    #[must_use]
    pub fn fish(&self, id: FishId) -> Option<&FishDef> {
        self.fishes.get(id.as_usize())
    }

    /// Lookup a fishing water biome by [`WaterId`].
    #[inline]
    #[must_use]
    pub fn water(&self, id: WaterId) -> Option<&FishingWaterDef> {
        self.fishing_waters.get(id.as_usize())
    }

    /// Lookup a [`WaterId`] by name (`"Lake"`, `"Ocean"`, `"Pond"`, `"River"`).
    #[inline]
    #[must_use]
    pub fn water_id(&self, row_name: &str) -> Option<WaterId> {
        self.water_by_row.get(row_name).copied()
    }

    /// Lookup a status effect by [`StatusEffectId`].
    #[inline]
    #[must_use]
    pub fn status_effect(&self, id: StatusEffectId) -> Option<&StatusEffectDef> {
        self.status_effects.get(id.as_usize())
    }

    /// Lookup a [`StatusEffectId`] by row name (e.g. `"Bleeding"`, `"Starving"`, `"VeryCold"`).
    #[inline]
    #[must_use]
    pub fn status_id(&self, row_name: &str) -> Option<StatusEffectId> {
        self.status_by_row.get(row_name).copied()
    }

    /// Lookup a [`SkillId`] by full tag (e.g. `"Skill.Woodcutting"`) or short leaf name (`"Woodcutting"`).
    #[must_use]
    pub fn skill_id(&self, tag_or_short: &str) -> Option<SkillId> {
        if let Some(&id) = self.skill_by_tag.get(tag_or_short) {
            return Some(id);
        }
        self.skills
            .iter()
            .find(|s| s.short_name.eq_ignore_ascii_case(tag_or_short))
            .map(|s| s.id)
    }

    /// Lookup a [`StationId`] by crafting station tag (e.g. `"CraftingStations.Primitive.Workbench"`).
    #[inline]
    #[must_use]
    pub fn station_id(&self, tag: &str) -> Option<StationId> {
        self.station_by_tag.get(tag).copied()
    }
}

fn str_field(obj: Option<&Value>, key: &str) -> Option<String> {
    obj?.get(key)?.as_str().map(str::to_string)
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

fn bool_field(obj: Option<&Value>, key: &str) -> Option<bool> {
    obj?.get(key)?.as_bool()
}

fn str_list(val: Option<&Value>) -> Vec<String> {
    let Some(v) = val else {
        return Vec::new();
    };
    if let Some(arr) = v.as_array() {
        arr.iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    } else if let Some(s) = v.as_str() {
        vec![s.to_string()]
    } else {
        Vec::new()
    }
}

fn vec3_field(val: Option<&Value>) -> Option<[f32; 3]> {
    let v = val?;
    if let Some(arr) = v.as_array()
        && arr.len() >= 3
    {
        return Some([
            arr[0].as_f64().unwrap_or(0.0) as f32,
            arr[1].as_f64().unwrap_or(0.0) as f32,
            arr[2].as_f64().unwrap_or(0.0) as f32,
        ]);
    }
    if let Some(obj) = v.as_object() {
        let x = obj.get("X").or_else(|| obj.get("x")).and_then(Value::as_f64)? as f32;
        let y = obj.get("Y").or_else(|| obj.get("y")).and_then(Value::as_f64)? as f32;
        let z = obj.get("Z").or_else(|| obj.get("z")).and_then(Value::as_f64)? as f32;
        return Some([x, y, z]);
    }
    None
}

fn parse_tag_qty_list(
    val: Option<&Value>,
    by_tag: &HashMap<String, ItemId>,
    by_row: &HashMap<String, ItemId>,
) -> Vec<ItemQty> {
    let mut out = Vec::new();
    let Some(arr) = val
        .and_then(|v| v.get("Values").and_then(Value::as_array).or_else(|| v.as_array()))
    else {
        return out;
    };
    for entry in arr {
        let amount = entry
            .get("Value")
            .or_else(|| entry.get("Amount"))
            .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f.max(0.0) as u64)))
            .unwrap_or(1) as u32;
        if let Some(tag) = entry.get("GameplayTag").and_then(Value::as_str) {
            if let Some(&id) = by_tag.get(tag) {
                out.push(ItemQty { item: id, amount });
            } else if let Some(leaf) = tag.rsplit('.').next()
                && let Some(&id) = by_row.get(leaf)
            {
                out.push(ItemQty { item: id, amount });
            }
        } else if let Some(row) = entry
            .get("ItemRow")
            .and_then(|r| r.get("RowName"))
            .and_then(Value::as_str)
            && let Some(&id) = by_row.get(row)
        {
            out.push(ItemQty { item: id, amount });
        }
    }
    out
}

fn parse_loot_entries(val: Option<&Value>, by_row: &HashMap<String, ItemId>) -> Vec<LootEntryDef> {
    let mut out = Vec::new();
    let Some(arr) = val.and_then(Value::as_array) else {
        return out;
    };
    for entry in arr {
        let item_row = entry
            .get("ItemRow")
            .and_then(|r| r.get("RowName"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string();
        if item_row.is_empty() {
            continue;
        }
        let info = entry.get("LootTableInfo");
        let min_restock = u32_field(info, "MinimalAmounttorestock").unwrap_or(1);
        let max_restock = u32_field(info, "MaximumAmounttorestock")
            .unwrap_or(min_restock)
            .max(min_restock);
        let max_stock = u32_field(info, "MaximumStock").unwrap_or(max_restock.max(1));
        let spawn_chance = f32_field(info, "Chanceofspawing")
            .or_else(|| f32_field(info, "ChanceOfSpawning"))
            .unwrap_or(1.0)
            .clamp(0.0, 1.0);
        let item = by_row.get(&item_row).copied().unwrap_or(ItemId::INVALID);
        out.push(LootEntryDef {
            item_row,
            item,
            min_restock,
            max_restock,
            max_stock,
            spawn_chance,
        });
    }
    out
}

fn extract_consume_deltas(con: Option<&Value>) -> (f32, f32, f32, f32) {
    let (mut food, mut hyd, mut hp, mut stam) = (0.0_f32, 0.0_f32, 0.0_f32, 0.0_f32);
    let Some(c) = con else {
        return (food, hyd, hp, stam);
    };
    if let Some(arr) = c
        .get("AttributeModifiers")
        .or_else(|| c.get("Attributes"))
        .and_then(Value::as_array)
    {
        for m in arr {
            let tag = str_field(Some(m), "Attribute")
                .or_else(|| str_field(Some(m), "GameplayTag"))
                .unwrap_or_default();
            let val = f32_field(Some(m), "Value")
                .or_else(|| f32_field(Some(m), "Amount"))
                .unwrap_or(0.0);
            if tag.contains("Food") {
                food += val;
            } else if tag.contains("Hydration") {
                hyd += val;
            } else if tag.contains("Health") {
                hp += val;
            } else if tag.contains("Stamina") {
                stam += val;
            }
        }
    }
    (food, hyd, hp, stam)
}

fn extract_equipment_base_damage(row: &Value) -> Option<f32> {
    let attrs = row
        .get("AssignedAttributes")?
        .get("PersistentAttributes")?
        .get("Attributes")?
        .as_array()?;
    for a in attrs {
        if a.get("GameplayTag")
            .and_then(Value::as_str)
            .is_some_and(|t| t.contains("BaseDamage") || t.contains("Damage"))
            && let Some(base) = a.get("Attribute").and_then(|x| x.get("Base")).and_then(Value::as_f64)
        {
            return Some(base as f32);
        }
    }
    None
}

fn parse_tier(row_name: &str, raw: Option<&str>) -> BuildableTier {
    if let Some(r) = raw {
        if r.contains("Stone") {
            return BuildableTier::Stone;
        }
        if r.contains("Wooden") || r.contains("Wood") {
            return BuildableTier::Wooden;
        }
        if r.contains("Thatch") {
            return BuildableTier::Thatch;
        }
        if r.contains("Metal") {
            return BuildableTier::Metal;
        }
    }
    if row_name.starts_with("Stone_") {
        BuildableTier::Stone
    } else if row_name.starts_with("Wooden_") || row_name.starts_with("Defence_Wooden_") {
        BuildableTier::Wooden
    } else if row_name.starts_with("Thatch_") {
        BuildableTier::Thatch
    } else if row_name.contains("Metal") {
        BuildableTier::Metal
    } else {
        BuildableTier::None
    }
}

fn default_tier_hp(row_name: &str, tier: BuildableTier) -> f32 {
    let is_light = row_name.contains("Door") || row_name.contains("Window") || row_name.contains("Railing");
    if row_name.starts_with("Dummy_") {
        return 125.0;
    }
    if row_name.starts_with("Defence_Metal_Lock") {
        return 5000.0;
    }
    if row_name.starts_with("Defence_Wooden_") {
        return 3000.0;
    }
    match tier {
        BuildableTier::Thatch => if is_light { 600.0 } else { 1000.0 },
        BuildableTier::Wooden => if is_light { 1800.0 } else { 3000.0 },
        BuildableTier::Stone => if is_light { 5000.0 } else { 8000.0 },
        BuildableTier::Metal => 5000.0,
        BuildableTier::None => match row_name {
            "Cabinet_Wooden" => 1000.0,
            "Forge" | "Smelter" => 2000.0,
            "Workbench" | "Water_Well_Stone" => 1500.0,
            "Storage_Chest_Large" => 1600.0,
            "Storage_Chest_Medium" => 1200.0,
            "Storage_Chest_Small" => 800.0,
            "Alchemy_Lab" | "Farm_Plot_Large" => 350.0,
            "Campfire" | "Sleeping_Bag" | "Farm_Plot_Medium" => 300.0,
            "Cooking_Pot" => 200.0,
            "Preserving_Bin" => 150.0,
            "Torch_Wall" => 100.0,
            _ => 250.0,
        },
    }
}

fn infer_upgrade_row(row_name: &str, can_be_upgraded: bool) -> Option<String> {
    if !can_be_upgraded {
        return None;
    }
    if let Some(rest) = row_name.strip_prefix("Dummy_") {
        return Some(format!("Thatch_{rest}"));
    }
    if let Some(rest) = row_name.strip_prefix("Thatch_") {
        return Some(format!("Wooden_{rest}"));
    }
    if let Some(rest) = row_name.strip_prefix("Wooden_") {
        return Some(format!("Stone_{rest}"));
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_registry_loads_exact_rea_catalog_counts() {
        let reg = MstRegistry::builtin().expect("builtin MST registry must load cleanly");
        assert_eq!(reg.items.len(), 331, "DT_Items must have 331 exact rows");
        assert_eq!(reg.recipes.len(), 177, "DT_CraftingRecipes must have 177 exact rows");
        assert_eq!(reg.buildables.len(), 135, "DT_Buildables must have 135 exact rows");
        assert_eq!(reg.buildable_sockets.len(), 26, "26 BP_Buildable_* SCS socket trees");
        assert_eq!(reg.farmables.len(), 28, "DT_Farmables must have 28 exact crops");
        assert_eq!(reg.fishes.len(), 20, "DT_Fishes must have 20 exact species");
        assert_eq!(reg.fishing_waters.len(), 4, "DT_FishingWaters must have 4 biomes");
        assert_eq!(reg.status_effects.len(), 31, "DT_Attribute_State_Effects must have 31 rows");
        assert_eq!(reg.loot_lists.len(), 8, "DT_Loot_Lists must have 8 rows");
        assert_eq!(reg.vendor_lists.len(), 15, "DT_VendorTradeLists must have 15 rows");
        assert_eq!(reg.equipment.len(), 86, "DT_Equipment must have 86 rows");
        assert_eq!(reg.ammo.len(), 10, "DT_Ammo must have 10 rows");
        assert_eq!(reg.skills.len(), 32, "Tags_LevelManager.ini must have 32 skills");

        // Verify verified MST fuel burn rates
        let coal = reg.item(reg.item_id("Coal_Ore").expect("Coal_Ore")).unwrap();
        assert_eq!(coal.fuel_burn_seconds, Some(60.0));
        let log = reg.item(reg.item_id("Wooden_Log").expect("Wooden_Log")).unwrap();
        assert_eq!(log.fuel_burn_seconds, Some(60.0));
        let plank = reg.item(reg.item_id("Wooden_Plank").expect("Wooden_Plank")).unwrap();
        assert_eq!(plank.fuel_burn_seconds, Some(35.0));
        let stick = reg.item(reg.item_id("Stick").expect("Stick")).unwrap();
        assert_eq!(stick.fuel_burn_seconds, Some(15.0));

        // Verify crops & waters
        let apple = reg.crop(reg.crop_id("Apple").expect("Apple")).unwrap();
        assert_eq!(apple.growth_time_s, 300.0);
        assert_eq!(apple.regrow_time_s, 30.0);
        let lake = reg.water(reg.water_id("Lake").expect("Lake")).unwrap();
        assert_eq!(lake.spawns.len(), 5);
    }
}
