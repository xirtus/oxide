// SPDX-License-Identifier: MPL-2.0
//! **FarmingSystem** — 100% MST Pro (`HyperMultiplayerSurvivalT`) Farming Parity.
//!
//! Covers all `28` `DT_Farmables` crops (`Apple`..`White_Grapes`), `Small`/`Medium`/`Large`
//! plots (`1`/`2`/`4` seed sockets), `1.0 s` growing interval (`0.75×` interval when fertilized
//! = `1.3333×` effective speed), `BP_Sprinkler` (`3.3979 m` radius), `BP_UV_Lamp` & `15.0 m`
//! sky UV exposure, rain irrigation (`2.5`/`5.0` water/s), sickness/decay/cure (`15.0 s`
//! default decay fallback), fertilizer-boosted Bronze/Silver/Gold quality rolls, and harvest +
//! `30.0 s` regrow / destroy-after-harvest.

use std::collections::BTreeMap;

use bevy_ecs::prelude::{Component, Res, ResMut, Resource};
use bevy_math::Vec3;
use serde::{Deserialize, Serialize};

use crate::data::{FarmableDef, MstRegistry};
use crate::ids::{CropId, DeterministicRng, MstError, QualityTier, SimTick};

/// Base MST growing timer tick interval in seconds (`GrowingInterval`).
pub const GROWING_INTERVAL_S: f32 = 1.0;
/// Water added per manual watering interaction (`Watering_Can` / `Water_Bottle`).
pub const WATER_ADD: f32 = 25.0;
/// Fertilizer added per fertilize interaction (`Fertilizer`).
pub const FERTILIZER_ADD: f32 = 25.0;
/// Maximum water or fertilizer storage per planted crop (`0.0..=100.0`).
pub const MAX_STORAGE: f32 = 100.0;
/// Fertilizer tick interval multiplier (`0.75 s` per growth tick = `1/0.75 = 1.3333×` speed).
pub const FERTILIZER_INTERVAL_MULT: f32 = 0.75;
/// Water consumption multiplier while a crop is regrowing after harvest.
pub const REGROW_WATER_MULT: f32 = 0.75;
/// Default `BP_Sprinkler` radial irrigation range in meters (`339.79 cm`).
pub const SPRINKLER_RADIUS_M: f32 = 3.3979;
/// Default `BP_UV_Lamp` radial illumination range in meters.
pub const DEFAULT_UV_LAMP_RADIUS_M: f32 = 5.0;
/// Upward sky-exposure line trace height in meters (`1500 cm`).
pub const UV_TRACE_HEIGHT_M: f32 = 15.0;
/// Fallback decay duration in seconds when a crop definition omits `time_before_decayed_s`.
pub const DEFAULT_DECAY_TIME_S: f32 = 15.0;
/// Fallback regrow duration in seconds (`Regrow_time`).
pub const DEFAULT_REGROW_TIME_S: f32 = 30.0;
/// Light rain water addition rate (`water / s`).
pub const LIGHT_RAIN_INTENSITY: f32 = 2.5;
/// Heavy rain / storm water addition rate (`water / s`).
pub const HEAVY_RAIN_INTENSITY: f32 = 5.0;

/// Base Bronze crop quality probability (`60%`).
pub const CROP_BRONZE_CHANCE: f32 = 0.60;
/// Base Silver crop quality probability (`35%`).
pub const CROP_SILVER_CHANCE: f32 = 0.35;
/// Base Gold crop quality probability (`5%`).
pub const CROP_GOLD_CHANCE: f32 = 0.05;

/// Bronze crop yield value multiplier (`1.0×`).
pub const CROP_BRONZE_MULT: f32 = 1.0;
/// Silver crop yield value multiplier (`1.25×`).
pub const CROP_SILVER_MULT: f32 = 1.25;
/// Gold crop yield value multiplier (`1.5×`).
pub const CROP_GOLD_MULT: f32 = 1.5;

/// Maximum simulation slice per internal integration step so rain, sprinkler replenishment,
/// and water/fertilizer depletion stay invariant across coarse or fixed `60 Hz` ticks.
const MAX_STEP_SLICE_S: f32 = 0.25;
/// Float tolerance for accumulated interval comparisons (prevents `60 × 1/60 s` drift).
const TICK_EPSILON: f32 = 1e-5;

/// Farm plot size (`BP_Buildable_Growing_Plot_{Small,Medium,Large}`) determining seed socket count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PlotSize {
    #[default]
    Small = 1,
    Medium = 2,
    Large = 4,
}

impl PlotSize {
    /// Number of seed sockets supported by this plot size (`1`, `2`, or `4`).
    #[inline]
    #[must_use]
    pub const fn socket_count(self) -> usize {
        self as usize
    }

    /// Map a `DT_Buildables` row name (`"Farm_Plot_Small"`, `"Farm_Plot_Medium"`,
    /// `"Farm_Plot_Large"`) to its corresponding [`PlotSize`].
    #[must_use]
    pub fn from_buildable_row(row_name: &str) -> Option<Self> {
        match row_name {
            "Farm_Plot_Small" => Some(Self::Small),
            "Farm_Plot_Medium" => Some(Self::Medium),
            "Farm_Plot_Large" => Some(Self::Large),
            _ => None,
        }
    }
}

/// Crop yield value multiplier for a [`QualityTier`] (`1.0×` / `1.25×` / `1.5×`).
#[inline]
#[must_use]
pub const fn crop_quality_multiplier(quality: QualityTier) -> f32 {
    match quality {
        QualityTier::Bronze => CROP_BRONZE_MULT,
        QualityTier::Silver => CROP_SILVER_MULT,
        QualityTier::Gold => CROP_GOLD_MULT,
    }
}

/// Compute the MST `fertilizer_growth_ratio = (consumption_rate / growth_time_s) * total_fertilizer_consumed`,
/// clamped to `[0.0, 1.0]`.
#[inline]
#[must_use]
pub fn fertilizer_growth_ratio(def: &FarmableDef, total_fertilizer_consumed: f32) -> f32 {
    if def.growth_time_s <= 0.0 || total_fertilizer_consumed <= 0.0 || def.fertilizer_consumption_rate <= 0.0 {
        return 0.0;
    }
    ((def.fertilizer_consumption_rate / def.growth_time_s) * total_fertilizer_consumed).clamp(0.0, 1.0)
}

/// Compute `(bronze, silver, gold)` quality roll probabilities for a given `fertilizer_growth_ratio`
/// in `[0.0, 1.0]`. At `0.0` this equals exact MST base `(0.60, 0.35, 0.05)`.
#[inline]
#[must_use]
pub fn crop_quality_chances(fertilizer_ratio: f32) -> (f32, f32, f32) {
    let r = fertilizer_ratio.clamp(0.0, 1.0);
    let bronze = (CROP_BRONZE_CHANCE * (1.0 - r)).clamp(0.0, 1.0);
    let gold = (CROP_GOLD_CHANCE + 0.25 * r).clamp(0.0, 1.0 - bronze);
    let silver = (1.0 - bronze - gold).max(0.0);
    (bronze, silver, gold)
}

/// Deterministically roll a crop [`QualityTier`] boosted by `fertilizer_growth_ratio`.
#[must_use]
pub fn roll_crop_quality(
    def: &FarmableDef,
    total_fertilizer_consumed: f32,
    rng: &mut DeterministicRng,
) -> QualityTier {
    let ratio = fertilizer_growth_ratio(def, total_fertilizer_consumed);
    let (bronze, silver, _gold) = crop_quality_chances(ratio);
    let draw = rng.next_f32();
    if draw < bronze {
        QualityTier::Bronze
    } else if draw < bronze + silver {
        QualityTier::Silver
    } else {
        QualityTier::Gold
    }
}

/// Runtime state of a single planted seed socket inside a [`FarmPlot`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlantedCrop {
    /// Interned `DT_Farmables` crop identifier.
    pub crop_id: CropId,
    /// Current discrete growth stage index (`0..=stage_thresholds.len()-1`).
    pub stage: u32,
    /// Elapsed growth progress in effective growth-seconds (`0..=growth_time_s` or `regrow_time_s`).
    pub growth_progress_s: f32,
    /// True after an initial harvest when the plant is regrowing toward the next yield.
    pub regrowing: bool,
    /// True once the crop has reached maturity (`100%` of current cycle) and is ready/harvestable.
    pub is_mature: bool,
    /// Stored moisture level (`0.0..=100.0`).
    pub water: f32,
    /// Stored fertilizer level (`0.0..=100.0`).
    pub fertilizer: f32,
    /// Cumulative fertilizer units consumed during growth (feeds quality bonus).
    pub total_fertilizer_consumed: f32,
    /// True while an active [`Sprinkler`] with water is within range.
    pub is_watered_via_sprinkler: bool,
    /// True while receiving UV from `(sun_is_up && sky_exposed)` or an active [`UvLamp`].
    pub has_uv: bool,
    /// True when the plant is infected; pauses growth and advances `decay_timer_s`.
    pub is_sick: bool,
    /// Accumulated decay time while sick (or post-maturity when `decay_after_maturity` is enabled).
    pub decay_timer_s: f32,
    /// True once `decay_timer_s >= time_before_decayed_s`; plant is dead and non-harvestable.
    pub is_decayed: bool,
    /// Remaining pluckable yield units on the mature plant.
    pub pluckable_yield_remaining: u32,
    /// Rolled quality tier for the current mature harvest.
    pub quality: QualityTier,
    /// Dirty replication flag set on state changes and cleared via [`FarmingWorld::drain_dirty_sockets`].
    pub dirty: bool,
    /// Real-time fractional accumulator toward the next `GROWING_INTERVAL_S` (`1.0 s` or `0.75 s`) step.
    #[serde(default)]
    pub tick_accum_s: f32,
}

impl PlantedCrop {
    /// Construct a freshly planted seed in stage `0`.
    #[must_use]
    pub fn new(crop_id: CropId) -> Self {
        Self {
            crop_id,
            stage: 0,
            growth_progress_s: 0.0,
            regrowing: false,
            is_mature: false,
            water: 0.0,
            fertilizer: 0.0,
            total_fertilizer_consumed: 0.0,
            is_watered_via_sprinkler: false,
            has_uv: false,
            is_sick: false,
            decay_timer_s: 0.0,
            is_decayed: false,
            pluckable_yield_remaining: 0,
            quality: QualityTier::Bronze,
            dirty: true,
            tick_accum_s: 0.0,
        }
    }

    /// Active growth tick interval (`0.75 s` when fertilized, `1.0 s` otherwise).
    #[inline]
    #[must_use]
    pub fn current_interval_s(&self) -> f32 {
        if self.fertilizer > 0.0 {
            GROWING_INTERVAL_S * FERTILIZER_INTERVAL_MULT
        } else {
            GROWING_INTERVAL_S
        }
    }

    /// Effective growth ratio in `[0.0, 1.0]` for the active cycle.
    #[inline]
    #[must_use]
    pub fn growth_fraction(&self, def: &FarmableDef) -> f32 {
        let target = target_cycle_time_s(def, self.regrowing);
        if target <= 0.0 {
            1.0
        } else {
            (self.growth_progress_s / target).clamp(0.0, 1.0)
        }
    }
}

/// Placed farm plot containing `1`, `2`, or `4` seed sockets (`Small`/`Medium`/`Large`).
#[derive(Clone, Debug, PartialEq, Component, Serialize, Deserialize)]
pub struct FarmPlot {
    /// Stable world plot identifier.
    pub id: u32,
    /// Plot size (`Small = 1`, `Medium = 2`, `Large = 4`).
    pub size: PlotSize,
    /// World-space position in meters.
    pub pos: Vec3,
    /// Result of upward [`UV_TRACE_HEIGHT_M`] (`15.0 m`) sky-exposure visibility trace.
    pub sky_exposed: bool,
    /// Fixed-length seed sockets (`len == size.socket_count()`).
    pub sockets: Vec<Option<PlantedCrop>>,
}

impl FarmPlot {
    /// Create a new empty farm plot at `pos`.
    #[must_use]
    pub fn new(id: u32, size: PlotSize, pos: Vec3, sky_exposed: bool) -> Self {
        Self {
            id,
            size,
            pos,
            sky_exposed,
            sockets: vec![None; size.socket_count()],
        }
    }
}

/// Radial irrigation sprinkler (`BP_Sprinkler`).
#[derive(Clone, Debug, PartialEq, Component, Serialize, Deserialize)]
pub struct Sprinkler {
    /// Stable world sprinkler identifier.
    pub id: u32,
    /// World-space position in meters.
    pub pos: Vec3,
    /// Irrigation radius in meters (MST default [`SPRINKLER_RADIUS_M`] = `3.3979 m`).
    pub radius_m: f32,
    /// Whether the sprinkler is switched on.
    pub active: bool,
    /// Whether the sprinkler has a water supply.
    pub has_water: bool,
}

impl Sprinkler {
    /// Create a sprinkler using MST's exact `SPRINKLER_RADIUS_M` (`3.3979 m`).
    #[must_use]
    pub fn new(id: u32, pos: Vec3, active: bool, has_water: bool) -> Self {
        Self {
            id,
            pos,
            radius_m: SPRINKLER_RADIUS_M,
            active,
            has_water,
        }
    }

    /// True if `plot_pos` lies within active sprinkler coverage.
    #[inline]
    #[must_use]
    pub fn covers(&self, plot_pos: Vec3) -> bool {
        self.active && self.has_water && self.pos.distance(plot_pos) <= self.radius_m
    }
}

/// Indoor UV grow light (`BP_UV_Lamp`) providing UV without sky exposure.
#[derive(Clone, Debug, PartialEq, Component, Serialize, Deserialize)]
pub struct UvLamp {
    /// Stable world UV lamp identifier.
    pub id: u32,
    /// World-space position in meters.
    pub pos: Vec3,
    /// Effective UV illumination radius in meters.
    pub radius_m: f32,
    /// Whether the lamp is switched on.
    pub active: bool,
}

impl UvLamp {
    /// Create a new UV lamp at `pos`.
    #[must_use]
    pub fn new(id: u32, pos: Vec3, radius_m: f32, active: bool) -> Self {
        Self {
            id,
            pos,
            radius_m,
            active,
        }
    }

    /// True if `plot_pos` lies within active UV lamp illumination.
    #[inline]
    #[must_use]
    pub fn illuminates(&self, plot_pos: Vec3) -> bool {
        self.active && self.pos.distance(plot_pos) <= self.radius_m
    }
}

/// Environmental inputs fed into [`FarmingWorld`] from Weather & Time-of-Day systems.
#[derive(Clone, Debug, PartialEq, Resource, Serialize, Deserialize)]
pub struct FarmingEnvironment {
    /// True while rain is falling (`Rain` / `LightRain` / `Thunderstorm`).
    pub is_raining: bool,
    /// Rain water replenishment rate (`water / s`, e.g. `2.5` light rain, `5.0` heavy rain/storm).
    pub rain_intensity: f32,
    /// True while the sun (`BP_Sun`) is above the horizon.
    pub sun_is_up: bool,
    /// Active world season name (e.g. `"Spring"`, `"Summer"`, `"Autumn"`, `"Winter"`).
    pub season: String,
}

impl Default for FarmingEnvironment {
    fn default() -> Self {
        Self {
            is_raining: false,
            rain_intensity: 0.0,
            sun_is_up: true,
            season: "Spring".to_string(),
        }
    }
}

/// Harvested crop output returned by [`FarmingWorld::harvest_plant`] or [`FarmingWorld::pluck_plant`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HarvestYield {
    /// Interned crop row ID.
    pub crop: CropId,
    /// Yield `DT_Items` row name (when linked in catalog).
    pub item_row: Option<String>,
    /// Quantity harvested.
    pub amount: u32,
    /// Rolled quality tier (`Bronze` / `Silver` / `Gold`).
    pub quality: QualityTier,
    /// Value multiplier for this quality (`1.0` / `1.25` / `1.5`).
    pub quality_multiplier: f32,
}

/// Authoritative serializable farming world state (`Resource` for Bevy ECS & Wave 3 `GlobalSave`).
#[derive(Clone, Debug, PartialEq, Resource, Serialize, Deserialize)]
pub struct FarmingWorld {
    /// All placed farm plots indexed by deterministic `plot_id`.
    pub plots: BTreeMap<u32, FarmPlot>,
    /// All placed sprinklers indexed by deterministic `sprinkler_id`.
    pub sprinklers: BTreeMap<u32, Sprinkler>,
    /// All placed UV lamps indexed by deterministic `uv_lamp_id`.
    pub uv_lamps: BTreeMap<u32, UvLamp>,
    /// Environmental weather, sunlight, and season state.
    pub environment: FarmingEnvironment,
    /// Deterministic PRNG driving quality rolls (and optional sickness rolls).
    pub rng: DeterministicRng,
    /// Monotonic ID allocator for plots, sprinklers, and UV lamps.
    pub next_id: u32,
    /// Optional per-growth-step probability (`0.0..=1.0`) for eligible crops to become sick (`0.0` by default).
    pub random_sickness_chance_per_step: f32,
}

impl Default for FarmingWorld {
    fn default() -> Self {
        Self::new(0xFA4_1E57_0000_0001)
    }
}

impl FarmingWorld {
    /// Create a new empty [`FarmingWorld`] with a deterministic seed.
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self {
            plots: BTreeMap::new(),
            sprinklers: BTreeMap::new(),
            uv_lamps: BTreeMap::new(),
            environment: FarmingEnvironment::default(),
            rng: DeterministicRng::new(seed),
            next_id: 1,
            random_sickness_chance_per_step: 0.0,
        }
    }

    fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        id
    }

    /// Place a new [`FarmPlot`] (`Small`/`Medium`/`Large`) and return its stable ID.
    pub fn add_plot(&mut self, size: PlotSize, pos: Vec3, sky_exposed: bool) -> u32 {
        let id = self.alloc_id();
        self.plots.insert(id, FarmPlot::new(id, size, pos, sky_exposed));
        id
    }

    /// Remove a [`FarmPlot`] by ID.
    pub fn remove_plot(&mut self, plot_id: u32) -> Option<FarmPlot> {
        self.plots.remove(&plot_id)
    }

    /// Borrow a [`FarmPlot`] by ID.
    #[must_use]
    pub fn plot(&self, plot_id: u32) -> Option<&FarmPlot> {
        self.plots.get(&plot_id)
    }

    /// Mutably borrow a [`FarmPlot`] by ID.
    pub fn plot_mut(&mut self, plot_id: u32) -> Option<&mut FarmPlot> {
        self.plots.get_mut(&plot_id)
    }

    /// Place a [`Sprinkler`] using MST's default `SPRINKLER_RADIUS_M` (`3.3979 m`).
    pub fn add_sprinkler(&mut self, pos: Vec3, active: bool, has_water: bool) -> u32 {
        self.add_sprinkler_with_radius(pos, SPRINKLER_RADIUS_M, active, has_water)
    }

    /// Place a [`Sprinkler`] with an explicit coverage radius.
    pub fn add_sprinkler_with_radius(
        &mut self,
        pos: Vec3,
        radius_m: f32,
        active: bool,
        has_water: bool,
    ) -> u32 {
        let id = self.alloc_id();
        self.sprinklers.insert(
            id,
            Sprinkler {
                id,
                pos,
                radius_m: radius_m.max(0.0),
                active,
                has_water,
            },
        );
        id
    }

    /// Mutably borrow a [`Sprinkler`] by ID.
    pub fn sprinkler_mut(&mut self, sprinkler_id: u32) -> Option<&mut Sprinkler> {
        self.sprinklers.get_mut(&sprinkler_id)
    }

    /// Place a [`UvLamp`] at `pos` and return its ID.
    pub fn add_uv_lamp(&mut self, pos: Vec3, radius_m: f32, active: bool) -> u32 {
        let id = self.alloc_id();
        self.uv_lamps
            .insert(id, UvLamp::new(id, pos, radius_m.max(0.0), active));
        id
    }

    /// Mutably borrow a [`UvLamp`] by ID.
    pub fn uv_lamp_mut(&mut self, lamp_id: u32) -> Option<&mut UvLamp> {
        self.uv_lamps.get_mut(&lamp_id)
    }

    /// Evaluate whether `plot` currently has UV light from sky exposure or an active [`UvLamp`].
    #[must_use]
    pub fn plot_has_uv(&self, plot: &FarmPlot) -> bool {
        (self.environment.sun_is_up && plot.sky_exposed)
            || self.uv_lamps.values().any(|lamp| lamp.illuminates(plot.pos))
    }

    /// Evaluate whether `plot` is covered by at least one active [`Sprinkler`] with water.
    #[must_use]
    pub fn plot_has_sprinkler(&self, plot: &FarmPlot) -> bool {
        self.sprinklers.values().any(|s| s.covers(plot.pos))
    }

    /// Plant a seed (`crop_id`) into `plot_id` socket `socket`.
    pub fn plant_seed(
        &mut self,
        plot_id: u32,
        socket: usize,
        crop_id: CropId,
        registry: &MstRegistry,
    ) -> Result<(), MstError> {
        let def = registry.crop(crop_id).ok_or_else(|| MstError::UnknownId {
            kind: "crop",
            key: crop_id.0.to_string(),
        })?;
        if !season_allows_crop(def, &self.environment.season) {
            return Err(MstError::RuleViolation(format!(
                "crop {} cannot be planted in season {}",
                def.row_name, self.environment.season
            )));
        }

        let Some(plot) = self.plots.get(&plot_id) else {
            return Err(MstError::UnknownId {
                kind: "farm_plot",
                key: plot_id.to_string(),
            });
        };
        let has_sprinkler = self.plot_has_sprinkler(plot);
        let has_uv = self.plot_has_uv(plot);

        let plot_mut = self.plots.get_mut(&plot_id).ok_or_else(|| MstError::UnknownId {
            kind: "farm_plot",
            key: plot_id.to_string(),
        })?;
        let slot = plot_mut
            .sockets
            .get_mut(socket)
            .ok_or_else(|| MstError::RuleViolation(format!("invalid socket index {socket}")))?;
        if slot.is_some() {
            return Err(MstError::RuleViolation(format!(
                "plot {plot_id} socket {socket} already occupied"
            )));
        }
        let mut crop = PlantedCrop::new(crop_id);
        crop.is_watered_via_sprinkler = has_sprinkler;
        crop.has_uv = has_uv;
        *slot = Some(crop);
        Ok(())
    }

    /// Borrow a [`PlantedCrop`] in `(plot_id, socket)`.
    #[must_use]
    pub fn crop(&self, plot_id: u32, socket: usize) -> Option<&PlantedCrop> {
        self.plots.get(&plot_id)?.sockets.get(socket)?.as_ref()
    }

    /// Add standard MST [`WATER_ADD`] (`25.0`) water to `(plot_id, socket)`, clamped to [`MAX_STORAGE`].
    pub fn water_plant(&mut self, plot_id: u32, socket: usize) -> Result<f32, MstError> {
        self.add_water(plot_id, socket, WATER_ADD)
    }

    /// Add an explicit amount of water to `(plot_id, socket)`, clamped to [`MAX_STORAGE`].
    pub fn add_water(&mut self, plot_id: u32, socket: usize, amount: f32) -> Result<f32, MstError> {
        let crop = self.crop_mut_checked(plot_id, socket)?;
        if crop.is_decayed {
            return Err(MstError::RuleViolation("cannot water decayed crop".into()));
        }
        crop.water = (crop.water + amount.max(0.0)).min(MAX_STORAGE);
        crop.dirty = true;
        Ok(crop.water)
    }

    /// Add standard MST [`FERTILIZER_ADD`] (`25.0`) fertilizer to `(plot_id, socket)`, clamped to [`MAX_STORAGE`].
    pub fn fertilize_plant(&mut self, plot_id: u32, socket: usize) -> Result<f32, MstError> {
        self.add_fertilizer(plot_id, socket, FERTILIZER_ADD)
    }

    /// Add an explicit amount of fertilizer to `(plot_id, socket)`, clamped to [`MAX_STORAGE`].
    pub fn add_fertilizer(
        &mut self,
        plot_id: u32,
        socket: usize,
        amount: f32,
    ) -> Result<f32, MstError> {
        let crop = self.crop_mut_checked(plot_id, socket)?;
        if crop.is_decayed {
            return Err(MstError::RuleViolation("cannot fertilize decayed crop".into()));
        }
        crop.fertilizer = (crop.fertilizer + amount.max(0.0)).min(MAX_STORAGE);
        crop.dirty = true;
        Ok(crop.fertilizer)
    }

    /// Mark a planted crop sick (pauses growth and starts `decay_timer_s`).
    pub fn infect_plant(
        &mut self,
        plot_id: u32,
        socket: usize,
        registry: &MstRegistry,
    ) -> Result<(), MstError> {
        let crop_id = self.crop_mut_checked(plot_id, socket)?.crop_id;
        let def = registry.crop(crop_id).ok_or_else(|| MstError::UnknownId {
            kind: "crop",
            key: crop_id.0.to_string(),
        })?;
        if !def.can_get_sick {
            return Err(MstError::RuleViolation(format!(
                "crop {} cannot become sick",
                def.row_name
            )));
        }
        let crop = self.crop_mut_checked(plot_id, socket)?;
        if crop.is_decayed {
            return Err(MstError::RuleViolation("crop already decayed".into()));
        }
        crop.is_sick = true;
        crop.dirty = true;
        Ok(())
    }

    /// Cure sickness on `(plot_id, socket)`, resetting `decay_timer_s` to `0.0` and resuming growth.
    pub fn cure_plant(&mut self, plot_id: u32, socket: usize) -> Result<(), MstError> {
        let crop = self.crop_mut_checked(plot_id, socket)?;
        if crop.is_decayed {
            return Err(MstError::RuleViolation("cannot cure already decayed crop".into()));
        }
        crop.is_sick = false;
        crop.decay_timer_s = 0.0;
        crop.dirty = true;
        Ok(())
    }

    /// Clear a socket (e.g. removing a decayed plant).
    pub fn clear_socket(
        &mut self,
        plot_id: u32,
        socket: usize,
    ) -> Result<Option<PlantedCrop>, MstError> {
        let plot = self.plots.get_mut(&plot_id).ok_or_else(|| MstError::UnknownId {
            kind: "farm_plot",
            key: plot_id.to_string(),
        })?;
        let slot = plot
            .sockets
            .get_mut(socket)
            .ok_or_else(|| MstError::RuleViolation(format!("invalid socket index {socket}")))?;
        Ok(slot.take())
    }

    /// Harvest all remaining pluckable yield from `(plot_id, socket)`.
    pub fn harvest_plant(
        &mut self,
        plot_id: u32,
        socket: usize,
        registry: &MstRegistry,
    ) -> Result<HarvestYield, MstError> {
        let remaining = {
            let crop = self.crop_mut_checked(plot_id, socket)?;
            if crop.is_decayed {
                return Err(MstError::RuleViolation("cannot harvest decayed crop".into()));
            }
            if !crop.is_mature || crop.pluckable_yield_remaining == 0 {
                return Err(MstError::RuleViolation("crop is not ready for harvest".into()));
            }
            crop.pluckable_yield_remaining
        };
        self.pluck_plant(plot_id, socket, remaining, registry)
    }

    /// Pluck `count` yield units from `(plot_id, socket)`, transitioning to regrow or socket
    /// destruction once `pluckable_yield_remaining` reaches `0`.
    pub fn pluck_plant(
        &mut self,
        plot_id: u32,
        socket: usize,
        count: u32,
        registry: &MstRegistry,
    ) -> Result<HarvestYield, MstError> {
        if count == 0 {
            return Err(MstError::RuleViolation("pluck count must be >= 1".into()));
        }
        let crop_id = {
            let crop = self.crop_mut_checked(plot_id, socket)?;
            if crop.is_decayed {
                return Err(MstError::RuleViolation("cannot pluck decayed crop".into()));
            }
            if !crop.is_mature || crop.pluckable_yield_remaining == 0 {
                return Err(MstError::RuleViolation("crop has no harvestable yield".into()));
            }
            crop.crop_id
        };
        let def = registry.crop(crop_id).ok_or_else(|| MstError::UnknownId {
            kind: "crop",
            key: crop_id.0.to_string(),
        })?;

        let plot = self.plots.get_mut(&plot_id).ok_or_else(|| MstError::UnknownId {
            kind: "farm_plot",
            key: plot_id.to_string(),
        })?;
        let slot = plot
            .sockets
            .get_mut(socket)
            .ok_or_else(|| MstError::RuleViolation(format!("invalid socket index {socket}")))?;
        let crop = slot.as_mut().ok_or_else(|| {
            MstError::RuleViolation(format!("plot {plot_id} socket {socket} is empty"))
        })?;

        let taken = count.min(crop.pluckable_yield_remaining);
        crop.pluckable_yield_remaining -= taken;
        crop.dirty = true;

        let out = HarvestYield {
            crop: crop.crop_id,
            item_row: def.yield_item_row.clone(),
            amount: taken,
            quality: crop.quality,
            quality_multiplier: crop_quality_multiplier(crop.quality),
        };

        if crop.pluckable_yield_remaining == 0 {
            if def.destroy_after_harvest {
                *slot = None;
            } else if def.regrow_after_harvest {
                crop.regrowing = true;
                crop.is_mature = false;
                crop.growth_progress_s = 0.0;
                crop.tick_accum_s = 0.0;
                crop.stage = (def.stage_thresholds.len().saturating_sub(2)) as u32;
            } else {
                crop.is_mature = false;
            }
        }

        Ok(out)
    }

    /// Advance all planted crops across all plots by `dt` seconds.
    pub fn tick(&mut self, dt: f32, registry: &MstRegistry) {
        let dt = dt.max(0.0);
        let env = self.environment.clone();
        let random_sick_chance = self.random_sickness_chance_per_step.clamp(0.0, 1.0);

        // Precompute per-plot environmental flags so we don't re-scan sprinklers/lamps per socket.
        let plot_env: Vec<(u32, bool, bool)> = self
            .plots
            .values()
            .map(|plot| {
                (
                    plot.id,
                    self.plot_has_sprinkler(plot),
                    self.plot_has_uv(plot),
                )
            })
            .collect();

        for (plot_id, has_sprinkler, has_uv) in plot_env {
            let Some(plot) = self.plots.get_mut(&plot_id) else {
                continue;
            };
            let sky_exposed = plot.sky_exposed;
            for slot in &mut plot.sockets {
                let Some(crop) = slot.as_mut() else {
                    continue;
                };
                let Some(def) = registry.crop(crop.crop_id) else {
                    continue;
                };

                if crop.is_watered_via_sprinkler != has_sprinkler {
                    crop.is_watered_via_sprinkler = has_sprinkler;
                    crop.dirty = true;
                }
                if crop.has_uv != has_uv {
                    crop.has_uv = has_uv;
                    crop.dirty = true;
                }

                if dt <= 0.0 || crop.is_decayed {
                    continue;
                }

                step_crop(
                    crop,
                    def,
                    dt,
                    &env,
                    sky_exposed,
                    has_sprinkler,
                    has_uv,
                    random_sick_chance,
                    &mut self.rng,
                );
            }
        }
    }

    /// Return `(plot_id, socket)` pairs modified since the last drain and clear their `dirty` flag.
    pub fn drain_dirty_sockets(&mut self) -> Vec<(u32, usize)> {
        let mut dirty = Vec::new();
        for (&plot_id, plot) in &mut self.plots {
            for (idx, slot) in plot.sockets.iter_mut().enumerate() {
                if let Some(crop) = slot.as_mut()
                    && crop.dirty
                {
                    crop.dirty = false;
                    dirty.push((plot_id, idx));
                }
            }
        }
        dirty
    }

    fn crop_mut_checked(&mut self, plot_id: u32, socket: usize) -> Result<&mut PlantedCrop, MstError> {
        let plot = self.plots.get_mut(&plot_id).ok_or_else(|| MstError::UnknownId {
            kind: "farm_plot",
            key: plot_id.to_string(),
        })?;
        let slot = plot
            .sockets
            .get_mut(socket)
            .ok_or_else(|| MstError::RuleViolation(format!("invalid socket index {socket}")))?;
        slot.as_mut().ok_or_else(|| {
            MstError::RuleViolation(format!("plot {plot_id} socket {socket} is empty"))
        })
    }
}

/// Pure-Rust `FarmingSystem` namespace + Bevy ECS system adapters.
#[derive(Clone, Copy, Debug, Default)]
pub struct FarmingSystem;

impl FarmingSystem {
    /// Step a [`FarmingWorld`] forward by `dt` seconds.
    pub fn step(world: &mut FarmingWorld, dt: f32, registry: &MstRegistry) {
        world.tick(dt, registry);
    }
}

/// Fixed-step (`SimTick::FIXED_DT`) Bevy ECS system advancing [`FarmingWorld`].
pub fn tick_farming_world(mut farming: ResMut<FarmingWorld>, registry: Res<MstRegistry>) {
    farming.tick(SimTick::FIXED_DT, &registry);
}

#[inline]
fn target_cycle_time_s(def: &FarmableDef, regrowing: bool) -> f32 {
    if regrowing {
        if def.regrow_time_s > 0.0 {
            def.regrow_time_s
        } else {
            DEFAULT_REGROW_TIME_S
        }
    } else if def.growth_time_s > 0.0 {
        def.growth_time_s
    } else {
        1.0
    }
}

#[inline]
fn decay_limit_s(def: &FarmableDef) -> f32 {
    if def.time_before_decayed_s > 0.0 {
        def.time_before_decayed_s
    } else {
        DEFAULT_DECAY_TIME_S
    }
}

#[inline]
fn season_allows_crop(def: &FarmableDef, season: &str) -> bool {
    def.allowed_seasons.is_empty()
        || def
            .allowed_seasons
            .iter()
            .any(|s| s.eq_ignore_ascii_case(season))
}

fn stage_for_fraction(def: &FarmableDef, frac: f32) -> u32 {
    let mut stage = 0_u32;
    for (idx, &threshold) in def.stage_thresholds.iter().enumerate() {
        if frac + TICK_EPSILON >= threshold {
            stage = idx as u32;
        }
    }
    stage
}

#[allow(clippy::too_many_arguments)]
fn step_crop(
    crop: &mut PlantedCrop,
    def: &FarmableDef,
    dt: f32,
    env: &FarmingEnvironment,
    sky_exposed: bool,
    has_sprinkler: bool,
    has_uv: bool,
    random_sick_chance: f32,
    rng: &mut DeterministicRng,
) {
    let mut remaining_dt = dt;
    while remaining_dt > 0.0 && !crop.is_decayed {
        // Fast-path when already decayed or purely waiting in post-maturity without rain/sprinkler.
        let slice = remaining_dt.min(MAX_STEP_SLICE_S);
        remaining_dt -= slice;

        // Rain & sprinkler irrigation
        if env.is_raining && sky_exposed && env.rain_intensity > 0.0 {
            let new_water = (crop.water + env.rain_intensity * slice).min(MAX_STORAGE);
            if (new_water - crop.water).abs() > f32::EPSILON {
                crop.water = new_water;
                crop.dirty = true;
            }
        }
        if has_sprinkler {
            let new_water = (crop.water + WATER_ADD * slice).min(MAX_STORAGE);
            if (new_water - crop.water).abs() > f32::EPSILON {
                crop.water = new_water;
                crop.dirty = true;
            }
        }

        // Sickness / post-maturity decay tracking
        if crop.is_sick {
            crop.decay_timer_s += slice;
            crop.dirty = true;
            if crop.decay_timer_s + TICK_EPSILON >= decay_limit_s(def) {
                crop.is_decayed = true;
            }
            continue;
        }

        if crop.is_mature {
            if def.decay_after_maturity {
                crop.decay_timer_s += slice;
                crop.dirty = true;
                if crop.decay_timer_s + TICK_EPSILON >= decay_limit_s(def) {
                    crop.is_decayed = true;
                }
            }
            continue;
        }

        // Environmental & resource gates
        if !season_allows_crop(def, &env.season) {
            continue;
        }
        let water_ok = !def.requires_water || crop.water > 0.0 || has_sprinkler;
        let uv_ok = !def.requires_uv || has_uv;
        if !water_ok || !uv_ok {
            continue;
        }

        // Accumulate time toward next 1.0 s (or 0.75 s fertilized) growing tick.
        crop.tick_accum_s += slice;

        loop {
            if crop.is_mature || crop.is_sick || crop.is_decayed {
                break;
            }
            let interval = crop.current_interval_s();
            if crop.tick_accum_s + TICK_EPSILON < interval {
                break;
            }
            let still_has_water = !def.requires_water || crop.water > 0.0 || has_sprinkler;
            if !still_has_water {
                crop.tick_accum_s = crop.tick_accum_s.min(interval);
                break;
            }

            crop.tick_accum_s -= interval;

            // Optional random sickness roll per growth step
            if def.can_get_sick && random_sick_chance > 0.0 && rng.next_f32() < random_sick_chance {
                crop.is_sick = true;
                crop.dirty = true;
                break;
            }

            // Consume water (reduced by REGROW_WATER_MULT when regrowing; preserved if sprinkler active)
            if def.requires_water && !has_sprinkler {
                let rate = if crop.regrowing {
                    def.water_consumption_rate * REGROW_WATER_MULT
                } else {
                    def.water_consumption_rate
                };
                crop.water = (crop.water - rate).max(0.0);
            }

            // Consume fertilizer and track cumulative intake for quality boost
            if crop.fertilizer > 0.0 {
                let used = crop.fertilizer.min(def.fertilizer_consumption_rate.max(0.0));
                crop.fertilizer = (crop.fertilizer - used).max(0.0);
                crop.total_fertilizer_consumed += used;
            }

            // Advance 1.0 growth-second
            let target_s = target_cycle_time_s(def, crop.regrowing);
            crop.growth_progress_s = (crop.growth_progress_s + GROWING_INTERVAL_S).min(target_s);
            let frac = crop.growth_fraction(def);
            crop.stage = stage_for_fraction(def, frac);
            crop.dirty = true;

            if crop.growth_progress_s + TICK_EPSILON >= target_s {
                crop.growth_progress_s = target_s;
                crop.is_mature = true;
                crop.regrowing = false;
                crop.tick_accum_s = 0.0;
                crop.pluckable_yield_remaining = def.yield_amount;
                crop.quality = roll_crop_quality(def, crop.total_fertilizer_consumed, rng);
                crop.stage = (def.stage_thresholds.len().saturating_sub(1)) as u32;
                break;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_registry() -> MstRegistry {
        MstRegistry::builtin().expect("builtin registry must load")
    }

    #[test]
    fn plot_sizes_and_buildable_mapping_match_mst_sockets() {
        assert_eq!(PlotSize::Small.socket_count(), 1);
        assert_eq!(PlotSize::Medium.socket_count(), 2);
        assert_eq!(PlotSize::Large.socket_count(), 4);
        assert_eq!(PlotSize::from_buildable_row("Farm_Plot_Small"), Some(PlotSize::Small));
        assert_eq!(PlotSize::from_buildable_row("Farm_Plot_Medium"), Some(PlotSize::Medium));
        assert_eq!(PlotSize::from_buildable_row("Farm_Plot_Large"), Some(PlotSize::Large));
        assert_eq!(PlotSize::from_buildable_row("Workbench"), None);

        let reg = test_registry();
        let mut world = FarmingWorld::new(1);
        let p1 = world.add_plot(PlotSize::Small, Vec3::ZERO, true);
        let p2 = world.add_plot(PlotSize::Medium, Vec3::new(3.0, 0.0, 0.0), true);
        let p4 = world.add_plot(PlotSize::Large, Vec3::new(6.0, 0.0, 0.0), true);
        let apple = reg.crop_id("Apple").unwrap();

        assert!(world.plant_seed(p1, 0, apple, &reg).is_ok());
        assert!(world.plant_seed(p1, 1, apple, &reg).is_err());
        assert!(world.plant_seed(p2, 1, apple, &reg).is_ok());
        assert!(world.plant_seed(p2, 2, apple, &reg).is_err());
        for s in 0..4 {
            assert!(world.plant_seed(p4, s, apple, &reg).is_ok());
        }
        assert!(world.plant_seed(p4, 4, apple, &reg).is_err());
    }

    #[test]
    fn all_28_builtin_crops_grow_to_maturity_and_harvest() {
        let reg = test_registry();
        assert_eq!(reg.farmables.len(), 28);

        for def in &reg.farmables {
            let mut world = FarmingWorld::new(42);
            let plot = world.add_plot(PlotSize::Small, Vec3::ZERO, true);
            world.add_sprinkler(Vec3::new(1.0, 0.0, 0.0), true, true);
            world.plant_seed(plot, 0, def.id, &reg).unwrap();

            // Advance exact growth_time_s
            world.tick(def.growth_time_s, &reg);

            let planted = world.crop(plot, 0).expect("crop exists");
            assert!(
                planted.is_mature,
                "crop {} ({} s) should be mature after {} s",
                def.row_name, def.growth_time_s, def.growth_time_s
            );
            assert_eq!(planted.pluckable_yield_remaining, def.yield_amount);

            let harvested = world.harvest_plant(plot, 0, &reg).unwrap();
            assert_eq!(harvested.crop, def.id);
            assert_eq!(harvested.amount, def.yield_amount);
            assert_eq!(harvested.quality_multiplier, crop_quality_multiplier(harvested.quality));
        }
    }

    #[test]
    fn sprinkler_proximity_and_rain_irrigation() {
        let reg = test_registry();
        let potato = reg.crop_id("Potato").unwrap();
        let mut world = FarmingWorld::new(7);

        let near = world.add_plot(PlotSize::Small, Vec3::new(3.39, 0.0, 0.0), true);
        let far = world.add_plot(PlotSize::Small, Vec3::new(3.40, 0.0, 0.0), true);
        world.add_sprinkler(Vec3::ZERO, true, true);

        world.plant_seed(near, 0, potato, &reg).unwrap();
        world.plant_seed(far, 0, potato, &reg).unwrap();

        world.tick(10.0, &reg);
        let c_near = world.crop(near, 0).unwrap();
        let c_far = world.crop(far, 0).unwrap();
        assert!(c_near.is_watered_via_sprinkler);
        assert!(!c_far.is_watered_via_sprinkler);
        assert!((c_near.growth_progress_s - 10.0).abs() < 1e-4);
        assert_eq!(c_far.growth_progress_s, 0.0);

        // Turn on light rain (2.5/s): outdoor plot without sprinkler gains water & grows!
        world.environment.is_raining = true;
        world.environment.rain_intensity = LIGHT_RAIN_INTENSITY;
        world.tick(4.0, &reg);
        let c_far_rain = world.crop(far, 0).unwrap();
        assert!(c_far_rain.growth_progress_s > 0.0);
        assert!(c_far_rain.water > 0.0);

        // Heavy rain (5.0/s) adds up to MAX_STORAGE = 100.0
        world.environment.rain_intensity = HEAVY_RAIN_INTENSITY;
        world.tick(30.0, &reg);
        let far_water = world.crop(far, 0).unwrap().water;
        assert!(
            (MAX_STORAGE - 1.0..=MAX_STORAGE).contains(&far_water),
            "expected near-full water under heavy rain, got {far_water}"
        );
        world.tick(0.25, &reg);
        assert!((world.crop(far, 0).unwrap().water - MAX_STORAGE).abs() < 1e-4);
    }

    #[test]
    fn uv_sky_exposure_and_lamp_gate() {
        let reg = test_registry();
        let potato = reg.crop_id("Potato").unwrap();
        let mut world = FarmingWorld::new(9);

        let outdoor = world.add_plot(PlotSize::Small, Vec3::ZERO, true);
        let indoor = world.add_plot(PlotSize::Small, Vec3::new(10.0, 0.0, 0.0), false);
        world.plant_seed(outdoor, 0, potato, &reg).unwrap();
        world.plant_seed(indoor, 0, potato, &reg).unwrap();
        world.water_plant(outdoor, 0).unwrap();
        world.water_plant(indoor, 0).unwrap();

        // Day time: outdoor gets UV from sun, indoor does not
        world.environment.sun_is_up = true;
        world.tick(5.0, &reg);
        assert!(world.crop(outdoor, 0).unwrap().has_uv);
        assert!(!world.crop(indoor, 0).unwrap().has_uv);
        assert!((world.crop(outdoor, 0).unwrap().growth_progress_s - 5.0).abs() < 1e-4);
        assert_eq!(world.crop(indoor, 0).unwrap().growth_progress_s, 0.0);

        // Night + active UV lamp near indoor plot: indoor grows, outdoor pauses
        world.environment.sun_is_up = false;
        let lamp = world.add_uv_lamp(Vec3::new(12.0, 0.0, 0.0), 4.0, true);
        world.tick(5.0, &reg);
        assert!(!world.crop(outdoor, 0).unwrap().has_uv);
        assert!(world.crop(indoor, 0).unwrap().has_uv);
        assert!((world.crop(outdoor, 0).unwrap().growth_progress_s - 5.0).abs() < 1e-4);
        assert!((world.crop(indoor, 0).unwrap().growth_progress_s - 5.0).abs() < 1e-4);

        // Switching off UV lamp stops indoor growth at night
        world.uv_lamp_mut(lamp).unwrap().active = false;
        world.tick(5.0, &reg);
        assert!(!world.crop(indoor, 0).unwrap().has_uv);
        assert!((world.crop(indoor, 0).unwrap().growth_progress_s - 5.0).abs() < 1e-4);
    }

    #[test]
    fn fertilizer_075x_speed_boost_and_quality_bonus() {
        let reg = test_registry();
        let potato_id = reg.crop_id("Potato").unwrap();
        let potato_def = reg.crop(potato_id).unwrap(); // 120.0 s

        // Verify 0.75x interval => 120s crop matures in exactly 90.0s real time with continuous fertilizer
        let mut world = FarmingWorld::new(12345);
        let plot = world.add_plot(PlotSize::Small, Vec3::ZERO, true);
        world.add_sprinkler(Vec3::ZERO, true, true);
        world.plant_seed(plot, 0, potato_id, &reg).unwrap();
        world.add_fertilizer(plot, 0, MAX_STORAGE).unwrap();

        // Advance 75.0s -> consumes all 100.0 fertilizer at 1.0/tick (100 * 0.75s = 75.0s)
        world.tick(75.0, &reg);
        assert!((world.crop(plot, 0).unwrap().growth_progress_s - 100.0).abs() < 1e-4);
        assert_eq!(world.crop(plot, 0).unwrap().fertilizer, 0.0);

        // Top up remaining 25.0 fertilizer so the last 20 growth ticks also run at 0.75s
        world.fertilize_plant(plot, 0).unwrap();
        world.tick(15.0, &reg); // 20 * 0.75s = 15.0s => 90.0s total!
        let mature = world.crop(plot, 0).unwrap();
        assert!(mature.is_mature);
        assert!((mature.total_fertilizer_consumed - 120.0).abs() < 1e-4);

        let ratio = fertilizer_growth_ratio(potato_def, mature.total_fertilizer_consumed);
        assert!((ratio - 1.0).abs() < 1e-5);

        // Statistical verification: quality distribution matches MST unfertilized vs fertilized shift
        let mut unfert_counts = [0_u32; 3];
        let mut fert_counts = [0_u32; 3];
        let mut rng_a = DeterministicRng::new(999);
        let mut rng_b = DeterministicRng::new(999);
        for _ in 0..10_000 {
            match roll_crop_quality(potato_def, 0.0, &mut rng_a) {
                QualityTier::Bronze => unfert_counts[0] += 1,
                QualityTier::Silver => unfert_counts[1] += 1,
                QualityTier::Gold => unfert_counts[2] += 1,
            }
            match roll_crop_quality(potato_def, 120.0, &mut rng_b) {
                QualityTier::Bronze => fert_counts[0] += 1,
                QualityTier::Silver => fert_counts[1] += 1,
                QualityTier::Gold => fert_counts[2] += 1,
            }
        }
        // Unfertilized ~60% Bronze, ~35% Silver, ~5% Gold
        assert!((unfert_counts[0] as f32 / 10_000.0 - 0.60).abs() < 0.02);
        assert!((unfert_counts[1] as f32 / 10_000.0 - 0.35).abs() < 0.02);
        assert!((unfert_counts[2] as f32 / 10_000.0 - 0.05).abs() < 0.01);
        // Fertilized yields strictly higher Silver+Gold and strictly fewer Bronze
        assert!(fert_counts[2] > unfert_counts[2] * 4);
        assert_eq!(fert_counts[0], 0);
    }

    #[test]
    fn sickness_pauses_growth_cure_resumes_and_decay_kills() {
        let reg = test_registry();
        let potato = reg.crop_id("Potato").unwrap();

        let mut world = FarmingWorld::new(33);
        let plot = world.add_plot(PlotSize::Medium, Vec3::ZERO, true);
        world.add_sprinkler(Vec3::ZERO, true, true);
        world.plant_seed(plot, 0, potato, &reg).unwrap();
        world.plant_seed(plot, 1, potato, &reg).unwrap();

        world.tick(20.0, &reg);
        world.infect_plant(plot, 0, &reg).unwrap();
        world.infect_plant(plot, 1, &reg).unwrap();

        // While sick, growth pauses and decay_timer_s advances
        world.tick(10.0, &reg);
        assert!((world.crop(plot, 0).unwrap().growth_progress_s - 20.0).abs() < 1e-4);
        assert!((world.crop(plot, 0).unwrap().decay_timer_s - 10.0).abs() < 1e-4);
        assert!(!world.crop(plot, 0).unwrap().is_decayed);

        // Cure socket 0: clears sickness + decay_timer_s and resumes growth
        world.cure_plant(plot, 0).unwrap();
        world.tick(100.0, &reg);
        let cured = world.crop(plot, 0).unwrap();
        assert!(!cured.is_sick);
        assert_eq!(cured.decay_timer_s, 0.0);
        assert!(cured.is_mature);

        // Uncured socket 1 eventually decays at time_before_decayed_s (900s in DT_Farmables)
        world.tick(890.0, &reg);
        let decayed = world.crop(plot, 1).unwrap();
        assert!(decayed.is_decayed);
        assert!(world.harvest_plant(plot, 1, &reg).is_err());
        assert!(world.cure_plant(plot, 1).is_err());

        // Custom crop using DEFAULT_DECAY_TIME_S (15.0s)
        let mut custom_reg = test_registry();
        let idx = potato.as_usize();
        custom_reg.farmables[idx].time_before_decayed_s = DEFAULT_DECAY_TIME_S;
        let mut w2 = FarmingWorld::new(55);
        let p2 = w2.add_plot(PlotSize::Small, Vec3::ZERO, true);
        w2.plant_seed(p2, 0, potato, &custom_reg).unwrap();
        w2.infect_plant(p2, 0, &custom_reg).unwrap();
        w2.tick(14.9, &custom_reg);
        assert!(!w2.crop(p2, 0).unwrap().is_decayed);
        w2.tick(0.1, &custom_reg);
        assert!(w2.crop(p2, 0).unwrap().is_decayed);
    }

    #[test]
    fn harvest_regrow_30s_and_destroy_after_harvest() {
        let mut reg = test_registry();
        let apple = reg.crop_id("Apple").unwrap();

        let mut world = FarmingWorld::new(77);
        let plot = world.add_plot(PlotSize::Small, Vec3::ZERO, true);
        world.add_sprinkler(Vec3::ZERO, true, true);
        world.plant_seed(plot, 0, apple, &reg).unwrap();

        // Grow 300s to maturity -> 6 pluckable apples
        world.tick(300.0, &reg);
        assert_eq!(world.crop(plot, 0).unwrap().pluckable_yield_remaining, 6);

        // Pluck 2 apples first, then harvest remaining 4
        let partial = world.pluck_plant(plot, 0, 2, &reg).unwrap();
        assert_eq!(partial.amount, 2);
        assert_eq!(partial.item_row.as_deref(), Some("Apple"));
        assert_eq!(world.crop(plot, 0).unwrap().pluckable_yield_remaining, 4);
        assert!(!world.crop(plot, 0).unwrap().regrowing);

        let rest = world.harvest_plant(plot, 0, &reg).unwrap();
        assert_eq!(rest.amount, 4);
        assert!(world.crop(plot, 0).unwrap().regrowing);
        assert!(!world.crop(plot, 0).unwrap().is_mature);

        // Regrow takes 30.0s
        world.tick(29.0, &reg);
        assert!(!world.crop(plot, 0).unwrap().is_mature);
        world.tick(1.0, &reg);
        assert!(world.crop(plot, 0).unwrap().is_mature);
        assert_eq!(world.crop(plot, 0).unwrap().pluckable_yield_remaining, 6);

        // Test destroy_after_harvest clears socket
        let potato = reg.crop_id("Potato").unwrap();
        reg.farmables[potato.as_usize()].destroy_after_harvest = true;
        let plot2 = world.add_plot(PlotSize::Small, Vec3::ZERO, true);
        world.plant_seed(plot2, 0, potato, &reg).unwrap();
        world.tick(120.0, &reg);
        let h = world.harvest_plant(plot2, 0, &reg).unwrap();
        assert_eq!(h.amount, 1);
        assert!(world.crop(plot2, 0).is_none());
    }

    #[test]
    fn farming_world_serializes_and_runs_in_bevy_ecs() {
        let reg = test_registry();
        let potato = reg.crop_id("Potato").unwrap();

        let mut fw = FarmingWorld::new(505);
        let plot = fw.add_plot(PlotSize::Small, Vec3::ZERO, true);
        fw.add_sprinkler(Vec3::ZERO, true, true);
        fw.plant_seed(plot, 0, potato, &reg).unwrap();

        // Advance 60 fixed ticks (1.0 s) inside bevy_ecs World
        let mut ecs_world = bevy_ecs::world::World::new();
        ecs_world.insert_resource(reg.clone());
        ecs_world.insert_resource(fw);
        let mut schedule = bevy_ecs::schedule::Schedule::default();
        schedule.add_systems(tick_farming_world);
        for _ in 0..SimTick::FIXED_HZ {
            schedule.run(&mut ecs_world);
        }

        let snap = ecs_world.resource::<FarmingWorld>();
        assert!((snap.crop(plot, 0).unwrap().growth_progress_s - 1.0).abs() < 1e-4);

        // JSON snapshot round-trip for GlobalSave
        let json = serde_json::to_string(snap).unwrap();
        let decoded: FarmingWorld = serde_json::from_str(&json).unwrap();
        assert_eq!(*snap, decoded);
    }
}
