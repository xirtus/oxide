// SPDX-License-Identifier: MPL-2.0
//! **MST Modular & Spline Building System + Tool Cabinets + Keypad Locks**
//! (`AC_CH_BuildingSystem_Base`, `BP_Buildable_Base`, `BP_Buildable_Spline_Base`,
//! `BP_Buildable_Cabinet`, `BP_Buildable_Lock_Keypad`, `DT_Buildables`).
//!
//! Pure-Rust, zero-unsafe, deterministic `bevy_ecs` simulation resource using interned
//! [`BuildableId`], [`ItemId`], [`PlayerId`], and [`PersistentActorId`] identifiers and Z-up meter
//! coordinates (`1.0 unit = 1.0 m = 100.0 UE cm`).

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::sync::OnceLock;

use bevy_ecs::prelude::Resource;
use bevy_math::Vec3;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::data::{
    BUILDABLES_JSON, BuildableBlueprintSockets, BuildableDef, BuildableTier, ItemQty, MstRegistry,
};
use crate::ids::{BuildableId, ItemId, MstError, PersistentActorId, PlayerId};

// ============================================================================
// Exact MST Building Constants (converted from UE cm to meters where spatial)
// ============================================================================

/// Maximum build ray-trace distance in meters (`1000 cm` in `AC_CH_BuildingSystem_Base`).
pub const TRACE_BUILD_DISTANCE_M: f32 = 10.0;
/// Ghost elevation step increment in meters (`5 cm` in `AC_CH_BuildingSystem_Base`).
pub const ELEVATION_STEP_M: f32 = 0.05;
/// Ghost free-rotation step increment in degrees (`5.0°` in `AC_CH_BuildingSystem_Base`).
pub const ROTATION_STEP_DEG: f32 = 5.0;
/// Surface slope angle at or above which placement is always illegal (`140.0°`).
pub const ILLEGAL_ANGLE_DEG: f32 = 140.0;
/// Default maximum acceptable slope angle in degrees (`25.0°`).
pub const DEFAULT_MAX_ANGLE_DEG: f32 = 25.0;
/// Downward corner trace depth for foundation air-extension calculation (`800 cm` = `8.0 m`).
pub const FOUNDATION_AIR_TRACE_DEPTH_M: f32 = 8.0;
/// Foundation extension height divisor in meters (`175 cm` = `1.75 m`).
pub const FOUNDATION_EXT_HEIGHT_M: f32 = 1.75;
/// Vertical offset magnitude per extension pillar in meters (`-200 cm` = `2.0 m`).
pub const FOUNDATION_EXT_STEP_M: f32 = 2.0;
/// Maximum allowed foundation extension height in meters (`10000 cm` = `100.0 m`).
pub const MAX_FOUNDATION_EXT_HEIGHT_M: f32 = 100.0;
/// Maximum foundation build height in meters (`500 cm` = `5.0 m`).
pub const MAX_BUILD_HEIGHT_M: f32 = 5.0;
/// Minimum spacing between adjacent spline wall control points in meters (`200 cm` = `2.0 m`).
pub const MIN_SPLINE_DIST_M: f32 = 2.0;
/// Spline rotation tangent extension / canonical section span in meters (`500 cm` = `5.0 m`).
pub const SPLINE_TANGENT_EXT_M: f32 = 5.0;
/// Tool Cabinet (`BP_Buildable_Cabinet`) authorization sphere radius in meters (`2000 cm` = `20.0 m`).
pub const CABINET_AUTH_RADIUS_M: f32 = 20.0;
/// Default keypad lock PIN (`"0000"` in `BP_Buildable_Lock_Keypad`).
pub const DEFAULT_LOCK_PIN: &str = "0000";
/// Hammer repair tick interval in seconds (`0.05 s`).
pub const HAMMER_REPAIR_INTERVAL_S: f32 = 0.05;
/// HP restored per hammer repair tick (`1.0`).
pub const HAMMER_REPAIR_STEP: f32 = 1.0;
/// Default resource refund fraction when demolishing a finished buildable (`0.75`).
pub const DEFAULT_FINISHED_REFURBISH: f32 = 0.75;
/// Default resource refund fraction when demolishing an unfinished ghost (`1.0`).
pub const DEFAULT_GHOST_REFURBISH: f32 = 1.0;
/// Chaos fracture debris destroy delay in seconds (`2.0 s`).
pub const CHAOS_FRACTURE_DELAY_S: f32 = 2.0;

/// Downward floating-check trace offset in meters (`-500 cm` = `5.0 m`).
pub const FLOATING_CHECK_DOWN_TRACE_M: f32 = 5.0;
/// Floating-check upward headroom offset in meters (`10 cm` = `0.10 m`).
pub const FLOATING_CHECK_HEADROOM_M: f32 = 0.10;
/// Damage dealt to attached child actors upon parent demolition/destruction (`100000.0`).
pub const DEMOLITION_ATTACHED_ACTOR_DAMAGE: f32 = 100_000.0;
/// Base actor destruction delay in seconds (`5.0 s`).
pub const DESTROY_DELAY_BASE_S: f32 = 5.0;
/// Look-at buildable HUD polling interval in seconds (`0.2 s`).
pub const LOOK_AT_BUILDABLE_INTERVAL_S: f32 = 0.2;
/// Repair animation loop delay in seconds (`1.0 s`).
pub const REPAIR_ANIMATION_LOOP_DELAY_S: f32 = 1.0;
/// Centimeters-to-meters conversion factor for UE SCS socket coordinates.
pub const CM_TO_M: f32 = 0.01;
/// Tolerance for floor contact overlap checks at/below preview base (`0.05 m`).
const FLOOR_CONTACT_EPSILON_M: f32 = 0.05;
/// World-space tolerance for detecting duplicate same-tag placements on adjacent edges (`0.25 m`).
const DUPLICATE_SNAP_EPSILON_M: f32 = 0.25;

// ============================================================================
// 17 SCS Snap Socket Tags & Blueprint Socket Registry
// ============================================================================

/// All `17` SCS `BoxComponent` `Accepted_Snapping_Tags` extracted from `BP_Buildable_*`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[repr(u8)]
pub enum SnapTag {
    Foundation = 0,
    FoundationTriangle = 1,
    Wall = 2,
    WallSlope = 3,
    Ceiling = 4,
    CeilingTriangle = 5,
    Door = 6,
    DoorGate = 7,
    Window = 8,
    Ramp = 9,
    Stairs = 10,
    RoofSlope = 11,
    RoofSlopeHalf = 12,
    Lock = 13,
    PickableLock = 14,
    GrowingPlot = 15,
    Seed = 16,
}

impl SnapTag {
    /// All `17` canonical MST snap tags in bit order.
    pub const ALL: [Self; 17] = [
        Self::Foundation,
        Self::FoundationTriangle,
        Self::Wall,
        Self::WallSlope,
        Self::Ceiling,
        Self::CeilingTriangle,
        Self::Door,
        Self::DoorGate,
        Self::Window,
        Self::Ramp,
        Self::Stairs,
        Self::RoofSlope,
        Self::RoofSlopeHalf,
        Self::Lock,
        Self::PickableLock,
        Self::GrowingPlot,
        Self::Seed,
    ];

    /// Bit index (`0..17`).
    #[inline]
    #[must_use]
    pub const fn bit(self) -> u32 {
        1_u32 << (self as u8)
    }

    /// Exact UE SCS tag string for this snap tag.
    #[inline]
    #[must_use]
    pub const fn as_tag_str(self) -> &'static str {
        match self {
            Self::Foundation => "Foundation",
            Self::FoundationTriangle => "Foundation_Triangle",
            Self::Wall => "Wall",
            Self::WallSlope => "Wall_Slope",
            Self::Ceiling => "Ceiling",
            Self::CeilingTriangle => "Ceiling_Triangle",
            Self::Door => "Door",
            Self::DoorGate => "Door_Gate",
            Self::Window => "Window",
            Self::Ramp => "Ramp",
            Self::Stairs => "Stairs",
            Self::RoofSlope => "Roof_Slope",
            Self::RoofSlopeHalf => "Roof_Slope_Half",
            Self::Lock => "Lock",
            Self::PickableLock => "PickableLock",
            Self::GrowingPlot => "Growing_Plot",
            Self::Seed => "Seed",
        }
    }

    /// Parse either an SCS `ComponentTags` string (`"Foundation_Triangle"`, `"Wall_Slope"`, ...)
    /// or a `DT_Buildables::BuildableType` string (`"Foundation Triangle"`, `"Roof Sloped Half "`, ...).
    #[must_use]
    pub fn from_tag_str(raw: &str) -> Option<Self> {
        let s = raw.trim();
        match s {
            "Foundation" => Some(Self::Foundation),
            "Foundation_Triangle" | "Foundation Triangle" => Some(Self::FoundationTriangle),
            "Wall" | "Wall Doorframe" | "Wall Windowframe" | "Railing" => Some(Self::Wall),
            "Wall_Slope" | "Wall Sloped Left" | "Wall Sloped Right" => Some(Self::WallSlope),
            "Ceiling" => Some(Self::Ceiling),
            "Ceiling_Triangle" | "Ceiling Triangle" => Some(Self::CeilingTriangle),
            "Door" => Some(Self::Door),
            "Door_Gate" | "Defence Gate Door" => Some(Self::DoorGate),
            "Window" => Some(Self::Window),
            "Ramp" | "Stairs Ramp" => Some(Self::Ramp),
            "Stairs" | "Stairs Corner" | "Stairs Spiral" | "Stairs Sprial" => Some(Self::Stairs),
            "Roof_Slope" | "Roof Sloped" => Some(Self::RoofSlope),
            "Roof_Slope_Half" | "Roof Sloped Half" => Some(Self::RoofSlopeHalf),
            "Lock" | "Defence Lock" => Some(Self::Lock),
            "PickableLock" => Some(Self::PickableLock),
            "Growing_Plot" | "Growing Plot" => Some(Self::GrowingPlot),
            "Seed" => Some(Self::Seed),
            _ => None,
        }
    }
}

/// Bitflag mask over [`SnapTag`] for O(1) zero-allocation snap compatibility checks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[repr(transparent)]
pub struct SnapTagMask(pub u32);

impl SnapTagMask {
    /// Empty mask.
    pub const EMPTY: Self = Self(0);

    /// Construct a mask containing a single [`SnapTag`].
    #[inline]
    #[must_use]
    pub const fn from_tag(tag: SnapTag) -> Self {
        Self(tag.bit())
    }

    /// Return a mask with `tag` added.
    #[inline]
    #[must_use]
    pub const fn with(self, tag: SnapTag) -> Self {
        Self(self.0 | tag.bit())
    }

    /// Union of two masks.
    #[inline]
    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    /// Check whether `tag` is present.
    #[inline]
    #[must_use]
    pub const fn contains(self, tag: SnapTag) -> bool {
        (self.0 & tag.bit()) != 0
    }

    /// Check whether two masks share at least one [`SnapTag`].
    #[inline]
    #[must_use]
    pub const fn intersects(self, other: Self) -> bool {
        (self.0 & other.0) != 0
    }

    /// Whether no tags are set.
    #[inline]
    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Number of set tags.
    #[inline]
    #[must_use]
    pub const fn count(self) -> u32 {
        self.0.count_ones()
    }

    /// Iterate all [`SnapTag`]s present in this mask.
    pub fn iter(self) -> impl Iterator<Item = SnapTag> {
        SnapTag::ALL.into_iter().filter(move |&t| self.contains(t))
    }
}

/// One SCS snap socket loaded from `MstRegistry::buildable_sockets` (converted to meters).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SnapSocket {
    /// Socket index within the blueprint's socket list.
    pub index: usize,
    /// Original SCS component name (e.g. `"Wall1_GEN_VARIABLE"`).
    pub component_name: String,
    /// Accepted modular snap tags on this socket.
    pub accepted_tags: SnapTagMask,
    /// Local position offset in meters (Z-up, converted from UE cm).
    pub local_offset_m: Vec3,
    /// Local rotation in degrees `[pitch, yaw, roll]`.
    pub local_rotation_deg: [f32; 3],
    /// Socket box half-extent in meters (converted from UE cm).
    pub box_extent_m: Vec3,
}

/// Resolved SCS socket layout for one `BP_Buildable_*` blueprint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct BlueprintSockets {
    pub blueprint_name: String,
    pub dt_row: Option<String>,
    pub own_snap_tag: Option<SnapTag>,
    pub sockets: Vec<SnapSocket>,
}

/// Complete resolved specification for a buildable row combining `MstRegistry::buildables`
/// with exact UE 5.9 `DT_Buildables` metadata from `BUILDABLES_JSON`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ResolvedBuildable {
    pub id: BuildableId,
    pub row_name: String,
    pub actor_class: Option<String>,
    pub tier: BuildableTier,
    pub own_snap_tags: SnapTagMask,
    pub blueprint_name: Option<String>,
    pub sockets: Vec<SnapSocket>,
    pub max_hp: f32,
    pub build_costs: Vec<ItemQty>,
    pub can_be_upgraded: bool,
    pub upgrade_target_row: Option<String>,
    pub min_angle_deg: f32,
    pub max_angle_deg: f32,
    pub max_build_height_m: f32,
    pub add_extensions_in_air: bool,
    pub is_spline: bool,
    pub snap_only: bool,
    pub can_rotate_while_snapped: bool,
    pub rotation_step_deg: f32,
    pub can_be_repaired: bool,
    pub can_refurbish_finished: bool,
    pub can_refurbish_ghost: bool,
    pub finished_refurbish_rate: f32,
    pub ghost_refurbish_rate: f32,
    pub avoid_adding_as_child: bool,
    pub can_place_on_foundations_and_ceilings: bool,
    pub align_to_normal: bool,
    pub uses_direct_placement: bool,
    pub dont_save: bool,
    pub is_cabinet: bool,
    pub is_lock: bool,
}

// ============================================================================
// Cached Built-In JSON Metadata Supplement
// ============================================================================

#[derive(Clone, Debug)]
struct BuiltinRowMeta {
    buildable_type: Option<String>,
    max_hp: Option<f32>,
    required_resources: Vec<(String, u32)>,
    can_be_upgraded: bool,
    upgrade_target_row: Option<String>,
    min_angle_deg: f32,
    max_angle_deg: f32,
    snap_only: bool,
    can_rotate_while_snapped: bool,
    rotation_step_deg: f32,
    can_be_repaired: bool,
    can_refurbish_finished: bool,
    can_refurbish_ghost: bool,
    avoid_adding_as_child: bool,
    can_place_on_foundations_and_ceilings: bool,
    align_to_normal: bool,
    uses_direct_placement: bool,
    dont_save: bool,
    is_spline: bool,
}

#[derive(Debug)]
struct BuiltinBuildableMeta {
    rows: HashMap<String, BuiltinRowMeta>,
    socket_rotations: HashMap<String, Vec<[f32; 3]>>,
}

static BUILTIN_META: OnceLock<BuiltinBuildableMeta> = OnceLock::new();

fn builtin_meta() -> &'static BuiltinBuildableMeta {
    BUILTIN_META.get_or_init(parse_builtin_meta)
}

fn parse_builtin_meta() -> BuiltinBuildableMeta {
    let mut rows = HashMap::new();
    let mut socket_rotations = HashMap::new();

    if let Ok(root) = serde_json::from_str::<Value>(BUILDABLES_JSON) {
        if let Some(rmap) = root.get("rows").and_then(Value::as_object) {
            for (row_name, row) in rmap {
                let buildable_type = row
                    .get("BuildableType")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let max_hp = row
                    .get("MaximumDurability")
                    .and_then(Value::as_f64)
                    .map(|v| v as f32);
                let mut required_resources = Vec::new();
                if let Some(arr) = row
                    .get("RequiredResourcestoBuild")
                    .and_then(Value::as_array)
                {
                    for entry in arr {
                        let amount = entry
                            .get("Amount")
                            .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
                            .unwrap_or(1) as u32;
                        if let Some(item_row) = entry
                            .get("RowHandle")
                            .and_then(|r| r.get("RowName"))
                            .and_then(Value::as_str)
                        {
                            required_resources.push((item_row.to_string(), amount));
                        }
                    }
                }
                let can_be_upgraded = row
                    .get("CanbeUpgraded")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let upgrade_target_row = if can_be_upgraded {
                    row.get("Upgradetothisbuilding")
                        .and_then(|u| u.get("RowName"))
                        .and_then(Value::as_str)
                        .map(str::to_string)
                        .filter(|s| !s.is_empty() && s != "None")
                } else {
                    None
                };
                let min_angle_deg = row
                    .get("Minimumacceptableangle")
                    .and_then(Value::as_f64)
                    .map(|v| v as f32)
                    .unwrap_or(0.0);
                let max_angle_deg = row
                    .get("Maximumacceptableangle")
                    .and_then(Value::as_f64)
                    .map(|v| v as f32)
                    .unwrap_or(DEFAULT_MAX_ANGLE_DEG);
                let snap_only = row
                    .get("CanonlybebuildatSnappingPoint")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let can_rotate_while_snapped = row
                    .get("Canberotatedwhilesnapped")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let rotation_step_deg = row
                    .get("RotationStepSizewhenSnapped")
                    .and_then(Value::as_f64)
                    .map(|v| v as f32)
                    .unwrap_or(ROTATION_STEP_DEG);
                let can_be_repaired = row
                    .get("CanbeRepaired")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let can_refurbish_finished = row
                    .get("FinishedbuildcanbeRefurbished")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let can_refurbish_ghost = row
                    .get("GhostBuildCanbeRefurbished")
                    .and_then(Value::as_bool)
                    .unwrap_or(true);
                let avoid_adding_as_child = row
                    .get("AvoidAddingasChildtootherbuildings")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let can_place_on_foundations_and_ceilings = row
                    .get("Canbeplacedonfoundationsandceilings")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let align_to_normal = row
                    .get("AllignBuildabletonormal")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let uses_direct_placement = row
                    .get("UsesDirectplacementmode")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let dont_save = row
                    .get("DontSaveinBuildingsave")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let is_spline = row
                    .get("IsaSplineBuilding")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);

                rows.insert(
                    row_name.clone(),
                    BuiltinRowMeta {
                        buildable_type,
                        max_hp,
                        required_resources,
                        can_be_upgraded: can_be_upgraded && upgrade_target_row.is_some(),
                        upgrade_target_row,
                        min_angle_deg,
                        max_angle_deg,
                        snap_only,
                        can_rotate_while_snapped,
                        rotation_step_deg,
                        can_be_repaired,
                        can_refurbish_finished,
                        can_refurbish_ghost,
                        avoid_adding_as_child,
                        can_place_on_foundations_and_ceilings,
                        align_to_normal,
                        uses_direct_placement,
                        dont_save,
                        is_spline,
                    },
                );
            }
        }

        if let Some(sarr) = root.get("sockets").and_then(Value::as_array) {
            for entry in sarr {
                let bp = entry
                    .get("asset_path")
                    .and_then(Value::as_str)
                    .map(|p| {
                        p.rsplit('/')
                            .next()
                            .unwrap_or(p)
                            .trim_end_matches(".uasset")
                            .to_string()
                    })
                    .unwrap_or_default();
                let mut rots = Vec::new();
                if let Some(boxes) = entry.get("snap_socket_boxes").and_then(Value::as_array) {
                    for b in boxes {
                        let rot = b
                            .get("relative_rotation")
                            .and_then(Value::as_array)
                            .filter(|a| a.len() >= 3)
                            .map(|a| {
                                [
                                    a[0].as_f64().unwrap_or(0.0) as f32,
                                    a[1].as_f64().unwrap_or(0.0) as f32,
                                    a[2].as_f64().unwrap_or(0.0) as f32,
                                ]
                            })
                            .unwrap_or([0.0; 3]);
                        rots.push(rot);
                    }
                }
                socket_rotations.insert(bp, rots);
            }
        }
    }

    BuiltinBuildableMeta {
        rows,
        socket_rotations,
    }
}

fn convert_bp_sockets(
    bp: &BuildableBlueprintSockets,
    rotations: Option<&Vec<[f32; 3]>>,
) -> BlueprintSockets {
    let sockets = bp
        .sockets
        .iter()
        .enumerate()
        .map(|(index, s)| {
            let mut accepted_tags = SnapTagMask::EMPTY;
            for tag_str in &s.snap_tags {
                if let Some(tag) = SnapTag::from_tag_str(tag_str) {
                    accepted_tags = accepted_tags.with(tag);
                }
            }
            let local_rotation_deg = rotations
                .and_then(|r| r.get(index))
                .copied()
                .unwrap_or([0.0; 3]);
            SnapSocket {
                index,
                component_name: s.component_name.clone(),
                accepted_tags,
                local_offset_m: Vec3::new(
                    s.local_offset[0] * CM_TO_M,
                    s.local_offset[1] * CM_TO_M,
                    s.local_offset[2] * CM_TO_M,
                ),
                local_rotation_deg,
                box_extent_m: Vec3::new(
                    s.box_extent[0] * CM_TO_M,
                    s.box_extent[1] * CM_TO_M,
                    s.box_extent[2] * CM_TO_M,
                ),
            }
        })
        .collect();

    BlueprintSockets {
        blueprint_name: bp.blueprint_name.clone(),
        dt_row: bp.dt_row.clone(),
        own_snap_tag: bp
            .snap_tag_name
            .as_deref()
            .and_then(SnapTag::from_tag_str)
            .or_else(|| infer_inherited_bp_snap_tag(&bp.blueprint_name)),
        sockets,
    }
}

fn infer_inherited_bp_snap_tag(blueprint_name: &str) -> Option<SnapTag> {
    match blueprint_name {
        "BP_Buildable_Wall_Child_Doorframe" | "BP_Buildable_Wall_Child_Windowframe" => {
            Some(SnapTag::Wall)
        }
        "BP_Buildable_Wall_Sloped_Right" | "BP_Buildable_Wall_Sloped_Top_Both" => {
            Some(SnapTag::WallSlope)
        }
        "BP_Buildable_Growing_Plot_Medium" | "BP_Buildable_Growing_Plot_Large" => {
            Some(SnapTag::GrowingPlot)
        }
        "BP_Buildable_Lock_Keypad" => Some(SnapTag::Lock),
        _ => None,
    }
}

/// Load all `26` blueprint socket layouts from [`MstRegistry::buildable_sockets`].
#[must_use]
pub fn load_all_blueprint_sockets(reg: &MstRegistry) -> Vec<BlueprintSockets> {
    let meta = builtin_meta();
    reg.buildable_sockets
        .iter()
        .map(|bp| convert_bp_sockets(bp, meta.socket_rotations.get(&bp.blueprint_name)))
        .collect()
}

fn resolve_own_snap_tags(
    def: &BuildableDef,
    row_meta: Option<&BuiltinRowMeta>,
    bp_sockets: Option<&BuildableBlueprintSockets>,
) -> SnapTagMask {
    let mut mask = SnapTagMask::EMPTY;
    for tag in &def.snap_tags {
        if let Some(t) = SnapTag::from_tag_str(tag) {
            mask = mask.with(t);
        }
    }
    if !mask.is_empty() {
        return mask;
    }

    if let Some(btype) = row_meta.and_then(|m| m.buildable_type.as_deref())
        && let Some(t) = SnapTag::from_tag_str(btype)
    {
        mask = mask.with(t);
        if def.actor_class.as_deref() == Some("BP_Buildable_Wall_Sloped_Top_Both") {
            mask = mask.with(SnapTag::WallSlope);
        }
        return mask;
    }

    if let Some(bp) = bp_sockets {
        if let Some(t) = bp
            .snap_tag_name
            .as_deref()
            .and_then(SnapTag::from_tag_str)
            .or_else(|| infer_inherited_bp_snap_tag(&bp.blueprint_name))
        {
            mask = mask.with(t);
        }
    }

    if let Some(actor) = def.actor_class.as_deref() {
        if actor.starts_with("BP_Farming_") || def.row_name.ends_with("_Seed") {
            mask = mask.with(SnapTag::Seed);
        }
        if actor.starts_with("BP_Buildable_Growing_Plot_") {
            mask = mask.with(SnapTag::GrowingPlot);
        }
    }

    mask
}

/// Resolve a complete [`ResolvedBuildable`] from [`MstRegistry`] and embedded `BUILDABLES_JSON` metadata.
pub fn resolve_buildable(
    reg: &MstRegistry,
    id: BuildableId,
) -> Result<ResolvedBuildable, MstError> {
    let def = reg
        .buildable(id)
        .ok_or_else(|| MstError::UnknownId {
            kind: "buildable",
            key: id.0.to_string(),
        })?;
    let meta = builtin_meta();
    let row_meta = meta.rows.get(&def.row_name);

    let bp_def = def.actor_class.as_deref().and_then(|actor| {
        reg.buildable_sockets
            .iter()
            .find(|bp| bp.blueprint_name == actor)
    });
    let sockets = bp_def
        .map(|bp| {
            convert_bp_sockets(bp, meta.socket_rotations.get(&bp.blueprint_name)).sockets
        })
        .unwrap_or_default();

    let build_costs = if !def.build_costs.is_empty() {
        def.build_costs.clone()
    } else if let Some(rm) = row_meta {
        rm.required_resources
            .iter()
            .filter_map(|(item_row, amount)| {
                let item_id: ItemId = reg.item_id(item_row)?;
                Some(ItemQty {
                    item: item_id,
                    amount: *amount,
                })
            })
            .collect()
    } else {
        Vec::new()
    };

    let (can_be_upgraded, upgrade_target_row) =
        if def.can_be_upgraded && def.upgrade_target_row.is_some() {
            (true, def.upgrade_target_row.clone())
        } else if let Some(rm) = row_meta {
            (rm.can_be_upgraded, rm.upgrade_target_row.clone())
        } else {
            (false, None)
        };

    let max_hp = if def.build_costs.is_empty() {
        row_meta.and_then(|rm| rm.max_hp).unwrap_or(def.max_hp)
    } else {
        def.max_hp
    };

    let own_snap_tags = resolve_own_snap_tags(def, row_meta, bp_def);
    let max_build_height_m = if def.max_build_height > 0.0 {
        def.max_build_height * CM_TO_M
    } else if def.add_extensions_in_air {
        MAX_BUILD_HEIGHT_M
    } else {
        FLOATING_CHECK_DOWN_TRACE_M
    };

    let is_cabinet = def.row_name == "Cabinet_Wooden"
        || def.actor_class.as_deref() == Some("BP_Buildable_Cabinet");
    let is_lock = def.row_name == "Defence_Metal_Lock"
        || matches!(
            def.actor_class.as_deref(),
            Some("BP_Buildable_Lock" | "BP_Buildable_Lock_Keypad")
        );

    Ok(ResolvedBuildable {
        id,
        row_name: def.row_name.clone(),
        actor_class: def.actor_class.clone(),
        tier: def.tier,
        own_snap_tags,
        blueprint_name: bp_def.map(|bp| bp.blueprint_name.clone()),
        sockets,
        max_hp,
        build_costs,
        can_be_upgraded,
        upgrade_target_row,
        min_angle_deg: row_meta.map_or(0.0, |m| m.min_angle_deg),
        max_angle_deg: row_meta.map_or(def.max_angle_deg, |m| m.max_angle_deg),
        max_build_height_m,
        add_extensions_in_air: def.add_extensions_in_air,
        is_spline: def.is_spline || row_meta.is_some_and(|m| m.is_spline),
        snap_only: row_meta.is_some_and(|m| m.snap_only),
        can_rotate_while_snapped: row_meta.map_or(true, |m| m.can_rotate_while_snapped),
        rotation_step_deg: row_meta.map_or(ROTATION_STEP_DEG, |m| m.rotation_step_deg),
        can_be_repaired: row_meta.map_or(true, |m| m.can_be_repaired),
        can_refurbish_finished: row_meta.map_or(true, |m| m.can_refurbish_finished),
        can_refurbish_ghost: row_meta.map_or(true, |m| m.can_refurbish_ghost),
        finished_refurbish_rate: def.finished_refurbish_rate,
        ghost_refurbish_rate: def.ghost_refurbish_rate,
        avoid_adding_as_child: row_meta.is_some_and(|m| m.avoid_adding_as_child),
        can_place_on_foundations_and_ceilings: row_meta
            .is_some_and(|m| m.can_place_on_foundations_and_ceilings),
        align_to_normal: row_meta.is_some_and(|m| m.align_to_normal),
        uses_direct_placement: row_meta.is_some_and(|m| m.uses_direct_placement),
        dont_save: row_meta.is_some_and(|m| m.dont_save),
        is_cabinet,
        is_lock,
    })
}

// ============================================================================
// Pure Geometry, Extension, Slope, Overlap, and Floating Validators
// ============================================================================

/// Compute foundation air-extension pillar count and resource cost multiplier
/// from the 4 corner downward ground trace distances (in meters).
///
/// Uses `max_dist.min(100.0) / 1.75` and returns `(extension_count, extension_count + 1)`.
#[must_use]
pub fn compute_foundation_extensions(ground_distances_4_corners_m: [f32; 4]) -> (u32, u32) {
    let max_dist = ground_distances_4_corners_m
        .into_iter()
        .map(|d| if d.is_finite() { d.max(0.0) } else { 0.0 })
        .fold(0.0_f32, f32::max)
        .min(MAX_FOUNDATION_EXT_HEIGHT_M);
    let extensions = ((max_dist + 1e-5) / FOUNDATION_EXT_HEIGHT_M).floor() as u32;
    (extensions, extensions + 1)
}

/// Compute surface slope angle in degrees relative to Z-up (`Vec3::Z`).
#[inline]
#[must_use]
pub fn slope_angle_from_normal_deg(normal: Vec3) -> f32 {
    let n = normal.normalize_or_zero();
    if n.length_squared() <= f32::EPSILON {
        return ILLEGAL_ANGLE_DEG;
    }
    n.z.clamp(-1.0, 1.0).acos().to_degrees()
}

/// Validate surface slope against `ILLEGAL_ANGLE_DEG` (`140.0°`) and `[spec.min_angle_deg, spec.max_angle_deg]`.
pub fn validate_surface_slope(spec: &ResolvedBuildable, slope_deg: f32) -> Result<(), MstError> {
    if !slope_deg.is_finite() || slope_deg >= ILLEGAL_ANGLE_DEG {
        return Err(MstError::RuleViolation(format!(
            "Illegal surface slope {slope_deg:.2}° (>= {ILLEGAL_ANGLE_DEG:.1}°) for {}",
            spec.row_name
        )));
    }
    if slope_deg < spec.min_angle_deg || slope_deg > spec.max_angle_deg {
        return Err(MstError::RuleViolation(format!(
            "Surface slope {slope_deg:.2}° outside allowed range [{:.1}°, {:.1}°] for {}",
            spec.min_angle_deg, spec.max_angle_deg, spec.row_name
        )));
    }
    Ok(())
}

/// Validate MST floor-overlap policy: floor/ground contacts are permitted ONLY at or below
/// `preview_base_z` (within [`FLOOR_CONTACT_EPSILON_M`]). Any overlap extending above `preview_base_z`
/// is rejected.
pub fn validate_floor_overlap(
    preview_base_z: f32,
    contact_tops_z: &[f32],
) -> Result<(), MstError> {
    for &top_z in contact_tops_z {
        if top_z > preview_base_z + FLOOR_CONTACT_EPSILON_M {
            return Err(MstError::RuleViolation(format!(
                "Placement blocked by overlap above preview base ({top_z:.3} m > {preview_base_z:.3} m)"
            )));
        }
    }
    Ok(())
}

/// Validate the `5.0 m` (`FLOATING_CHECK_DOWN_TRACE_M`) downward floating check for free-placed
/// buildables (and `8.0 m` / `100.0 m` extension bounds for air-extending foundations).
pub fn validate_floating(
    spec: &ResolvedBuildable,
    ground_distance_m: Option<f32>,
    corner_distances_m: Option<[f32; 4]>,
) -> Result<(), MstError> {
    let Some(dist) = ground_distance_m else {
        return Err(MstError::RuleViolation(format!(
            "{} is floating: no ground support within {FLOATING_CHECK_DOWN_TRACE_M:.1} m",
            spec.row_name
        )));
    };
    if !dist.is_finite() || dist < 0.0 {
        return Err(MstError::RuleViolation(format!(
            "Invalid ground distance {dist} m for {}",
            spec.row_name
        )));
    }

    if spec.add_extensions_in_air {
        let max_corner = corner_distances_m
            .unwrap_or([dist; 4])
            .into_iter()
            .fold(0.0_f32, f32::max);
        let min_corner = corner_distances_m
            .unwrap_or([dist; 4])
            .into_iter()
            .fold(f32::INFINITY, f32::min);
        if dist > FOUNDATION_AIR_TRACE_DEPTH_M
            || min_corner > spec.max_build_height_m
            || max_corner > MAX_FOUNDATION_EXT_HEIGHT_M
        {
            return Err(MstError::RuleViolation(format!(
                "{} exceeds foundation build/extension height limits (center={dist:.2} m, max_corner={max_corner:.2} m)",
                spec.row_name
            )));
        }
    } else if dist > FLOATING_CHECK_DOWN_TRACE_M {
        return Err(MstError::RuleViolation(format!(
            "{} is floating ({dist:.2} m > {FLOATING_CHECK_DOWN_TRACE_M:.1} m downward trace)",
            spec.row_name
        )));
    }

    Ok(())
}

#[inline]
#[must_use]
fn rotate_z_deg(v: Vec3, yaw_deg: f32) -> Vec3 {
    let (sin_y, cos_y) = yaw_deg.to_radians().sin_cos();
    Vec3::new(v.x * cos_y - v.y * sin_y, v.x * sin_y + v.y * cos_y, v.z)
}

#[inline]
#[must_use]
fn normalize_yaw_deg(deg: f32) -> f32 {
    deg.rem_euclid(360.0)
}

// ============================================================================
// Persistent State Structs (Wave 3 GlobalSave Ready)
// ============================================================================

/// Keypad PIN lock attached to a door, gate, window, or storage container
/// (`BP_Buildable_Lock_Keypad`, decoupled from Guilds).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeypadLock {
    pub owner: PlayerId,
    pub pin: String,
    pub is_locked: bool,
    pub authorized_players: Vec<PlayerId>,
}

/// Authoritative placed structure / ghost / cabinet / spline instance.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlacedBuildable {
    pub id: PersistentActorId,
    pub buildable_id: BuildableId,
    pub pos: Vec3,
    pub yaw_deg: f32,
    pub owner: PlayerId,
    pub hp: f32,
    pub max_hp: f32,
    pub is_ghost: bool,
    pub fed_resources: Vec<ItemQty>,
    pub required_resources: Vec<ItemQty>,
    pub extensions: u32,
    pub spline_points: Vec<Vec3>,
    pub attached_lock: Option<KeypadLock>,
    pub is_cabinet: bool,
    pub authorized_builders: Vec<PlayerId>,
    pub door_open: bool,
    pub dirty: bool,
    #[serde(default)]
    pub parent_id: Option<PersistentActorId>,
    #[serde(default)]
    pub parent_socket: Option<usize>,
    #[serde(default)]
    pub children: Vec<PersistentActorId>,
    #[serde(default)]
    pub destructed: bool,
    #[serde(default)]
    pub repair_accum_s: f32,
    #[serde(default)]
    pub dont_save: bool,
}

/// Queued Chaos fracture debris pending despawn after [`CHAOS_FRACTURE_DELAY_S`] (`2.0 s`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FractureDebris {
    pub buildable_id: PersistentActorId,
    pub pos: Vec3,
    pub remaining_s: f32,
}

/// Input parameters for [`BuildingSystem::place_ghost`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlacementQuery {
    pub pos: Vec3,
    pub yaw_deg: f32,
    pub snap_target: Option<(PersistentActorId, usize)>,
    pub snap_override_disabled: bool,
    pub snapped_rotation_steps: i32,
    pub elevation_offset_m: f32,
    pub surface_angle_deg: Option<f32>,
    pub surface_normal: Option<Vec3>,
    pub ground_distance_m: Option<f32>,
    pub foundation_corner_distances_m: Option<[f32; 4]>,
    pub overlap_contacts_top_z: Vec<f32>,
    pub preview_base_z: Option<f32>,
    pub direct_placement: bool,
}

impl Default for PlacementQuery {
    fn default() -> Self {
        Self {
            pos: Vec3::ZERO,
            yaw_deg: 0.0,
            snap_target: None,
            snap_override_disabled: false,
            snapped_rotation_steps: 0,
            elevation_offset_m: 0.0,
            surface_angle_deg: Some(0.0),
            surface_normal: None,
            ground_distance_m: Some(0.0),
            foundation_corner_distances_m: None,
            overlap_contacts_top_z: Vec::new(),
            preview_base_z: None,
            direct_placement: false,
        }
    }
}

impl PlacementQuery {
    /// Free-placement query grounded at `pos`.
    #[must_use]
    pub fn at(pos: Vec3) -> Self {
        Self {
            pos,
            ..Self::default()
        }
    }

    /// Snapped placement query targeting `(parent_id, socket_index)`.
    #[must_use]
    pub fn snapped(parent_id: PersistentActorId, socket_index: usize) -> Self {
        Self {
            snap_target: Some((parent_id, socket_index)),
            ..Self::default()
        }
    }
}

/// Candidate SCS snap match returned by [`BuildingSystem::find_best_snap_socket`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SnapMatch {
    pub parent_id: PersistentActorId,
    pub socket_index: usize,
    pub world_pos: Vec3,
    pub world_yaw_deg: f32,
    pub distance_m: f32,
    pub matched_tags: SnapTagMask,
}

/// Client/builder preview state (`AC_CH_BuildingSystem_Base`) handling `5 cm` elevation,
/// `5°` rotation, `10 m` trace clamping, and spline control points.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct BuildPreviewState {
    pub active: bool,
    pub selected: Option<BuildableId>,
    pub elevation_offset_m: f32,
    pub yaw_deg: f32,
    pub snapped_rotation_steps: i32,
    pub snap_override_disabled: bool,
    pub spline_points: Vec<Vec3>,
}

impl BuildPreviewState {
    /// Raise ghost elevation by [`ELEVATION_STEP_M`] (`0.05 m`).
    pub fn elevate_up(&mut self) {
        self.elevation_offset_m += ELEVATION_STEP_M;
    }

    /// Lower ghost elevation by [`ELEVATION_STEP_M`] (`0.05 m`).
    pub fn elevate_down(&mut self) {
        self.elevation_offset_m -= ELEVATION_STEP_M;
    }

    /// Rotate ghost clockwise by [`ROTATION_STEP_DEG`] (`5.0°`) and advance snapped rotation step.
    pub fn rotate_up(&mut self) {
        self.yaw_deg = normalize_yaw_deg(self.yaw_deg + ROTATION_STEP_DEG);
        self.snapped_rotation_steps += 1;
    }

    /// Rotate ghost counter-clockwise by [`ROTATION_STEP_DEG`] (`5.0°`) and decrement snapped step.
    pub fn rotate_down(&mut self) {
        self.yaw_deg = normalize_yaw_deg(self.yaw_deg - ROTATION_STEP_DEG);
        self.snapped_rotation_steps -= 1;
    }

    /// Resolve a build ray endpoint clamped to [`TRACE_BUILD_DISTANCE_M`] (`10.0 m`).
    #[must_use]
    pub fn trace_build_point(
        ray_origin: Vec3,
        ray_dir: Vec3,
        hit_distance_m: Option<f32>,
    ) -> Option<Vec3> {
        let dir = ray_dir.normalize_or_zero();
        if dir.length_squared() <= f32::EPSILON {
            return None;
        }
        let dist = hit_distance_m?;
        if !dist.is_finite() || dist < 0.0 || dist > TRACE_BUILD_DISTANCE_M {
            return None;
        }
        Some(ray_origin + dir * dist)
    }
}

/// Outcome of feeding resources into a ghost buildable.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FeedResult {
    pub accepted: Vec<ItemQty>,
    pub remaining: Vec<ItemQty>,
    pub completed: bool,
}

/// Outcome of upgrading a finished modular buildable to the next tier.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct UpgradeResult {
    pub from_buildable: BuildableId,
    pub to_buildable: BuildableId,
    pub consumed_resources: Vec<ItemQty>,
    pub new_max_hp: f32,
}

/// Outcome of a hammer repair step.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RepairResult {
    pub ticks_applied: u32,
    pub hp_restored: f32,
    pub hp: f32,
    pub max_hp: f32,
}

/// Outcome of applying damage to a placed buildable.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DamageResult {
    pub remaining_hp: f32,
    pub destroyed: bool,
    pub cascaded_children: Vec<PersistentActorId>,
}

// ============================================================================
// BuildingSystem ECS Resource
// ============================================================================

/// Authoritative MST Building, Tool Cabinet, Spline Wall, and Keypad Lock world state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Resource)]
pub struct BuildingSystem {
    next_actor_id: u32,
    /// Keyed by `PersistentActorId.0` so `serde_json` map serialization stays 100% deterministic.
    buildables: BTreeMap<u32, PlacedBuildable>,
    pending_fractures: Vec<FractureDebris>,
}

impl Default for BuildingSystem {
    fn default() -> Self {
        Self::new()
    }
}

impl BuildingSystem {
    /// Create an empty [`BuildingSystem`] world.
    #[must_use]
    pub fn new() -> Self {
        Self {
            next_actor_id: 1,
            buildables: BTreeMap::new(),
            pending_fractures: Vec::new(),
        }
    }

    /// Lookup a placed buildable by [`PersistentActorId`].
    #[inline]
    #[must_use]
    pub fn get(&self, id: PersistentActorId) -> Option<&PlacedBuildable> {
        self.buildables.get(&id.0)
    }

    /// Iterate over all placed buildables in deterministic ID order.
    pub fn iter(&self) -> impl Iterator<Item = &PlacedBuildable> {
        self.buildables.values()
    }

    /// Number of non-destructed buildables currently standing in the world.
    #[must_use]
    pub fn active_count(&self) -> usize {
        self.buildables.values().filter(|b| !b.destructed).count()
    }

    /// Pending Chaos fracture debris queue.
    #[inline]
    #[must_use]
    pub fn pending_fractures(&self) -> &[FractureDebris] {
        &self.pending_fractures
    }

    /// Collect and clear dirty flags for delta replication.
    pub fn take_dirty_ids(&mut self) -> Vec<PersistentActorId> {
        let mut dirty = Vec::new();
        for b in self.buildables.values_mut() {
            if b.dirty {
                b.dirty = false;
                dirty.push(b.id);
            }
        }
        dirty
    }

    /// Find the nearest unoccupied compatible SCS snap socket on existing buildables.
    #[must_use]
    pub fn find_best_snap_socket(
        &self,
        reg: &MstRegistry,
        buildable_id: BuildableId,
        aim_pos: Vec3,
        max_radius_m: f32,
    ) -> Option<SnapMatch> {
        let Ok(spec) = resolve_buildable(reg, buildable_id) else {
            return None;
        };
        if spec.own_snap_tags.is_empty() {
            return None;
        }
        let max_r2 = max_radius_m.max(0.0).powi(2);
        let mut best: Option<SnapMatch> = None;

        for parent in self.buildables.values() {
            if parent.destructed {
                continue;
            }
            let Ok(parent_spec) = resolve_buildable(reg, parent.buildable_id) else {
                continue;
            };
            for socket in &parent_spec.sockets {
                if !socket.accepted_tags.intersects(spec.own_snap_tags) {
                    continue;
                }
                if self.is_socket_occupied(parent.id, socket.index) {
                    continue;
                }
                let world_pos = parent.pos + rotate_z_deg(socket.local_offset_m, parent.yaw_deg);
                if self.has_same_tag_overlap_at(reg, world_pos, spec.own_snap_tags) {
                    continue;
                }
                let d2 = world_pos.distance_squared(aim_pos);
                if d2 > max_r2 {
                    continue;
                }
                let dist = d2.sqrt();
                let replace = best
                    .as_ref()
                    .is_none_or(|cur| dist < cur.distance_m);
                if replace {
                    best = Some(SnapMatch {
                        parent_id: parent.id,
                        socket_index: socket.index,
                        world_pos,
                        world_yaw_deg: normalize_yaw_deg(
                            parent.yaw_deg + socket.local_rotation_deg[1],
                        ),
                        distance_m: dist,
                        matched_tags: SnapTagMask(
                            socket.accepted_tags.0 & spec.own_snap_tags.0,
                        ),
                    });
                }
            }
        }
        best
    }

    /// Place a modular/placeable ghost (or direct-placed finished buildable).
    pub fn place_ghost(
        &mut self,
        reg: &MstRegistry,
        player: PlayerId,
        buildable_id: BuildableId,
        query: PlacementQuery,
    ) -> Result<PersistentActorId, MstError> {
        let spec = resolve_buildable(reg, buildable_id)?;
        if spec.is_spline {
            return Err(MstError::RuleViolation(format!(
                "{} is a spline buildable; use place_spline_wall",
                spec.row_name
            )));
        }

        let (world_pos, world_yaw, parent_link) =
            self.resolve_placement_transform(reg, &spec, &query)?;

        if !self.is_player_authorized_to_build(player, world_pos) {
            return Err(MstError::Unauthorized(format!(
                "Player {} is not authorized by overlapping Tool Cabinet at {:?}",
                player.0, world_pos
            )));
        }

        // Surface slope check for free-placed buildables or explicit surface normal queries.
        if parent_link.is_none() || query.surface_normal.is_some() {
            let slope_deg = query
                .surface_normal
                .map(slope_angle_from_normal_deg)
                .unwrap_or_else(|| query.surface_angle_deg.unwrap_or(0.0));
            validate_surface_slope(&spec, slope_deg)?;
        }

        // Floor-overlap policy: allow contact only at/below preview base.
        let base_z = query.preview_base_z.unwrap_or(world_pos.z);
        validate_floor_overlap(base_z, &query.overlap_contacts_top_z)?;

        // Floating check (5.0 m downward trace) for unsnapped placements.
        if parent_link.is_none() {
            validate_floating(
                &spec,
                query.ground_distance_m,
                query.foundation_corner_distances_m,
            )?;
        }

        // Air-extension foundation pillars & resource multiplier.
        let (extensions, cost_mult) = if spec.add_extensions_in_air {
            let corners = query
                .foundation_corner_distances_m
                .unwrap_or([query.ground_distance_m.unwrap_or(0.0); 4]);
            compute_foundation_extensions(corners)
        } else {
            (0, 1)
        };

        let required_resources = scale_costs(&spec.build_costs, cost_mult);
        let direct = query.direct_placement || spec.uses_direct_placement;
        let is_ghost = !direct && !required_resources.is_empty();
        let fed_resources = if is_ghost {
            Vec::new()
        } else {
            required_resources.clone()
        };

        let id = self.alloc_id();
        let authorized_builders = if spec.is_cabinet {
            vec![player]
        } else {
            Vec::new()
        };

        let (parent_id, parent_socket) = match parent_link {
            Some((pid, sidx)) => (Some(pid), Some(sidx)),
            None => (None, None),
        };

        let placed = PlacedBuildable {
            id,
            buildable_id,
            pos: world_pos,
            yaw_deg: world_yaw,
            owner: player,
            hp: spec.max_hp,
            max_hp: spec.max_hp,
            is_ghost,
            fed_resources,
            required_resources,
            extensions,
            spline_points: Vec::new(),
            attached_lock: None,
            is_cabinet: spec.is_cabinet,
            authorized_builders,
            door_open: false,
            dirty: true,
            parent_id,
            parent_socket,
            children: Vec::new(),
            destructed: false,
            repair_accum_s: 0.0,
            dont_save: spec.dont_save,
        };

        self.insert_with_parent_link(placed, parent_id, spec.avoid_adding_as_child);
        Ok(id)
    }

    /// Place a multi-segment spline defensive wall (`Defence_Wooden_Wall`).
    ///
    /// Validates `control_points.len() >= 2`, minimum adjacent segment distance `>= 2.0 m`
    /// ([`MIN_SPLINE_DIST_M`]), and Tool Cabinet authorization along the entire spline.
    pub fn place_spline_wall(
        &mut self,
        reg: &MstRegistry,
        player: PlayerId,
        buildable_id: BuildableId,
        control_points: Vec<Vec3>,
        direct_placement: bool,
    ) -> Result<PersistentActorId, MstError> {
        let spec = resolve_buildable(reg, buildable_id)?;
        if !spec.is_spline {
            return Err(MstError::RuleViolation(format!(
                "{} is not a spline buildable",
                spec.row_name
            )));
        }
        if control_points.len() < 2 {
            return Err(MstError::RuleViolation(
                "Spline wall requires at least 2 control points".to_string(),
            ));
        }

        let mut total_length_m = 0.0_f32;
        for seg in control_points.windows(2) {
            let len = seg[0].distance(seg[1]);
            if !len.is_finite() || len < MIN_SPLINE_DIST_M {
                return Err(MstError::RuleViolation(format!(
                    "Spline segment length {len:.3} m is below minimum {MIN_SPLINE_DIST_M:.1} m"
                )));
            }
            let midpoint = (seg[0] + seg[1]) * 0.5;
            if !self.is_player_authorized_to_build(player, seg[0])
                || !self.is_player_authorized_to_build(player, midpoint)
                || !self.is_player_authorized_to_build(player, seg[1])
            {
                return Err(MstError::Unauthorized(format!(
                    "Player {} unauthorized by Tool Cabinet along spline segment",
                    player.0
                )));
            }
            total_length_m += len;
        }

        let sections_by_points = (control_points.len() - 1) as u32;
        let sections_by_length = (total_length_m / SPLINE_TANGENT_EXT_M).ceil() as u32;
        let segment_mult = sections_by_points.max(sections_by_length).max(1);

        let required_resources = scale_costs(&spec.build_costs, segment_mult);
        let direct = direct_placement || spec.uses_direct_placement;
        let is_ghost = !direct && !required_resources.is_empty();
        let fed_resources = if is_ghost {
            Vec::new()
        } else {
            required_resources.clone()
        };

        let p0 = control_points[0];
        let p1 = control_points[1];
        let yaw_deg = normalize_yaw_deg((p1.y - p0.y).atan2(p1.x - p0.x).to_degrees());

        let id = self.alloc_id();
        let placed = PlacedBuildable {
            id,
            buildable_id,
            pos: p0,
            yaw_deg,
            owner: player,
            hp: spec.max_hp,
            max_hp: spec.max_hp,
            is_ghost,
            fed_resources,
            required_resources,
            extensions: 0,
            spline_points: control_points,
            attached_lock: None,
            is_cabinet: false,
            authorized_builders: Vec::new(),
            door_open: false,
            dirty: true,
            parent_id: None,
            parent_socket: None,
            children: Vec::new(),
            destructed: false,
            repair_accum_s: 0.0,
            dont_save: spec.dont_save,
        };
        self.buildables.insert(id.0, placed);
        Ok(id)
    }

    /// Feed resources into a ghost buildable. Transitions `is_ghost` to `false` (`Set Buildable To Finished`)
    /// once all required resources have been satisfied.
    pub fn feed_ghost_resources(
        &mut self,
        _reg: &MstRegistry,
        id: PersistentActorId,
        contributions: &[ItemQty],
    ) -> Result<FeedResult, MstError> {
        let b = self.get_active_mut(id)?;
        if !b.is_ghost {
            return Err(MstError::RuleViolation(format!(
                "Buildable {} is already finished",
                id.0
            )));
        }

        let mut accepted_map: BTreeMap<u32, u32> = BTreeMap::new();
        for contrib in contributions {
            if contrib.amount == 0 {
                continue;
            }
            let Some(req) = b
                .required_resources
                .iter()
                .find(|r| r.item == contrib.item)
            else {
                continue;
            };
            let fed_entry = b.fed_resources.iter_mut().find(|f| f.item == contrib.item);
            let already_fed = fed_entry.as_ref().map_or(0, |f| f.amount);
            let needed = req.amount.saturating_sub(already_fed);
            let take = contrib.amount.min(needed);
            if take == 0 {
                continue;
            }
            if let Some(entry) = fed_entry {
                entry.amount += take;
            } else {
                b.fed_resources.push(ItemQty {
                    item: contrib.item,
                    amount: take,
                });
            }
            *accepted_map.entry(contrib.item.0).or_insert(0) += take;
            b.dirty = true;
        }

        let mut remaining = Vec::new();
        for req in &b.required_resources {
            let fed = b
                .fed_resources
                .iter()
                .find(|f| f.item == req.item)
                .map_or(0, |f| f.amount);
            let rem = req.amount.saturating_sub(fed);
            if rem > 0 {
                remaining.push(ItemQty {
                    item: req.item,
                    amount: rem,
                });
            }
        }

        let completed = remaining.is_empty();
        if completed {
            b.is_ghost = false;
            b.hp = b.max_hp;
            b.dirty = true;
        }

        let accepted = accepted_map
            .into_iter()
            .map(|(item, amount)| ItemQty {
                item: ItemId(item),
                amount,
            })
            .collect();

        Ok(FeedResult {
            accepted,
            remaining,
            completed,
        })
    }

    /// Query the next upgrade target [`BuildableId`] and exact scaled resource cost for `id`.
    pub fn upgrade_cost(
        &self,
        reg: &MstRegistry,
        id: PersistentActorId,
    ) -> Result<(BuildableId, Vec<ItemQty>), MstError> {
        let b = self.get_active(id)?;
        if b.is_ghost {
            return Err(MstError::RuleViolation(
                "Cannot upgrade an unfinished ghost buildable".to_string(),
            ));
        }
        let spec = resolve_buildable(reg, b.buildable_id)?;
        if !spec.can_be_upgraded {
            return Err(MstError::RuleViolation(format!(
                "{} cannot be upgraded further",
                spec.row_name
            )));
        }
        let target_row = spec.upgrade_target_row.as_deref().ok_or_else(|| {
            MstError::RuleViolation(format!("{} has no upgrade target", spec.row_name))
        })?;
        let target_id = reg
            .buildable_id(target_row)
            .ok_or_else(|| MstError::UnknownId {
                kind: "buildable",
                key: target_row.to_string(),
            })?;
        let target_spec = resolve_buildable(reg, target_id)?;
        let cost = scale_costs(&target_spec.build_costs, b.extensions + 1);
        Ok((target_id, cost))
    }

    /// Upgrade a finished modular buildable along its MST tier chain (`Dummy -> Thatch -> Wooden -> Stone`),
    /// validating Tool Cabinet authorization and `provided_resources`.
    pub fn upgrade_buildable(
        &mut self,
        reg: &MstRegistry,
        id: PersistentActorId,
        player: PlayerId,
        provided_resources: &[ItemQty],
    ) -> Result<UpgradeResult, MstError> {
        let (pos, old_id, extensions) = {
            let b = self.get_active(id)?;
            (b.pos, b.buildable_id, b.extensions)
        };
        if !self.is_player_authorized_to_build(player, pos) {
            return Err(MstError::Unauthorized(format!(
                "Player {} unauthorized to upgrade buildable {}",
                player.0, id.0
            )));
        }

        let (target_id, required_cost) = self.upgrade_cost(reg, id)?;
        verify_sufficient_resources(provided_resources, &required_cost)?;
        let target_spec = resolve_buildable(reg, target_id)?;
        let _ = extensions;

        let b = self.get_active_mut(id)?;
        b.buildable_id = target_id;
        b.max_hp = target_spec.max_hp;
        b.hp = target_spec.max_hp;
        b.required_resources = required_cost.clone();
        b.fed_resources = required_cost.clone();
        b.dirty = true;

        Ok(UpgradeResult {
            from_buildable: old_id,
            to_buildable: target_id,
            consumed_resources: required_cost,
            new_max_hp: target_spec.max_hp,
        })
    }

    /// Apply hammer repair tick (`0.05 s` interval, `1.0` HP step).
    pub fn apply_hammer_repair(
        &mut self,
        reg: &MstRegistry,
        id: PersistentActorId,
        dt_s: f32,
    ) -> Result<RepairResult, MstError> {
        let b = self.get_active(id)?;
        if b.is_ghost {
            return Err(MstError::RuleViolation(
                "Cannot hammer-repair a ghost buildable; feed resources instead".to_string(),
            ));
        }
        let spec = resolve_buildable(reg, b.buildable_id)?;
        if !spec.can_be_repaired {
            return Err(MstError::RuleViolation(format!(
                "{} cannot be repaired",
                spec.row_name
            )));
        }

        let b = self.get_active_mut(id)?;
        if !dt_s.is_finite() || dt_s <= 0.0 || b.hp >= b.max_hp {
            return Ok(RepairResult {
                ticks_applied: 0,
                hp_restored: 0.0,
                hp: b.hp,
                max_hp: b.max_hp,
            });
        }

        b.repair_accum_s += dt_s;
        let ticks = ((b.repair_accum_s + 1e-5) / HAMMER_REPAIR_INTERVAL_S).floor() as u32;
        if ticks == 0 {
            return Ok(RepairResult {
                ticks_applied: 0,
                hp_restored: 0.0,
                hp: b.hp,
                max_hp: b.max_hp,
            });
        }

        b.repair_accum_s = (b.repair_accum_s - ticks as f32 * HAMMER_REPAIR_INTERVAL_S).max(0.0);
        let raw_heal = ticks as f32 * HAMMER_REPAIR_STEP;
        let restored = raw_heal.min((b.max_hp - b.hp).max(0.0));
        b.hp = (b.hp + restored).min(b.max_hp);
        if b.hp >= b.max_hp {
            b.repair_accum_s = 0.0;
        }
        if restored > 0.0 {
            b.dirty = true;
        }

        Ok(RepairResult {
            ticks_applied: ticks,
            hp_restored: restored,
            hp: b.hp,
            max_hp: b.max_hp,
        })
    }

    /// Apply damage to a placed buildable. Reaching `0` HP triggers Chaos fracture destruction
    /// (`CHAOS_FRACTURE_DELAY_S = 2.0 s`) and deals `DEMOLITION_ATTACHED_ACTOR_DAMAGE` (`100000.0`)
    /// to attached child buildables.
    pub fn apply_damage(
        &mut self,
        reg: &MstRegistry,
        id: PersistentActorId,
        dmg: f32,
    ) -> Result<DamageResult, MstError> {
        if !dmg.is_finite() || dmg < 0.0 {
            return Err(MstError::RuleViolation(format!(
                "Invalid damage amount {dmg}"
            )));
        }
        let b = self.get_active_mut(id)?;
        if dmg == 0.0 {
            return Ok(DamageResult {
                remaining_hp: b.hp,
                destroyed: false,
                cascaded_children: Vec::new(),
            });
        }

        b.hp = (b.hp - dmg).max(0.0);
        b.dirty = true;
        let remaining_hp = b.hp;
        if remaining_hp > 0.0 {
            return Ok(DamageResult {
                remaining_hp,
                destroyed: false,
                cascaded_children: Vec::new(),
            });
        }

        let cascaded_children = self.destroy_and_cascade(reg, id);
        Ok(DamageResult {
            remaining_hp: 0.0,
            destroyed: true,
            cascaded_children,
        })
    }

    /// Advance active Chaos fracture debris timers and return IDs whose [`CHAOS_FRACTURE_DELAY_S`]
    /// (`2.0 s`) delay has expired.
    pub fn tick_fractures(&mut self, dt_s: f32) -> Vec<PersistentActorId> {
        if !dt_s.is_finite() || dt_s <= 0.0 {
            return Vec::new();
        }
        let mut expired = Vec::new();
        let mut kept = Vec::with_capacity(self.pending_fractures.len());
        for mut f in self.pending_fractures.drain(..) {
            f.remaining_s -= dt_s;
            if f.remaining_s <= 0.0 {
                expired.push(f.buildable_id);
            } else {
                kept.push(f);
            }
        }
        self.pending_fractures = kept;
        expired
    }

    /// Demolish a buildable and return exact refurbished [`ItemQty`] refunds
    /// (`0.75` finished / `1.0` ghost), cascading demolition damage to attached children.
    pub fn demolish_with_refurbish(
        &mut self,
        reg: &MstRegistry,
        id: PersistentActorId,
    ) -> Result<Vec<ItemQty>, MstError> {
        let (buildable_id, is_ghost, fed, required) = {
            let b = self.get_active(id)?;
            (
                b.buildable_id,
                b.is_ghost,
                b.fed_resources.clone(),
                b.required_resources.clone(),
            )
        };
        let spec = resolve_buildable(reg, buildable_id)?;

        let refunds = if is_ghost {
            if spec.can_refurbish_ghost {
                compute_refunds(&fed, spec.ghost_refurbish_rate)
            } else {
                Vec::new()
            }
        } else if spec.can_refurbish_finished {
            let base = if !fed.is_empty() { &fed } else { &required };
            compute_refunds(base, spec.finished_refurbish_rate)
        } else {
            Vec::new()
        };

        self.destroy_and_cascade(reg, id);
        Ok(refunds)
    }

    /// Demolish with Tool Cabinet authorization check for `player`.
    pub fn demolish_authorized(
        &mut self,
        reg: &MstRegistry,
        id: PersistentActorId,
        player: PlayerId,
    ) -> Result<Vec<ItemQty>, MstError> {
        let pos = self.get_active(id)?.pos;
        if !self.is_player_authorized_to_build(player, pos) {
            return Err(MstError::Unauthorized(format!(
                "Player {} unauthorized to demolish buildable {}",
                player.0, id.0
            )));
        }
        self.demolish_with_refurbish(reg, id)
    }

    // ========================================================================
    // Decoupled 20 m Tool Cabinet Authorization (BP_Buildable_Cabinet)
    // ========================================================================

    /// Check whether `player` is authorized to build at `pos`.
    ///
    /// Unoverlapped areas are ALWAYS authorized (`true`). If `pos` falls within ANY active finished
    /// `BP_Buildable_Cabinet` `20.0 m` ([`CABINET_AUTH_RADIUS_M`]) sphere, `player` MUST be present
    /// in that cabinet's `authorized_builders`.
    #[must_use]
    pub fn is_player_authorized_to_build(&self, player: PlayerId, pos: Vec3) -> bool {
        let radius_sq = CABINET_AUTH_RADIUS_M * CABINET_AUTH_RADIUS_M;
        for b in self.buildables.values() {
            if !b.is_cabinet || b.destructed || b.is_ghost {
                continue;
            }
            if b.pos.distance_squared(pos) <= radius_sq && !b.authorized_builders.contains(&player)
            {
                return false;
            }
        }
        true
    }

    /// Authorize `player` on Tool Cabinet `cabinet_id`.
    pub fn authorize_cabinet(
        &mut self,
        cabinet_id: PersistentActorId,
        player: PlayerId,
    ) -> Result<(), MstError> {
        let cab = self.get_active_mut(cabinet_id)?;
        if !cab.is_cabinet {
            return Err(MstError::RuleViolation(format!(
                "Buildable {} is not a Tool Cabinet",
                cabinet_id.0
            )));
        }
        if !cab.authorized_builders.contains(&player) {
            cab.authorized_builders.push(player);
            cab.dirty = true;
        }
        Ok(())
    }

    /// Clear all authorized builders from Tool Cabinet `cabinet_id`.
    /// Only the cabinet owner or a currently authorized builder may clear it.
    pub fn clear_cabinet(
        &mut self,
        cabinet_id: PersistentActorId,
        requester: PlayerId,
    ) -> Result<(), MstError> {
        let cab = self.get_active_mut(cabinet_id)?;
        if !cab.is_cabinet {
            return Err(MstError::RuleViolation(format!(
                "Buildable {} is not a Tool Cabinet",
                cabinet_id.0
            )));
        }
        if cab.owner != requester && !cab.authorized_builders.contains(&requester) {
            return Err(MstError::Unauthorized(format!(
                "Player {} cannot clear Tool Cabinet {}",
                requester.0, cabinet_id.0
            )));
        }
        cab.authorized_builders.clear();
        cab.dirty = true;
        Ok(())
    }

    // ========================================================================
    // Decoupled Keypad PIN Locks (BP_Buildable_Lock_Keypad)
    // ========================================================================

    /// Attach a [`KeypadLock`] with default PIN [`DEFAULT_LOCK_PIN`] (`"0000"`) to `buildable_id`.
    pub fn attach_lock(
        &mut self,
        buildable_id: PersistentActorId,
        owner: PlayerId,
    ) -> Result<(), MstError> {
        let b = self.get_active_mut(buildable_id)?;
        if b.attached_lock.is_some() {
            return Err(MstError::RuleViolation(format!(
                "Buildable {} already has an attached KeypadLock",
                buildable_id.0
            )));
        }
        b.attached_lock = Some(KeypadLock {
            owner,
            pin: DEFAULT_LOCK_PIN.to_string(),
            is_locked: true,
            authorized_players: vec![owner],
        });
        b.dirty = true;
        Ok(())
    }

    /// Attempt to unlock `buildable_id` with `pin`. Adds `player` to `authorized_players` on match.
    pub fn try_unlock_with_pin(
        &mut self,
        buildable_id: PersistentActorId,
        player: PlayerId,
        pin: &str,
    ) -> Result<bool, MstError> {
        let b = self.get_active_mut(buildable_id)?;
        let Some(lock) = b.attached_lock.as_mut() else {
            return Err(MstError::RuleViolation(format!(
                "Buildable {} has no attached KeypadLock",
                buildable_id.0
            )));
        };
        if lock.pin == pin {
            if !lock.authorized_players.contains(&player) {
                lock.authorized_players.push(player);
            }
            b.dirty = true;
            Ok(true)
        } else {
            Ok(false)
        }
    }

    /// Reset the keypad PIN of `buildable_id` (owner only). Clears prior non-owner authorizations.
    pub fn reset_pin(
        &mut self,
        buildable_id: PersistentActorId,
        owner: PlayerId,
        new_pin: &str,
    ) -> Result<(), MstError> {
        if new_pin.is_empty() || !new_pin.chars().all(|c| c.is_ascii_digit()) {
            return Err(MstError::RuleViolation(
                "Keypad PIN must be a non-empty numeric code".to_string(),
            ));
        }
        let b = self.get_active_mut(buildable_id)?;
        let Some(lock) = b.attached_lock.as_mut() else {
            return Err(MstError::RuleViolation(format!(
                "Buildable {} has no attached KeypadLock",
                buildable_id.0
            )));
        };
        if lock.owner != owner {
            return Err(MstError::Unauthorized(format!(
                "Player {} is not the lock owner of buildable {}",
                owner.0, buildable_id.0
            )));
        }
        lock.pin = new_pin.to_string();
        lock.authorized_players.retain(|&p| p == owner);
        if !lock.authorized_players.contains(&owner) {
            lock.authorized_players.push(owner);
        }
        b.dirty = true;
        Ok(())
    }

    /// Whether `player` can open `buildable_id` (independent of Guilds).
    #[must_use]
    pub fn can_open_locked(&self, buildable_id: PersistentActorId, player: PlayerId) -> bool {
        let Some(b) = self.buildables.get(&buildable_id.0) else {
            return false;
        };
        if b.destructed {
            return false;
        }
        match &b.attached_lock {
            None => true,
            Some(lock) => {
                !lock.is_locked
                    || lock.owner == player
                    || lock.authorized_players.contains(&player)
            }
        }
    }

    /// Toggle `door_open` on a placed buildable after checking [`Self::can_open_locked`].
    pub fn toggle_door(
        &mut self,
        buildable_id: PersistentActorId,
        player: PlayerId,
    ) -> Result<bool, MstError> {
        let _ = self.get_active(buildable_id)?;
        if !self.can_open_locked(buildable_id, player) {
            return Err(MstError::Unauthorized(format!(
                "Player {} cannot open locked buildable {}",
                player.0, buildable_id.0
            )));
        }
        let b = self.get_active_mut(buildable_id)?;
        b.door_open = !b.door_open;
        b.dirty = true;
        Ok(b.door_open)
    }

    // ========================================================================
    // Internal Helpers
    // ========================================================================

    fn alloc_id(&mut self) -> PersistentActorId {
        let id = PersistentActorId(self.next_actor_id);
        self.next_actor_id = self.next_actor_id.saturating_add(1);
        id
    }

    fn get_active(&self, id: PersistentActorId) -> Result<&PlacedBuildable, MstError> {
        let b = self
            .buildables
            .get(&id.0)
            .ok_or_else(|| MstError::UnknownId {
                kind: "placed_buildable",
                key: id.0.to_string(),
            })?;
        if b.destructed {
            return Err(MstError::RuleViolation(format!(
                "Buildable {} is already destroyed",
                id.0
            )));
        }
        Ok(b)
    }

    fn get_active_mut(&mut self, id: PersistentActorId) -> Result<&mut PlacedBuildable, MstError> {
        let b = self
            .buildables
            .get_mut(&id.0)
            .ok_or_else(|| MstError::UnknownId {
                kind: "placed_buildable",
                key: id.0.to_string(),
            })?;
        if b.destructed {
            return Err(MstError::RuleViolation(format!(
                "Buildable {} is already destroyed",
                id.0
            )));
        }
        Ok(b)
    }

    fn is_socket_occupied(&self, parent_id: PersistentActorId, socket_index: usize) -> bool {
        self.buildables.values().any(|b| {
            !b.destructed
                && b.parent_id == Some(parent_id)
                && b.parent_socket == Some(socket_index)
        })
    }

    fn has_same_tag_overlap_at(
        &self,
        reg: &MstRegistry,
        world_pos: Vec3,
        own_tags: SnapTagMask,
    ) -> bool {
        if own_tags.is_empty() {
            return false;
        }
        let eps_sq = DUPLICATE_SNAP_EPSILON_M * DUPLICATE_SNAP_EPSILON_M;
        self.buildables.values().any(|b| {
            if b.destructed || b.pos.distance_squared(world_pos) > eps_sq {
                return false;
            }
            resolve_buildable(reg, b.buildable_id)
                .is_ok_and(|other| other.own_snap_tags.intersects(own_tags))
        })
    }

    fn resolve_placement_transform(
        &self,
        reg: &MstRegistry,
        spec: &ResolvedBuildable,
        query: &PlacementQuery,
    ) -> Result<(Vec3, f32, Option<(PersistentActorId, usize)>), MstError> {
        if let Some((parent_id, socket_idx)) = query.snap_target
            && !query.snap_override_disabled
        {
            let parent = self.get_active(parent_id)?;
            let parent_spec = resolve_buildable(reg, parent.buildable_id)?;
            let socket = parent_spec.sockets.get(socket_idx).ok_or_else(|| {
                MstError::RuleViolation(format!(
                    "Socket index {socket_idx} out of bounds for {}",
                    parent_spec.row_name
                ))
            })?;
            if !socket.accepted_tags.intersects(spec.own_snap_tags) {
                return Err(MstError::RuleViolation(format!(
                    "Snap socket {} ({:?}) does not accept {} ({:?})",
                    socket.component_name,
                    socket.accepted_tags,
                    spec.row_name,
                    spec.own_snap_tags
                )));
            }
            if self.is_socket_occupied(parent_id, socket_idx) {
                return Err(MstError::RuleViolation(format!(
                    "Snap socket {} on {} is already occupied",
                    socket.component_name, parent_id.0
                )));
            }
            let world_pos = parent.pos
                + rotate_z_deg(socket.local_offset_m, parent.yaw_deg)
                + Vec3::Z * query.elevation_offset_m;
            if self.has_same_tag_overlap_at(reg, world_pos, spec.own_snap_tags) {
                return Err(MstError::RuleViolation(format!(
                    "Duplicate {} already exists at snapped position",
                    spec.row_name
                )));
            }
            let rot_delta = if spec.can_rotate_while_snapped {
                query.snapped_rotation_steps as f32 * spec.rotation_step_deg
            } else {
                0.0
            };
            let world_yaw =
                normalize_yaw_deg(parent.yaw_deg + socket.local_rotation_deg[1] + rot_delta);
            return Ok((world_pos, world_yaw, Some((parent_id, socket_idx))));
        }

        if spec.snap_only {
            return Err(MstError::RuleViolation(format!(
                "{} can only be built at a compatible snapping point",
                spec.row_name
            )));
        }

        Ok((
            query.pos + Vec3::Z * query.elevation_offset_m,
            normalize_yaw_deg(query.yaw_deg),
            None,
        ))
    }

    fn insert_with_parent_link(
        &mut self,
        placed: PlacedBuildable,
        parent_id: Option<PersistentActorId>,
        avoid_adding_as_child: bool,
    ) {
        let id = placed.id;
        self.buildables.insert(id.0, placed);
        if !avoid_adding_as_child
            && let Some(pid) = parent_id
            && let Some(parent) = self.buildables.get_mut(&pid.0)
        {
            parent.children.push(id);
            parent.dirty = true;
        }
    }

    fn destroy_and_cascade(
        &mut self,
        reg: &MstRegistry,
        root_id: PersistentActorId,
    ) -> Vec<PersistentActorId> {
        let mut queue = VecDeque::new();
        let mut visited = HashSet::new();
        let mut cascaded = Vec::new();
        queue.push_back(root_id);

        while let Some(cur_id) = queue.pop_front() {
            if !visited.insert(cur_id) {
                continue;
            }
            let (pos, children, parent_id) = {
                let Some(b) = self.buildables.get_mut(&cur_id.0) else {
                    continue;
                };
                if b.destructed {
                    continue;
                }
                if cur_id != root_id {
                    b.hp = (b.hp - DEMOLITION_ATTACHED_ACTOR_DAMAGE).max(0.0);
                    if b.hp > 0.0 {
                        b.dirty = true;
                        continue;
                    }
                    cascaded.push(cur_id);
                } else {
                    b.hp = 0.0;
                }
                b.destructed = true;
                b.dirty = true;
                (b.pos, std::mem::take(&mut b.children), b.parent_id)
            };

            if let Some(pid) = parent_id
                && let Some(parent) = self.buildables.get_mut(&pid.0)
            {
                parent.children.retain(|&c| c != cur_id);
            }

            self.pending_fractures.push(FractureDebris {
                buildable_id: cur_id,
                pos,
                remaining_s: CHAOS_FRACTURE_DELAY_S,
            });

            for child_id in children {
                let avoid = self
                    .buildables
                    .get(&child_id.0)
                    .and_then(|c| resolve_buildable(reg, c.buildable_id).ok())
                    .is_some_and(|s| s.avoid_adding_as_child);
                if !avoid {
                    queue.push_back(child_id);
                }
            }
        }

        cascaded
    }
}

fn scale_costs(costs: &[ItemQty], multiplier: u32) -> Vec<ItemQty> {
    costs
        .iter()
        .map(|q| ItemQty {
            item: q.item,
            amount: q.amount.saturating_mul(multiplier),
        })
        .collect()
}

fn verify_sufficient_resources(
    provided: &[ItemQty],
    required: &[ItemQty],
) -> Result<(), MstError> {
    let mut totals: HashMap<ItemId, u32> = HashMap::new();
    for p in provided {
        *totals.entry(p.item).or_insert(0) += p.amount;
    }
    for req in required {
        let have = totals.get(&req.item).copied().unwrap_or(0);
        if have < req.amount {
            return Err(MstError::RuleViolation(format!(
                "Insufficient resource item {} (have {have}, need {})",
                req.item.0, req.amount
            )));
        }
    }
    Ok(())
}

fn compute_refunds(source: &[ItemQty], rate: f32) -> Vec<ItemQty> {
    if !rate.is_finite() || rate <= 0.0 {
        return Vec::new();
    }
    source
        .iter()
        .filter_map(|q| {
            let refunded = ((q.amount as f32) * rate).floor() as u32;
            (refunded > 0).then_some(ItemQty {
                item: q.item,
                amount: refunded,
            })
        })
        .collect()
}

// ============================================================================
// Comprehensive Unit Tests against MstRegistry::builtin()
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn reg() -> MstRegistry {
        MstRegistry::builtin().expect("builtin MST registry must load cleanly")
    }

    #[test]
    fn loads_all_135_buildables_and_26_socket_blueprints_across_all_17_snap_tags() {
        let reg = reg();
        assert_eq!(reg.buildables.len(), 135);
        let bps = load_all_blueprint_sockets(&reg);
        assert_eq!(bps.len(), 26);

        // Collect all 17 snap tags across blueprint sockets, snap_tag_name, and resolved buildables.
        let mut seen = SnapTagMask::EMPTY;
        for bp in &bps {
            if let Some(t) = bp.own_snap_tag {
                seen = seen.with(t);
            }
            for s in &bp.sockets {
                seen = seen.union(s.accepted_tags);
            }
        }
        for b in &reg.buildables {
            let spec = resolve_buildable(&reg, b.id).expect("every buildable resolves");
            seen = seen.union(spec.own_snap_tags);
        }
        for tag in SnapTag::ALL {
            assert!(
                seen.contains(tag),
                "SnapTag::{tag:?} ({}) must be represented in loaded sockets/buildables",
                tag.as_tag_str()
            );
        }

        // Verify triangle, sloped wall/roof, gate door, lock, growing plot, and seed snap matching.
        let mut sys = BuildingSystem::new();
        let p = PlayerId(1);

        let tri_found_id = reg.buildable_id("Dummy_Foundation_Triangle").unwrap();
        let f_id = sys
            .place_ghost(&reg, p, tri_found_id, PlacementQuery::at(Vec3::ZERO))
            .unwrap();
        let tri_found_spec = resolve_buildable(&reg, tri_found_id).unwrap();
        assert!(tri_found_spec.own_snap_tags.contains(SnapTag::FoundationTriangle));
        assert_eq!(tri_found_spec.sockets.len(), 13);

        // Snap a square foundation onto the triangle's Foundation_1 socket (idx 0).
        let sq_found_id = reg.buildable_id("Dummy_Foundation").unwrap();
        let sq_match = sys
            .find_best_snap_socket(&reg, sq_found_id, Vec3::new(0.0, -2.365, 0.0), 1.0)
            .expect("square foundation must snap to triangle Foundation socket");
        assert!(sq_match.matched_tags.contains(SnapTag::Foundation));
        let sq_id = sys
            .place_ghost(
                &reg,
                p,
                sq_found_id,
                PlacementQuery::snapped(sq_match.parent_id, sq_match.socket_index),
            )
            .unwrap();
        assert_ne!(f_id, sq_id);

        // Snap a wall onto triangle foundation, then sloped wall + sloped roof + half roof!
        let wall_id_def = reg.buildable_id("Dummy_Wall").unwrap();
        let wall_match = sys
            .find_best_snap_socket(&reg, wall_id_def, Vec3::new(0.0, -0.865, 0.875), 0.5)
            .expect("wall must snap onto triangle Wall socket");
        let placed_wall = sys
            .place_ghost(
                &reg,
                p,
                wall_id_def,
                PlacementQuery::snapped(wall_match.parent_id, wall_match.socket_index),
            )
            .unwrap();

        let slope_left = reg.buildable_id("Dummy_Wall_Sloped_Left").unwrap();
        let slope_match = sys
            .find_best_snap_socket(
                &reg,
                slope_left,
                sys.get(placed_wall).unwrap().pos + Vec3::new(1.5, -1.5, 3.0),
                0.5,
            )
            .expect("sloped wall must snap onto Wall_Slope socket");
        let placed_slope = sys
            .place_ghost(
                &reg,
                p,
                slope_left,
                PlacementQuery::snapped(slope_match.parent_id, slope_match.socket_index),
            )
            .unwrap();

        let roof_full = reg.buildable_id("Dummy_Roof_Sloped").unwrap();
        let slope_socket_world = sys.get(placed_slope).unwrap().pos
            + rotate_z_deg(
                resolve_buildable(&reg, slope_left).unwrap().sockets[0].local_offset_m,
                sys.get(placed_slope).unwrap().yaw_deg,
            );
        let roof_match = sys
            .find_best_snap_socket(&reg, roof_full, slope_socket_world, 0.5)
            .expect("sloped roof must snap onto sloped wall Roof_Slope socket");
        let placed_roof = sys
            .place_ghost(
                &reg,
                p,
                roof_full,
                PlacementQuery::snapped(roof_match.parent_id, roof_match.socket_index),
            )
            .unwrap();

        let roof_half = reg.buildable_id("Dummy_Roof_Sloped_Half").unwrap();
        assert!(resolve_buildable(&reg, roof_half)
            .unwrap()
            .own_snap_tags
            .contains(SnapTag::RoofSlopeHalf));
        // Half roof requires Roof_Slope_Half (present on BP_Buildable_Roof_Sloped, not Wall_Sloped_Left)
        assert!(
            sys.place_ghost(&reg, p, roof_half, PlacementQuery::snapped(placed_slope, 1))
                .is_err(),
            "Roof_Slope-only socket must reject Roof_Slope_Half"
        );
        let roof_half_socket_world = sys.get(placed_roof).unwrap().pos
            + rotate_z_deg(
                resolve_buildable(&reg, roof_full).unwrap().sockets[0].local_offset_m,
                sys.get(placed_roof).unwrap().yaw_deg,
            );
        let roof_half_match = sys
            .find_best_snap_socket(&reg, roof_half, roof_half_socket_world, 0.5)
            .expect("half roof must snap to Roof_Sloped Roof_Slope_Half socket");
        assert!(roof_half_match.matched_tags.contains(SnapTag::RoofSlopeHalf));
        sys.place_ghost(
            &reg,
            p,
            roof_half,
            PlacementQuery::snapped(roof_half_match.parent_id, roof_half_match.socket_index),
        )
        .unwrap();

        // Gate frame -> Gate door -> Metal lock
        let gate_frame = reg.buildable_id("Defence_Wooden_Wall_Gate_Frame").unwrap();
        let gf_id = sys
            .place_ghost(&reg, p, gate_frame, PlacementQuery::at(Vec3::new(20.0, 0.0, 0.0)))
            .unwrap();
        let gate_door = reg.buildable_id("Defence_Wooden_Wall_Gate_Door").unwrap();
        let gd_id = sys
            .place_ghost(&reg, p, gate_door, PlacementQuery::snapped(gf_id, 0))
            .unwrap();
        let lock_def = reg.buildable_id("Defence_Metal_Lock").unwrap();
        sys.place_ghost(&reg, p, lock_def, PlacementQuery::snapped(gd_id, 0))
            .expect("lock must snap onto Gate Door Lock socket");

        // Growing plot -> Seed sockets (Large plot has 4 seed sockets)
        let plot_large = reg.buildable_id("Farm_Plot_Large").unwrap();
        let plot_id = sys
            .place_ghost(&reg, p, plot_large, PlacementQuery::at(Vec3::new(-20.0, 0.0, 0.0)))
            .unwrap();
        let apple_seed = reg.buildable_id("Apple_Seed").unwrap();
        for sidx in 0..4 {
            sys.place_ghost(&reg, p, apple_seed, PlacementQuery::snapped(plot_id, sidx))
                .expect("apple seed must snap into all 4 Growing_Plot seed sockets");
        }
        assert!(
            sys.place_ghost(&reg, p, apple_seed, PlacementQuery::snapped(plot_id, 0))
                .is_err(),
            "occupied seed socket must reject second seed"
        );
    }

    #[test]
    fn foundation_air_extensions_and_slope_overlap_floating_validation() {
        let reg = reg();
        assert_eq!(compute_foundation_extensions([0.0, 0.0, 0.0, 0.0]), (0, 1));
        assert_eq!(compute_foundation_extensions([0.5, 1.2, 0.8, 1.74]), (0, 1));
        assert_eq!(compute_foundation_extensions([0.5, 1.75, 0.2, 0.1]), (1, 2));
        assert_eq!(compute_foundation_extensions([1.0, 3.5, 2.0, 0.5]), (2, 3));
        assert_eq!(
            compute_foundation_extensions([150.0, 10.0, 5.0, 0.0]),
            (57, 58),
            "must cap at 100.0 m -> floor(100.0 / 1.75) = 57 extensions, 58x multiplier"
        );

        let mut sys = BuildingSystem::new();
        let p = PlayerId(7);
        let found = reg.buildable_id("Wooden_Foundation").unwrap();
        let plank = reg.item_id("Wooden_Plank").unwrap();

        // 3.5 m corner drop -> 2 extensions -> 3x cost (5 * 3 = 15 Wooden_Plank)
        let q = PlacementQuery {
            pos: Vec3::new(0.0, 0.0, 2.0),
            ground_distance_m: Some(2.0),
            foundation_corner_distances_m: Some([0.5, 1.0, 3.5, 2.2]),
            ..PlacementQuery::default()
        };
        let fid = sys.place_ghost(&reg, p, found, q).unwrap();
        let placed = sys.get(fid).unwrap();
        assert_eq!(placed.extensions, 2);
        assert_eq!(
            placed.required_resources,
            vec![ItemQty {
                item: plank,
                amount: 15
            }]
        );

        // Illegal 140°+ angle rejected even on steep-capable buildables
        let torch = reg.buildable_id("Torch_Wall").unwrap();
        let bad_angle = PlacementQuery {
            pos: Vec3::new(5.0, 0.0, 0.0),
            surface_angle_deg: Some(140.0),
            ..PlacementQuery::default()
        };
        assert!(sys.place_ghost(&reg, p, torch, bad_angle).is_err());

        // Default max angle (25°) rejected at 30°
        let steep = PlacementQuery {
            pos: Vec3::new(5.0, 0.0, 0.0),
            surface_angle_deg: Some(30.0),
            ..PlacementQuery::default()
        };
        assert!(sys.place_ghost(&reg, p, found, steep).is_err());

        // Floor-overlap policy: contact at or below preview base is allowed; above base is rejected
        let floor_ok = PlacementQuery {
            pos: Vec3::new(10.0, 0.0, 1.0),
            overlap_contacts_top_z: vec![0.5, 1.0],
            ..PlacementQuery::default()
        };
        assert!(sys.place_ghost(&reg, p, found, floor_ok).is_ok());

        let overlap_bad = PlacementQuery {
            pos: Vec3::new(15.0, 0.0, 1.0),
            overlap_contacts_top_z: vec![1.25],
            ..PlacementQuery::default()
        };
        assert!(sys.place_ghost(&reg, p, found, overlap_bad).is_err());

        // Floating check (> 5.0 m downward trace rejected for non-foundation)
        let chest = reg.buildable_id("Storage_Chest_Small").unwrap();
        let floating_none = PlacementQuery {
            pos: Vec3::new(20.0, 0.0, 10.0),
            ground_distance_m: None,
            ..PlacementQuery::default()
        };
        assert!(sys.place_ghost(&reg, p, chest, floating_none).is_err());
        let floating_high = PlacementQuery {
            pos: Vec3::new(20.0, 0.0, 6.0),
            ground_distance_m: Some(5.5),
            ..PlacementQuery::default()
        };
        assert!(sys.place_ghost(&reg, p, chest, floating_high).is_err());
    }

    #[test]
    fn spline_wall_validation_and_multi_segment_placement() {
        let reg = reg();
        let mut sys = BuildingSystem::new();
        let p = PlayerId(3);
        let def_wall = reg.buildable_id("Defence_Wooden_Wall").unwrap();
        let plank = reg.item_id("Wooden_Plank").unwrap();

        // Fewer than 2 points -> rejected
        assert!(
            sys.place_spline_wall(&reg, p, def_wall, vec![Vec3::ZERO], false)
                .is_err()
        );

        // Segment shorter than MIN_SPLINE_DIST_M (2.0 m) -> rejected
        assert!(
            sys.place_spline_wall(
                &reg,
                p,
                def_wall,
                vec![Vec3::ZERO, Vec3::new(1.9, 0.0, 0.0)],
                false,
            )
            .is_err()
        );

        // Valid 3-point spline wall (3.0 m + 3.0 m = 2 segments -> 2 * 5 = 10 planks)
        let id = sys
            .place_spline_wall(
                &reg,
                p,
                def_wall,
                vec![
                    Vec3::new(0.0, 0.0, 0.0),
                    Vec3::new(3.0, 0.0, 0.0),
                    Vec3::new(6.0, 0.0, 0.0),
                ],
                false,
            )
            .expect("valid spline wall must succeed");
        let wall = sys.get(id).unwrap();
        assert!(wall.is_ghost);
        assert_eq!(wall.spline_points.len(), 3);
        assert_eq!(wall.max_hp, 3500.0);
        assert_eq!(
            wall.required_resources,
            vec![ItemQty {
                item: plank,
                amount: 10
            }]
        );
    }

    #[test]
    fn full_build_lifecycle_ghost_upgrade_damage_repair_refurbish_and_cascade() {
        let reg = reg();
        let mut sys = BuildingSystem::new();
        let player = PlayerId(10);

        let plank = reg.item_id("Wooden_Plank").unwrap();
        let thatch = reg.item_id("Thatch").unwrap();
        let stone = reg.item_id("Stone").unwrap();

        let found_def = reg.buildable_id("Dummy_Foundation").unwrap();
        let dummy_wall = reg.buildable_id("Dummy_Wall").unwrap();
        let thatch_wall = reg.buildable_id("Thatch_Wall").unwrap();
        let wooden_wall = reg.buildable_id("Wooden_Wall").unwrap();
        let stone_wall = reg.buildable_id("Stone_Wall").unwrap();

        let fid = sys
            .place_ghost(&reg, player, found_def, PlacementQuery::at(Vec3::ZERO))
            .unwrap();
        sys.feed_ghost_resources(
            &reg,
            fid,
            &[ItemQty {
                item: plank,
                amount: 1,
            }],
        )
        .unwrap();

        // 1. Place Dummy_Wall ghost (125 HP, costs 1 Wooden_Plank) on Wall1 socket (index 13)
        let wall_match = sys
            .find_best_snap_socket(&reg, dummy_wall, Vec3::new(0.0, 1.5, 0.875), 0.5)
            .unwrap();
        let wall_id = sys
            .place_ghost(
                &reg,
                player,
                dummy_wall,
                PlacementQuery::snapped(wall_match.parent_id, wall_match.socket_index),
            )
            .unwrap();
        assert!(sys.get(wall_id).unwrap().is_ghost);
        assert_eq!(sys.get(wall_id).unwrap().hp, 125.0);

        // 2. Feed resources -> ghost becomes finished
        let feed = sys
            .feed_ghost_resources(
                &reg,
                wall_id,
                &[ItemQty {
                    item: plank,
                    amount: 1,
                }],
            )
            .unwrap();
        assert!(feed.completed);
        assert!(!sys.get(wall_id).unwrap().is_ghost);
        assert_eq!(sys.get(wall_id).unwrap().hp, 125.0);

        // 3. Upgrade Dummy_Wall (125) -> Thatch_Wall (1000) -> Wooden_Wall (3000) -> Stone_Wall (8000)
        let u1 = sys
            .upgrade_buildable(
                &reg,
                wall_id,
                player,
                &[ItemQty {
                    item: thatch,
                    amount: 3,
                }],
            )
            .unwrap();
        assert_eq!(u1.to_buildable, thatch_wall);
        assert_eq!(sys.get(wall_id).unwrap().max_hp, 1000.0);

        let u2 = sys
            .upgrade_buildable(
                &reg,
                wall_id,
                player,
                &[ItemQty {
                    item: plank,
                    amount: 3,
                }],
            )
            .unwrap();
        assert_eq!(u2.to_buildable, wooden_wall);
        assert_eq!(sys.get(wall_id).unwrap().max_hp, 3000.0);

        let u3 = sys
            .upgrade_buildable(
                &reg,
                wall_id,
                player,
                &[ItemQty {
                    item: stone,
                    amount: 3,
                }],
            )
            .unwrap();
        assert_eq!(u3.to_buildable, stone_wall);
        assert_eq!(sys.get(wall_id).unwrap().max_hp, 8000.0);
        assert_eq!(sys.get(wall_id).unwrap().hp, 8000.0);

        // Further upgrade beyond Stone fails
        assert!(sys.upgrade_cost(&reg, wall_id).is_err());

        // 4. Damage + Hammer repair (0.05 s tick = +1.0 HP)
        let dmg = sys.apply_damage(&reg, wall_id, 50.0).unwrap();
        assert!(!dmg.destroyed);
        assert_eq!(sys.get(wall_id).unwrap().hp, 7950.0);

        let rep1 = sys.apply_hammer_repair(&reg, wall_id, 0.05).unwrap();
        assert_eq!(rep1.ticks_applied, 1);
        assert_eq!(rep1.hp_restored, 1.0);
        assert_eq!(sys.get(wall_id).unwrap().hp, 7951.0);

        let rep2 = sys.apply_hammer_repair(&reg, wall_id, 0.50).unwrap();
        assert_eq!(rep2.ticks_applied, 10);
        assert_eq!(rep2.hp_restored, 10.0);
        assert_eq!(sys.get(wall_id).unwrap().hp, 7961.0);

        // 5. Demolish finished Stone_Wall -> 0.75 refurbish (floor(3 * 0.75) = 2 Stone)
        let refund = sys.demolish_with_refurbish(&reg, wall_id).unwrap();
        assert_eq!(
            refund,
            vec![ItemQty {
                item: stone,
                amount: 2
            }]
        );
        assert!(sys.get(wall_id).unwrap().destructed);

        // Ghost refurbish = 1.0 full refund of fed resources
        let thatch_f = reg.buildable_id("Thatch_Foundation").unwrap();
        let gf = sys
            .place_ghost(
                &reg,
                player,
                thatch_f,
                PlacementQuery::at(Vec3::new(30.0, 0.0, 0.0)),
            )
            .unwrap();
        sys.feed_ghost_resources(
            &reg,
            gf,
            &[ItemQty {
                item: thatch,
                amount: 2,
            }],
        )
        .unwrap();
        let ghost_refund = sys.demolish_with_refurbish(&reg, gf).unwrap();
        assert_eq!(
            ghost_refund,
            vec![ItemQty {
                item: thatch,
                amount: 2
            }]
        );

        // Drain prior demolish fractures before testing foundation collapse cascade
        assert_eq!(sys.tick_fractures(CHAOS_FRACTURE_DELAY_S).len(), 2);

        // Destruction cascades to attached child actors and clears fractures after 2.0 s
        let w2 = sys
            .place_ghost(
                &reg,
                player,
                dummy_wall,
                PlacementQuery::snapped(wall_match.parent_id, wall_match.socket_index),
            )
            .unwrap();
        let fatal = sys.apply_damage(&reg, fid, 125.0).unwrap();
        assert!(fatal.destroyed);
        assert_eq!(fatal.cascaded_children, vec![w2]);
        assert!(sys.get(w2).unwrap().destructed);
        assert_eq!(sys.tick_fractures(1.0).len(), 0);
        assert_eq!(sys.tick_fractures(1.0).len(), 2);
    }

    #[test]
    fn tool_cabinet_20m_authorization_and_keypad_pin_decoupled_from_guilds() {
        let reg = reg();
        let mut sys = BuildingSystem::new();
        let alice = PlayerId(1);
        let bob = PlayerId(2);
        let charlie = PlayerId(3);

        let cabinet_def = reg.buildable_id("Cabinet_Wooden").unwrap();
        let found_def = reg.buildable_id("Dummy_Foundation").unwrap();
        let door_frame = reg.buildable_id("Wooden_Wall_Doorframe").unwrap();
        let door_def = reg.buildable_id("Wooden_Door").unwrap();
        let plank = reg.item_id("Wooden_Plank").unwrap();

        // Unoverlapped areas are always authorized for everyone
        assert!(sys.is_player_authorized_to_build(bob, Vec3::new(0.0, 0.0, 0.0)));

        // Alice places & finishes Tool Cabinet at origin (20.0 m sphere)
        let cab_id = sys
            .place_ghost(&reg, alice, cabinet_def, PlacementQuery::at(Vec3::ZERO))
            .unwrap();
        sys.feed_ghost_resources(
            &reg,
            cab_id,
            &[ItemQty {
                item: plank,
                amount: 3,
            }],
        )
        .unwrap();

        // Inside 20.0 m: Alice authorized, Bob blocked!
        assert!(sys.is_player_authorized_to_build(alice, Vec3::new(10.0, 0.0, 0.0)));
        assert!(!sys.is_player_authorized_to_build(bob, Vec3::new(19.9, 0.0, 0.0)));
        assert!(
            sys.place_ghost(
                &reg,
                bob,
                found_def,
                PlacementQuery::at(Vec3::new(5.0, 0.0, 0.0))
            )
            .is_err()
        );

        // Outside 20.0 m: Bob is authorized!
        assert!(sys.is_player_authorized_to_build(bob, Vec3::new(20.1, 0.0, 0.0)));
        assert!(
            sys.place_ghost(
                &reg,
                bob,
                found_def,
                PlacementQuery::at(Vec3::new(25.0, 0.0, 0.0))
            )
            .is_ok()
        );

        // Authorize Bob -> Bob can build inside 20 m; unauthorized Charlie cannot clear cabinet
        sys.authorize_cabinet(cab_id, bob).unwrap();
        assert!(sys.is_player_authorized_to_build(bob, Vec3::new(10.0, 0.0, 0.0)));
        assert!(sys.clear_cabinet(cab_id, charlie).is_err());

        // Clear cabinet -> everyone must re-authorize
        sys.clear_cabinet(cab_id, alice).unwrap();
        assert!(!sys.is_player_authorized_to_build(bob, Vec3::new(10.0, 0.0, 0.0)));
        assert!(!sys.is_player_authorized_to_build(alice, Vec3::new(10.0, 0.0, 0.0)));

        // Re-authorize Alice, build foundation -> doorframe -> door + KeypadLock
        sys.authorize_cabinet(cab_id, alice).unwrap();
        let fid = sys
            .place_ghost(
                &reg,
                alice,
                found_def,
                PlacementQuery::at(Vec3::new(3.0, 0.0, 0.0)),
            )
            .unwrap();
        let df_match = sys
            .find_best_snap_socket(&reg, door_frame, Vec3::new(3.0, 1.5, 0.875), 0.5)
            .unwrap();
        let df_id = sys
            .place_ghost(
                &reg,
                alice,
                door_frame,
                PlacementQuery::snapped(df_match.parent_id, df_match.socket_index),
            )
            .unwrap();
        assert_ne!(fid, df_id);
        let d_match = sys
            .find_best_snap_socket(&reg, door_def, Vec3::new(3.0, 2.1, 0.88), 1.0)
            .unwrap();
        let door_id = sys
            .place_ghost(
                &reg,
                alice,
                door_def,
                PlacementQuery::snapped(d_match.parent_id, d_match.socket_index),
            )
            .unwrap();
        assert_ne!(fid, door_id);

        sys.attach_lock(door_id, alice).unwrap();
        assert!(sys.can_open_locked(door_id, alice));
        assert!(!sys.can_open_locked(door_id, bob));
        assert!(sys.toggle_door(door_id, bob).is_err());

        // Wrong PIN rejected; default "0000" unlocks for Bob independently of any Guild
        assert!(!sys.try_unlock_with_pin(door_id, bob, "9999").unwrap());
        assert!(!sys.can_open_locked(door_id, bob));
        assert!(sys.try_unlock_with_pin(door_id, bob, DEFAULT_LOCK_PIN).unwrap());
        assert!(sys.can_open_locked(door_id, bob));
        assert!(sys.toggle_door(door_id, bob).unwrap());

        // Owner resets PIN -> non-owner authorizations cleared, custom PIN works
        assert!(sys.reset_pin(door_id, bob, "4242").is_err());
        sys.reset_pin(door_id, alice, "4242").unwrap();
        assert!(!sys.can_open_locked(door_id, bob));
        assert!(!sys.try_unlock_with_pin(door_id, charlie, "0000").unwrap());
        assert!(sys.try_unlock_with_pin(door_id, charlie, "4242").unwrap());
        assert!(sys.can_open_locked(door_id, charlie));

        // Round-trip Wave 3 GlobalSave serialization
        let saved = serde_json::to_string(&sys).expect("BuildingSystem must serialize");
        let restored: BuildingSystem =
            serde_json::from_str(&saved).expect("BuildingSystem must deserialize");
        assert_eq!(sys, restored);
    }

    #[test]
    fn preview_controls_overlapping_cabinets_and_remaining_snap_tags() {
        let reg = reg();

        // 1. Preview state: 5 cm elevation, 5° rotation, 10 m trace limit
        let mut preview = BuildPreviewState::default();
        preview.elevate_up();
        assert!((preview.elevation_offset_m - ELEVATION_STEP_M).abs() < 1e-6);
        preview.elevate_down();
        assert!(preview.elevation_offset_m.abs() < 1e-6);
        preview.rotate_up();
        assert!((preview.yaw_deg - ROTATION_STEP_DEG).abs() < 1e-6);
        preview.rotate_down();
        assert!(preview.yaw_deg.abs() < 1e-6);
        assert!(
            BuildPreviewState::trace_build_point(Vec3::ZERO, Vec3::X, Some(TRACE_BUILD_DISTANCE_M))
                .is_some()
        );
        assert!(
            BuildPreviewState::trace_build_point(
                Vec3::ZERO,
                Vec3::X,
                Some(TRACE_BUILD_DISTANCE_M + 0.01)
            )
            .is_none()
        );

        // 2. Overlapping Tool Cabinets: player must be authorized in ALL overlapping 20 m spheres
        let mut sys = BuildingSystem::new();
        let alice = PlayerId(1);
        let bob = PlayerId(2);
        let cab_def = reg.buildable_id("Cabinet_Wooden").unwrap();
        let plank = reg.item_id("Wooden_Plank").unwrap();

        let cab_a = sys
            .place_ghost(&reg, alice, cab_def, PlacementQuery::at(Vec3::ZERO))
            .unwrap();
        sys.feed_ghost_resources(&reg, cab_a, &[ItemQty { item: plank, amount: 3 }])
            .unwrap();
        sys.authorize_cabinet(cab_a, bob).unwrap();

        // Cabinet B placed at 30 m (outside cab_a's 20 m sphere), overlapping at x = 15 m!
        let cab_b = sys
            .place_ghost(
                &reg,
                alice,
                cab_def,
                PlacementQuery::at(Vec3::new(30.0, 0.0, 0.0)),
            )
            .unwrap();
        sys.feed_ghost_resources(&reg, cab_b, &[ItemQty { item: plank, amount: 3 }])
            .unwrap();

        // At x = 15 m: inside BOTH cab_a (dist 15) and cab_b (dist 15); Bob is in A, NOT in B -> blocked!
        assert!(!sys.is_player_authorized_to_build(bob, Vec3::new(15.0, 0.0, 0.0)));
        assert!(sys.is_player_authorized_to_build(alice, Vec3::new(15.0, 0.0, 0.0)));
        // At x = 5 m: inside cab_a only -> Bob is authorized!
        assert!(sys.is_player_authorized_to_build(bob, Vec3::new(5.0, 0.0, 0.0)));

        // 3. Remaining snap tags: Ceiling, CeilingTriangle, Stairs, Ramp, Door, Window, WallSlope
        let found = reg.buildable_id("Dummy_Foundation").unwrap();
        let f_id = sys
            .place_ghost(
                &reg,
                alice,
                found,
                PlacementQuery::at(Vec3::new(100.0, 0.0, 0.0)),
            )
            .unwrap();
        // Foundation socket 0 is Stairs (`Box`), socket 9 is Ramp (`Ramp1`)
        let stairs = reg.buildable_id("Dummy_Stairs_Spiral").unwrap();
        let ramp = reg.buildable_id("Dummy_Stairs_Ramp").unwrap();
        sys.place_ghost(&reg, alice, stairs, PlacementQuery::snapped(f_id, 0))
            .expect("stairs must snap to Foundation Box(Stairs) socket");
        sys.place_ghost(&reg, alice, ramp, PlacementQuery::snapped(f_id, 9))
            .expect("ramp must snap to Foundation Ramp1 socket");

        // Wall -> Ceiling -> CeilingTriangle
        let wall_def = reg.buildable_id("Dummy_Wall").unwrap();
        let wf_match = sys
            .find_best_snap_socket(&reg, wall_def, Vec3::new(100.0, 1.5, 0.875), 0.5)
            .unwrap();
        let wall_id = sys
            .place_ghost(
                &reg,
                alice,
                wall_def,
                PlacementQuery::snapped(wf_match.parent_id, wf_match.socket_index),
            )
            .unwrap();

        let ceil_def = reg.buildable_id("Dummy_Ceiling").unwrap();
        let c_match = sys
            .find_best_snap_socket(&reg, ceil_def, Vec3::new(100.0, 3.0, 3.875), 2.0)
            .expect("ceiling must snap onto wall Ceiling socket");
        let ceil_id = sys
            .place_ghost(
                &reg,
                alice,
                ceil_def,
                PlacementQuery::snapped(c_match.parent_id, c_match.socket_index),
            )
            .unwrap();

        let c_tri = reg.buildable_id("Dummy_Ceiling_Triangle").unwrap();
        let ct_match = sys
            .find_best_snap_socket(
                &reg,
                c_tri,
                sys.get(ceil_id).unwrap().pos + Vec3::new(0.0, 2.365, 0.0),
                0.5,
            )
            .expect("triangle ceiling must snap onto Ceiling_Triangle socket");
        sys.place_ghost(
            &reg,
            alice,
            c_tri,
            PlacementQuery::snapped(ct_match.parent_id, ct_match.socket_index),
        )
        .unwrap();

        // Windowframe -> Window -> Lock, and Doorframe -> Door
        let win_frame = reg.buildable_id("Dummy_Wall_Windowframe").unwrap();
        let wf2 = sys
            .find_best_snap_socket(&reg, win_frame, Vec3::new(100.0, -1.5, 0.875), 0.5)
            .unwrap();
        let wf2_id = sys
            .place_ghost(
                &reg,
                alice,
                win_frame,
                PlacementQuery::snapped(wf2.parent_id, wf2.socket_index),
            )
            .unwrap();
        let win_def = reg.buildable_id("Dummy_Window").unwrap();
        let w_match = sys
            .find_best_snap_socket(&reg, win_def, sys.get(wf2_id).unwrap().pos, 0.5)
            .expect("window must snap into Windowframe Window socket");
        let win_id = sys
            .place_ghost(
                &reg,
                alice,
                win_def,
                PlacementQuery::snapped(w_match.parent_id, w_match.socket_index),
            )
            .unwrap();
        let lock_def = reg.buildable_id("Defence_Metal_Lock").unwrap();
        sys.place_ghost(&reg, alice, lock_def, PlacementQuery::snapped(win_id, 0))
            .expect("lock must snap onto Window Lock socket");

        // Dirty tracking + authorized demolish check
        let dirty = sys.take_dirty_ids();
        assert!(!dirty.is_empty());
        assert!(sys.take_dirty_ids().is_empty());

        // Check `demolish_authorized` enforces Tool Cabinet auth inside 20 m of cab_b
        let inside_b = sys
            .place_ghost(
                &reg,
                alice,
                found,
                PlacementQuery::at(Vec3::new(32.0, 0.0, 0.0)),
            )
            .unwrap();
        assert!(sys.demolish_authorized(&reg, inside_b, bob).is_err());
        assert!(sys.demolish_authorized(&reg, inside_b, alice).is_ok());

        // Check `PickableLock` socket tag parsed on Gate_Door
        let gate_door = reg.buildable_id("Defence_Wooden_Wall_Gate_Door").unwrap();
        let gd_spec = resolve_buildable(&reg, gate_door).unwrap();
        assert!(gd_spec.sockets[1].accepted_tags.contains(SnapTag::PickableLock));
        let _ = wall_id;
    }
}
