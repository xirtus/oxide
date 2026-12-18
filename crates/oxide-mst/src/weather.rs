// SPDX-License-Identifier: MPL-2.0
//! MST `WeatherManager` + `BP_Sun` asymmetric day/night cycle + ambient-to-vitals temperature
//! coupling for `oxide-mst`.
//!
//! Mirrors `HyperMultiplayerSurvivalT` (`BP_Sun`, `AC_WeatherManager`, `DA_GameMode_Defaults_Survival`,
//! `DT_FishingWaters`, and `AC_CH_Attribute_Manager_Abstract` temperature thresholds) using pure-Rust
//! `bevy_ecs 0.20.1` resources/components and zero rendering dependencies.

use std::collections::VecDeque;
use std::fmt;
use std::str::FromStr;

use bevy_ecs::prelude::{Component, Query, ResMut, Resource};
use serde::{Deserialize, Serialize};

use crate::ids::{DeterministicRng, MstError};

/// Base `BP_Sun` full day/night cycle loop duration in seconds (`6.0 min`).
pub const BASE_CYCLE_SECONDS: f32 = 360.0;
/// Asymmetric sunlit day fraction (`75%` sunlit day / `25%` night, matching `6 m : 2 m`).
pub const SUNLIT_DAY_RATIO: f32 = 0.75;
/// Sunlit day duration in seconds (`0.75 * 360.0 = 270.0 s`).
pub const SUNLIT_DURATION_SECONDS: f32 = BASE_CYCLE_SECONDS * SUNLIT_DAY_RATIO;
/// Night duration in seconds (`0.25 * 360.0 = 90.0 s`).
pub const NIGHT_DURATION_SECONDS: f32 = BASE_CYCLE_SECONDS - SUNLIT_DURATION_SECONDS;
/// Dawn / Dusk skylight transition duration in seconds (`30.0 s`).
pub const TWILIGHT_TRANSITION_SECONDS: f32 = 30.0;

/// Minimum `DA_GameMode_Defaults_Survival` day/night cycle speed multiplier.
pub const MIN_CYCLE_SPEED: f32 = 0.25;
/// Maximum `DA_GameMode_Defaults_Survival` day/night cycle speed multiplier.
pub const MAX_CYCLE_SPEED: f32 = 4.0;
/// Default day/night cycle speed multiplier.
pub const DEFAULT_CYCLE_SPEED: f32 = 1.0;

/// Peak daytime directional `BP_Sun` intensity.
pub const SUN_MAX_INTENSITY: f32 = 5.0;
/// Peak nighttime moon intensity.
pub const MOON_MAX_INTENSITY: f32 = 0.75;

/// Rain watering rate applied to uncovered farming plots (water units/sec).
pub const RAIN_WATERING_RATE: f32 = 2.5;
/// Storm watering rate applied to uncovered farming plots (water units/sec).
pub const STORM_WATERING_RATE: f32 = 5.0;

/// Baseline ambient external temperature (`AC_CH_Attribute_Manager_Abstract::ExternalTemperature`).
pub const BASE_AMBIENT_TEMP_C: f32 = 20.0;
/// Standard atmospheric altitude lapse rate (`-0.0065 °C/m`).
pub const ALTITUDE_LAPSE_RATE_C_PER_M: f32 = -0.0065;

/// Exact MST temperature classification thresholds (°C).
pub const VERY_COLD_THRESHOLD_C: f32 = -1.0;
pub const COLD_THRESHOLD_C: f32 = 7.0;
pub const HOT_THRESHOLD_C: f32 = 28.0;
pub const VERY_HOT_THRESHOLD_C: f32 = 35.0;

/// Baseline `Attribute.Persistent.Survival.Chill Temperature Penalty`.
pub const CHILL_TEMPERATURE_PENALTY: f32 = 20.0;
/// Penalty added by `State Effect.On Fire` (`DT_Attribute_State_Effects::OnFire`).
pub const ON_FIRE_PENALTY: f32 = 900.0;
/// `Chill Temperature Penalty` modifier applied while `Wet` or `Damp`.
pub const WET_CHILL_PENALTY_DELTA: f32 = -5.0;
/// Duration in seconds of residual `Damp` effect after `Wet` clears.
pub const DAMP_DURATION_SECONDS: f32 = 10.0;
/// Shelter interior insulation bonus (°C) applied when ambient temperature is cool.
pub const SHELTER_INSULATION_BONUS_C: f32 = 5.0;

/// Active world weather state (`AC_WeatherManager`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WeatherKind {
    #[default]
    Clear,
    Cloudy,
    Rain,
    Storm,
    Snow,
    Fog,
}

impl WeatherKind {
    /// All canonical weather variants in deterministic order.
    pub const ALL: [Self; 6] = [
        Self::Clear,
        Self::Cloudy,
        Self::Rain,
        Self::Storm,
        Self::Snow,
        Self::Fog,
    ];

    /// Canonical weather name.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Clear => "Clear",
            Self::Cloudy => "Cloudy",
            Self::Rain => "Rain",
            Self::Storm => "Storm",
            Self::Snow => "Snow",
            Self::Fog => "Fog",
        }
    }

    /// Parse a weather string from canonical names or `DT_FishingWaters` tags
    /// (`"Clear"`, `"PartlyCloudy"`, `"Rain"`, `"Rainy"`, `"LightRain"`, `"Thunderstorm"`, etc.).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        let norm = raw.trim().to_ascii_lowercase().replace([' ', '_', '-'], "");
        match norm.as_str() {
            "clear" | "sunny" => Some(Self::Clear),
            "cloudy" | "partlycloudy" | "overcast" => Some(Self::Cloudy),
            "rain" | "rainy" | "lightrain" | "heavyrain" => Some(Self::Rain),
            "storm" | "thunderstorm" | "thunder" => Some(Self::Storm),
            "snow" | "snowy" | "blizzard" => Some(Self::Snow),
            "fog" | "foggy" | "mist" => Some(Self::Fog),
            _ => None,
        }
    }

    /// Check whether this weather satisfies a `DT_FishingWaters::RequiredWeather` tag.
    #[must_use]
    pub fn matches_fishing_tag(self, required: &str) -> bool {
        let norm = required.trim().to_ascii_lowercase().replace([' ', '_', '-'], "");
        match self {
            Self::Clear => matches!(norm.as_str(), "clear" | "sunny"),
            Self::Cloudy => matches!(norm.as_str(), "cloudy" | "partlycloudy" | "overcast"),
            Self::Rain => matches!(norm.as_str(), "rain" | "rainy" | "lightrain"),
            Self::Storm => matches!(norm.as_str(), "storm" | "thunderstorm" | "rainy"),
            Self::Snow => matches!(norm.as_str(), "snow" | "snowy"),
            Self::Fog => matches!(norm.as_str(), "fog" | "foggy"),
        }
    }

    /// Water units per second added to uncovered crops (`Rain = 2.5/s`, `Storm = 5.0/s`, else `0.0`).
    #[inline]
    #[must_use]
    pub const fn rain_watering_rate(self) -> f32 {
        match self {
            Self::Rain => RAIN_WATERING_RATE,
            Self::Storm => STORM_WATERING_RATE,
            Self::Clear | Self::Cloudy | Self::Snow | Self::Fog => 0.0,
        }
    }

    /// Whether uncovered combustible fuel stations (`Campfire`, `Cooking_Pot`, `Forge`, `Smelter`)
    /// are extinguished by this weather (`Rain | Storm`).
    #[inline]
    #[must_use]
    pub const fn extinguishes_uncovered_fuel(self) -> bool {
        matches!(self, Self::Rain | Self::Storm)
    }

    /// Whether uncovered entities acquire the `Wet` status (`Rain | Storm`).
    #[inline]
    #[must_use]
    pub const fn causes_wetness(self) -> bool {
        matches!(self, Self::Rain | Self::Storm)
    }

    /// Ambient temperature offset in °C contributed by this weather.
    #[inline]
    #[must_use]
    pub const fn temperature_offset_c(self) -> f32 {
        match self {
            Self::Clear => 0.0,
            Self::Cloudy => -1.0,
            Self::Rain => -4.0,
            Self::Storm => -7.0,
            Self::Snow => -18.0,
            Self::Fog => -2.0,
        }
    }
}

impl fmt::Display for WeatherKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for WeatherKind {
    type Err = MstError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| MstError::UnknownId {
            kind: "weather",
            key: s.to_string(),
        })
    }
}

/// World season affecting temperature, crop growth (`DT_Farmables`), and fish availability (`DT_FishingWaters`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Season {
    #[default]
    Spring,
    Summer,
    Autumn,
    Winter,
}

impl Season {
    /// Canonical season name matching `DT_FishingWaters` & `DT_Farmables`.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Spring => "Spring",
            Self::Summer => "Summer",
            Self::Autumn => "Autumn",
            Self::Winter => "Winter",
        }
    }

    /// Parse a season string (accepts `"Fall"` as an alias for `Autumn`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "spring" => Some(Self::Spring),
            "summer" => Some(Self::Summer),
            "autumn" | "fall" => Some(Self::Autumn),
            "winter" => Some(Self::Winter),
            _ => None,
        }
    }

    /// Advance to the following season in cyclical order.
    #[inline]
    #[must_use]
    pub const fn next(self) -> Self {
        match self {
            Self::Spring => Self::Summer,
            Self::Summer => Self::Autumn,
            Self::Autumn => Self::Winter,
            Self::Winter => Self::Spring,
        }
    }

    /// Ambient temperature offset in °C for this season.
    #[inline]
    #[must_use]
    pub const fn temperature_offset_c(self) -> f32 {
        match self {
            Self::Spring => 0.0,
            Self::Summer => 6.0,
            Self::Autumn => -3.0,
            Self::Winter => -14.0,
        }
    }

    /// Check whether this season matches a `DT_FishingWaters::RequiredSeasons` tag.
    #[must_use]
    pub fn matches_fishing_tag(self, required: &str) -> bool {
        Self::parse(required) == Some(self)
    }
}

impl fmt::Display for Season {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for Season {
    type Err = MstError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| MstError::UnknownId {
            kind: "season",
            key: s.to_string(),
        })
    }
}

/// Asymmetric `BP_Sun` time-of-day phases on the `360.0 s` loop (`75%` sunlit day / `25%` night).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TimeOfDayPhase {
    /// `[0.0, 30.0)` s — 30 s skylight sunrise transition.
    Dawn,
    /// `[30.0, 135.0)` s — full morning daylight.
    #[default]
    Morning,
    /// `[135.0, 240.0)` s — full afternoon daylight.
    Afternoon,
    /// `[240.0, 270.0)` s — 30 s skylight sunset transition.
    Dusk,
    /// `[270.0, 360.0)` s — 90 s night (`25%`).
    Night,
}

impl TimeOfDayPhase {
    /// Canonical phase label.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dawn => "Dawn",
            Self::Morning => "Morning",
            Self::Afternoon => "Afternoon",
            Self::Dusk => "Dusk",
            Self::Night => "Night",
        }
    }

    /// `DT_FishingWaters` `RequiredTimeOfDay` label (`"Morning"`, `"Afternoon"`, `"Evening"`, `"Night"`).
    #[inline]
    #[must_use]
    pub const fn fishing_water_tag(self) -> &'static str {
        match self {
            Self::Dawn | Self::Morning => "Morning",
            Self::Afternoon => "Afternoon",
            Self::Dusk => "Evening",
            Self::Night => "Night",
        }
    }

    /// Check whether this phase matches a `DT_FishingWaters::RequiredTimeOfDay` tag.
    #[must_use]
    pub fn matches_fishing_tag(self, required: &str) -> bool {
        let norm = required.trim().to_ascii_lowercase();
        match self {
            Self::Dawn => matches!(norm.as_str(), "dawn" | "morning" | "sunrise"),
            Self::Morning => norm == "morning",
            Self::Afternoon => matches!(norm.as_str(), "afternoon" | "noon" | "day"),
            Self::Dusk => matches!(norm.as_str(), "dusk" | "evening" | "sunset"),
            Self::Night => matches!(norm.as_str(), "night" | "midnight"),
        }
    }

    /// Parse a time-of-day string (supports `"Dawn"`, `"Morning"`, `"Afternoon"`, `"Dusk"`, `"Evening"`, `"Night"`).
    #[must_use]
    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dawn" | "sunrise" => Some(Self::Dawn),
            "morning" | "day" => Some(Self::Morning),
            "afternoon" | "noon" | "midday" => Some(Self::Afternoon),
            "dusk" | "evening" | "sunset" => Some(Self::Dusk),
            "night" | "midnight" => Some(Self::Night),
            _ => None,
        }
    }

    /// Representative `cycle_time_s` inside this phase on `[0.0, 360.0)`.
    #[inline]
    #[must_use]
    pub const fn default_cycle_time_s(self) -> f32 {
        match self {
            Self::Dawn => 0.0,
            Self::Morning => 30.0,
            Self::Afternoon => 135.0,
            Self::Dusk => 240.0,
            Self::Night => 270.0,
        }
    }

    /// Ambient temperature offset in °C for this time of day.
    #[inline]
    #[must_use]
    pub const fn temperature_offset_c(self) -> f32 {
        match self {
            Self::Dawn => -2.0,
            Self::Morning => 0.0,
            Self::Afternoon => 4.0,
            Self::Dusk => -1.0,
            Self::Night => -6.0,
        }
    }
}

impl fmt::Display for TimeOfDayPhase {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for TimeOfDayPhase {
    type Err = MstError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s).ok_or_else(|| MstError::UnknownId {
            kind: "time_of_day",
            key: s.to_string(),
        })
    }
}

/// Temperature-to-vitals classification matching `AC_CH_Attribute_Manager_Abstract`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum TemperatureBand {
    VeryCold,
    Cold,
    #[default]
    Neutral,
    Hot,
    VeryHot,
}

impl TemperatureBand {
    /// Classify effective temperature (°C) using exact MST thresholds:
    /// `< -1.0 => VeryCold`, `< 7.0 => Cold`, `> 35.0 => VeryHot`, `> 28.0 => Hot`, else `Neutral`.
    #[inline]
    #[must_use]
    pub fn from_celsius(temp_c: f32) -> Self {
        if temp_c < VERY_COLD_THRESHOLD_C {
            Self::VeryCold
        } else if temp_c < COLD_THRESHOLD_C {
            Self::Cold
        } else if temp_c > VERY_HOT_THRESHOLD_C {
            Self::VeryHot
        } else if temp_c > HOT_THRESHOLD_C {
            Self::Hot
        } else {
            Self::Neutral
        }
    }

    /// Corresponding row name in `DT_Attribute_State_Effects`.
    #[inline]
    #[must_use]
    pub const fn status_effect_row(self) -> &'static str {
        match self {
            Self::VeryCold => "VeryCold",
            Self::Cold => "Cold",
            Self::Neutral => "NormalTemperature",
            Self::Hot => "Hot",
            Self::VeryHot => "VeryHot",
        }
    }

    /// Corresponding GameplayTag in `DT_Attribute_State_Effects::EffectState`.
    #[inline]
    #[must_use]
    pub const fn status_effect_tag(self) -> &'static str {
        match self {
            Self::VeryCold => "State Effect.Very Cold",
            Self::Cold => "State Effect.Cold",
            Self::Neutral => "State Effect.Normal Temperature",
            Self::Hot => "State Effect.Hot",
            Self::VeryHot => "State Effect.Very Hot",
        }
    }
}

/// Classify a Celsius temperature into an MST [`TemperatureBand`].
#[inline]
#[must_use]
pub fn classify_temperature(temp_c: f32) -> TemperatureBand {
    TemperatureBand::from_celsius(temp_c)
}

/// Local fire, forge, or shelter heat source affecting nearby entities.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct HeatSource {
    /// Peak temperature contribution in °C at distance `0.0`.
    pub heat_delta_c: f32,
    /// Maximum effective falloff radius in meters.
    pub radius_m: f32,
    /// Current distance from the evaluated entity in meters.
    pub distance_m: f32,
}

impl HeatSource {
    /// Create a fire/heater source at a given distance.
    #[inline]
    #[must_use]
    pub const fn new(heat_delta_c: f32, radius_m: f32, distance_m: f32) -> Self {
        Self {
            heat_delta_c,
            radius_m,
            distance_m,
        }
    }

    /// Distance-attenuated thermal contribution in °C.
    #[inline]
    #[must_use]
    pub fn contribution_c(&self) -> f32 {
        if self.radius_m <= 0.0 || self.distance_m > self.radius_m {
            return 0.0;
        }
        let falloff = (1.0 - self.distance_m.max(0.0) / self.radius_m).clamp(0.0, 1.0);
        self.heat_delta_c * falloff
    }
}

/// Per-entity thermal and wetness state coupled to `WeatherAndTimeWorld` and `vitals`.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlayerWeatherState {
    /// Whether the entity is under a roof/shelter (blocks rain wetness & insulates cold).
    pub is_sheltered: bool,
    /// Whether the entity currently has `State Effect.Wet`.
    pub is_wet: bool,
    /// Remaining `State Effect.Damp` timer in seconds (`10.0 s` after exiting `Wet`).
    pub damp_remaining_s: f32,
    /// Whether `State Effect.On Fire` is active.
    pub on_fire: bool,
    /// Current `Attribute.Persistent.Survival.Chill Temperature Penalty` (base `20.0`).
    pub chill_temperature_penalty: f32,
    /// Current fire penalty (`900.0` when `on_fire`, else `0.0`).
    pub on_fire_penalty: f32,
    /// Last sampled effective environmental temperature in °C.
    pub effective_temp_c: f32,
    /// Last sampled MST temperature band.
    pub temperature_band: TemperatureBand,
}

impl Default for PlayerWeatherState {
    fn default() -> Self {
        Self {
            is_sheltered: false,
            is_wet: false,
            damp_remaining_s: 0.0,
            on_fire: false,
            chill_temperature_penalty: CHILL_TEMPERATURE_PENALTY,
            on_fire_penalty: 0.0,
            effective_temp_c: BASE_AMBIENT_TEMP_C,
            temperature_band: TemperatureBand::Neutral,
        }
    }
}

impl PlayerWeatherState {
    /// Whether `State Effect.Damp` is currently active.
    #[inline]
    #[must_use]
    pub fn is_damp(&self) -> bool {
        !self.is_wet && self.damp_remaining_s > 0.0
    }

    /// Recompute chill penalty from `Wet`, `Damp`, and `OnFire` modifiers.
    #[inline]
    pub fn recompute_penalties(&mut self) {
        self.on_fire_penalty = if self.on_fire { ON_FIRE_PENALTY } else { 0.0 };
        let wet_mod = if self.is_wet || self.is_damp() {
            WET_CHILL_PENALTY_DELTA
        } else {
            0.0
        };
        self.chill_temperature_penalty = CHILL_TEMPERATURE_PENALTY + wet_mod + self.on_fire_penalty;
    }

    /// Update wetness, damp transition, penalties, and temperature band against the world.
    pub fn update(
        &mut self,
        world: &WeatherAndTimeWorld,
        altitude_m: f32,
        heat_sources: &[HeatSource],
        dt_s: f32,
    ) -> TemperatureBand {
        let was_wet = self.is_wet;
        if self.on_fire {
            // `DT_Attribute_State_Effects::OnFire` removes `State Effect.Wet`.
            self.is_wet = false;
            self.damp_remaining_s = 0.0;
        } else if world.weather.causes_wetness() && !self.is_sheltered {
            self.is_wet = true;
            self.damp_remaining_s = 0.0;
        } else {
            self.is_wet = false;
            if was_wet {
                self.damp_remaining_s = DAMP_DURATION_SECONDS;
            } else if self.damp_remaining_s > 0.0 && dt_s > 0.0 {
                self.damp_remaining_s = (self.damp_remaining_s - dt_s).max(0.0);
            }
        }

        self.recompute_penalties();
        let mut eff = world.effective_temperature_c(altitude_m, heat_sources, self.is_sheltered);
        if self.is_wet && !self.on_fire {
            eff += WET_CHILL_PENALTY_DELTA;
        }
        self.effective_temp_c = eff;
        self.temperature_band = TemperatureBand::from_celsius(eff);
        self.temperature_band
    }
}

/// Optional ECS marker component storing an entity's weather/thermal exposure state.
#[derive(Component, Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WeatherExposure {
    /// Entity altitude in meters above sea level (`-0.0065 °C/m` lapse rate).
    pub altitude_m: f32,
    /// Computed thermal & wetness state.
    pub state: PlayerWeatherState,
}

/// Events emitted by a single [`WeatherAndTimeWorld::step`] call.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WeatherStepEvents {
    /// Number of full `360 s` day cycles completed during this step.
    pub days_advanced: u32,
    /// New season if the season rolled over on this step.
    pub season_changed: Option<Season>,
    /// New weather if a weather transition occurred on this step.
    pub weather_changed: Option<WeatherKind>,
    /// New time-of-day phase if the phase boundary was crossed on this step.
    pub phase_changed: Option<TimeOfDayPhase>,
}

/// Authoritative world weather, `BP_Sun` time-of-day, and season state (`Resource`).
#[derive(Resource, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WeatherAndTimeWorld {
    /// Active world weather.
    pub weather: WeatherKind,
    /// Current season.
    pub season: Season,
    /// Current position on the `360.0 s` `BP_Sun` loop (`[0.0, 360.0)`).
    pub cycle_time_s: f32,
    /// Cycle speed multiplier from `DA_GameMode_Defaults_Survival` (`0.25..=4.0`).
    pub cycle_speed: f32,
    /// Total elapsed day cycles since world creation.
    pub day_count: u32,
    /// Number of days per season before advancing [`Season`].
    pub days_per_season: u32,
    /// Seconds remaining until the next weather transition.
    pub weather_timer_s: f32,
    /// Min/max duration in seconds for randomly scheduled weather windows.
    pub weather_duration_range_s: (f32, f32),
    /// Deterministic FIFO queue of upcoming `(WeatherKind, duration_s)` transitions.
    pub scheduled_queue: VecDeque<(WeatherKind, f32)>,
    /// Manual weather lock set by `/weather` or admin override.
    pub manual_override: Option<WeatherKind>,
    /// Deterministic PRNG for procedural seasonal weather rolls.
    pub rng: DeterministicRng,
    /// Count of weather transitions performed.
    pub transition_count: u64,
}

impl Default for WeatherAndTimeWorld {
    fn default() -> Self {
        Self::new(0x4D53_5457_4541_5448)
    }
}

impl WeatherAndTimeWorld {
    /// Create a new deterministic [`WeatherAndTimeWorld`] starting at `Dawn` (`0.0 s`),
    /// `Spring`, `Clear`, `cycle_speed = 1.0`.
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self {
            weather: WeatherKind::Clear,
            season: Season::Spring,
            cycle_time_s: 0.0,
            cycle_speed: DEFAULT_CYCLE_SPEED,
            day_count: 0,
            days_per_season: 7,
            weather_timer_s: 120.0,
            weather_duration_range_s: (60.0, 180.0),
            scheduled_queue: VecDeque::new(),
            manual_override: None,
            rng: DeterministicRng::new(seed),
            transition_count: 0,
        }
    }

    /// Set `cycle_speed`, clamped to `[0.25, 4.0]`.
    #[inline]
    pub fn set_cycle_speed(&mut self, speed: f32) {
        if speed.is_finite() {
            self.cycle_speed = speed.clamp(MIN_CYCLE_SPEED, MAX_CYCLE_SPEED);
        }
    }

    /// Set `cycle_time_s` wrapped onto `[0.0, 360.0)`.
    #[inline]
    pub fn set_cycle_time(&mut self, cycle_time_s: f32) {
        if cycle_time_s.is_finite() {
            self.cycle_time_s = cycle_time_s.rem_euclid(BASE_CYCLE_SECONDS);
        }
    }

    /// Jump to the start of a named [`TimeOfDayPhase`].
    #[inline]
    pub fn set_time_of_day(&mut self, phase: TimeOfDayPhase) {
        self.cycle_time_s = phase.default_cycle_time_s();
    }

    /// Normalized position in the `360 s` day/night cycle (`[0.0, 1.0)`).
    #[inline]
    #[must_use]
    pub fn normalized_cycle_time(&self) -> f32 {
        self.cycle_time_s / BASE_CYCLE_SECONDS
    }

    /// Current asymmetric [`TimeOfDayPhase`] on the `360.0 s` `BP_Sun` loop.
    #[inline]
    #[must_use]
    pub fn time_of_day_phase(&self) -> TimeOfDayPhase {
        let t = self.cycle_time_s.rem_euclid(BASE_CYCLE_SECONDS);
        if t < TWILIGHT_TRANSITION_SECONDS {
            TimeOfDayPhase::Dawn
        } else if t < SUNLIT_DURATION_SECONDS * 0.5 {
            TimeOfDayPhase::Morning
        } else if t < SUNLIT_DURATION_SECONDS - TWILIGHT_TRANSITION_SECONDS {
            TimeOfDayPhase::Afternoon
        } else if t < SUNLIT_DURATION_SECONDS {
            TimeOfDayPhase::Dusk
        } else {
            TimeOfDayPhase::Night
        }
    }

    /// Whether the sun is above the horizon (`75%` sunlit day `[0.0, 270.0)` s).
    #[inline]
    #[must_use]
    pub fn sun_is_up(&self) -> bool {
        self.cycle_time_s.rem_euclid(BASE_CYCLE_SECONDS) < SUNLIT_DURATION_SECONDS
    }

    /// Current `BP_Sun` directional light intensity (`0.0..=5.0`), blending smoothly
    /// across the `30 s` Dawn and Dusk skylight transitions.
    #[must_use]
    pub fn sun_intensity(&self) -> f32 {
        let t = self.cycle_time_s.rem_euclid(BASE_CYCLE_SECONDS);
        if t < TWILIGHT_TRANSITION_SECONDS {
            SUN_MAX_INTENSITY * (t / TWILIGHT_TRANSITION_SECONDS)
        } else if t < SUNLIT_DURATION_SECONDS - TWILIGHT_TRANSITION_SECONDS {
            SUN_MAX_INTENSITY
        } else if t < SUNLIT_DURATION_SECONDS {
            let dusk_elapsed = t - (SUNLIT_DURATION_SECONDS - TWILIGHT_TRANSITION_SECONDS);
            SUN_MAX_INTENSITY * (1.0 - dusk_elapsed / TWILIGHT_TRANSITION_SECONDS)
        } else {
            0.0
        }
    }

    /// Current moonlight intensity (`0.0..=0.75`), blending across the `30 s` Dawn and Dusk
    /// skylight transitions.
    #[must_use]
    pub fn moon_intensity(&self) -> f32 {
        let t = self.cycle_time_s.rem_euclid(BASE_CYCLE_SECONDS);
        if t < TWILIGHT_TRANSITION_SECONDS {
            MOON_MAX_INTENSITY * (1.0 - t / TWILIGHT_TRANSITION_SECONDS)
        } else if t < SUNLIT_DURATION_SECONDS - TWILIGHT_TRANSITION_SECONDS {
            0.0
        } else if t < SUNLIT_DURATION_SECONDS {
            let dusk_elapsed = t - (SUNLIT_DURATION_SECONDS - TWILIGHT_TRANSITION_SECONDS);
            MOON_MAX_INTENSITY * (dusk_elapsed / TWILIGHT_TRANSITION_SECONDS)
        } else {
            MOON_MAX_INTENSITY
        }
    }

    /// Rain watering rate for uncovered plots (`Rain = 2.5/s`, `Storm = 5.0/s`, else `0.0`).
    #[inline]
    #[must_use]
    pub const fn rain_watering_rate(&self) -> f32 {
        self.weather.rain_watering_rate()
    }

    /// Whether uncovered fuel stations (`Campfire`, `Cooking_Pot`, `Forge`, `Smelter`)
    /// are extinguished by the current weather (`Rain | Storm`).
    #[inline]
    #[must_use]
    pub const fn extinguishes_uncovered_fuel(&self) -> bool {
        self.weather.extinguishes_uncovered_fuel()
    }

    /// Enqueue a deterministic weather transition `(kind, duration_s)` in FIFO order.
    pub fn schedule_weather(&mut self, kind: WeatherKind, duration_s: f32) {
        let dur = duration_s.max(1.0);
        self.scheduled_queue.push_back((kind, dur));
    }

    /// Immediately apply a weather state and hold it for `duration_s` before resuming transitions.
    pub fn start_weather(&mut self, kind: WeatherKind, duration_s: f32) {
        if self.weather != kind {
            self.transition_count = self.transition_count.saturating_add(1);
        }
        self.weather = kind;
        self.weather_timer_s = duration_s.max(1.0);
    }

    /// Lock weather to a manual override (matching `/weather <kind>`).
    pub fn set_weather_override(&mut self, kind: WeatherKind) {
        if self.weather != kind {
            self.transition_count = self.transition_count.saturating_add(1);
        }
        self.manual_override = Some(kind);
        self.weather = kind;
    }

    /// Clear any manual `/weather` override and resume deterministic transitions.
    pub fn clear_weather_override(&mut self) {
        self.manual_override = None;
    }

    /// Handle chat/admin `/time <arg>` command (phase name or seconds in `0..360`).
    pub fn apply_time_command(&mut self, arg: &str) -> Result<(), MstError> {
        let trimmed = arg.trim();
        if let Some(phase) = TimeOfDayPhase::parse(trimmed) {
            self.set_time_of_day(phase);
            return Ok(());
        }
        if let Ok(seconds) = trimmed.parse::<f32>()
            && seconds.is_finite()
        {
            self.set_cycle_time(seconds);
            return Ok(());
        }
        Err(MstError::UnknownId {
            kind: "time_command",
            key: trimmed.to_string(),
        })
    }

    /// Handle chat/admin `/weather <arg>` command (`"auto"`/`"unlock"` or any [`WeatherKind`]).
    pub fn apply_weather_command(&mut self, arg: &str) -> Result<(), MstError> {
        let trimmed = arg.trim();
        if matches!(
            trimmed.to_ascii_lowercase().as_str(),
            "auto" | "dynamic" | "unlock" | "reset"
        ) {
            self.clear_weather_override();
            return Ok(());
        }
        let kind = WeatherKind::parse(trimmed).ok_or_else(|| MstError::UnknownId {
            kind: "weather",
            key: trimmed.to_string(),
        })?;
        self.set_weather_override(kind);
        Ok(())
    }

    /// Ambient temperature in °C before fire/shelter heat sources:
    /// `BASE_AMBIENT_TEMP_C (20.0) + season + time_of_day + weather + altitude_m * -0.0065`.
    #[must_use]
    pub fn ambient_temperature_c(&self, altitude_m: f32) -> f32 {
        BASE_AMBIENT_TEMP_C
            + self.season.temperature_offset_c()
            + self.time_of_day_phase().temperature_offset_c()
            + self.weather.temperature_offset_c()
            + altitude_m * ALTITUDE_LAPSE_RATE_C_PER_M
    }

    /// Effective temperature in °C factoring in shelter insulation and nearby [`HeatSource`]s.
    #[must_use]
    pub fn effective_temperature_c(
        &self,
        altitude_m: f32,
        heat_sources: &[HeatSource],
        sheltered: bool,
    ) -> f32 {
        let mut temp = self.ambient_temperature_c(altitude_m);
        if sheltered && temp < BASE_AMBIENT_TEMP_C {
            // Shelter blocks wind/precipitation chill and adds interior warmth without overheating.
            let weather_chill_recovery = -self.weather.temperature_offset_c().min(0.0) * 0.5;
            temp = (temp + SHELTER_INSULATION_BONUS_C + weather_chill_recovery)
                .min(BASE_AMBIENT_TEMP_C);
        }
        for src in heat_sources {
            temp += src.contribution_c();
        }
        temp
    }

    /// Advance the `BP_Sun` clock, seasons, and deterministic weather state machine by `dt_s`.
    pub fn step(&mut self, dt_s: f32) -> WeatherStepEvents {
        if dt_s <= 0.0 || !dt_s.is_finite() {
            return WeatherStepEvents::default();
        }

        let mut events = WeatherStepEvents::default();
        let prev_phase = self.time_of_day_phase();
        let prev_weather = self.weather;

        // 1. Advance BP_Sun loop (`360.0 s` * `cycle_speed`).
        let speed = self.cycle_speed.clamp(MIN_CYCLE_SPEED, MAX_CYCLE_SPEED);
        let total = self.cycle_time_s + dt_s * speed;
        let days_elapsed = (total / BASE_CYCLE_SECONDS).floor() as u32;
        self.cycle_time_s = total.rem_euclid(BASE_CYCLE_SECONDS);

        if days_elapsed > 0 {
            events.days_advanced = days_elapsed;
            let per_season = self.days_per_season.max(1);
            let prev_season_idx = self.day_count / per_season;
            self.day_count = self.day_count.saturating_add(days_elapsed);
            let next_season_idx = self.day_count / per_season;
            let season_steps = next_season_idx.saturating_sub(prev_season_idx);
            if season_steps > 0 {
                for _ in 0..(season_steps % 4) {
                    self.season = self.season.next();
                }
                events.season_changed = Some(self.season);
            }
        }

        let next_phase = self.time_of_day_phase();
        if next_phase != prev_phase {
            events.phase_changed = Some(next_phase);
        }

        // 2. Advance deterministic weather schedule unless manually overridden.
        if let Some(locked) = self.manual_override {
            self.weather = locked;
        } else {
            self.weather_timer_s -= dt_s;
            while self.weather_timer_s <= 0.0 {
                let (next_kind, dur) = if let Some((kind, dur)) = self.scheduled_queue.pop_front()
                {
                    (kind, dur.max(1.0))
                } else {
                    self.roll_next_weather()
                };
                if next_kind != self.weather {
                    self.transition_count = self.transition_count.saturating_add(1);
                }
                self.weather = next_kind;
                self.weather_timer_s += dur;
            }
        }

        if self.weather != prev_weather {
            events.weather_changed = Some(self.weather);
        }

        events
    }

    fn roll_next_weather(&mut self) -> (WeatherKind, f32) {
        let (min_d, max_d) = self.weather_duration_range_s;
        let lo = min_d.max(1.0);
        let hi = max_d.max(lo);
        let duration = self.rng.range_f32(lo, hi);

        let weights: [(WeatherKind, f32); 6] = match self.season {
            Season::Spring => [
                (WeatherKind::Clear, 40.0),
                (WeatherKind::Cloudy, 25.0),
                (WeatherKind::Rain, 20.0),
                (WeatherKind::Storm, 5.0),
                (WeatherKind::Snow, 0.0),
                (WeatherKind::Fog, 10.0),
            ],
            Season::Summer => [
                (WeatherKind::Clear, 50.0),
                (WeatherKind::Cloudy, 20.0),
                (WeatherKind::Rain, 15.0),
                (WeatherKind::Storm, 10.0),
                (WeatherKind::Snow, 0.0),
                (WeatherKind::Fog, 5.0),
            ],
            Season::Autumn => [
                (WeatherKind::Clear, 25.0),
                (WeatherKind::Cloudy, 30.0),
                (WeatherKind::Rain, 20.0),
                (WeatherKind::Storm, 10.0),
                (WeatherKind::Snow, 0.0),
                (WeatherKind::Fog, 15.0),
            ],
            Season::Winter => [
                (WeatherKind::Clear, 20.0),
                (WeatherKind::Cloudy, 25.0),
                (WeatherKind::Rain, 0.0),
                (WeatherKind::Storm, 5.0),
                (WeatherKind::Snow, 35.0),
                (WeatherKind::Fog, 15.0),
            ],
        };

        let total_w: f32 = weights.iter().map(|(_, w)| *w).sum();
        let mut pick = self.rng.range_f32(0.0, total_w);
        for (kind, w) in weights {
            if w <= 0.0 {
                continue;
            }
            if pick <= w {
                return (kind, duration);
            }
            pick -= w;
        }
        (WeatherKind::Clear, duration)
    }
}

/// ECS system updating all [`WeatherExposure`] components from [`WeatherAndTimeWorld`]
/// using [`crate::ids::SimTick::FIXED_DT`].
pub fn sync_weather_exposures(
    world: bevy_ecs::prelude::Res<WeatherAndTimeWorld>,
    mut query: Query<&mut WeatherExposure>,
) {
    let dt = crate::ids::SimTick::FIXED_DT;
    for mut exposure in &mut query {
        let alt = exposure.altitude_m;
        exposure.state.update(&world, alt, &[], dt);
    }
}

/// ECS system advancing [`WeatherAndTimeWorld`] by one fixed `60 Hz` tick.
pub fn tick_weather_and_time(mut world: ResMut<WeatherAndTimeWorld>) {
    world.step(crate::ids::SimTick::FIXED_DT);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn day_night_360s_wrap_and_speed_scaling_are_exact() {
        let mut w = WeatherAndTimeWorld::new(42);
        assert_eq!(w.cycle_time_s, 0.0);
        assert_eq!(w.time_of_day_phase(), TimeOfDayPhase::Dawn);
        assert!(w.sun_is_up());
        assert!((w.sun_intensity() - 0.0).abs() < 1e-4);
        assert!((w.moon_intensity() - MOON_MAX_INTENSITY).abs() < 1e-4);

        // Midway through 30 s Dawn transition
        w.step(15.0);
        assert_eq!(w.time_of_day_phase(), TimeOfDayPhase::Dawn);
        assert!((w.sun_intensity() - 2.5).abs() < 1e-3);
        assert!((w.moon_intensity() - 0.375).abs() < 1e-3);

        // Morning (30..135 s)
        w.step(30.0);
        assert_eq!(w.time_of_day_phase(), TimeOfDayPhase::Morning);
        assert!(w.sun_is_up());
        assert!((w.sun_intensity() - 5.0).abs() < 1e-4);
        assert!((w.moon_intensity() - 0.0).abs() < 1e-4);

        // Afternoon (135..240 s)
        w.step(120.0); // t = 165.0
        assert_eq!(w.time_of_day_phase(), TimeOfDayPhase::Afternoon);
        assert!(w.sun_is_up());

        // Dusk (240..270 s)
        w.step(90.0); // t = 255.0
        assert_eq!(w.time_of_day_phase(), TimeOfDayPhase::Dusk);
        assert!(w.sun_is_up());
        assert!((w.sun_intensity() - 2.5).abs() < 1e-3);
        assert!((w.moon_intensity() - 0.375).abs() < 1e-3);

        // Night (270..360 s = 25% of cycle)
        w.step(30.0); // t = 285.0
        assert_eq!(w.time_of_day_phase(), TimeOfDayPhase::Night);
        assert!(!w.sun_is_up());
        assert!((w.sun_intensity() - 0.0).abs() < 1e-4);
        assert!((w.moon_intensity() - 0.75).abs() < 1e-4);

        // Wrap across 360 s boundary
        let ev = w.step(75.0);
        assert_eq!(ev.days_advanced, 1);
        assert_eq!(w.day_count, 1);
        assert!((w.cycle_time_s - 0.0).abs() < 1e-4);

        // Speed scaling clamped to 0.25..=4.0
        w.set_cycle_speed(10.0);
        assert_eq!(w.cycle_speed, 4.0);
        let ev4 = w.step(90.0); // 90 * 4.0 = 360.0 s -> 1 full day
        assert_eq!(ev4.days_advanced, 1);

        w.set_cycle_speed(0.1);
        assert_eq!(w.cycle_speed, 0.25);
        let ev025 = w.step(360.0); // 360 * 0.25 = 90.0 s -> 0.25 day (ends Dawn+Morning = 90 s)
        assert_eq!(ev025.days_advanced, 0);
        assert!((w.cycle_time_s - 90.0).abs() < 1e-4);
    }

    #[test]
    fn rain_watering_and_fire_extinguishing_rules() {
        assert_eq!(WeatherKind::Clear.rain_watering_rate(), 0.0);
        assert_eq!(WeatherKind::Cloudy.rain_watering_rate(), 0.0);
        assert_eq!(WeatherKind::Snow.rain_watering_rate(), 0.0);
        assert_eq!(WeatherKind::Fog.rain_watering_rate(), 0.0);
        assert_eq!(WeatherKind::Rain.rain_watering_rate(), 2.5);
        assert_eq!(WeatherKind::Storm.rain_watering_rate(), 5.0);

        assert!(!WeatherKind::Clear.extinguishes_uncovered_fuel());
        assert!(!WeatherKind::Cloudy.extinguishes_uncovered_fuel());
        assert!(!WeatherKind::Snow.extinguishes_uncovered_fuel());
        assert!(!WeatherKind::Fog.extinguishes_uncovered_fuel());
        assert!(WeatherKind::Rain.extinguishes_uncovered_fuel());
        assert!(WeatherKind::Storm.extinguishes_uncovered_fuel());
    }

    #[test]
    fn exact_temperature_band_thresholds_and_exposure_coupling() {
        assert_eq!(classify_temperature(-2.0), TemperatureBand::VeryCold);
        assert_eq!(classify_temperature(-1.0), TemperatureBand::Cold);
        assert_eq!(classify_temperature(5.0), TemperatureBand::Cold);
        assert_eq!(classify_temperature(7.0), TemperatureBand::Neutral);
        assert_eq!(classify_temperature(20.0), TemperatureBand::Neutral);
        assert_eq!(classify_temperature(28.0), TemperatureBand::Neutral);
        assert_eq!(classify_temperature(30.0), TemperatureBand::Hot);
        assert_eq!(classify_temperature(35.0), TemperatureBand::Hot);
        assert_eq!(classify_temperature(38.0), TemperatureBand::VeryHot);

        // Ambient temperature components
        let mut w = WeatherAndTimeWorld::new(7);
        w.set_time_of_day(TimeOfDayPhase::Morning);
        assert!((w.ambient_temperature_c(0.0) - 20.0).abs() < 1e-4);

        // Weather offsets: Rain -4, Storm -7, Snow -18, Fog -2, Altitude -0.0065/m
        w.set_weather_override(WeatherKind::Rain);
        assert!((w.ambient_temperature_c(0.0) - 16.0).abs() < 1e-4);
        w.set_weather_override(WeatherKind::Storm);
        assert!((w.ambient_temperature_c(0.0) - 13.0).abs() < 1e-4);
        w.set_weather_override(WeatherKind::Snow);
        assert!((w.ambient_temperature_c(0.0) - 2.0).abs() < 1e-4);
        w.set_weather_override(WeatherKind::Fog);
        assert!((w.ambient_temperature_c(1000.0) - 11.5).abs() < 1e-4);

        // Player exposure: wetness during uncovered Rain, cleared into Damp (10 s) when sheltered,
        // and OnFire adds 900.0 penalty and clears Wet.
        w.set_weather_override(WeatherKind::Storm);
        let mut player = PlayerWeatherState::default();
        assert_eq!(player.chill_temperature_penalty, 20.0);

        player.update(&w, 0.0, &[], 1.0);
        assert!(player.is_wet);
        assert_eq!(player.chill_temperature_penalty, 15.0);

        // Near campfire (+22°C at 0 m inside 5 m radius) while sheltered
        player.is_sheltered = true;
        let fire = [HeatSource::new(22.0, 5.0, 0.0)];
        let band = player.update(&w, 0.0, &fire, 1.0);
        assert!(!player.is_wet);
        assert!(player.is_damp());
        assert_eq!(band, TemperatureBand::VeryHot);

        // Damp decays after 10 s
        player.update(&w, 0.0, &fire, 10.0);
        assert!(!player.is_damp());
        assert_eq!(player.chill_temperature_penalty, 20.0);

        // On fire penalty = 900.0
        player.on_fire = true;
        player.is_sheltered = false;
        player.update(&w, 0.0, &[], 0.1);
        assert!(!player.is_wet);
        assert_eq!(player.on_fire_penalty, 900.0);
        assert_eq!(player.chill_temperature_penalty, 920.0);
    }

    #[test]
    fn deterministic_weather_transitions_and_fishing_string_helpers() {
        let mut a = WeatherAndTimeWorld::new(999);
        let mut b = WeatherAndTimeWorld::new(999);

        a.schedule_weather(WeatherKind::Rain, 30.0);
        a.schedule_weather(WeatherKind::Storm, 45.0);
        b.schedule_weather(WeatherKind::Rain, 30.0);
        b.schedule_weather(WeatherKind::Storm, 45.0);

        // Step past initial 120 s window -> Rain
        a.step(125.0);
        b.step(125.0);
        assert_eq!(a.weather, WeatherKind::Rain);
        assert_eq!(a, b);

        // Step past 30 s Rain -> Storm
        a.step(30.0);
        b.step(30.0);
        assert_eq!(a.weather, WeatherKind::Storm);
        assert_eq!(a, b);

        // Step 10 random procedural windows -> identical lockstep state
        for _ in 0..20 {
            a.step(95.0);
            b.step(95.0);
            assert_eq!(a.weather, b.weather);
            assert_eq!(a.season, b.season);
            assert_eq!(a.transition_count, b.transition_count);
        }

        // Manual /time and /weather commands
        a.apply_time_command("Afternoon").unwrap();
        assert_eq!(a.time_of_day_phase(), TimeOfDayPhase::Afternoon);
        a.apply_weather_command("Thunderstorm").unwrap();
        assert_eq!(a.weather, WeatherKind::Storm);
        a.apply_weather_command("auto").unwrap();
        assert!(a.manual_override.is_none());

        // DT_FishingWaters string compatibility
        assert!(WeatherKind::Cloudy.matches_fishing_tag("PartlyCloudy"));
        assert!(WeatherKind::Rain.matches_fishing_tag("LightRain"));
        assert!(WeatherKind::Storm.matches_fishing_tag("Thunderstorm"));
        assert!(TimeOfDayPhase::Dusk.matches_fishing_tag("Evening"));
        assert_eq!(TimeOfDayPhase::Afternoon.fishing_water_tag(), "Afternoon");
        assert_eq!(Season::Summer.as_str(), "Summer");

        // Serialization round-trip
        let json = serde_json::to_string(&a).unwrap();
        let restored: WeatherAndTimeWorld = serde_json::from_str(&json).unwrap();
        assert_eq!(a, restored);
    }

    #[test]
    fn season_rollover_status_tags_and_ecs_systems_work() {
        let reg = crate::data::MstRegistry::builtin().expect("builtin registry");
        for band in [
            TemperatureBand::VeryCold,
            TemperatureBand::Cold,
            TemperatureBand::Neutral,
            TemperatureBand::Hot,
            TemperatureBand::VeryHot,
        ] {
            assert!(
                reg.status_id(band.status_effect_row()).is_some(),
                "missing status row {}",
                band.status_effect_row()
            );
            assert!(
                reg.status_by_tag.contains_key(band.status_effect_tag()),
                "missing status tag {}",
                band.status_effect_tag()
            );
        }

        // Season rollover after 7 days
        let mut world_res = WeatherAndTimeWorld::new(123);
        world_res.days_per_season = 2;
        assert_eq!(world_res.season, Season::Spring);
        let ev1 = world_res.step(BASE_CYCLE_SECONDS * 2.0);
        assert_eq!(ev1.days_advanced, 2);
        assert_eq!(ev1.season_changed, Some(Season::Summer));
        assert_eq!(world_res.season, Season::Summer);

        // Invalid commands return MstError::UnknownId
        assert!(world_res.apply_time_command("invalid_phase").is_err());
        assert!(world_res.apply_weather_command("acid_rain").is_err());

        // bevy_ecs integration
        use bevy_ecs::schedule::IntoScheduleConfigs;
        let mut ecs = bevy_ecs::world::World::new();
        world_res.set_weather_override(WeatherKind::Rain);
        ecs.insert_resource(world_res);
        let entity = ecs.spawn(WeatherExposure::default()).id();
        let mut sched = bevy_ecs::schedule::Schedule::default();
        sched.add_systems((tick_weather_and_time, sync_weather_exposures).chain());
        sched.run(&mut ecs);

        let exp = ecs.get::<WeatherExposure>(entity).unwrap();
        assert!(exp.state.is_wet);
        let w_after = ecs.resource::<WeatherAndTimeWorld>();
        assert!(w_after.cycle_time_s > 0.0);
    }
}
