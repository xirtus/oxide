// SPDX-License-Identifier: MPL-2.0
//! **FishingSystem** — 100% MST Pro (`HyperMultiplayerSurvivalT`) Fishing Parity.
//!
//! Covers all `20` `DT_Fishes` species (`Anchovy`..`Tuna`), all `4` `DT_FishingWaters` biomes
//! (`Lake`, `Ocean`, `Pond`, `River`) with weather/time-of-day/season filtering, cast power
//! bounce (`0.005 s` tick -> `2.0..=10.0 m`), dry-land bobber destruction (`2.0 s`), bite wait
//! (`2.5..=5.0 s`), UMG tension-bar minigame (`300 / 100 / 50`, `START_PROGRESS = 0.5`,
//! `CATCH_SPEED = 0.2`, `REEL_IN_SPEED = 0.8`, exact `Calculate Fish Acceleration` formula,
//! all `5` `FishBehavior` patterns), `FishingSpot` school LOD streaming (`15 m / 20 m`, `5..=10`
//! stock via `footprint / 180.0`, `1.0..=10.0 s` respawn at `0.33` chance), zero-bait/zero-stamina
//! spear fishing (`spear_catch`), and Bronze/Silver/Gold quality rolls (`0.60/0.30/0.10`,
//! `1.0×/1.5×/2.0×`).

use std::collections::BTreeMap;

use bevy_ecs::prelude::{Component, Res, ResMut, Resource};
use bevy_math::Vec3;
use serde::{Deserialize, Serialize};

use crate::data::{FishBehavior, MstRegistry, WaterFishSpawn};
use crate::ids::{DeterministicRng, FishId, ItemId, MstError, PlayerId, QualityTier, SimTick, WaterId};

/// Charge bar update tick interval in seconds (`0.005 s` = `200 Hz` timer).
pub const CHARGE_TICK_S: f32 = 0.005;
/// Normalized charge increment/decrement per `CHARGE_TICK_S` bounce tick (`0..=1` in `0.5 s`).
pub const CHARGE_STEP_PER_TICK: f32 = 0.01;
/// Minimum cast distance in meters (`200 cm`).
pub const MIN_CAST_DISTANCE_M: f32 = 2.0;
/// Maximum cast distance in meters (`1000 cm`).
pub const MAX_CAST_DISTANCE_M: f32 = 10.0;
/// Time in seconds before a bobber resting on dry ground is destroyed (`2.0 s`).
pub const BOBBER_DRY_DESTROY_S: f32 = 2.0;
/// Minimum bite wait floor in seconds (`2.5 s`).
pub const MIN_BITE_WAIT_S: f32 = 2.5;
/// Maximum bite wait time in seconds (`5.0 s`).
pub const MAX_BITE_WAIT_S: f32 = 5.0;

/// Fishing minigame widget track size in UI pixels (`300.0`).
pub const WIDGET_SIZE: f32 = 300.0;
/// Player catch bar size in UI pixels (`100.0`).
pub const CATCH_AREA_SIZE: f32 = 100.0;
/// Fish marker icon size in UI pixels (`50.0`).
pub const FISH_SIZE: f32 = 50.0;
/// Starting minigame catch progress (`0.5`).
pub const START_PROGRESS: f32 = 0.5;
/// Catch progress gain/loss speed per second when overlapping vs outside (`0.2 / s`).
pub const CATCH_SPEED: f32 = 0.2;
/// Normalized catch bar movement speed when reeling in or releasing (`0.8 / s`).
pub const REEL_IN_SPEED: f32 = 0.8;
/// Lockout wait in seconds after a failed catch (`3.0 s`).
pub const FAIL_WAIT_S: f32 = 3.0;
/// Post-catch celebration wait in seconds (`2.0 s`).
pub const POST_CATCH_WAIT_S: f32 = 2.0;

/// Minimum fish school capacity (`5`).
pub const SPOT_MIN_FISH: u32 = 5;
/// Maximum fish school capacity (`10`).
pub const SPOT_MAX_FISH: u32 = 10;
/// Footprint divisor scaling school capacity (`footprint / 180.0`).
pub const SPOT_AREA_DIVISOR: f32 = 180.0;
/// Minimum school stock respawn timer in seconds (`1.0 s`).
pub const SPOT_RESPAWN_MIN_S: f32 = 1.0;
/// Maximum school stock respawn timer in seconds (`10.0 s`).
pub const SPOT_RESPAWN_MAX_S: f32 = 10.0;
/// Probability (`0.33`) that a respawn tick adds a fish back to a depleted school.
pub const SPOT_RESPAWN_CHANCE: f32 = 0.33;
/// Distance in meters at or below which a fishing spot streams in (`15.0 m`).
pub const SPOT_LOAD_DIST_M: f32 = 15.0;
/// Distance in meters beyond which a fishing spot streams out (`20.0 m`).
pub const SPOT_UNLOAD_DIST_M: f32 = 20.0;

/// Base Bronze fish quality probability (`60%`).
pub const FISH_BRONZE_CHANCE: f32 = 0.60;
/// Base Silver fish quality probability (`30%`).
pub const FISH_SILVER_CHANCE: f32 = 0.30;
/// Base Gold fish quality probability (`10%`).
pub const FISH_GOLD_CHANCE: f32 = 0.10;

/// Bronze fish quality value multiplier (`1.0×`).
pub const FISH_BRONZE_MULT: f32 = 1.0;
/// Silver fish quality value multiplier (`1.5×`).
pub const FISH_SILVER_MULT: f32 = 1.5;
/// Gold fish quality value multiplier (`2.0×`).
pub const FISH_GOLD_MULT: f32 = 2.0;

const CHARGE_EPSILON: f32 = 1e-6;

/// Exact MST `BFL_Fishing::Calculate Fish Acceleration` formula:
/// `MapRangeClamped(difficulty, 0..100 -> 20..100) / 50.0 * 0.8`.
#[inline]
#[must_use]
pub fn calculate_fish_acceleration(difficulty: u32) -> f32 {
    (20.0 + (difficulty.min(100) as f32 / 100.0) * 80.0) / 50.0 * 0.8
}

/// Fish quality value multiplier (`1.0×` Bronze / `1.5×` Silver / `2.0×` Gold).
#[inline]
#[must_use]
pub const fn fish_quality_multiplier(quality: QualityTier) -> f32 {
    match quality {
        QualityTier::Bronze => FISH_BRONZE_MULT,
        QualityTier::Silver => FISH_SILVER_MULT,
        QualityTier::Gold => FISH_GOLD_MULT,
    }
}

/// Deterministically roll fish [`QualityTier`] (`Bronze 0.60`, `Silver 0.30`, `Gold 0.10`).
#[must_use]
pub fn roll_fish_quality(rng: &mut DeterministicRng) -> QualityTier {
    let draw = rng.next_f32();
    if draw < FISH_BRONZE_CHANCE {
        QualityTier::Bronze
    } else if draw < FISH_BRONZE_CHANCE + FISH_SILVER_CHANCE {
        QualityTier::Silver
    } else {
        QualityTier::Gold
    }
}

/// Compute target fish school stock from a spot's `footprint` using MST's `footprint / 180.0`
/// rule clamped to `[min_fish, max_fish]` (`5..=10`).
#[inline]
#[must_use]
pub fn spot_target_stock(footprint: f32, min_fish: u32, max_fish: u32) -> u32 {
    let lo = min_fish.min(max_fish);
    let hi = max_fish.max(min_fish);
    let scaled = (footprint.max(0.0) / SPOT_AREA_DIVISOR).round() as u32;
    scaled.clamp(lo, hi)
}

/// Map normalized cast charge `[0.0, 1.0]` to world cast distance in `[2.0 m, 10.0 m]`.
#[inline]
#[must_use]
pub fn cast_distance_from_charge(charge: f32) -> f32 {
    let c = charge.clamp(0.0, 1.0);
    MIN_CAST_DISTANCE_M + (MAX_CAST_DISTANCE_M - MIN_CAST_DISTANCE_M) * c
}

/// Check whether a [`WaterFishSpawn`] entry is eligible under `env` (`weather`, `time_of_day`, `season`).
#[must_use]
pub fn spawn_matches_environment(spawn: &WaterFishSpawn, env: &FishingEnvironment) -> bool {
    let weather_ok = if spawn.required_weather.is_empty() {
        spawn.any_weather
    } else {
        spawn
            .required_weather
            .iter()
            .any(|w| w.eq_ignore_ascii_case(&env.weather))
    };
    let time_ok = if spawn.required_time_of_day.is_empty() {
        spawn.any_time_of_day
    } else {
        spawn
            .required_time_of_day
            .iter()
            .any(|t| t.eq_ignore_ascii_case(&env.time_of_day))
    };
    let season_ok = if spawn.required_seasons.is_empty() {
        spawn.any_season
    } else {
        spawn
            .required_seasons
            .iter()
            .any(|s| s.eq_ignore_ascii_case(&env.season))
    };
    weather_ok && time_ok && season_ok
}

/// Collect all [`WaterFishSpawn`] candidates in `water` eligible for `env`.
#[must_use]
pub fn eligible_spawns_for_water<'a>(
    water: WaterId,
    env: &FishingEnvironment,
    registry: &'a MstRegistry,
) -> Vec<&'a WaterFishSpawn> {
    let Some(wdef) = registry.water(water) else {
        return Vec::new();
    };
    wdef.spawns
        .iter()
        .filter(|s| spawn_matches_environment(s, env))
        .collect()
}

/// Weighted random fish selection from `water` filtered by `env`.
#[must_use]
pub fn select_fish_for_water(
    water: WaterId,
    env: &FishingEnvironment,
    registry: &MstRegistry,
    rng: &mut DeterministicRng,
) -> Option<FishId> {
    let candidates = eligible_spawns_for_water(water, env, registry);
    if candidates.is_empty() {
        return None;
    }
    let total_weight: f32 = candidates.iter().map(|s| s.spawn_weight.max(0.0)).sum();
    if total_weight <= 0.0 {
        let idx = rng.range_u32_inclusive(0, (candidates.len() - 1) as u32) as usize;
        return Some(candidates[idx].fish);
    }
    let mut pick = rng.next_f32() * total_weight;
    for s in &candidates {
        let w = s.spawn_weight.max(0.0);
        if pick <= w {
            return Some(s.fish);
        }
        pick -= w;
    }
    candidates.last().map(|s| s.fish)
}

/// Completed fish catch reward returned on minigame victory or [`FishingWorld::spear_catch`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FishCatch {
    /// Caught species ID (`DT_Fishes`).
    pub fish: FishId,
    /// Linked inventory item ID (`Raw_Fish`).
    pub item: ItemId,
    /// Linked `DT_Items` row name.
    pub item_row: String,
    /// Rolled quality tier (`Bronze` / `Silver` / `Gold`).
    pub quality: QualityTier,
    /// Quality value multiplier (`1.0×` / `1.5×` / `2.0×`).
    pub quality_multiplier: f32,
}

/// Active reel-in tension-bar minigame state (`WBP_Fishing_Minigame` / `AC_CH_Fishing_Abstract`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HookedMinigameState {
    /// Hooked species ID.
    pub fish: FishId,
    /// Water biome where the bite occurred.
    pub water: WaterId,
    /// Optional fishing spot ID (decremented when caught).
    pub spot_id: Option<u32>,
    /// Species catching difficulty (`15..=80`).
    pub difficulty: u32,
    /// Species struggle pattern (`Mixed`/`Smooth`/`Sinker`/`Floater`/`Dart`).
    pub behavior: FishBehavior,
    /// Normalized fish icon position `[0.0, 1.0]` along `[0, WIDGET_SIZE - FISH_SIZE]`.
    pub fish_pos: f32,
    /// Normalized fish velocity (`units / s`).
    pub fish_vel: f32,
    /// Current target position `[0.0, 1.0]` chosen by the fish AI pattern.
    pub fish_target: f32,
    /// Time remaining until the fish AI picks a new target.
    pub behavior_timer_s: f32,
    /// Normalized catch area bar position `[0.0, 1.0]` along `[0, WIDGET_SIZE - CATCH_AREA_SIZE]`.
    pub catch_area_pos: f32,
    /// Catch progress `[0.0, 1.0]`, starting at [`START_PROGRESS`] (`0.5`).
    pub catch_progress: f32,
    /// True while the player is holding the reel-in input.
    pub reeling: bool,
}

impl HookedMinigameState {
    /// Initialize a new hooked minigame for `(fish, water, spot_id)`.
    #[must_use]
    pub fn new(
        fish: FishId,
        water: WaterId,
        spot_id: Option<u32>,
        difficulty: u32,
        behavior: FishBehavior,
        rng: &mut DeterministicRng,
    ) -> Self {
        let initial_target = pick_behavior_target(behavior, rng);
        Self {
            fish,
            water,
            spot_id,
            difficulty,
            behavior,
            fish_pos: 0.55,
            fish_vel: 0.0,
            fish_target: initial_target,
            behavior_timer_s: pick_behavior_duration(behavior, rng),
            catch_area_pos: 0.0,
            catch_progress: START_PROGRESS,
            reeling: false,
        }
    }

    /// Fish icon top/bottom-aligned pixel offset within `[0.0, WIDGET_SIZE - FISH_SIZE]`.
    #[inline]
    #[must_use]
    pub fn fish_pos_px(&self) -> f32 {
        self.fish_pos * (WIDGET_SIZE - FISH_SIZE)
    }

    /// Fish icon center pixel coordinate within `[FISH_SIZE * 0.5, WIDGET_SIZE - FISH_SIZE * 0.5]`.
    #[inline]
    #[must_use]
    pub fn fish_center_px(&self) -> f32 {
        self.fish_pos_px() + FISH_SIZE * 0.5
    }

    /// Catch bar pixel offset within `[0.0, WIDGET_SIZE - CATCH_AREA_SIZE]`.
    #[inline]
    #[must_use]
    pub fn catch_area_pos_px(&self) -> f32 {
        self.catch_area_pos * (WIDGET_SIZE - CATCH_AREA_SIZE)
    }

    /// Catch bar center pixel coordinate.
    #[inline]
    #[must_use]
    pub fn catch_area_center_px(&self) -> f32 {
        self.catch_area_pos_px() + CATCH_AREA_SIZE * 0.5
    }

    /// True if the `50 px` fish box currently overlaps the `100 px` catch area on the `300 px` track.
    #[inline]
    #[must_use]
    pub fn is_overlapping(&self) -> bool {
        let c_min = self.catch_area_pos_px();
        let c_max = c_min + CATCH_AREA_SIZE;
        let f_min = self.fish_pos_px();
        let f_max = f_min + FISH_SIZE;
        f_max >= c_min && f_min <= c_max
    }

    /// Advance minigame physics by `dt` seconds. Returns `Some(true)` on catch, `Some(false)` on
    /// escape, or `None` while still active.
    pub fn step(&mut self, dt: f32, rng: &mut DeterministicRng) -> Option<bool> {
        let dt = dt.max(0.0);
        if dt == 0.0 {
            return None;
        }

        // Sub-step large deltas so fish AI & overlap tracking behave smoothly at any tick rate.
        let mut remaining = dt;
        while remaining > 0.0 {
            let slice = remaining.min(SimTick::FIXED_DT);
            remaining -= slice;

            // 1. Update player catch area bar (+/- REEL_IN_SPEED)
            let delta = if self.reeling {
                REEL_IN_SPEED * slice
            } else {
                -REEL_IN_SPEED * slice
            };
            self.catch_area_pos = (self.catch_area_pos + delta).clamp(0.0, 1.0);

            // 2. Update fish AI target & velocity using exact MST fish acceleration
            self.behavior_timer_s -= slice;
            if self.behavior_timer_s <= 0.0 {
                self.fish_target = pick_behavior_target(self.behavior, rng);
                self.behavior_timer_s = pick_behavior_duration(self.behavior, rng);
            }

            let base_accel = calculate_fish_acceleration(self.difficulty);
            let (accel_scale, max_speed, bias_accel, damping) = match self.behavior {
                FishBehavior::Smooth => (0.65, 0.45 * base_accel, 0.0, 2.5),
                FishBehavior::Sinker => (0.95, 0.55 * base_accel, -0.25 * base_accel, 1.8),
                FishBehavior::Floater => (0.95, 0.55 * base_accel, 0.25 * base_accel, 1.8),
                FishBehavior::Dart => (1.60, 0.72 * base_accel.max(0.6), 0.0, 1.2),
                FishBehavior::Mixed => (1.00, 0.58 * base_accel, 0.0, 1.6),
            };

            let diff = self.fish_target - self.fish_pos;
            let dir = if diff.abs() < 0.015 {
                0.0
            } else {
                diff.signum()
            };
            self.fish_vel += (dir * base_accel * accel_scale + bias_accel) * slice;
            self.fish_vel *= (1.0 - damping * slice).max(0.0);
            self.fish_vel = self.fish_vel.clamp(-max_speed, max_speed);
            self.fish_pos += self.fish_vel * slice;

            if self.fish_pos <= 0.0 {
                self.fish_pos = 0.0;
                self.fish_vel = self.fish_vel.max(0.0);
            } else if self.fish_pos >= 1.0 {
                self.fish_pos = 1.0;
                self.fish_vel = self.fish_vel.min(0.0);
            }

            // 3. Update catch progress (+/- CATCH_SPEED)
            if self.is_overlapping() {
                self.catch_progress = (self.catch_progress + CATCH_SPEED * slice).min(1.0);
            } else {
                self.catch_progress = (self.catch_progress - CATCH_SPEED * slice).max(0.0);
            }

            if self.catch_progress >= 1.0 {
                return Some(true);
            }
            if self.catch_progress <= 0.0 {
                return Some(false);
            }
        }

        None
    }
}

fn pick_behavior_target(behavior: FishBehavior, rng: &mut DeterministicRng) -> f32 {
    match behavior {
        FishBehavior::Smooth => rng.range_f32(0.15, 0.85),
        FishBehavior::Sinker => {
            if rng.next_f32() < 0.25 {
                rng.range_f32(0.45, 0.80)
            } else {
                rng.range_f32(0.05, 0.45)
            }
        }
        FishBehavior::Floater => {
            if rng.next_f32() < 0.25 {
                rng.range_f32(0.20, 0.55)
            } else {
                rng.range_f32(0.55, 0.95)
            }
        }
        FishBehavior::Dart => rng.range_f32(0.05, 0.95),
        FishBehavior::Mixed => rng.range_f32(0.10, 0.90),
    }
}

fn pick_behavior_duration(behavior: FishBehavior, rng: &mut DeterministicRng) -> f32 {
    match behavior {
        FishBehavior::Smooth => rng.range_f32(1.2, 2.4),
        FishBehavior::Sinker | FishBehavior::Floater => rng.range_f32(0.8, 1.8),
        FishBehavior::Dart => rng.range_f32(0.35, 0.85),
        FishBehavior::Mixed => rng.range_f32(0.6, 1.5),
    }
}

/// Complete MST casting & fishing state machine per angler.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum CastState {
    #[default]
    Idle,
    Charging {
        charge: f32,
        rising: bool,
    },
    BobberFlight {
        pos: Vec3,
        distance_m: f32,
        dry_timer_s: f32,
    },
    WaitingForBite {
        water: WaterId,
        spot_id: Option<u32>,
        wait_remaining_s: f32,
    },
    HookedMinigame(HookedMinigameState),
    PostCatchWait {
        remaining_s: f32,
        caught: FishCatch,
    },
    FailWait {
        remaining_s: f32,
    },
}

/// Per-player fishing controller component / record.
#[derive(Clone, Debug, PartialEq, Component, Serialize, Deserialize)]
pub struct AnglerState {
    /// Owning player ID.
    pub player: PlayerId,
    /// Active fishing state machine state.
    pub state: CastState,
    /// Sub-millisecond accumulator for [`CHARGE_TICK_S`] (`0.005 s`) charge bounce.
    pub charge_accum_s: f32,
    /// Total fish caught by this angler.
    pub catches_total: u32,
}

impl Default for AnglerState {
    fn default() -> Self {
        Self::new(PlayerId(0))
    }
}

impl AnglerState {
    /// Construct a new idle [`AnglerState`] for `player`.
    #[must_use]
    pub fn new(player: PlayerId) -> Self {
        Self {
            player,
            state: CastState::Idle,
            charge_accum_s: 0.0,
            catches_total: 0,
        }
    }
}

/// Streamed fish school (`BP_FishingSpot`) with area-scaled capacity & `15 m / 20 m` LOD.
#[derive(Clone, Debug, PartialEq, Component, Serialize, Deserialize)]
pub struct FishingSpot {
    /// Stable fishing spot ID.
    pub id: u32,
    /// Biome row ID (`Lake`, `Ocean`, `Pond`, `River`).
    pub water: WaterId,
    /// World-space center of the fish school.
    pub pos: Vec3,
    /// Spatial interaction radius for landing a bobber inside this spot.
    pub radius_m: f32,
    /// Surface footprint used by `footprint / 180.0` capacity scaling.
    pub footprint: f32,
    /// Minimum fish stock (`5`).
    pub min_fish: u32,
    /// Maximum fish stock (`10`).
    pub max_fish: u32,
    /// Computed target fish capacity (`clamp(round(footprint / 180.0), min_fish, max_fish)`).
    pub target_fish: u32,
    /// Current fish remaining in the school.
    pub current_fish: u32,
    /// True while at least one player is within LOD range (`<= 15 m` load, `> 20 m` unload).
    pub loaded: bool,
    /// True once initial stock has been populated upon first stream-in.
    pub initialized: bool,
    /// Remaining seconds until the next `0.33` chance stock respawn roll (`1.0..=10.0 s`).
    pub respawn_timer_s: f32,
    /// Distance threshold in meters to stream in (`15.0 m`).
    pub load_dist_m: f32,
    /// Distance threshold in meters beyond which to stream out (`20.0 m`).
    pub unload_dist_m: f32,
}

impl FishingSpot {
    /// Create an unloaded [`FishingSpot`] with MST defaults (`5..=10` fish, `15 m / 20 m` LOD).
    #[must_use]
    pub fn new(
        id: u32,
        water: WaterId,
        pos: Vec3,
        radius_m: f32,
        footprint: f32,
        rng: &mut DeterministicRng,
    ) -> Self {
        let target_fish = spot_target_stock(footprint, SPOT_MIN_FISH, SPOT_MAX_FISH);
        Self {
            id,
            water,
            pos,
            radius_m: radius_m.max(0.1),
            footprint,
            min_fish: SPOT_MIN_FISH,
            max_fish: SPOT_MAX_FISH,
            target_fish,
            current_fish: 0,
            loaded: false,
            initialized: false,
            respawn_timer_s: rng.range_f32(SPOT_RESPAWN_MIN_S, SPOT_RESPAWN_MAX_S),
            load_dist_m: SPOT_LOAD_DIST_M,
            unload_dist_m: SPOT_UNLOAD_DIST_M,
        }
    }

    /// Update loaded state via `15.0 m` load / `20.0 m` unload hysteresis and populate on first load.
    pub fn update_lod(&mut self, player_positions: &[Vec3]) {
        if player_positions.is_empty() {
            return;
        }
        let min_dist = player_positions
            .iter()
            .map(|p| p.distance(self.pos))
            .fold(f32::INFINITY, f32::min);
        if !self.loaded && min_dist <= self.load_dist_m {
            self.loaded = true;
            if !self.initialized {
                self.current_fish = self.target_fish;
                self.initialized = true;
            }
        } else if self.loaded && min_dist > self.unload_dist_m {
            self.loaded = false;
        }
    }

    /// Advance school respawn timer while loaded and below `target_fish`.
    pub fn tick_respawn(&mut self, dt: f32, rng: &mut DeterministicRng) {
        if !self.loaded || self.current_fish >= self.target_fish || dt <= 0.0 {
            return;
        }
        self.respawn_timer_s -= dt;
        while self.respawn_timer_s <= 0.0 && self.current_fish < self.target_fish {
            if rng.next_f32() < SPOT_RESPAWN_CHANCE {
                self.current_fish += 1;
            }
            self.respawn_timer_s += rng.range_f32(SPOT_RESPAWN_MIN_S, SPOT_RESPAWN_MAX_S);
        }
    }
}

/// Axis-aligned water volume for automatic bobber splash detection outside named spots.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WaterVolume {
    /// Biome ID (`Lake`, `Ocean`, `Pond`, `River`).
    pub water: WaterId,
    /// Minimum AABB corner in world space.
    pub min: Vec3,
    /// Maximum AABB corner in world space.
    pub max: Vec3,
}

impl WaterVolume {
    /// Create a water AABB volume (automatically orders min/max corners).
    #[must_use]
    pub fn new(water: WaterId, a: Vec3, b: Vec3) -> Self {
        Self {
            water,
            min: a.min(b),
            max: a.max(b),
        }
    }

    /// True if `pos` falls inside this water AABB.
    #[inline]
    #[must_use]
    pub fn contains(&self, pos: Vec3) -> bool {
        pos.x >= self.min.x
            && pos.x <= self.max.x
            && pos.y >= self.min.y
            && pos.y <= self.max.y
            && pos.z >= self.min.z
            && pos.z <= self.max.z
    }
}

/// Environmental inputs governing `DT_FishingWaters` species filtering.
#[derive(Clone, Debug, PartialEq, Resource, Serialize, Deserialize)]
pub struct FishingEnvironment {
    /// Weather tag (`"Clear"`, `"PartlyCloudy"`, `"Rainy"`, `"LightRain"`, `"Thunderstorm"`).
    pub weather: String,
    /// Time-of-day phase (`"Morning"`, `"Afternoon"`, `"Evening"`, `"Night"`).
    pub time_of_day: String,
    /// World season (`"Spring"`, `"Summer"`, `"Autumn"`, `"Winter"`).
    pub season: String,
}

impl Default for FishingEnvironment {
    fn default() -> Self {
        Self {
            weather: "Clear".to_string(),
            time_of_day: "Morning".to_string(),
            season: "Spring".to_string(),
        }
    }
}

/// Typed events emitted by [`FishingWorld`] during simulation steps.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum FishingEvent {
    BobberCast {
        player: PlayerId,
        pos: Vec3,
        distance_m: f32,
    },
    BobberLandedInWater {
        player: PlayerId,
        water: WaterId,
        spot_id: Option<u32>,
    },
    BobberDestroyedDry {
        player: PlayerId,
    },
    FishHooked {
        player: PlayerId,
        fish: FishId,
        water: WaterId,
        spot_id: Option<u32>,
    },
    FishCaught {
        player: PlayerId,
        caught: FishCatch,
    },
    FishEscaped {
        player: PlayerId,
        fish: FishId,
    },
}

/// Authoritative serializable fishing world state (`Resource` for Bevy ECS & Wave 3 `GlobalSave`).
#[derive(Clone, Debug, PartialEq, Resource, Serialize, Deserialize)]
pub struct FishingWorld {
    /// Active angler state machines indexed by [`PlayerId`].
    pub anglers: BTreeMap<PlayerId, AnglerState>,
    /// Streamed fishing spots indexed by spot ID.
    pub spots: BTreeMap<u32, FishingSpot>,
    /// Registered water AABBs for bobber splash resolution.
    pub water_volumes: Vec<WaterVolume>,
    /// Active weather, time-of-day, and season filter state.
    pub environment: FishingEnvironment,
    /// Pending gameplay/UI/cosmetic fishing events drained per tick.
    pub events: Vec<FishingEvent>,
    /// Deterministic PRNG driving bite timers, weighted fish selection, AI, and quality rolls.
    pub rng: DeterministicRng,
    /// Monotonic fishing spot ID allocator.
    pub next_spot_id: u32,
}

impl Default for FishingWorld {
    fn default() -> Self {
        Self::new(0xF154_1E57_0000_0001)
    }
}

impl FishingWorld {
    /// Create a new [`FishingWorld`] with a deterministic seed.
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self {
            anglers: BTreeMap::new(),
            spots: BTreeMap::new(),
            water_volumes: Vec::new(),
            environment: FishingEnvironment::default(),
            events: Vec::new(),
            rng: DeterministicRng::new(seed),
            next_spot_id: 1,
        }
    }

    /// Add an initially unloaded [`FishingSpot`] (`load_dist_m = 15.0`, `unload_dist_m = 20.0`).
    pub fn add_spot(
        &mut self,
        water: WaterId,
        pos: Vec3,
        radius_m: f32,
        footprint: f32,
    ) -> u32 {
        let id = self.next_spot_id;
        self.next_spot_id = self.next_spot_id.saturating_add(1);
        let spot = FishingSpot::new(id, water, pos, radius_m, footprint, &mut self.rng);
        self.spots.insert(id, spot);
        id
    }

    /// Add a [`WaterVolume`] for automatic bobber water hit detection.
    pub fn add_water_volume(&mut self, water: WaterId, min: Vec3, max: Vec3) {
        self.water_volumes.push(WaterVolume::new(water, min, max));
    }

    /// Borrow a [`FishingSpot`] by ID.
    #[must_use]
    pub fn spot(&self, spot_id: u32) -> Option<&FishingSpot> {
        self.spots.get(&spot_id)
    }

    /// Mutably borrow a [`FishingSpot`] by ID.
    pub fn spot_mut(&mut self, spot_id: u32) -> Option<&mut FishingSpot> {
        self.spots.get_mut(&spot_id)
    }

    /// Borrow an angler's [`CastState`] (defaults to [`CastState::Idle`] if unregistered).
    #[must_use]
    pub fn angler_state(&self, player: PlayerId) -> &CastState {
        static IDLE: CastState = CastState::Idle;
        self.anglers.get(&player).map_or(&IDLE, |a| &a.state)
    }

    /// Begin charging a fishing rod cast for `player`.
    pub fn start_cast_charge(&mut self, player: PlayerId) -> Result<(), MstError> {
        let angler = self
            .anglers
            .entry(player)
            .or_insert_with(|| AnglerState::new(player));
        if !matches!(angler.state, CastState::Idle) {
            return Err(MstError::RuleViolation(
                "cannot start cast charge when angler is not Idle".into(),
            ));
        }
        angler.charge_accum_s = 0.0;
        angler.state = CastState::Charging {
            charge: 0.0,
            rising: true,
        };
        Ok(())
    }

    /// Release the charged cast from `origin` along `forward_dir`, placing the bobber at
    /// `2.0..=10.0 m` (`200..=1000 cm`).
    pub fn release_cast(
        &mut self,
        player: PlayerId,
        origin: Vec3,
        forward_dir: Vec3,
    ) -> Result<f32, MstError> {
        let angler = self
            .anglers
            .get_mut(&player)
            .ok_or_else(|| MstError::UnknownId {
                kind: "angler",
                key: player.0.to_string(),
            })?;
        let charge = match angler.state {
            CastState::Charging { charge, .. } => charge,
            _ => {
                return Err(MstError::RuleViolation(
                    "angler must be Charging to release cast".into(),
                ));
            }
        };
        let distance_m = cast_distance_from_charge(charge);
        let dir = forward_dir.normalize_or(Vec3::X);
        let pos = origin + dir * distance_m;
        angler.state = CastState::BobberFlight {
            pos,
            distance_m,
            dry_timer_s: 0.0,
        };
        self.events.push(FishingEvent::BobberCast {
            player,
            pos,
            distance_m,
        });
        Ok(distance_m)
    }

    /// Notify that a bobber in [`CastState::BobberFlight`] landed in water (`water`, optional `spot_id`).
    pub fn land_bobber_in_water(
        &mut self,
        player: PlayerId,
        water: WaterId,
        spot_id: Option<u32>,
    ) -> Result<(), MstError> {
        let angler = self
            .anglers
            .get_mut(&player)
            .ok_or_else(|| MstError::UnknownId {
                kind: "angler",
                key: player.0.to_string(),
            })?;
        if !matches!(angler.state, CastState::BobberFlight { .. }) {
            return Err(MstError::RuleViolation(
                "angler must be in BobberFlight to land bobber in water".into(),
            ));
        }
        let wait_remaining_s = self.rng.range_f32(MIN_BITE_WAIT_S, MAX_BITE_WAIT_S);
        angler.state = CastState::WaitingForBite {
            water,
            spot_id,
            wait_remaining_s,
        };
        self.events.push(FishingEvent::BobberLandedInWater {
            player,
            water,
            spot_id,
        });
        Ok(())
    }

    /// Set the reel-in button state during [`CastState::HookedMinigame`].
    pub fn set_reeling(&mut self, player: PlayerId, reeling: bool) -> Result<(), MstError> {
        let angler = self
            .anglers
            .get_mut(&player)
            .ok_or_else(|| MstError::UnknownId {
                kind: "angler",
                key: player.0.to_string(),
            })?;
        match &mut angler.state {
            CastState::HookedMinigame(mini) => {
                mini.reeling = reeling;
                Ok(())
            }
            _ => Err(MstError::RuleViolation(
                "angler is not in HookedMinigame".into(),
            )),
        }
    }

    /// Cancel fishing and reset angler state back to [`CastState::Idle`].
    pub fn cancel_fishing(&mut self, player: PlayerId) {
        if let Some(angler) = self.anglers.get_mut(&player) {
            angler.charge_accum_s = 0.0;
            angler.state = CastState::Idle;
        }
    }

    /// Perform an MST spear-fishing catch (`Wooden_Spear` / `Stone_Spear`) with **zero bait and
    /// zero stamina cost**, consuming 1 fish from `spot_id` if provided.
    pub fn spear_catch(
        &mut self,
        player: PlayerId,
        water: WaterId,
        spot_id: Option<u32>,
        registry: &MstRegistry,
    ) -> Result<FishCatch, MstError> {
        if registry.water(water).is_none() {
            return Err(MstError::UnknownId {
                kind: "water",
                key: water.0.to_string(),
            });
        }
        if let Some(sid) = spot_id {
            let spot = self.spots.get(&sid).ok_or_else(|| MstError::UnknownId {
                kind: "fishing_spot",
                key: sid.to_string(),
            })?;
            if !spot.loaded || spot.current_fish == 0 {
                return Err(MstError::RuleViolation(format!(
                    "fishing spot {sid} has no fish available for spear catch"
                )));
            }
        }

        let fish_id = select_fish_for_water(water, &self.environment, registry, &mut self.rng)
            .ok_or_else(|| {
                MstError::RuleViolation(
                    "no fish species match current water/weather/time/season".into(),
                )
            })?;
        let caught = self.build_fish_catch(fish_id, registry)?;

        if let Some(sid) = spot_id
            && let Some(spot) = self.spots.get_mut(&sid)
        {
            spot.current_fish = spot.current_fish.saturating_sub(1);
        }
        let angler = self
            .anglers
            .entry(player)
            .or_insert_with(|| AnglerState::new(player));
        angler.catches_total = angler.catches_total.saturating_add(1);
        self.events.push(FishingEvent::FishCaught {
            player,
            caught: caught.clone(),
        });
        Ok(caught)
    }

    /// Resolve whether `pos` hits a loaded/registered [`FishingSpot`] or [`WaterVolume`].
    #[must_use]
    pub fn resolve_water_at(&self, pos: Vec3) -> Option<(WaterId, Option<u32>)> {
        for (&sid, spot) in &self.spots {
            if spot.pos.distance(pos) <= spot.radius_m {
                return Some((spot.water, Some(sid)));
            }
        }
        for vol in &self.water_volumes {
            if vol.contains(pos) {
                return Some((vol.water, None));
            }
        }
        None
    }

    /// Update all spot LOD states (`15 m` load / `20 m` unload) without advancing timers.
    pub fn update_spot_streaming(&mut self, player_positions: &[Vec3]) {
        for spot in self.spots.values_mut() {
            spot.update_lod(player_positions);
        }
    }

    /// Step all spots and anglers by `dt` seconds without changing spot LOD flags.
    pub fn tick(&mut self, dt: f32, registry: &MstRegistry) {
        self.tick_with_players(dt, &[], registry);
    }

    /// Step spot LOD streaming (`player_positions`), spot respawns, and all angler state machines.
    pub fn tick_with_players(
        &mut self,
        dt: f32,
        player_positions: &[Vec3],
        registry: &MstRegistry,
    ) {
        let dt = dt.max(0.0);
        if !player_positions.is_empty() {
            self.update_spot_streaming(player_positions);
        }

        for spot in self.spots.values_mut() {
            spot.tick_respawn(dt, &mut self.rng);
        }

        if dt == 0.0 {
            return;
        }

        let player_ids: Vec<PlayerId> = self.anglers.keys().copied().collect();
        for player in player_ids {
            self.step_angler(player, dt, registry);
        }
    }

    /// Drain all emitted [`FishingEvent`]s since the last drain.
    pub fn drain_events(&mut self) -> Vec<FishingEvent> {
        std::mem::take(&mut self.events)
    }

    fn step_angler(&mut self, player: PlayerId, dt: f32, registry: &MstRegistry) {
        let Some(mut angler) = self.anglers.remove(&player) else {
            return;
        };

        match &mut angler.state {
            CastState::Idle => {}
            CastState::Charging { charge, rising } => {
                angler.charge_accum_s += dt;
                while angler.charge_accum_s + CHARGE_EPSILON >= CHARGE_TICK_S {
                    angler.charge_accum_s -= CHARGE_TICK_S;
                    if *rising {
                        *charge += CHARGE_STEP_PER_TICK;
                        if *charge >= 1.0 - CHARGE_EPSILON {
                            *charge = 1.0;
                            *rising = false;
                        }
                    } else {
                        *charge -= CHARGE_STEP_PER_TICK;
                        if *charge <= CHARGE_EPSILON {
                            *charge = 0.0;
                            *rising = true;
                        }
                    }
                }
            }
            CastState::BobberFlight {
                pos, dry_timer_s, ..
            } => {
                if let Some((water, spot_id)) = self.resolve_water_at(*pos) {
                    let wait_remaining_s = self.rng.range_f32(MIN_BITE_WAIT_S, MAX_BITE_WAIT_S);
                    angler.state = CastState::WaitingForBite {
                        water,
                        spot_id,
                        wait_remaining_s,
                    };
                    self.events.push(FishingEvent::BobberLandedInWater {
                        player,
                        water,
                        spot_id,
                    });
                } else {
                    *dry_timer_s += dt;
                    if *dry_timer_s + CHARGE_EPSILON >= BOBBER_DRY_DESTROY_S {
                        angler.state = CastState::Idle;
                        self.events.push(FishingEvent::BobberDestroyedDry { player });
                    }
                }
            }
            CastState::WaitingForBite {
                water,
                spot_id,
                wait_remaining_s,
            } => {
                *wait_remaining_s -= dt;
                if *wait_remaining_s <= CHARGE_EPSILON {
                    let water = *water;
                    let spot_id = *spot_id;
                    let spot_has_fish = spot_id.is_none_or(|sid| {
                        self.spots
                            .get(&sid)
                            .is_some_and(|s| s.loaded && s.current_fish > 0)
                    });
                    let picked = if spot_has_fish {
                        select_fish_for_water(water, &self.environment, registry, &mut self.rng)
                    } else {
                        None
                    };
                    if let Some(fish_id) = picked
                        && let Some(fdef) = registry.fish(fish_id)
                    {
                        let mini = HookedMinigameState::new(
                            fish_id,
                            water,
                            spot_id,
                            fdef.difficulty,
                            fdef.behavior,
                            &mut self.rng,
                        );
                        angler.state = CastState::HookedMinigame(mini);
                        self.events.push(FishingEvent::FishHooked {
                            player,
                            fish: fish_id,
                            water,
                            spot_id,
                        });
                    } else {
                        angler.state = CastState::FailWait {
                            remaining_s: FAIL_WAIT_S,
                        };
                    }
                }
            }
            CastState::HookedMinigame(mini) => {
                if let Some(won) = mini.step(dt, &mut self.rng) {
                    let fish_id = mini.fish;
                    let spot_id = mini.spot_id;
                    if won {
                        if let Some(sid) = spot_id
                            && let Some(spot) = self.spots.get_mut(&sid)
                        {
                            spot.current_fish = spot.current_fish.saturating_sub(1);
                        }
                        if let Ok(caught) = self.build_fish_catch(fish_id, registry) {
                            angler.catches_total = angler.catches_total.saturating_add(1);
                            angler.state = CastState::PostCatchWait {
                                remaining_s: POST_CATCH_WAIT_S,
                                caught: caught.clone(),
                            };
                            self.events.push(FishingEvent::FishCaught { player, caught });
                        } else {
                            angler.state = CastState::FailWait {
                                remaining_s: FAIL_WAIT_S,
                            };
                        }
                    } else {
                        angler.state = CastState::FailWait {
                            remaining_s: FAIL_WAIT_S,
                        };
                        self.events.push(FishingEvent::FishEscaped {
                            player,
                            fish: fish_id,
                        });
                    }
                }
            }
            CastState::PostCatchWait { remaining_s, .. } => {
                *remaining_s -= dt;
                if *remaining_s <= CHARGE_EPSILON {
                    angler.state = CastState::Idle;
                }
            }
            CastState::FailWait { remaining_s } => {
                *remaining_s -= dt;
                if *remaining_s <= CHARGE_EPSILON {
                    angler.state = CastState::Idle;
                }
            }
        }

        self.anglers.insert(player, angler);
    }

    fn build_fish_catch(
        &mut self,
        fish: FishId,
        registry: &MstRegistry,
    ) -> Result<FishCatch, MstError> {
        let def = registry.fish(fish).ok_or_else(|| MstError::UnknownId {
            kind: "fish",
            key: fish.0.to_string(),
        })?;
        let quality = roll_fish_quality(&mut self.rng);
        Ok(FishCatch {
            fish,
            item: def.linked_item,
            item_row: def.linked_item_row.clone(),
            quality,
            quality_multiplier: fish_quality_multiplier(quality),
        })
    }
}

/// Pure-Rust `FishingSystem` namespace + Bevy ECS system adapters.
#[derive(Clone, Copy, Debug, Default)]
pub struct FishingSystem;

impl FishingSystem {
    /// Step a [`FishingWorld`] forward by `dt` seconds.
    pub fn step(world: &mut FishingWorld, dt: f32, registry: &MstRegistry) {
        world.tick(dt, registry);
    }
}

/// Fixed-step (`SimTick::FIXED_DT`) Bevy ECS system advancing [`FishingWorld`].
pub fn tick_fishing_world(mut fishing: ResMut<FishingWorld>, registry: Res<MstRegistry>) {
    fishing.tick(SimTick::FIXED_DT, &registry);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_registry() -> MstRegistry {
        MstRegistry::builtin().expect("builtin registry must load")
    }

    #[test]
    fn exact_fish_acceleration_formula_carp_vs_stingray() {
        // Carp (difficulty 15): (20 + 0.15 * 80) / 50 * 0.8 = 32 / 50 * 0.8 = 0.512
        // Stingray (difficulty 80): (20 + 0.80 * 80) / 50 * 0.8 = 84 / 50 * 0.8 = 1.344
        let reg = test_registry();
        assert_eq!(reg.fishes.len(), 20);
        assert_eq!(reg.fishing_waters.len(), 4);

        let carp = reg.fishes.iter().find(|f| f.row_name == "Carp").unwrap();
        let stingray = reg.fishes.iter().find(|f| f.row_name == "Stingray").unwrap();
        assert_eq!(carp.difficulty, 15);
        assert_eq!(stingray.difficulty, 80);

        let carp_accel = calculate_fish_acceleration(carp.difficulty);
        let stingray_accel = calculate_fish_acceleration(stingray.difficulty);
        assert!((carp_accel - 0.512).abs() < 1e-6);
        assert!((stingray_accel - 1.344).abs() < 1e-6);
        assert!((calculate_fish_acceleration(0) - 0.32).abs() < 1e-6);
        assert!((calculate_fish_acceleration(100) - 1.6).abs() < 1e-6);
        assert!((calculate_fish_acceleration(150) - 1.6).abs() < 1e-6);
    }

    #[test]
    fn all_20_fishes_and_4_waters_filter_by_weather_time_and_season() {
        let reg = test_registry();
        let lake = reg.water_id("Lake").unwrap();
        let ocean = reg.water_id("Ocean").unwrap();
        let pond = reg.water_id("Pond").unwrap();
        let river = reg.water_id("River").unwrap();

        // Check Lake in Summer Morning Clear -> Carp, Largemouth_Bass, Rainbow_Trout, Sturgeon (not Perch)
        let summer_clear_morning = FishingEnvironment {
            weather: "Clear".into(),
            time_of_day: "Morning".into(),
            season: "Summer".into(),
        };
        let lake_names: Vec<&str> = eligible_spawns_for_water(lake, &summer_clear_morning, &reg)
            .iter()
            .map(|s| reg.fish(s.fish).unwrap().row_name.as_str())
            .collect();
        assert!(lake_names.contains(&"Carp"));
        assert!(lake_names.contains(&"Largemouth_Bass"));
        assert!(lake_names.contains(&"Rainbow_Trout"));
        assert!(lake_names.contains(&"Sturgeon"));
        assert!(!lake_names.contains(&"Perch"));

        // Check River Catfish requires Spring/Autumn + Morning/Afternoon/Evening + Rainy/LightRain/Thunderstorm
        let autumn_storm_evening = FishingEnvironment {
            weather: "Thunderstorm".into(),
            time_of_day: "Evening".into(),
            season: "Autumn".into(),
        };
        let river_names: Vec<&str> = eligible_spawns_for_water(river, &autumn_storm_evening, &reg)
            .iter()
            .map(|s| reg.fish(s.fish).unwrap().row_name.as_str())
            .collect();
        assert!(river_names.contains(&"Catfish"));
        assert!(river_names.contains(&"Bream"));
        assert!(river_names.contains(&"Tiger_Trout"));
        assert!(river_names.contains(&"Chub"));
        assert!(!river_names.contains(&"Salmon")); // Morning/Afternoon only

        // Verify all 20 species are reachable under at least one matching environment across the 4 waters
        let envs = [
            FishingEnvironment { weather: "Clear".into(), time_of_day: "Morning".into(), season: "Spring".into() },
            FishingEnvironment { weather: "Clear".into(), time_of_day: "Morning".into(), season: "Summer".into() },
            FishingEnvironment { weather: "Clear".into(), time_of_day: "Morning".into(), season: "Autumn".into() },
            FishingEnvironment { weather: "Clear".into(), time_of_day: "Afternoon".into(), season: "Winter".into() },
            FishingEnvironment { weather: "Rainy".into(), time_of_day: "Evening".into(), season: "Autumn".into() },
        ];
        let mut seen = std::collections::HashSet::new();
        for water in [lake, ocean, pond, river] {
            for env in &envs {
                for sp in eligible_spawns_for_water(water, env, &reg) {
                    seen.insert(sp.fish);
                }
            }
        }
        assert_eq!(seen.len(), 20, "all 20 DT_Fishes must be reachable");
    }

    #[test]
    fn cast_bounce_0005s_maps_to_2_to_10m_and_dry_bobber_destroys_after_2s() {
        let reg = test_registry();
        let p = PlayerId(1);
        let mut world = FishingWorld::new(11);

        world.start_cast_charge(p).unwrap();
        // 100 ticks of 0.005 s (0.5 s) reaches peak charge = 1.0 -> 10.0 m
        world.tick(0.5, &reg);
        match world.angler_state(p) {
            CastState::Charging { charge, rising } => {
                assert!((*charge - 1.0).abs() < 1e-4);
                assert!(!*rising);
            }
            other => panic!("expected Charging, got {other:?}"),
        }

        // Another 50 ticks (0.25 s) bounces back down to 0.5 -> 6.0 m
        world.tick(0.25, &reg);
        let dist = world.release_cast(p, Vec3::ZERO, Vec3::X).unwrap();
        assert!((dist - 6.0).abs() < 0.05);

        // No water volume registered -> BobberFlight stays dry and destroys at 2.0 s
        world.tick(1.9, &reg);
        assert!(matches!(world.angler_state(p), CastState::BobberFlight { .. }));
        world.tick(0.1, &reg);
        assert!(matches!(world.angler_state(p), CastState::Idle));
        let evs = world.drain_events();
        assert!(evs.contains(&FishingEvent::BobberDestroyedDry { player: p }));

        // Verify min cast distance at 0.0 charge == 2.0 m
        world.start_cast_charge(p).unwrap();
        let min_dist = world.release_cast(p, Vec3::ZERO, Vec3::Z).unwrap();
        assert!((min_dist - MIN_CAST_DISTANCE_M).abs() < 1e-5);
    }

    #[test]
    fn full_hooked_reel_in_victory_and_fail_paths_across_all_5_behaviors() {
        let reg = test_registry();

        // Test all 5 FishBehavior patterns can be deterministically tracked & caught via HookedMinigameState
        let behaviors = [
            ("Carp", FishBehavior::Mixed),
            ("Tuna", FishBehavior::Smooth),
            ("Stonefish", FishBehavior::Sinker),
            ("Stingray", FishBehavior::Floater),
            ("Pike", FishBehavior::Dart),
        ];
        for (name, expected_behavior) in behaviors {
            let fdef = reg.fishes.iter().find(|f| f.row_name == name).unwrap();
            assert_eq!(fdef.behavior, expected_behavior);
            let mut rng = DeterministicRng::new(2026 + u64::from(fdef.difficulty));
            let mut mini = HookedMinigameState::new(
                fdef.id,
                reg.water_id("Lake").unwrap(),
                None,
                fdef.difficulty,
                fdef.behavior,
                &mut rng,
            );
            assert_eq!(mini.catch_progress, START_PROGRESS);
            let mut result = None;
            for _ in 0..1_200 {
                // Tracking bot: reel when fish center is above catch area center
                mini.reeling = mini.fish_center_px() > mini.catch_area_center_px();
                if let Some(won) = mini.step(SimTick::FIXED_DT, &mut rng) {
                    result = Some(won);
                    break;
                }
            }
            assert_eq!(result, Some(true), "tracking bot must catch {name} ({expected_behavior:?})");
        }

        // Full world pipeline: cast into water -> wait for bite (<= 5.0 s) -> catch -> PostCatchWait (2.0 s) -> Idle
        let mut world = FishingWorld::new(88);
        let lake = reg.water_id("Lake").unwrap();
        world.add_water_volume(lake, Vec3::new(-5.0, -5.0, 2.0), Vec3::new(20.0, 5.0, 20.0));
        let p = PlayerId(7);
        world.start_cast_charge(p).unwrap();
        world.tick(0.5, &reg); // charge = 1.0 (10 m)
        world.release_cast(p, Vec3::ZERO, Vec3::Z).unwrap();

        // Bobber lands in Lake water -> WaitingForBite in [2.5, 5.0]
        world.tick(SimTick::FIXED_DT, &reg);
        match world.angler_state(p) {
            CastState::WaitingForBite { wait_remaining_s, .. } => {
                assert!(*wait_remaining_s >= MIN_BITE_WAIT_S - 0.1 && *wait_remaining_s <= MAX_BITE_WAIT_S);
            }
            other => panic!("expected WaitingForBite, got {other:?}"),
        }

        // Advance max bite time -> HookedMinigame
        world.tick(MAX_BITE_WAIT_S, &reg);
        assert!(matches!(world.angler_state(p), CastState::HookedMinigame(_)));

        // Active reel-in until PostCatchWait
        for _ in 0..1_200 {
            if let CastState::HookedMinigame(mini) = world.angler_state(p) {
                let want = mini.fish_center_px() > mini.catch_area_center_px();
                world.set_reeling(p, want).unwrap();
            } else {
                break;
            }
            world.tick(SimTick::FIXED_DT, &reg);
        }
        match world.angler_state(p) {
            CastState::PostCatchWait { remaining_s, caught } => {
                assert!((remaining_s - POST_CATCH_WAIT_S).abs() <= SimTick::FIXED_DT + 1e-4);
                assert_eq!(caught.item_row, "Raw_Fish");
                assert_eq!(caught.quality_multiplier, fish_quality_multiplier(caught.quality));
            }
            other => panic!("expected PostCatchWait, got {other:?}"),
        }
        world.tick(POST_CATCH_WAIT_S, &reg);
        assert!(matches!(world.angler_state(p), CastState::Idle));

        // Fail path: never reel on Stingray -> drops to 0.0 -> FailWait (3.0 s) -> Idle
        let mut rng_fail = DeterministicRng::new(99);
        let stingray = reg.fishes.iter().find(|f| f.row_name == "Stingray").unwrap();
        world.anglers.get_mut(&p).unwrap().state = CastState::HookedMinigame(
            HookedMinigameState::new(
                stingray.id,
                reg.water_id("Pond").unwrap(),
                None,
                stingray.difficulty,
                stingray.behavior,
                &mut rng_fail,
            ),
        );
        for _ in 0..400 {
            if !matches!(world.angler_state(p), CastState::HookedMinigame(_)) {
                break;
            }
            world.tick(SimTick::FIXED_DT, &reg);
        }
        match world.angler_state(p) {
            CastState::FailWait { remaining_s } => {
                assert!((remaining_s - FAIL_WAIT_S).abs() <= SimTick::FIXED_DT + 1e-4);
            }
            other => panic!("expected FailWait, got {other:?}"),
        }
        world.tick(FAIL_WAIT_S, &reg);
        assert!(matches!(world.angler_state(p), CastState::Idle));
    }

    #[test]
    fn school_lod_15m_20m_capacity_respawn_and_spear_catch() {
        let reg = test_registry();
        let ocean = reg.water_id("Ocean").unwrap();
        let mut world = FishingWorld::new(303);

        // footprint = 1440 => round(1440 / 180) = 8 fish in [5, 10]
        let spot_id = world.add_spot(ocean, Vec3::ZERO, 4.0, 1440.0);
        assert_eq!(world.spot(spot_id).unwrap().target_fish, 8);
        assert!(!world.spot(spot_id).unwrap().loaded);

        // Player at 25 m -> remains unloaded
        world.tick_with_players(1.0, &[Vec3::new(25.0, 0.0, 0.0)], &reg);
        assert!(!world.spot(spot_id).unwrap().loaded);

        // Player enters 14 m (<= 15 m) -> streams in & populates 8 fish
        world.tick_with_players(0.1, &[Vec3::new(14.0, 0.0, 0.0)], &reg);
        assert!(world.spot(spot_id).unwrap().loaded);
        assert_eq!(world.spot(spot_id).unwrap().current_fish, 8);

        // Hysteresis at 18 m (between 15 m and 20 m) -> stays loaded
        world.tick_with_players(0.1, &[Vec3::new(18.0, 0.0, 0.0)], &reg);
        assert!(world.spot(spot_id).unwrap().loaded);

        // Spear fishing (zero bait/stamina cost): catches 3 fish directly from spot
        let p = PlayerId(2);
        for _ in 0..3 {
            let caught = world.spear_catch(p, ocean, Some(spot_id), &reg).unwrap();
            assert_eq!(caught.item_row, "Raw_Fish");
        }
        assert_eq!(world.spot(spot_id).unwrap().current_fish, 5);

        // Respawn runs over time while loaded (0.33 chance every 1..=10s)
        world.tick_with_players(120.0, &[Vec3::new(10.0, 0.0, 0.0)], &reg);
        assert_eq!(world.spot(spot_id).unwrap().current_fish, 8);

        // Player exits > 20 m -> streams out
        world.tick_with_players(0.1, &[Vec3::new(21.0, 0.0, 0.0)], &reg);
        assert!(!world.spot(spot_id).unwrap().loaded);

        // Quality distribution check: 0.60 Bronze (1.0x), 0.30 Silver (1.5x), 0.10 Gold (2.0x)
        let mut counts = [0_u32; 3];
        let mut rng = DeterministicRng::new(777);
        for _ in 0..10_000 {
            match roll_fish_quality(&mut rng) {
                QualityTier::Bronze => {
                    assert_eq!(fish_quality_multiplier(QualityTier::Bronze), 1.0);
                    counts[0] += 1;
                }
                QualityTier::Silver => {
                    assert_eq!(fish_quality_multiplier(QualityTier::Silver), 1.5);
                    counts[1] += 1;
                }
                QualityTier::Gold => {
                    assert_eq!(fish_quality_multiplier(QualityTier::Gold), 2.0);
                    counts[2] += 1;
                }
            }
        }
        assert!((counts[0] as f32 / 10_000.0 - 0.60).abs() < 0.02);
        assert!((counts[1] as f32 / 10_000.0 - 0.30).abs() < 0.02);
        assert!((counts[2] as f32 / 10_000.0 - 0.10).abs() < 0.01);
    }

    #[test]
    fn fishing_world_serializes_and_runs_in_bevy_ecs() {
        let reg = test_registry();
        let pond = reg.water_id("Pond").unwrap();
        let mut fw = FishingWorld::new(909);
        let spot_id = fw.add_spot(pond, Vec3::ZERO, 3.0, 900.0);
        fw.update_spot_streaming(&[Vec3::ZERO]);
        let p = PlayerId(1);
        fw.start_cast_charge(p).unwrap();

        let mut ecs_world = bevy_ecs::world::World::new();
        ecs_world.insert_resource(reg);
        ecs_world.insert_resource(fw);
        let mut schedule = bevy_ecs::schedule::Schedule::default();
        schedule.add_systems(tick_fishing_world);
        for _ in 0..30 {
            schedule.run(&mut ecs_world);
        }

        let snap = ecs_world.resource::<FishingWorld>();
        assert_eq!(snap.spot(spot_id).unwrap().target_fish, 5);
        assert!(matches!(snap.angler_state(p), CastState::Charging { .. }));

        let json = serde_json::to_string(snap).unwrap();
        let decoded: FishingWorld = serde_json::from_str(&json).unwrap();
        assert_eq!(*snap, decoded);
    }
}
