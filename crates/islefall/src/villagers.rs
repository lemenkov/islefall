// SPDX-FileCopyrightText: 2026 Peter Lemenkov <lemenkov@gmail.com>
// SPDX-License-Identifier: Apache-2.0

//! Townsfolk: Nimbians strolling about each finished Temple, as the
//! original showed them. They are scenery drawn by the client alone, with
//! their own random numbers, and never touch the simulation, so they may
//! differ from one player's screen to another's.

use bevy::prelude::*;
use bevy::sprite::Anchor;
use islefall_sim::unit::Dir8;
use rand::{RngExt as _, SeedableRng};
use rand_pcg::Pcg32;

use crate::world::{ShapeLibrary, Z_STRUCTURE};
use crate::{
    GameData, ShapeSprite, Sim, animation_sequence, depth_z, spawn_animated, world_to_cell,
};

/// One Nimbian: the Temple (by structure id) he belongs to, where he is
/// going, and how long he still stands.
#[derive(Component)]
pub struct Villager {
    home: u32,
    target: Vec2,
    wait: f32,
    facing: Dir8,
}

/// Keep `per_temple` Nimbians about every finished Temple and walk them
/// from spot to spot on its island, standing a while between walks.
#[allow(clippy::too_many_arguments)]
pub fn villagers(
    mut commands: Commands,
    sim: Res<Sim>,
    data: Res<GameData>,
    time: Res<Time>,
    mut lib: ResMut<ShapeLibrary>,
    mut images: ResMut<Assets<Image>>,
    mut layouts: ResMut<Assets<TextureAtlasLayout>>,
    mut folk: Query<(
        Entity,
        &mut Villager,
        &mut Transform,
        &mut Sprite,
        &mut Anchor,
        &mut ShapeSprite,
    )>,
    mut rng: Local<Option<Pcg32>>,
    mut generation: Local<u64>,
) {
    let Some(cfg) = data.cfg.animation.villagers.as_ref() else {
        return;
    };
    let rng = rng.get_or_insert_with(|| Pcg32::seed_from_u64(0x4E49_4D42));
    // Another world: its structure ids mean other Temples.
    if *generation != sim.generation {
        *generation = sim.generation;
        for (e, ..) in &folk {
            commands.entity(e).despawn();
        }
        return;
    }
    let w = sim.world();
    let g = data.grid();
    let temples: Vec<(u32, Vec2)> = w
        .structures
        .iter()
        .filter(|s| s.is_temple && s.complete())
        .map(|s| {
            let (x, y) = s.centre().centre_px(g);
            (s.id, Vec2::new(x as f32, -(y as f32)))
        })
        .collect();
    // A spot a Nimbian may walk to: open ground of the Temple's own island,
    // reached in a straight line that crosses no building.
    let open = |from: Vec2, to: Vec2, home: Vec2| {
        let island = w.island_at(world_to_cell(home, g));
        island.is_some()
            && (1..=8).all(|k| {
                let c = world_to_cell(from.lerp(to, k as f32 / 8.0), g);
                w.island_at(c) == island && w.structure_at(c).is_none() && w.walk_cost(c).is_some()
            })
    };
    let mut count: std::collections::BTreeMap<u32, u32> = std::collections::BTreeMap::new();
    let dt = time.delta_secs();
    for (e, mut v, mut tf, mut sprite, mut anchor, mut shape) in &mut folk {
        let Some(&(_, home)) = temples.iter().find(|t| t.0 == v.home) else {
            commands.entity(e).despawn();
            continue;
        };
        *count.entry(v.home).or_default() += 1;
        let at = tf.translation.truncate();
        let walking = v.wait <= 0.0;
        if walking {
            let step = cfg.speed_px * dt;
            let to = v.target - at;
            if to.length() <= step {
                tf.translation.x = v.target.x;
                tf.translation.y = v.target.y;
                v.wait = rng.random_range(
                    cfg.pause_seconds[0]..=cfg.pause_seconds[1].max(cfg.pause_seconds[0]),
                );
                // The next walk: a few tries at an open spot, else stand on.
                let r = (cfg.radius_cells * g.cell_w) as f32;
                for _ in 0..6 {
                    let spot = home
                        + Vec2::new(
                            rng.random_range(-r..=r),
                            rng.random_range(-r..=r) * g.cell_h as f32 / g.cell_w as f32,
                        );
                    if open(v.target, spot, home) {
                        v.target = spot;
                        break;
                    }
                }
            } else {
                let d = to.normalize() * step;
                tf.translation.x += d.x;
                tf.translation.y += d.y;
                // The simulation's y grows downwards; the world's upwards.
                if let Some(f) = Dir8::from_vector((to.x * 100.0) as i64, (-to.y * 100.0) as i64)
                    .filter(|&f| f != v.facing)
                {
                    v.facing = f;
                    if let Some(labels) = lib.labels(&cfg.kind) {
                        let seq = animation_sequence(labels, f.animation());
                        if let Some(&first) = seq.first() {
                            shape.sequence = seq;
                            shape.step = 0;
                            if let Some(atlas) = sprite.texture_atlas.as_mut() {
                                atlas.index = first;
                            }
                            *anchor = shape.frames[first].anchor();
                        }
                    }
                }
            }
        } else {
            v.wait -= dt;
        }
        shape.playing = v.wait <= 0.0 && v.target != tf.translation.truncate();
        tf.translation.z = depth_z(Z_STRUCTURE, -tf.translation.y / g.cell_h as f32) + 0.004;
    }
    // Bring every Temple up to its number, each Nimbian on an open spot near it.
    let palette = data
        .install
        .palette(&data.palette)
        .expect("palette checked at start-up");
    for &(id, home) in &temples {
        let have = count.get(&id).copied().unwrap_or(0);
        for _ in have..cfg.per_temple {
            let r = (cfg.radius_cells * g.cell_w) as f32;
            let spot = (0..12)
                .map(|_| {
                    home + Vec2::new(
                        rng.random_range(-r..=r),
                        rng.random_range(-r..=r) * g.cell_h as f32 / g.cell_w as f32,
                    )
                })
                .find(|&p| open(p, p, home));
            let Some(spot) = spot else { break };
            let Some(shape) =
                lib.get_or_load(&data.install, palette, &cfg.kind, &mut images, &mut layouts)
            else {
                return;
            };
            let z = depth_z(Z_STRUCTURE, -spot.y / g.cell_h as f32) + 0.004;
            let wait = rng.random_range(0.0..=cfg.pause_seconds[1].max(0.0));
            // The picture only: a shadow layer would need walking alongside, and at this size it is not missed.
            for (k, e) in spawn_animated(&mut commands, shape, Dir8::S.animation(), spot, z, false)
                .into_iter()
                .enumerate()
            {
                if k == 0 {
                    commands.entity(e).insert(Villager {
                        home: id,
                        target: spot,
                        wait,
                        facing: Dir8::S,
                    });
                } else {
                    commands.entity(e).despawn();
                }
            }
        }
    }
}
