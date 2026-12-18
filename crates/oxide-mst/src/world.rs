// SPDX-License-Identifier: MPL-2.0
//! Single-line plug-and-play `MstWorld`, `MstServer`, and `MstClient` built natively on
//! `bevy_ecs 0.20.1`, unifying all MST Pro gameplay, replication, and SHA-256 persistence.

use std::collections::{BTreeMap, BTreeSet};

use bevy_ecs::prelude::{Component, Entity, Resource, World};
use bevy_math::Vec3;
use serde::{Deserialize, Serialize};

use crate::abilities::{AbilityBar, AbilityCatalog, WeaponCombatState};
use crate::building::{BuildingSystem, PlacementQuery, SnapMatch, UpgradeResult};
use crate::data::{ItemQty, MstRegistry};
use crate::farming::{FarmingWorld, HarvestYield, PlotSize};
use crate::fishing::{CastState, FishCatch, FishingEvent, FishingWorld};
use crate::harvesting::{
    BerryColor, FoliagePickupKind, HarvestingCatalog, HarvestingWorld, IsmInstanceKey, OreKind,
    RespawnPreset,
};
use crate::ids::{DeterministicRng, ItemId, MstError, PersistentActorId, PlayerId, QualityTier, RecipeId, SimTick};
use crate::inventory::{EquipmentLoadout, Hotbar, ItemAllocator, JigsawContainer, grant_mst_startkit};
use crate::multiplayer::{
    ChatChannel, ChatParticipant, ChatSubmitOutcome, ChatSystem, GuildManager, PlayerManager,
    ScoreManager, SessionManager, SessionSettings, SlashCommand, SurvivalGameModeDefaults,
    TeamManager, TradeReceipt, VendorInstance,
};
use crate::persistence::{
    GlobalSaveConfig, GlobalSaveManager, LevelInstanceManager, MstWorldSaveEnvelope,
    PlayerSaveRecord, SAVE_SCHEMA_VERSION,
};
use crate::production::{ProductionState, ProductionWorld, RecipeKnowledge};
use crate::progression::{DatabankJournal, PlayerProgression, UnlockDag};
use crate::replication::{
    ActorIdentity, CharacterOptimizer, CosmeticEvent, CosmeticReplicationBus, ClientWorldMirror,
    DeltaReplicationLog, DeltaSnapshot, EntityNetState, ObjectPoolManager, ProximityHibernator,
    WorldDialogueManager,
};
use crate::vitals::PlayerVitals;
use crate::weather::{WeatherAndTimeWorld, WeatherKind};

/// Replicated entity kind code for players in [`DeltaReplicationLog`].
pub const ENTITY_KIND_PLAYER: u16 = 1;
/// Replicated entity kind code for placed buildables in [`DeltaReplicationLog`].
pub const ENTITY_KIND_BUILDABLE: u16 = 2;
/// Replicated entity kind code for crafting/fuel stations in [`DeltaReplicationLog`].
pub const ENTITY_KIND_STATION: u16 = 3;
/// Replicated entity kind code for live choppable trees in [`DeltaReplicationLog`].
pub const ENTITY_KIND_TREE: u16 = 4;
/// Replicated entity kind code for mineable rocks in [`DeltaReplicationLog`].
pub const ENTITY_KIND_ROCK: u16 = 5;
/// Replicated entity kind code for berry bushes in [`DeltaReplicationLog`].
pub const ENTITY_KIND_BUSH: u16 = 6;
/// Replicated entity kind code for NPC vendors in [`DeltaReplicationLog`].
pub const ENTITY_KIND_VENDOR: u16 = 7;

const PLAYER_ACTOR_BASE: u32 = 0x1000_0000;
const STATION_ACTOR_BASE: u32 = 0x2000_0001;
const HARVEST_ACTOR_BASE: u32 = 0x3000_0001;
const VENDOR_ACTOR_BASE: u32 = 0x4000_0001;
const EDITOR_ISM_ACTOR_BASE: u32 = 0x6000_0000;
const BLACKSMITH_SEED_OFFSET: u64 = 0xB1AC_45A1_7400_0001;

/// Configuration for constructing an [`MstWorld`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MstWorldConfig {
    pub seed: u64,
    pub map_name: String,
    pub save_config: GlobalSaveConfig,
    pub game_defaults: SurvivalGameModeDefaults,
    pub session_settings: SessionSettings,
}

impl Default for MstWorldConfig {
    fn default() -> Self {
        Self {
            seed: 42,
            map_name: "HyperDevEdition_CoreIslands".to_string(),
            save_config: GlobalSaveConfig::default(),
            game_defaults: SurvivalGameModeDefaults::default(),
            session_settings: SessionSettings::default(),
        }
    }
}

/// ECS component tracking a player's world transform, identity, and explicitly learned recipes.
#[derive(Component, Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlayerWorldMeta {
    pub id: PlayerId,
    pub name: String,
    pub pos: Vec3,
    pub yaw_deg: f32,
    pub known_recipes: BTreeSet<RecipeId>,
}

/// ECS resource holding parsed [`HarvestingCatalog`] presets for zero-reparse runtime harvesting.
#[derive(Resource, Clone, Debug)]
pub struct WorldHarvestingCatalog(pub HarvestingCatalog);

/// ECS resource holding stocked NPC [`VendorInstance`]s keyed by `DT_VendorTradeLists` row name.
#[derive(Resource, Clone, Debug, Default)]
pub struct WorldVendors(pub BTreeMap<String, VendorInstance>);

/// Combined recipe knowledge view checking both `PlayerWorldMeta::known_recipes` and
/// `PlayerProgression::unlocked_recipes`.
struct CombinedRecipeKnowledge<'a> {
    known: &'a BTreeSet<RecipeId>,
    unlocked: &'a BTreeSet<RecipeId>,
}

impl RecipeKnowledge for CombinedRecipeKnowledge<'_> {
    fn knows(&self, recipe_id: RecipeId) -> bool {
        self.known.contains(&recipe_id) || self.unlocked.contains(&recipe_id)
    }
}

/// Authoritative MST simulation world backed by `bevy_ecs::world::World`.
#[derive(Debug)]
pub struct MstWorld {
    pub ecs: World,
    map_name: String,
    saved_tick: SimTick,
    rng: DeterministicRng,
    next_player_id: u32,
    player_entities: BTreeMap<u32, Entity>,
    editor_ism_actors: BTreeMap<IsmInstanceKey, PersistentActorId>,
    tree_species_by_ism: BTreeMap<IsmInstanceKey, String>,
    last_tree_chopper: BTreeMap<PersistentActorId, PlayerId>,
    station_positions: BTreeMap<PersistentActorId, Vec3>,
    station_craft_owners: BTreeMap<PersistentActorId, PlayerId>,
    buildable_to_plot: BTreeMap<PersistentActorId, u32>,
    perishable_accum_s: f32,
    streaming_accum_s: f32,
    scratch_positions: Vec<Vec3>,
    scratch_player_pairs: Vec<(PlayerId, Vec3)>,
    scratch_hp_sync: Vec<(PersistentActorId, f32)>,
    scratch_players: Vec<(u32, Entity)>,
}

impl MstWorld {
    /// One-line constructor creating a survival island populated with Chaos/Material/Instant
    /// ISM trees, staged `Iron`/`Coal`/`Stone` ore veins, berry bushes, `Lake`/`Ocean`/`Pond`/`River`
    /// fishing spots + water volumes, and a stocked `Blacksmith` vendor.
    pub fn new_survival_island(seed: u64) -> Result<Self, MstError> {
        Self::with_config(MstWorldConfig {
            seed,
            ..MstWorldConfig::default()
        })
    }

    /// Construct a survival island [`MstWorld`] from an explicit [`MstWorldConfig`].
    pub fn with_config(config: MstWorldConfig) -> Result<Self, MstError> {
        let registry = MstRegistry::builtin()?;
        let harvesting_cat = HarvestingCatalog::builtin()?;
        let unlock_dag = UnlockDag::builtin_survival_tree(&registry)?;

        let mut session = SessionManager::default();
        session.settings = config.session_settings.clone();
        session.game_defaults = config.game_defaults.clamped();
        let _ = session.start_session();

        let mut weather = WeatherAndTimeWorld::new(config.seed ^ 0x5745_4154);
        weather.set_cycle_speed(session.game_defaults.day_night_cycle_speed);

        let mut farming = FarmingWorld::new(config.seed ^ 0x4641_524D);
        sync_farming_env(&weather, &mut farming);

        let mut fishing = FishingWorld::new(config.seed ^ 0x4649_5348);
        sync_fishing_env(&weather, &mut fishing);
        populate_island_waters(&registry, &mut fishing);

        let mut harvesting = HarvestingWorld::new(config.seed ^ 0x4841_5256);
        harvesting.next_actor_id = HARVEST_ACTOR_BASE;

        let mut editor_ism_actors = BTreeMap::new();
        let mut tree_species_by_ism = BTreeMap::new();
        populate_island_ism_trees(
            &mut harvesting,
            &mut editor_ism_actors,
            &mut tree_species_by_ism,
        );
        populate_island_ores_and_bushes(&harvesting_cat, &mut harvesting);

        let mut production = ProductionWorld::new();
        production.next_station_actor_id = STATION_ACTOR_BASE;

        let mut vendors = BTreeMap::new();
        let blacksmith = VendorInstance::stocked_by_name(
            "Blacksmith",
            &registry,
            config.seed ^ BLACKSMITH_SEED_OFFSET,
        )?;
        vendors.insert("Blacksmith".to_string(), blacksmith);

        let mut dialogue = WorldDialogueManager::new();
        let mut hibernator = ProximityHibernator::new();
        let vendor_id = PersistentActorId(VENDOR_ACTOR_BASE);
        let vendor_pos = Vec3::new(6.0, -4.0, 0.0);
        hibernator.register_actor(vendor_id, vendor_pos);
        dialogue.register_npc(
            vendor_id,
            vendor_pos,
            10.0,
            vec![crate::replication::BarkLine {
                line_tag: "Dialogue.Vendor.Blacksmith.Greeting".to_string(),
                text: "Fine ore and forged steel—step up to the anvil.".to_string(),
            }],
        );

        let mut delta_log = DeltaReplicationLog::new();
        seed_initial_replication(&harvesting, &mut delta_log, vendor_pos);

        let mut ecs = World::new();
        ecs.insert_resource(registry);
        ecs.insert_resource(WorldHarvestingCatalog(harvesting_cat));
        ecs.insert_resource(WorldVendors(vendors));
        ecs.insert_resource(AbilityCatalog::default());
        ecs.insert_resource(ItemAllocator::new(config.seed ^ 0x4C4F_4F54));
        ecs.insert_resource(BuildingSystem::new());
        ecs.insert_resource(farming);
        ecs.insert_resource(fishing);
        ecs.insert_resource(weather);
        ecs.insert_resource(harvesting);
        ecs.insert_resource(production);
        ecs.insert_resource(unlock_dag);
        ecs.insert_resource(session);
        ecs.insert_resource(PlayerManager::default());
        ecs.insert_resource(TeamManager::default());
        ecs.insert_resource(ScoreManager::default());
        ecs.insert_resource(ChatSystem::default());
        ecs.insert_resource(GuildManager::default());
        ecs.insert_resource(CosmeticReplicationBus::default());
        ecs.insert_resource(ObjectPoolManager::new());
        ecs.insert_resource(hibernator);
        ecs.insert_resource(dialogue);
        ecs.insert_resource(delta_log);
        ecs.insert_resource(GlobalSaveManager::new(config.save_config));
        ecs.insert_resource(LevelInstanceManager::new());

        Ok(Self {
            ecs,
            map_name: config.map_name,
            saved_tick: SimTick(0),
            rng: DeterministicRng::new(config.seed),
            next_player_id: 1,
            player_entities: BTreeMap::new(),
            editor_ism_actors,
            tree_species_by_ism,
            last_tree_chopper: BTreeMap::new(),
            station_positions: BTreeMap::new(),
            station_craft_owners: BTreeMap::new(),
            buildable_to_plot: BTreeMap::new(),
            perishable_accum_s: 0.0,
            streaming_accum_s: 0.0,
            scratch_positions: Vec::with_capacity(8),
            scratch_player_pairs: Vec::with_capacity(8),
            scratch_hp_sync: Vec::with_capacity(8),
            scratch_players: Vec::with_capacity(8),
        })
    }

    /// Restore a full [`MstWorld`] from a SHA-256 verified [`MstWorldSaveEnvelope`],
    /// validating integrity and enforcing `suppressed_editor_actors` tombstones.
    pub fn from_save_envelope(envelope: &MstWorldSaveEnvelope) -> Result<Self, MstError> {
        envelope.verify_integrity()?;
        envelope.unlock_dag.validate()?;

        let registry = MstRegistry::builtin()?;
        let harvesting_cat = HarvestingCatalog::builtin()?;

        let mut harvesting = envelope.harvesting.clone();
        let mut editor_ism_actors = BTreeMap::new();
        let mut tree_species_by_ism = BTreeMap::new();
        populate_island_ism_lookup(&mut editor_ism_actors, &mut tree_species_by_ism);

        // Enforce SuppressPlacedActorOnLoad tombstones on restore.
        for &suppressed_id in &envelope.suppressed_editor_actors {
            harvesting.trees.remove(&suppressed_id);
            harvesting.rocks.remove(&suppressed_id);
            harvesting.berry_bushes.remove(&suppressed_id);
            harvesting.foliage_pickups.remove(&suppressed_id);
            if let Some((&key, _)) = editor_ism_actors
                .iter()
                .find(|&(_, &actor)| actor == suppressed_id)
                && let Some(entry) = harvesting.ism_swap.instances.get_mut(&key)
            {
                entry.removed = true;
            }
        }

        let mut vendors = BTreeMap::new();
        let blacksmith =
            VendorInstance::stocked_by_name("Blacksmith", &registry, BLACKSMITH_SEED_OFFSET)?;
        vendors.insert("Blacksmith".to_string(), blacksmith);

        let mut dialogue = WorldDialogueManager::new();
        let mut hibernator = ProximityHibernator::new();
        let vendor_id = PersistentActorId(VENDOR_ACTOR_BASE);
        let vendor_pos = Vec3::new(6.0, -4.0, 0.0);
        hibernator.register_actor(vendor_id, vendor_pos);
        dialogue.register_npc(
            vendor_id,
            vendor_pos,
            10.0,
            vec![crate::replication::BarkLine {
                line_tag: "Dialogue.Vendor.Blacksmith.Greeting".to_string(),
                text: "Fine ore and forged steel—step up to the anvil.".to_string(),
            }],
        );

        let mut delta_log = DeltaReplicationLog::new();
        delta_log.current_tick = envelope.saved_tick.max(SimTick(1));
        seed_initial_replication(&harvesting, &mut delta_log, vendor_pos);
        for b in envelope.building.iter() {
            if !b.destructed {
                let mut net = EntityNetState::new(b.id, ENTITY_KIND_BUILDABLE, b.pos, b.hp);
                net.yaw_deg = b.yaw_deg;
                net.state_flags = buildable_state_flags(b.is_ghost, b.door_open);
                delta_log.upsert_entity(net);
            }
        }
        let mut station_positions = BTreeMap::new();
        for (&sid, st) in &envelope.production.stations {
            let pos = Vec3::ZERO;
            station_positions.insert(sid, pos);
            let mut net = EntityNetState::new(sid, ENTITY_KIND_STATION, pos, 500.0);
            net.state_flags = production_state_flags(st.state);
            delta_log.upsert_entity(net);
        }

        let mut save_manager = GlobalSaveManager::new(GlobalSaveConfig::default());
        save_manager.suppressed_editor_actors = envelope.suppressed_editor_actors.clone();

        let mut ecs = World::new();
        ecs.insert_resource(registry);
        ecs.insert_resource(WorldHarvestingCatalog(harvesting_cat));
        ecs.insert_resource(WorldVendors(vendors));
        ecs.insert_resource(AbilityCatalog::default());
        ecs.insert_resource(ItemAllocator::new(0x4C4F_4F54));
        ecs.insert_resource(envelope.building.clone());
        ecs.insert_resource(envelope.farming.clone());
        ecs.insert_resource(envelope.fishing.clone());
        ecs.insert_resource(envelope.weather.clone());
        ecs.insert_resource(harvesting);
        ecs.insert_resource(envelope.production.clone());
        ecs.insert_resource(envelope.unlock_dag.clone());
        ecs.insert_resource(envelope.session.clone());
        ecs.insert_resource(envelope.player_mgr.clone());
        ecs.insert_resource(envelope.teams.clone());
        ecs.insert_resource(envelope.scores.clone());
        ecs.insert_resource(envelope.chat.clone());
        ecs.insert_resource(envelope.guilds.clone());
        ecs.insert_resource(CosmeticReplicationBus::default());
        ecs.insert_resource(ObjectPoolManager::new());
        ecs.insert_resource(hibernator);
        ecs.insert_resource(dialogue);
        ecs.insert_resource(delta_log);
        ecs.insert_resource(save_manager);
        ecs.insert_resource(envelope.level_instances.clone());

        let mut player_entities = BTreeMap::new();
        let mut max_pid = 0_u32;
        let all_positions: Vec<Vec3> = envelope.players.values().map(|p| p.pos).collect();

        for (&pid_u32, rec) in &envelope.players {
            max_pid = max_pid.max(pid_u32);
            let mut opt = CharacterOptimizer::new();
            opt.evaluate_now(rec.pos, &all_positions);
            let entity = ecs
                .spawn((
                    rec.vitals.clone(),
                    rec.inventory.clone(),
                    rec.hotbar.clone(),
                    rec.equipment.clone(),
                    rec.progression.clone(),
                    rec.databank.clone(),
                    rec.ability_bar.clone(),
                    rec.combat.clone(),
                    rec.identity.clone(),
                    opt,
                    PlayerWorldMeta {
                        id: rec.id,
                        name: rec.name.clone(),
                        pos: rec.pos,
                        yaw_deg: rec.yaw_deg,
                        known_recipes: rec.known_recipes.clone(),
                    },
                ))
                .id();
            player_entities.insert(pid_u32, entity);

            let mut net = EntityNetState::new(
                player_net_actor_id(rec.id),
                ENTITY_KIND_PLAYER,
                rec.pos,
                rec.vitals.health,
            );
            net.yaw_deg = rec.yaw_deg;
            net.always_relevant = true;
            ecs.resource_mut::<DeltaReplicationLog>().upsert_entity(net);
        }

        // Rebuild buildable -> farm plot mapping deterministically by position if needed
        let mut buildable_to_plot = BTreeMap::new();
        for b in envelope.building.iter() {
            if !b.destructed
                && let Some((&plot_id, _)) = envelope
                    .farming
                    .plots
                    .iter()
                    .find(|(_, p)| p.pos.distance_squared(b.pos) <= 0.01)
            {
                buildable_to_plot.insert(b.id, plot_id);
            }
        }

        Ok(Self {
            ecs,
            map_name: envelope.map_name.clone(),
            saved_tick: envelope.saved_tick,
            rng: envelope.rng,
            next_player_id: max_pid.saturating_add(1).max(1),
            player_entities,
            editor_ism_actors,
            tree_species_by_ism,
            last_tree_chopper: BTreeMap::new(),
            station_positions,
            station_craft_owners: BTreeMap::new(),
            buildable_to_plot,
            perishable_accum_s: 0.0,
            streaming_accum_s: 0.0,
            scratch_positions: Vec::with_capacity(8),
            scratch_player_pairs: Vec::with_capacity(8),
            scratch_hp_sync: Vec::with_capacity(8),
            scratch_players: Vec::with_capacity(8),
        })
    }

    // -----------------------------------------------------------------------
    // Read-only Subsystem Accessors
    // -----------------------------------------------------------------------

    #[inline]
    #[must_use]
    pub fn registry(&self) -> &MstRegistry {
        self.ecs.resource::<MstRegistry>()
    }

    #[inline]
    #[must_use]
    pub fn building(&self) -> &BuildingSystem {
        self.ecs.resource::<BuildingSystem>()
    }

    #[inline]
    #[must_use]
    pub fn farming(&self) -> &FarmingWorld {
        self.ecs.resource::<FarmingWorld>()
    }

    #[inline]
    #[must_use]
    pub fn fishing(&self) -> &FishingWorld {
        self.ecs.resource::<FishingWorld>()
    }

    #[inline]
    #[must_use]
    pub fn weather(&self) -> &WeatherAndTimeWorld {
        self.ecs.resource::<WeatherAndTimeWorld>()
    }

    #[inline]
    #[must_use]
    pub fn harvesting(&self) -> &HarvestingWorld {
        self.ecs.resource::<HarvestingWorld>()
    }

    #[inline]
    #[must_use]
    pub fn production(&self) -> &ProductionWorld {
        self.ecs.resource::<ProductionWorld>()
    }

    #[inline]
    #[must_use]
    pub fn session(&self) -> &SessionManager {
        self.ecs.resource::<SessionManager>()
    }

    #[inline]
    #[must_use]
    pub fn player_mgr(&self) -> &PlayerManager {
        self.ecs.resource::<PlayerManager>()
    }

    #[inline]
    #[must_use]
    pub fn teams(&self) -> &TeamManager {
        self.ecs.resource::<TeamManager>()
    }

    #[inline]
    #[must_use]
    pub fn scores(&self) -> &ScoreManager {
        self.ecs.resource::<ScoreManager>()
    }

    #[inline]
    #[must_use]
    pub fn chat(&self) -> &ChatSystem {
        self.ecs.resource::<ChatSystem>()
    }

    #[inline]
    #[must_use]
    pub fn guilds(&self) -> &GuildManager {
        self.ecs.resource::<GuildManager>()
    }

    #[inline]
    #[must_use]
    pub fn unlock_dag(&self) -> &UnlockDag {
        self.ecs.resource::<UnlockDag>()
    }

    #[inline]
    #[must_use]
    pub fn replication(&self) -> &DeltaReplicationLog {
        self.ecs.resource::<DeltaReplicationLog>()
    }

    #[inline]
    #[must_use]
    pub fn save_manager(&self) -> &GlobalSaveManager {
        self.ecs.resource::<GlobalSaveManager>()
    }

    #[inline]
    #[must_use]
    pub fn level_instances(&self) -> &LevelInstanceManager {
        self.ecs.resource::<LevelInstanceManager>()
    }

    #[inline]
    #[must_use]
    pub fn current_tick(&self) -> SimTick {
        self.saved_tick
    }

    #[inline]
    #[must_use]
    pub fn map_name(&self) -> &str {
        &self.map_name
    }

    /// Borrow a player's ECS [`Entity`] handle.
    #[inline]
    #[must_use]
    pub fn player_entity(&self, player: PlayerId) -> Option<Entity> {
        self.player_entities.get(&player.0).copied()
    }

    /// Borrow a player's [`JigsawContainer`] backpack inventory.
    #[must_use]
    pub fn player_inventory(&self, player: PlayerId) -> Option<&JigsawContainer> {
        let e = self.player_entity(player)?;
        self.ecs.get::<JigsawContainer>(e)
    }

    /// Borrow a player's [`PlayerProgression`] skills & unlocks.
    #[must_use]
    pub fn player_progression(&self, player: PlayerId) -> Option<&PlayerProgression> {
        let e = self.player_entity(player)?;
        self.ecs.get::<PlayerProgression>(e)
    }

    /// Borrow a player's [`PlayerVitals`].
    #[must_use]
    pub fn player_vitals(&self, player: PlayerId) -> Option<&PlayerVitals> {
        let e = self.player_entity(player)?;
        self.ecs.get::<PlayerVitals>(e)
    }

    /// Borrow a player's [`DatabankJournal`].
    #[must_use]
    pub fn player_databank(&self, player: PlayerId) -> Option<&DatabankJournal> {
        let e = self.player_entity(player)?;
        self.ecs.get::<DatabankJournal>(e)
    }

    /// Lookup a player's current world-space position.
    #[must_use]
    pub fn player_pos(&self, player: PlayerId) -> Option<Vec3> {
        let e = self.player_entity(player)?;
        self.ecs.get::<PlayerWorldMeta>(e).map(|m| m.pos)
    }

    /// Lookup a stocked [`VendorInstance`] by row name (e.g. `"Blacksmith"`).
    #[must_use]
    pub fn vendor(&self, name: &str) -> Option<&VendorInstance> {
        self.ecs.resource::<WorldVendors>().0.get(name)
    }

    /// Find the first live mineable rock matching `ore`.
    #[must_use]
    pub fn find_rock_by_ore(&self, ore: OreKind) -> Option<PersistentActorId> {
        self.harvesting()
            .rocks
            .values()
            .find(|r| r.ore == ore && !r.destroyed)
            .map(|r| r.id)
    }

    /// List all island ISM tree keys in deterministic order.
    #[must_use]
    pub fn ism_tree_keys(&self) -> Vec<IsmInstanceKey> {
        self.tree_species_by_ism.keys().copied().collect()
    }

    /// Compute the deterministic `SuppressPlacedActorOnLoad` tombstone ID for an ISM tree key.
    #[must_use]
    pub fn editor_ism_actor_id(&self, key: IsmInstanceKey) -> PersistentActorId {
        self.editor_ism_actors
            .get(&key)
            .copied()
            .unwrap_or_else(|| default_editor_ism_actor_id(key))
    }

    /// Lookup the [`FarmingWorld`] plot ID associated with a placed farm-plot buildable.
    #[must_use]
    pub fn plot_id_for_buildable(&self, buildable_id: PersistentActorId) -> Option<u32> {
        self.buildable_to_plot.get(&buildable_id).copied()
    }

    /// Find the nearest unoccupied compatible SCS snap socket for `buildable_row` near `aim_pos`.
    pub fn find_best_snap_socket(
        &self,
        buildable_row: &str,
        aim_pos: Vec3,
        max_radius_m: f32,
    ) -> Result<Option<SnapMatch>, MstError> {
        let reg = self.registry();
        let buildable_id = reg
            .buildable_id(buildable_row)
            .ok_or_else(|| MstError::UnknownId {
                kind: "buildable",
                key: buildable_row.to_string(),
            })?;
        Ok(self
            .building()
            .find_best_snap_socket(reg, buildable_id, aim_pos, max_radius_m))
    }

    /// Deterministic [`PersistentActorId`] used inside [`DeltaReplicationLog`] for `player`.
    #[inline]
    #[must_use]
    pub const fn player_net_actor_id(player: PlayerId) -> PersistentActorId {
        player_net_actor_id(player)
    }

    // -----------------------------------------------------------------------
    // High-Level Gameplay APIs
    // -----------------------------------------------------------------------

    /// Join a player, grant the MST startkit, spawn their `bevy_ecs` entity with all survival
    /// components, and register them in [`PlayerManager`] & [`DeltaReplicationLog`].
    pub fn join_player(&mut self, name: impl Into<String>) -> Result<PlayerId, MstError> {
        let name = name.into();
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(MstError::RuleViolation(
                "player name cannot be empty".to_string(),
            ));
        }

        let player_id = PlayerId(self.next_player_id);
        let tick = self.saved_tick;

        {
            let mut pm = self.ecs.resource_mut::<PlayerManager>();
            pm.join_player(player_id, trimmed, tick)?;
        }
        self.next_player_id = self.next_player_id.saturating_add(1);

        let registry = self.registry().clone();
        let mut inventory = JigsawContainer::player_backpack_6x6();
        grant_mst_startkit(&mut inventory, &registry)?;

        let mut databank = DatabankJournal::new();
        let now_s = tick.as_secs_f64();
        for p in &inventory.placements {
            databank.discover_item(p.instance.item, now_s);
        }

        let spawn_idx = player_id.0.saturating_sub(1);
        let spawn_pos = Vec3::new((spawn_idx as f32) * 2.0, 0.0, 0.0);
        let vitals = PlayerVitals::default();
        let progression = PlayerProgression::new(&registry);
        let identity = ActorIdentity::new(
            "Actor.Player",
            trimmed,
            vec![1],
            vec![1],
            vec![2],
        );

        let entity = self
            .ecs
            .spawn((
                vitals.clone(),
                inventory,
                Hotbar::default(),
                EquipmentLoadout::default(),
                progression,
                databank,
                AbilityBar::default(),
                WeaponCombatState::default(),
                identity,
                CharacterOptimizer::new(),
                PlayerWorldMeta {
                    id: player_id,
                    name: trimmed.to_string(),
                    pos: spawn_pos,
                    yaw_deg: 0.0,
                    known_recipes: BTreeSet::new(),
                },
            ))
            .id();
        self.player_entities.insert(player_id.0, entity);

        let mut net = EntityNetState::new(
            player_net_actor_id(player_id),
            ENTITY_KIND_PLAYER,
            spawn_pos,
            vitals.health,
        );
        net.always_relevant = true;
        self.ecs
            .resource_mut::<DeltaReplicationLog>()
            .upsert_entity(net);

        Ok(player_id)
    }

    /// Move a player to `(pos, yaw_deg)`, updating ECS state, [`PlayerManager`] input tick,
    /// and [`DeltaReplicationLog`].
    pub fn move_player(
        &mut self,
        player: PlayerId,
        pos: Vec3,
        yaw_deg: f32,
    ) -> Result<(), MstError> {
        let entity = self.require_player_entity(player)?;
        if let Some(mut meta) = self.ecs.get_mut::<PlayerWorldMeta>(entity) {
            meta.pos = pos;
            meta.yaw_deg = yaw_deg;
        }
        let tick = self.saved_tick;
        self.ecs
            .resource_mut::<PlayerManager>()
            .record_input(player, tick)?;

        let net_id = player_net_actor_id(player);
        let mut rep = self.ecs.resource_mut::<DeltaReplicationLog>();
        rep.set_pos(net_id, pos)?;
        rep.set_yaw(net_id, yaw_deg)?;
        Ok(())
    }

    /// Chop an ISM tree: atomically swaps ISM -> live `TreeCutting` actor on first hit, marks the
    /// `SuppressPlacedActorOnLoad` editor tombstone, awards `Woodcutting` XP, and deposits dropped
    /// logs/sticks directly into the player's inventory.
    pub fn chop_ism_tree(
        &mut self,
        player: PlayerId,
        ism_key: IsmInstanceKey,
        tool_tag: &str,
        damage: f32,
    ) -> Result<Vec<ItemQty>, MstError> {
        let _ = self.require_player_entity(player)?;
        let registry = self.registry().clone();
        let cat = self.ecs.resource::<WorldHarvestingCatalog>().0.clone();

        let already_swapped = self.harvesting().ism_swap.is_removed(ism_key);
        let actor_id = if already_swapped {
            self.harvesting()
                .ism_swap
                .swapped_actors
                .get(&ism_key)
                .copied()
                .ok_or_else(|| MstError::UnknownId {
                    kind: "ism_tree",
                    key: format!("{}:{}", ism_key.mesh_group_id, ism_key.instance_index),
                })?
        } else {
            let world_pos = self
                .harvesting()
                .ism_swap
                .instances
                .get(&ism_key)
                .map(|entry| entry.world_pos)
                .ok_or_else(|| MstError::UnknownId {
                    kind: "ism_instance",
                    key: format!("{}:{}", ism_key.mesh_group_id, ism_key.instance_index),
                })?;

            let species_name = self
                .tree_species_by_ism
                .get(&ism_key)
                .map(String::as_str)
                .unwrap_or("BP_MaterialBased_ChoppableTree_Base_Birch_01");
            let species_cfg = cat.tree_config(species_name).ok_or_else(|| MstError::UnknownId {
                kind: "tree_species",
                key: species_name.to_string(),
            })?;

            let id = self.ecs.resource_mut::<HarvestingWorld>().try_swap_ism_to_tree(
                ism_key,
                world_pos,
                species_cfg,
                RespawnPreset::Default,
            )?;
            let tombstone_id = self.editor_ism_actor_id(ism_key);
            self.suppress_placed_actor(tombstone_id);
            let hp = self
                .harvesting()
                .trees
                .get(&id)
                .map_or(100.0, |t| t.trunk_hp);
            self.ecs
                .resource_mut::<DeltaReplicationLog>()
                .upsert_entity(EntityNetState::new(id, ENTITY_KIND_TREE, world_pos, hp));
            id
        };

        let outcome = self
            .ecs
            .resource_mut::<HarvestingWorld>()
            .hit_tree(actor_id, tool_tag, damage, &registry)?;
        self.last_tree_chopper.insert(actor_id, player);

        if outcome.destroyed_this_hit {
            self.last_tree_chopper.remove(&actor_id);
            self.ecs
                .resource_mut::<DeltaReplicationLog>()
                .remove_entity(actor_id);
        } else {
            let _ = self
                .ecs
                .resource_mut::<DeltaReplicationLog>()
                .set_hp(actor_id, outcome.remaining_trunk_hp);
        }

        let net_player_id = player_net_actor_id(player);
        self.ecs
            .resource_mut::<DeltaReplicationLog>()
            .emit_cosmetic(CosmeticEvent::PlayMontage {
                actor: net_player_id,
                montage_id: 101,
                section: 0,
                play_rate: 1.0,
                reliable: false,
            });

        let mut granted = Vec::new();
        let mut to_add = Vec::new();
        let mut xp = 5.0_f32;
        for d in &outcome.drops {
            if d.item.is_valid() && d.amount > 0 {
                granted.push(ItemQty {
                    item: d.item,
                    amount: d.amount,
                });
                to_add.push((d.item, d.amount, QualityTier::Bronze));
                xp += if d.item_row == "Wooden_Log" {
                    10.0 * (d.amount as f32)
                } else {
                    2.5 * (d.amount as f32)
                };
            }
        }
        if !to_add.is_empty() {
            self.add_items_to_player(player, &to_add)?;
        }
        self.award_player_xp(player, "Woodcutting", xp)?;
        Ok(granted)
    }

    /// Mine a rock vein (`staged 0.7 / 0.4 / 0.1` or `Chaos`), awarding `Mining` XP and
    /// depositing dropped ore/stone into the player's inventory.
    pub fn mine_rock(
        &mut self,
        player: PlayerId,
        actor_id: PersistentActorId,
        tool_tag: &str,
        damage: f32,
    ) -> Result<Vec<ItemQty>, MstError> {
        let _ = self.require_player_entity(player)?;
        let registry = self.registry().clone();

        let outcome = self
            .ecs
            .resource_mut::<HarvestingWorld>()
            .hit_rock(actor_id, tool_tag, damage, &registry)?;

        if outcome.destroyed_this_hit {
            self.suppress_placed_actor(actor_id);
            self.ecs
                .resource_mut::<DeltaReplicationLog>()
                .remove_entity(actor_id);
        } else {
            let _ = self
                .ecs
                .resource_mut::<DeltaReplicationLog>()
                .set_hp(actor_id, outcome.remaining_hp);
        }

        let mut granted = Vec::new();
        let mut to_add = Vec::new();
        let mut ore_units = 0_u32;
        for d in &outcome.drops {
            if d.item.is_valid() && d.amount > 0 {
                granted.push(ItemQty {
                    item: d.item,
                    amount: d.amount,
                });
                to_add.push((d.item, d.amount, QualityTier::Bronze));
                ore_units = ore_units.saturating_add(d.amount);
            }
        }
        if !to_add.is_empty() {
            self.add_items_to_player(player, &to_add)?;
        }
        let xp = 5.0 + 10.0 * (ore_units as f32);
        self.award_player_xp(player, "Mining", xp)?;
        Ok(granted)
    }

    /// Place a buildable (`ghost -> finished`), enforcing `20 m` Tool Cabinet authorization,
    /// consuming required resources from the player's inventory (unless `query.direct_placement`),
    /// awarding `Construction` XP, and replicating to [`DeltaReplicationLog`].
    pub fn place_and_build(
        &mut self,
        player: PlayerId,
        buildable_row: &str,
        query: PlacementQuery,
    ) -> Result<PersistentActorId, MstError> {
        let _ = self.require_player_entity(player)?;
        let registry = self.registry().clone();
        let buildable_id = registry
            .buildable_id(buildable_row)
            .ok_or_else(|| MstError::UnknownId {
                kind: "buildable",
                key: buildable_row.to_string(),
            })?;

        let actor_id = self
            .ecs
            .resource_mut::<BuildingSystem>()
            .place_ghost(&registry, player, buildable_id, query)?;

        let (is_ghost, reqs, pos, yaw_deg, max_hp, door_open) = {
            let b = self.building().get(actor_id).ok_or_else(|| MstError::UnknownId {
                kind: "placed_buildable",
                key: actor_id.0.to_string(),
            })?;
            (
                b.is_ghost,
                b.required_resources.clone(),
                b.pos,
                b.yaw_deg,
                b.max_hp,
                b.door_open,
            )
        };

        if is_ghost && !reqs.is_empty() {
            if let Err(err) = self.remove_costs_from_player(player, &reqs) {
                let _ = self
                    .ecs
                    .resource_mut::<BuildingSystem>()
                    .demolish_with_refurbish(&registry, actor_id);
                return Err(err);
            }
            self.ecs
                .resource_mut::<BuildingSystem>()
                .feed_ghost_resources(&registry, actor_id, &reqs)?;
        }

        if let Some(plot_size) = PlotSize::from_buildable_row(buildable_row) {
            let plot_id = self
                .ecs
                .resource_mut::<FarmingWorld>()
                .add_plot(plot_size, pos, true);
            self.buildable_to_plot.insert(actor_id, plot_id);
        }

        let mut net = EntityNetState::new(actor_id, ENTITY_KIND_BUILDABLE, pos, max_hp);
        net.yaw_deg = yaw_deg;
        net.state_flags = buildable_state_flags(false, door_open);
        self.ecs
            .resource_mut::<DeltaReplicationLog>()
            .upsert_entity(net);

        self.award_player_xp(player, "Construction", 10.0)?;
        Ok(actor_id)
    }

    /// Upgrade an existing finished buildable along its MST tier chain
    /// (`Dummy -> Thatch -> Wooden -> Stone`), checking Tool Cabinet authorization and consuming
    /// required upgrade resources from `player`'s inventory.
    pub fn upgrade_buildable(
        &mut self,
        player: PlayerId,
        buildable_id: PersistentActorId,
    ) -> Result<UpgradeResult, MstError> {
        let _ = self.require_player_entity(player)?;
        let registry = self.registry().clone();

        let (_, required_cost) = self.building().upgrade_cost(&registry, buildable_id)?;
        // Check resource sufficiency before deducting so failed auth doesn't mutate inventory.
        self.verify_player_has_costs(player, &required_cost)?;

        let result = self.ecs.resource_mut::<BuildingSystem>().upgrade_buildable(
            &registry,
            buildable_id,
            player,
            &required_cost,
        )?;
        self.remove_costs_from_player(player, &required_cost)?;

        let _ = self
            .ecs
            .resource_mut::<DeltaReplicationLog>()
            .set_hp(buildable_id, result.new_max_hp);
        self.award_player_xp(player, "Construction", 15.0)?;
        Ok(result)
    }

    /// Place a finished `Cabinet_Wooden` (`20.0 m` Tool Cabinet sphere) owned by `player`.
    pub fn place_tool_cabinet(
        &mut self,
        player: PlayerId,
        pos: Vec3,
    ) -> Result<PersistentActorId, MstError> {
        self.place_and_build(player, "Cabinet_Wooden", PlacementQuery::at(pos))
    }

    /// Authorize an additional builder on an existing Tool Cabinet.
    pub fn authorize_cabinet(
        &mut self,
        cabinet_id: PersistentActorId,
        player: PlayerId,
    ) -> Result<(), MstError> {
        self.ecs
            .resource_mut::<BuildingSystem>()
            .authorize_cabinet(cabinet_id, player)
    }

    /// Attach a `BP_Buildable_Lock_Keypad` to `buildable_id` and optionally set a custom numeric PIN.
    pub fn attach_keypad_lock(
        &mut self,
        player: PlayerId,
        buildable_id: PersistentActorId,
        custom_pin: Option<&str>,
    ) -> Result<(), MstError> {
        let _ = self.require_player_entity(player)?;
        let mut building = self.ecs.resource_mut::<BuildingSystem>();
        building.attach_lock(buildable_id, player)?;
        if let Some(pin) = custom_pin {
            building.reset_pin(buildable_id, player, pin)?;
        }
        Ok(())
    }

    /// Attempt to unlock `buildable_id` with keypad `pin`.
    pub fn try_unlock_door(
        &mut self,
        player: PlayerId,
        buildable_id: PersistentActorId,
        pin: &str,
    ) -> Result<bool, MstError> {
        let _ = self.require_player_entity(player)?;
        self.ecs
            .resource_mut::<BuildingSystem>()
            .try_unlock_with_pin(buildable_id, player, pin)
    }

    /// Toggle a door open/closed after checking keypad lock permissions.
    pub fn toggle_door(
        &mut self,
        player: PlayerId,
        buildable_id: PersistentActorId,
    ) -> Result<bool, MstError> {
        let _ = self.require_player_entity(player)?;
        let open = self
            .ecs
            .resource_mut::<BuildingSystem>()
            .toggle_door(buildable_id, player)?;
        if let Some(b) = self.building().get(buildable_id) {
            let flags = buildable_state_flags(b.is_ghost, b.door_open);
            let _ = self
                .ecs
                .resource_mut::<DeltaReplicationLog>()
                .set_state_flags(buildable_id, flags);
        }
        Ok(open)
    }

    /// Place a farm plot directly in [`FarmingWorld`] (respecting Tool Cabinet authorization).
    pub fn place_farm_plot(
        &mut self,
        player: PlayerId,
        size: PlotSize,
        pos: Vec3,
        sky_exposed: bool,
    ) -> Result<u32, MstError> {
        let _ = self.require_player_entity(player)?;
        if !self.building().is_player_authorized_to_build(player, pos) {
            return Err(MstError::Unauthorized(format!(
                "Player {} unauthorized by Tool Cabinet to place farm plot at {:?}",
                player.0, pos
            )));
        }
        let id = self
            .ecs
            .resource_mut::<FarmingWorld>()
            .add_plot(size, pos, sky_exposed);
        Ok(id)
    }

    /// Plant `crop_row` into `(plot_id, socket)` and optionally water (`+25.0`) and/or fertilize
    /// (`+25.0`), consuming matching `<Crop>_Seed` and `Fertilizer` items when present in inventory.
    pub fn plant_and_tend_crop(
        &mut self,
        player: PlayerId,
        plot_id: u32,
        socket: usize,
        crop_row: &str,
        water: bool,
        fertilize: bool,
    ) -> Result<(), MstError> {
        let _ = self.require_player_entity(player)?;
        let registry = self.registry().clone();
        let crop_id = registry.crop_id(crop_row).ok_or_else(|| MstError::UnknownId {
            kind: "crop",
            key: crop_row.to_string(),
        })?;

        let seed_row = format!("{crop_row}_Seed");
        if let Some(seed_id) = registry.item_id(&seed_row) {
            self.consume_if_present(player, seed_id, 1);
        }

        {
            let mut farming = self.ecs.resource_mut::<FarmingWorld>();
            farming.plant_seed(plot_id, socket, crop_id, &registry)?;
            if water {
                farming.water_plant(plot_id, socket)?;
            }
            if fertilize {
                farming.fertilize_plant(plot_id, socket)?;
            }
        }

        if fertilize && let Some(fert_id) = registry.item_id("Fertilizer") {
            self.consume_if_present(player, fert_id, 1);
        }

        self.discover_player_crop(player, crop_id);
        self.award_player_xp(player, "Farming", 5.0)?;
        Ok(())
    }

    /// Harvest a mature crop from `(plot_id, socket)`, depositing yield into `player`'s
    /// inventory and awarding `Farming` XP.
    pub fn harvest_crop(
        &mut self,
        player: PlayerId,
        plot_id: u32,
        socket: usize,
    ) -> Result<HarvestYield, MstError> {
        let _ = self.require_player_entity(player)?;
        let registry = self.registry().clone();
        let yield_out = self
            .ecs
            .resource_mut::<FarmingWorld>()
            .harvest_plant(plot_id, socket, &registry)?;

        if let Some(row) = yield_out.item_row.as_deref()
            && let Some(item_id) = registry.item_id(row)
        {
            self.add_items_to_player(player, &[(item_id, yield_out.amount, yield_out.quality)])?;
        }
        self.discover_player_crop(player, yield_out.crop);
        self.award_player_xp(player, "Farming", 10.0 * (yield_out.amount.max(1) as f32))?;
        Ok(yield_out)
    }

    /// Place an active `BP_Sprinkler` (`3.3979 m` radius) at `pos` inside [`FarmingWorld`].
    pub fn place_sprinkler(&mut self, player: PlayerId, pos: Vec3) -> Result<u32, MstError> {
        let _ = self.require_player_entity(player)?;
        if !self.building().is_player_authorized_to_build(player, pos) {
            return Err(MstError::Unauthorized(format!(
                "Player {} unauthorized by Tool Cabinet to place sprinkler at {:?}",
                player.0, pos
            )));
        }
        let sprinkler_id = self
            .ecs
            .resource_mut::<FarmingWorld>()
            .add_sprinkler(pos, true, true);
        Ok(sprinkler_id)
    }

    /// Execute a complete fishing lifecycle (`charge -> cast -> water splash -> bite -> hooked
    /// tension-bar reel-in -> catch`) in `water_name` (`"Lake"`, `"Ocean"`, `"Pond"`, `"River"`),
    /// awarding `Fishing` XP, updating `DatabankJournal`, and placing the caught fish in inventory.
    pub fn cast_and_catch_fish(
        &mut self,
        player: PlayerId,
        water_name: &str,
    ) -> Result<FishCatch, MstError> {
        let _ = self.require_player_entity(player)?;
        let registry = self.registry().clone();
        let water_id = registry
            .water_id(water_name)
            .ok_or_else(|| MstError::UnknownId {
                kind: "water",
                key: water_name.to_string(),
            })?;

        // Ensure FishingEnvironment reflects the live WeatherAndTimeWorld.
        {
            let weather = self.weather().clone();
            let mut fishing = self.ecs.resource_mut::<FishingWorld>();
            sync_fishing_env(&weather, &mut fishing);
        }

        // Locate a spot or water volume in `water_id` and move the angler to casting position.
        let (cast_origin, cast_dir, spot_center) = {
            let fishing = self.fishing();
            if let Some(spot) = fishing.spots.values().find(|s| s.water == water_id) {
                (spot.pos - Vec3::new(6.0, 0.0, 0.0), Vec3::X, spot.pos)
            } else if let Some(vol) = fishing.water_volumes.iter().find(|v| v.water == water_id) {
                let center = (vol.min + vol.max) * 0.5;
                (center - Vec3::new(6.0, 0.0, 0.0), Vec3::X, center)
            } else {
                return Err(MstError::UnknownId {
                    kind: "fishing_water_location",
                    key: water_name.to_string(),
                });
            }
        };
        self.move_player(player, cast_origin, 0.0)?;

        let player_positions = vec![cast_origin, spot_center];
        let mut caught: Option<FishCatch> = None;

        for _attempt in 0..3 {
            {
                let mut fishing = self.ecs.resource_mut::<FishingWorld>();
                fishing.cancel_fishing(player);
                fishing.update_spot_streaming(&player_positions);
                fishing.start_cast_charge(player)?;
                // 0.25 s charge => 0.50 normalized => 6.0 m cast landing squarely on spot_center
                fishing.tick_with_players(0.25, &player_positions, &registry);
                fishing.release_cast(player, cast_origin, cast_dir)?;
                fishing.tick_with_players(SimTick::FIXED_DT, &player_positions, &registry);
            }

            // Wait for bite (<= 5 s) and drive tension-bar minigame until catch or escape.
            for _step in 0..2400 {
                let (reeling_target, is_done) = {
                    let fishing = self.fishing();
                    match fishing.angler_state(player) {
                        CastState::HookedMinigame(mini) => {
                            (Some(mini.fish_center_px() > mini.catch_area_center_px()), false)
                        }
                        CastState::PostCatchWait { caught: c, .. } => {
                            caught = Some(c.clone());
                            (None, true)
                        }
                        CastState::FailWait { .. } | CastState::Idle => (None, true),
                        _ => (None, false),
                    }
                };
                if is_done {
                    break;
                }
                let mut fishing = self.ecs.resource_mut::<FishingWorld>();
                if let Some(reel) = reeling_target {
                    let _ = fishing.set_reeling(player, reel);
                }
                fishing.tick_with_players(SimTick::FIXED_DT, &player_positions, &registry);
                for ev in fishing.drain_events() {
                    if let FishingEvent::FishCaught {
                        player: ev_player,
                        caught: ev_caught,
                    } = ev
                        && ev_player == player
                    {
                        caught = Some(ev_caught);
                    }
                }
                if caught.is_some() {
                    break;
                }
            }

            if caught.is_some() {
                break;
            }
        }

        self.ecs
            .resource_mut::<FishingWorld>()
            .cancel_fishing(player);

        let fish_catch = caught.ok_or_else(|| {
            MstError::RuleViolation(format!("failed to catch fish in '{water_name}'"))
        })?;

        if fish_catch.item.is_valid() {
            self.add_items_to_player(player, &[(fish_catch.item, 1, fish_catch.quality)])?;
        }
        {
            let entity = self.require_player_entity(player)?;
            let now_s = self.saved_tick.as_secs_f64();
            if let Some(mut db) = self.ecs.get_mut::<DatabankJournal>(entity) {
                db.discover_fish(fish_catch.fish, now_s);
                db.discover_water_biome(water_id, &registry, now_s);
            }
        }
        self.award_player_xp(player, "Fishing", 15.0 * fish_catch.quality_multiplier)?;
        Ok(fish_catch)
    }

    /// Spawn a crafting/production station at `pos`, optionally load fuel from `player`'s
    /// inventory, and switch it ON (unless uncovered in rain).
    pub fn place_and_fuel_station(
        &mut self,
        player: PlayerId,
        station_name_or_tag: &str,
        pos: Vec3,
        is_sheltered: bool,
        fuel_item_row: Option<&str>,
        fuel_qty: u32,
    ) -> Result<PersistentActorId, MstError> {
        let _ = self.require_player_entity(player)?;
        if !self.building().is_player_authorized_to_build(player, pos) {
            return Err(MstError::Unauthorized(format!(
                "Player {} unauthorized by Tool Cabinet to place station at {:?}",
                player.0, pos
            )));
        }

        let registry = self.registry().clone();
        let fuel_cost = if let Some(fuel_row) = fuel_item_row
            && fuel_qty > 0
        {
            let fuel_id = registry.item_id(fuel_row).ok_or_else(|| MstError::UnknownId {
                kind: "item",
                key: fuel_row.to_string(),
            })?;
            Some(ItemQty {
                item: fuel_id,
                amount: fuel_qty,
            })
        } else {
            None
        };

        if let Some(cost) = fuel_cost {
            self.verify_player_has_costs(player, &[cost])?;
        }

        let is_raining = self.weather().extinguishes_uncovered_fuel();
        let station_id = {
            let mut prod = self.ecs.resource_mut::<ProductionWorld>();
            let id = prod.spawn_station(station_name_or_tag, is_sheltered, &registry)?;
            if let Some(cost) = fuel_cost {
                if let Err(err) = prod.add_fuel(id, cost.item, cost.amount, &registry) {
                    prod.stations.remove(&id);
                    return Err(err);
                }
                let _ = prod.turn_on(id, is_raining, &registry);
            }
            id
        };

        if let Some(cost) = fuel_cost {
            self.remove_costs_from_player(player, &[cost])?;
        }

        self.station_positions.insert(station_id, pos);
        self.station_craft_owners.insert(station_id, player);

        let flags = self
            .production()
            .station(station_id)
            .map_or(0, |s| production_state_flags(s.state));
        let mut net = EntityNetState::new(station_id, ENTITY_KIND_STATION, pos, 500.0);
        net.state_flags = flags;
        self.ecs
            .resource_mut::<DeltaReplicationLog>()
            .upsert_entity(net);

        Ok(station_id)
    }

    /// Consume recipe inputs from `player`'s inventory and enqueue `count` units of `recipe_row`
    /// onto `station_actor_id`.
    pub fn enqueue_craft(
        &mut self,
        player: PlayerId,
        station_actor_id: PersistentActorId,
        recipe_row: &str,
        count: u32,
    ) -> Result<(), MstError> {
        let entity = self.require_player_entity(player)?;
        if count == 0 {
            return Err(MstError::RuleViolation(
                "craft count must be >= 1".to_string(),
            ));
        }

        let registry = self.registry().clone();
        let recipe_id = registry
            .recipe_by_row
            .get(recipe_row)
            .copied()
            .ok_or_else(|| MstError::UnknownId {
                kind: "recipe",
                key: recipe_row.to_string(),
            })?;
        let recipe = registry.recipe(recipe_id).ok_or_else(|| MstError::UnknownId {
            kind: "recipe",
            key: recipe_row.to_string(),
        })?;

        let scaled_inputs: Vec<ItemQty> = recipe
            .inputs
            .iter()
            .map(|iq| ItemQty {
                item: iq.item,
                amount: iq.amount.saturating_mul(count),
            })
            .collect();
        self.verify_player_has_costs(player, &scaled_inputs)?;

        let known_recipes = self
            .ecs
            .get::<PlayerWorldMeta>(entity)
            .map(|m| m.known_recipes.clone())
            .unwrap_or_default();
        let unlocked_recipes = self
            .ecs
            .get::<PlayerProgression>(entity)
            .map(|p| p.unlocked_recipes.clone())
            .unwrap_or_default();
        let knowledge = CombinedRecipeKnowledge {
            known: &known_recipes,
            unlocked: &unlocked_recipes,
        };

        let is_raining = self.weather().extinguishes_uncovered_fuel();
        {
            let mut prod = self.ecs.resource_mut::<ProductionWorld>();
            prod.enqueue_recipe(station_actor_id, recipe_id, count, &knowledge, &registry)?;
            if let Some(st) = prod.station(station_actor_id)
                && st.state == ProductionState::TurnedOff
                && st.has_available_fuel(&registry)
            {
                let _ = prod.turn_on(station_actor_id, is_raining, &registry);
            }
        }

        self.remove_costs_from_player(player, &scaled_inputs)?;
        self.station_craft_owners.insert(station_actor_id, player);
        Ok(())
    }

    /// Buy `qty` units of `item_row` from a stocked vendor (`"Blacksmith"`, etc.).
    pub fn trade_buy_from_vendor(
        &mut self,
        player: PlayerId,
        vendor_name: &str,
        item_row: &str,
        qty: u32,
    ) -> Result<TradeReceipt, MstError> {
        let entity = self.require_player_entity(player)?;
        let registry = self.registry().clone();
        let coins_id = registry.item_id("Coins").ok_or_else(|| MstError::UnknownId {
            kind: "item",
            key: "Coins".to_string(),
        })?;
        let item_id = registry.item_id(item_row).ok_or_else(|| MstError::UnknownId {
            kind: "item",
            key: item_row.to_string(),
        })?;

        let mut inv = self
            .ecs
            .get::<JigsawContainer>(entity)
            .cloned()
            .ok_or_else(|| MstError::UnknownId {
                kind: "player_inventory",
                key: player.0.to_string(),
            })?;

        let receipt = {
            let mut vendors = self.ecs.resource_mut::<WorldVendors>();
            let vendor = vendors.0.get_mut(vendor_name).ok_or_else(|| MstError::UnknownId {
                kind: "vendor",
                key: vendor_name.to_string(),
            })?;
            vendor.buy_from_vendor(&mut inv, coins_id, item_id, qty, &registry)?
        };

        if let Some(mut slot) = self.ecs.get_mut::<JigsawContainer>(entity) {
            *slot = inv;
        }
        self.discover_player_item(player, item_id);
        Ok(receipt)
    }

    /// Submit a chat message or slash command (`/save`, `/time`, `/weather`, `/kick`, `/ban`, `/tp`, `/give`).
    pub fn submit_chat(
        &mut self,
        player: PlayerId,
        channel: ChatChannel,
        text: &str,
    ) -> Result<ChatSubmitOutcome, MstError> {
        let _ = self.require_player_entity(player)?;
        let tick = self.saved_tick;

        let participants: Vec<ChatParticipant> = {
            let pm = self.player_mgr();
            let tm = self.teams();
            let gm = self.guilds();
            pm.players
                .iter()
                .map(|(&id, rec)| {
                    let pos = self.player_pos(id).unwrap_or(Vec3::ZERO);
                    ChatParticipant {
                        id,
                        connected: rec.connected,
                        position: pos,
                        team: tm.team_of(id),
                        guild: gm.guild_of(id),
                    }
                })
                .collect()
        };

        let sender_name = self
            .player_mgr()
            .players
            .get(&player)
            .map(|r| r.name.clone())
            .unwrap_or_else(|| format!("Player{}", player.0));

        let outcome = self.ecs.resource_mut::<ChatSystem>().submit_message(
            player,
            sender_name,
            channel,
            text,
            tick,
            &participants,
        )?;

        if let ChatSubmitOutcome::Command(ref action) = outcome {
            self.execute_slash_command(player, &action.command)?;
        }

        Ok(outcome)
    }

    fn execute_slash_command(
        &mut self,
        issuer: PlayerId,
        command: &SlashCommand,
    ) -> Result<(), MstError> {
        match command {
            SlashCommand::Kick { target } => {
                let target_id = self.resolve_player_target(target)?;
                self.ecs
                    .resource_mut::<PlayerManager>()
                    .kick_player(issuer, target_id)?;
            }
            SlashCommand::Ban { target } => {
                let target_id = self.resolve_player_target(target)?;
                self.ecs
                    .resource_mut::<PlayerManager>()
                    .ban_player(issuer, target_id)?;
            }
            SlashCommand::Save { slot } => match slot {
                Some(idx) => {
                    let _ = self.save_to_slot(*idx as usize)?;
                }
                None => {
                    let env = self.to_save_envelope();
                    let _ = self.ecs.resource_mut::<GlobalSaveManager>().auto_save_rotate(env);
                }
            },
            SlashCommand::Time { seconds } => {
                self.ecs
                    .resource_mut::<WeatherAndTimeWorld>()
                    .set_cycle_time(*seconds);
                let w = self.weather().clone();
                sync_farming_env(&w, &mut self.ecs.resource_mut::<FarmingWorld>());
                sync_fishing_env(&w, &mut self.ecs.resource_mut::<FishingWorld>());
            }
            SlashCommand::Weather { kind } => {
                self.ecs
                    .resource_mut::<WeatherAndTimeWorld>()
                    .set_weather_override(*kind);
                let w = self.weather().clone();
                sync_farming_env(&w, &mut self.ecs.resource_mut::<FarmingWorld>());
                sync_fishing_env(&w, &mut self.ecs.resource_mut::<FishingWorld>());
            }
            SlashCommand::Teleport { position } => {
                let yaw = self
                    .player_entity(issuer)
                    .and_then(|e| self.ecs.get::<PlayerWorldMeta>(e))
                    .map_or(0.0, |m| m.yaw_deg);
                self.move_player(issuer, *position, yaw)?;
            }
            SlashCommand::Give { item_row, quantity } => {
                let item_id = self
                    .registry()
                    .item_id(item_row)
                    .ok_or_else(|| MstError::UnknownId {
                        kind: "item",
                        key: item_row.clone(),
                    })?;
                self.add_items_to_player(issuer, &[(item_id, *quantity, QualityTier::Bronze)])?;
            }
        }
        Ok(())
    }

    fn resolve_player_target(&self, target: &str) -> Result<PlayerId, MstError> {
        let pm = self.player_mgr();
        if let Some(pid) = pm.find_by_name(target) {
            return Ok(pid);
        }
        if let Ok(num) = target.trim().parse::<u32>() {
            let pid = PlayerId(num);
            if pm.players.contains_key(&pid) {
                return Ok(pid);
            }
        }
        Err(MstError::UnknownId {
            kind: "player",
            key: target.to_string(),
        })
    }

    /// Record a `SuppressPlacedActorOnLoad` editor tombstone inside [`GlobalSaveManager`].
    pub fn suppress_placed_actor(&mut self, actor_id: PersistentActorId) {
        self.ecs
            .resource_mut::<GlobalSaveManager>()
            .suppress_placed_actor(actor_id);
    }

    /// Query whether `actor_id` has a `SuppressPlacedActorOnLoad` tombstone.
    #[inline]
    #[must_use]
    pub fn is_actor_suppressed(&self, actor_id: PersistentActorId) -> bool {
        self.save_manager().is_actor_suppressed(actor_id)
    }

    /// Build a complete, finalized [`MstWorldSaveEnvelope`] from the current ECS world state.
    #[must_use]
    pub fn to_save_envelope(&self) -> MstWorldSaveEnvelope {
        let mut players = BTreeMap::new();
        for (&pid_u32, &entity) in &self.player_entities {
            if let (
                Some(meta),
                Some(vitals),
                Some(inventory),
                Some(hotbar),
                Some(equipment),
                Some(progression),
                Some(databank),
                Some(ability_bar),
                Some(combat),
                Some(identity),
            ) = (
                self.ecs.get::<PlayerWorldMeta>(entity),
                self.ecs.get::<PlayerVitals>(entity),
                self.ecs.get::<JigsawContainer>(entity),
                self.ecs.get::<Hotbar>(entity),
                self.ecs.get::<EquipmentLoadout>(entity),
                self.ecs.get::<PlayerProgression>(entity),
                self.ecs.get::<DatabankJournal>(entity),
                self.ecs.get::<AbilityBar>(entity),
                self.ecs.get::<WeaponCombatState>(entity),
                self.ecs.get::<ActorIdentity>(entity),
            ) {
                players.insert(
                    pid_u32,
                    PlayerSaveRecord {
                        id: meta.id,
                        name: meta.name.clone(),
                        pos: meta.pos,
                        yaw_deg: meta.yaw_deg,
                        vitals: vitals.clone(),
                        inventory: inventory.clone(),
                        hotbar: hotbar.clone(),
                        equipment: equipment.clone(),
                        progression: progression.clone(),
                        databank: databank.clone(),
                        ability_bar: ability_bar.clone(),
                        combat: combat.clone(),
                        identity: identity.clone(),
                        known_recipes: meta.known_recipes.clone(),
                    },
                );
            }
        }

        let mut env = MstWorldSaveEnvelope {
            schema_version: SAVE_SCHEMA_VERSION,
            map_name: self.map_name.clone(),
            saved_tick: self.saved_tick,
            rng: self.rng,
            players,
            suppressed_editor_actors: self.save_manager().suppressed_editor_actors.clone(),
            building: self.building().clone(),
            farming: self.farming().clone(),
            fishing: self.fishing().clone(),
            weather: self.weather().clone(),
            harvesting: self.harvesting().clone(),
            production: self.production().clone(),
            session: self.session().clone(),
            player_mgr: self.player_mgr().clone(),
            teams: self.teams().clone(),
            scores: self.scores().clone(),
            chat: self.chat().clone(),
            guilds: self.guilds().clone(),
            unlock_dag: self.unlock_dag().clone(),
            level_instances: self.level_instances().clone(),
            payload_sha256: String::new(),
        };
        let _ = env.finalize();
        env
    }

    /// Snapshot the world into save `slot` inside [`GlobalSaveManager`] and return its SHA-256 hex digest.
    pub fn save_to_slot(&mut self, slot: usize) -> Result<String, MstError> {
        let envelope = self.to_save_envelope();
        self.ecs
            .resource_mut::<GlobalSaveManager>()
            .save_slot(slot, envelope)
    }

    /// Reload world state from save `slot`, verifying SHA-256 integrity and keeping existing save slots.
    pub fn reload_from_slot(&mut self, slot: usize) -> Result<(), MstError> {
        let (envelope, saved_mgr) = {
            let mgr = self.save_manager();
            let env = mgr.load_slot(slot)?.clone();
            (env, mgr.clone())
        };
        let mut restored = Self::from_save_envelope(&envelope)?;
        *restored.ecs.resource_mut::<GlobalSaveManager>() = saved_mgr;
        *self = restored;
        Ok(())
    }

    /// Compute the deterministic canonical SHA-256 digest of the entire current world state.
    pub fn state_digest_sha256(&self) -> Result<String, MstError> {
        self.to_save_envelope().compute_sha256_hex()
    }

    /// Advance the authoritative world simulation by 1 fixed `60 Hz` tick (`SimTick::FIXED_DT`).
    ///
    /// Hot path engineered for `>= 10,000 TPS` headless execution: zero registry clones,
    /// zero per-tick scratch allocations, dirty-only replication sync, and fixed-cadence timers.
    pub fn tick_fixed(&mut self) {
        let dt = SimTick::FIXED_DT;
        let Self {
            ecs,
            saved_tick,
            player_entities,
            editor_ism_actors,
            last_tree_chopper,
            station_craft_owners,
            perishable_accum_s,
            streaming_accum_s,
            scratch_positions,
            scratch_player_pairs,
            scratch_hp_sync,
            scratch_players,
            ..
        } = self;

        *saved_tick = saved_tick.next();
        let now_s = saved_tick.as_secs_f64();
        ecs.resource_mut::<DeltaReplicationLog>().advance_tick();

        // 1. Weather & Time-of-Day (zero allocations unless a phase/weather/season boundary crosses)
        let (weather_changed, phase_changed, season_changed, is_raining, ambient_temp_c, weather_copy) = {
            let mut w = ecs.resource_mut::<WeatherAndTimeWorld>();
            let ev = w.step(dt);
            let raining = w.extinguishes_uncovered_fuel();
            let temp = w.effective_temperature_c(0.0, &[], false);
            let changed = ev.weather_changed.is_some()
                || ev.phase_changed.is_some()
                || ev.season_changed.is_some();
            (
                ev.weather_changed.is_some(),
                ev.phase_changed.is_some(),
                ev.season_changed.is_some(),
                raining,
                temp,
                changed.then(|| w.clone()),
            )
        };
        if let Some(w) = weather_copy {
            if weather_changed || season_changed {
                sync_farming_env(&w, &mut ecs.resource_mut::<FarmingWorld>());
            } else if phase_changed {
                ecs.resource_mut::<FarmingWorld>().environment.sun_is_up = w.sun_is_up();
            }
            sync_fishing_env(&w, &mut ecs.resource_mut::<FishingWorld>());
        }

        // 2. Session lifecycle (only when active/waiting/paused/round-ended)
        if ecs.resource::<SessionManager>().state != crate::multiplayer::SessionState::None {
            let _ = ecs.resource_mut::<SessionManager>().tick(dt);
        }

        // 3. Gather reusable scratch player positions (0 heap allocations)
        scratch_positions.clear();
        scratch_player_pairs.clear();
        scratch_players.clear();
        for (&pid_u32, &entity) in player_entities.iter() {
            scratch_players.push((pid_u32, entity));
            if let Some(meta) = ecs.get::<PlayerWorldMeta>(entity) {
                scratch_positions.push(meta.pos);
                scratch_player_pairs.push((PlayerId(pid_u32), meta.pos));
            }
        }

        *streaming_accum_s += dt;
        let run_streaming = if *streaming_accum_s + 1e-5 >= 0.5 {
            *streaming_accum_s = (*streaming_accum_s - 0.5).max(0.0);
            true
        } else {
            false
        };

        *perishable_accum_s += dt;
        let run_perishables = if *perishable_accum_s + 1e-5 >= 1.0 {
            *perishable_accum_s = (*perishable_accum_s - 1.0).max(0.0);
            true
        } else {
            false
        };

        // 4..10: Borrow MstRegistry & AbilityCatalog in-place via resource_scope (ZERO clones!)
        ecs.resource_scope::<MstRegistry, _>(|ecs, registry| {
            // 4. FarmingWorld
            if !ecs.resource::<FarmingWorld>().plots.is_empty() {
                ecs.resource_mut::<FarmingWorld>().tick(dt, &registry);
            }

            // 5. FishingWorld (only tick when anglers active, streaming due, or depleted spots)
            let need_fishing_tick = {
                let f = ecs.resource::<FishingWorld>();
                run_streaming
                    || f.anglers
                        .values()
                        .any(|a| !matches!(a.state, CastState::Idle))
                    || f.spots
                        .values()
                        .any(|s| s.loaded && s.current_fish < s.target_fish)
            };
            if need_fishing_tick {
                let mut f = ecs.resource_mut::<FishingWorld>();
                if run_streaming {
                    f.tick_with_players(dt, scratch_positions, &registry);
                } else {
                    f.tick(dt, &registry);
                }
            }

            // 6. HarvestingWorld (falling trees + PDA_Respawn)
            let need_harv_tick = {
                let h = ecs.resource::<HarvestingWorld>();
                !h.trees.is_empty() || !h.respawn_manager.pending.is_empty()
            };
            if need_harv_tick {
                let events = ecs.resource_mut::<HarvestingWorld>().tick(
                    dt,
                    scratch_positions,
                    &registry,
                );
                for (tree_id, drops) in events.tree_drops {
                    ecs.resource_mut::<DeltaReplicationLog>()
                        .remove_entity(tree_id);
                    if let Some(player) = last_tree_chopper.remove(&tree_id)
                        && let Some(&entity) = player_entities.get(&player.0)
                    {
                        if let Some(mut inv) = ecs.get_mut::<JigsawContainer>(entity) {
                            for d in &drops {
                                if d.item.is_valid() && d.amount > 0 {
                                    let _ = inv.add_item_auto(
                                        d.item,
                                        d.amount,
                                        QualityTier::Bronze,
                                        &registry,
                                    );
                                }
                            }
                        }
                        if let Some(mut db) = ecs.get_mut::<DatabankJournal>(entity) {
                            for d in &drops {
                                if d.item.is_valid() && d.amount > 0 {
                                    db.discover_item(d.item, now_s);
                                }
                            }
                        }
                        if let Some(skill_id) = registry.skill_id("Woodcutting")
                            && let Some(mut prog) = ecs.get_mut::<PlayerProgression>(entity)
                        {
                            let _ = prog.add_xp(skill_id, 10.0, &registry);
                        }
                    }
                }
                for node in events.respawned {
                    if let Some(key) = node.ism_key {
                        let tombstone = editor_ism_actors
                            .get(&key)
                            .copied()
                            .unwrap_or_else(|| default_editor_ism_actor_id(key));
                        ecs.resource_mut::<GlobalSaveManager>()
                            .suppressed_editor_actors
                            .remove(&tombstone);
                    }
                }
            }

            // 7. ProductionWorld (fuel combustion + crafting queue)
            if !ecs.resource::<ProductionWorld>().stations.is_empty() {
                let completed_crafts = ecs
                    .resource_mut::<ProductionWorld>()
                    .tick(dt, is_raining, &registry);
                for done in completed_crafts {
                    if let Some(&owner) = station_craft_owners.get(&done.station_actor_id)
                        && let Some(&entity) = player_entities.get(&owner.0)
                    {
                        if let Some(mut inv) = ecs.get_mut::<JigsawContainer>(entity) {
                            for o in &done.outputs {
                                if o.item.is_valid() && o.amount > 0 {
                                    let _ = inv.add_item_auto(
                                        o.item,
                                        o.amount,
                                        QualityTier::Bronze,
                                        &registry,
                                    );
                                }
                            }
                        }
                        if let Some(mut db) = ecs.get_mut::<DatabankJournal>(entity) {
                            for o in &done.outputs {
                                if o.item.is_valid() && o.amount > 0 {
                                    db.discover_item(o.item, now_s);
                                }
                            }
                        }
                        if let Some(mut prog) = ecs.get_mut::<PlayerProgression>(entity) {
                            for (skill_id, xp) in done.xp_rewards {
                                if xp > 0.0 && skill_id.is_valid() {
                                    let _ = prog.add_xp(skill_id, xp, &registry);
                                }
                            }
                        }
                    }
                }

                if ecs
                    .resource::<ProductionWorld>()
                    .stations
                    .values()
                    .any(|s| s.dirty)
                {
                    let mut dirty_stations = Vec::new();
                    for (&id, st) in &mut ecs.resource_mut::<ProductionWorld>().stations {
                        if st.dirty {
                            st.dirty = false;
                            dirty_stations.push((id, production_state_flags(st.state)));
                        }
                    }
                    let mut rep = ecs.resource_mut::<DeltaReplicationLog>();
                    for (id, flags) in dirty_stations {
                        let _ = rep.set_state_flags(id, flags);
                    }
                }
            }

            // 8. BuildingSystem fracture timers
            if !ecs.resource::<BuildingSystem>().pending_fractures().is_empty() {
                let expired = ecs.resource_mut::<BuildingSystem>().tick_fractures(dt);
                if !expired.is_empty() {
                    let mut rep = ecs.resource_mut::<DeltaReplicationLog>();
                    for id in expired {
                        rep.remove_entity(id);
                    }
                }
            }

            // 9. ObjectPoolManager, LevelInstanceManager, ProximityHibernator, WorldDialogueManager
            if !ecs.resource::<ObjectPoolManager>().pools.is_empty() {
                let _ = ecs.resource_mut::<ObjectPoolManager>().tick_lifetimes(dt);
            }
            if !ecs
                .resource::<LevelInstanceManager>()
                .pending_unloads
                .is_empty()
            {
                let _ = ecs.resource_mut::<LevelInstanceManager>().tick_ready(dt);
            }
            if !ecs.resource::<ProximityHibernator>().actors.is_empty() {
                let _ = ecs
                    .resource_mut::<ProximityHibernator>()
                    .tick(dt, scratch_player_pairs);
            }
            if run_streaming && !ecs.resource::<WorldDialogueManager>().npcs.is_empty() {
                let _ = ecs
                    .resource_mut::<WorldDialogueManager>()
                    .tick(0.5, scratch_player_pairs);
            }

            // 10. Per-player components: Vitals, AbilityBar, Combat, Optimizer, Perishables
            scratch_hp_sync.clear();
            ecs.resource_scope::<AbilityCatalog, _>(|ecs, ability_catalog| {
                for &(pid_u32, entity) in scratch_players.iter() {
                    let pos = ecs
                        .get::<PlayerWorldMeta>(entity)
                        .map_or(Vec3::ZERO, |m| m.pos);

                    if let Some(mut vitals) = ecs.get_mut::<PlayerVitals>(entity) {
                        let prev_hp = vitals.health;
                        vitals.ambient_temp_c = ambient_temp_c;
                        let rep = vitals.tick(dt, &registry);
                        if rep.fixed_steps > 0 && (vitals.health - prev_hp).abs() > 1e-4 {
                            scratch_hp_sync
                                .push((player_net_actor_id(PlayerId(pid_u32)), vitals.health));
                        }
                    }

                    if let Some(mut ab) = ecs.get_mut::<AbilityBar>(entity)
                        && (ab.casting_ability.is_some() || !ab.cooldowns.is_empty())
                    {
                        let _ = ab.tick(dt, &ability_catalog);
                    }

                    if let Some(mut combat) = ecs.get_mut::<WeaponCombatState>(entity)
                        && (combat.attack_cooldown_s > 0.0
                            || combat.reload_remaining_s > 0.0
                            || combat.combo_window_s > 0.0
                            || combat.raised_fists_remaining_s > 0.0
                            || combat.ads_active
                            || combat.ads_alpha > 0.0)
                    {
                        combat.tick(dt, None, &registry);
                    }

                    if run_perishables
                        && let Some(mut inv) = ecs.get_mut::<JigsawContainer>(entity)
                    {
                        let _ = inv.tick_perishables(1.0, &registry);
                    }

                    if let Some(mut opt) = ecs.get_mut::<CharacterOptimizer>(entity) {
                        opt.update(pos, scratch_positions, dt);
                    }
                }
            });

            if !scratch_hp_sync.is_empty() {
                let mut rep = ecs.resource_mut::<DeltaReplicationLog>();
                for &(actor_id, hp) in scratch_hp_sync.iter() {
                    let _ = rep.set_hp(actor_id, hp);
                }
            }
        });

        // 11. Auto-save timer (300 s × 5 rotating slots)
        let should_autosave = self
            .ecs
            .resource_mut::<GlobalSaveManager>()
            .tick_auto_save(dt);
        if should_autosave {
            let env = self.to_save_envelope();
            let _ = self
                .ecs
                .resource_mut::<GlobalSaveManager>()
                .auto_save_rotate(env);
        }
    }

    // -----------------------------------------------------------------------
    // Internal Player Component Helpers
    // -----------------------------------------------------------------------

    fn require_player_entity(&self, player: PlayerId) -> Result<Entity, MstError> {
        self.player_entities
            .get(&player.0)
            .copied()
            .ok_or_else(|| MstError::UnknownId {
                kind: "player",
                key: player.0.to_string(),
            })
    }

    fn add_items_to_player(
        &mut self,
        player: PlayerId,
        items: &[(ItemId, u32, QualityTier)],
    ) -> Result<(), MstError> {
        let entity = self.require_player_entity(player)?;
        let registry = self.registry().clone();
        let now_s = self.saved_tick.as_secs_f64();

        if let Some(mut inv) = self.ecs.get_mut::<JigsawContainer>(entity) {
            for &(item, qty, quality) in items {
                if item.is_valid() && qty > 0 {
                    inv.add_item_auto(item, qty, quality, &registry)?;
                }
            }
        }
        if let Some(mut db) = self.ecs.get_mut::<DatabankJournal>(entity) {
            for &(item, qty, _) in items {
                if item.is_valid() && qty > 0 {
                    db.discover_item(item, now_s);
                }
            }
        }
        Ok(())
    }

    fn verify_player_has_costs(
        &self,
        player: PlayerId,
        costs: &[ItemQty],
    ) -> Result<(), MstError> {
        if costs.is_empty() {
            return Ok(());
        }
        let entity = self.require_player_entity(player)?;
        let inv = self
            .ecs
            .get::<JigsawContainer>(entity)
            .ok_or_else(|| MstError::UnknownId {
                kind: "player_inventory",
                key: player.0.to_string(),
            })?;
        let mut needed_map: BTreeMap<ItemId, u32> = BTreeMap::new();
        for c in costs {
            if c.amount > 0 {
                let entry = needed_map.entry(c.item).or_insert(0);
                *entry = entry.saturating_add(c.amount);
            }
        }
        for (item, req_qty) in needed_map {
            let have = inv.count_item(item);
            if have < req_qty {
                let name = self
                    .registry()
                    .item(item)
                    .map_or_else(|| item.0.to_string(), |d| d.row_name.clone());
                return Err(MstError::RuleViolation(format!(
                    "player {} lacks '{name}': need {req_qty}, have {have}",
                    player.0
                )));
            }
        }
        Ok(())
    }

    fn remove_costs_from_player(
        &mut self,
        player: PlayerId,
        costs: &[ItemQty],
    ) -> Result<(), MstError> {
        self.verify_player_has_costs(player, costs)?;
        if costs.is_empty() {
            return Ok(());
        }
        let entity = self.require_player_entity(player)?;
        if let Some(mut inv) = self.ecs.get_mut::<JigsawContainer>(entity) {
            for c in costs {
                if c.amount > 0 {
                    inv.remove_item_qty(c.item, c.amount)?;
                }
            }
        }
        Ok(())
    }

    fn consume_if_present(&mut self, player: PlayerId, item: ItemId, qty: u32) {
        if qty == 0 || !item.is_valid() {
            return;
        }
        if let Some(entity) = self.player_entity(player)
            && let Some(mut inv) = self.ecs.get_mut::<JigsawContainer>(entity)
            && inv.count_item(item) >= qty
        {
            let _ = inv.remove_item_qty(item, qty);
        }
    }

    fn award_player_xp(
        &mut self,
        player: PlayerId,
        skill_tag_or_short: &str,
        amount: f32,
    ) -> Result<(), MstError> {
        if amount <= 0.0 {
            return Ok(());
        }
        let registry = self.registry().clone();
        let Some(skill_id) = registry.skill_id(skill_tag_or_short) else {
            return Ok(());
        };
        self.award_player_skill_id_xp(player, skill_id, amount)
    }

    fn award_player_skill_id_xp(
        &mut self,
        player: PlayerId,
        skill_id: crate::ids::SkillId,
        amount: f32,
    ) -> Result<(), MstError> {
        if amount <= 0.0 || !skill_id.is_valid() {
            return Ok(());
        }
        let entity = self.require_player_entity(player)?;
        let registry = self.registry().clone();
        if let Some(mut prog) = self.ecs.get_mut::<PlayerProgression>(entity) {
            let _ = prog.add_xp(skill_id, amount, &registry)?;
        }
        Ok(())
    }

    fn discover_player_item(&mut self, player: PlayerId, item: ItemId) {
        if !item.is_valid() {
            return;
        }
        let now_s = self.saved_tick.as_secs_f64();
        if let Some(entity) = self.player_entity(player)
            && let Some(mut db) = self.ecs.get_mut::<DatabankJournal>(entity)
        {
            db.discover_item(item, now_s);
        }
    }

    fn discover_player_crop(&mut self, player: PlayerId, crop: crate::ids::CropId) {
        if !crop.is_valid() {
            return;
        }
        let now_s = self.saved_tick.as_secs_f64();
        if let Some(entity) = self.player_entity(player)
            && let Some(mut db) = self.ecs.get_mut::<DatabankJournal>(entity)
        {
            db.discover_crop(crop, now_s);
        }
    }
}

/// Authoritative MST listen/dedicated server wrapper around [`MstWorld`].
#[derive(Debug)]
pub struct MstServer {
    pub world: MstWorld,
}

impl MstServer {
    /// Single-line plug-and-play constructor hosting a full MST Survival Island server.
    pub fn host_survival_island(seed: u64) -> Result<Self, MstError> {
        Ok(Self {
            world: MstWorld::new_survival_island(seed)?,
        })
    }

    /// Construct a hosted server from a custom [`MstWorldConfig`].
    pub fn with_config(config: MstWorldConfig) -> Result<Self, MstError> {
        Ok(Self {
            world: MstWorld::with_config(config)?,
        })
    }

    /// Restore a hosted server from a SHA-256 verified [`MstWorldSaveEnvelope`].
    pub fn from_save_envelope(envelope: &MstWorldSaveEnvelope) -> Result<Self, MstError> {
        Ok(Self {
            world: MstWorld::from_save_envelope(envelope)?,
        })
    }

    /// Join a player into the server world and return a ready-to-sync [`MstClient`].
    pub fn connect_client(&mut self, name: impl Into<String>) -> Result<MstClient, MstError> {
        let player_id = self.world.join_player(name)?;
        Ok(MstClient::new(player_id))
    }

    /// Advance the server simulation by 1 fixed `60 Hz` tick (`SimTick::FIXED_DT`).
    #[inline]
    pub fn tick_fixed(&mut self) {
        self.world.tick_fixed();
    }

    /// Generate a bandwidth-minimized [`DeltaSnapshot`] for `player_id` relative to the client's
    /// most recently polled baseline tick (`SimTick(0)` on initial join).
    pub fn poll_client_delta(&mut self, player_id: PlayerId) -> DeltaSnapshot {
        let pos = self.world.player_pos(player_id).unwrap_or(Vec3::ZERO);
        let mut rep = self.world.ecs.resource_mut::<DeltaReplicationLog>();
        let since_tick = rep
            .client_views
            .get(&player_id)
            .map_or(SimTick(0), |v| v.pending_tick);
        rep.build_delta_for_client(player_id, pos, since_tick)
    }

    /// Generate a [`DeltaSnapshot`] for `player_id` explicitly relative to `since_tick`.
    pub fn poll_client_delta_since(
        &mut self,
        player_id: PlayerId,
        since_tick: SimTick,
    ) -> DeltaSnapshot {
        let pos = self.world.player_pos(player_id).unwrap_or(Vec3::ZERO);
        let mut rep = self.world.ecs.resource_mut::<DeltaReplicationLog>();
        rep.build_delta_for_client(player_id, pos, since_tick)
    }
}

/// Client-side replicated view & cosmetic receiver synced from [`MstServer::poll_client_delta`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct MstClient {
    pub player_id: PlayerId,
    pub mirror: ClientWorldMirror,
    pub last_tick: SimTick,
    pub received_cosmetics: Vec<CosmeticEvent>,
}

impl MstClient {
    /// Construct a fresh [`MstClient`] bound to `player_id`.
    #[must_use]
    pub fn new(player_id: PlayerId) -> Self {
        Self {
            player_id,
            mirror: ClientWorldMirror::new(),
            last_tick: SimTick(0),
            received_cosmetics: Vec::new(),
        }
    }

    /// Apply a server [`DeltaSnapshot`] onto `mirror`, updating `last_tick` and `received_cosmetics`.
    pub fn apply_server_delta(&mut self, delta: &DeltaSnapshot) {
        let prev_tick = self.mirror.last_tick;
        self.mirror.apply_delta(delta);
        self.last_tick = self.mirror.last_tick;
        if delta.tick >= prev_tick && !delta.cosmetics.is_empty() {
            self.received_cosmetics
                .extend(delta.cosmetics.iter().cloned());
        }
    }

    /// Clear consumed cosmetic events from both client queue and mirror.
    pub fn clear_cosmetics(&mut self) {
        self.received_cosmetics.clear();
        self.mirror.clear_cosmetics();
    }
}

// ---------------------------------------------------------------------------
// Internal World Population & Sync Helpers
// ---------------------------------------------------------------------------

#[inline]
const fn player_net_actor_id(player: PlayerId) -> PersistentActorId {
    PersistentActorId(PLAYER_ACTOR_BASE + player.0)
}

#[inline]
const fn default_editor_ism_actor_id(key: IsmInstanceKey) -> PersistentActorId {
    PersistentActorId(EDITOR_ISM_ACTOR_BASE + key.mesh_group_id * 10_000 + key.instance_index)
}

#[inline]
const fn buildable_state_flags(is_ghost: bool, door_open: bool) -> u32 {
    (if is_ghost { 1 } else { 0 }) | (if door_open { 2 } else { 0 })
}

#[inline]
const fn production_state_flags(state: ProductionState) -> u32 {
    match state {
        ProductionState::TurnedOff => 0,
        ProductionState::TurnedOn => 1,
        ProductionState::Idle => 2,
    }
}

fn sync_farming_env(weather: &WeatherAndTimeWorld, farming: &mut FarmingWorld) {
    farming.environment.rain_intensity = weather.rain_watering_rate();
    farming.environment.is_raining = farming.environment.rain_intensity > 0.0;
    farming.environment.sun_is_up = weather.sun_is_up();
    farming.environment.season = weather.season.as_str().to_string();
}

fn sync_fishing_env(weather: &WeatherAndTimeWorld, fishing: &mut FishingWorld) {
    fishing.environment.weather = match weather.weather {
        WeatherKind::Clear => "Clear",
        WeatherKind::Cloudy => "PartlyCloudy",
        WeatherKind::Rain => "Rainy",
        WeatherKind::Storm => "Thunderstorm",
        WeatherKind::Snow => "Snow",
        WeatherKind::Fog => "Fog",
    }
    .to_string();
    fishing.environment.time_of_day = weather
        .time_of_day_phase()
        .fishing_water_tag()
        .to_string();
    fishing.environment.season = weather.season.as_str().to_string();
}

const ISLAND_TREE_LAYOUT: [(u32, u32, &str, [f32; 3]); 9] = [
    (1, 0, "BP_Config_ScotsPine", [-15.0, 10.0, 0.0]),
    (1, 1, "BP_Config_ScotsPineTall", [-18.0, 14.0, 0.0]),
    (1, 2, "BP_Config_Debris", [-12.0, 16.0, 0.0]),
    (
        2,
        0,
        "BP_MaterialBased_ChoppableTree_Base_Birch_01",
        [10.0, 12.0, 0.0],
    ),
    (
        2,
        1,
        "BP_MaterialBased_ChoppableTree_Pine_Large_01",
        [14.0, 16.0, 0.0],
    ),
    (
        2,
        2,
        "BP_MaterialBased_ChoppableTree_Pine_Medium_a",
        [18.0, 12.0, 0.0],
    ),
    (
        3,
        0,
        "BP_InstantBreakableTree_Config_Pine_Small_a",
        [-6.0, 18.0, 0.0],
    ),
    (
        3,
        1,
        "BP_InstantBreakableTree_Config_Pine_Small_b",
        [-3.0, 20.0, 0.0],
    ),
    (
        3,
        2,
        "BP_InstantBreakableTree_Config_Pine_Small_c",
        [0.0, 22.0, 0.0],
    ),
];

fn populate_island_ism_lookup(
    editor_ism_actors: &mut BTreeMap<IsmInstanceKey, PersistentActorId>,
    tree_species_by_ism: &mut BTreeMap<IsmInstanceKey, String>,
) {
    for &(group, idx, species, _) in &ISLAND_TREE_LAYOUT {
        let key = IsmInstanceKey {
            mesh_group_id: group,
            instance_index: idx,
        };
        editor_ism_actors.insert(key, default_editor_ism_actor_id(key));
        tree_species_by_ism.insert(key, species.to_string());
    }
}

fn populate_island_ism_trees(
    harvesting: &mut HarvestingWorld,
    editor_ism_actors: &mut BTreeMap<IsmInstanceKey, PersistentActorId>,
    tree_species_by_ism: &mut BTreeMap<IsmInstanceKey, String>,
) {
    populate_island_ism_lookup(editor_ism_actors, tree_species_by_ism);
    for &(group, idx, _, pos_arr) in &ISLAND_TREE_LAYOUT {
        let key = IsmInstanceKey {
            mesh_group_id: group,
            instance_index: idx,
        };
        harvesting
            .ism_swap
            .register_instance(key, Vec3::from_array(pos_arr));
    }
}

fn populate_island_ores_and_bushes(cat: &HarvestingCatalog, harvesting: &mut HarvestingWorld) {
    let ore_placements = [
        (OreKind::Iron, Vec3::new(-24.0, -8.0, 0.0)),
        (OreKind::Iron, Vec3::new(-28.0, -12.0, 0.0)),
        (OreKind::Coal, Vec3::new(-20.0, -16.0, 0.0)),
        (OreKind::Coal, Vec3::new(-24.0, -20.0, 0.0)),
        (OreKind::Stone, Vec3::new(-14.0, -12.0, 0.0)),
        (OreKind::Stone, Vec3::new(-18.0, -6.0, 0.0)),
    ];
    for (ore, pos) in ore_placements {
        if let Some(cfg) = cat.staged_rock(ore) {
            harvesting.spawn_rock(pos, cfg);
        }
    }

    for (idx, color) in BerryColor::ALL.iter().enumerate() {
        let pos = Vec3::new(12.0 + (idx as f32) * 4.0, -14.0, 0.0);
        harvesting.spawn_berry_bush(pos, *color, RespawnPreset::Moderate);
    }

    harvesting.spawn_foliage_pickup(
        Vec3::new(4.0, 8.0, 0.0),
        FoliagePickupKind::Fiber,
        RespawnPreset::Quick,
    );
    harvesting.spawn_foliage_pickup(
        Vec3::new(-4.0, 8.0, 0.0),
        FoliagePickupKind::Stone,
        RespawnPreset::Quick,
    );
}

fn populate_island_waters(registry: &MstRegistry, fishing: &mut FishingWorld) {
    let spots = [
        ("Lake", Vec3::new(0.0, 50.0, 0.0), 12.0, 1440.0),
        ("Ocean", Vec3::new(120.0, 0.0, 0.0), 25.0, 1800.0),
        ("Pond", Vec3::new(-60.0, 40.0, 0.0), 8.0, 900.0),
        ("River", Vec3::new(45.0, -60.0, 0.0), 10.0, 1260.0),
    ];
    for (name, center, radius, footprint) in spots {
        if let Some(wid) = registry.water_id(name) {
            fishing.add_spot(wid, center, radius, footprint);
            let half = Vec3::new(radius, radius, 5.0);
            fishing.add_water_volume(wid, center - half, center + half);
        }
    }
}

fn seed_initial_replication(
    harvesting: &HarvestingWorld,
    delta_log: &mut DeltaReplicationLog,
    vendor_pos: Vec3,
) {
    delta_log.upsert_entity(EntityNetState::new(
        PersistentActorId(VENDOR_ACTOR_BASE),
        ENTITY_KIND_VENDOR,
        vendor_pos,
        100.0,
    ));
    for (&id, tree) in &harvesting.trees {
        delta_log.upsert_entity(EntityNetState::new(
            id,
            ENTITY_KIND_TREE,
            tree.position,
            tree.trunk_hp,
        ));
    }
    for (&id, rock) in &harvesting.rocks {
        if !rock.destroyed {
            delta_log.upsert_entity(EntityNetState::new(
                id,
                ENTITY_KIND_ROCK,
                rock.position,
                rock.current_hp,
            ));
        }
    }
    for (&id, bush) in &harvesting.berry_bushes {
        delta_log.upsert_entity(EntityNetState::new(
            id,
            ENTITY_KIND_BUSH,
            bush.position,
            bush.active_berries() as f32,
        ));
    }
}

// ---------------------------------------------------------------------------
// Comprehensive Verification Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use super::*;

    #[test]
    fn mst_world_exceeds_10000_ticks_per_second_headless() {
        let mut server = MstServer::host_survival_island(42).expect("host island");
        let p1 = server.world.join_player("Alice").expect("p1");
        let p2 = server.world.join_player("Bob").expect("p2");
        let p3 = server.world.join_player("Carol").expect("p3");
        let _p4 = server.world.join_player("Dave").expect("p4");

        // Populate buildings, fertilized/sprinklered crops, active fuel station, and replication view
        server
            .world
            .submit_chat(p1, ChatChannel::Global, "/give Wooden_Plank 3")
            .expect("give planks");
        let cab_id = server
            .world
            .place_tool_cabinet(p1, Vec3::new(0.0, 0.0, 0.0))
            .expect("cabinet");
        server
            .world
            .authorize_cabinet(cab_id, p2)
            .expect("authorize p2");
        server
            .world
            .place_and_build(
                p1,
                "Dummy_Foundation",
                PlacementQuery {
                    direct_placement: true,
                    ..PlacementQuery::at(Vec3::new(2.0, 0.0, 0.0))
                },
            )
            .expect("foundation");
        let wall_snap = server
            .world
            .find_best_snap_socket("Stone_Wall", Vec3::new(2.0, 1.5, 0.875), 2.0)
            .expect("snap lookup")
            .expect("wall snap");
        server
            .world
            .place_and_build(
                p1,
                "Stone_Wall",
                PlacementQuery {
                    direct_placement: true,
                    ..PlacementQuery::snapped(wall_snap.parent_id, wall_snap.socket_index)
                },
            )
            .expect("wall");
        let plot_id = server
            .world
            .place_farm_plot(p1, PlotSize::Large, Vec3::new(5.0, 0.0, 0.0), true)
            .expect("plot");
        server
            .world
            .place_sprinkler(p1, Vec3::new(5.5, 0.0, 0.0))
            .expect("sprinkler");
        server
            .world
            .plant_and_tend_crop(p1, plot_id, 0, "Potato", true, true)
            .expect("crop");
        server
            .world
            .place_and_fuel_station(
                p2,
                "Campfire",
                Vec3::new(-4.0, 0.0, 0.0),
                true,
                Some("Stick"),
                5,
            )
            .expect("campfire");

        let mut c1 = MstClient::new(p1);
        let init_delta = server.poll_client_delta(p1);
        c1.apply_server_delta(&init_delta);
        server
            .world
            .move_player(p3, Vec3::new(4.0, 2.0, 0.0), 45.0)
            .expect("move p3");

        const STEPS: u64 = 20_000;
        let t0 = Instant::now();
        for i in 0..STEPS {
            server.tick_fixed();
            if i % 600 == 0 {
                let delta = server.poll_client_delta(p1);
                c1.apply_server_delta(&delta);
            }
        }
        let elapsed = t0.elapsed();
        let tps = (STEPS as f64) / elapsed.as_secs_f64();
        println!(
            "mst_world_exceeds_10000_ticks_per_second_headless: {STEPS} ticks in {:.4} s => {:.1} TPS",
            elapsed.as_secs_f64(),
            tps
        );

        assert_eq!(server.world.current_tick(), SimTick(STEPS));
        // Auto-save interval 300 s = 18,000 ticks must have rotated slot 0 during 20,000 ticks
        assert_eq!(server.world.save_manager().last_slot_index, Some(0));
        assert!(server.world.save_manager().load_slot(0).is_ok());
        assert!(
            tps >= 10_000.0,
            "expected >= 10,000 TPS headless, measured {tps:.1} TPS"
        );
    }

    #[test]
    fn four_player_full_survival_lifecycle_save_reload_and_delta_parity() {
        let mut server = MstServer::host_survival_island(777).expect("host survival island");

        // 1. 4-player join + MST startkit + client delta sync
        let mut c1 = server.connect_client("Alice").expect("p1");
        let mut c2 = server.connect_client("Bob").expect("p2");
        let mut c3 = server.connect_client("Carol").expect("p3");
        let p4_client = server.connect_client("Dave").expect("p4");
        let (p1, p2, p3, p4) = (
            c1.player_id,
            c2.player_id,
            c3.player_id,
            p4_client.player_id,
        );

        let stick_id = server.world.registry().item_id("Stick").unwrap();
        let stone_id = server.world.registry().item_id("Stone").unwrap();
        let log_id = server.world.registry().item_id("Wooden_Log").unwrap();
        let iron_ore_id = server.world.registry().item_id("Iron_Ore").unwrap();
        let coal_ore_id = server.world.registry().item_id("Coal_Ore").unwrap();
        let iron_ingot_id = server.world.registry().item_id("Iron_Ingot").unwrap();
        let potato_id = server.world.registry().item_id("Potato").unwrap();
        let raw_fish_id = server.world.registry().item_id("Raw_Fish").unwrap();

        assert_eq!(server.world.player_inventory(p1).unwrap().count_item(stick_id), 10);
        assert_eq!(server.world.player_inventory(p1).unwrap().count_item(stone_id), 10);
        assert_eq!(server.world.player_inventory(p1).unwrap().count_item(log_id), 5);

        // Initial delta sync + zero-byte unchanged follow-up
        let d1 = server.poll_client_delta(p1);
        c1.apply_server_delta(&d1);
        assert!(c1.mirror.entities.contains_key(&MstWorld::player_net_actor_id(p2)));
        assert_eq!(server.poll_client_delta(p1).wire_payload_bytes(), 0);

        let d2 = server.poll_client_delta(p2);
        c2.apply_server_delta(&d2);
        let d3 = server.poll_client_delta(p3);
        c3.apply_server_delta(&d3);

        // 2. Bob (p2) chops ISM tree -> editor tombstone + Woodcutting XP + Wooden_Log into inventory
        let tree_key = IsmInstanceKey {
            mesh_group_id: 2,
            instance_index: 0,
        };
        let tombstone_id = server.world.editor_ism_actor_id(tree_key);
        let _fell = server
            .world
            .chop_ism_tree(
                p2,
                tree_key,
                "Items.Equipment.Melee.Hatchet.Iron_Hatchet",
                100.0,
            )
            .expect("fell ISM tree");
        let tree_drops = server
            .world
            .chop_ism_tree(
                p2,
                tree_key,
                "Items.Equipment.Melee.Hatchet.Iron_Hatchet",
                100.0,
            )
            .expect("break fallen trunk");
        assert!(server.world.harvesting().ism_swap.is_removed(tree_key));
        assert!(server.world.is_actor_suppressed(tombstone_id));
        assert!(!tree_drops.is_empty());
        assert!(server.world.player_inventory(p2).unwrap().count_item(log_id) > 5);

        let woodcutting = server.world.registry().skill_id("Woodcutting").unwrap();
        let wc_xp = server
            .world
            .player_progression(p2)
            .unwrap()
            .skill_state(woodcutting)
            .unwrap()
            .total_xp;
        assert!(wc_xp > 0.0);

        // 3. Alice (p1) fuels a sheltered Forge with startkit logs, then mines staged Iron (0.7/0.4/0.1) + Coal + smelts Iron_Ingot
        let _sheltered_forge = server
            .world
            .place_and_fuel_station(
                p1,
                "Forge",
                Vec3::new(1.5, 0.0, 0.0),
                true,
                Some("Wooden_Log"),
                5,
            )
            .expect("fuel forge with startkit logs");
        let iron_rock = server
            .world
            .find_rock_by_ore(OreKind::Iron)
            .expect("iron rock");
        let s1 = server
            .world
            .mine_rock(p1, iron_rock, "Items.Equipment.Melee.Pickaxe.Iron_Pickaxe", 150.0)
            .expect("stage 0.7");
        let s2 = server
            .world
            .mine_rock(p1, iron_rock, "Items.Equipment.Melee.Pickaxe.Iron_Pickaxe", 150.0)
            .expect("stage 0.4");
        let s3 = server
            .world
            .mine_rock(p1, iron_rock, "Items.Equipment.Melee.Pickaxe.Iron_Pickaxe", 150.0)
            .expect("stage 0.1");
        assert_eq!(s1[0].amount + s2[0].amount + s3[0].amount, 9);
        let s4 = server
            .world
            .mine_rock(p1, iron_rock, "Items.Equipment.Melee.Pickaxe.Iron_Pickaxe", 50.0)
            .expect("deplete");
        assert!(s4.is_empty());
        assert!(server.world.is_actor_suppressed(iron_rock));

        let coal_rock = server
            .world
            .find_rock_by_ore(OreKind::Coal)
            .expect("coal rock");
        server
            .world
            .mine_rock(p1, coal_rock, "Items.Equipment.Melee.Pickaxe.Iron_Pickaxe", 300.0)
            .expect("coal");
        assert!(server.world.player_inventory(p1).unwrap().count_item(coal_ore_id) >= 4);
        assert_eq!(server.world.player_inventory(p1).unwrap().count_item(iron_ore_id), 9);

        let smelter_id = server
            .world
            .place_and_fuel_station(
                p1,
                "Smelter",
                Vec3::new(3.0, 0.0, 0.0),
                true,
                Some("Coal_Ore"),
                2,
            )
            .expect("place & fuel smelter");
        server
            .world
            .enqueue_craft(p1, smelter_id, "Iron_Ingot", 2)
            .expect("enqueue Iron_Ingot x 2");
        // Craft time is 5.0 s per Iron_Ingot => 10.0 s = 600 ticks
        for _ in 0..605 {
            server.tick_fixed();
        }
        assert_eq!(
            server.world.player_inventory(p1).unwrap().count_item(iron_ingot_id),
            2
        );
        let smithing = server.world.registry().skill_id("Smithing").unwrap();
        assert!(
            server
                .world
                .player_progression(p1)
                .unwrap()
                .skill_state(smithing)
                .unwrap()
                .total_xp
                >= 15.0
        );

        // 4. Dummy -> Thatch -> Wooden -> Stone wall + 20 m Tool Cabinet + Keypad PIN lock
        server
            .world
            .submit_chat(p1, ChatChannel::Global, "/give Wooden_Plank 15")
            .expect("give planks");
        server
            .world
            .submit_chat(p2, ChatChannel::Global, "/give Wooden_Plank 15")
            .expect("give p2 planks");
        server
            .world
            .submit_chat(p2, ChatChannel::Global, "/give Thatch 5")
            .expect("give p2 thatch");

        let cabinet_id = server
            .world
            .place_tool_cabinet(p1, Vec3::new(20.0, 0.0, 0.0))
            .expect("tool cabinet");
        server
            .world
            .authorize_cabinet(cabinet_id, p2)
            .expect("authorize p2");

        // Unauthorized p3 within 20 m must be blocked
        let p3_err = server.world.place_and_build(
            p3,
            "Dummy_Foundation",
            PlacementQuery {
                direct_placement: true,
                ..PlacementQuery::at(Vec3::new(25.0, 0.0, 0.0))
            },
        );
        assert!(matches!(p3_err, Err(MstError::Unauthorized(_))));

        // Authorized p2 builds Dummy_Foundation -> Dummy_Wall -> Thatch_Wall -> Wooden_Wall -> Stone_Wall
        let _found_id = server
            .world
            .place_and_build(
                p2,
                "Dummy_Foundation",
                PlacementQuery::at(Vec3::new(22.0, 0.0, 0.0)),
            )
            .expect("Dummy_Foundation");
        let wall_snap = server
            .world
            .find_best_snap_socket("Dummy_Wall", Vec3::new(22.0, 1.5, 0.875), 2.0)
            .expect("wall snap lookup")
            .expect("wall snap");
        let wall_id = server
            .world
            .place_and_build(
                p2,
                "Dummy_Wall",
                PlacementQuery::snapped(wall_snap.parent_id, wall_snap.socket_index),
            )
            .expect("Dummy_Wall");
        assert_eq!(server.world.building().get(wall_id).unwrap().max_hp, 125.0);
        let up1 = server.world.upgrade_buildable(p2, wall_id).expect("-> Thatch");
        assert!(up1.new_max_hp >= 600.0);
        let up2 = server.world.upgrade_buildable(p2, wall_id).expect("-> Wooden");
        assert!(up2.new_max_hp >= 1800.0);
        let up3 = server.world.upgrade_buildable(p2, wall_id).expect("-> Stone");
        assert!(up3.new_max_hp >= 5000.0);

        // Keypad PIN lock on snapped Wooden_Door inside Dummy_Wall_Doorframe
        let frame_snap = server
            .world
            .find_best_snap_socket("Dummy_Wall_Doorframe", Vec3::new(22.0, -1.5, 0.875), 2.0)
            .expect("frame snap lookup")
            .expect("frame snap");
        let _frame_id = server
            .world
            .place_and_build(
                p2,
                "Dummy_Wall_Doorframe",
                PlacementQuery::snapped(frame_snap.parent_id, frame_snap.socket_index),
            )
            .expect("Dummy_Wall_Doorframe");
        let door_snap = server
            .world
            .find_best_snap_socket("Wooden_Door", Vec3::new(22.0, -1.5, 0.0), 3.0)
            .expect("door snap lookup")
            .expect("door snap");
        let door_id = server
            .world
            .place_and_build(
                p2,
                "Wooden_Door",
                PlacementQuery::snapped(door_snap.parent_id, door_snap.socket_index),
            )
            .expect("Wooden_Door");
        server
            .world
            .attach_keypad_lock(p2, door_id, Some("4242"))
            .expect("attach PIN");
        assert!(!server.world.try_unlock_door(p3, door_id, "0000").unwrap());
        assert!(matches!(
            server.world.toggle_door(p3, door_id),
            Err(MstError::Unauthorized(_))
        ));
        assert!(server.world.try_unlock_door(p1, door_id, "4242").unwrap());
        assert!(server.world.toggle_door(p1, door_id).unwrap());

        // 5. Fertilized + sprinklered crop growth & harvest
        server
            .world
            .submit_chat(p1, ChatChannel::Global, "/give Potato_Seed 1")
            .expect("give seed");
        server
            .world
            .submit_chat(p1, ChatChannel::Global, "/give Fertilizer 2")
            .expect("give fert");
        let plot_id = server
            .world
            .place_farm_plot(p1, PlotSize::Medium, Vec3::new(26.0, 2.0, 0.0), true)
            .expect("farm plot");
        let _sprinkler_id = server
            .world
            .place_sprinkler(p1, Vec3::new(26.5, 2.0, 0.0))
            .expect("sprinkler");
        server
            .world
            .plant_and_tend_crop(p1, plot_id, 0, "Potato", true, true)
            .expect("plant Potato");
        {
            let crop = server.world.farming().crop(plot_id, 0).unwrap();
            assert!(crop.is_watered_via_sprinkler);
            assert!(crop.fertilizer > 0.0);
            assert_eq!(crop.current_interval_s(), 0.75);
        }

        // Advance time until Potato matures (fertilized 0.75x speed)
        for step in 0..12_000 {
            server.tick_fixed();
            if step % 600 == 0 {
                // Keep fertilizer topped up so 0.75x boost & quality bonus apply continuously
                let _ = server
                    .world
                    .ecs
                    .resource_mut::<FarmingWorld>()
                    .fertilize_plant(plot_id, 0);
            }
            if server
                .world
                .farming()
                .crop(plot_id, 0)
                .is_some_and(|c| c.is_mature)
            {
                break;
            }
        }
        assert!(server.world.farming().crop(plot_id, 0).unwrap().is_mature);
        let harvest = server.world.harvest_crop(p1, plot_id, 0).expect("harvest Potato");
        assert!(harvest.amount >= 1);
        assert!(server.world.player_inventory(p1).unwrap().count_item(potato_id) >= harvest.amount);

        // 6. Lake fishing in Rain + rain extinguishing uncovered Campfire
        let campfire_id = server
            .world
            .place_and_fuel_station(
                p4,
                "Campfire",
                Vec3::new(-8.0, 4.0, 0.0),
                false,
                Some("Stick"),
                3,
            )
            .expect("uncovered campfire");
        assert_eq!(
            server.world.production().station(campfire_id).unwrap().state,
            ProductionState::TurnedOn
        );
        server
            .world
            .submit_chat(p1, ChatChannel::Global, "/weather Rain")
            .expect("/weather Rain");
        server.tick_fixed();
        assert_eq!(server.world.weather().weather, WeatherKind::Rain);
        assert_eq!(
            server.world.production().station(campfire_id).unwrap().state,
            ProductionState::TurnedOff
        );

        let caught = server
            .world
            .cast_and_catch_fish(p4, "Lake")
            .expect("Lake catch in Rain");
        assert!(server.world.player_inventory(p4).unwrap().count_item(raw_fish_id) >= 1);
        assert!(server.world.player_databank(p4).unwrap().fishes.contains_key(&caught.fish));

        // 7. Sync client delta after all mutations and verify Mirror tracks new entities
        let d1_after = server.poll_client_delta(p1);
        c1.apply_server_delta(&d1_after);
        assert!(c1.mirror.entities.contains_key(&wall_id));
        assert!(c1.mirror.entities.contains_key(&cabinet_id));
        assert!(!c1.mirror.entities.contains_key(&iron_rock));

        // 8. Save via `/save 1`, reload into a brand-new MstWorld, verify SHA-256 digest & state parity
        server
            .world
            .submit_chat(p1, ChatChannel::Global, "/save 1")
            .expect("/save 1");
        let pre_digest = server.world.state_digest_sha256().expect("pre digest");
        let envelope = server
            .world
            .save_manager()
            .load_slot(1)
            .expect("load slot 1")
            .clone();
        assert_eq!(envelope.payload_sha256, pre_digest);

        let reloaded = MstWorld::from_save_envelope(&envelope).expect("reload world");
        let post_digest = reloaded.state_digest_sha256().expect("post digest");
        assert_eq!(pre_digest, post_digest, "SHA-256 save/reload parity must be exact");

        // Verify suppressed editor tombstones, buildings, crops, inventories, and XP survived reload
        assert!(reloaded.is_actor_suppressed(tombstone_id));
        assert!(reloaded.is_actor_suppressed(iron_rock));
        assert!(reloaded.harvesting().ism_swap.is_removed(tree_key));
        assert!(reloaded.building().get(wall_id).unwrap().max_hp >= 5000.0);
        assert!(reloaded.building().can_open_locked(door_id, p1));
        assert!(!reloaded.building().can_open_locked(door_id, p3));
        assert!(reloaded.farming().plot(plot_id).is_some());
        assert_eq!(reloaded.player_inventory(p1).unwrap().count_item(iron_ingot_id), 2);
        assert!(reloaded.player_inventory(p1).unwrap().count_item(potato_id) >= 1);
        assert!(reloaded.player_inventory(p4).unwrap().count_item(raw_fish_id) >= 1);
        assert!(
            reloaded
                .player_progression(p2)
                .unwrap()
                .skill_state(woodcutting)
                .unwrap()
                .total_xp
                > 0.0
        );

        // Tamper detection check
        let mut tampered = envelope;
        tampered.saved_tick = SimTick(999_999);
        assert!(MstWorld::from_save_envelope(&tampered).is_err());
    }
}
