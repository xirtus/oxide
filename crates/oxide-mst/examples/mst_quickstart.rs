// SPDX-License-Identifier: MPL-2.0
use std::time::Instant;

use bevy_math::Vec3;
use oxide_mst::building::PlacementQuery;
use oxide_mst::farming::PlotSize;
use oxide_mst::harvesting::IsmInstanceKey;
use oxide_mst::{MstClient, MstServer, MstWorld};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut server = MstServer::host_survival_island(42)?;
    let mut c1: MstClient = server.connect_client("Alice")?;
    let c2: MstClient = server.connect_client("Bob")?;

    let tree = IsmInstanceKey { mesh_group_id: 2, instance_index: 0 };
    server.world.chop_ism_tree(c1.player_id, tree, "Hatchet", 100.0)?;
    server.world.chop_ism_tree(c1.player_id, tree, "Hatchet", 100.0)?;
    server.world.place_and_build(c1.player_id, "Dummy_Foundation", PlacementQuery {
        direct_placement: true, ..PlacementQuery::at(Vec3::new(10.0, 0.0, 0.0))
    })?;
    let plot = server.world.place_farm_plot(c2.player_id, PlotSize::Small, Vec3::new(14.0, 0.0, 0.0), true)?;
    server.world.plant_and_tend_crop(c2.player_id, plot, 0, "Potato", true, true)?;
    let catch = server.world.cast_and_catch_fish(c2.player_id, "Lake")?;

    let t0 = Instant::now();
    for _ in 0..10_000 {
        server.tick_fixed();
    }
    let tps = 10_000.0 / t0.elapsed().as_secs_f64();
    c1.apply_server_delta(&server.poll_client_delta(c1.player_id));
    let sha = server.world.save_to_slot(0)?;
    let restored = MstWorld::from_save_envelope(server.world.save_manager().load_slot(0)?)?;
    assert_eq!(sha, restored.state_digest_sha256()?);
    println!("Caught {:?} | Entities synced: {} | TPS: {:.0} | SHA-256: {}", catch.item_row, c1.mirror.entities.len(), tps, &sha[..16]);
    Ok(())
}
