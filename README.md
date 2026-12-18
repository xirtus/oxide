# Oxide (`v0.1.0`)

**Pure-Rust modular gameplay & Hyper Multiplayer Survival Template (MST Pro) framework on `bevy_ecs 0.20.1` (`MPL-2.0`, `#![deny(unsafe_code)]`, zero GPU dependencies).**

Oxide is a standalone, engine-agnostic Rust gameplay & authoritative multiplayer simulation workspace designed to plug into any Rust game engine (**Foreplay**, Bevy, wgpu, dedicated Linux/macOS/Windows servers) so new projects start at AAA parity on frame 1.

---

## `oxide-mst` — Hyper Multiplayer Survival Template (`100%` Binary-REA Parity)

Built schema-first from a 100% binary UE 5.9 REA extraction of `HyperMultiplayerSurvivalT` (`10,001` assets, `0` decode errors — see [docs/HYPER_MST_SPEC.md](docs/HYPER_MST_SPEC.md)), embedding all **9 exact binary-decoded JSON catalogs** (`331` items, `177` recipes, `135` buildables + `26` SCS socket blueprints, `28` crops, `20` fishes, `4` fishing waters, `31` status effects, `8` loot lists, `15` vendor trade lists, `86` equipment, `10` ammo, `32` skills + `40` RichCurve keys):

| Module | What It Implements | Verified Tests |
|---|---|---:|
| `data` & `ids` | Interned `u32` IDs (zero runtime string `GameplayTag` lookups), `MstRegistry::builtin()`, `DeterministicRng`, `SimTick` (`60 Hz`) | `1/1` |
| `farming` | `28` crops (`120–300 s` grow, `30 s` regrow), `Small/Medium/Large` plots (`1/2/4` sockets), `+25` water/fert, `0.75×` fert speed boost, `3.398 m` sprinklers, `15 m` sky/UV lamp gate, sickness/cure (`15 s` decay), Bronze/Silver/Gold quality | `8/8` |
| `fishing` | `20` species × `4` waters (`Lake/Ocean/Pond/River`), cast bounce (`2–10 m`), `2 s` dry bobber destroy, `<= 5 s` bite, `300/100/50` tension minigame (`BFL_Fishing` acceleration formula, `5` behaviors), `15/20 m` school LOD, spear fishing | `6/6` |
| `weather` | `BP_Sun` `360 s` asymmetric day/night (`0.25–4.0×` speed), `6` weather states, rain watering (`2.5/5.0/s`), extinguishing uncovered fuel stations, ambient temp→vitals bands (`< -1/7/>28/35°C`) | `5/5` |
| `progression` | `32` skills, decoded `DA_SkillAttributeScalingDefault` & `DA_Attribute_Point_Value_Base` RichCurves, Unlock DAG with cycle validation, Databank discovery journal | `5/5` |
| `building` | `135` buildables, all `17` SCS snap tags (`26` blueprints), triangles/sloped/splines (`>= 2 m`), `-8 m` foundation air extensions (`ext + 1` cost), ghost feeding, `Dummy→Thatch→Wooden→Stone` (`125→8000` HP), `0.05 s` hammer repair, `0.75/1.0` refurbish, `20 m` Tool Cabinet & Keypad PIN (`"0000"`) decoupled from guilds | `6/6` |
| `harvesting` | `MeshToActorSwapSystem` atomic ISM delta log (`F_RepNotify_AddOrRemove_ISM`), `3` tree modes + `19/19` species loot maps, `7` ores with `0.7/0.4/0.1` staged drops (`Iron 500 HP`), `4/8` berry bushes, `8` foliage pickups, `PDA_Respawn` (`240 s`/`10 m`/`480 s` inactivity) | `8/8` |
| `production` | `E_Production_State` (`TurnedOn`/`TurnedOff`/`Idle`), `0.01 s` fuel combustion (`Coal 60s`, `Log 60s`, `Plank 35s`, `Stick 15s`), rain extinguish vs sheltered stations, `6`-slot queue across `177` recipes & `13` stations | `5/5` |
| `inventory` | `6×6` rotatable 2D jigsaw grid, `5` hotbar, `11` equipment + `8` attachments, `12/24/36` chests, `250` weight encumbrance, durability/repair, perishable food→`Spoiled_Meat` (`0.25×` Preserving Bin), `AC_Item_Allocator` (`480 s`/`600 s`) | `6/6` |
| `vitals` | Exact `0.25 s` MST vitals (Health, Stamina, Food, Hydration, Energy, Oxygen, Mana, Shield), all `31` status effects, fall damage (`> 13 m/s × 0.017`), bone crits (`Head 2.0`, `Neck 1.5`, `Calf 0.6`, `Foot 0.5`), swimming O2 | `3/3` |
| `abilities` | Multi-bar 4-stage casts (`Windup → Channeling → Active → Recovery`), `Single/Sphere/Cone/Beam/Summon` shapes, target lock, melee combo & `2.5 s` fists, ranged ammo/ADS/reload | `4/4` |
| `multiplayer` | OMF sessions (`E_OMF_Keys`, playlists, `DA_GameMode_Defaults_Survival`, Steam/EOS/LAN trait), Player/Team/Score Manager, 5-channel Chat + 7 slash commands, persistent Guilds, `15`-vendor trade engine | `6/6` |
| `replication` | `AC_Replication_SubSystem` cosmetic multicast bus (`MaxRPCPerNetUpdate = 10`), `AC_GS_ObjectPool`, `10/15/30/55/70 m` dormancy tiers, `35 m / 5 s` AI hibernation, `3 m` world-dialogue barks, `ActorIdentity` factions, dirty-bit `DeltaSnapshot` | `7/7` |
| `persistence` | `GlobalSaveManager` (`300 s × 5` rotating slots, `SuppressPlacedActorOnLoad` editor tombstones, canonical SHA-256 tamper-verified envelope), `LevelInstanceManager` (`0.25 s` unload retry) | `2/2` |
| `world` | 1-line `MstWorld::new_survival_island` / `MstServer` / `MstClient` on `bevy_ecs 0.20.1`, headless TPS benchmark & 4-player full E2E save/reload parity | `2/2` |

### Verified Performance & Verification (`--release`, Apple M5)
- **Tests:** **`74 / 74` PASS**, **`0` warnings** (`cargo test --workspace --release`)
- **Headless Simulation Throughput:** **`1,897,825 – 2,058,725 ticks/sec`** (`20,000` full `bevy_ecs` survival ticks with 4 active players, buildings, crops, fish schools, fuel station, weather & delta replication in `0.0105 s` — `~190×` above the `10,000 TPS` gate!)
- **4-Player E2E Save/Reload Parity:** Exact **SHA-256 digest match** across save/reload with editor tombstones preserved.

---

## 5-Line Plug-and-Play Quickstart

```toml
[dependencies]
oxide = { git = "https://github.com/xirtus/oxide", tag = "v0.1.0" }
```

```rust
use oxide::{MstClient, MstServer};
use oxide::mst::ids::SimTick;

let mut server = MstServer::host_survival_island(42)?;
let p1 = server.world_mut().join_player("Ranger")?;
let mut client = MstClient::new(p1);
server.world_mut().tick_fixed();
client.apply_server_delta(&server.poll_client_delta(p1));
let sha256 = server.world_mut().save_to_slot(0)?;
```

Run the standalone quickstart example:
```bash
cargo run --release -p oxide-mst --example mst_quickstart
cargo test --workspace --release
```

## License

Licensed under the **Mozilla Public License 2.0 (`MPL-2.0`)** — see [LICENSE](LICENSE).
