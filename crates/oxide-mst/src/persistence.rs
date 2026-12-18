// SPDX-License-Identifier: MPL-2.0
//! MST Pro persistence (`AC_GM_SaveManager`: `300 s × 5` rotating slots, SHA-256 integrity,
//! `SuppressPlacedActorOnLoad` editor tombstones) and `AC_GS_LevelInstanceManager`
//! (`0.25 s` retry multicast load/unload) for `oxide-mst`.

use std::collections::{BTreeMap, BTreeSet};

use bevy_ecs::prelude::Resource;
use bevy_math::Vec3;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::abilities::{AbilityBar, WeaponCombatState};
use crate::building::BuildingSystem;
use crate::farming::FarmingWorld;
use crate::fishing::FishingWorld;
use crate::harvesting::HarvestingWorld;
use crate::ids::{DeterministicRng, MstError, PersistentActorId, PlayerId, RecipeId, SimTick};
use crate::inventory::{EquipmentLoadout, Hotbar, JigsawContainer};
use crate::multiplayer::{
    ChatSystem, GuildManager, PlayerManager, ScoreManager, SessionManager, TeamManager,
};
use crate::production::ProductionWorld;
use crate::progression::{DatabankJournal, PlayerProgression, UnlockDag};
use crate::replication::ActorIdentity;
use crate::vitals::PlayerVitals;
use crate::weather::WeatherAndTimeWorld;

/// Current binary/JSON envelope schema version for `MstWorldSaveEnvelope`.
pub const SAVE_SCHEMA_VERSION: u32 = 1;
/// Default `AC_GM_SaveManager` auto-save cadence in seconds (`300.0 s`).
pub const DEFAULT_AUTO_SAVE_INTERVAL_S: f32 = 300.0;
/// Default rotating save slot count (`5`).
pub const DEFAULT_MAX_SAVE_COUNT: usize = 5;
/// Default `AC_GS_LevelInstanceManager` retry interval in seconds (`0.25 s`).
pub const DEFAULT_PLACED_UNLOAD_RETRY_INTERVAL_S: f32 = 0.25;

/// Auto-save configuration mirroring `AC_GM_SaveManager` defaults (`300 s × 5` slots).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct GlobalSaveConfig {
    /// Whether periodic auto-saving is enabled.
    pub auto_save: bool,
    /// Interval in seconds between rotating auto-saves (`300.0 s`).
    pub auto_save_interval_s: f32,
    /// Maximum rotating save slots retained (`5`).
    pub max_save_count: usize,
}

impl Default for GlobalSaveConfig {
    fn default() -> Self {
        Self {
            auto_save: true,
            auto_save_interval_s: DEFAULT_AUTO_SAVE_INTERVAL_S,
            max_save_count: DEFAULT_MAX_SAVE_COUNT,
        }
    }
}

/// Complete serializable snapshot of a single player's state across all MST subsystems.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlayerSaveRecord {
    pub id: PlayerId,
    pub name: String,
    pub pos: Vec3,
    pub yaw_deg: f32,
    pub vitals: PlayerVitals,
    pub inventory: JigsawContainer,
    pub hotbar: Hotbar,
    pub equipment: EquipmentLoadout,
    pub progression: PlayerProgression,
    pub databank: DatabankJournal,
    pub ability_bar: AbilityBar,
    pub combat: WeaponCombatState,
    pub identity: ActorIdentity,
    pub known_recipes: BTreeSet<RecipeId>,
}

/// Multicast RPC emitted by [`LevelInstanceManager`] (`AC_GS_LevelInstanceManager`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum LevelInstanceRpc {
    Load { instance_name: String },
    Unload { instance_name: String },
    UnloadAllWorldInstances,
}

/// Authoritative world-instance streaming & deferred unload retry manager
/// (`AC_GS_LevelInstanceManager`, `placed_unload_retry_interval_s = 0.25`).
#[derive(Resource, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LevelInstanceManager {
    /// Retry cadence in seconds when an unload is blocked (`0.25 s`).
    pub placed_unload_retry_interval_s: f32,
    /// Currently loaded level instance names.
    pub loaded_instances: BTreeSet<String>,
    /// Deferred unloads keyed by instance name with remaining retry countdown in seconds.
    pub pending_unloads: BTreeMap<String, f32>,
    /// Pending multicast RPCs queued for replication to clients.
    pub multicast_events: Vec<LevelInstanceRpc>,
}

impl Default for LevelInstanceManager {
    fn default() -> Self {
        Self::new()
    }
}

impl LevelInstanceManager {
    /// Construct a [`LevelInstanceManager`] with MST default `0.25 s` retry interval.
    #[must_use]
    pub fn new() -> Self {
        Self {
            placed_unload_retry_interval_s: DEFAULT_PLACED_UNLOAD_RETRY_INTERVAL_S,
            loaded_instances: BTreeSet::new(),
            pending_unloads: BTreeMap::new(),
            multicast_events: Vec::new(),
        }
    }

    /// Whether `instance_name` is currently loaded.
    #[inline]
    #[must_use]
    pub fn is_loaded(&self, instance_name: &str) -> bool {
        self.loaded_instances.contains(instance_name)
    }

    /// Request loading `instance_name`, cancelling any pending unload and emitting
    /// [`LevelInstanceRpc::Load`] if newly loaded.
    pub fn request_load(&mut self, instance_name: impl Into<String>) -> bool {
        let name = instance_name.into();
        if name.trim().is_empty() {
            return false;
        }
        self.pending_unloads.remove(&name);
        if self.loaded_instances.insert(name.clone()) {
            self.multicast_events
                .push(LevelInstanceRpc::Load { instance_name: name });
            true
        } else {
            false
        }
    }

    /// Request unloading `instance_name`. If `can_unload_immediately` is `true`, unloads and emits
    /// [`LevelInstanceRpc::Unload`]; otherwise schedules a `0.25 s` retry in `pending_unloads`.
    pub fn request_unload(
        &mut self,
        instance_name: impl Into<String>,
        can_unload_immediately: bool,
    ) -> bool {
        let name = instance_name.into();
        if !self.loaded_instances.contains(&name) {
            self.pending_unloads.remove(&name);
            return false;
        }
        if can_unload_immediately {
            self.pending_unloads.remove(&name);
            self.loaded_instances.remove(&name);
            self.multicast_events
                .push(LevelInstanceRpc::Unload { instance_name: name });
            true
        } else {
            self.pending_unloads
                .entry(name)
                .or_insert_with(|| self.placed_unload_retry_interval_s.max(0.01));
            false
        }
    }

    /// Unload all loaded level instances immediately and emit [`LevelInstanceRpc::UnloadAllWorldInstances`].
    pub fn unload_all_world_instances(&mut self) {
        self.loaded_instances.clear();
        self.pending_unloads.clear();
        self.multicast_events
            .push(LevelInstanceRpc::UnloadAllWorldInstances);
    }

    /// Advance deferred unload retry timers by `dt_s` and unload any instances for which
    /// `can_unload(name)` returns `true`.
    pub fn tick(&mut self, dt_s: f32, mut can_unload: impl FnMut(&str) -> bool) -> Vec<String> {
        if self.pending_unloads.is_empty() || !dt_s.is_finite() || dt_s <= 0.0 {
            return Vec::new();
        }
        let retry_interval = self.placed_unload_retry_interval_s.max(0.01);
        let keys: Vec<String> = self.pending_unloads.keys().cloned().collect();
        let mut unloaded = Vec::new();

        for name in keys {
            let Some(timer) = self.pending_unloads.get_mut(&name) else {
                continue;
            };
            *timer -= dt_s;
            if *timer <= 1e-6 {
                if can_unload(&name) {
                    self.pending_unloads.remove(&name);
                    if self.loaded_instances.remove(&name) {
                        self.multicast_events.push(LevelInstanceRpc::Unload {
                            instance_name: name.clone(),
                        });
                        unloaded.push(name);
                    }
                } else {
                    *timer = retry_interval;
                }
            }
        }

        unloaded
    }

    /// Convenience wrapper around [`Self::tick`] assuming all pending unloads are now ready.
    pub fn tick_ready(&mut self, dt_s: f32) -> Vec<String> {
        self.tick(dt_s, |_| true)
    }

    /// Drain queued multicast level-instance RPC events.
    pub fn drain_multicast_events(&mut self) -> Vec<LevelInstanceRpc> {
        std::mem::take(&mut self.multicast_events)
    }
}

/// Complete deterministic, SHA-256-verified world save envelope covering every MST subsystem.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MstWorldSaveEnvelope {
    pub schema_version: u32,
    pub map_name: String,
    pub saved_tick: SimTick,
    pub rng: DeterministicRng,
    pub players: BTreeMap<u32, PlayerSaveRecord>,
    /// `SuppressPlacedActorOnLoad` tombstones for destroyed/swapped editor-placed actors.
    pub suppressed_editor_actors: BTreeSet<PersistentActorId>,
    pub building: BuildingSystem,
    pub farming: FarmingWorld,
    pub fishing: FishingWorld,
    pub weather: WeatherAndTimeWorld,
    pub harvesting: HarvestingWorld,
    pub production: ProductionWorld,
    pub session: SessionManager,
    pub player_mgr: PlayerManager,
    pub teams: TeamManager,
    pub scores: ScoreManager,
    pub chat: ChatSystem,
    pub guilds: GuildManager,
    pub unlock_dag: UnlockDag,
    pub level_instances: LevelInstanceManager,
    pub payload_sha256: String,
}

impl MstWorldSaveEnvelope {
    /// Compute canonical SHA-256 hex digest over deterministic JSON with `payload_sha256` blanked.
    pub fn compute_sha256_hex(&self) -> Result<String, MstError> {
        let mut canonical = self.clone();
        canonical.payload_sha256.clear();
        let bytes = serde_json::to_vec(&canonical)?;
        let digest = Sha256::digest(&bytes);
        Ok(bytes_to_hex(&digest))
    }

    /// Stamp `self.payload_sha256` with the computed canonical SHA-256 hex digest and return it.
    pub fn finalize(&mut self) -> Result<String, MstError> {
        let hex = self.compute_sha256_hex()?;
        self.payload_sha256 = hex.clone();
        Ok(hex)
    }

    /// Verify schema version and SHA-256 payload integrity, returning an error if corrupted or tampered.
    pub fn verify_integrity(&self) -> Result<(), MstError> {
        if self.schema_version != SAVE_SCHEMA_VERSION {
            return Err(MstError::Persistence(format!(
                "unsupported save schema version {} (expected {SAVE_SCHEMA_VERSION})",
                self.schema_version
            )));
        }
        if self.payload_sha256.is_empty() {
            return Err(MstError::Persistence(
                "missing payload_sha256 integrity digest".to_string(),
            ));
        }
        let expected = self.compute_sha256_hex()?;
        if expected != self.payload_sha256 {
            return Err(MstError::Persistence(format!(
                "save integrity verification failed: expected SHA-256 {expected}, found {}",
                self.payload_sha256
            )));
        }
        Ok(())
    }
}

/// Authoritative global save manager (`AC_GM_SaveManager`) managing `5` rotating slots,
/// `300.0 s` auto-save timer, SHA-256 integrity verification, and editor tombstone suppression.
#[derive(Resource, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct GlobalSaveManager {
    pub config: GlobalSaveConfig,
    pub slots: Vec<Option<MstWorldSaveEnvelope>>,
    pub last_slot_index: Option<usize>,
    pub auto_save_timer_s: f32,
    pub suppressed_editor_actors: BTreeSet<PersistentActorId>,
}

impl Default for GlobalSaveManager {
    fn default() -> Self {
        Self::new(GlobalSaveConfig::default())
    }
}

impl GlobalSaveManager {
    /// Create a [`GlobalSaveManager`] with `config.max_save_count` empty rotating slots.
    #[must_use]
    pub fn new(config: GlobalSaveConfig) -> Self {
        let count = config.max_save_count.max(1);
        Self {
            config,
            slots: vec![None; count],
            last_slot_index: None,
            auto_save_timer_s: 0.0,
            suppressed_editor_actors: BTreeSet::new(),
        }
    }

    /// Save `envelope` into explicit `slot`, merging editor tombstones and stamping SHA-256.
    pub fn save_slot(
        &mut self,
        slot: usize,
        mut envelope: MstWorldSaveEnvelope,
    ) -> Result<String, MstError> {
        if slot >= self.slots.len() {
            return Err(MstError::Persistence(format!(
                "save slot {slot} out of range 0..{}",
                self.slots.len()
            )));
        }
        envelope
            .suppressed_editor_actors
            .extend(self.suppressed_editor_actors.iter().copied());
        let sha = envelope.finalize()?;
        self.slots[slot] = Some(envelope);
        self.last_slot_index = Some(slot);
        Ok(sha)
    }

    /// Save `envelope` into the next rotating slot (`0..max_save_count`) and return its slot index.
    pub fn auto_save_rotate(&mut self, mut envelope: MstWorldSaveEnvelope) -> usize {
        if self.slots.is_empty() {
            self.slots.resize(self.config.max_save_count.max(1), None);
        }
        let next_slot = match self.last_slot_index {
            Some(prev) => (prev + 1) % self.slots.len(),
            None => 0,
        };
        envelope
            .suppressed_editor_actors
            .extend(self.suppressed_editor_actors.iter().copied());
        let _ = envelope.finalize();
        self.slots[next_slot] = Some(envelope);
        self.last_slot_index = Some(next_slot);
        next_slot
    }

    /// Load and integrity-verify the save envelope stored in `slot`.
    pub fn load_slot(&self, slot: usize) -> Result<&MstWorldSaveEnvelope, MstError> {
        let slot_ref = self.slots.get(slot).ok_or_else(|| {
            MstError::Persistence(format!(
                "save slot {slot} out of range 0..{}",
                self.slots.len()
            ))
        })?;
        let env = slot_ref
            .as_ref()
            .ok_or_else(|| MstError::Persistence(format!("save slot {slot} is empty")))?;
        env.verify_integrity()?;
        Ok(env)
    }

    /// Load and integrity-verify the most recently written save slot (`last_slot_index`).
    pub fn load_latest(&self) -> Result<(usize, &MstWorldSaveEnvelope), MstError> {
        let idx = self
            .last_slot_index
            .ok_or_else(|| MstError::Persistence("no save slots have been written yet".to_string()))?;
        let env = self.load_slot(idx)?;
        Ok((idx, env))
    }

    /// Mark an editor-placed actor as destroyed/swapped (`SuppressPlacedActorOnLoad`).
    pub fn suppress_placed_actor(&mut self, actor_id: PersistentActorId) {
        if actor_id.is_valid() {
            self.suppressed_editor_actors.insert(actor_id);
        }
    }

    /// Query whether `actor_id` has a `SuppressPlacedActorOnLoad` tombstone.
    #[inline]
    #[must_use]
    pub fn is_actor_suppressed(&self, actor_id: PersistentActorId) -> bool {
        self.suppressed_editor_actors.contains(&actor_id)
    }

    /// Advance the auto-save accumulator by `dt_s`, returning `true` when an auto-save is due.
    #[inline]
    pub fn tick_auto_save(&mut self, dt_s: f32) -> bool {
        if !self.config.auto_save
            || !dt_s.is_finite()
            || dt_s <= 0.0
            || self.config.auto_save_interval_s <= 0.0
        {
            return false;
        }
        self.auto_save_timer_s += dt_s;
        if self.auto_save_timer_s + 1e-5 >= self.config.auto_save_interval_s {
            self.auto_save_timer_s =
                (self.auto_save_timer_s - self.config.auto_save_interval_s).max(0.0);
            true
        } else {
            false
        }
    }
}

fn bytes_to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    let mut s = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        let _ = write!(s, "{b:02x}");
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_envelope() -> MstWorldSaveEnvelope {
        MstWorldSaveEnvelope {
            schema_version: SAVE_SCHEMA_VERSION,
            map_name: "HyperDevEdition_CoreIslands".to_string(),
            saved_tick: SimTick(120),
            rng: DeterministicRng::new(42),
            players: BTreeMap::new(),
            suppressed_editor_actors: BTreeSet::new(),
            building: BuildingSystem::new(),
            farming: FarmingWorld::new(42),
            fishing: FishingWorld::new(42),
            weather: WeatherAndTimeWorld::new(42),
            harvesting: HarvestingWorld::new(42),
            production: ProductionWorld::new(),
            session: SessionManager::default(),
            player_mgr: PlayerManager::default(),
            teams: TeamManager::default(),
            scores: ScoreManager::default(),
            chat: ChatSystem::default(),
            guilds: GuildManager::default(),
            unlock_dag: UnlockDag::default(),
            level_instances: LevelInstanceManager::new(),
            payload_sha256: String::new(),
        }
    }

    #[test]
    fn rotating_save_slots_sha256_integrity_and_tamper_detection() {
        let mut mgr = GlobalSaveManager::default();
        assert_eq!(mgr.slots.len(), 5);
        assert!(mgr.config.auto_save);
        assert_eq!(mgr.config.auto_save_interval_s, 300.0);

        // Rotate through 7 saves (wraps 0..5)
        for i in 0..7_u64 {
            let mut env = sample_envelope();
            env.saved_tick = SimTick(100 + i);
            let slot = mgr.auto_save_rotate(env);
            assert_eq!(slot, (i as usize) % 5);
        }

        let (latest_idx, latest_env) = mgr.load_latest().unwrap();
        assert_eq!(latest_idx, 1);
        assert_eq!(latest_env.saved_tick, SimTick(106));
        assert!(latest_env.verify_integrity().is_ok());

        // Suppress editor actor tombstone
        mgr.suppress_placed_actor(PersistentActorId(999));
        assert!(mgr.is_actor_suppressed(PersistentActorId(999)));
        let sha = mgr.save_slot(4, sample_envelope()).unwrap();
        assert_eq!(sha.len(), 64);
        assert!(mgr.load_slot(4).unwrap().suppressed_editor_actors.contains(&PersistentActorId(999)));

        // Tampering detection
        let mut tampered = mgr.load_slot(4).unwrap().clone();
        tampered.saved_tick = SimTick(9999);
        assert!(tampered.verify_integrity().is_err());

        mgr.slots[4].as_mut().unwrap().map_name.push_str("_tampered");
        assert!(mgr.load_slot(4).is_err());
    }

    #[test]
    fn level_instance_manager_load_and_025s_unload_retry() {
        let mut lim = LevelInstanceManager::new();
        assert_eq!(lim.placed_unload_retry_interval_s, 0.25);

        assert!(lim.request_load("Island_Cave_01"));
        assert!(!lim.request_load("Island_Cave_01"));
        assert!(lim.is_loaded("Island_Cave_01"));

        // Blocked unload schedules 0.25s retry
        assert!(!lim.request_unload("Island_Cave_01", false));
        assert!(lim.is_loaded("Island_Cave_01"));
        assert!(lim.pending_unloads.contains_key("Island_Cave_01"));

        // Still blocked after 0.25s -> resets retry
        let mut allow = false;
        assert!(lim.tick(0.25, |_| allow).is_empty());
        assert!(lim.is_loaded("Island_Cave_01"));

        // Allowed on next 0.25s tick
        allow = true;
        let unloaded = lim.tick(0.25, |_| allow);
        assert_eq!(unloaded, vec!["Island_Cave_01"]);
        assert!(!lim.is_loaded("Island_Cave_01"));

        lim.request_load("Island_Vault");
        lim.unload_all_world_instances();
        assert!(!lim.is_loaded("Island_Vault"));

        let rpcs = lim.drain_multicast_events();
        assert_eq!(
            rpcs,
            vec![
                LevelInstanceRpc::Load {
                    instance_name: "Island_Cave_01".to_string()
                },
                LevelInstanceRpc::Unload {
                    instance_name: "Island_Cave_01".to_string()
                },
                LevelInstanceRpc::Load {
                    instance_name: "Island_Vault".to_string()
                },
                LevelInstanceRpc::UnloadAllWorldInstances,
            ]
        );
    }
}
