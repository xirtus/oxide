# 2026-12-18T03-04-00Z_oxide_mst_wave3b_persistence_world

- **Timestamp:** `2026-12-18T03:04:00Z`
- **Teacher:** `google/gemini-4-carbon` (`cot_access=summary`, `effort=high`)
- **Domain:** `rust-ecs-game-sim`
- **Verifier:** `PASS` via `cargo test --manifest-path /Users/xmacbookm5/Projects/deluxeSoftware/oxide/Cargo.toml --workspace --release -- --nocapture && cargo run --manifest-path /Users/xmacbookm5/Projects/deluxeSoftware/oxide/Cargo.toml --release -p oxide-mst --example mst_quickstart` (repaired=True)

## Task
Implement Wave 3B in oxide-mst (persistence.rs, world.rs, examples/mst_quickstart.rs, lib.rs re-exports), achieving >= 10,000 TPS headless and 4-player full lifecycle SHA-256 save/reload parity.

## Context
Repo: deluxeSoftware/oxide, crate: oxide-mst (bevy_ecs 0.20.1, Edition 2024, unsafe_code=deny)

## Trajectory
### Turn 1
**Reasoning Summary (CoT-Proxy):** Read all 14 existing oxide-mst modules and data catalogs first so every type, field, snap tag, recipe input, and jigsaw dimension matches 100%.
**Action:**
```
read_file & inspect JSON catalogs across oxide-mst/src and oxide-mst/data
```
**Observation:**
```
Verified all serialized subsystems use deterministic BTreeMap/BTreeSet, Dummy_Wall/Wooden_Door are snap_only=true requiring foundation/doorframe snap parents, and Wooden_Log occupies 2x6 jigsaw cells.
```

### Turn 2
**Reasoning Summary (CoT-Proxy):** Implement GlobalSaveManager (5 rotating slots, 300s auto-save, SHA-256 integrity, SuppressPlacedActorOnLoad tombstones) and LevelInstanceManager (0.25s unload retry) in persistence.rs, plus MstWorld, MstServer, and MstClient in world.rs and mst_quickstart.rs.
**Action:**
```
write_file(persistence.rs, world.rs, mst_quickstart.rs) && cargo test --workspace --release -- --nocapture
```
**Observation:**
```
72 passed, 2 failed: test 1 lacked Wooden_Plank for Cabinet_Wooden; test 2 exhausted 6x6 jigsaw space when holding 2x6 Wooden_Log alongside Iron_Ore + Coal_Ore.
```

### Turn 3
**Reasoning Summary (CoT-Proxy):** Fix test setup to respect real MST jigsaw packing (fuel Forge with startkit Wooden_Log before mining Iron+Coal), SCS snap hierarchy (Dummy_Foundation -> Dummy_Wall & Dummy_Wall_Doorframe -> Wooden_Door), and Cabinet authorization.
**Action:**
```
edit_file(world.rs) && cargo test --workspace --release -- --nocapture
```
**Observation:**
```
four_player_full_survival_lifecycle_save_reload_and_delta_parity passed, but mst_world_exceeds_10000_ticks_per_second_headless measured 2021.6 TPS (9.89s for 20,000 ticks) due to cloning MstRegistry 3x per tick.
```

### Turn 4
**Reasoning Summary (CoT-Proxy):** Eliminate all per-tick MstRegistry and AbilityCatalog clones in tick_fixed() via bevy_ecs World::resource_scope + struct split-borrowing and reusable scratch buffers.
**Action:**
```
edit_file(world.rs) && cargo test --workspace --release -- --nocapture && cargo run --release -p oxide-mst --example mst_quickstart
```
**Observation:**
```
Zero warnings; 74 passed, 0 failed in 0.09s; benchmark measured 1437831.7 TPS (20,000 ticks in 0.0139s); mst_quickstart measured 1724856 TPS with SHA-256 parity.
```

## Verifier Notes
Eliminating MstRegistry::clone() via World::resource_scope yielded a 711x speedup (2,021.6 TPS -> 1,437,831.7 TPS).
