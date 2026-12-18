// SPDX-License-Identifier: MPL-2.0
//! **MST Replication SubSystem, Object Pool, Spatial Optimizers, World Dialogue,
//! Actor Identity, and Dirty-Bit Delta Envelope**
//! (`AC_Replication_SubSystem`, `DefaultEngine.ini::net.MaxRPCPerNetUpdate=10`,
//! `AC_GS_ObjectPool`, `F_ObjectPool_Settings`, `AC_CH_Character_Optimizer`,
//! `AC_PlayerProximity`, `AC_PlayerProximity_DisableCharacter`,
//! `AC_CH_PlayerDistance_Checker`, `AC_CH_WorldDialogue_Manager`, `AC_Actor_Identifier`).
//!
//! Pure-Rust, zero-unsafe, deterministic `bevy_ecs 0.20.1` components, resources, and events.
//! All persistent state structs derive `Serialize, Deserialize` for `GlobalSave`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use bevy_ecs::prelude::{Component, Event, Message, MessageWriter, Query, Res, ResMut, Resource};
use bevy_math::Vec3;
use serde::{Deserialize, Serialize};

use crate::ids::{MstError, PersistentActorId, PlayerId, SimTick};

// ============================================================================
// Exact MST Replication, Pooling & Optimizer Constants
// ============================================================================

/// Maximum cosmetic RPCs drained per client net update (`DefaultEngine.ini::net.MaxRPCPerNetUpdate=10`).
pub const NET_MAX_RPC_PER_UPDATE: u32 = 10;
/// Default cosmetic & actor net relevancy cull radius in meters (`150.0 m` = `15000 cm`).
pub const DEFAULT_NET_CULL_DIST_M: f32 = 150.0;
/// Pickup cosmetic/replication relevancy radius in meters (`40.0 m` = `4000 cm`).
pub const PICKUP_RELEVANCY_RADIUS_M: f32 = 40.0;
/// Equipment cosmetic/replication relevancy radius in meters (`10.0 m` = `1000 cm`).
pub const EQUIPMENT_RELEVANCY_RADIUS_M: f32 = 10.0;
/// Default bounded ring capacity on [`CosmeticReplicationBus`].
pub const DEFAULT_COSMETIC_RING_CAPACITY: usize = 256;

/// `AC_CH_Character_Optimizer` exact distance tier thresholds in meters
/// (`[1000, 1500, 3000, 5500, 7000]` UE cm).
pub const OPTIMIZER_TIER_DISTANCES_M: [f32; 5] = [10.0, 15.0, 30.0, 55.0, 70.0];
/// `AC_CH_Character_Optimizer` distance evaluation cadence in seconds (`1.0 s`).
pub const OPTIMIZER_UPDATE_INTERVAL_S: f32 = 1.0;

/// `AC_PlayerProximity` sphere radius in meters (`3500 cm`).
pub const PROXIMITY_SPHERE_RADIUS_M: f32 = 35.0;
/// `AC_PlayerProximity_DisableCharacter` AI hibernation delay outside sphere (`5.0 s`).
pub const PROXIMITY_DISABLE_DELAY_S: f32 = 5.0;
/// `AC_CH_PlayerDistance_Checker` sampling interval in seconds (`0.5 s`).
pub const PROXIMITY_CHECKER_INTERVAL_S: f32 = 0.5;

/// `AC_CH_WorldDialogue_Manager` proximity bark sphere radius in meters (`300 cm`).
pub const WORLD_DIALOGUE_RADIUS_M: f32 = 3.0;
/// Default per-NPC world dialogue bark cooldown in seconds.
pub const DEFAULT_WORLD_BARK_COOLDOWN_S: f32 = 10.0;

/// Finite sentinel distance used when no players are present (avoids non-JSON `f32::INFINITY`).
const NO_PLAYER_SENTINEL_DIST_M: f32 = 1.0e9;

/// Dirty bit flags for [`EntityNetState`] / [`EntityDelta`].
pub mod dirty_bits {
    /// Entity archetype / kind changed.
    pub const KIND: u32 = 1 << 0;
    /// World position changed.
    pub const POS: u32 = 1 << 1;
    /// Facing yaw angle changed.
    pub const YAW: u32 = 1 << 2;
    /// Health / hitpoints changed.
    pub const HP: u32 = 1 << 3;
    /// Packed gameplay state flags changed.
    pub const STATE_FLAGS: u32 = 1 << 4;
    /// Relevancy parameters (`net_cull_dist_m` or `always_relevant`) changed.
    pub const RELEVANCY: u32 = 1 << 5;
    /// All replicated entity fields marked dirty (used on initial spawn / entering relevancy).
    pub const ALL: u32 = KIND | POS | YAW | HP | STATE_FLAGS | RELEVANCY;
}

// ============================================================================
// 1. AC_Replication_SubSystem — Typed Cosmetic Multicast Bus
// ============================================================================

/// Typed cosmetic multicast event emitted by server gameplay systems (`AC_Replication_SubSystem`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Event, Message)]
pub enum CosmeticEvent {
    /// Play a non-montage animation asset on an actor (`PlayAnimation`).
    PlayAnimation {
        actor: PersistentActorId,
        anim_id: u32,
        play_rate: f32,
    },
    /// Stop active animation playback on an actor (`StopAnimation`).
    StopAnimation { actor: PersistentActorId },
    /// Play an animation montage section (`PlayMontage`).
    PlayMontage {
        actor: PersistentActorId,
        montage_id: u32,
        section: u16,
        play_rate: f32,
        reliable: bool,
    },
    /// Jump or advance to a montage section (`MontageNextSection`).
    MontageNextSection {
        actor: PersistentActorId,
        section: u16,
    },
    /// Stop active montage playback on an actor (`StopMontage`).
    StopMontage { actor: PersistentActorId },
    /// Spawn a 3D world sound at `pos` (`SpawnSoundAtLocation`).
    SpawnSoundAtLocation {
        sound_id: u32,
        pos: Vec3,
        volume: f32,
        pitch: f32,
    },
    /// Attach a sound emitter to a world actor (`AttachSound`).
    AttachSound {
        actor: PersistentActorId,
        sound_id: u32,
        volume: f32,
    },
    /// Stop a previously attached sound on an actor (`StopAttachedSound`).
    StopAttachedSound {
        actor: PersistentActorId,
        sound_id: u32,
    },
    /// Spawn a 2D UI/HUD sound globally (`None`) or for a specific player (`Some`).
    SpawnSound2D {
        sound_id: u32,
        volume: f32,
        target_player: Option<PlayerId>,
    },
    /// Spawn a Niagara/particle VFX burst at world position (`SpawnVfx`).
    SpawnVfx {
        vfx_id: u32,
        pos: Vec3,
        rot_yaw_deg: f32,
        scale: f32,
    },
    /// Spawn a projected surface decal (`SpawnDecal`).
    SpawnDecal {
        decal_id: u32,
        pos: Vec3,
        normal: Vec3,
        size: Vec3,
        lifetime_s: f32,
    },
}

impl CosmeticEvent {
    /// Extract the embedded world position if this variant is inherently spatial.
    #[must_use]
    pub const fn spatial_pos(&self) -> Option<Vec3> {
        match *self {
            Self::SpawnSoundAtLocation { pos, .. }
            | Self::SpawnVfx { pos, .. }
            | Self::SpawnDecal { pos, .. } => Some(pos),
            Self::PlayAnimation { .. }
            | Self::StopAnimation { .. }
            | Self::PlayMontage { .. }
            | Self::MontageNextSection { .. }
            | Self::StopMontage { .. }
            | Self::AttachSound { .. }
            | Self::StopAttachedSound { .. }
            | Self::SpawnSound2D { .. } => None,
        }
    }

    /// Extract the target actor ID if this variant is bound to an actor.
    #[must_use]
    pub const fn actor_id(&self) -> Option<PersistentActorId> {
        match *self {
            Self::PlayAnimation { actor, .. }
            | Self::StopAnimation { actor }
            | Self::PlayMontage { actor, .. }
            | Self::MontageNextSection { actor, .. }
            | Self::StopMontage { actor }
            | Self::AttachSound { actor, .. }
            | Self::StopAttachedSound { actor, .. } => Some(actor),
            Self::SpawnSoundAtLocation { .. }
            | Self::SpawnSound2D { .. }
            | Self::SpawnVfx { .. }
            | Self::SpawnDecal { .. } => None,
        }
    }

    /// Estimated compact payload byte length for bandwidth accounting.
    #[must_use]
    pub const fn wire_bytes(&self) -> usize {
        match self {
            Self::PlayAnimation { .. } => 1 + 4 + 4 + 4,
            Self::StopAnimation { .. } => 1 + 4,
            Self::PlayMontage { .. } => 1 + 4 + 4 + 2 + 4 + 1,
            Self::MontageNextSection { .. } => 1 + 4 + 2,
            Self::StopMontage { .. } => 1 + 4,
            Self::SpawnSoundAtLocation { .. } => 1 + 4 + 12 + 4 + 4,
            Self::AttachSound { .. } => 1 + 4 + 4 + 4,
            Self::StopAttachedSound { .. } => 1 + 4 + 4,
            Self::SpawnSound2D { target_player, .. } => {
                1 + 4 + 4 + 1 + if target_player.is_some() { 4 } else { 0 }
            }
            Self::SpawnVfx { .. } => 1 + 4 + 12 + 4 + 4,
            Self::SpawnDecal { .. } => 1 + 4 + 12 + 12 + 12 + 4,
        }
    }
}

/// Spatial relevancy category controlling distance culling on [`CosmeticReplicationBus`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub enum RelevancyCategory {
    /// Standard gameplay actors & effects (`150.0 m`).
    #[default]
    Default,
    /// Ground pickups and lootable props (`40.0 m`).
    Pickup,
    /// Equipped items, weapon swings, and local foley (`10.0 m`).
    Equipment,
    /// Explicit custom cull radius in meters.
    Custom(f32),
}

impl RelevancyCategory {
    /// Resolve cull distance in meters for this category using bus overrides.
    #[must_use]
    pub fn cull_distance_m(self, bus: &CosmeticReplicationBus) -> f32 {
        match self {
            Self::Default => bus.default_relevancy_m,
            Self::Pickup => bus.pickup_relevancy_m,
            Self::Equipment => bus.equipment_relevancy_m,
            Self::Custom(radius_m) => radius_m.max(0.0),
        }
    }
}

/// Cached actor position and relevancy policy for actor-bound [`CosmeticEvent`]s.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ActorRelevancy {
    /// Current world position in meters.
    pub pos: Vec3,
    /// Relevancy distance category (`150 m` default, `40 m` pickup, `10 m` equipment).
    pub category: RelevancyCategory,
    /// Bypass distance culling for this actor.
    pub always_relevant: bool,
}

impl Default for ActorRelevancy {
    fn default() -> Self {
        Self {
            pos: Vec3::ZERO,
            category: RelevancyCategory::Default,
            always_relevant: false,
        }
    }
}

/// Internal ring entry pairing a [`CosmeticEvent`] with monotonic sequence and culling metadata.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct QueuedCosmeticEvent {
    /// Monotonic event sequence number (`1..`).
    pub seq: u64,
    /// Event payload.
    pub event: CosmeticEvent,
    /// Resolved world-space origin (if spatial or actor-bound with registered position).
    pub pos: Option<Vec3>,
    /// Cull radius category.
    pub category: RelevancyCategory,
    /// If true, skips spatial distance checks for all recipients.
    pub always_relevant: bool,
}

/// Bounded multicast ring/queue implementing MST `AC_Replication_SubSystem` with
/// per-client relevancy culling (`150 m / 40 m / 10 m / always-relevant`) and
/// `DefaultEngine.ini::net.MaxRPCPerNetUpdate=10` throttling.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Resource)]
pub struct CosmeticReplicationBus {
    /// Hard ceiling of cosmetic RPCs delivered per recipient per update (`10`).
    pub net_max_rpc_per_update: u32,
    /// Default spatial relevancy radius in meters (`150.0 m`).
    pub default_relevancy_m: f32,
    /// Pickup spatial relevancy radius in meters (`40.0 m`).
    pub pickup_relevancy_m: f32,
    /// Equipment spatial relevancy radius in meters (`10.0 m`).
    pub equipment_relevancy_m: f32,
    /// Maximum retained events in the ring buffer.
    pub ring_capacity: usize,
    /// Monotonic event sequence generator.
    pub next_seq: u64,
    /// Bounded FIFO ring of queued multicast cosmetic events.
    pub queue: VecDeque<QueuedCosmeticEvent>,
    /// Per-client last inspected/drained sequence cursor.
    pub client_cursors: BTreeMap<PlayerId, u64>,
    /// Known world positions and relevancy policies for actor-bound cosmetic events.
    pub actor_relevancy: BTreeMap<PersistentActorId, ActorRelevancy>,
}

impl Default for CosmeticReplicationBus {
    fn default() -> Self {
        Self::new(DEFAULT_COSMETIC_RING_CAPACITY)
    }
}

impl CosmeticReplicationBus {
    /// Create a new [`CosmeticReplicationBus`] with `net_max_rpc_per_update = 10`
    /// and standard MST relevancy radii (`150 m / 40 m / 10 m`).
    #[must_use]
    pub fn new(ring_capacity: usize) -> Self {
        Self {
            net_max_rpc_per_update: NET_MAX_RPC_PER_UPDATE,
            default_relevancy_m: DEFAULT_NET_CULL_DIST_M,
            pickup_relevancy_m: PICKUP_RELEVANCY_RADIUS_M,
            equipment_relevancy_m: EQUIPMENT_RELEVANCY_RADIUS_M,
            ring_capacity: ring_capacity.max(1),
            next_seq: 1,
            queue: VecDeque::new(),
            client_cursors: BTreeMap::new(),
            actor_relevancy: BTreeMap::new(),
        }
    }

    /// Register or update an actor's position and relevancy policy for actor-bound events.
    pub fn set_actor_relevancy(
        &mut self,
        actor: PersistentActorId,
        pos: Vec3,
        category: RelevancyCategory,
        always_relevant: bool,
    ) {
        self.actor_relevancy.insert(
            actor,
            ActorRelevancy {
                pos,
                category,
                always_relevant,
            },
        );
    }

    /// Remove cached actor relevancy entry when an actor despawns.
    pub fn remove_actor_relevancy(&mut self, actor: PersistentActorId) {
        self.actor_relevancy.remove(&actor);
    }

    /// Queue a [`CosmeticEvent`] using automatic spatial / actor relevancy resolution.
    pub fn emit(&mut self, event: CosmeticEvent) -> u64 {
        let mut pos = event.spatial_pos();
        let mut category = RelevancyCategory::Default;
        let mut always_relevant = false;
        if let Some(actor) = event.actor_id()
            && let Some(actor_rel) = self.actor_relevancy.get(&actor)
        {
            if pos.is_none() {
                pos = Some(actor_rel.pos);
            }
            category = actor_rel.category;
            always_relevant = actor_rel.always_relevant;
        }
        self.emit_with_relevancy(event, pos, category, always_relevant)
    }

    /// Queue a [`CosmeticEvent`] with explicit spatial origin, category, and `always_relevant` override.
    pub fn emit_with_relevancy(
        &mut self,
        event: CosmeticEvent,
        pos: Option<Vec3>,
        category: RelevancyCategory,
        always_relevant: bool,
    ) -> u64 {
        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        let resolved_pos = pos.or_else(|| event.spatial_pos()).or_else(|| {
            event
                .actor_id()
                .and_then(|a| self.actor_relevancy.get(&a).map(|r| r.pos))
        });

        self.queue.push_back(QueuedCosmeticEvent {
            seq,
            event,
            pos: resolved_pos,
            category,
            always_relevant,
        });
        while self.queue.len() > self.ring_capacity {
            self.queue.pop_front();
        }
        seq
    }

    /// Number of events currently retained in the multicast ring.
    #[must_use]
    pub fn len(&self) -> usize {
        self.queue.len()
    }

    /// Whether the multicast ring is currently empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    /// Clear all queued events and reset client cursors.
    pub fn clear(&mut self) {
        self.queue.clear();
        self.client_cursors.clear();
    }

    /// Drain up to `min(max_per_tick, net_max_rpc_per_update)` relevant [`CosmeticEvent`]s
    /// for `recipient_id` at `recipient_pos`.
    ///
    /// Out-of-range events and `SpawnSound2D` events targeting a different player are culled and
    /// their sequence cursor is skipped without consuming the RPC budget.
    pub fn drain_for_client(
        &mut self,
        recipient_id: PlayerId,
        recipient_pos: Vec3,
        max_per_tick: Option<usize>,
    ) -> Vec<CosmeticEvent> {
        let budget = match max_per_tick {
            Some(cap) => cap.min(self.net_max_rpc_per_update as usize),
            None => self.net_max_rpc_per_update as usize,
        };
        if budget == 0 {
            return Vec::new();
        }

        let mut cursor = self.client_cursors.get(&recipient_id).copied().unwrap_or(0);
        let mut out = Vec::with_capacity(budget.min(self.queue.len()));

        for item in &self.queue {
            if item.seq <= cursor {
                continue;
            }
            if !self.is_relevant_for(item, recipient_id, recipient_pos) {
                cursor = item.seq;
                continue;
            }
            out.push(item.event.clone());
            cursor = item.seq;
            if out.len() >= budget {
                break;
            }
        }

        self.client_cursors.insert(recipient_id, cursor);
        out
    }

    fn is_relevant_for(
        &self,
        item: &QueuedCosmeticEvent,
        recipient_id: PlayerId,
        recipient_pos: Vec3,
    ) -> bool {
        if let CosmeticEvent::SpawnSound2D {
            target_player: Some(target),
            ..
        } = item.event
            && target != recipient_id
        {
            return false;
        }
        if item.always_relevant {
            return true;
        }
        if matches!(item.event, CosmeticEvent::SpawnSound2D { .. }) {
            return true;
        }
        let Some(pos) = item.pos else {
            return true;
        };
        let cull_m = item.category.cull_distance_m(self);
        pos.distance_squared(recipient_pos) <= cull_m * cull_m
    }
}

// ============================================================================
// 2. AC_GS_ObjectPool — Pooled Actor Lifecycle & Lifetime Auto-Reclaim
// ============================================================================

/// Network role used by [`ObjectPoolManager`] when deciding whether to pre-allocate pools.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum PoolNetRole {
    /// Dedicated headless server.
    DedicatedServer,
    /// Listen server hosting local player + remote clients.
    #[default]
    ListenServer,
    /// Remote game client.
    Client,
}

/// Pool configuration mirroring MST `F_ObjectPool_Settings`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjectPoolSettings {
    /// Actor or asset class key (e.g. `"BP_Arrow_Projectile"`).
    pub pool_class: String,
    /// Number of instances to pre-allocate when enabled for the current net role.
    pub amount_to_pool: u32,
    /// Maximum active lifetime in seconds before automatic reclaim (`<= 0.0` disables expiry).
    pub max_lifetime_s: f32,
    /// Whether to pre-spawn pool instances on a dedicated server.
    pub create_on_dedicated_server: bool,
    /// Whether to pre-spawn pool instances on a listen server.
    pub create_on_listen_server: bool,
    /// Whether to pre-spawn pool instances on a client.
    pub create_on_client: bool,
}

impl Default for ObjectPoolSettings {
    fn default() -> Self {
        Self {
            pool_class: String::new(),
            amount_to_pool: 100,
            max_lifetime_s: 5.0,
            create_on_dedicated_server: true,
            create_on_listen_server: true,
            create_on_client: true,
        }
    }
}

impl ObjectPoolSettings {
    /// Whether pool instances should be created under `role`.
    #[must_use]
    pub const fn should_create_on(&self, role: PoolNetRole) -> bool {
        match role {
            PoolNetRole::DedicatedServer => self.create_on_dedicated_server,
            PoolNetRole::ListenServer => self.create_on_listen_server,
            PoolNetRole::Client => self.create_on_client,
        }
    }
}

/// Runtime state of a single pooled instance inside [`ObjectPoolManager`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct PooledInstance {
    /// Dense slot handle within the pool class.
    pub handle: u32,
    /// Whether this instance is currently checked out (`true`) or idle (`false`).
    pub active: bool,
    /// Elapsed active time in seconds since [`ObjectPoolManager::acquire`].
    pub age_s: f32,
    /// World spawn/current position in meters.
    pub pos: Vec3,
}

/// Internal per-class pool bucket storing settings, instance slots, and idle FIFO handles.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ObjectPoolBucket {
    /// Pool settings (`F_ObjectPool_Settings`).
    pub settings: ObjectPoolSettings,
    /// Dense slot table indexed by `handle`.
    pub instances: Vec<PooledInstance>,
    /// FIFO queue of inactive instance handles (`Pop First Available Actor`).
    pub inactive_handles: VecDeque<u32>,
}

/// Authoritative object pool manager implementing MST `AC_GS_ObjectPool`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Resource)]
pub struct ObjectPoolManager {
    /// Network role controlling pre-allocation (`DedicatedServer` / `ListenServer` / `Client`).
    pub net_role: PoolNetRole,
    /// Registered class buckets keyed deterministically by `pool_class`.
    pub pools: BTreeMap<String, ObjectPoolBucket>,
}

impl Default for ObjectPoolManager {
    fn default() -> Self {
        Self::with_role(PoolNetRole::ListenServer)
    }
}

impl ObjectPoolManager {
    /// Create a new [`ObjectPoolManager`] with default [`PoolNetRole::ListenServer`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a new [`ObjectPoolManager`] configured for a specific [`PoolNetRole`].
    #[must_use]
    pub fn with_role(net_role: PoolNetRole) -> Self {
        Self {
            net_role,
            pools: BTreeMap::new(),
        }
    }

    /// Register (or re-initialize) an object pool matching `settings`.
    /// Returns the number of pre-allocated inactive instances.
    pub fn register_pool(&mut self, settings: ObjectPoolSettings) -> Result<usize, MstError> {
        if settings.pool_class.trim().is_empty() {
            return Err(MstError::RuleViolation(
                "ObjectPoolSettings::pool_class cannot be empty".to_string(),
            ));
        }

        let count = if settings.should_create_on(self.net_role) {
            settings.amount_to_pool as usize
        } else {
            0
        };
        let mut instances = Vec::with_capacity(count);
        let mut inactive_handles = VecDeque::with_capacity(count);
        for idx in 0..count {
            let handle = idx as u32;
            instances.push(PooledInstance {
                handle,
                active: false,
                age_s: 0.0,
                pos: Vec3::ZERO,
            });
            inactive_handles.push_back(handle);
        }

        let key = settings.pool_class.clone();
        self.pools.insert(
            key,
            ObjectPoolBucket {
                settings,
                instances,
                inactive_handles,
            },
        );
        Ok(count)
    }

    /// Acquire an inactive instance from `class`, activate it at `pos`, and return its `handle`.
    pub fn acquire(&mut self, class: &str, pos: Vec3) -> Result<u32, MstError> {
        let bucket = self.pools.get_mut(class).ok_or_else(|| MstError::UnknownId {
            kind: "pool_class",
            key: class.to_string(),
        })?;
        let Some(handle) = bucket.inactive_handles.pop_front() else {
            return Err(MstError::RuleViolation(format!(
                "Object pool '{class}' exhausted (capacity {})",
                bucket.instances.len()
            )));
        };
        let inst = bucket
            .instances
            .get_mut(handle as usize)
            .ok_or_else(|| MstError::RuleViolation(format!("Invalid pool handle {handle}")))?;
        inst.active = true;
        inst.age_s = 0.0;
        inst.pos = pos;
        Ok(handle)
    }

    /// Return an active pooled instance back to the inactive queue (`Return Actor To Pool`).
    pub fn release(&mut self, class: &str, handle: u32) -> Result<(), MstError> {
        let bucket = self.pools.get_mut(class).ok_or_else(|| MstError::UnknownId {
            kind: "pool_class",
            key: class.to_string(),
        })?;
        let inst = bucket
            .instances
            .get_mut(handle as usize)
            .ok_or_else(|| MstError::RuleViolation(format!("Unknown handle {handle} in '{class}'")))?;
        if !inst.active {
            return Err(MstError::RuleViolation(format!(
                "Handle {handle} in '{class}' is already inactive"
            )));
        }
        inst.active = false;
        inst.age_s = 0.0;
        bucket.inactive_handles.push_back(handle);
        Ok(())
    }

    /// Advance active lifetimes by `dt_s` and auto-reclaim any instances that reach `max_lifetime_s`.
    /// Returns `(pool_class, handle)` pairs reclaimed during this step.
    pub fn tick_lifetimes(&mut self, dt_s: f32) -> Vec<(String, u32)> {
        if dt_s <= 0.0 || !dt_s.is_finite() {
            return Vec::new();
        }
        let mut reclaimed = Vec::new();
        for (class_name, bucket) in &mut self.pools {
            let max_life = bucket.settings.max_lifetime_s;
            if max_life <= 0.0 {
                continue;
            }
            for inst in &mut bucket.instances {
                if !inst.active {
                    continue;
                }
                inst.age_s += dt_s;
                if inst.age_s + 1e-6 >= max_life {
                    inst.active = false;
                    inst.age_s = 0.0;
                    bucket.inactive_handles.push_back(inst.handle);
                    reclaimed.push((class_name.clone(), inst.handle));
                }
            }
        }
        reclaimed
    }

    /// Count active (checked-out) instances for `class`.
    #[must_use]
    pub fn active_count(&self, class: &str) -> usize {
        self.pools
            .get(class)
            .map_or(0, |b| b.instances.len().saturating_sub(b.inactive_handles.len()))
    }

    /// Count idle (available) instances for `class`.
    #[must_use]
    pub fn inactive_count(&self, class: &str) -> usize {
        self.pools.get(class).map_or(0, |b| b.inactive_handles.len())
    }

    /// Inspect a pooled instance by `class` and `handle`.
    #[must_use]
    pub fn instance(&self, class: &str, handle: u32) -> Option<&PooledInstance> {
        self.pools
            .get(class)
            .and_then(|b| b.instances.get(handle as usize))
    }
}

// ============================================================================
// 3. AC_CH_Character_Optimizer & AC_PlayerProximity Hibernation
// ============================================================================

/// Distance-driven simulation & skeletal tick-rate dormancy tiers from MST `AC_CH_Character_Optimizer`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum OptimizerTier {
    /// `<= 10.0 m` (`1000 cm`): full `60 Hz` tick rate (every tick).
    #[default]
    Tier0Full60Hz,
    /// `10.0..=15.0 m` (`1000..=1500 cm`): `30 Hz` tick rate (every 2nd tick).
    Tier1Near30Hz,
    /// `15.0..=30.0 m` (`1500..=3000 cm`): `15 Hz` tick rate (every 4th tick).
    Tier2Mid15Hz,
    /// `30.0..=55.0 m` (`3000..=5500 cm`): `5 Hz` tick rate (every 12th tick).
    Tier3Far5Hz,
    /// `55.0..=70.0 m` (`5500..=7000 cm`): `2 Hz` tick rate (every 30th tick).
    Tier4Distant2Hz,
    /// `> 70.0 m` (`> 7000 cm`): dormant (`0 Hz`, skipped).
    Tier5Dormant,
}

impl OptimizerTier {
    /// Classify distance `dist_m` using default MST `AC_CH_Character_Optimizer` thresholds
    /// (`[10.0, 15.0, 30.0, 55.0, 70.0]` meters).
    #[must_use]
    pub fn from_distance_m(dist_m: f32) -> Self {
        Self::from_distance_with_thresholds(dist_m, OPTIMIZER_TIER_DISTANCES_M)
    }

    /// Classify distance `dist_m` against custom 5-tier distance thresholds `[t0, t1, t2, t3, t4]`.
    #[must_use]
    pub fn from_distance_with_thresholds(dist_m: f32, thresholds: [f32; 5]) -> Self {
        if dist_m <= thresholds[0] {
            Self::Tier0Full60Hz
        } else if dist_m <= thresholds[1] {
            Self::Tier1Near30Hz
        } else if dist_m <= thresholds[2] {
            Self::Tier2Mid15Hz
        } else if dist_m <= thresholds[3] {
            Self::Tier3Far5Hz
        } else if dist_m <= thresholds[4] {
            Self::Tier4Distant2Hz
        } else {
            Self::Tier5Dormant
        }
    }

    /// Tick stride relative to `SimTick::FIXED_HZ = 60` (`None` when dormant).
    #[must_use]
    pub const fn tick_stride(self) -> Option<u64> {
        match self {
            Self::Tier0Full60Hz => Some(1),
            Self::Tier1Near30Hz => Some(2),
            Self::Tier2Mid15Hz => Some(4),
            Self::Tier3Far5Hz => Some(12),
            Self::Tier4Distant2Hz => Some(30),
            Self::Tier5Dormant => None,
        }
    }

    /// Target simulation frequency in Hz at canonical `60 Hz` base rate.
    #[must_use]
    pub const fn target_hz(self) -> u32 {
        match self {
            Self::Tier0Full60Hz => 60,
            Self::Tier1Near30Hz => 30,
            Self::Tier2Mid15Hz => 15,
            Self::Tier3Far5Hz => 5,
            Self::Tier4Distant2Hz => 2,
            Self::Tier5Dormant => 0,
        }
    }

    /// Whether an actor in this tier should execute its logic tick at `tick`.
    #[must_use]
    pub const fn should_tick_at(self, tick: SimTick) -> bool {
        match self.tick_stride() {
            Some(stride) => tick.0.is_multiple_of(stride),
            None => false,
        }
    }
}

/// Per-character distance optimizer mirroring MST `AC_CH_Character_Optimizer`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Component)]
pub struct CharacterOptimizer {
    /// Tier cutoff radii in meters (`[10.0, 15.0, 30.0, 55.0, 70.0]`).
    pub tier_distances_m: [f32; 5],
    /// Evaluation interval in seconds (`1.0 s`).
    pub update_interval_s: f32,
    /// Elapsed accumulator since last distance evaluation.
    pub accumulator_s: f32,
    /// Cached nearest player distance in meters.
    pub nearest_player_dist_m: f32,
    /// Active dormancy/tick-throttling tier.
    pub current_tier: OptimizerTier,
}

impl Default for CharacterOptimizer {
    fn default() -> Self {
        Self {
            tier_distances_m: OPTIMIZER_TIER_DISTANCES_M,
            update_interval_s: OPTIMIZER_UPDATE_INTERVAL_S,
            // Start ready so the first update immediately classifies the character's initial tier.
            accumulator_s: OPTIMIZER_UPDATE_INTERVAL_S,
            nearest_player_dist_m: NO_PLAYER_SENTINEL_DIST_M,
            current_tier: OptimizerTier::Tier5Dormant,
        }
    }
}

impl CharacterOptimizer {
    /// Create a [`CharacterOptimizer`] with exact MST defaults (`10/15/30/55/70 m`, `1.0 s`).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Advance accumulator by `dt_s` and re-evaluate tier every `update_interval_s` (`1.0 s`).
    pub fn update(
        &mut self,
        actor_pos: Vec3,
        player_positions: &[Vec3],
        dt_s: f32,
    ) -> OptimizerTier {
        if dt_s > 0.0 && dt_s.is_finite() {
            self.accumulator_s += dt_s;
        }
        let interval = self.update_interval_s.max(0.0);
        if self.accumulator_s + 1e-6 >= interval {
            if interval > 0.0 {
                self.accumulator_s = (self.accumulator_s - interval).rem_euclid(interval);
            } else {
                self.accumulator_s = 0.0;
            }
            return self.evaluate_now(actor_pos, player_positions);
        }
        self.current_tier
    }

    /// Immediately compute nearest player distance and update [`OptimizerTier`].
    pub fn evaluate_now(&mut self, actor_pos: Vec3, player_positions: &[Vec3]) -> OptimizerTier {
        let min_dist = nearest_distance_m(actor_pos, player_positions);
        self.nearest_player_dist_m = min_dist;
        self.current_tier =
            OptimizerTier::from_distance_with_thresholds(min_dist, self.tier_distances_m);
        self.current_tier
    }

    /// Whether this character should tick at fixed simulation `tick`.
    #[must_use]
    pub const fn should_tick_at(&self, tick: SimTick) -> bool {
        self.current_tier.should_tick_at(tick)
    }
}

/// Per-NPC/AI proximity tracking state (`AC_PlayerProximity` + `AC_PlayerProximity_DisableCharacter`).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Component)]
pub struct ProximityActorState {
    /// Persistent actor ID of the tracked NPC/AI.
    pub actor_id: PersistentActorId,
    /// Current world position in meters.
    pub pos: Vec3,
    /// Last sampled distance to the nearest player in meters.
    pub nearest_player_dist_m: f32,
    /// Whether at least one player is currently inside `sphere_radius_m` (`35.0 m`).
    pub player_in_range: bool,
    /// Continuous time spent with no player inside the proximity sphere.
    pub outside_elapsed_s: f32,
    /// Whether the AI/actor is currently hibernated (ticking disabled).
    pub hibernating: bool,
}

/// Transition emitted by [`ProximityHibernator::tick`] when an actor sleeps or wakes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Event, Message)]
pub enum ProximityTransition {
    /// Actor had no player within `35.0 m` for `5.0 s` and entered AI hibernation.
    Hibernated(PersistentActorId),
    /// A player entered `35.0 m` and woke the hibernating AI immediately.
    Woke(PersistentActorId),
}

/// Manager implementing MST `AC_PlayerProximity` + `AC_PlayerProximity_DisableCharacter`
/// (`35.0 m` sphere, `5.0 s` disable delay, `0.5 s` distance checker interval, instant wake).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Resource)]
pub struct ProximityHibernator {
    /// Trigger sphere radius in meters (`35.0 m`).
    pub sphere_radius_m: f32,
    /// Continuous outside duration required before hibernation (`5.0 s`).
    pub disable_delay_s: f32,
    /// Distance sampling cadence in seconds (`0.5 s`).
    pub distance_checker_interval_s: f32,
    /// Accumulated elapsed time toward next distance check.
    pub checker_elapsed_s: f32,
    /// Tracked NPC/AI actors keyed deterministically by [`PersistentActorId`].
    pub actors: BTreeMap<PersistentActorId, ProximityActorState>,
}

impl Default for ProximityHibernator {
    fn default() -> Self {
        Self::new()
    }
}

impl ProximityHibernator {
    /// Create a [`ProximityHibernator`] with exact MST defaults (`35.0 m`, `5.0 s`, `0.5 s`).
    #[must_use]
    pub fn new() -> Self {
        Self {
            sphere_radius_m: PROXIMITY_SPHERE_RADIUS_M,
            disable_delay_s: PROXIMITY_DISABLE_DELAY_S,
            distance_checker_interval_s: PROXIMITY_CHECKER_INTERVAL_S,
            checker_elapsed_s: 0.0,
            actors: BTreeMap::new(),
        }
    }

    /// Register an NPC/AI actor for proximity hibernation tracking (starts awake).
    pub fn register_actor(&mut self, actor_id: PersistentActorId, pos: Vec3) {
        self.actors.insert(
            actor_id,
            ProximityActorState {
                actor_id,
                pos,
                nearest_player_dist_m: NO_PLAYER_SENTINEL_DIST_M,
                player_in_range: false,
                outside_elapsed_s: 0.0,
                hibernating: false,
            },
        );
    }

    /// Update a tracked actor's world position.
    pub fn update_actor_pos(&mut self, actor_id: PersistentActorId, pos: Vec3) {
        if let Some(state) = self.actors.get_mut(&actor_id) {
            state.pos = pos;
        }
    }

    /// Remove an actor from proximity hibernation tracking.
    pub fn unregister_actor(&mut self, actor_id: PersistentActorId) -> Option<ProximityActorState> {
        self.actors.remove(&actor_id)
    }

    /// Query whether `actor_id` is currently hibernating (`true`) or awake (`false`).
    #[must_use]
    pub fn is_hibernating(&self, actor_id: PersistentActorId) -> bool {
        self.actors.get(&actor_id).is_some_and(|s| s.hibernating)
    }

    /// Advance proximity checks by `dt_s` against live player positions.
    ///
    /// - Entering `<= sphere_radius_m` (`35.0 m`) wakes hibernating actors **immediately**
    ///   (matching `SphereComponent::OnComponentBeginOverlap`) and resets `outside_elapsed_s`.
    /// - Distance sampling runs every `distance_checker_interval_s` (`0.5 s`); staying outside
    ///   for `disable_delay_s` (`5.0 s`) transitions the AI to `hibernating = true`.
    pub fn tick(
        &mut self,
        dt_s: f32,
        players: &[(PlayerId, Vec3)],
    ) -> Vec<ProximityTransition> {
        let mut transitions = Vec::new();
        let radius_sq = self.sphere_radius_m * self.sphere_radius_m;

        // 1. Immediate sphere begin-overlap wake check so returning players wake AI with 0 frame lag.
        for (&actor_id, state) in &mut self.actors {
            let min_dist_sq = nearest_player_dist_sq(state.pos, players);
            if min_dist_sq <= radius_sq {
                state.nearest_player_dist_m = min_dist_sq.sqrt();
                state.player_in_range = true;
                state.outside_elapsed_s = 0.0;
                if state.hibernating {
                    state.hibernating = false;
                    transitions.push(ProximityTransition::Woke(actor_id));
                }
            }
        }

        if dt_s <= 0.0 || !dt_s.is_finite() {
            return transitions;
        }

        // 2. Periodic AC_CH_PlayerDistance_Checker (`0.5 s` interval) tracking outside dwell time.
        let interval = self.distance_checker_interval_s.max(0.01);
        self.checker_elapsed_s += dt_s;
        while self.checker_elapsed_s + 1e-5 >= interval {
            self.checker_elapsed_s = (self.checker_elapsed_s - interval).max(0.0);
            for (&actor_id, state) in &mut self.actors {
                let min_dist_sq = nearest_player_dist_sq(state.pos, players);
                state.nearest_player_dist_m = if min_dist_sq.is_finite() {
                    min_dist_sq.sqrt()
                } else {
                    NO_PLAYER_SENTINEL_DIST_M
                };
                if min_dist_sq <= radius_sq {
                    state.player_in_range = true;
                    state.outside_elapsed_s = 0.0;
                    if state.hibernating {
                        state.hibernating = false;
                        transitions.push(ProximityTransition::Woke(actor_id));
                    }
                } else {
                    state.player_in_range = false;
                    state.outside_elapsed_s += interval;
                    if !state.hibernating && state.outside_elapsed_s + 1e-5 >= self.disable_delay_s {
                        state.hibernating = true;
                        transitions.push(ProximityTransition::Hibernated(actor_id));
                    }
                }
            }
        }

        transitions
    }
}

// ============================================================================
// 4. AC_CH_WorldDialogue_Manager & AC_Actor_Identifier
// ============================================================================

/// Proximity bark event emitted by [`WorldDialogueManager`] when a player enters within `3.0 m`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Event, Message)]
pub struct WorldBarkEvent {
    /// Speaking NPC persistent actor identifier.
    pub npc_id: PersistentActorId,
    /// Player who triggered the `3.0 m` proximity sphere.
    pub listener_player: PlayerId,
    /// Localization/dialogue line tag (e.g. `"Dialogue.Bark.Greeting"`).
    pub line_tag: String,
    /// Subtitle / spoken text line.
    pub text: String,
}

/// One authored bark line entry for an NPC.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BarkLine {
    /// Localization/dialogue line tag.
    pub line_tag: String,
    /// Spoken line text.
    pub text: String,
}

/// Per-NPC bark configuration and cooldown runtime state.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NpcDialogueEntry {
    /// Speaking NPC persistent actor identifier.
    pub npc_id: PersistentActorId,
    /// NPC world position in meters.
    pub pos: Vec3,
    /// Per-NPC cooldown between triggered barks in seconds.
    pub cooldown_s: f32,
    /// Seconds remaining before another bark can fire.
    pub cooldown_remaining_s: f32,
    /// Ordered bark lines rotated deterministically on each trigger.
    pub lines: Vec<BarkLine>,
    /// Next bark line cursor index.
    pub next_line_index: usize,
    /// Set of players currently inside the `3.0 m` sphere (for enter-edge detection).
    pub players_inside: BTreeSet<PlayerId>,
}

/// Proximity NPC bark system implementing MST `AC_CH_WorldDialogue_Manager` (`3.0 m` radius).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Resource)]
pub struct WorldDialogueManager {
    /// Proximity bark trigger radius in meters (`3.0 m`).
    pub proximity_radius_m: f32,
    /// Registered NPC dialogue entries keyed by [`PersistentActorId`].
    pub npcs: BTreeMap<PersistentActorId, NpcDialogueEntry>,
}

impl Default for WorldDialogueManager {
    fn default() -> Self {
        Self::new()
    }
}

impl WorldDialogueManager {
    /// Create a [`WorldDialogueManager`] with MST default `proximity_radius_m = 3.0`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            proximity_radius_m: WORLD_DIALOGUE_RADIUS_M,
            npcs: BTreeMap::new(),
        }
    }

    /// Register an NPC with its position, bark cooldown, and bark lines.
    pub fn register_npc(
        &mut self,
        npc_id: PersistentActorId,
        pos: Vec3,
        cooldown_s: f32,
        lines: Vec<BarkLine>,
    ) {
        self.npcs.insert(
            npc_id,
            NpcDialogueEntry {
                npc_id,
                pos,
                cooldown_s: cooldown_s.max(0.0),
                cooldown_remaining_s: 0.0,
                lines,
                next_line_index: 0,
                players_inside: BTreeSet::new(),
            },
        );
    }

    /// Append a bark line to an already-registered NPC.
    pub fn add_line(
        &mut self,
        npc_id: PersistentActorId,
        line_tag: impl Into<String>,
        text: impl Into<String>,
    ) -> Result<(), MstError> {
        let entry = self.npcs.get_mut(&npc_id).ok_or_else(|| MstError::UnknownId {
            kind: "npc_dialogue",
            key: format!("{}", npc_id.0),
        })?;
        entry.lines.push(BarkLine {
            line_tag: line_tag.into(),
            text: text.into(),
        });
        Ok(())
    }

    /// Update an NPC's world position.
    pub fn update_npc_pos(&mut self, npc_id: PersistentActorId, pos: Vec3) {
        if let Some(entry) = self.npcs.get_mut(&npc_id) {
            entry.pos = pos;
        }
    }

    /// Advance cooldowns by `dt_s` and emit [`WorldBarkEvent`]s when players enter within `3.0 m`.
    pub fn tick(&mut self, dt_s: f32, players: &[(PlayerId, Vec3)]) -> Vec<WorldBarkEvent> {
        let mut events = Vec::new();
        let radius_sq = self.proximity_radius_m * self.proximity_radius_m;
        let dt = if dt_s > 0.0 && dt_s.is_finite() { dt_s } else { 0.0 };

        for (&npc_id, entry) in &mut self.npcs {
            if entry.cooldown_remaining_s > 0.0 && dt > 0.0 {
                entry.cooldown_remaining_s = (entry.cooldown_remaining_s - dt).max(0.0);
            }

            // Sort candidates by squared distance ascending, tie-breaking on PlayerId for determinism.
            let mut inside_players: Vec<(f32, PlayerId)> = players
                .iter()
                .filter_map(|&(pid, ppos)| {
                    let d_sq = entry.pos.distance_squared(ppos);
                    (d_sq <= radius_sq).then_some((d_sq, pid))
                })
                .collect();
            inside_players.sort_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

            let inside_set: BTreeSet<PlayerId> = inside_players.iter().map(|&(_, pid)| pid).collect();

            for &(_, pid) in &inside_players {
                let newly_entered = !entry.players_inside.contains(&pid);
                if newly_entered && entry.cooldown_remaining_s <= 0.0 && !entry.lines.is_empty() {
                    let idx = entry.next_line_index % entry.lines.len();
                    let line = &entry.lines[idx];
                    events.push(WorldBarkEvent {
                        npc_id,
                        listener_player: pid,
                        line_tag: line.line_tag.clone(),
                        text: line.text.clone(),
                    });
                    entry.next_line_index = (idx + 1) % entry.lines.len();
                    entry.cooldown_remaining_s = entry.cooldown_s;
                }
            }

            entry.players_inside = inside_set;
        }

        events
    }
}

/// Directed faction relationship resolved by [`ActorIdentity::relation_to`]
/// (`BFL_Actor_Identifier::Get Relationship Status Between Actors`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum AffiliationRelation {
    /// Actors share an affiliation or `other` matches `friendly_affiliations`.
    Friendly,
    /// `other` matches `enemy_affiliations` (and is not friendly).
    Hostile,
    /// No matching friendly or hostile affiliations.
    #[default]
    Neutral,
}

/// Actor faction/affiliation component matching MST `AC_Actor_Identifier`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, Component)]
pub struct ActorIdentity {
    /// Identity tag string (e.g. `"Actor.NPC.Merchant"`).
    pub actor_id_tag: String,
    /// Human-readable display name.
    pub display_name: String,
    /// Active affiliation tag IDs belonging to this actor (`OwnAffiliation`).
    pub own_affiliations: Vec<u32>,
    /// Active affiliation tag IDs this actor treats as friendly (`FriendlyAffiliation`).
    pub friendly_affiliations: Vec<u32>,
    /// Active affiliation tag IDs this actor treats as hostile (`EnemyAffiliation`).
    pub enemy_affiliations: Vec<u32>,
    /// Cached default `own_affiliations` restored by [`Self::reset_to_defaults`].
    #[serde(default)]
    pub default_own_affiliations: Vec<u32>,
    /// Cached default `friendly_affiliations` restored by [`Self::reset_to_defaults`].
    #[serde(default)]
    pub default_friendly_affiliations: Vec<u32>,
    /// Cached default `enemy_affiliations` restored by [`Self::reset_to_defaults`].
    #[serde(default)]
    pub default_enemy_affiliations: Vec<u32>,
}

impl ActorIdentity {
    /// Construct a new [`ActorIdentity`], caching the provided affiliations as defaults for
    /// [`Self::reset_to_defaults`].
    #[must_use]
    pub fn new(
        actor_id_tag: impl Into<String>,
        display_name: impl Into<String>,
        own_affiliations: Vec<u32>,
        friendly_affiliations: Vec<u32>,
        enemy_affiliations: Vec<u32>,
    ) -> Self {
        Self {
            actor_id_tag: actor_id_tag.into(),
            display_name: display_name.into(),
            default_own_affiliations: own_affiliations.clone(),
            default_friendly_affiliations: friendly_affiliations.clone(),
            default_enemy_affiliations: enemy_affiliations.clone(),
            own_affiliations,
            friendly_affiliations,
            enemy_affiliations,
        }
    }

    /// Evaluate directed relationship from `self`'s perspective toward `other`
    /// (`BFL_Actor_Identifier::Get Relationship Status Between Actors`).
    ///
    /// Precedence matches MST literally: shared `own_affiliations` or explicit
    /// `friendly_affiliations` are checked first, then `enemy_affiliations`, else `Neutral`.
    #[must_use]
    pub fn relation_to(&self, other: &Self) -> AffiliationRelation {
        let is_shared_own = self
            .own_affiliations
            .iter()
            .any(|id| other.own_affiliations.contains(id));
        if is_shared_own {
            return AffiliationRelation::Friendly;
        }
        let is_explicit_friendly = self
            .friendly_affiliations
            .iter()
            .any(|id| other.own_affiliations.contains(id));
        if is_explicit_friendly {
            return AffiliationRelation::Friendly;
        }
        let is_hostile = self
            .enemy_affiliations
            .iter()
            .any(|id| other.own_affiliations.contains(id));
        if is_hostile {
            return AffiliationRelation::Hostile;
        }
        AffiliationRelation::Neutral
    }

    /// Restore `own_affiliations`, `friendly_affiliations`, and `enemy_affiliations`
    /// back to their cached defaults (`Reset To Defaults`).
    pub fn reset_to_defaults(&mut self) {
        self.own_affiliations = self.default_own_affiliations.clone();
        self.friendly_affiliations = self.default_friendly_affiliations.clone();
        self.enemy_affiliations = self.default_enemy_affiliations.clone();
    }

    /// Add an own affiliation ID (deduplicated).
    pub fn add_own_affiliation(&mut self, id: u32) {
        push_unique(&mut self.own_affiliations, id);
    }

    /// Remove an own affiliation ID.
    pub fn remove_own_affiliation(&mut self, id: u32) {
        self.own_affiliations.retain(|&v| v != id);
    }

    /// Add a friendly affiliation ID (deduplicated).
    pub fn add_friendly_affiliation(&mut self, id: u32) {
        push_unique(&mut self.friendly_affiliations, id);
    }

    /// Remove a friendly affiliation ID.
    pub fn remove_friendly_affiliation(&mut self, id: u32) {
        self.friendly_affiliations.retain(|&v| v != id);
    }

    /// Add an enemy affiliation ID (deduplicated).
    pub fn add_enemy_affiliation(&mut self, id: u32) {
        push_unique(&mut self.enemy_affiliations, id);
    }

    /// Remove an enemy affiliation ID.
    pub fn remove_enemy_affiliation(&mut self, id: u32) {
        self.enemy_affiliations.retain(|&v| v != id);
    }
}

// ============================================================================
// 5. Dirty-Bit Delta Replication Envelope (DeltaReplicationLog)
// ============================================================================

/// Replicated entity snapshot state with dirty bitmask and spatial culling metadata.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Component)]
pub struct EntityNetState {
    /// Stable world actor identifier.
    pub actor_id: PersistentActorId,
    /// Replicated archetype kind ID.
    pub kind: u16,
    /// World position in meters.
    pub pos: Vec3,
    /// Facing yaw rotation in degrees.
    pub yaw_deg: f32,
    /// Current hitpoints.
    pub hp: f32,
    /// Packed gameplay/replication status bitflags.
    pub state_flags: u32,
    /// Accumulated dirty field bitmask (`dirty_bits::*`).
    pub dirty_mask: u32,
    /// Most recent tick on which any replicated field changed.
    pub last_changed_tick: SimTick,
    /// Maximum distance in meters at which this actor replicates (`150.0 m` default).
    pub net_cull_dist_m: f32,
    /// If true, replicates regardless of distance (`bAlwaysRelevant`).
    pub always_relevant: bool,
}

impl EntityNetState {
    /// Create a new [`EntityNetState`] with default `150.0 m` cull radius and all dirty bits set.
    #[must_use]
    pub fn new(actor_id: PersistentActorId, kind: u16, pos: Vec3, hp: f32) -> Self {
        Self {
            actor_id,
            kind,
            pos,
            yaw_deg: 0.0,
            hp,
            state_flags: 0,
            dirty_mask: dirty_bits::ALL,
            last_changed_tick: SimTick(1),
            net_cull_dist_m: DEFAULT_NET_CULL_DIST_M,
            always_relevant: false,
        }
    }

    /// Whether this entity is relevant to a client at `recipient_pos`.
    #[must_use]
    pub fn is_relevant_to(&self, recipient_pos: Vec3) -> bool {
        if self.always_relevant {
            return true;
        }
        let cull = self.net_cull_dist_m.max(0.0);
        self.pos.distance_squared(recipient_pos) <= cull * cull
    }

    /// Compare core replicated gameplay state (ignoring server dirty bookkeeping).
    #[must_use]
    pub fn state_equals(&self, other: &Self) -> bool {
        self.actor_id == other.actor_id
            && self.kind == other.kind
            && self.pos == other.pos
            && self.yaw_deg == other.yaw_deg
            && self.hp == other.hp
            && self.state_flags == other.state_flags
            && self.net_cull_dist_m == other.net_cull_dist_m
            && self.always_relevant == other.always_relevant
    }
}

/// Dirty-only field delta transmitted for a single mutated or newly relevant actor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EntityDelta {
    /// Target actor identifier.
    pub actor_id: PersistentActorId,
    /// Bitmask of fields included in this delta (`dirty_bits::*`).
    pub dirty_mask: u32,
    /// Present when `dirty_bits::KIND` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<u16>,
    /// Present when `dirty_bits::POS` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pos: Option<Vec3>,
    /// Present when `dirty_bits::YAW` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub yaw_deg: Option<f32>,
    /// Present when `dirty_bits::HP` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hp: Option<f32>,
    /// Present when `dirty_bits::STATE_FLAGS` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state_flags: Option<u32>,
    /// Present when `dirty_bits::RELEVANCY` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub net_cull_dist_m: Option<f32>,
    /// Present when `dirty_bits::RELEVANCY` is set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub always_relevant: Option<bool>,
}

impl EntityDelta {
    /// Build an [`EntityDelta`] carrying only fields specified by `mask`.
    #[must_use]
    pub fn from_state(state: &EntityNetState, mask: u32) -> Self {
        Self {
            actor_id: state.actor_id,
            dirty_mask: mask,
            kind: (mask & dirty_bits::KIND != 0).then_some(state.kind),
            pos: (mask & dirty_bits::POS != 0).then_some(state.pos),
            yaw_deg: (mask & dirty_bits::YAW != 0).then_some(state.yaw_deg),
            hp: (mask & dirty_bits::HP != 0).then_some(state.hp),
            state_flags: (mask & dirty_bits::STATE_FLAGS != 0).then_some(state.state_flags),
            net_cull_dist_m: (mask & dirty_bits::RELEVANCY != 0)
                .then_some(state.net_cull_dist_m),
            always_relevant: (mask & dirty_bits::RELEVANCY != 0)
                .then_some(state.always_relevant),
        }
    }

    /// Compact wire payload size in bytes (4B actor_id + 1B mask + only mutated field bytes).
    #[must_use]
    pub const fn wire_bytes(&self) -> usize {
        let mut bytes = 4 + 1;
        if self.kind.is_some() {
            bytes += 2;
        }
        if self.pos.is_some() {
            bytes += 12;
        }
        if self.yaw_deg.is_some() {
            bytes += 4;
        }
        if self.hp.is_some() {
            bytes += 4;
        }
        if self.state_flags.is_some() {
            bytes += 4;
        }
        if self.net_cull_dist_m.is_some() {
            bytes += 4;
        }
        if self.always_relevant.is_some() {
            bytes += 1;
        }
        bytes
    }
}

/// Bandwidth-minimized replication delta envelope sent from server to a single client.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeltaSnapshot {
    /// Server simulation tick at snapshot generation.
    pub tick: SimTick,
    /// Client baseline tick this delta builds upon (`SimTick(0)` for initial join).
    pub from_tick: SimTick,
    /// Dirty-only entity updates relevant to this recipient.
    pub updates: Vec<EntityDelta>,
    /// Despawned or out-of-range actor IDs removed from this client's view.
    pub removed_ids: Vec<PersistentActorId>,
    /// Relevant cosmetic multicast events up to `net.MaxRPCPerNetUpdate=10`.
    pub cosmetics: Vec<CosmeticEvent>,
}

impl DeltaSnapshot {
    /// True when zero entity updates, zero removals, and zero cosmetics are present.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.updates.is_empty() && self.removed_ids.is_empty() && self.cosmetics.is_empty()
    }

    /// Total serialized payload bytes across `updates`, `removed_ids`, and `cosmetics`.
    /// Returns `0` when nothing changed (`is_empty()`).
    #[must_use]
    pub fn wire_payload_bytes(&self) -> usize {
        let update_bytes: usize = self.updates.iter().map(EntityDelta::wire_bytes).sum();
        let remove_bytes = self.removed_ids.len() * 4;
        let cosmetic_bytes: usize = self.cosmetics.iter().map(CosmeticEvent::wire_bytes).sum();
        update_bytes + remove_bytes + cosmetic_bytes
    }
}

/// Internal per-entity server replication record tracking per-field change ticks and sequences.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TrackedEntity {
    /// Authoritative entity replication state.
    pub state: EntityNetState,
    /// Last simulation tick each dirty field `[KIND, POS, YAW, HP, STATE_FLAGS, RELEVANCY]` mutated.
    pub field_ticks: [SimTick; 6],
    /// Monotonic mutation sequence for sub-tick precision `[KIND, POS, YAW, HP, STATE_FLAGS, RELEVANCY]`.
    pub field_seqs: [u64; 6],
}

/// Despawn tombstone entry stored in [`DeltaReplicationLog`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemovedEntityRecord {
    /// Removed actor identifier.
    pub actor_id: PersistentActorId,
    /// Server tick when removed.
    pub tick: SimTick,
    /// Monotonic mutation sequence when removed.
    pub seq: u64,
}

/// Per-client replication baseline view for idempotent retries and relevancy entry/exit deltas.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ClientReplicationView {
    /// Last acknowledged snapshot tick confirmed by client's `since_tick`.
    pub ack_tick: SimTick,
    /// Sequence watermark at `ack_tick`.
    pub ack_seq: u64,
    /// Entities known to the client at `ack_tick`.
    pub known_at_ack: BTreeSet<PersistentActorId>,
    /// Tick of the most recently issued snapshot (awaiting ack).
    pub pending_tick: SimTick,
    /// Sequence watermark at `pending_tick`.
    pub pending_seq: u64,
    /// Entities included in `pending_tick`.
    pub known_at_pending: BTreeSet<PersistentActorId>,
    /// Sequence watermarks recorded per issued snapshot tick for exact sub-tick comparisons.
    pub issued_tick_seqs: BTreeMap<SimTick, u64>,
}

/// Client-side replicated entity mirror updated via [`DeltaReplicationLog::apply_delta`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Resource)]
pub struct ClientWorldMirror {
    /// Latest applied server snapshot tick.
    pub last_tick: SimTick,
    /// Replicated entity states visible to this client.
    pub entities: BTreeMap<PersistentActorId, EntityNetState>,
    /// Cosmetic events received across applied deltas.
    pub received_cosmetics: Vec<CosmeticEvent>,
}

impl ClientWorldMirror {
    /// Create an empty [`ClientWorldMirror`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Clear accumulated cosmetic events after presentation systems consume them.
    pub fn clear_cosmetics(&mut self) {
        self.received_cosmetics.clear();
    }

    /// Apply a server [`DeltaSnapshot`] directly onto this mirror.
    pub fn apply_delta(&mut self, delta: &DeltaSnapshot) {
        apply_delta(self, delta);
    }
}

/// Apply a [`DeltaSnapshot`] onto `client_mirror`, updating only fields marked dirty.
pub fn apply_delta(client_mirror: &mut ClientWorldMirror, delta: &DeltaSnapshot) {
    if delta.tick < client_mirror.last_tick {
        return;
    }
    client_mirror.last_tick = delta.tick;

    for id in &delta.removed_ids {
        client_mirror.entities.remove(id);
    }

    for upd in &delta.updates {
        let entry = client_mirror
            .entities
            .entry(upd.actor_id)
            .or_insert_with(|| EntityNetState {
                actor_id: upd.actor_id,
                kind: 0,
                pos: Vec3::ZERO,
                yaw_deg: 0.0,
                hp: 0.0,
                state_flags: 0,
                dirty_mask: 0,
                last_changed_tick: delta.tick,
                net_cull_dist_m: DEFAULT_NET_CULL_DIST_M,
                always_relevant: false,
            });

        if let Some(kind) = upd.kind {
            entry.kind = kind;
        }
        if let Some(pos) = upd.pos {
            entry.pos = pos;
        }
        if let Some(yaw) = upd.yaw_deg {
            entry.yaw_deg = yaw;
        }
        if let Some(hp) = upd.hp {
            entry.hp = hp;
        }
        if let Some(flags) = upd.state_flags {
            entry.state_flags = flags;
        }
        if let Some(cull) = upd.net_cull_dist_m {
            entry.net_cull_dist_m = cull;
        }
        if let Some(always) = upd.always_relevant {
            entry.always_relevant = always;
        }
        entry.dirty_mask = upd.dirty_mask;
        entry.last_changed_tick = delta.tick;
    }

    if !delta.cosmetics.is_empty() {
        client_mirror
            .received_cosmetics
            .extend(delta.cosmetics.iter().cloned());
    }
}

/// Authoritative dirty-bit delta replication log + embedded cosmetic multicast bus.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Resource)]
pub struct DeltaReplicationLog {
    /// Current server simulation tick (starts at `SimTick(1)` so `SimTick(0)` is empty baseline).
    pub current_tick: SimTick,
    /// Monotonic mutation sequence for sub-tick dirty ordering.
    pub change_seq: u64,
    /// Live replicated actors indexed deterministically by [`PersistentActorId`].
    pub entities: BTreeMap<PersistentActorId, TrackedEntity>,
    /// Recently despawned entity records.
    pub removals: Vec<RemovedEntityRecord>,
    /// Per-client known-entity baselines and tick watermarks.
    pub client_views: BTreeMap<PlayerId, ClientReplicationView>,
    /// Integrated cosmetic multicast bus included in generated [`DeltaSnapshot`]s.
    pub cosmetics: CosmeticReplicationBus,
}

impl Default for DeltaReplicationLog {
    fn default() -> Self {
        Self::new()
    }
}

impl DeltaReplicationLog {
    /// Create a new [`DeltaReplicationLog`] starting at `SimTick(1)`.
    #[must_use]
    pub fn new() -> Self {
        Self {
            current_tick: SimTick(1),
            change_seq: 0,
            entities: BTreeMap::new(),
            removals: Vec::new(),
            client_views: BTreeMap::new(),
            cosmetics: CosmeticReplicationBus::default(),
        }
    }

    /// Advance the authoritative server simulation tick by 1.
    pub fn advance_tick(&mut self) -> SimTick {
        self.current_tick = self.current_tick.next();
        self.current_tick
    }

    /// Clear `dirty_mask` flags on all live entities (per-field history remains intact).
    pub fn clear_dirty_masks(&mut self) {
        for tracked in self.entities.values_mut() {
            tracked.state.dirty_mask = 0;
        }
    }

    /// Insert a new replicated actor or diff-update an existing actor's fields.
    /// Unchanged fields produce zero dirty bits.
    pub fn upsert_entity(&mut self, mut state: EntityNetState) {
        let id = state.actor_id;
        if let Some(existing) = self.entities.get_mut(&id) {
            let mut mask = 0u32;
            if existing.state.kind != state.kind {
                mask |= dirty_bits::KIND;
            }
            if existing.state.pos != state.pos {
                mask |= dirty_bits::POS;
            }
            if existing.state.yaw_deg != state.yaw_deg {
                mask |= dirty_bits::YAW;
            }
            if existing.state.hp != state.hp {
                mask |= dirty_bits::HP;
            }
            if existing.state.state_flags != state.state_flags {
                mask |= dirty_bits::STATE_FLAGS;
            }
            if existing.state.net_cull_dist_m != state.net_cull_dist_m
                || existing.state.always_relevant != state.always_relevant
            {
                mask |= dirty_bits::RELEVANCY;
            }

            if mask == 0 {
                return;
            }

            let seq = self.change_seq.saturating_add(1);
            self.change_seq = seq;
            let tick = self.current_tick;
            state.dirty_mask = existing.state.dirty_mask | mask;
            state.last_changed_tick = tick;
            existing.state = state.clone();
            mark_field_stamps(
                &mut existing.field_ticks,
                &mut existing.field_seqs,
                mask,
                tick,
                seq,
            );
        } else {
            let seq = self.change_seq.saturating_add(1);
            self.change_seq = seq;
            let tick = self.current_tick;
            state.dirty_mask = dirty_bits::ALL;
            state.last_changed_tick = tick;
            self.entities.insert(
                id,
                TrackedEntity {
                    state: state.clone(),
                    field_ticks: [tick; 6],
                    field_seqs: [seq; 6],
                },
            );
            // Clear any older removal tombstone if ID is reused.
            self.removals.retain(|r| r.actor_id != id);
        }

        self.cosmetics.set_actor_relevancy(
            id,
            state.pos,
            RelevancyCategory::Custom(state.net_cull_dist_m),
            state.always_relevant,
        );
    }

    /// Update an entity's world position if changed.
    pub fn set_pos(&mut self, actor_id: PersistentActorId, pos: Vec3) -> Result<(), MstError> {
        let seq = self.change_seq.saturating_add(1);
        let tick = self.current_tick;
        let tracked = self.entities.get_mut(&actor_id).ok_or_else(|| MstError::UnknownId {
            kind: "actor",
            key: format!("{}", actor_id.0),
        })?;
        if tracked.state.pos == pos {
            return Ok(());
        }
        self.change_seq = seq;
        tracked.state.pos = pos;
        tracked.state.dirty_mask |= dirty_bits::POS;
        tracked.state.last_changed_tick = tick;
        mark_field_stamps(
            &mut tracked.field_ticks,
            &mut tracked.field_seqs,
            dirty_bits::POS,
            tick,
            seq,
        );
        let cull = tracked.state.net_cull_dist_m;
        let always = tracked.state.always_relevant;
        self.cosmetics
            .set_actor_relevancy(actor_id, pos, RelevancyCategory::Custom(cull), always);
        Ok(())
    }

    /// Update an entity's yaw angle in degrees if changed.
    pub fn set_yaw(&mut self, actor_id: PersistentActorId, yaw_deg: f32) -> Result<(), MstError> {
        self.mutate_scalar_field(actor_id, dirty_bits::YAW, |s| {
            if s.yaw_deg == yaw_deg {
                false
            } else {
                s.yaw_deg = yaw_deg;
                true
            }
        })
    }

    /// Update an entity's hitpoints if changed.
    pub fn set_hp(&mut self, actor_id: PersistentActorId, hp: f32) -> Result<(), MstError> {
        self.mutate_scalar_field(actor_id, dirty_bits::HP, |s| {
            if s.hp == hp {
                false
            } else {
                s.hp = hp;
                true
            }
        })
    }

    /// Update an entity's packed state flags if changed.
    pub fn set_state_flags(
        &mut self,
        actor_id: PersistentActorId,
        state_flags: u32,
    ) -> Result<(), MstError> {
        self.mutate_scalar_field(actor_id, dirty_bits::STATE_FLAGS, |s| {
            if s.state_flags == state_flags {
                false
            } else {
                s.state_flags = state_flags;
                true
            }
        })
    }

    /// Update an entity's archetype kind if changed.
    pub fn set_kind(&mut self, actor_id: PersistentActorId, kind: u16) -> Result<(), MstError> {
        self.mutate_scalar_field(actor_id, dirty_bits::KIND, |s| {
            if s.kind == kind {
                false
            } else {
                s.kind = kind;
                true
            }
        })
    }

    /// Update an entity's net cull distance and `always_relevant` override if changed.
    pub fn set_relevancy(
        &mut self,
        actor_id: PersistentActorId,
        net_cull_dist_m: f32,
        always_relevant: bool,
    ) -> Result<(), MstError> {
        let mut updated_pos = None;
        let changed = self.mutate_scalar_field(actor_id, dirty_bits::RELEVANCY, |s| {
            if s.net_cull_dist_m == net_cull_dist_m && s.always_relevant == always_relevant {
                false
            } else {
                s.net_cull_dist_m = net_cull_dist_m;
                s.always_relevant = always_relevant;
                updated_pos = Some(s.pos);
                true
            }
        });
        if changed.is_ok()
            && let Some(pos) = updated_pos
        {
            self.cosmetics.set_actor_relevancy(
                actor_id,
                pos,
                RelevancyCategory::Custom(net_cull_dist_m),
                always_relevant,
            );
        }
        changed
    }

    /// Remove a despawned actor and record a removal tombstone for connected clients.
    pub fn remove_entity(&mut self, actor_id: PersistentActorId) -> bool {
        if self.entities.remove(&actor_id).is_none() {
            return false;
        }
        let seq = self.next_change_seq();
        self.removals.push(RemovedEntityRecord {
            actor_id,
            tick: self.current_tick,
            seq,
        });
        self.cosmetics.remove_actor_relevancy(actor_id);
        true
    }

    /// Emit a [`CosmeticEvent`] through the embedded [`CosmeticReplicationBus`].
    pub fn emit_cosmetic(&mut self, event: CosmeticEvent) -> u64 {
        self.cosmetics.emit(event)
    }

    /// Emit a [`CosmeticEvent`] with explicit relevancy metadata through the embedded bus.
    pub fn emit_cosmetic_with_relevancy(
        &mut self,
        event: CosmeticEvent,
        pos: Option<Vec3>,
        category: RelevancyCategory,
        always_relevant: bool,
    ) -> u64 {
        self.cosmetics
            .emit_with_relevancy(event, pos, category, always_relevant)
    }

    /// Build a bandwidth-minimized dirty-only [`DeltaSnapshot`] for `recipient_id` at `recipient_pos`
    /// relative to `since_tick`.
    ///
    /// - Entities unchanged since `since_tick` emit **0 bytes**.
    /// - Entities outside `net_cull_dist_m` are skipped unless `always_relevant == true`.
    /// - Entities newly entering relevancy transmit full state (`dirty_bits::ALL`).
    /// - Entities leaving relevancy or despawned are listed in `removed_ids`.
    /// - Cosmetic events are drained with relevancy culling and `net.MaxRPCPerNetUpdate=10`.
    pub fn build_delta_for_client(
        &mut self,
        recipient_id: PlayerId,
        recipient_pos: Vec3,
        since_tick: SimTick,
    ) -> DeltaSnapshot {
        let now_tick = self.current_tick;
        let now_seq = self.change_seq;

        let view = self.client_views.entry(recipient_id).or_default();

        // Commit pending baseline when client advances `since_tick` to (or past) pending_tick,
        // or reset baseline when `since_tick == SimTick(0)` (initial connect / full resync).
        if since_tick.0 == 0 {
            view.ack_tick = SimTick(0);
            view.ack_seq = 0;
            view.known_at_ack.clear();
        } else if since_tick >= view.pending_tick && view.pending_tick.0 > 0 {
            view.ack_tick = view.pending_tick;
            view.ack_seq = view.pending_seq;
            view.known_at_ack = view.known_at_pending.clone();
        }

        let baseline_seq = if since_tick.0 == 0 {
            None
        } else if since_tick == view.ack_tick {
            Some(view.ack_seq)
        } else {
            view.issued_tick_seqs.get(&since_tick).copied()
        };

        let mut updates = Vec::new();
        let mut removed_ids = Vec::new();
        let mut next_known = BTreeSet::new();

        for (&actor_id, tracked) in &self.entities {
            if !tracked.state.is_relevant_to(recipient_pos) {
                if view.known_at_ack.contains(&actor_id) {
                    removed_ids.push(actor_id);
                }
                continue;
            }

            next_known.insert(actor_id);

            let mask = if since_tick.0 == 0 || !view.known_at_ack.contains(&actor_id) {
                dirty_bits::ALL
            } else {
                dirty_mask_since(&tracked.field_ticks, &tracked.field_seqs, since_tick, baseline_seq)
            };

            if mask != 0 {
                updates.push(EntityDelta::from_state(&tracked.state, mask));
            }
        }

        for rem in &self.removals {
            if !view.known_at_ack.contains(&rem.actor_id) {
                continue;
            }
            let newer = match baseline_seq {
                Some(seq) => rem.seq > seq,
                None => rem.tick > since_tick,
            };
            if newer && !removed_ids.contains(&rem.actor_id) {
                removed_ids.push(rem.actor_id);
            }
        }

        view.pending_tick = now_tick;
        view.pending_seq = now_seq;
        view.known_at_pending = next_known;
        view.issued_tick_seqs.insert(now_tick, now_seq);
        while view.issued_tick_seqs.len() > 64 {
            if let Some(&oldest_tick) = view.issued_tick_seqs.keys().next() {
                view.issued_tick_seqs.remove(&oldest_tick);
            } else {
                break;
            }
        }

        let cosmetics = self.cosmetics.drain_for_client(recipient_id, recipient_pos, None);

        DeltaSnapshot {
            tick: now_tick,
            from_tick: since_tick,
            updates,
            removed_ids,
            cosmetics,
        }
    }

    /// Apply a [`DeltaSnapshot`] onto `client_mirror`.
    pub fn apply_delta(client_mirror: &mut ClientWorldMirror, delta: &DeltaSnapshot) {
        apply_delta(client_mirror, delta);
    }

    fn next_change_seq(&mut self) -> u64 {
        self.change_seq = self.change_seq.saturating_add(1);
        self.change_seq
    }

    fn mutate_scalar_field<F>(
        &mut self,
        actor_id: PersistentActorId,
        bit: u32,
        mutator: F,
    ) -> Result<(), MstError>
    where
        F: FnOnce(&mut EntityNetState) -> bool,
    {
        let next_seq = self.change_seq.saturating_add(1);
        let tick = self.current_tick;
        let tracked = self.entities.get_mut(&actor_id).ok_or_else(|| MstError::UnknownId {
            kind: "actor",
            key: format!("{}", actor_id.0),
        })?;
        if !mutator(&mut tracked.state) {
            return Ok(());
        }
        self.change_seq = next_seq;
        tracked.state.dirty_mask |= bit;
        tracked.state.last_changed_tick = tick;
        mark_field_stamps(
            &mut tracked.field_ticks,
            &mut tracked.field_seqs,
            bit,
            tick,
            next_seq,
        );
        Ok(())
    }
}

// ============================================================================
// Optional `bevy_ecs` Fixed-Tick Systems
// ============================================================================

/// ECS system ticking [`ObjectPoolManager`] lifetimes at fixed `SimTick::FIXED_DT` (`60 Hz`).
pub fn tick_object_pools_system(mut pools: ResMut<ObjectPoolManager>) {
    let _ = pools.tick_lifetimes(SimTick::FIXED_DT);
}

/// ECS system updating [`CharacterOptimizer`] components at fixed `SimTick::FIXED_DT`.
/// Expects player positions inside [`ProximityPlayerSnapshot`].
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Resource)]
pub struct ReplicationPlayerPositions {
    /// Active connected players `(PlayerId, Vec3)` for optimizer/proximity/dialogue ticks.
    pub players: Vec<(PlayerId, Vec3)>,
}

/// ECS system ticking [`CharacterOptimizer`] components against [`ReplicationPlayerPositions`].
pub fn tick_character_optimizers_system(
    players: Res<ReplicationPlayerPositions>,
    mut query: Query<(&EntityNetState, &mut CharacterOptimizer)>,
) {
    let positions: Vec<Vec3> = players.players.iter().map(|&(_, pos)| pos).collect();
    for (net_state, mut opt) in &mut query {
        opt.update(net_state.pos, &positions, SimTick::FIXED_DT);
    }
}

/// ECS system ticking [`ProximityHibernator`] and updating matching [`ProximityActorState`] components.
pub fn tick_proximity_hibernator_system(
    players: Res<ReplicationPlayerPositions>,
    mut hibernator: ResMut<ProximityHibernator>,
    mut query: Query<&mut ProximityActorState>,
) {
    let _ = hibernator.tick(SimTick::FIXED_DT, &players.players);
    for mut state in &mut query {
        if let Some(updated) = hibernator.actors.get(&state.actor_id) {
            *state = *updated;
        }
    }
}

/// ECS system ticking [`WorldDialogueManager`] at `SimTick::FIXED_DT` and forwarding emitted barks.
pub fn tick_world_dialogue_system(
    players: Res<ReplicationPlayerPositions>,
    mut dialogue: ResMut<WorldDialogueManager>,
    mut writer: MessageWriter<WorldBarkEvent>,
) {
    for ev in dialogue.tick(SimTick::FIXED_DT, &players.players) {
        writer.write(ev);
    }
}

// ============================================================================
// Internal Helpers
// ============================================================================

fn push_unique(vec: &mut Vec<u32>, id: u32) {
    if !vec.contains(&id) {
        vec.push(id);
    }
}

fn nearest_distance_m(origin: Vec3, points: &[Vec3]) -> f32 {
    let mut best_sq = f32::INFINITY;
    for &p in points {
        let d_sq = origin.distance_squared(p);
        if d_sq < best_sq {
            best_sq = d_sq;
        }
    }
    if best_sq.is_finite() {
        best_sq.sqrt()
    } else {
        NO_PLAYER_SENTINEL_DIST_M
    }
}

fn nearest_player_dist_sq(origin: Vec3, players: &[(PlayerId, Vec3)]) -> f32 {
    let mut best_sq = f32::INFINITY;
    for &(_, ppos) in players {
        let d_sq = origin.distance_squared(ppos);
        if d_sq < best_sq {
            best_sq = d_sq;
        }
    }
    best_sq
}

fn mark_field_stamps(
    field_ticks: &mut [SimTick; 6],
    field_seqs: &mut [u64; 6],
    mask: u32,
    tick: SimTick,
    seq: u64,
) {
    const BITS: [u32; 6] = [
        dirty_bits::KIND,
        dirty_bits::POS,
        dirty_bits::YAW,
        dirty_bits::HP,
        dirty_bits::STATE_FLAGS,
        dirty_bits::RELEVANCY,
    ];
    for (idx, &bit) in BITS.iter().enumerate() {
        if mask & bit != 0 {
            field_ticks[idx] = tick;
            field_seqs[idx] = seq;
        }
    }
}

fn dirty_mask_since(
    field_ticks: &[SimTick; 6],
    field_seqs: &[u64; 6],
    since_tick: SimTick,
    baseline_seq: Option<u64>,
) -> u32 {
    const BITS: [u32; 6] = [
        dirty_bits::KIND,
        dirty_bits::POS,
        dirty_bits::YAW,
        dirty_bits::HP,
        dirty_bits::STATE_FLAGS,
        dirty_bits::RELEVANCY,
    ];
    let mut mask = 0u32;
    for (idx, &bit) in BITS.iter().enumerate() {
        let changed = match baseline_seq {
            Some(seq) => field_seqs[idx] > seq || field_ticks[idx] > since_tick,
            None => field_ticks[idx] > since_tick,
        };
        if changed {
            mask |= bit;
        }
    }
    mask
}

// ============================================================================
// Comprehensive Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn pid(id: u32) -> PlayerId {
        PlayerId(id)
    }

    fn aid(id: u32) -> PersistentActorId {
        PersistentActorId(id)
    }

    #[test]
    fn cosmetic_bus_relevancy_culling_and_max_rpc_budget() {
        let mut bus = CosmeticReplicationBus::default();
        assert_eq!(bus.net_max_rpc_per_update, 10);

        let p1 = pid(1);
        let p2 = pid(2);
        let p1_pos = Vec3::ZERO;
        let p2_pos = Vec3::new(100.0, 0.0, 0.0);

        // 1. Default 150 m vs out-of-range 151 m
        bus.emit(CosmeticEvent::SpawnSoundAtLocation {
            sound_id: 1,
            pos: Vec3::new(149.0, 0.0, 0.0),
            volume: 1.0,
            pitch: 1.0,
        });
        bus.emit(CosmeticEvent::SpawnVfx {
            vfx_id: 2,
            pos: Vec3::new(151.0, 0.0, 0.0),
            rot_yaw_deg: 0.0,
            scale: 1.0,
        });

        // 2. Pickup (40 m) & Equipment (10 m) & AlwaysRelevant override
        bus.emit_with_relevancy(
            CosmeticEvent::SpawnDecal {
                decal_id: 3,
                pos: Vec3::new(45.0, 0.0, 0.0),
                normal: Vec3::Z,
                size: Vec3::ONE,
                lifetime_s: 5.0,
            },
            None,
            RelevancyCategory::Pickup,
            false,
        );
        bus.emit_with_relevancy(
            CosmeticEvent::SpawnSoundAtLocation {
                sound_id: 4,
                pos: Vec3::new(39.0, 0.0, 0.0),
                volume: 0.8,
                pitch: 1.0,
            },
            None,
            RelevancyCategory::Pickup,
            false,
        );
        bus.emit_with_relevancy(
            CosmeticEvent::PlayMontage {
                actor: aid(10),
                montage_id: 5,
                section: 0,
                play_rate: 1.0,
                reliable: true,
            },
            Some(Vec3::new(12.0, 0.0, 0.0)),
            RelevancyCategory::Equipment,
            false,
        );
        bus.emit_with_relevancy(
            CosmeticEvent::PlayAnimation {
                actor: aid(11),
                anim_id: 6,
                play_rate: 1.0,
            },
            Some(Vec3::new(9.5, 0.0, 0.0)),
            RelevancyCategory::Equipment,
            false,
        );
        bus.emit_with_relevancy(
            CosmeticEvent::SpawnVfx {
                vfx_id: 7,
                pos: Vec3::new(900.0, 0.0, 0.0),
                rot_yaw_deg: 45.0,
                scale: 2.0,
            },
            None,
            RelevancyCategory::Default,
            true, // always relevant!
        );

        // 3. Targeted 2D sound only for p2
        bus.emit(CosmeticEvent::SpawnSound2D {
            sound_id: 8,
            volume: 1.0,
            target_player: Some(p2),
        });
        // Global 2D sound for all players
        bus.emit(CosmeticEvent::SpawnSound2D {
            sound_id: 9,
            volume: 0.5,
            target_player: None,
        });

        // Verify p1 gets exact subset: sound 1, sound 4, anim 6, vfx 7, global 2d sound 9
        let p1_events = bus.drain_for_client(p1, p1_pos, None);
        assert_eq!(p1_events.len(), 5);
        assert!(matches!(
            p1_events[0],
            CosmeticEvent::SpawnSoundAtLocation { sound_id: 1, .. }
        ));
        assert!(matches!(
            p1_events[1],
            CosmeticEvent::SpawnSoundAtLocation { sound_id: 4, .. }
        ));
        assert!(matches!(
            p1_events[2],
            CosmeticEvent::PlayAnimation { anim_id: 6, .. }
        ));
        assert!(matches!(p1_events[3], CosmeticEvent::SpawnVfx { vfx_id: 7, .. }));
        assert!(matches!(
            p1_events[4],
            CosmeticEvent::SpawnSound2D {
                sound_id: 9,
                target_player: None,
                ..
            }
        ));

        // Verify p2 (at x=100) still gets multicast independently, including targeted sound 8 & vfx 2
        let p2_events = bus.drain_for_client(p2, p2_pos, None);
        assert_eq!(
            p2_events
                .iter()
                .filter(|e| matches!(
                    e,
                    CosmeticEvent::SpawnSound2D {
                        sound_id: 8,
                        target_player: Some(p),
                        ..
                    } if *p == p2
                ))
                .count(),
            1
        );

        // 4. MaxRPCPerNetUpdate = 10 burst throttling across two updates
        for i in 0..14u32 {
            bus.emit(CosmeticEvent::SpawnSoundAtLocation {
                sound_id: 100 + i,
                pos: p1_pos,
                volume: 1.0,
                pitch: 1.0,
            });
        }
        // Even if caller passes max_per_tick = Some(25), MaxRPCPerNetUpdate = 10 clamps it.
        let batch_1 = bus.drain_for_client(p1, p1_pos, Some(25));
        assert_eq!(batch_1.len(), 10);
        let batch_2 = bus.drain_for_client(p1, p1_pos, None);
        assert_eq!(batch_2.len(), 4);
        assert!(bus.drain_for_client(p1, p1_pos, None).is_empty());

        // GlobalSave serde round-trip
        let json = serde_json::to_string(&bus).unwrap();
        let decoded: CosmeticReplicationBus = serde_json::from_str(&json).unwrap();
        assert_eq!(bus, decoded);

        // 5. Actor-bound relevancy map (`AttachSound`, `StopAttachedSound`, `MontageNextSection`, `StopMontage`, `StopAnimation`)
        let mut bus2 = CosmeticReplicationBus::default();
        let actor_near = aid(50);
        let actor_far_eq = aid(51);
        bus2.set_actor_relevancy(
            actor_near,
            Vec3::new(30.0, 0.0, 0.0),
            RelevancyCategory::Pickup,
            false,
        );
        bus2.set_actor_relevancy(
            actor_far_eq,
            Vec3::new(15.0, 0.0, 0.0),
            RelevancyCategory::Equipment,
            false,
        );
        bus2.emit(CosmeticEvent::AttachSound {
            actor: actor_near,
            sound_id: 200,
            volume: 1.0,
        });
        bus2.emit(CosmeticEvent::StopAttachedSound {
            actor: actor_near,
            sound_id: 200,
        });
        bus2.emit(CosmeticEvent::MontageNextSection {
            actor: actor_far_eq, // 15 m > 10 m Equipment cull -> culled
            section: 2,
        });
        bus2.emit(CosmeticEvent::StopMontage { actor: actor_near });
        bus2.emit(CosmeticEvent::StopAnimation { actor: actor_near });

        let drained = bus2.drain_for_client(p1, Vec3::ZERO, None);
        assert_eq!(drained.len(), 4);
        assert!(matches!(drained[0], CosmeticEvent::AttachSound { .. }));
        assert!(matches!(drained[1], CosmeticEvent::StopAttachedSound { .. }));
        assert!(matches!(drained[2], CosmeticEvent::StopMontage { .. }));
        assert!(matches!(drained[3], CosmeticEvent::StopAnimation { .. }));
    }

    #[test]
    fn object_pool_acquire_release_role_gating_and_lifetime_reclaim() {
        // Dedicated server skips pool configured with create_on_dedicated_server = false
        let mut ded_mgr = ObjectPoolManager::with_role(PoolNetRole::DedicatedServer);
        let client_only_count = ded_mgr
            .register_pool(ObjectPoolSettings {
                pool_class: "BP_ClientVfx".to_string(),
                amount_to_pool: 8,
                max_lifetime_s: 2.0,
                create_on_dedicated_server: false,
                create_on_listen_server: true,
                create_on_client: true,
            })
            .unwrap();
        assert_eq!(client_only_count, 0);
        assert!(ded_mgr.acquire("BP_ClientVfx", Vec3::ZERO).is_err());

        // Active listen-server pool with capacity 3 and 5.0 s max lifetime
        let mut mgr = ObjectPoolManager::with_role(PoolNetRole::ListenServer);
        let preallocated = mgr
            .register_pool(ObjectPoolSettings {
                pool_class: "BP_Arrow".to_string(),
                amount_to_pool: 3,
                max_lifetime_s: 5.0,
                create_on_dedicated_server: true,
                create_on_listen_server: true,
                create_on_client: true,
            })
            .unwrap();
        assert_eq!(preallocated, 3);
        assert_eq!(mgr.inactive_count("BP_Arrow"), 3);
        assert_eq!(mgr.active_count("BP_Arrow"), 0);

        let h0 = mgr.acquire("BP_Arrow", Vec3::new(1.0, 2.0, 3.0)).unwrap();
        let h1 = mgr.acquire("BP_Arrow", Vec3::new(4.0, 5.0, 6.0)).unwrap();
        let h2 = mgr.acquire("BP_Arrow", Vec3::new(7.0, 8.0, 9.0)).unwrap();
        assert_eq!((h0, h1, h2), (0, 1, 2));
        assert_eq!(mgr.active_count("BP_Arrow"), 3);
        assert!(mgr.acquire("BP_Arrow", Vec3::ZERO).is_err());

        // Manual release returns handle 1 to pool and allows reuse
        mgr.release("BP_Arrow", h1).unwrap();
        assert_eq!(mgr.active_count("BP_Arrow"), 2);
        assert_eq!(mgr.inactive_count("BP_Arrow"), 1);

        // Advance 3.0 s: h0 and h2 age to 3.0 s (still active); acquire reuses h1 at age 0.0
        assert!(mgr.tick_lifetimes(3.0).is_empty());
        let h_reused = mgr.acquire("BP_Arrow", Vec3::new(10.0, 0.0, 0.0)).unwrap();
        assert_eq!(h_reused, h1);
        assert_eq!(mgr.instance("BP_Arrow", h0).unwrap().age_s, 3.0);
        assert_eq!(mgr.instance("BP_Arrow", h1).unwrap().age_s, 0.0);

        // Advance 2.0 s: h0 and h2 hit 5.0 s and auto-reclaim; h1 is at 2.0 s and stays active
        let reclaimed = mgr.tick_lifetimes(2.0);
        assert_eq!(
            reclaimed,
            vec![("BP_Arrow".to_string(), h0), ("BP_Arrow".to_string(), h2)]
        );
        assert_eq!(mgr.active_count("BP_Arrow"), 1);
        assert_eq!(mgr.inactive_count("BP_Arrow"), 2);
        assert!(mgr.instance("BP_Arrow", h1).unwrap().active);
        assert!(!mgr.instance("BP_Arrow", h0).unwrap().active);

        // GlobalSave serde round-trip
        let json = serde_json::to_string(&mgr).unwrap();
        let decoded: ObjectPoolManager = serde_json::from_str(&json).unwrap();
        assert_eq!(mgr, decoded);

        // Client role gating + double-release error + non-expiring (max_lifetime_s <= 0)
        let mut cli_mgr = ObjectPoolManager::with_role(PoolNetRole::Client);
        cli_mgr
            .register_pool(ObjectPoolSettings {
                pool_class: "BP_PersistentProp".to_string(),
                amount_to_pool: 1,
                max_lifetime_s: 0.0,
                create_on_dedicated_server: false,
                create_on_listen_server: false,
                create_on_client: true,
            })
            .unwrap();
        let ch = cli_mgr.acquire("BP_PersistentProp", Vec3::ZERO).unwrap();
        assert!(cli_mgr.tick_lifetimes(100.0).is_empty());
        assert!(cli_mgr.instance("BP_PersistentProp", ch).unwrap().active);
        cli_mgr.release("BP_PersistentProp", ch).unwrap();
        assert!(cli_mgr.release("BP_PersistentProp", ch).is_err());
    }

    #[test]
    fn character_optimizer_exact_tiers_and_tick_throttling() {
        let cases = [
            (5.0_f32, OptimizerTier::Tier0Full60Hz, 60_u32, 60_u32),
            (10.0, OptimizerTier::Tier0Full60Hz, 60, 60),
            (12.5, OptimizerTier::Tier1Near30Hz, 30, 30),
            (15.0, OptimizerTier::Tier1Near30Hz, 30, 30),
            (25.0, OptimizerTier::Tier2Mid15Hz, 15, 15),
            (30.0, OptimizerTier::Tier2Mid15Hz, 15, 15),
            (45.0, OptimizerTier::Tier3Far5Hz, 5, 5),
            (55.0, OptimizerTier::Tier3Far5Hz, 5, 5),
            (65.0, OptimizerTier::Tier4Distant2Hz, 2, 2),
            (70.0, OptimizerTier::Tier4Distant2Hz, 2, 2),
            (70.1, OptimizerTier::Tier5Dormant, 0, 0),
        ];

        for (dist, expected_tier, expected_hz, expected_ticks_per_sec) in cases {
            let mut opt = CharacterOptimizer::new();
            let tier = opt.update(Vec3::ZERO, &[Vec3::new(dist, 0.0, 0.0)], SimTick::FIXED_DT);
            assert_eq!(tier, expected_tier, "distance {dist}m");
            assert_eq!(tier.target_hz(), expected_hz);

            let ticks_executed: u32 = (0..60)
                .filter(|&t| opt.should_tick_at(SimTick(t)))
                .count() as u32;
            assert_eq!(
                ticks_executed, expected_ticks_per_sec,
                "tier {expected_tier:?} should tick {expected_ticks_per_sec} times per 60-tick second"
            );
        }

        // Verify 1.0 s update_interval_s throttles re-evaluation until 1.0 s elapses
        let mut opt = CharacterOptimizer::new();
        assert_eq!(
            opt.update(Vec3::ZERO, &[Vec3::new(5.0, 0.0, 0.0)], 0.1),
            OptimizerTier::Tier0Full60Hz
        );
        // Move player to 80 m, advance 0.5 s (< 1.0 s): still cached in Tier0
        assert_eq!(
            opt.update(Vec3::ZERO, &[Vec3::new(80.0, 0.0, 0.0)], 0.5),
            OptimizerTier::Tier0Full60Hz
        );
        // Advance another 0.5 s (hits 1.0 s interval): updates to Tier5Dormant
        assert_eq!(
            opt.update(Vec3::ZERO, &[Vec3::new(80.0, 0.0, 0.0)], 0.5),
            OptimizerTier::Tier5Dormant
        );
    }

    #[test]
    fn player_proximity_35m_5s_hibernation_and_instant_wake() {
        let mut hib = ProximityHibernator::new();
        let npc = aid(42);
        let p1 = pid(1);
        hib.register_actor(npc, Vec3::ZERO);
        assert!(!hib.is_hibernating(npc));

        // Player stays outside 35.0 m (at 36.0 m) for 4.5 s (9 * 0.5 s checks): still awake
        let far_player = vec![(p1, Vec3::new(36.0, 0.0, 0.0))];
        for _ in 0..9 {
            let events = hib.tick(0.5, &far_player);
            assert!(events.is_empty());
            assert!(!hib.is_hibernating(npc));
        }

        // 10th 0.5 s step completes 5.0 s delay -> hibernates!
        let events = hib.tick(0.5, &far_player);
        assert_eq!(events, vec![ProximityTransition::Hibernated(npc)]);
        assert!(hib.is_hibernating(npc));

        // Player enters within 35.0 m (at 34.5 m) on a single 60 Hz frame -> instant wake!
        let near_player = vec![(p1, Vec3::new(34.5, 0.0, 0.0))];
        let wake_events = hib.tick(SimTick::FIXED_DT, &near_player);
        assert_eq!(wake_events, vec![ProximityTransition::Woke(npc)]);
        assert!(!hib.is_hibernating(npc));

        // Leaving again for 3.0 s then briefly stepping inside resets the 5.0 s timer cleanly
        for _ in 0..6 {
            assert!(hib.tick(0.5, &far_player).is_empty());
        }
        assert!(!hib.is_hibernating(npc));
        assert!(hib.tick(SimTick::FIXED_DT, &near_player).is_empty());
        assert_eq!(hib.actors[&npc].outside_elapsed_s, 0.0);

        // GlobalSave serde round-trip
        let json = serde_json::to_string(&hib).unwrap();
        let decoded: ProximityHibernator = serde_json::from_str(&json).unwrap();
        assert_eq!(hib, decoded);

        // Verify exact 60 Hz fixed-step timing: 299 ticks (< 5.0s) awake, 300th tick (5.0s) hibernates
        let mut hib60 = ProximityHibernator::new();
        hib60.register_actor(npc, Vec3::ZERO);
        for _ in 0..299 {
            assert!(hib60.tick(SimTick::FIXED_DT, &far_player).is_empty());
            assert!(!hib60.is_hibernating(npc));
        }
        let t300 = hib60.tick(SimTick::FIXED_DT, &far_player);
        assert_eq!(t300, vec![ProximityTransition::Hibernated(npc)]);
        assert!(hib60.is_hibernating(npc));
    }

    #[test]
    fn world_dialogue_3m_barks_cooldown_and_actor_identity_affiliations() {
        // 1. WorldDialogueManager 3.0 m radius + cooldown
        let mut dlg = WorldDialogueManager::new();
        assert_eq!(dlg.proximity_radius_m, 3.0);
        let npc = aid(77);
        let p1 = pid(1);
        dlg.register_npc(
            npc,
            Vec3::ZERO,
            8.0,
            vec![
                BarkLine {
                    line_tag: "Dialogue.Trader.Greet1".to_string(),
                    text: "Need supplies, traveler?".to_string(),
                },
                BarkLine {
                    line_tag: "Dialogue.Trader.Greet2".to_string(),
                    text: "Fresh timber and iron in stock.".to_string(),
                },
            ],
        );

        // Player at 3.5 m (> 3.0 m): no bark
        assert!(dlg.tick(0.5, &[(p1, Vec3::new(3.5, 0.0, 0.0))]).is_empty());

        // Player steps inside 2.5 m (<= 3.0 m): triggers Bark 1
        let ev1 = dlg.tick(0.5, &[(p1, Vec3::new(2.5, 0.0, 0.0))]);
        assert_eq!(
            ev1,
            vec![WorldBarkEvent {
                npc_id: npc,
                listener_player: p1,
                line_tag: "Dialogue.Trader.Greet1".to_string(),
                text: "Need supplies, traveler?".to_string(),
            }]
        );

        // Player leaves and re-enters at t = 4.0 s (< 8.0 s cooldown): suppressed
        assert!(dlg.tick(2.0, &[(p1, Vec3::new(5.0, 0.0, 0.0))]).is_empty());
        assert!(dlg.tick(2.0, &[(p1, Vec3::new(2.0, 0.0, 0.0))]).is_empty());

        // Player leaves, waits past 8.0 s cooldown, re-enters: triggers Bark 2
        assert!(dlg.tick(5.0, &[(p1, Vec3::new(5.0, 0.0, 0.0))]).is_empty());
        let ev2 = dlg.tick(0.1, &[(p1, Vec3::new(1.5, 0.0, 0.0))]);
        assert_eq!(
            ev2,
            vec![WorldBarkEvent {
                npc_id: npc,
                listener_player: p1,
                line_tag: "Dialogue.Trader.Greet2".to_string(),
                text: "Fresh timber and iron in stock.".to_string(),
            }]
        );

        // 2. ActorIdentity affiliations, directionality, precedence, and reset_to_defaults
        const FACTION_PLAYER: u32 = 1;
        const FACTION_ORDER: u32 = 2;
        const FACTION_BANDIT: u32 = 3;
        const FACTION_WILDLIFE: u32 = 4;

        let mut guard = ActorIdentity::new(
            "Actor.NPC.TownGuard",
            "Town Guard",
            vec![FACTION_ORDER],
            vec![FACTION_PLAYER],
            vec![FACTION_BANDIT],
        );
        let player = ActorIdentity::new(
            "Actor.Player",
            "Survivor",
            vec![FACTION_PLAYER],
            vec![FACTION_ORDER],
            vec![FACTION_BANDIT],
        );
        let bandit = ActorIdentity::new(
            "Actor.NPC.Bandit",
            "Bandit",
            vec![FACTION_BANDIT],
            vec![],
            vec![FACTION_PLAYER, FACTION_ORDER],
        );
        let deer = ActorIdentity::new(
            "Actor.NPC.Deer",
            "Forest Deer",
            vec![FACTION_WILDLIFE],
            vec![],
            vec![],
        );
        let double_agent = ActorIdentity::new(
            "Actor.NPC.DoubleAgent",
            "Informant",
            vec![FACTION_PLAYER, FACTION_BANDIT],
            vec![],
            vec![],
        );

        assert_eq!(guard.relation_to(&player), AffiliationRelation::Friendly);
        assert_eq!(guard.relation_to(&bandit), AffiliationRelation::Hostile);
        assert_eq!(guard.relation_to(&deer), AffiliationRelation::Neutral);
        // Friendly checked before hostile when both tags present
        assert_eq!(
            guard.relation_to(&double_agent),
            AffiliationRelation::Friendly
        );

        // Mutate guard affiliations at runtime, then reset_to_defaults()
        guard.remove_friendly_affiliation(FACTION_PLAYER);
        guard.add_enemy_affiliation(FACTION_PLAYER);
        assert_eq!(guard.relation_to(&player), AffiliationRelation::Hostile);

        guard.reset_to_defaults();
        assert_eq!(guard.relation_to(&player), AffiliationRelation::Friendly);
        assert_eq!(guard.relation_to(&bandit), AffiliationRelation::Hostile);

        // GlobalSave serde round-trip
        let json = serde_json::to_string(&(&dlg, &guard)).unwrap();
        let (decoded_dlg, decoded_guard): (WorldDialogueManager, ActorIdentity) =
            serde_json::from_str(&json).unwrap();
        assert_eq!(dlg, decoded_dlg);
        assert_eq!(guard, decoded_guard);
    }

    #[test]
    fn dirty_bit_delta_snapshot_zero_bytes_unchanged_relevancy_and_sync() {
        let mut server = DeltaReplicationLog::new();
        let mut client_mirror = ClientWorldMirror::new();
        let c1 = pid(1);
        let c1_pos = Vec3::ZERO;

        let e_near = aid(1);
        let e_far_culled = aid(2);
        let e_far_always = aid(3);

        // 1. Spawn 3 entities on server (tick 1)
        server.upsert_entity(EntityNetState::new(
            e_near,
            10,
            Vec3::new(15.0, 0.0, 0.0),
            100.0,
        ));
        server.upsert_entity(EntityNetState::new(
            e_far_culled,
            20,
            Vec3::new(250.0, 0.0, 0.0), // > 150 m default cull dist -> culled
            80.0,
        ));
        let mut global_boss = EntityNetState::new(
            e_far_always,
            30,
            Vec3::new(500.0, 0.0, 0.0), // > 150 m, but always_relevant = true
            1000.0,
        );
        global_boss.always_relevant = true;
        server.upsert_entity(global_boss);

        // Initial connect snapshot (since_tick = 0)
        let snap1 = server.build_delta_for_client(c1, c1_pos, SimTick(0));
        assert_eq!(snap1.updates.len(), 2);
        assert!(snap1.updates.iter().any(|u| u.actor_id == e_near));
        assert!(snap1.updates.iter().any(|u| u.actor_id == e_far_always));
        assert!(!snap1.updates.iter().any(|u| u.actor_id == e_far_culled));
        DeltaReplicationLog::apply_delta(&mut client_mirror, &snap1);
        assert_eq!(client_mirror.entities.len(), 2);

        // 2. Next tick with NO changes -> transmits exact 0 payload bytes!
        server.advance_tick();
        let snap2 = server.build_delta_for_client(c1, c1_pos, snap1.tick);
        assert!(snap2.is_empty());
        assert_eq!(snap2.wire_payload_bytes(), 0);
        DeltaReplicationLog::apply_delta(&mut client_mirror, &snap2);

        // 3. Mutate ONLY hp on e_near -> only HP field is serialized, unchanged fields are None
        server.advance_tick();
        server.set_hp(e_near, 72.5).unwrap();
        // Calling set_hp with same value does not mark dirty
        server.set_hp(e_near, 72.5).unwrap();
        let snap3 = server.build_delta_for_client(c1, c1_pos, snap2.tick);
        assert_eq!(snap3.updates.len(), 1);
        let u = &snap3.updates[0];
        assert_eq!(u.actor_id, e_near);
        assert_eq!(u.dirty_mask, dirty_bits::HP);
        assert_eq!(u.hp, Some(72.5));
        assert!(u.pos.is_none());
        assert!(u.kind.is_none());
        assert!(u.yaw_deg.is_none());
        assert!(u.state_flags.is_none());
        assert!(snap3.wire_payload_bytes() < 16);
        DeltaReplicationLog::apply_delta(&mut client_mirror, &snap3);
        assert!(client_mirror.entities[&e_near].state_equals(&server.entities[&e_near].state));

        // 4. Move culled e_far_culled inside 150 m -> enters relevancy with full initial state
        server.advance_tick();
        server
            .set_pos(e_far_culled, Vec3::new(120.0, 0.0, 0.0))
            .unwrap();
        let snap4 = server.build_delta_for_client(c1, c1_pos, snap3.tick);
        assert_eq!(snap4.updates.len(), 1);
        assert_eq!(snap4.updates[0].actor_id, e_far_culled);
        assert_eq!(snap4.updates[0].dirty_mask, dirty_bits::ALL);
        DeltaReplicationLog::apply_delta(&mut client_mirror, &snap4);
        assert_eq!(client_mirror.entities.len(), 3);
        assert!(
            client_mirror.entities[&e_far_culled]
                .state_equals(&server.entities[&e_far_culled].state)
        );

        // 5. Despawn e_near + emit cosmetic -> removed from client mirror cleanly
        server.advance_tick();
        assert!(server.remove_entity(e_near));
        server.emit_cosmetic(CosmeticEvent::SpawnVfx {
            vfx_id: 99,
            pos: Vec3::new(15.0, 0.0, 0.0),
            rot_yaw_deg: 0.0,
            scale: 1.0,
        });
        let snap5 = server.build_delta_for_client(c1, c1_pos, snap4.tick);
        assert_eq!(snap5.removed_ids, vec![e_near]);
        assert_eq!(snap5.cosmetics.len(), 1);
        DeltaReplicationLog::apply_delta(&mut client_mirror, &snap5);
        assert!(!client_mirror.entities.contains_key(&e_near));
        assert_eq!(client_mirror.received_cosmetics.len(), 1);

        // 6. Moving out of relevancy emits removal, moving back re-syncs full state; packet retry is idempotent
        server.advance_tick();
        server
            .set_pos(e_far_culled, Vec3::new(300.0, 0.0, 0.0))
            .unwrap();
        let snap6 = server.build_delta_for_client(c1, c1_pos, snap5.tick);
        assert_eq!(snap6.removed_ids, vec![e_far_culled]);
        DeltaReplicationLog::apply_delta(&mut client_mirror, &snap6);
        assert!(!client_mirror.entities.contains_key(&e_far_culled));

        // Retry with same since_tick reproduces removal cleanly
        let snap6_retry = server.build_delta_for_client(c1, c1_pos, snap5.tick);
        assert_eq!(snap6_retry.removed_ids, vec![e_far_culled]);

        // Acknowledge snap6 and walk e_far_culled back inside range -> full DIRTY_ALL resync
        server.advance_tick();
        let snap7_ack = server.build_delta_for_client(c1, c1_pos, snap6.tick);
        assert!(snap7_ack.is_empty());
        server.advance_tick();
        server
            .set_pos(e_far_culled, Vec3::new(50.0, 0.0, 0.0))
            .unwrap();
        let snap8 = server.build_delta_for_client(c1, c1_pos, snap7_ack.tick);
        assert_eq!(snap8.updates.len(), 1);
        assert_eq!(snap8.updates[0].dirty_mask, dirty_bits::ALL);
        DeltaReplicationLog::apply_delta(&mut client_mirror, &snap8);
        assert!(
            client_mirror.entities[&e_far_culled]
                .state_equals(&server.entities[&e_far_culled].state)
        );

        // 7. GlobalSave serde round-trip on DeltaReplicationLog & ClientWorldMirror
        let json = serde_json::to_string(&(&server, &client_mirror)).unwrap();
        let (decoded_srv, decoded_cli): (DeltaReplicationLog, ClientWorldMirror) =
            serde_json::from_str(&json).unwrap();
        assert_eq!(server, decoded_srv);
        assert_eq!(client_mirror, decoded_cli);
    }

    #[test]
    fn replication_systems_run_inside_bevy_ecs_world() {
        let mut world = bevy_ecs::world::World::new();
        let npc = aid(9);
        let p1 = pid(1);

        let mut pools = ObjectPoolManager::new();
        pools
            .register_pool(ObjectPoolSettings {
                pool_class: "BP_Bolt".to_string(),
                amount_to_pool: 2,
                max_lifetime_s: 0.05,
                create_on_dedicated_server: true,
                create_on_listen_server: true,
                create_on_client: true,
            })
            .unwrap();
        pools.acquire("BP_Bolt", Vec3::ZERO).unwrap();

        let mut hib = ProximityHibernator::new();
        hib.register_actor(npc, Vec3::ZERO);

        let mut dlg = WorldDialogueManager::new();
        dlg.register_npc(
            npc,
            Vec3::ZERO,
            5.0,
            vec![BarkLine {
                line_tag: "Dialogue.Guard.Hello".to_string(),
                text: "Stay alert.".to_string(),
            }],
        );

        world.insert_resource(pools);
        world.insert_resource(hib);
        world.insert_resource(dlg);
        world.insert_resource(ReplicationPlayerPositions {
            players: vec![(p1, Vec3::new(2.0, 0.0, 0.0))],
        });
        world.insert_resource(bevy_ecs::prelude::Messages::<WorldBarkEvent>::default());
        world.spawn((
            EntityNetState::new(npc, 1, Vec3::ZERO, 100.0),
            CharacterOptimizer::new(),
            ProximityActorState {
                actor_id: npc,
                pos: Vec3::ZERO,
                nearest_player_dist_m: 0.0,
                player_in_range: false,
                outside_elapsed_s: 0.0,
                hibernating: false,
            },
        ));

        let mut schedule = bevy_ecs::schedule::Schedule::default();
        schedule.add_systems((
            tick_object_pools_system,
            tick_character_optimizers_system,
            tick_proximity_hibernator_system,
            tick_world_dialogue_system,
        ));
        for _ in 0..4 {
            schedule.run(&mut world);
        }

        // Pool lifetime 0.05 s elapsed across 4 ticks (4 * 1/60 = 0.0667 s) -> auto-reclaimed
        assert_eq!(world.resource::<ObjectPoolManager>().active_count("BP_Bolt"), 0);

        // Bark event fired once upon player proximity
        let barks = world.resource::<bevy_ecs::prelude::Messages<WorldBarkEvent>>();
        assert_eq!(barks.len(), 1);
    }
}
