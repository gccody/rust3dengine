//! Measures what spawning a prefab costs, split into its parts (reading and parsing the
//! file, expanding nested prefabs, copying the records into the world), on the Truck
//! Town vehicles. Run with
//! `cargo test --release -p ember-core --test prefab_spawn_cost -- --ignored --nocapture`.

use std::sync::Arc;
use std::time::Instant;

use ember_core::assets::FsAssetSource;
use ember_core::prefab::PrefabCache;
use ember_core::world::World;

const PREFABS: [&str; 3] = [
    "prefabs/van.prefab.ron",
    "prefabs/trailer_truck.prefab.ron",
    "prefabs/tow_truck.prefab.ron",
];

fn median(mut v: Vec<f64>) -> f64 {
    v.sort_by(f64::total_cmp);
    v[v.len() / 2]
}

#[test]
#[ignore = "performance measurement"]
#[allow(clippy::print_stdout)]
fn prefab_spawn_cost() {
    let root = concat!(env!("CARGO_MANIFEST_DIR"), "/../../projects/truck_town");
    let assets = Arc::new(FsAssetSource::new(root));
    for path in PREFABS {
        let (mut load, mut expand, mut first, mut again) = (vec![], vec![], vec![], vec![]);
        for _ in 0..50 {
            let mut cache = PrefabCache::new(assets.clone());
            let mut world = World::new();
            let t = Instant::now();
            cache.load(path).unwrap();
            load.push(t.elapsed().as_secs_f64() * 1e3);
            let t = Instant::now();
            cache.expand(path).unwrap();
            expand.push(t.elapsed().as_secs_f64() * 1e3);
            let t = Instant::now();
            cache
                .instantiate(&mut world, path, None, None, false)
                .unwrap();
            first.push(t.elapsed().as_secs_f64() * 1e3);
            let t = Instant::now();
            cache
                .instantiate(&mut world, path, None, None, false)
                .unwrap();
            again.push(t.elapsed().as_secs_f64() * 1e3);
        }
        println!(
            "{path}: load {:.3} ms, expand {:.3} ms, first copy {:.3} ms, next copy {:.3} ms",
            median(load),
            median(expand),
            median(first),
            median(again)
        );
    }
}
