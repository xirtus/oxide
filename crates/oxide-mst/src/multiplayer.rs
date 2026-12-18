// SPDX-License-Identifier: MPL-2.0
//! OMF sessions, `DA_GameMode_Defaults_Survival`, player/team/score managers,
//! 5-channel chat + slash commands, persistent guilds (decoupled from Tool Cabinets),
//! and `DT_VendorTradeLists` trade engine for `oxide-mst`.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::OnceLock;

use bevy_ecs::prelude::{Component, Resource};
use bevy_math::Vec3;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::data::{ITEMS_JSON, ItemDef, LOOT_AND_VENDORS_JSON, MstRegistry, VendorListDef};
use crate::ids::{
    DeterministicRng, GuildId, ItemId, MstError, PlayerId, QualityTier, SimTick, TeamId, VendorId,
};
use crate::inventory::JigsawContainer;
use crate::weather::WeatherKind;

// ============================================================================
// Constants
// ============================================================================

/// Default maximum players in `F_Session_Settings`.
pub const DEFAULT_MAX_PLAYERS: u32 = 10;

/// Minimum `DA_GameMode_Defaults_Survival` day/night cycle speed multiplier.
pub const SURVIVAL_DAY_NIGHT_SPEED_MIN: f32 = 0.25;
/// Maximum `DA_GameMode_Defaults_Survival` day/night cycle speed multiplier.
pub const SURVIVAL_DAY_NIGHT_SPEED_MAX: f32 = 4.0;
/// Default `DA_GameMode_Defaults_Survival` day/night cycle speed multiplier.
pub const SURVIVAL_DAY_NIGHT_SPEED_DEFAULT: f32 = 1.0;

/// Minimum survival respawn delay in seconds (`DA_GameMode_Defaults_Survival`).
pub const SURVIVAL_RESPAWN_DELAY_MIN_S: f32 = 4.0;
/// Maximum survival respawn delay in seconds (`DA_GameMode_Defaults_Survival`).
pub const SURVIVAL_RESPAWN_DELAY_MAX_S: f32 = 600.0;
/// Default survival respawn delay in seconds (`DA_GameMode_Defaults_Survival`).
pub const SURVIVAL_RESPAWN_DELAY_DEFAULT_S: f32 = 10.0;
/// Initial spawn delay when joining a survival session (`DA_GameMode_Defaults_Survival`).
pub const SURVIVAL_JOIN_SPAWN_DELAY_S: f32 = 2.0;

/// Default waiting-for-start countdown duration in seconds (`AC_GS_SessionManager_Base`).
pub const DEFAULT_WAITING_COUNTDOWN_S: f32 = 10.0;
/// Countdown timer tick interval in seconds (`AC_GS_SessionManager_Base`).
pub const DEFAULT_COUNTDOWN_TICK_S: f32 = 0.1;
/// Delay after match finished before transitioning to next game (`AC_GS_SessionManager_Base`).
pub const DEFAULT_NEXT_GAME_DELAY_S: f32 = 0.2;

/// Default `AC_GS_TeamManager` maximum teams (`2`).
pub const DEFAULT_MAX_TEAMS: usize = 2;
/// Default `AC_GS_TeamManager` maximum members per team (`6`).
pub const DEFAULT_MAX_TEAM_MEMBERS: usize = 6;
/// Default `AC_GS_TeamManager` maximum allowed imbalance difference (`2`).
pub const DEFAULT_MAX_BALANCE_DIFF: usize = 2;

/// Default chat spam rate-limit count per window.
pub const DEFAULT_CHAT_RATE_LIMIT_MAX: usize = 5;
/// Default chat rate-limit sliding window in ticks (`300` ticks = `5 s` at `60 Hz`).
pub const DEFAULT_CHAT_RATE_LIMIT_WINDOW_TICKS: u64 = 300;
/// Maximum chat message length in bytes.
pub const DEFAULT_CHAT_MAX_LEN: usize = 256;
/// Retained message history buffer size.
pub const DEFAULT_CHAT_HISTORY_CAP: usize = 200;

/// Explicit negative-proof invariant: `AC_PC_Guild_Abstract` is decoupled from
/// `BP_Buildable_Cabinet` (`20.0 m` builder auth) and `BP_Buildable_Lock_Keypad`.
pub const GUILD_DECOUPLED_FROM_TOOL_CABINETS: bool = true;

// ============================================================================
// 1. OMF Session Lifecycle, Browser Filters & DA_GameMode_Defaults_Survival
// ============================================================================

/// Exact MST `E_SessionState` enum.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum SessionState {
    WaitingForStart,
    Active,
    Paused,
    RoundEnded,
    Finished,
    #[default]
    None,
}

/// Exact MST `E_Difficulty` enum.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Difficulty {
    Easy,
    #[default]
    Normal,
    Hard,
    Ultimate,
    AutoScaling,
}

/// Exact MST `E_Region` enum.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Region {
    #[default]
    NoSelection,
    Asia,
    NorthAmerica,
    SouthAmerica,
    Africa,
    Europe,
    Australia,
}

impl Region {
    /// Canonical region name matching OMF metadata strings.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::NoSelection => "NoSelection",
            Self::Asia => "Asia",
            Self::NorthAmerica => "NorthAmerica",
            Self::SouthAmerica => "SouthAmerica",
            Self::Africa => "Africa",
            Self::Europe => "Europe",
            Self::Australia => "Australia",
        }
    }
}

/// All `15` `E_OMF_Keys` browser & session advertisement keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum OmfKey {
    Type,
    GamesCount,
    LanMatch,
    Map,
    NoLobbyGame,
    EndlessPlaylistMode,
    VoiceChat,
    SessionName,
    Password,
    Region,
    HostPlaylistIndex,
    CurrentGameIndex,
    Host,
    InGame,
    CurrentPlayers,
}

impl OmfKey {
    /// Canonical array of all `15` `E_OMF_Keys` variants.
    pub const ALL: [Self; 15] = [
        Self::Type,
        Self::GamesCount,
        Self::LanMatch,
        Self::Map,
        Self::NoLobbyGame,
        Self::EndlessPlaylistMode,
        Self::VoiceChat,
        Self::SessionName,
        Self::Password,
        Self::Region,
        Self::HostPlaylistIndex,
        Self::CurrentGameIndex,
        Self::Host,
        Self::InGame,
        Self::CurrentPlayers,
    ];

    /// Canonical string key name matching `E_OMF_Keys`.
    #[inline]
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Type => "Type",
            Self::GamesCount => "GamesCount",
            Self::LanMatch => "LanMatch",
            Self::Map => "Map",
            Self::NoLobbyGame => "NoLobbyGame",
            Self::EndlessPlaylistMode => "EndlessPlaylistMode",
            Self::VoiceChat => "VoiceChat",
            Self::SessionName => "SessionName",
            Self::Password => "Password",
            Self::Region => "Region",
            Self::HostPlaylistIndex => "HostPlaylistIndex",
            Self::CurrentGameIndex => "CurrentGameIndex",
            Self::Host => "Host",
            Self::InGame => "InGame",
            Self::CurrentPlayers => "CurrentPlayers",
        }
    }
}

/// Server browser sort criteria (`E_ServerBrowsing_SortType`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ServerSortType {
    SessionName,
    GameMode,
    #[default]
    Ping,
    Players,
    Status,
}

/// Exact `10`-field `F_Session_Settings` configuration struct.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionSettings {
    pub session_name: String,
    pub password: String,
    pub region: Region,
    pub max_players: u32,
    pub lan_match: bool,
    pub allow_invites: bool,
    pub allow_join_in_progress: bool,
    pub no_lobby_game: bool,
    pub endless_playlist_mode: bool,
    pub allow_voice_chat: bool,
}

impl Default for SessionSettings {
    fn default() -> Self {
        Self {
            session_name: "My Session".to_string(),
            password: String::new(),
            region: Region::NoSelection,
            max_players: DEFAULT_MAX_PLAYERS,
            lan_match: false,
            allow_invites: true,
            allow_join_in_progress: true,
            no_lobby_game: false,
            endless_playlist_mode: false,
            allow_voice_chat: true,
        }
    }
}

/// Exact `11`-field `F_Server_Details` browser row returned by session discovery.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerDetails {
    pub session_id: u64,
    pub index: u32,
    pub session_name: String,
    pub map_name: String,
    pub game_type: String,
    pub is_private: bool,
    pub can_be_joined: bool,
    pub in_game: bool,
    pub current_players: u32,
    pub max_players: u32,
    pub ping_ms: u32,
}

/// `DA_GameMode_Defaults_Survival` validated survival mode rules.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct SurvivalGameModeDefaults {
    pub day_night_cycle_speed: f32,
    pub respawn_delay_s: f32,
    pub join_spawn_delay_s: f32,
    pub difficulty: Difficulty,
    pub allow_friendly_fire: bool,
}

impl Default for SurvivalGameModeDefaults {
    fn default() -> Self {
        Self {
            day_night_cycle_speed: SURVIVAL_DAY_NIGHT_SPEED_DEFAULT,
            respawn_delay_s: SURVIVAL_RESPAWN_DELAY_DEFAULT_S,
            join_spawn_delay_s: SURVIVAL_JOIN_SPAWN_DELAY_S,
            difficulty: Difficulty::Normal,
            allow_friendly_fire: false,
        }
    }
}

impl SurvivalGameModeDefaults {
    /// Validate `day_night_cycle_speed` (`0.25..=4.0`) and `respawn_delay_s` (`4.0..=600.0`).
    pub fn validate(&self) -> Result<(), MstError> {
        if !self.day_night_cycle_speed.is_finite()
            || !(SURVIVAL_DAY_NIGHT_SPEED_MIN..=SURVIVAL_DAY_NIGHT_SPEED_MAX)
                .contains(&self.day_night_cycle_speed)
        {
            return Err(MstError::RuleViolation(format!(
                "day_night_cycle_speed {} must be in {SURVIVAL_DAY_NIGHT_SPEED_MIN}..={SURVIVAL_DAY_NIGHT_SPEED_MAX}",
                self.day_night_cycle_speed
            )));
        }
        if !self.respawn_delay_s.is_finite()
            || !(SURVIVAL_RESPAWN_DELAY_MIN_S..=SURVIVAL_RESPAWN_DELAY_MAX_S)
                .contains(&self.respawn_delay_s)
        {
            return Err(MstError::RuleViolation(format!(
                "respawn_delay_s {} must be in {SURVIVAL_RESPAWN_DELAY_MIN_S}..={SURVIVAL_RESPAWN_DELAY_MAX_S}",
                self.respawn_delay_s
            )));
        }
        if !self.join_spawn_delay_s.is_finite() || self.join_spawn_delay_s < 0.0 {
            return Err(MstError::RuleViolation(
                "join_spawn_delay_s must be finite and >= 0.0".to_string(),
            ));
        }
        Ok(())
    }

    /// Return a clamped copy enforcing `DA_GameMode_Defaults_Survival` parameter bounds.
    #[must_use]
    pub fn clamped(mut self) -> Self {
        self.day_night_cycle_speed = if self.day_night_cycle_speed.is_finite() {
            self.day_night_cycle_speed
                .clamp(SURVIVAL_DAY_NIGHT_SPEED_MIN, SURVIVAL_DAY_NIGHT_SPEED_MAX)
        } else {
            SURVIVAL_DAY_NIGHT_SPEED_DEFAULT
        };
        self.respawn_delay_s = if self.respawn_delay_s.is_finite() {
            self.respawn_delay_s
                .clamp(SURVIVAL_RESPAWN_DELAY_MIN_S, SURVIVAL_RESPAWN_DELAY_MAX_S)
        } else {
            SURVIVAL_RESPAWN_DELAY_DEFAULT_S
        };
        self.join_spawn_delay_s = if self.join_spawn_delay_s.is_finite() {
            self.join_spawn_delay_s.max(0.0)
        } else {
            SURVIVAL_JOIN_SPAWN_DELAY_S
        };
        self
    }
}

/// One entry in a hosted session's game/map playlist (`F_GameConfig`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlaylistEntry {
    pub map_name: String,
    pub game_type: String,
    pub session_time_s: f32,
}

impl PlaylistEntry {
    /// Construct a new [`PlaylistEntry`].
    #[must_use]
    pub fn new(
        map_name: impl Into<String>,
        game_type: impl Into<String>,
        session_time_s: f32,
    ) -> Self {
        Self {
            map_name: map_name.into(),
            game_type: game_type.into(),
            session_time_s: session_time_s.max(0.0),
        }
    }
}

/// Online backend transport kind (`OnlineSubsystem` / HOI adapter target).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum OnlineProviderKind {
    #[default]
    Local,
    SteamSockets,
    Eos,
    Lan,
}

/// Parameters passed to [`OnlineSessionProvider::create_session`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SessionCreateRequest {
    pub host_id: PlayerId,
    pub host_name: String,
    pub settings: SessionSettings,
    pub map_name: String,
    pub game_type: String,
    pub games_count: u32,
    pub host_playlist_index: u32,
    pub current_game_index: u32,
    pub in_game: bool,
    pub ping_ms: u32,
}

impl Default for SessionCreateRequest {
    fn default() -> Self {
        Self {
            host_id: PlayerId(1),
            host_name: "Host".to_string(),
            settings: SessionSettings::default(),
            map_name: "HyperDevEdition_CoreIslands".to_string(),
            game_type: "GameType.Survival".to_string(),
            games_count: 1,
            host_playlist_index: 0,
            current_game_index: 0,
            in_game: false,
            ping_ms: 15,
        }
    }
}

/// Server browser filter supporting all `15` [`OmfKey`] attributes and sort modes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionBrowserFilter {
    pub omf_equals: BTreeMap<OmfKey, String>,
    pub name_contains: Option<String>,
    pub exclude_full: bool,
    pub exclude_password_protected: bool,
    pub lan_only: Option<bool>,
    pub max_ping_ms: Option<u32>,
    pub sort_by: ServerSortType,
}

impl SessionBrowserFilter {
    /// Add an exact (case-insensitive) [`OmfKey`] filter predicate.
    #[must_use]
    pub fn with_omf_key(mut self, key: OmfKey, value: impl Into<String>) -> Self {
        self.omf_equals.insert(key, value.into());
        self
    }
}

/// Hosted session entry inside [`LocalSessionDirectory`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HostedSessionRecord {
    pub details: ServerDetails,
    pub settings: SessionSettings,
    pub host_id: PlayerId,
    pub host_name: String,
    pub games_count: u32,
    pub host_playlist_index: u32,
    pub current_game_index: u32,
    pub joined_players: Vec<PlayerId>,
}

impl HostedSessionRecord {
    /// Resolve the string representation for any of the `15` [`OmfKey`] variants.
    #[must_use]
    pub fn omf_value(&self, key: OmfKey) -> String {
        match key {
            OmfKey::Type => self.details.game_type.clone(),
            OmfKey::GamesCount => self.games_count.to_string(),
            OmfKey::LanMatch => self.settings.lan_match.to_string(),
            OmfKey::Map => self.details.map_name.clone(),
            OmfKey::NoLobbyGame => self.settings.no_lobby_game.to_string(),
            OmfKey::EndlessPlaylistMode => self.settings.endless_playlist_mode.to_string(),
            OmfKey::VoiceChat => self.settings.allow_voice_chat.to_string(),
            OmfKey::SessionName => self.settings.session_name.clone(),
            OmfKey::Password => self.settings.password.clone(),
            OmfKey::Region => self.settings.region.as_str().to_string(),
            OmfKey::HostPlaylistIndex => self.host_playlist_index.to_string(),
            OmfKey::CurrentGameIndex => self.current_game_index.to_string(),
            OmfKey::Host => self.host_name.clone(),
            OmfKey::InGame => self.details.in_game.to_string(),
            OmfKey::CurrentPlayers => self.details.current_players.to_string(),
        }
    }

    /// Check whether this session satisfies all predicates in `filter`.
    #[must_use]
    pub fn matches_filter(&self, filter: &SessionBrowserFilter) -> bool {
        if filter.exclude_full && self.details.current_players >= self.details.max_players {
            return false;
        }
        if filter.exclude_password_protected && self.details.is_private {
            return false;
        }
        if let Some(lan) = filter.lan_only
            && self.settings.lan_match != lan
        {
            return false;
        }
        if let Some(max_ping) = filter.max_ping_ms
            && self.details.ping_ms > max_ping
        {
            return false;
        }
        if let Some(substr) = &filter.name_contains
            && !self
                .details
                .session_name
                .to_ascii_lowercase()
                .contains(&substr.to_ascii_lowercase())
        {
            return false;
        }
        for (key, expected) in &filter.omf_equals {
            let actual = self.omf_value(*key);
            if !actual.eq_ignore_ascii_case(expected) {
                return false;
            }
        }
        true
    }

    fn refresh_joinable_flag(&mut self) {
        self.details.can_be_joined = self.details.current_players < self.details.max_players
            && (!self.details.in_game || self.settings.allow_join_in_progress);
    }
}

/// Provider-agnostic session discovery & lifecycle interface supporting
/// SteamSockets, EOS, LAN, and offline/test [`LocalSessionDirectory`].
pub trait OnlineSessionProvider {
    /// Identify the underlying online backend kind.
    fn provider_kind(&self) -> OnlineProviderKind;

    /// Register and advertise a newly created session, returning its session ID.
    fn create_session(&mut self, request: SessionCreateRequest) -> Result<u64, MstError>;

    /// Query advertised sessions matching `filter`.
    fn find_sessions(&self, filter: &SessionBrowserFilter) -> Result<Vec<ServerDetails>, MstError>;

    /// Join `session_id` as `player` (verifying password, capacity, and join-in-progress rules).
    fn join_session(
        &mut self,
        session_id: u64,
        player: PlayerId,
        password: Option<&str>,
    ) -> Result<ServerDetails, MstError>;

    /// Destroy an active session listing.
    fn destroy_session(&mut self, session_id: u64) -> Result<(), MstError>;
}

/// Deterministic in-memory session directory for headless tests, offline play, and loopback relays.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LocalSessionDirectory {
    pub kind: OnlineProviderKind,
    pub next_session_id: u64,
    pub sessions: BTreeMap<u64, HostedSessionRecord>,
}

impl LocalSessionDirectory {
    /// Construct a [`LocalSessionDirectory`] configured for `kind`.
    #[must_use]
    pub fn new(kind: OnlineProviderKind) -> Self {
        Self {
            kind,
            next_session_id: 1,
            sessions: BTreeMap::new(),
        }
    }

    /// Leave a joined session and decrement its `current_players` count.
    pub fn leave_session(&mut self, session_id: u64, player: PlayerId) -> Result<(), MstError> {
        let rec = self
            .sessions
            .get_mut(&session_id)
            .ok_or_else(|| MstError::UnknownId {
                kind: "session",
                key: session_id.to_string(),
            })?;
        if let Some(pos) = rec.joined_players.iter().position(|&p| p == player) {
            rec.joined_players.remove(pos);
            rec.details.current_players = rec.joined_players.len() as u32;
            rec.refresh_joinable_flag();
        }
        Ok(())
    }

    /// Synchronize advertised OMF metadata of `session_id` from a live [`SessionManager`].
    pub fn sync_from_manager(
        &mut self,
        session_id: u64,
        manager: &SessionManager,
        current_players: u32,
    ) -> Result<(), MstError> {
        let rec = self
            .sessions
            .get_mut(&session_id)
            .ok_or_else(|| MstError::UnknownId {
                kind: "session",
                key: session_id.to_string(),
            })?;
        rec.settings = manager.settings.clone();
        rec.details.session_name = manager.settings.session_name.clone();
        rec.details.is_private = !manager.settings.password.is_empty();
        rec.details.max_players = manager.settings.max_players.max(1);
        rec.details.current_players = current_players;
        rec.details.in_game = matches!(
            manager.state,
            SessionState::Active | SessionState::Paused | SessionState::RoundEnded
        );
        if let Some(entry) = manager.current_playlist_entry() {
            rec.details.map_name = entry.map_name.clone();
            rec.details.game_type = entry.game_type.clone();
        }
        rec.games_count = manager.playlist.len() as u32;
        rec.host_playlist_index = manager.host_playlist_index as u32;
        rec.current_game_index = manager.current_game_index as u32;
        rec.refresh_joinable_flag();
        Ok(())
    }

    /// Retrieve a stored session record by ID.
    #[must_use]
    pub fn get(&self, session_id: u64) -> Option<&HostedSessionRecord> {
        self.sessions.get(&session_id)
    }
}

impl OnlineSessionProvider for LocalSessionDirectory {
    fn provider_kind(&self) -> OnlineProviderKind {
        self.kind
    }

    fn create_session(&mut self, request: SessionCreateRequest) -> Result<u64, MstError> {
        if request.settings.session_name.trim().is_empty() {
            return Err(MstError::RuleViolation(
                "session_name cannot be empty".to_string(),
            ));
        }
        let max_players = request.settings.max_players.max(1);
        let id = self.next_session_id.max(1);
        self.next_session_id = id.saturating_add(1);

        let is_private = !request.settings.password.is_empty();
        let initial_players = if request.host_id.is_valid() {
            vec![request.host_id]
        } else {
            Vec::new()
        };
        let current_players = initial_players.len() as u32;
        let can_be_joined = current_players < max_players
            && (!request.in_game || request.settings.allow_join_in_progress);

        let mut settings = request.settings;
        settings.max_players = max_players;

        let details = ServerDetails {
            session_id: id,
            index: 0,
            session_name: settings.session_name.clone(),
            map_name: request.map_name,
            game_type: request.game_type,
            is_private,
            can_be_joined,
            in_game: request.in_game,
            current_players,
            max_players,
            ping_ms: request.ping_ms,
        };

        self.sessions.insert(
            id,
            HostedSessionRecord {
                details,
                settings,
                host_id: request.host_id,
                host_name: request.host_name,
                games_count: request.games_count.max(1),
                host_playlist_index: request.host_playlist_index,
                current_game_index: request.current_game_index,
                joined_players: initial_players,
            },
        );
        Ok(id)
    }

    fn find_sessions(&self, filter: &SessionBrowserFilter) -> Result<Vec<ServerDetails>, MstError> {
        let mut matched: Vec<ServerDetails> = self
            .sessions
            .values()
            .filter(|rec| rec.matches_filter(filter))
            .map(|rec| rec.details.clone())
            .collect();

        match filter.sort_by {
            ServerSortType::SessionName => matched.sort_by(|a, b| {
                a.session_name
                    .to_ascii_lowercase()
                    .cmp(&b.session_name.to_ascii_lowercase())
                    .then_with(|| a.session_id.cmp(&b.session_id))
            }),
            ServerSortType::GameMode => matched.sort_by(|a, b| {
                a.game_type
                    .to_ascii_lowercase()
                    .cmp(&b.game_type.to_ascii_lowercase())
                    .then_with(|| a.session_id.cmp(&b.session_id))
            }),
            ServerSortType::Ping => matched.sort_by(|a, b| {
                a.ping_ms
                    .cmp(&b.ping_ms)
                    .then_with(|| a.session_id.cmp(&b.session_id))
            }),
            ServerSortType::Players => matched.sort_by(|a, b| {
                b.current_players
                    .cmp(&a.current_players)
                    .then_with(|| a.session_id.cmp(&b.session_id))
            }),
            ServerSortType::Status => matched.sort_by(|a, b| {
                b.can_be_joined
                    .cmp(&a.can_be_joined)
                    .then_with(|| a.in_game.cmp(&b.in_game))
                    .then_with(|| a.session_id.cmp(&b.session_id))
            }),
        }

        for (idx, item) in matched.iter_mut().enumerate() {
            item.index = idx as u32;
        }
        Ok(matched)
    }

    fn join_session(
        &mut self,
        session_id: u64,
        player: PlayerId,
        password: Option<&str>,
    ) -> Result<ServerDetails, MstError> {
        if !player.is_valid() {
            return Err(MstError::RuleViolation(
                "cannot join session with invalid PlayerId".to_string(),
            ));
        }
        let rec = self
            .sessions
            .get_mut(&session_id)
            .ok_or_else(|| MstError::UnknownId {
                kind: "session",
                key: session_id.to_string(),
            })?;

        if !rec.settings.password.is_empty() && password != Some(rec.settings.password.as_str()) {
            return Err(MstError::Unauthorized(
                "incorrect session password".to_string(),
            ));
        }
        if rec.joined_players.contains(&player) {
            return Ok(rec.details.clone());
        }
        if rec.details.in_game && !rec.settings.allow_join_in_progress {
            return Err(MstError::RuleViolation(
                "join in progress is disabled for this session".to_string(),
            ));
        }
        if rec.details.current_players >= rec.details.max_players {
            return Err(MstError::RuleViolation("session is full".to_string()));
        }

        rec.joined_players.push(player);
        rec.details.current_players = rec.joined_players.len() as u32;
        rec.refresh_joinable_flag();
        Ok(rec.details.clone())
    }

    fn destroy_session(&mut self, session_id: u64) -> Result<(), MstError> {
        self.sessions
            .remove(&session_id)
            .map(|_| ())
            .ok_or_else(|| MstError::UnknownId {
                kind: "session",
                key: session_id.to_string(),
            })
    }
}

/// SteamSockets-backed [`OnlineSessionProvider`] adapter (loopback directory in headless mode).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SteamSocketsSessionProvider {
    pub app_id: u32,
    pub use_relay: bool,
    pub directory: LocalSessionDirectory,
}

impl Default for SteamSocketsSessionProvider {
    fn default() -> Self {
        Self {
            app_id: 480,
            use_relay: true,
            directory: LocalSessionDirectory::new(OnlineProviderKind::SteamSockets),
        }
    }
}

impl OnlineSessionProvider for SteamSocketsSessionProvider {
    fn provider_kind(&self) -> OnlineProviderKind {
        OnlineProviderKind::SteamSockets
    }

    fn create_session(&mut self, request: SessionCreateRequest) -> Result<u64, MstError> {
        self.directory.create_session(request)
    }

    fn find_sessions(&self, filter: &SessionBrowserFilter) -> Result<Vec<ServerDetails>, MstError> {
        self.directory.find_sessions(filter)
    }

    fn join_session(
        &mut self,
        session_id: u64,
        player: PlayerId,
        password: Option<&str>,
    ) -> Result<ServerDetails, MstError> {
        self.directory.join_session(session_id, player, password)
    }

    fn destroy_session(&mut self, session_id: u64) -> Result<(), MstError> {
        self.directory.destroy_session(session_id)
    }
}

/// Epic Online Services (EOS) [`OnlineSessionProvider`] adapter.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EosSessionProvider {
    pub product_id: String,
    pub sandbox_id: String,
    pub directory: LocalSessionDirectory,
}

impl Default for EosSessionProvider {
    fn default() -> Self {
        Self {
            product_id: "oxide-mst".to_string(),
            sandbox_id: "dev".to_string(),
            directory: LocalSessionDirectory::new(OnlineProviderKind::Eos),
        }
    }
}

impl OnlineSessionProvider for EosSessionProvider {
    fn provider_kind(&self) -> OnlineProviderKind {
        OnlineProviderKind::Eos
    }

    fn create_session(&mut self, request: SessionCreateRequest) -> Result<u64, MstError> {
        self.directory.create_session(request)
    }

    fn find_sessions(&self, filter: &SessionBrowserFilter) -> Result<Vec<ServerDetails>, MstError> {
        self.directory.find_sessions(filter)
    }

    fn join_session(
        &mut self,
        session_id: u64,
        player: PlayerId,
        password: Option<&str>,
    ) -> Result<ServerDetails, MstError> {
        self.directory.join_session(session_id, player, password)
    }

    fn destroy_session(&mut self, session_id: u64) -> Result<(), MstError> {
        self.directory.destroy_session(session_id)
    }
}

/// LAN broadcast [`OnlineSessionProvider`] adapter (`lan_match` sessions only).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct LanSessionProvider {
    pub broadcast_port: u16,
    pub directory: LocalSessionDirectory,
}

impl Default for LanSessionProvider {
    fn default() -> Self {
        Self {
            broadcast_port: 7777,
            directory: LocalSessionDirectory::new(OnlineProviderKind::Lan),
        }
    }
}

impl OnlineSessionProvider for LanSessionProvider {
    fn provider_kind(&self) -> OnlineProviderKind {
        OnlineProviderKind::Lan
    }

    fn create_session(&mut self, mut request: SessionCreateRequest) -> Result<u64, MstError> {
        request.settings.lan_match = true;
        self.directory.create_session(request)
    }

    fn find_sessions(&self, filter: &SessionBrowserFilter) -> Result<Vec<ServerDetails>, MstError> {
        let mut lan_filter = filter.clone();
        lan_filter.lan_only = Some(true);
        self.directory.find_sessions(&lan_filter)
    }

    fn join_session(
        &mut self,
        session_id: u64,
        player: PlayerId,
        password: Option<&str>,
    ) -> Result<ServerDetails, MstError> {
        self.directory.join_session(session_id, player, password)
    }

    fn destroy_session(&mut self, session_id: u64) -> Result<(), MstError> {
        self.directory.destroy_session(session_id)
    }
}

/// Events emitted by [`SessionManager::tick`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SessionEvent {
    CountdownTick { remaining_s: f32 },
    StateChanged { from: SessionState, to: SessionState },
    SessionStarted,
    RoundEnded,
    SessionFinished,
    TransitionedToGame { index: usize, entry: PlaylistEntry },
}

/// Authoritative MST `AC_GS_SessionManager_Base` state machine & playlist controller.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Resource)]
pub struct SessionManager {
    pub state: SessionState,
    pub settings: SessionSettings,
    pub game_defaults: SurvivalGameModeDefaults,
    pub playlist: Vec<PlaylistEntry>,
    pub host_playlist_index: usize,
    pub current_game_index: usize,
    pub waiting_countdown_duration_s: f32,
    pub waiting_remaining_s: f32,
    pub countdown_tick_interval_s: f32,
    pub countdown_tick_accum_s: f32,
    pub session_elapsed_s: f32,
    pub next_game_delay_s: f32,
    pub next_game_remaining_s: Option<f32>,
    pub active_session_id: Option<u64>,
}

impl Default for SessionManager {
    fn default() -> Self {
        Self {
            state: SessionState::None,
            settings: SessionSettings::default(),
            game_defaults: SurvivalGameModeDefaults::default(),
            playlist: vec![PlaylistEntry::new(
                "HyperDevEdition_CoreIslands",
                "GameType.Survival",
                0.0,
            )],
            host_playlist_index: 0,
            current_game_index: 0,
            waiting_countdown_duration_s: DEFAULT_WAITING_COUNTDOWN_S,
            waiting_remaining_s: 0.0,
            countdown_tick_interval_s: DEFAULT_COUNTDOWN_TICK_S,
            countdown_tick_accum_s: 0.0,
            session_elapsed_s: 0.0,
            next_game_delay_s: DEFAULT_NEXT_GAME_DELAY_S,
            next_game_remaining_s: None,
            active_session_id: None,
        }
    }
}

impl SessionManager {
    /// Create a [`SessionManager`] configured with `settings`, `game_defaults`, and `playlist`.
    pub fn new(
        settings: SessionSettings,
        game_defaults: SurvivalGameModeDefaults,
        playlist: Vec<PlaylistEntry>,
    ) -> Result<Self, MstError> {
        game_defaults.validate()?;
        Ok(Self {
            settings,
            game_defaults,
            playlist,
            ..Self::default()
        })
    }

    /// Currently selected playlist entry, if any.
    #[must_use]
    pub fn current_playlist_entry(&self) -> Option<&PlaylistEntry> {
        self.playlist.get(self.current_game_index)
    }

    /// Begin the pre-game waiting countdown (`10.0 s` default, `0.1 s` tick).
    pub fn start_waiting_countdown(&mut self, duration_s: Option<f32>) -> Result<(), MstError> {
        self.game_defaults.validate()?;
        let duration = duration_s
            .unwrap_or(self.waiting_countdown_duration_s)
            .max(0.0);
        if !duration.is_finite() {
            return Err(MstError::RuleViolation(
                "countdown duration must be finite".to_string(),
            ));
        }
        self.waiting_remaining_s = duration;
        self.countdown_tick_accum_s = 0.0;
        self.next_game_remaining_s = None;
        self.state = SessionState::WaitingForStart;
        if duration == 0.0 {
            self.start_session()?;
        }
        Ok(())
    }

    /// Immediately transition the session into [`SessionState::Active`].
    pub fn start_session(&mut self) -> Result<(), MstError> {
        match self.state {
            SessionState::None | SessionState::WaitingForStart | SessionState::Paused => {
                self.state = SessionState::Active;
                self.waiting_remaining_s = 0.0;
                self.countdown_tick_accum_s = 0.0;
                self.session_elapsed_s = 0.0;
                self.next_game_remaining_s = None;
                Ok(())
            }
            other => Err(MstError::RuleViolation(format!(
                "cannot start session from state {other:?}"
            ))),
        }
    }

    /// Pause an active session (`Active -> Paused`).
    pub fn pause(&mut self) -> Result<(), MstError> {
        if self.state != SessionState::Active {
            return Err(MstError::RuleViolation(format!(
                "can only pause an Active session (current: {:?})",
                self.state
            )));
        }
        self.state = SessionState::Paused;
        Ok(())
    }

    /// Resume a paused session (`Paused -> Active`).
    pub fn resume(&mut self) -> Result<(), MstError> {
        if self.state != SessionState::Paused {
            return Err(MstError::RuleViolation(format!(
                "can only resume a Paused session (current: {:?})",
                self.state
            )));
        }
        self.state = SessionState::Active;
        Ok(())
    }

    /// End the current round (`Active | Paused -> RoundEnded`) and optionally schedule the `0.2 s` transition.
    pub fn end_round(&mut self, queue_next_game: bool) {
        self.state = SessionState::RoundEnded;
        if queue_next_game {
            self.next_game_remaining_s = Some(self.next_game_delay_s);
        }
    }

    /// End the session (`Finished`).
    pub fn end_session(&mut self) {
        self.state = SessionState::Finished;
        self.waiting_remaining_s = 0.0;
        self.next_game_remaining_s = None;
    }

    /// Schedule a delayed (`0.2 s`) transition to the next playlist entry via [`Self::tick`].
    pub fn schedule_next_game_transition(&mut self) {
        self.state = SessionState::RoundEnded;
        self.next_game_remaining_s = Some(self.next_game_delay_s);
    }

    /// Advance immediately to the next playlist entry (wrapping to `0` when `endless_playlist_mode`
    /// is enabled, or finishing the session when the playlist ends).
    pub fn transition_to_next_game(&mut self) -> Result<Option<PlaylistEntry>, MstError> {
        self.next_game_remaining_s = None;
        if self.playlist.is_empty() {
            self.state = SessionState::Finished;
            return Ok(None);
        }

        let next_idx = self.current_game_index + 1;
        if next_idx < self.playlist.len() {
            self.current_game_index = next_idx;
        } else if self.settings.endless_playlist_mode {
            self.current_game_index = 0;
        } else {
            self.state = SessionState::Finished;
            return Ok(None);
        }

        self.session_elapsed_s = 0.0;
        self.countdown_tick_accum_s = 0.0;
        if self.settings.no_lobby_game {
            self.waiting_remaining_s = 0.0;
            self.state = SessionState::Active;
        } else {
            self.waiting_remaining_s = self.waiting_countdown_duration_s;
            self.state = SessionState::WaitingForStart;
        }
        Ok(self.current_playlist_entry().cloned())
    }

    /// Advance session timers by `dt_s`, driving `0.1 s` countdown ticks, round duration expiry,
    /// and the `0.2 s` post-round playlist transition delay.
    pub fn tick(&mut self, dt_s: f32) -> Vec<SessionEvent> {
        let mut events = Vec::new();
        if !dt_s.is_finite() || dt_s <= 0.0 {
            return events;
        }

        if self.state == SessionState::WaitingForStart {
            let interval = self.countdown_tick_interval_s.max(0.01);
            self.countdown_tick_accum_s += dt_s;
            while self.countdown_tick_accum_s + 1e-6 >= interval
                && self.state == SessionState::WaitingForStart
            {
                self.countdown_tick_accum_s = (self.countdown_tick_accum_s - interval).max(0.0);
                self.waiting_remaining_s = (self.waiting_remaining_s - interval).max(0.0);
                events.push(SessionEvent::CountdownTick {
                    remaining_s: self.waiting_remaining_s,
                });
                if self.waiting_remaining_s <= 1e-4 {
                    self.waiting_remaining_s = 0.0;
                    let from = self.state;
                    self.state = SessionState::Active;
                    self.session_elapsed_s = 0.0;
                    events.push(SessionEvent::StateChanged {
                        from,
                        to: SessionState::Active,
                    });
                    events.push(SessionEvent::SessionStarted);
                    break;
                }
            }
            return events;
        }

        if self.state == SessionState::Active {
            self.session_elapsed_s += dt_s;
            if let Some(entry) = self.current_playlist_entry()
                && entry.session_time_s > 0.0
                && self.session_elapsed_s + 1e-5 >= entry.session_time_s
            {
                let from = self.state;
                self.state = SessionState::RoundEnded;
                self.next_game_remaining_s = Some(self.next_game_delay_s);
                events.push(SessionEvent::StateChanged {
                    from,
                    to: SessionState::RoundEnded,
                });
                events.push(SessionEvent::RoundEnded);
            }
            return events;
        }

        if let Some(rem) = &mut self.next_game_remaining_s {
            *rem -= dt_s;
            if *rem <= 1e-5 {
                let from = self.state;
                if let Ok(Some(entry)) = self.transition_to_next_game() {
                    events.push(SessionEvent::StateChanged {
                        from,
                        to: self.state,
                    });
                    events.push(SessionEvent::TransitionedToGame {
                        index: self.current_game_index,
                        entry,
                    });
                } else {
                    events.push(SessionEvent::StateChanged {
                        from,
                        to: SessionState::Finished,
                    });
                    events.push(SessionEvent::SessionFinished);
                }
            }
        }

        events
    }

    /// Build a [`SessionCreateRequest`] mirroring current manager settings and playlist slot.
    #[must_use]
    pub fn to_create_request(&self, host_id: PlayerId, host_name: impl Into<String>) -> SessionCreateRequest {
        let current = self.current_playlist_entry();
        SessionCreateRequest {
            host_id,
            host_name: host_name.into(),
            settings: self.settings.clone(),
            map_name: current
                .map(|e| e.map_name.clone())
                .unwrap_or_else(|| "HyperDevEdition_CoreIslands".to_string()),
            game_type: current
                .map(|e| e.game_type.clone())
                .unwrap_or_else(|| "GameType.Survival".to_string()),
            games_count: self.playlist.len().max(1) as u32,
            host_playlist_index: self.host_playlist_index as u32,
            current_game_index: self.current_game_index as u32,
            in_game: matches!(
                self.state,
                SessionState::Active | SessionState::Paused | SessionState::RoundEnded
            ),
            ping_ms: 15,
        }
    }

    /// Export all `15` [`OmfKey`] pairs for server browser advertisement.
    #[must_use]
    pub fn omf_metadata(&self, host_name: &str, current_players: u32) -> BTreeMap<OmfKey, String> {
        let current = self.current_playlist_entry();
        let mut map = BTreeMap::new();
        map.insert(
            OmfKey::Type,
            current
                .map(|e| e.game_type.clone())
                .unwrap_or_else(|| "GameType.Survival".to_string()),
        );
        map.insert(OmfKey::GamesCount, self.playlist.len().to_string());
        map.insert(OmfKey::LanMatch, self.settings.lan_match.to_string());
        map.insert(
            OmfKey::Map,
            current
                .map(|e| e.map_name.clone())
                .unwrap_or_else(|| "HyperDevEdition_CoreIslands".to_string()),
        );
        map.insert(OmfKey::NoLobbyGame, self.settings.no_lobby_game.to_string());
        map.insert(
            OmfKey::EndlessPlaylistMode,
            self.settings.endless_playlist_mode.to_string(),
        );
        map.insert(OmfKey::VoiceChat, self.settings.allow_voice_chat.to_string());
        map.insert(OmfKey::SessionName, self.settings.session_name.clone());
        map.insert(OmfKey::Password, self.settings.password.clone());
        map.insert(OmfKey::Region, self.settings.region.as_str().to_string());
        map.insert(
            OmfKey::HostPlaylistIndex,
            self.host_playlist_index.to_string(),
        );
        map.insert(
            OmfKey::CurrentGameIndex,
            self.current_game_index.to_string(),
        );
        map.insert(OmfKey::Host, host_name.to_string());
        map.insert(
            OmfKey::InGame,
            matches!(
                self.state,
                SessionState::Active | SessionState::Paused | SessionState::RoundEnded
            )
            .to_string(),
        );
        map.insert(OmfKey::CurrentPlayers, current_players.to_string());
        map
    }
}

// ============================================================================
// 2. PlayerManager, TeamManager & ScoreManager
// ============================================================================

/// Authoritative per-player session record (`AC_GS_PlayerManager` + `PlayerState`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PlayerRecord {
    pub id: PlayerId,
    pub name: String,
    pub is_host: bool,
    pub connected: bool,
    pub frozen: bool,
    pub afk: bool,
    pub last_input_tick: SimTick,
    pub kills: u32,
    pub deaths: u32,
    pub score: i64,
    pub team: Option<TeamId>,
    pub guild: Option<GuildId>,
    pub bed_spawn: Option<Vec3>,
}

impl PlayerRecord {
    /// Construct a fresh connected [`PlayerRecord`].
    #[must_use]
    pub fn new(id: PlayerId, name: impl Into<String>, is_host: bool, tick: SimTick) -> Self {
        Self {
            id,
            name: name.into(),
            is_host,
            connected: true,
            frozen: false,
            afk: false,
            last_input_tick: tick,
            kills: 0,
            deaths: 0,
            score: 0,
            team: None,
            guild: None,
            bed_spawn: None,
        }
    }
}

/// Authoritative player roster, host admin moderation, freeze state, and AFK tracker.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Resource)]
pub struct PlayerManager {
    pub host_player: Option<PlayerId>,
    pub players: BTreeMap<PlayerId, PlayerRecord>,
    pub banned_players: BTreeSet<PlayerId>,
    pub kicked_players: BTreeSet<PlayerId>,
}

impl PlayerManager {
    fn ensure_host(&self, actor: PlayerId) -> Result<(), MstError> {
        let is_host = self.host_player == Some(actor)
            || self.players.get(&actor).is_some_and(|p| p.is_host);
        if is_host {
            Ok(())
        } else {
            Err(MstError::Unauthorized(format!(
                "player {:?} is not the session host",
                actor
            )))
        }
    }

    /// Join or reconnect a player (rejected if `banned_players` contains `id`).
    pub fn join_player(
        &mut self,
        id: PlayerId,
        name: impl Into<String>,
        current_tick: SimTick,
    ) -> Result<&PlayerRecord, MstError> {
        if !id.is_valid() {
            return Err(MstError::RuleViolation(
                "cannot join with invalid PlayerId".to_string(),
            ));
        }
        if self.banned_players.contains(&id) {
            return Err(MstError::Unauthorized(format!(
                "player {:?} is banned from this session",
                id
            )));
        }

        let name = name.into();
        let make_host = self.host_player.is_none() || self.host_player == Some(id);
        if make_host {
            self.host_player = Some(id);
        }
        self.kicked_players.remove(&id);

        let entry = self.players.entry(id).or_insert_with(|| {
            PlayerRecord::new(id, name.clone(), make_host, current_tick)
        });
        entry.connected = true;
        entry.afk = false;
        entry.last_input_tick = current_tick;
        entry.is_host = make_host;
        if !name.trim().is_empty() {
            entry.name = name;
        }
        Ok(entry)
    }

    /// Mark `id` disconnected while preserving team, guild, score, and `bed_spawn` for rejoin.
    pub fn disconnect_player(&mut self, id: PlayerId) -> Result<(), MstError> {
        let rec = self
            .players
            .get_mut(&id)
            .ok_or_else(|| MstError::UnknownId {
                kind: "player",
                key: id.0.to_string(),
            })?;
        rec.connected = false;
        Ok(())
    }

    /// Host-authorized kick: disconnects `target` and records them in `kicked_players` (can rejoin).
    pub fn kick_player(&mut self, actor: PlayerId, target: PlayerId) -> Result<(), MstError> {
        self.ensure_host(actor)?;
        if actor == target {
            return Err(MstError::RuleViolation(
                "host cannot kick themselves".to_string(),
            ));
        }
        let rec = self
            .players
            .get_mut(&target)
            .ok_or_else(|| MstError::UnknownId {
                kind: "player",
                key: target.0.to_string(),
            })?;
        if !rec.connected {
            return Err(MstError::RuleViolation(format!(
                "player {:?} is already disconnected",
                target
            )));
        }
        rec.connected = false;
        self.kicked_players.insert(target);
        Ok(())
    }

    /// Host-authorized ban: disconnects `target` and blocks future [`Self::join_player`] calls.
    pub fn ban_player(&mut self, actor: PlayerId, target: PlayerId) -> Result<(), MstError> {
        self.ensure_host(actor)?;
        if actor == target {
            return Err(MstError::RuleViolation(
                "host cannot ban themselves".to_string(),
            ));
        }
        if !target.is_valid() {
            return Err(MstError::RuleViolation(
                "cannot ban invalid PlayerId".to_string(),
            ));
        }
        if let Some(rec) = self.players.get_mut(&target) {
            rec.connected = false;
        }
        self.banned_players.insert(target);
        Ok(())
    }

    /// Host-authorized unban removing `target` from `banned_players`.
    pub fn unban_player(&mut self, actor: PlayerId, target: PlayerId) -> Result<(), MstError> {
        self.ensure_host(actor)?;
        self.banned_players.remove(&target);
        Ok(())
    }

    /// Host-authorized freeze/unfreeze of a single player (`Server_Freeze_Pawn`).
    pub fn freeze_player(
        &mut self,
        actor: PlayerId,
        target: PlayerId,
        frozen: bool,
    ) -> Result<(), MstError> {
        self.ensure_host(actor)?;
        let rec = self
            .players
            .get_mut(&target)
            .ok_or_else(|| MstError::UnknownId {
                kind: "player",
                key: target.0.to_string(),
            })?;
        rec.frozen = frozen;
        Ok(())
    }

    /// Host-authorized freeze/unfreeze across all players (`Server_Freeze_All_Pawns`).
    pub fn freeze_all_players(&mut self, actor: PlayerId, frozen: bool) -> Result<usize, MstError> {
        self.ensure_host(actor)?;
        let mut count = 0_usize;
        for rec in self.players.values_mut() {
            rec.frozen = frozen;
            count += 1;
        }
        Ok(count)
    }

    /// Record recent player input at `tick`, clearing AFK status.
    pub fn record_input(&mut self, id: PlayerId, tick: SimTick) -> Result<(), MstError> {
        let rec = self
            .players
            .get_mut(&id)
            .ok_or_else(|| MstError::UnknownId {
                kind: "player",
                key: id.0.to_string(),
            })?;
        rec.last_input_tick = tick;
        rec.afk = false;
        Ok(())
    }

    /// Flag connected players whose `current_tick - last_input_tick >= timeout_ticks` as AFK.
    pub fn tick_afk(&mut self, current_tick: SimTick, timeout_ticks: u64) -> Vec<PlayerId> {
        if timeout_ticks == 0 {
            return Vec::new();
        }
        let mut newly_afk = Vec::new();
        for (&id, rec) in &mut self.players {
            if rec.connected
                && !rec.afk
                && current_tick.0.saturating_sub(rec.last_input_tick.0) >= timeout_ticks
            {
                rec.afk = true;
                newly_afk.push(id);
            }
        }
        newly_afk
    }

    /// Lookup a player ID by case-insensitive display name.
    #[must_use]
    pub fn find_by_name(&self, name: &str) -> Option<PlayerId> {
        self.players
            .values()
            .find(|p| p.name.eq_ignore_ascii_case(name.trim()))
            .map(|p| p.id)
    }

    /// Number of currently connected players.
    #[must_use]
    pub fn connected_count(&self) -> u32 {
        self.players.values().filter(|p| p.connected).count() as u32
    }

    /// Update a player's sleeping bag / bed respawn location.
    pub fn set_bed_spawn(&mut self, id: PlayerId, pos: Option<Vec3>) -> Result<(), MstError> {
        let rec = self
            .players
            .get_mut(&id)
            .ok_or_else(|| MstError::UnknownId {
                kind: "player",
                key: id.0.to_string(),
            })?;
        rec.bed_spawn = pos;
        Ok(())
    }
}

/// Team record (`F_Team_Info`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamInfo {
    pub id: TeamId,
    pub name: String,
    pub description: String,
    pub leader: Option<PlayerId>,
    pub members: Vec<PlayerId>,
}

/// Pending invitation to join a team (`F_Invite_Info`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TeamInvite {
    pub team: TeamId,
    pub invited_by: PlayerId,
    pub target: PlayerId,
}

/// Authoritative MST `AC_GS_TeamManager` (`max_teams = 2`, `max_team_members = 6`,
/// `max_balance_diff = 2`, `remove_on_leave = true`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Resource)]
pub struct TeamManager {
    pub max_teams: usize,
    pub max_team_members: usize,
    pub max_balance_diff: usize,
    pub remove_on_leave: bool,
    pub allow_friendly_fire: bool,
    pub teams: BTreeMap<TeamId, TeamInfo>,
    pub player_team: BTreeMap<PlayerId, TeamId>,
    pub pending_invites: Vec<TeamInvite>,
    pub next_team_id: u32,
}

impl Default for TeamManager {
    fn default() -> Self {
        Self {
            max_teams: DEFAULT_MAX_TEAMS,
            max_team_members: DEFAULT_MAX_TEAM_MEMBERS,
            max_balance_diff: DEFAULT_MAX_BALANCE_DIFF,
            remove_on_leave: true,
            allow_friendly_fire: false,
            teams: BTreeMap::new(),
            player_team: BTreeMap::new(),
            pending_invites: Vec::new(),
            next_team_id: 1,
        }
    }
}

impl TeamManager {
    /// Create a new team up to `max_teams`, optionally enrolling `leader` as initial captain.
    pub fn create_team(
        &mut self,
        name: impl Into<String>,
        leader: Option<PlayerId>,
    ) -> Result<TeamId, MstError> {
        if self.teams.len() >= self.max_teams {
            return Err(MstError::RuleViolation(format!(
                "cannot exceed max_teams ({})",
                self.max_teams
            )));
        }
        let name = name.into();
        if name.trim().is_empty() {
            return Err(MstError::RuleViolation(
                "team name cannot be empty".to_string(),
            ));
        }
        if let Some(l) = leader {
            if !l.is_valid() {
                return Err(MstError::RuleViolation(
                    "invalid leader PlayerId".to_string(),
                ));
            }
            if self.max_team_members == 0 {
                return Err(MstError::RuleViolation(
                    "max_team_members is 0".to_string(),
                ));
            }
            self.remove_player_internal(l);
        }

        let id = TeamId(self.next_team_id.max(1));
        self.next_team_id = id.0.saturating_add(1);
        let mut members = Vec::new();
        if let Some(l) = leader {
            members.push(l);
            self.player_team.insert(l, id);
        }
        self.teams.insert(
            id,
            TeamInfo {
                id,
                name,
                description: String::new(),
                leader,
                members,
            },
        );
        Ok(id)
    }

    /// Assign `player` to the smallest team (or create a new team up to `max_teams`),
    /// enforcing `max_team_members` and balance limits.
    pub fn assign_player_auto_balance(&mut self, player: PlayerId) -> Result<TeamId, MstError> {
        if !player.is_valid() {
            return Err(MstError::RuleViolation(
                "cannot assign invalid PlayerId to a team".to_string(),
            ));
        }
        if let Some(&existing) = self.player_team.get(&player) {
            return Ok(existing);
        }
        if self.teams.len() < self.max_teams
            && (self.teams.is_empty() || self.teams.values().all(|t| !t.members.is_empty()))
        {
            let name = format!("Team {}", self.teams.len() + 1);
            return self.create_team(name, Some(player));
        }

        let target_id = self
            .teams
            .values()
            .filter(|t| t.members.len() < self.max_team_members)
            .min_by_key(|t| (t.members.len(), t.id))
            .map(|t| t.id)
            .ok_or_else(|| MstError::RuleViolation("all teams are full".to_string()))?;

        let team = self.teams.get_mut(&target_id).expect("team exists");
        team.members.push(player);
        if team.leader.is_none() {
            team.leader = Some(player);
        }
        self.player_team.insert(player, target_id);
        Ok(target_id)
    }

    /// Invite `target` to `team` (requires `inviter` to be a current member of `team`).
    pub fn invite_player(
        &mut self,
        team: TeamId,
        inviter: PlayerId,
        target: PlayerId,
    ) -> Result<(), MstError> {
        if !target.is_valid() {
            return Err(MstError::RuleViolation(
                "cannot invite invalid PlayerId".to_string(),
            ));
        }
        let info = self.teams.get(&team).ok_or_else(|| MstError::UnknownId {
            kind: "team",
            key: team.0.to_string(),
        })?;
        if !info.members.contains(&inviter) {
            return Err(MstError::Unauthorized(format!(
                "player {:?} is not a member of team {:?}",
                inviter, team
            )));
        }
        if info.members.contains(&target) {
            return Err(MstError::RuleViolation(format!(
                "player {:?} is already on team {:?}",
                target, team
            )));
        }
        if info.members.len() >= self.max_team_members {
            return Err(MstError::RuleViolation(format!(
                "team {:?} reached max_team_members ({})",
                team, self.max_team_members
            )));
        }
        if !self
            .pending_invites
            .iter()
            .any(|i| i.team == team && i.target == target)
        {
            self.pending_invites.push(TeamInvite {
                team,
                invited_by: inviter,
                target,
            });
        }
        Ok(())
    }

    /// Accept a pending invitation to `team`, checking capacity and `max_balance_diff`.
    pub fn accept_invite(&mut self, team: TeamId, target: PlayerId) -> Result<(), MstError> {
        let inv_pos = self
            .pending_invites
            .iter()
            .position(|i| i.team == team && i.target == target)
            .ok_or_else(|| {
                MstError::RuleViolation(format!(
                    "no pending team invite for {:?} to team {:?}",
                    target, team
                ))
            })?;

        let cur_len = self
            .teams
            .get(&team)
            .ok_or_else(|| MstError::UnknownId {
                kind: "team",
                key: team.0.to_string(),
            })?
            .members
            .len();

        if cur_len >= self.max_team_members {
            return Err(MstError::RuleViolation(format!(
                "team {:?} is full ({})",
                team, self.max_team_members
            )));
        }

        if self.teams.len() > 1 {
            let min_other = self
                .teams
                .values()
                .filter(|t| t.id != team)
                .map(|t| t.members.len())
                .min()
                .unwrap_or(0);
            let new_len = cur_len + 1;
            if new_len.saturating_sub(min_other) > self.max_balance_diff {
                return Err(MstError::RuleViolation(format!(
                    "joining team {:?} would exceed max_balance_diff ({})",
                    team, self.max_balance_diff
                )));
            }
        }

        self.pending_invites.remove(inv_pos);
        self.remove_player_internal(target);
        let info = self.teams.get_mut(&team).expect("team checked");
        info.members.push(target);
        if info.leader.is_none() {
            info.leader = Some(target);
        }
        self.player_team.insert(target, team);
        Ok(())
    }

    /// Kick `target` out of `team` (authorized for `team.leader`).
    pub fn kick_member(
        &mut self,
        actor: PlayerId,
        team: TeamId,
        target: PlayerId,
    ) -> Result<(), MstError> {
        let info = self.teams.get(&team).ok_or_else(|| MstError::UnknownId {
            kind: "team",
            key: team.0.to_string(),
        })?;
        if info.leader != Some(actor) {
            return Err(MstError::Unauthorized(format!(
                "player {:?} is not the leader of team {:?}",
                actor, team
            )));
        }
        if actor == target {
            return Err(MstError::RuleViolation(
                "team leader cannot kick themselves".to_string(),
            ));
        }
        if !info.members.contains(&target) {
            return Err(MstError::UnknownId {
                kind: "team_member",
                key: target.0.to_string(),
            });
        }
        self.remove_player_internal(target);
        Ok(())
    }

    /// Remove `player` from their team when leaving/disconnecting if `remove_on_leave` is `true`.
    pub fn on_player_leave(&mut self, player: PlayerId) -> bool {
        if self.remove_on_leave {
            self.remove_player_internal(player)
        } else {
            false
        }
    }

    /// Rebalance members across existing teams until `max_len - min_len <= 1`
    /// (and always within `max_balance_diff`), returning the number of moves made.
    pub fn balance_teams(&mut self) -> usize {
        if self.teams.len() < 2 {
            return 0;
        }
        let mut moves = 0_usize;
        loop {
            let max_team = self
                .teams
                .values()
                .max_by_key(|t| (t.members.len(), std::cmp::Reverse(t.id)))
                .map(|t| (t.id, t.members.len()));
            let min_team = self
                .teams
                .values()
                .min_by_key(|t| (t.members.len(), t.id))
                .map(|t| (t.id, t.members.len()));

            let (Some((max_id, max_len)), Some((min_id, min_len))) = (max_team, min_team) else {
                break;
            };
            if max_id == min_id
                || max_len.saturating_sub(min_len) <= 1
                || min_len >= self.max_team_members
            {
                break;
            }

            let moved_player = {
                let src = self.teams.get_mut(&max_id).expect("max_id exists");
                // Prefer moving a non-leader member when multiple members exist.
                let pos = src
                    .members
                    .iter()
                    .rposition(|p| Some(*p) != src.leader)
                    .unwrap_or_else(|| src.members.len() - 1);
                let p = src.members.remove(pos);
                if src.leader == Some(p) {
                    src.leader = src.members.first().copied();
                }
                p
            };

            let dst = self.teams.get_mut(&min_id).expect("min_id exists");
            dst.members.push(moved_player);
            if dst.leader.is_none() {
                dst.leader = Some(moved_player);
            }
            self.player_team.insert(moved_player, min_id);
            moves += 1;
        }
        moves
    }

    /// Remove empty teams (`members.is_empty()`).
    pub fn cleanup_empty_teams(&mut self) -> usize {
        let before = self.teams.len();
        self.teams.retain(|_, t| !t.members.is_empty());
        before - self.teams.len()
    }

    /// Lookup a player's current [`TeamId`].
    #[must_use]
    pub fn team_of(&self, player: PlayerId) -> Option<TeamId> {
        self.player_team.get(&player).copied()
    }

    fn remove_player_internal(&mut self, player: PlayerId) -> bool {
        let Some(tid) = self.player_team.remove(&player) else {
            return false;
        };
        if let Some(info) = self.teams.get_mut(&tid) {
            info.members.retain(|&m| m != player);
            if info.leader == Some(player) {
                info.leader = info.members.first().copied();
            }
        }
        true
    }
}

/// Scoring mode (`E_ScoringType`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ScoringType {
    #[default]
    Aggregate,
    WinBased,
}

/// Result returned by [`ScoreManager::check_winner`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ScoreWinner {
    Team { team: TeamId, score: i64 },
    Player { player: PlayerId, score: i64 },
}

/// Authoritative MST `AC_GS_ScoreManager` tracking player & team scores, multipliers, and win target.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Resource)]
pub struct ScoreManager {
    pub score_multiplier: f32,
    pub winning_score: Option<i64>,
    pub scoring_type: ScoringType,
    pub player_scores: BTreeMap<PlayerId, i64>,
    pub team_scores: BTreeMap<TeamId, i64>,
}

impl Default for ScoreManager {
    fn default() -> Self {
        Self {
            score_multiplier: 1.0,
            winning_score: None,
            scoring_type: ScoringType::Aggregate,
            player_scores: BTreeMap::new(),
            team_scores: BTreeMap::new(),
        }
    }
}

impl ScoreManager {
    fn scale_delta(&self, delta: i64) -> i64 {
        let mult = if self.score_multiplier.is_finite() {
            f64::from(self.score_multiplier)
        } else {
            1.0
        };
        ((delta as f64) * mult).round() as i64
    }

    /// Add `delta * score_multiplier` points to `player` and return the updated total.
    pub fn add_player_score(&mut self, player: PlayerId, delta: i64) -> i64 {
        let scaled = self.scale_delta(delta);
        let entry = self.player_scores.entry(player).or_insert(0);
        *entry = entry.saturating_add(scaled);
        *entry
    }

    /// Add `delta * score_multiplier` points to `team` and return the updated total.
    pub fn add_team_score(&mut self, team: TeamId, delta: i64) -> i64 {
        let scaled = self.scale_delta(delta);
        let entry = self.team_scores.entry(team).or_insert(0);
        *entry = entry.saturating_add(scaled);
        *entry
    }

    /// Return the first unique team or player that has reached `winning_score`, if any.
    #[must_use]
    pub fn check_winner(&self) -> Option<ScoreWinner> {
        let target = self.winning_score?;

        if let Some((&best_team, &best_score)) = self
            .team_scores
            .iter()
            .max_by_key(|(id, score)| (**score, std::cmp::Reverse(*id)))
            && best_score >= target
        {
            let tied = self
                .team_scores
                .values()
                .filter(|&&s| s == best_score)
                .count()
                > 1;
            if !tied {
                return Some(ScoreWinner::Team {
                    team: best_team,
                    score: best_score,
                });
            }
        }

        if let Some((&best_player, &best_score)) = self
            .player_scores
            .iter()
            .max_by_key(|(id, score)| (**score, std::cmp::Reverse(*id)))
            && best_score >= target
        {
            let tied = self
                .player_scores
                .values()
                .filter(|&&s| s == best_score)
                .count()
                > 1;
            if !tied {
                return Some(ScoreWinner::Player {
                    player: best_player,
                    score: best_score,
                });
            }
        }

        None
    }
}

// ============================================================================
// 3. 5-Channel ChatSystem + Slash Commands & Persistent GuildManager
// ============================================================================

/// All `5` MST `ChatSystem` message channels.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum ChatChannel {
    Global,
    Local { radius_m: f32 },
    Team(TeamId),
    Guild(GuildId),
    Whisper(PlayerId),
}

/// Persisted/delivered chat message payload (`F_Chat_Message`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatMessage {
    pub seq: u64,
    pub sender: PlayerId,
    pub sender_name: String,
    pub channel: ChatChannel,
    pub body: String,
    pub tick: SimTick,
}

/// Typed slash command parsed from chat input.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum SlashCommand {
    Kick { target: String },
    Ban { target: String },
    Save { slot: Option<u32> },
    Time { seconds: f32 },
    Weather { kind: WeatherKind },
    Teleport { position: Vec3 },
    Give { item_row: String, quantity: u32 },
}

impl SlashCommand {
    /// Parse one of the 7 MST admin/utility slash commands:
    /// `/kick`, `/ban`, `/save`, `/time`, `/weather`, `/tp`, `/give`.
    pub fn parse(raw: &str) -> Result<Self, MstError> {
        let trimmed = raw.trim();
        if !trimmed.starts_with('/') {
            return Err(MstError::RuleViolation(
                "slash command must start with '/'".to_string(),
            ));
        }
        let mut parts = trimmed.split_whitespace();
        let cmd = parts.next().unwrap_or_default().to_ascii_lowercase();
        let args: Vec<&str> = parts.collect();

        match cmd.as_str() {
            "/kick" => {
                if args.is_empty() {
                    return Err(MstError::RuleViolation("usage: /kick <player>".to_string()));
                }
                Ok(Self::Kick {
                    target: args.join(" "),
                })
            }
            "/ban" => {
                if args.is_empty() {
                    return Err(MstError::RuleViolation("usage: /ban <player>".to_string()));
                }
                Ok(Self::Ban {
                    target: args.join(" "),
                })
            }
            "/save" => match args.as_slice() {
                [] => Ok(Self::Save { slot: None }),
                [slot_str] => {
                    let slot = slot_str.parse::<u32>().map_err(|_| {
                        MstError::RuleViolation(format!("invalid save slot '{slot_str}'"))
                    })?;
                    Ok(Self::Save { slot: Some(slot) })
                }
                _ => Err(MstError::RuleViolation("usage: /save [slot]".to_string())),
            },
            "/time" => {
                let [secs_str] = args.as_slice() else {
                    return Err(MstError::RuleViolation("usage: /time <secs>".to_string()));
                };
                let seconds = secs_str.parse::<f32>().map_err(|_| {
                    MstError::RuleViolation(format!("invalid time seconds '{secs_str}'"))
                })?;
                if !seconds.is_finite() || seconds < 0.0 {
                    return Err(MstError::RuleViolation(
                        "/time seconds must be finite and >= 0".to_string(),
                    ));
                }
                Ok(Self::Time { seconds })
            }
            "/weather" => {
                if args.is_empty() {
                    return Err(MstError::RuleViolation(
                        "usage: /weather <kind>".to_string(),
                    ));
                }
                let raw_kind = args.join(" ");
                let kind = WeatherKind::parse(&raw_kind).ok_or(MstError::UnknownId {
                    kind: "weather",
                    key: raw_kind,
                })?;
                Ok(Self::Weather { kind })
            }
            "/tp" => {
                let [xs, ys, zs] = args.as_slice() else {
                    return Err(MstError::RuleViolation(
                        "usage: /tp <x> <y> <z>".to_string(),
                    ));
                };
                let x = xs.parse::<f32>().map_err(|_| {
                    MstError::RuleViolation(format!("invalid /tp x coordinate '{xs}'"))
                })?;
                let y = ys.parse::<f32>().map_err(|_| {
                    MstError::RuleViolation(format!("invalid /tp y coordinate '{ys}'"))
                })?;
                let z = zs.parse::<f32>().map_err(|_| {
                    MstError::RuleViolation(format!("invalid /tp z coordinate '{zs}'"))
                })?;
                if !x.is_finite() || !y.is_finite() || !z.is_finite() {
                    return Err(MstError::RuleViolation(
                        "/tp coordinates must be finite".to_string(),
                    ));
                }
                Ok(Self::Teleport {
                    position: Vec3::new(x, y, z),
                })
            }
            "/give" => {
                let [item_row, qty_str] = args.as_slice() else {
                    return Err(MstError::RuleViolation(
                        "usage: /give <item_row> <qty>".to_string(),
                    ));
                };
                let quantity = qty_str.parse::<u32>().map_err(|_| {
                    MstError::RuleViolation(format!("invalid /give quantity '{qty_str}'"))
                })?;
                if quantity == 0 {
                    return Err(MstError::RuleViolation(
                        "/give quantity must be >= 1".to_string(),
                    ));
                }
                Ok(Self::Give {
                    item_row: (*item_row).to_string(),
                    quantity,
                })
            }
            _ => Err(MstError::UnknownId {
                kind: "slash_command",
                key: cmd,
            }),
        }
    }
}

/// Typed command action returned when chat input begins with `'/'`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SlashCommandAction {
    pub issuer: PlayerId,
    pub issuer_name: String,
    pub command: SlashCommand,
    pub tick: SimTick,
}

/// One recipient delivery envelope produced by [`ChatSystem::submit_message`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DeliveredChatMessage {
    pub recipient: PlayerId,
    pub message: ChatMessage,
}

/// Result of submitting a chat line or slash command into [`ChatSystem`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum ChatSubmitOutcome {
    Delivered(Vec<DeliveredChatMessage>),
    Command(SlashCommandAction),
}

/// Snapshot of a participant's scoping metadata for channel delivery.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChatParticipant {
    pub id: PlayerId,
    pub connected: bool,
    pub position: Vec3,
    pub team: Option<TeamId>,
    pub guild: Option<GuildId>,
}

/// Authoritative 5-channel `ChatSystem` with mute/ignore lists, rate-limiting, and slash commands.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Resource)]
pub struct ChatSystem {
    pub next_seq: u64,
    pub max_message_len: usize,
    pub rate_limit_max_messages: usize,
    pub rate_limit_window_ticks: u64,
    pub history_cap: usize,
    pub muted_by_player: BTreeMap<PlayerId, BTreeSet<PlayerId>>,
    pub recent_sends: BTreeMap<PlayerId, VecDeque<SimTick>>,
    pub history: VecDeque<ChatMessage>,
}

impl Default for ChatSystem {
    fn default() -> Self {
        Self {
            next_seq: 1,
            max_message_len: DEFAULT_CHAT_MAX_LEN,
            rate_limit_max_messages: DEFAULT_CHAT_RATE_LIMIT_MAX,
            rate_limit_window_ticks: DEFAULT_CHAT_RATE_LIMIT_WINDOW_TICKS,
            history_cap: DEFAULT_CHAT_HISTORY_CAP,
            muted_by_player: BTreeMap::new(),
            recent_sends: BTreeMap::new(),
            history: VecDeque::new(),
        }
    }
}

impl ChatSystem {
    /// Add `target` to `listener`'s personal mute/ignore list.
    pub fn mute_player(&mut self, listener: PlayerId, target: PlayerId) {
        self.muted_by_player
            .entry(listener)
            .or_default()
            .insert(target);
    }

    /// Remove `target` from `listener`'s personal mute/ignore list.
    pub fn unmute_player(&mut self, listener: PlayerId, target: PlayerId) {
        if let Some(set) = self.muted_by_player.get_mut(&listener) {
            set.remove(&target);
        }
    }

    /// Check whether `listener` currently ignores messages from `sender`.
    #[must_use]
    pub fn is_muted(&self, listener: PlayerId, sender: PlayerId) -> bool {
        self.muted_by_player
            .get(&listener)
            .is_some_and(|set| set.contains(&sender))
    }

    /// Submit a chat message or slash command (`/...`), enforcing scoping, mute lists,
    /// message length, and the sliding-window rate limiter.
    pub fn submit_message(
        &mut self,
        sender: PlayerId,
        sender_name: impl Into<String>,
        channel: ChatChannel,
        body: &str,
        tick: SimTick,
        participants: &[ChatParticipant],
    ) -> Result<ChatSubmitOutcome, MstError> {
        let sender_ctx = participants
            .iter()
            .find(|p| p.id == sender && p.connected)
            .copied()
            .ok_or_else(|| {
                MstError::Unauthorized(format!("sender {:?} is not connected", sender))
            })?;

        let trimmed = body.trim();
        if trimmed.is_empty() {
            return Err(MstError::RuleViolation(
                "chat message cannot be empty".to_string(),
            ));
        }
        if trimmed.len() > self.max_message_len {
            return Err(MstError::RuleViolation(format!(
                "chat message exceeds {} bytes",
                self.max_message_len
            )));
        }

        let sender_name = sender_name.into();
        if trimmed.starts_with('/') {
            let command = SlashCommand::parse(trimmed)?;
            return Ok(ChatSubmitOutcome::Command(SlashCommandAction {
                issuer: sender,
                issuer_name: sender_name,
                command,
                tick,
            }));
        }

        // Enforce channel membership / validity before recording rate-limit or sequence.
        match channel {
            ChatChannel::Local { radius_m } => {
                if !radius_m.is_finite() || radius_m < 0.0 {
                    return Err(MstError::RuleViolation(
                        "local chat radius_m must be finite and >= 0".to_string(),
                    ));
                }
            }
            ChatChannel::Team(team_id) => {
                if sender_ctx.team != Some(team_id) {
                    return Err(MstError::Unauthorized(format!(
                        "sender {:?} is not in team {:?}",
                        sender, team_id
                    )));
                }
            }
            ChatChannel::Guild(guild_id) => {
                if sender_ctx.guild != Some(guild_id) {
                    return Err(MstError::Unauthorized(format!(
                        "sender {:?} is not in guild {:?}",
                        sender, guild_id
                    )));
                }
            }
            ChatChannel::Whisper(target_id) => {
                if !participants.iter().any(|p| p.id == target_id && p.connected) {
                    return Err(MstError::UnknownId {
                        kind: "whisper_target",
                        key: target_id.0.to_string(),
                    });
                }
            }
            ChatChannel::Global => {}
        }

        // Sliding-window rate limit check.
        if self.rate_limit_max_messages > 0 {
            let window = self.rate_limit_window_ticks;
            let queue = self.recent_sends.entry(sender).or_default();
            while let Some(&oldest) = queue.front() {
                if tick.0.saturating_sub(oldest.0) >= window {
                    queue.pop_front();
                } else {
                    break;
                }
            }
            if queue.len() >= self.rate_limit_max_messages {
                return Err(MstError::RuleViolation(
                    "chat rate limit exceeded".to_string(),
                ));
            }
            queue.push_back(tick);
        }

        let seq = self.next_seq;
        self.next_seq = self.next_seq.saturating_add(1);
        let msg = ChatMessage {
            seq,
            sender,
            sender_name,
            channel,
            body: trimmed.to_string(),
            tick,
        };

        if self.history_cap > 0 {
            while self.history.len() >= self.history_cap {
                self.history.pop_front();
            }
            self.history.push_back(msg.clone());
        }

        let mut deliveries = Vec::new();
        for p in participants {
            if !p.connected || self.is_muted(p.id, sender) {
                continue;
            }
            let in_scope = match channel {
                ChatChannel::Global => true,
                ChatChannel::Local { radius_m } => {
                    sender_ctx.position.distance_squared(p.position) <= radius_m * radius_m
                }
                ChatChannel::Team(team_id) => p.team == Some(team_id),
                ChatChannel::Guild(guild_id) => p.guild == Some(guild_id),
                ChatChannel::Whisper(target_id) => p.id == target_id,
            };
            if in_scope {
                deliveries.push(DeliveredChatMessage {
                    recipient: p.id,
                    message: msg.clone(),
                });
            }
        }

        Ok(ChatSubmitOutcome::Delivered(deliveries))
    }
}

/// Persistent guild membership rank (`AC_PC_Guild_Abstract`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum GuildRank {
    #[default]
    Member,
    Officer,
    Owner,
}

/// Persistent guild instance (`F_Guild_Instance`).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Guild {
    pub id: GuildId,
    pub name: String,
    pub motd: String,
    pub members: BTreeMap<PlayerId, GuildRank>,
    pub pending_invites: Vec<PlayerId>,
    pub shared_markers: Vec<(String, Vec3)>,
}

/// Persistent guild registry (`AC_PC_Guild_Abstract`), explicitly decoupled from
/// `BP_Buildable_Cabinet` (`20.0 m` builder spheres) and `BP_Buildable_Lock_Keypad`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Resource)]
pub struct GuildManager {
    pub guilds: BTreeMap<GuildId, Guild>,
    pub player_guild: BTreeMap<PlayerId, GuildId>,
    pub next_guild_id: u32,
}

impl GuildManager {
    /// Create a new guild with `owner` at [`GuildRank::Owner`].
    pub fn create_guild(
        &mut self,
        owner: PlayerId,
        name: impl Into<String>,
        motd: impl Into<String>,
    ) -> Result<GuildId, MstError> {
        if !owner.is_valid() {
            return Err(MstError::RuleViolation(
                "invalid owner PlayerId".to_string(),
            ));
        }
        if self.player_guild.contains_key(&owner) {
            return Err(MstError::RuleViolation(format!(
                "player {:?} already belongs to a guild",
                owner
            )));
        }
        let name = name.into();
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(MstError::RuleViolation(
                "guild name cannot be empty".to_string(),
            ));
        }
        if self
            .guilds
            .values()
            .any(|g| g.name.eq_ignore_ascii_case(trimmed))
        {
            return Err(MstError::RuleViolation(format!(
                "guild name '{trimmed}' already exists"
            )));
        }

        let id = GuildId(self.next_guild_id.max(1));
        self.next_guild_id = id.0.saturating_add(1);
        let mut members = BTreeMap::new();
        members.insert(owner, GuildRank::Owner);
        self.guilds.insert(
            id,
            Guild {
                id,
                name: trimmed.to_string(),
                motd: motd.into(),
                members,
                pending_invites: Vec::new(),
                shared_markers: Vec::new(),
            },
        );
        self.player_guild.insert(owner, id);
        Ok(id)
    }

    /// Disband a guild (`Owner`-only).
    pub fn disband_guild(&mut self, actor: PlayerId, guild_id: GuildId) -> Result<(), MstError> {
        let guild = self
            .guilds
            .get(&guild_id)
            .ok_or_else(|| MstError::UnknownId {
                kind: "guild",
                key: guild_id.0.to_string(),
            })?;
        if guild.members.get(&actor) != Some(&GuildRank::Owner) {
            return Err(MstError::Unauthorized(
                "only the guild Owner can disband the guild".to_string(),
            ));
        }
        let removed = self.guilds.remove(&guild_id).expect("guild exists");
        for member in removed.members.keys() {
            self.player_guild.remove(member);
        }
        Ok(())
    }

    /// Invite `target` into `guild_id` (`Owner` or `Officer`).
    pub fn invite_player(
        &mut self,
        actor: PlayerId,
        guild_id: GuildId,
        target: PlayerId,
    ) -> Result<(), MstError> {
        if !target.is_valid() {
            return Err(MstError::RuleViolation(
                "invalid target PlayerId".to_string(),
            ));
        }
        let guild = self
            .guilds
            .get_mut(&guild_id)
            .ok_or_else(|| MstError::UnknownId {
                kind: "guild",
                key: guild_id.0.to_string(),
            })?;
        let actor_rank = guild.members.get(&actor).copied().ok_or_else(|| {
            MstError::Unauthorized("inviter is not a member of this guild".to_string())
        })?;
        if actor_rank < GuildRank::Officer {
            return Err(MstError::Unauthorized(
                "only Officers or the Owner can invite players".to_string(),
            ));
        }
        if guild.members.contains_key(&target) || self.player_guild.contains_key(&target) {
            return Err(MstError::RuleViolation(format!(
                "player {:?} already belongs to a guild",
                target
            )));
        }
        if !guild.pending_invites.contains(&target) {
            guild.pending_invites.push(target);
        }
        Ok(())
    }

    /// Accept a pending invitation to `guild_id`.
    pub fn accept_invite(&mut self, target: PlayerId, guild_id: GuildId) -> Result<(), MstError> {
        if self.player_guild.contains_key(&target) {
            return Err(MstError::RuleViolation(format!(
                "player {:?} already belongs to a guild",
                target
            )));
        }
        let guild = self
            .guilds
            .get_mut(&guild_id)
            .ok_or_else(|| MstError::UnknownId {
                kind: "guild",
                key: guild_id.0.to_string(),
            })?;
        let Some(pos) = guild.pending_invites.iter().position(|&p| p == target) else {
            return Err(MstError::RuleViolation(format!(
                "player {:?} has no pending invite to guild {:?}",
                target, guild_id
            )));
        };
        guild.pending_invites.remove(pos);
        guild.members.insert(target, GuildRank::Member);
        self.player_guild.insert(target, guild_id);
        Ok(())
    }

    /// Decline a pending invitation to `guild_id`.
    pub fn decline_invite(&mut self, target: PlayerId, guild_id: GuildId) -> Result<(), MstError> {
        let guild = self
            .guilds
            .get_mut(&guild_id)
            .ok_or_else(|| MstError::UnknownId {
                kind: "guild",
                key: guild_id.0.to_string(),
            })?;
        guild.pending_invites.retain(|&p| p != target);
        Ok(())
    }

    /// Leave the caller's guild (disbands if sole member; requires transferring ownership first if other members remain).
    pub fn leave_guild(&mut self, player: PlayerId) -> Result<(), MstError> {
        let guild_id = self.player_guild.get(&player).copied().ok_or_else(|| {
            MstError::RuleViolation(format!("player {:?} is not in a guild", player))
        })?;
        let guild = self.guilds.get_mut(&guild_id).expect("guild exists");
        if guild.members.get(&player) == Some(&GuildRank::Owner) {
            if guild.members.len() > 1 {
                return Err(MstError::RuleViolation(
                    "guild Owner must transfer ownership before leaving".to_string(),
                ));
            }
            self.guilds.remove(&guild_id);
            self.player_guild.remove(&player);
            return Ok(());
        }
        guild.members.remove(&player);
        self.player_guild.remove(&player);
        Ok(())
    }

    /// Kick `target` from `guild_id` (requires `actor` rank strictly higher than `target` and `>= Officer`).
    pub fn kick_member(
        &mut self,
        actor: PlayerId,
        guild_id: GuildId,
        target: PlayerId,
    ) -> Result<(), MstError> {
        let guild = self
            .guilds
            .get_mut(&guild_id)
            .ok_or_else(|| MstError::UnknownId {
                kind: "guild",
                key: guild_id.0.to_string(),
            })?;
        let actor_rank = guild
            .members
            .get(&actor)
            .copied()
            .ok_or_else(|| MstError::Unauthorized("actor is not in guild".to_string()))?;
        let target_rank = guild.members.get(&target).copied().ok_or_else(|| {
            MstError::UnknownId {
                kind: "guild_member",
                key: target.0.to_string(),
            }
        })?;
        if actor_rank < GuildRank::Officer || actor_rank <= target_rank {
            return Err(MstError::Unauthorized(format!(
                "rank {:?} cannot kick {:?}",
                actor_rank, target_rank
            )));
        }
        guild.members.remove(&target);
        self.player_guild.remove(&target);
        Ok(())
    }

    /// Promote or demote a guild member between `Member` and `Officer` (`Owner`-only).
    pub fn set_rank(
        &mut self,
        actor: PlayerId,
        guild_id: GuildId,
        target: PlayerId,
        new_rank: GuildRank,
    ) -> Result<(), MstError> {
        if new_rank == GuildRank::Owner {
            return Err(MstError::RuleViolation(
                "use transfer_ownership to assign Owner rank".to_string(),
            ));
        }
        let guild = self
            .guilds
            .get_mut(&guild_id)
            .ok_or_else(|| MstError::UnknownId {
                kind: "guild",
                key: guild_id.0.to_string(),
            })?;
        if guild.members.get(&actor) != Some(&GuildRank::Owner) {
            return Err(MstError::Unauthorized(
                "only the guild Owner can change ranks".to_string(),
            ));
        }
        if actor == target {
            return Err(MstError::RuleViolation(
                "Owner cannot demote themselves without transferring ownership".to_string(),
            ));
        }
        let rank_slot = guild.members.get_mut(&target).ok_or_else(|| {
            MstError::UnknownId {
                kind: "guild_member",
                key: target.0.to_string(),
            }
        })?;
        *rank_slot = new_rank;
        Ok(())
    }

    /// Transfer `Owner` rank to an existing guild member (`Owner`-only).
    pub fn transfer_ownership(
        &mut self,
        actor: PlayerId,
        guild_id: GuildId,
        new_owner: PlayerId,
    ) -> Result<(), MstError> {
        let guild = self
            .guilds
            .get_mut(&guild_id)
            .ok_or_else(|| MstError::UnknownId {
                kind: "guild",
                key: guild_id.0.to_string(),
            })?;
        if guild.members.get(&actor) != Some(&GuildRank::Owner) {
            return Err(MstError::Unauthorized(
                "only the current Owner can transfer ownership".to_string(),
            ));
        }
        if !guild.members.contains_key(&new_owner) {
            return Err(MstError::UnknownId {
                kind: "guild_member",
                key: new_owner.0.to_string(),
            });
        }
        if actor != new_owner {
            guild.members.insert(actor, GuildRank::Officer);
            guild.members.insert(new_owner, GuildRank::Owner);
        }
        Ok(())
    }

    /// Update guild Message of the Day (`Owner` or `Officer`).
    pub fn set_motd(
        &mut self,
        actor: PlayerId,
        guild_id: GuildId,
        motd: impl Into<String>,
    ) -> Result<(), MstError> {
        let guild = self
            .guilds
            .get_mut(&guild_id)
            .ok_or_else(|| MstError::UnknownId {
                kind: "guild",
                key: guild_id.0.to_string(),
            })?;
        let rank = guild
            .members
            .get(&actor)
            .copied()
            .ok_or_else(|| MstError::Unauthorized("actor is not in guild".to_string()))?;
        if rank < GuildRank::Officer {
            return Err(MstError::Unauthorized(
                "only Officers or the Owner can update the MOTD".to_string(),
            ));
        }
        guild.motd = motd.into();
        Ok(())
    }

    /// Add or update a shared guild world marker (`Owner`, `Officer`, or `Member`).
    pub fn add_shared_marker(
        &mut self,
        actor: PlayerId,
        guild_id: GuildId,
        label: impl Into<String>,
        pos: Vec3,
    ) -> Result<(), MstError> {
        let guild = self
            .guilds
            .get_mut(&guild_id)
            .ok_or_else(|| MstError::UnknownId {
                kind: "guild",
                key: guild_id.0.to_string(),
            })?;
        if !guild.members.contains_key(&actor) {
            return Err(MstError::Unauthorized(
                "only guild members can add shared markers".to_string(),
            ));
        }
        let label = label.into();
        if label.trim().is_empty() {
            return Err(MstError::RuleViolation(
                "marker label cannot be empty".to_string(),
            ));
        }
        if let Some((_, existing_pos)) = guild
            .shared_markers
            .iter_mut()
            .find(|(l, _)| l.eq_ignore_ascii_case(&label))
        {
            *existing_pos = pos;
        } else {
            guild.shared_markers.push((label, pos));
        }
        Ok(())
    }

    /// Remove a shared guild marker by label (`Owner` or `Officer`).
    pub fn remove_shared_marker(
        &mut self,
        actor: PlayerId,
        guild_id: GuildId,
        label: &str,
    ) -> Result<bool, MstError> {
        let guild = self
            .guilds
            .get_mut(&guild_id)
            .ok_or_else(|| MstError::UnknownId {
                kind: "guild",
                key: guild_id.0.to_string(),
            })?;
        let rank = guild
            .members
            .get(&actor)
            .copied()
            .ok_or_else(|| MstError::Unauthorized("actor is not in guild".to_string()))?;
        if rank < GuildRank::Officer {
            return Err(MstError::Unauthorized(
                "only Officers or the Owner can remove shared markers".to_string(),
            ));
        }
        let before = guild.shared_markers.len();
        guild
            .shared_markers
            .retain(|(l, _)| !l.eq_ignore_ascii_case(label));
        Ok(guild.shared_markers.len() < before)
    }

    /// Lookup a player's current [`GuildId`].
    #[must_use]
    pub fn guild_of(&self, player: PlayerId) -> Option<GuildId> {
        self.player_guild.get(&player).copied()
    }
}

// ============================================================================
// 4. Vendor Trade Engine (DT_VendorTradeLists, 15 Vendors)
// ============================================================================

#[derive(Clone, Copy, Debug)]
struct ItemPriceMeta {
    buy_price: u32,
    sell_price: u32,
    is_sellable: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct CategoryTradeSettings {
    min_restock: Option<u32>,
    max_restock: Option<u32>,
    max_stock: Option<u32>,
    spawn_chance: Option<f32>,
}

static ITEM_PRICE_CACHE: OnceLock<HashMap<String, ItemPriceMeta>> = OnceLock::new();
static VENDOR_CATEGORY_SETTINGS_CACHE: OnceLock<HashMap<(String, String), CategoryTradeSettings>> =
    OnceLock::new();

fn item_price_cache() -> &'static HashMap<String, ItemPriceMeta> {
    ITEM_PRICE_CACHE.get_or_init(|| {
        let mut map = HashMap::new();
        let Ok(root) = serde_json::from_str::<HashMap<String, Value>>(ITEMS_JSON) else {
            return map;
        };
        for (row_name, row) in root {
            let Some(sel) = row.get("Sellable_Attributes") else {
                map.insert(
                    row_name,
                    ItemPriceMeta {
                        buy_price: 0,
                        sell_price: 0,
                        is_sellable: false,
                    },
                );
                continue;
            };
            let is_sellable = sel
                .get("IsSellable")
                .and_then(Value::as_bool)
                .unwrap_or(true);
            let buy_price = sel
                .get("BaseBuyPrice")
                .and_then(|b| b.get("Amount"))
                .and_then(Value::as_u64)
                .map_or(1, |v| v as u32);
            let sell_price = sel
                .get("BaseSellPrice")
                .and_then(|b| b.get("Amount"))
                .and_then(Value::as_u64)
                .map_or(1, |v| v as u32);
            map.insert(
                row_name,
                ItemPriceMeta {
                    buy_price,
                    sell_price,
                    is_sellable,
                },
            );
        }
        map
    })
}

fn vendor_category_settings_cache() -> &'static HashMap<(String, String), CategoryTradeSettings> {
    VENDOR_CATEGORY_SETTINGS_CACHE.get_or_init(|| {
        let mut map = HashMap::new();
        let Ok(root) = serde_json::from_str::<Value>(LOOT_AND_VENDORS_JSON) else {
            return map;
        };
        let Some(vendors) = root.get("vendor_lists").and_then(Value::as_object) else {
            return map;
        };
        for (vendor_row, obj) in vendors {
            let Some(arr) = obj
                .get("SellEverythinginthefollowingcategories")
                .and_then(Value::as_array)
            else {
                continue;
            };
            for entry in arr {
                let Some(cat) = entry.get("Categorytoinclude").and_then(Value::as_str) else {
                    continue;
                };
                let details = entry.get("TradingDetailsettingsforcategory");
                let cfg = CategoryTradeSettings {
                    min_restock: details
                        .and_then(|d| d.get("MinimalAmounttorestock"))
                        .and_then(Value::as_u64)
                        .map(|v| v as u32),
                    max_restock: details
                        .and_then(|d| d.get("MaximumAmounttorestock"))
                        .and_then(Value::as_u64)
                        .map(|v| v as u32),
                    max_stock: details
                        .and_then(|d| d.get("MaximumStock"))
                        .and_then(Value::as_u64)
                        .map(|v| v as u32),
                    spawn_chance: details
                        .and_then(|d| {
                            d.get("Chanceofspawinginvendorinventory")
                                .or_else(|| d.get("Chanceofspawninginvendorinventory"))
                        })
                        .and_then(Value::as_f64)
                        .map(|v| v as f32),
                };
                map.insert((vendor_row.clone(), cat.to_ascii_lowercase()), cfg);
            }
        }
        map
    })
}

fn is_item_tradeable(def: &ItemDef) -> bool {
    if matches!(def.row_name.as_str(), "Coins" | "Empty" | "Fists" | "Unarmed") {
        return false;
    }
    if let Some(meta) = item_price_cache().get(&def.row_name) {
        return meta.is_sellable;
    }
    true
}

/// Effective unit buy price (player pays vendor) for `def`.
#[must_use]
pub fn item_buy_price(def: &ItemDef) -> u32 {
    if def.buy_value > 2 || def.sell_value > 1 {
        return def.buy_value.max(1);
    }
    item_price_cache()
        .get(&def.row_name)
        .map_or(def.buy_value, |m| m.buy_price)
        .max(1)
}

/// Effective unit sell price (vendor pays player) for `def`.
#[must_use]
pub fn item_sell_price(def: &ItemDef) -> u32 {
    if def.sell_value > 1 {
        return def.sell_value.max(1);
    }
    item_price_cache()
        .get(&def.row_name)
        .map_or(def.sell_value, |m| m.sell_price)
        .max(1)
}

/// Stock entry for a single item offered/accepted by a [`VendorInstance`].
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct VendorStockEntry {
    pub item: ItemId,
    pub current_stock: u32,
    pub max_stock: u32,
    pub min_restock: u32,
    pub max_restock: u32,
    pub spawn_chance: f32,
}

/// Summary receipt returned by [`VendorInstance::buy_from_vendor`] and [`VendorInstance::sell_to_vendor`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TradeReceipt {
    pub item: ItemId,
    pub quantity: u32,
    pub unit_price: u32,
    pub total_coins: u32,
}

/// Stateful vendor stocked from `MstRegistry::vendor_lists` (`15` `DT_VendorTradeLists` rows).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, Component)]
pub struct VendorInstance {
    pub vendor_id: VendorId,
    pub row_name: String,
    pub coins: u32,
    pub max_coins: u32,
    pub stock: BTreeMap<ItemId, VendorStockEntry>,
    pub include_categories: Vec<String>,
    pub exclude_categories: Vec<String>,
    pub rng: DeterministicRng,
}

impl VendorInstance {
    /// Construct and stock a [`VendorInstance`] from a [`VendorId`] in `registry`.
    pub fn stocked(
        vendor_id: VendorId,
        registry: &MstRegistry,
        seed: u64,
    ) -> Result<Self, MstError> {
        let list = registry
            .vendor_lists
            .get(vendor_id.as_usize())
            .ok_or_else(|| MstError::UnknownId {
                kind: "vendor",
                key: vendor_id.0.to_string(),
            })?;
        Ok(Self::from_list_def(list, registry, seed))
    }

    /// Construct and stock a [`VendorInstance`] by `DT_VendorTradeLists` row name (e.g. `"Blacksmith"`).
    pub fn stocked_by_name(
        row_name: &str,
        registry: &MstRegistry,
        seed: u64,
    ) -> Result<Self, MstError> {
        let &vid = registry
            .vendor_by_row
            .get(row_name)
            .ok_or_else(|| MstError::UnknownId {
                kind: "vendor",
                key: row_name.to_string(),
            })?;
        Self::stocked(vid, registry, seed)
    }

    fn from_list_def(list: &VendorListDef, registry: &MstRegistry, seed: u64) -> Self {
        let mut rng = DeterministicRng::new(seed);
        let mut stock: BTreeMap<ItemId, VendorStockEntry> = BTreeMap::new();
        let cat_settings = vendor_category_settings_cache();
        let coins_id = registry.item_id("Coins");

        // 1. Expand included categories while filtering out excluded categories.
        if !list.include_categories.is_empty() {
            for def in &registry.items {
                if !is_item_tradeable(def) {
                    continue;
                }
                if list.exclude_categories.iter().any(|ex| {
                    def.categories
                        .iter()
                        .any(|dc| dc.eq_ignore_ascii_case(ex))
                }) {
                    continue;
                }
                let matched_cat = list.include_categories.iter().find(|inc| {
                    def.categories
                        .iter()
                        .any(|dc| dc.eq_ignore_ascii_case(inc))
                });
                let Some(inc_cat) = matched_cat else {
                    continue;
                };

                let detail = cat_settings
                    .get(&(list.row_name.clone(), inc_cat.to_ascii_lowercase()))
                    .copied()
                    .unwrap_or_default();

                let default_max_restock = if def.stackable { 10 } else { 3 };
                let default_max_stock = if def.stackable { 20 } else { 5 };

                let mut max_restock = detail.max_restock.unwrap_or(default_max_restock);
                let min_restock = detail.min_restock.unwrap_or(1).min(max_restock.max(1));
                max_restock = max_restock.max(min_restock);
                let max_stock = detail
                    .max_stock
                    .unwrap_or_else(|| max_restock.max(default_max_stock))
                    .max(max_restock);
                let spawn_chance = detail.spawn_chance.unwrap_or(1.0).clamp(0.0, 1.0);

                let current_stock = if rng.next_f32() <= spawn_chance {
                    rng.range_u32_inclusive(min_restock, max_restock)
                        .min(max_stock)
                } else {
                    0
                };

                stock.insert(
                    def.id,
                    VendorStockEntry {
                        item: def.id,
                        current_stock,
                        max_stock,
                        min_restock,
                        max_restock,
                        spawn_chance,
                    },
                );
            }
        }

        // 2. Apply explicit DefaultForSaleListperitem overrides (and vendor coin pool).
        let mut coins = 0_u32;
        let mut max_coins = 750_u32;
        for entry in &list.for_sale {
            if Some(entry.item) == coins_id || entry.item_row == "Coins" {
                max_coins = entry.max_stock.max(entry.max_restock).max(1);
                coins = rng
                    .range_u32_inclusive(entry.min_restock, entry.max_restock)
                    .min(max_coins);
                continue;
            }
            let Some(def) = registry.item(entry.item) else {
                continue;
            };
            if !is_item_tradeable(def) {
                continue;
            }
            if list.exclude_categories.iter().any(|ex| {
                def.categories
                    .iter()
                    .any(|dc| dc.eq_ignore_ascii_case(ex))
            }) {
                continue;
            }

            let max_stock = entry.max_stock.max(entry.max_restock).max(1);
            let min_restock = entry.min_restock.min(entry.max_restock);
            let current_stock = if rng.next_f32() <= entry.spawn_chance {
                rng.range_u32_inclusive(min_restock, entry.max_restock)
                    .min(max_stock)
            } else {
                0
            };

            stock.insert(
                entry.item,
                VendorStockEntry {
                    item: entry.item,
                    current_stock,
                    max_stock,
                    min_restock,
                    max_restock: entry.max_restock.max(min_restock),
                    spawn_chance: entry.spawn_chance,
                },
            );
        }

        Self {
            vendor_id: list.id,
            row_name: list.row_name.clone(),
            coins,
            max_coins,
            stock,
            include_categories: list.include_categories.clone(),
            exclude_categories: list.exclude_categories.clone(),
            rng,
        }
    }

    /// Check whether `def` passes this vendor's `include_categories` / `exclude_categories`
    /// and explicit stock rules.
    #[must_use]
    pub fn accepts_item(&self, def: &ItemDef) -> bool {
        if !is_item_tradeable(def) {
            return false;
        }
        if self
            .exclude_categories
            .iter()
            .any(|ex| def.categories.iter().any(|dc| dc.eq_ignore_ascii_case(ex)))
        {
            return false;
        }
        if self.stock.contains_key(&def.id) {
            return true;
        }
        !self.include_categories.is_empty()
            && self
                .include_categories
                .iter()
                .any(|inc| def.categories.iter().any(|dc| dc.eq_ignore_ascii_case(inc)))
    }

    /// Restock vendor inventory and coin reserve deterministically up to configured `max_stock`.
    pub fn restock(&mut self) {
        if self.coins < self.max_coins {
            let add = self.rng.range_u32_inclusive(50, self.max_coins);
            self.coins = self.coins.saturating_add(add).min(self.max_coins);
        }
        for entry in self.stock.values_mut() {
            if entry.current_stock >= entry.max_stock {
                continue;
            }
            if self.rng.next_f32() <= entry.spawn_chance {
                let add = self
                    .rng
                    .range_u32_inclusive(entry.min_restock, entry.max_restock);
                entry.current_stock = entry
                    .current_stock
                    .saturating_add(add)
                    .min(entry.max_stock);
            }
        }
    }

    /// Buy `qty` units of `item_id` from this vendor using `coins_id` from `player_inv`.
    /// Atomic: rolls back `player_inv` if coins are insufficient or jigsaw backpack lacks space.
    pub fn buy_from_vendor(
        &mut self,
        player_inv: &mut JigsawContainer,
        coins_id: ItemId,
        item_id: ItemId,
        qty: u32,
        registry: &MstRegistry,
    ) -> Result<TradeReceipt, MstError> {
        if qty == 0 {
            return Err(MstError::RuleViolation(
                "buy quantity must be >= 1".to_string(),
            ));
        }
        if item_id == coins_id {
            return Err(MstError::RuleViolation(
                "cannot buy currency item with itself".to_string(),
            ));
        }
        if registry.item(coins_id).is_none() {
            return Err(MstError::UnknownId {
                kind: "item",
                key: coins_id.0.to_string(),
            });
        }
        let def = registry.item(item_id).ok_or_else(|| MstError::UnknownId {
            kind: "item",
            key: item_id.0.to_string(),
        })?;
        if !self.accepts_item(def) {
            return Err(MstError::RuleViolation(format!(
                "vendor '{}' does not trade '{}'",
                self.row_name, def.row_name
            )));
        }

        let available = self
            .stock
            .get(&item_id)
            .map_or(0, |entry| entry.current_stock);
        if available < qty {
            return Err(MstError::RuleViolation(format!(
                "vendor '{}' has insufficient stock of '{}': requested {qty}, available {available}",
                self.row_name, def.row_name
            )));
        }

        let unit_price = item_buy_price(def);
        let total_cost = unit_price
            .checked_mul(qty)
            .ok_or_else(|| MstError::RuleViolation("trade total coins overflow".to_string()))?;

        let player_coins = player_inv.count_item(coins_id);
        if player_coins < total_cost {
            return Err(MstError::RuleViolation(format!(
                "insufficient player coins: need {total_cost}, have {player_coins}"
            )));
        }

        let inv_snapshot = player_inv.clone();
        player_inv.remove_item_qty(coins_id, total_cost)?;
        if let Err(err) = player_inv.add_item_auto(item_id, qty, QualityTier::Bronze, registry) {
            *player_inv = inv_snapshot;
            return Err(err);
        }

        let stock_entry = self.stock.get_mut(&item_id).expect("stock verified");
        stock_entry.current_stock -= qty;
        self.coins = self.coins.saturating_add(total_cost);

        Ok(TradeReceipt {
            item: item_id,
            quantity: qty,
            unit_price,
            total_coins: total_cost,
        })
    }

    /// Sell `qty` units of `item_id` from `player_inv` to this vendor for `coins_id`.
    /// Enforces `include_categories`/`exclude_categories`, `max_stock`, and vendor `coins`.
    pub fn sell_to_vendor(
        &mut self,
        player_inv: &mut JigsawContainer,
        coins_id: ItemId,
        item_id: ItemId,
        qty: u32,
        registry: &MstRegistry,
    ) -> Result<TradeReceipt, MstError> {
        if qty == 0 {
            return Err(MstError::RuleViolation(
                "sell quantity must be >= 1".to_string(),
            ));
        }
        if item_id == coins_id {
            return Err(MstError::RuleViolation(
                "cannot sell currency item for itself".to_string(),
            ));
        }
        if registry.item(coins_id).is_none() {
            return Err(MstError::UnknownId {
                kind: "item",
                key: coins_id.0.to_string(),
            });
        }
        let def = registry.item(item_id).ok_or_else(|| MstError::UnknownId {
            kind: "item",
            key: item_id.0.to_string(),
        })?;
        if !self.accepts_item(def) {
            return Err(MstError::RuleViolation(format!(
                "vendor '{}' does not accept '{}'",
                self.row_name, def.row_name
            )));
        }

        if let Some(entry) = self.stock.get(&item_id)
            && entry
                .current_stock
                .checked_add(qty)
                .is_none_or(|next| next > entry.max_stock)
        {
            return Err(MstError::RuleViolation(format!(
                "vendor '{}' stock limit reached for '{}' ({}/{})",
                self.row_name, def.row_name, entry.current_stock, entry.max_stock
            )));
        }

        let unit_price = item_sell_price(def);
        let total_payout = unit_price
            .checked_mul(qty)
            .ok_or_else(|| MstError::RuleViolation("trade total payout overflow".to_string()))?;

        if self.coins < total_payout {
            return Err(MstError::RuleViolation(format!(
                "vendor '{}' has insufficient coins: need {total_payout}, have {}",
                self.row_name, self.coins
            )));
        }
        let player_qty = player_inv.count_item(item_id);
        if player_qty < qty {
            return Err(MstError::RuleViolation(format!(
                "player lacks '{}' to sell: requested {qty}, available {player_qty}",
                def.row_name
            )));
        }

        let inv_snapshot = player_inv.clone();
        player_inv.remove_item_qty(item_id, qty)?;
        if let Err(err) =
            player_inv.add_item_auto(coins_id, total_payout, QualityTier::Bronze, registry)
        {
            *player_inv = inv_snapshot;
            return Err(err);
        }

        self.coins -= total_payout;
        let max_default = if def.stackable { 20 } else { 5 };
        let entry = self.stock.entry(item_id).or_insert(VendorStockEntry {
            item: item_id,
            current_stock: 0,
            max_stock: max_default,
            min_restock: 1,
            max_restock: if def.stackable { 10 } else { 3 },
            spawn_chance: 1.0,
        });
        entry.current_stock += qty;

        Ok(TradeReceipt {
            item: item_id,
            quantity: qty,
            unit_price,
            total_coins: total_payout,
        })
    }
}

// ============================================================================
// 5. Comprehensive Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn reg() -> MstRegistry {
        MstRegistry::builtin().expect("builtin registry")
    }

    #[test]
    fn omf_session_browser_filters_all_15_keys_and_providers() {
        assert_eq!(OmfKey::ALL.len(), 15);

        let mut dir = LocalSessionDirectory::default();
        assert_eq!(dir.provider_kind(), OnlineProviderKind::Local);

        let mut s1 = SessionSettings::default();
        assert_eq!(s1.max_players, 10);
        s1.session_name = "Nordic Island".to_string();
        s1.region = Region::Europe;
        s1.lan_match = false;
        s1.no_lobby_game = true;
        s1.endless_playlist_mode = true;
        s1.allow_voice_chat = true;

        let id1 = dir
            .create_session(SessionCreateRequest {
                host_id: PlayerId(1),
                host_name: "Astrid".to_string(),
                settings: s1,
                map_name: "HyperDevEdition_CoreIslands".to_string(),
                game_type: "GameType.Survival".to_string(),
                games_count: 3,
                host_playlist_index: 2,
                current_game_index: 1,
                in_game: false,
                ping_ms: 28,
            })
            .unwrap();

        let s2 = SessionSettings {
            session_name: "Arena Lan".to_string(),
            password: "secret".to_string(),
            region: Region::NorthAmerica,
            lan_match: true,
            allow_join_in_progress: false,
            allow_voice_chat: false,
            ..Default::default()
        };

        let id2 = dir
            .create_session(SessionCreateRequest {
                host_id: PlayerId(2),
                host_name: "Bram".to_string(),
                settings: s2,
                map_name: "OMF_Game".to_string(),
                game_type: "GameType.Team Deathmatch".to_string(),
                games_count: 1,
                host_playlist_index: 0,
                current_game_index: 0,
                in_game: true,
                ping_ms: 8,
            })
            .unwrap();

        // Filter across all 15 OmfKey attributes on session 1
        let full_filter = SessionBrowserFilter::default()
            .with_omf_key(OmfKey::Type, "GameType.Survival")
            .with_omf_key(OmfKey::GamesCount, "3")
            .with_omf_key(OmfKey::LanMatch, "false")
            .with_omf_key(OmfKey::Map, "HyperDevEdition_CoreIslands")
            .with_omf_key(OmfKey::NoLobbyGame, "true")
            .with_omf_key(OmfKey::EndlessPlaylistMode, "true")
            .with_omf_key(OmfKey::VoiceChat, "true")
            .with_omf_key(OmfKey::SessionName, "Nordic Island")
            .with_omf_key(OmfKey::Password, "")
            .with_omf_key(OmfKey::Region, "Europe")
            .with_omf_key(OmfKey::HostPlaylistIndex, "2")
            .with_omf_key(OmfKey::CurrentGameIndex, "1")
            .with_omf_key(OmfKey::Host, "Astrid")
            .with_omf_key(OmfKey::InGame, "false")
            .with_omf_key(OmfKey::CurrentPlayers, "1");
        let res = dir.find_sessions(&full_filter).unwrap();
        assert_eq!(res.len(), 1);
        assert_eq!(res[0].session_id, id1);
        assert!(!res[0].is_private);
        assert!(res[0].can_be_joined);

        // Password + Join-In-Progress enforcement
        assert!(dir.join_session(id2, PlayerId(3), None).is_err());
        assert!(dir.join_session(id2, PlayerId(3), Some("secret")).is_err());
        let joined = dir.join_session(id1, PlayerId(3), None).unwrap();
        assert_eq!(joined.current_players, 2);

        // Destroy session
        dir.destroy_session(id2).unwrap();
        assert_eq!(dir.find_sessions(&SessionBrowserFilter::default()).unwrap().len(), 1);

        // Verify provider adapters (SteamSockets, EOS, LAN)
        let mut steam = SteamSocketsSessionProvider::default();
        assert_eq!(steam.provider_kind(), OnlineProviderKind::SteamSockets);
        let sid = steam.create_session(SessionCreateRequest::default()).unwrap();
        assert_eq!(steam.find_sessions(&SessionBrowserFilter::default()).unwrap().len(), 1);
        steam.destroy_session(sid).unwrap();

        let mut eos = EosSessionProvider::default();
        assert_eq!(eos.provider_kind(), OnlineProviderKind::Eos);
        assert!(eos.create_session(SessionCreateRequest::default()).is_ok());

        let mut lan = LanSessionProvider::default();
        assert_eq!(lan.provider_kind(), OnlineProviderKind::Lan);
        let _lid = lan.create_session(SessionCreateRequest::default()).unwrap();
        let lan_list = lan.find_sessions(&SessionBrowserFilter::default()).unwrap();
        assert_eq!(lan_list.len(), 1);
    }

    #[test]
    fn session_manager_countdown_pause_playlist_wrap_and_survival_defaults() {
        let mut bad = SurvivalGameModeDefaults {
            day_night_cycle_speed: 0.1,
            ..Default::default()
        };
        assert!(bad.validate().is_err());
        bad.day_night_cycle_speed = 1.0;
        bad.respawn_delay_s = 700.0;
        assert!(bad.validate().is_err());

        let defaults = SurvivalGameModeDefaults::default();
        assert_eq!(defaults.day_night_cycle_speed, 1.0);
        assert_eq!(defaults.respawn_delay_s, 10.0);
        assert_eq!(defaults.join_spawn_delay_s, 2.0);
        assert!(defaults.validate().is_ok());

        let settings = SessionSettings {
            endless_playlist_mode: true,
            no_lobby_game: true,
            ..Default::default()
        };

        let playlist = vec![
            PlaylistEntry::new("Map_Alpha", "GameType.Survival", 5.0),
            PlaylistEntry::new("Map_Beta", "GameType.Arena", 5.0),
        ];

        let mut sm = SessionManager::new(settings, defaults, playlist).unwrap();
        sm.start_waiting_countdown(None).unwrap();
        assert_eq!(sm.state, SessionState::WaitingForStart);
        assert_eq!(sm.waiting_remaining_s, 10.0);

        // Tick 100 x 0.1 s = 10.0 s countdown completion
        let mut tick_count = 0;
        for _ in 0..100 {
            let evs = sm.tick(0.1);
            tick_count += evs
                .iter()
                .filter(|e| matches!(e, SessionEvent::CountdownTick { .. }))
                .count();
        }
        assert_eq!(tick_count, 100);
        assert_eq!(sm.state, SessionState::Active);

        // Pause & Resume
        sm.pause().unwrap();
        assert_eq!(sm.state, SessionState::Paused);
        sm.resume().unwrap();
        assert_eq!(sm.state, SessionState::Active);

        // Round duration expires -> RoundEnded -> 0.2 s delay -> Map_Beta
        let end_evs = sm.tick(5.0);
        assert!(end_evs.contains(&SessionEvent::RoundEnded));
        assert_eq!(sm.state, SessionState::RoundEnded);
        let trans_evs = sm.tick(0.2);
        assert!(trans_evs.iter().any(|e| matches!(
            e,
            SessionEvent::TransitionedToGame { index: 1, .. }
        )));
        assert_eq!(sm.current_game_index, 1);
        assert_eq!(sm.state, SessionState::Active);

        // Endless playlist wraps back to index 0 after Map_Beta finishes
        sm.tick(5.0);
        sm.tick(0.2);
        assert_eq!(sm.current_game_index, 0);

        // End session explicitly + GlobalSave JSON round-trip
        sm.end_session();
        assert_eq!(sm.state, SessionState::Finished);
        let json = serde_json::to_string(&sm).unwrap();
        let restored: SessionManager = serde_json::from_str(&json).unwrap();
        assert_eq!(sm, restored);
    }

    #[test]
    fn player_team_and_score_managers_enforce_rules() {
        let host = PlayerId(1);
        let p2 = PlayerId(2);
        let p3 = PlayerId(3);
        let p4 = PlayerId(4);

        let mut pm = PlayerManager::default();
        pm.join_player(host, "Host", SimTick(0)).unwrap();
        pm.join_player(p2, "Alice", SimTick(0)).unwrap();
        pm.join_player(p3, "Bob", SimTick(0)).unwrap();
        pm.join_player(p4, "Carol", SimTick(0)).unwrap();

        // Non-host kick/ban/freeze rejected
        assert!(pm.kick_player(p2, p3).is_err());
        assert!(pm.ban_player(p2, p3).is_err());
        assert!(pm.freeze_player(p2, p3, true).is_err());

        // Host freeze & freeze_all
        pm.freeze_player(host, p2, true).unwrap();
        assert!(pm.players[&p2].frozen);
        pm.freeze_all_players(host, false).unwrap();
        assert!(!pm.players[&p2].frozen);

        // Kick allows rejoin; Ban blocks rejoin
        pm.kick_player(host, p2).unwrap();
        assert!(pm.kicked_players.contains(&p2));
        assert!(!pm.players[&p2].connected);
        pm.join_player(p2, "Alice", SimTick(10)).unwrap();
        assert!(pm.players[&p2].connected);

        pm.ban_player(host, p4).unwrap();
        assert!(pm.banned_players.contains(&p4));
        assert!(pm.join_player(p4, "Carol", SimTick(11)).is_err());

        // AFK tracking
        pm.record_input(host, SimTick(100)).unwrap();
        let afk = pm.tick_afk(SimTick(200), 120);
        assert_eq!(afk, vec![p2, p3]);
        assert!(!pm.players[&host].afk);

        // TeamManager: max_teams=2, max_members=6, max_balance_diff=2, remove_on_leave=true
        let mut tm = TeamManager::default();
        assert_eq!(
            (tm.max_teams, tm.max_team_members, tm.max_balance_diff, tm.remove_on_leave),
            (2, 6, 2, true)
        );
        let red = tm.create_team("Red", Some(host)).unwrap();
        let blue = tm.create_team("Blue", None).unwrap();
        assert!(tm.create_team("Green", None).is_err());

        // Invite + accept
        tm.invite_player(red, host, p2).unwrap();
        tm.accept_invite(red, p2).unwrap();
        // Adding a 3rd to Red when Blue has 0 would exceed max_balance_diff=2 (3 - 0 > 2)
        tm.invite_player(red, host, p3).unwrap();
        assert!(tm.accept_invite(red, p3).is_err());

        // Auto-balance places p3 on Blue (smallest team)
        assert_eq!(tm.assign_player_auto_balance(p3).unwrap(), blue);

        // Balance teams equalizes Red(2) vs Blue(1) -> already diff 1; test kick & rebalance
        tm.kick_member(host, red, p2).unwrap();
        assert_eq!(tm.team_of(p2), None);
        tm.on_player_leave(p3);
        assert_eq!(tm.team_of(p3), None);

        // Re-populate imbalance and test balance_teams
        let p5 = PlayerId(5);
        let p6 = PlayerId(6);
        tm.max_balance_diff = 6;
        tm.invite_player(red, host, p2).unwrap();
        tm.accept_invite(red, p2).unwrap();
        tm.invite_player(red, host, p5).unwrap();
        tm.accept_invite(red, p5).unwrap();
        tm.invite_player(red, host, p6).unwrap();
        tm.accept_invite(red, p6).unwrap();
        assert_eq!(tm.teams[&red].members.len(), 4);
        assert_eq!(tm.teams[&blue].members.len(), 0);
        let moved = tm.balance_teams();
        assert_eq!(moved, 2);
        assert_eq!(tm.teams[&red].members.len(), 2);
        assert_eq!(tm.teams[&blue].members.len(), 2);

        // ScoreManager
        let mut sm = ScoreManager {
            score_multiplier: 2.0,
            winning_score: Some(20),
            ..Default::default()
        };
        assert_eq!(sm.add_player_score(host, 5), 10);
        assert_eq!(sm.check_winner(), None);
        assert_eq!(sm.add_team_score(red, 10), 20);
        assert_eq!(
            sm.check_winner(),
            Some(ScoreWinner::Team {
                team: red,
                score: 20
            })
        );
    }

    #[test]
    fn chat_5_channels_mute_rate_limit_all_7_slash_commands_and_guilds() {
        let mut guilds = GuildManager::default();
        let g1 = guilds.create_guild(PlayerId(1), "Ironclad", "Welcome!").unwrap();
        guilds.invite_player(PlayerId(1), g1, PlayerId(2)).unwrap();
        guilds.accept_invite(PlayerId(2), g1).unwrap();
        guilds
            .set_rank(PlayerId(1), g1, PlayerId(2), GuildRank::Officer)
            .unwrap();
        guilds
            .set_motd(PlayerId(2), g1, "Defend the north wall")
            .unwrap();
        guilds
            .add_shared_marker(PlayerId(2), g1, "Base", Vec3::new(10.0, 20.0, 0.0))
            .unwrap();
        assert_eq!(guilds.guilds[&g1].shared_markers.len(), 1);
        guilds
            .transfer_ownership(PlayerId(1), g1, PlayerId(2))
            .unwrap();
        assert_eq!(guilds.guilds[&g1].members[&PlayerId(2)], GuildRank::Owner);
        assert_eq!(guilds.guilds[&g1].members[&PlayerId(1)], GuildRank::Officer);

        // Guild kick & marker removal
        guilds.invite_player(PlayerId(2), g1, PlayerId(3)).unwrap();
        guilds.accept_invite(PlayerId(3), g1).unwrap();
        guilds.kick_member(PlayerId(1), g1, PlayerId(3)).unwrap();
        assert_eq!(guilds.guild_of(PlayerId(3)), None);
        const { assert!(GUILD_DECOUPLED_FROM_TOOL_CABINETS); }

        let participants = vec![
            ChatParticipant {
                id: PlayerId(1),
                connected: true,
                position: Vec3::ZERO,
                team: Some(TeamId(1)),
                guild: Some(g1),
            },
            ChatParticipant {
                id: PlayerId(2),
                connected: true,
                position: Vec3::new(5.0, 0.0, 0.0),
                team: Some(TeamId(1)),
                guild: Some(g1),
            },
            ChatParticipant {
                id: PlayerId(3),
                connected: true,
                position: Vec3::new(100.0, 0.0, 0.0),
                team: Some(TeamId(2)),
                guild: None,
            },
        ];

        let mut chat = ChatSystem::default();
        // 1. Global
        let out = chat
            .submit_message(
                PlayerId(1),
                "Alice",
                ChatChannel::Global,
                "Hello world",
                SimTick(1),
                &participants,
            )
            .unwrap();
        let ChatSubmitOutcome::Delivered(d) = out else {
            panic!("expected delivered");
        };
        assert_eq!(d.len(), 3);

        // 2. Local (radius 10 m excludes Player 3 at x=100)
        let ChatSubmitOutcome::Delivered(d) = chat
            .submit_message(
                PlayerId(1),
                "Alice",
                ChatChannel::Local { radius_m: 10.0 },
                "Nearby?",
                SimTick(2),
                &participants,
            )
            .unwrap()
        else {
            panic!("expected delivered");
        };
        assert_eq!(
            d.iter().map(|m| m.recipient).collect::<Vec<_>>(),
            vec![PlayerId(1), PlayerId(2)]
        );

        // 3. Team
        let ChatSubmitOutcome::Delivered(d) = chat
            .submit_message(
                PlayerId(1),
                "Alice",
                ChatChannel::Team(TeamId(1)),
                "Push mid",
                SimTick(3),
                &participants,
            )
            .unwrap()
        else {
            panic!("expected delivered");
        };
        assert_eq!(d.len(), 2);
        assert!(
            chat.submit_message(
                PlayerId(3),
                "Bob",
                ChatChannel::Team(TeamId(1)),
                "Spy",
                SimTick(3),
                &participants
            )
            .is_err()
        );

        // 4. Guild + Mute filtering
        chat.mute_player(PlayerId(2), PlayerId(1));
        let ChatSubmitOutcome::Delivered(d) = chat
            .submit_message(
                PlayerId(1),
                "Alice",
                ChatChannel::Guild(g1),
                "Guild rally",
                SimTick(4),
                &participants,
            )
            .unwrap()
        else {
            panic!("expected delivered");
        };
        assert_eq!(
            d.iter().map(|m| m.recipient).collect::<Vec<_>>(),
            vec![PlayerId(1)]
        );
        chat.unmute_player(PlayerId(2), PlayerId(1));

        // 5. Whisper
        let ChatSubmitOutcome::Delivered(d) = chat
            .submit_message(
                PlayerId(1),
                "Alice",
                ChatChannel::Whisper(PlayerId(2)),
                "Psst",
                SimTick(5),
                &participants,
            )
            .unwrap()
        else {
            panic!("expected delivered");
        };
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].recipient, PlayerId(2));

        // Rate limit on 6th normal message within 300 ticks
        assert!(
            chat.submit_message(
                PlayerId(1),
                "Alice",
                ChatChannel::Global,
                "Spam!",
                SimTick(6),
                &participants,
            )
            .is_err()
        );

        // All 7 slash commands parse cleanly into typed SlashCommandAction
        let expected = [
            (
                "/kick Bob",
                SlashCommand::Kick {
                    target: "Bob".to_string(),
                },
            ),
            (
                "/ban TrollUser",
                SlashCommand::Ban {
                    target: "TrollUser".to_string(),
                },
            ),
            ("/save 2", SlashCommand::Save { slot: Some(2) }),
            ("/time 180", SlashCommand::Time { seconds: 180.0 }),
            (
                "/weather Storm",
                SlashCommand::Weather {
                    kind: WeatherKind::Storm,
                },
            ),
            (
                "/tp 12.5 -4.0 30.0",
                SlashCommand::Teleport {
                    position: Vec3::new(12.5, -4.0, 30.0),
                },
            ),
            (
                "/give Iron_Ingot 10",
                SlashCommand::Give {
                    item_row: "Iron_Ingot".to_string(),
                    quantity: 10,
                },
            ),
        ];
        for (raw, want) in expected {
            let outcome = chat
                .submit_message(
                    PlayerId(1),
                    "Alice",
                    ChatChannel::Global,
                    raw,
                    SimTick(10),
                    &participants,
                )
                .unwrap();
            assert_eq!(
                outcome,
                ChatSubmitOutcome::Command(SlashCommandAction {
                    issuer: PlayerId(1),
                    issuer_name: "Alice".to_string(),
                    command: want,
                    tick: SimTick(10),
                })
            );
        }
        assert!(SlashCommand::parse("/save").is_ok());
        assert!(SlashCommand::parse("/unknown").is_err());

        // Serialization round-trip
        let json = serde_json::to_string(&(&chat, &guilds)).unwrap();
        let (_c2, _g2): (ChatSystem, GuildManager) = serde_json::from_str(&json).unwrap();
    }

    #[test]
    fn vendor_trade_engine_across_all_15_mst_vendors() {
        let r = reg();
        assert_eq!(r.vendor_lists.len(), 15);
        let coins = r.item_id("Coins").expect("Coins");

        // All 15 vendors stock cleanly
        for v in &r.vendor_lists {
            let inst = VendorInstance::stocked(v.id, &r, 12345).unwrap();
            assert!(
                !inst.stock.is_empty(),
                "vendor '{}' must stock at least one tradeable item",
                v.row_name
            );
        }

        // Blacksmith stocks Iron_Ingot & Weapons, excludes Food & Example items
        let mut blacksmith = VendorInstance::stocked_by_name("Blacksmith", &r, 77).unwrap();
        blacksmith.coins = 500; // deterministic reserve for test
        let ingot = r.item_id("Iron_Ingot").unwrap();
        let apple = r.item_id("Apple").unwrap();
        let example_coat = r.item_id("Body_DarkBlack_Feminine").unwrap();

        assert!(blacksmith.accepts_item(r.item(ingot).unwrap()));
        assert!(!blacksmith.accepts_item(r.item(apple).unwrap()));
        assert!(!blacksmith.accepts_item(r.item(example_coat).unwrap()));

        // Tanner excludes Example clothing while accepting real Clothing like Cowboy_Hat
        let tanner = VendorInstance::stocked_by_name("Tanner", &r, 77).unwrap();
        let cowboy_hat = r.item_id("Cowboy_Hat").unwrap();
        assert!(tanner.accepts_item(r.item(cowboy_hat).unwrap()));
        assert!(!tanner.accepts_item(r.item(example_coat).unwrap()));

        // Buy & sell round-trip conserves items and coins
        let mut bag = JigsawContainer::player_backpack_6x6();
        bag.add_item_auto(coins, 1000, QualityTier::Bronze, &r).unwrap();

        let ingot_stock_before = blacksmith.stock[&ingot].current_stock;
        assert!(ingot_stock_before >= 1);
        let buy_receipt = blacksmith
            .buy_from_vendor(&mut bag, coins, ingot, 1, &r)
            .unwrap();
        assert_eq!(buy_receipt.unit_price, 71);
        assert_eq!(bag.count_item(ingot), 1);
        assert_eq!(bag.count_item(coins), 1000 - 71);
        assert_eq!(blacksmith.coins, 500 + 71);
        assert_eq!(blacksmith.stock[&ingot].current_stock, ingot_stock_before - 1);

        // Over-stock buy rejected atomically
        let too_many = blacksmith.stock[&ingot].current_stock + 1;
        assert!(blacksmith.buy_from_vendor(&mut bag, coins, ingot, too_many, &r).is_err());
        assert_eq!(bag.count_item(coins), 1000 - 71);

        // Sell back Iron_Ingot (sell_price = 59)
        let sell_receipt = blacksmith
            .sell_to_vendor(&mut bag, coins, ingot, 1, &r)
            .unwrap();
        assert_eq!(sell_receipt.unit_price, 59);
        assert_eq!(bag.count_item(ingot), 0);
        assert_eq!(bag.count_item(coins), 1000 - 71 + 59);
        assert_eq!(blacksmith.coins, 500 + 71 - 59);
        assert_eq!(blacksmith.stock[&ingot].current_stock, ingot_stock_before);

        // Reject selling excluded category item (Apple) and Coins-for-Coins
        bag.add_item_auto(apple, 2, QualityTier::Bronze, &r).unwrap();
        assert!(blacksmith.sell_to_vendor(&mut bag, coins, apple, 1, &r).is_err());
        assert!(blacksmith.sell_to_vendor(&mut bag, coins, coins, 1, &r).is_err());

        // Enforce stock limits on sell_to_vendor
        let max_ingot = blacksmith.stock[&ingot].max_stock;
        let overflow_qty = max_ingot - blacksmith.stock[&ingot].current_stock + 1;
        bag.add_item_auto(ingot, overflow_qty, QualityTier::Bronze, &r)
            .unwrap();
        assert!(
            blacksmith
                .sell_to_vendor(&mut bag, coins, ingot, overflow_qty, &r)
                .is_err()
        );

        // GlobalSave serialization check
        let json = serde_json::to_string(&blacksmith).unwrap();
        let restored: VendorInstance = serde_json::from_str(&json).unwrap();
        assert_eq!(blacksmith, restored);
    }

    #[test]
    fn edge_cases_ecs_world_sync_rollback_ties_and_non_endless_playlist() {
        use bevy_ecs::world::World;

        let r = reg();
        let coins = r.item_id("Coins").unwrap();
        let log = r.item_id("Wooden_Log").unwrap();

        // 1. Verify bevy_ecs Resource + Component ergonomics
        let mut world = World::new();
        world.insert_resource(SessionManager::default());
        world.insert_resource(PlayerManager::default());
        world.insert_resource(TeamManager::default());
        world.insert_resource(ScoreManager::default());
        world.insert_resource(ChatSystem::default());
        world.insert_resource(GuildManager::default());
        let v_entity = world
            .spawn(VendorInstance::stocked_by_name("Woodcutter", &r, 5).unwrap())
            .id();
        assert!(world.get::<VendorInstance>(v_entity).is_some());

        // 2. Non-endless playlist finishes cleanly after final game
        let mut fin_sm = SessionManager::new(
            SessionSettings {
                endless_playlist_mode: false,
                no_lobby_game: true,
                ..Default::default()
            },
            SurvivalGameModeDefaults::default(),
            vec![PlaylistEntry::new("Map_1", "GameType.Survival", 2.0)],
        )
        .unwrap();
        fin_sm.start_session().unwrap();
        fin_sm.tick(2.0);
        let fin_events = fin_sm.tick(0.2);
        assert!(fin_events.contains(&SessionEvent::SessionFinished));
        assert_eq!(fin_sm.state, SessionState::Finished);

        // 3. Browser sync, sorting & leave_session
        let mut dir = LocalSessionDirectory::default();
        let sid = dir
            .create_session(fin_sm.to_create_request(PlayerId(1), "Host"))
            .unwrap();
        dir.join_session(sid, PlayerId(2), None).unwrap();
        dir.sync_from_manager(sid, &fin_sm, 2).unwrap();
        assert_eq!(dir.get(sid).unwrap().details.current_players, 2);
        dir.leave_session(sid, PlayerId(2)).unwrap();
        assert_eq!(dir.get(sid).unwrap().details.current_players, 1);

        // 4. ScoreManager tie -> None, Player winner when un-tied
        let mut scores = ScoreManager {
            winning_score: Some(10),
            ..Default::default()
        };
        scores.add_player_score(PlayerId(1), 10);
        scores.add_player_score(PlayerId(2), 10);
        assert_eq!(scores.check_winner(), None);
        scores.add_player_score(PlayerId(1), 5);
        assert_eq!(
            scores.check_winner(),
            Some(ScoreWinner::Player {
                player: PlayerId(1),
                score: 15
            })
        );

        // 5. Chat rate-limit window recovery
        let participants = vec![ChatParticipant {
            id: PlayerId(1),
            connected: true,
            position: Vec3::ZERO,
            team: None,
            guild: None,
        }];
        let mut chat = ChatSystem {
            rate_limit_max_messages: 2,
            rate_limit_window_ticks: 60,
            ..Default::default()
        };
        assert!(chat
            .submit_message(PlayerId(1), "A", ChatChannel::Global, "1", SimTick(10), &participants)
            .is_ok());
        assert!(chat
            .submit_message(PlayerId(1), "A", ChatChannel::Global, "2", SimTick(20), &participants)
            .is_ok());
        assert!(chat
            .submit_message(PlayerId(1), "A", ChatChannel::Global, "3", SimTick(30), &participants)
            .is_err());
        assert!(chat
            .submit_message(PlayerId(1), "A", ChatChannel::Global, "3", SimTick(70), &participants)
            .is_ok());

        // 6. Guild leave/transfer/disband lifecycle
        let mut gm = GuildManager::default();
        let gid = gm.create_guild(PlayerId(1), "Vanguard", "Hi").unwrap();
        gm.invite_player(PlayerId(1), gid, PlayerId(2)).unwrap();
        gm.decline_invite(PlayerId(2), gid).unwrap();
        gm.invite_player(PlayerId(1), gid, PlayerId(2)).unwrap();
        gm.accept_invite(PlayerId(2), gid).unwrap();
        assert!(gm.leave_guild(PlayerId(1)).is_err()); // Owner must transfer or disband
        gm.leave_guild(PlayerId(2)).unwrap();
        gm.leave_guild(PlayerId(1)).unwrap(); // Sole member disbands
        assert!(gm.guilds.is_empty());

        // 7. Vendor atomic rollback when player backpack lacks jigsaw grid space
        let mut tiny_bag = JigsawContainer {
            width: 1,
            height: 1,
            ..JigsawContainer::player_backpack_6x6()
        };
        tiny_bag.add_item_auto(coins, 500, QualityTier::Bronze, &r).unwrap();
        let mut woodcutter = VendorInstance::stocked_by_name("Woodcutter", &r, 5).unwrap();
        // Wooden_Log is 2x6 -> cannot fit in 1x1 tiny_bag; buy must fail & refund coins!
        assert!(woodcutter.buy_from_vendor(&mut tiny_bag, coins, log, 1, &r).is_err());
        assert_eq!(tiny_bag.count_item(coins), 500);
        assert_eq!(tiny_bag.count_item(log), 0);

        // Vendor insufficient coins rejection + restock
        woodcutter.coins = 0;
        let mut normal_bag = JigsawContainer::player_backpack_6x6();
        normal_bag.add_item_auto(log, 1, QualityTier::Bronze, &r).unwrap();
        assert!(woodcutter.sell_to_vendor(&mut normal_bag, coins, log, 1, &r).is_err());
        woodcutter.restock();
        assert!(woodcutter.coins >= 50);
    }
}
