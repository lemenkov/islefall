// SPDX-FileCopyrightText: 2026 Peter Lemenkov <lemenkov@gmail.com>
// SPDX-License-Identifier: Apache-2.0

//! The ring of stars that shows how far something reaches.
//!
//! As in the original it is not always there: it surrounds what is in hand
//! while a place is being chosen, together with the Energy sources that
//! placing depends on, and a structure already standing for as long as it
//! stays clicked. What is drawn is the reach the simulation applies: a
//! circle of Energy, the square of cells a shooter covers, the straight
//! lanes of a cannon.

use std::f32::consts::TAU;

use bevy::prelude::*;
use islefall_data::isle::Theme;
use islefall_sim::config::Grid;
use islefall_sim::grid::Cell;
use islefall_sim::{TypeRules, World};

use crate::{GameData, Player, RingImage, ShapeLibrary, ShapeSprite, Sim, Tool, theme_name};

/// The line the stars follow, about the reach's centre.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Outline {
    Circle(f32),
    /// The corners of a closed line, in order.
    Path(Vec<Vec2>),
}

impl Outline {
    fn length(&self) -> f32 {
        match self {
            Outline::Circle(r) => TAU * r,
            Outline::Path(p) => (0..p.len())
                .map(|i| p[i].distance(p[(i + 1) % p.len()]))
                .sum(),
        }
    }

    /// The point `along` source pixels from the start, wrapping round.
    fn point(&self, along: f32) -> Vec2 {
        match self {
            Outline::Circle(r) => Vec2::from_angle(along / r.max(1.0)) * *r,
            Outline::Path(p) => {
                let mut left = along.rem_euclid(self.length().max(1.0));
                for i in 0..p.len() {
                    let (a, b) = (p[i], p[(i + 1) % p.len()]);
                    let side = a.distance(b);
                    if left <= side && side > 0.0 {
                        return a.lerp(b, left / side);
                    }
                    left -= side;
                }
                p.first().copied().unwrap_or(Vec2::ZERO)
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Reach {
    pub centre: Vec2,
    pub outline: Outline,
    /// Colours the stars.
    pub theme: Theme,
}

/// How far a type reaches from its hotspot at `cell`; nothing for one that
/// neither shoots nor radiates.
pub(crate) fn reach_of(world: &World, rules: &TypeRules, cell: Cell) -> Option<Reach> {
    let g = &world.cfg.grid;
    let probe = islefall_sim::Structure::new(
        "",
        cell,
        rules.foot_x,
        rules.foot_y,
        islefall_sim::Walk::Free,
    );
    let (x, y) = probe.centre().centre_px(g);
    let centre = Vec2::new(x as f32, -(y as f32));
    if let Some(theme) = rules.produces {
        return Some(Reach {
            centre,
            outline: Outline::Circle(world.cfg.energy.range_px as f32),
            theme,
        });
    }
    let foot = (rules.foot_x, rules.foot_y);
    let middle = probe.centre();
    let air = rules.air_attack.map_or(0, |a| a.air_range);
    let ground = rules.air_attack.is_none_or(|a| a.ground) && rules.hp_per_sec > 0;
    let flyer = rules.launches.as_ref().and_then(|k| world.types.get(k));
    let (from, foot, range, lanes) = if rules.is_fence {
        // Posts join along a row or a column, centre to centre.
        (middle, (1, 1), rules.fence_range, true)
    } else if let Some(flyer) = flyer {
        // Its attacker hunts so far from the base's middle.
        (middle, (1, 1), flyer.range, false)
    } else if ground && rules.range > 0 {
        (cell, foot, rules.range, rules.cardinal_only)
    } else {
        (cell, foot, air, false)
    };
    (range > 0).then(|| Reach {
        centre,
        outline: Outline::Path(corners(g, from, foot, range, lanes, centre)),
        theme: rules.theme,
    })
}

/// The corners round every cell within `range` of a footprint, or with
/// `lanes` only those in line with it.
fn corners(
    g: &Grid,
    cell: Cell,
    foot: (i32, i32),
    range: i32,
    lanes: bool,
    centre: Vec2,
) -> Vec<Vec2> {
    let (w, h) = (g.cell_w as f32, g.cell_h as f32);
    let (l, r) = ((cell.x - foot.0 + 1) as f32 * w, (cell.x + 1) as f32 * w);
    let (t, b) = ((cell.y - foot.1 + 1) as f32 * h, (cell.y + 1) as f32 * h);
    let (dx, dy) = (range as f32 * w, range as f32 * h);
    let points: Vec<(f32, f32)> = if lanes {
        vec![
            (l, t - dy),
            (r, t - dy),
            (r, t),
            (r + dx, t),
            (r + dx, b),
            (r, b),
            (r, b + dy),
            (l, b + dy),
            (l, b),
            (l - dx, b),
            (l - dx, t),
            (l, t),
        ]
    } else {
        vec![
            (l - dx, t - dy),
            (r + dx, t - dy),
            (r + dx, b + dy),
            (l - dx, b + dy),
        ]
    };
    points
        .into_iter()
        .map(|(x, y)| Vec2::new(x, -y) - centre)
        .collect()
}

/// The cells round a unit that the Spell it carries would touch.
fn spell_reach(world: &World, unit: usize) -> Option<Reach> {
    let u = world.units.get(unit)?;
    if !u.alive || u.carried_by.is_some() {
        return None;
    }
    let rules = world.types.get(&u.spell.as_ref()?.to_ascii_lowercase())?;
    let g = &world.cfg.grid;
    let (x, y) = u.cell().centre_px(g);
    let centre = Vec2::new(x as f32, -(y as f32));
    (rules.spell_range > 0).then(|| Reach {
        centre,
        outline: Outline::Path(corners(
            g,
            u.cell(),
            (1, 1),
            rules.spell_range,
            false,
            centre,
        )),
        theme: rules.theme,
    })
}

/// What should be ringed now: with something in hand, its reach at the
/// cursor and the player's Energy sources if it needs Energy; with nothing
/// in hand, the structure last clicked, or else the Spell of the unit that is
/// selected.
pub(crate) fn shown(
    world: &World,
    me: u8,
    held: Option<(&TypeRules, Option<Cell>)>,
    inspected: Option<u32>,
    selected: Option<usize>,
) -> Vec<Reach> {
    let standing = |s: &islefall_sim::Structure| {
        let rules = world.types.get(&s.kind.to_ascii_lowercase())?;
        reach_of(world, rules, s.cell)
    };
    match held {
        Some((rules, at)) => {
            let mut out: Vec<Reach> = Vec::new();
            if rules.energy.is_some() {
                out.extend(
                    world
                        .structures
                        .iter()
                        .filter(|s| s.owner == me && s.produces.is_some() && s.complete())
                        .filter_map(standing),
                );
            }
            out.extend(at.and_then(|at| reach_of(world, rules, at)));
            out
        }
        None => inspected
            .and_then(|id| world.structures.iter().find(|s| s.id == id))
            .and_then(standing)
            .or_else(|| selected.and_then(|i| spell_reach(world, i)))
            .into_iter()
            .collect(),
    }
}

/// One star: which of the shown reaches it follows, and its place there.
#[derive(Component)]
pub(crate) struct ReachStar {
    reach: usize,
    offset: f32,
}

/// Keep the stars in step with what is in hand or clicked. The stars are
/// made anew only when the reaches differ in more than where they lie, so
/// a ring follows the cursor without its twinkling starting over.
pub(crate) fn sync_reach(
    mut commands: Commands,
    windows: Query<&Window, With<bevy::window::PrimaryWindow>>,
    cameras: Query<(&Camera, &GlobalTransform), With<crate::WorldCamera>>,
    time: Res<Time>,
    sim: Res<Sim>,
    data: Res<GameData>,
    player: Res<Player>,
    ring: Res<RingImage>,
    mut lib: ResMut<ShapeLibrary>,
    mut images: ResMut<Assets<Image>>,
    mut layouts: ResMut<Assets<TextureAtlasLayout>>,
    mut stars: Query<(Entity, &ReachStar, &mut Transform)>,
    mut before: Local<Vec<Reach>>,
) {
    let w = sim.world();
    let energy = &data.cfg.energy;
    let held = match &player.tool {
        Tool::Drop(stem) | Tool::Spawn(stem) => Some(data.rules(stem)),
        Tool::Bridge(..) => {
            // A bridge piece reaches nowhere, and it is what is in hand.
            Some(TypeRules::plain())
        }
        Tool::Empty => None,
    };
    let cursor = (!crate::over_sidebar(&windows, &data))
        .then(|| crate::cursor_cell(&windows, &cameras, data.grid()))
        .flatten();
    let now = shown(
        w,
        player.id,
        held.as_ref().map(|r| (r, cursor)),
        player.inspected,
        Some(player.selected).filter(|&i| w.units.get(i).is_some_and(|u| u.owner == player.id)),
    );
    let circumference = TAU * energy.range_px as f32;
    let spacing = (circumference / energy.stars.max(1) as f32).max(1.0);
    let travelled = time.elapsed_secs() * circumference / energy.star_seconds.max(0.1);
    let same = now.len() == before.len()
        && now
            .iter()
            .zip(before.iter())
            .all(|(a, b)| a.theme == b.theme && a.outline == b.outline);
    if same {
        for (_, star, mut tf) in &mut stars {
            if let Some(r) = now.get(star.reach) {
                let p = r.centre + r.outline.point(star.offset + travelled);
                tf.translation.x = p.x;
                tf.translation.y = p.y;
            }
        }
        *before = now;
        return;
    }
    for (e, _, _) in &stars {
        commands.entity(e).despawn();
    }
    let palette = data
        .install
        .palette(&data.palette)
        .expect("palette checked at start-up");
    for (reach, r) in now.iter().enumerate() {
        // The original's twinkling stars in the theme's colour, else a generated one.
        let art = energy.star_type.as_deref().and_then(|t| {
            let label = energy.star_labels.get(theme_name(r.theme))?;
            let shape = lib.get_or_load(&data.install, palette, t, &mut images, &mut layouts)?;
            let seq: Vec<usize> = (0..shape.labels.len())
                .filter(|&i| shape.labels[i].eq_ignore_ascii_case(label))
                .collect();
            (!seq.is_empty()).then(|| {
                (
                    shape.image.clone(),
                    shape.layout.clone(),
                    shape.frames.clone(),
                    seq,
                )
            })
        });
        let length = r.outline.length();
        let count = (length / spacing).round().max(4.0) as usize;
        for index in 0..count {
            let offset = length * index as f32 / count as f32;
            let at = (r.centre + r.outline.point(offset + travelled)).extend(0.9);
            let star = ReachStar { reach, offset };
            match &art {
                Some((image, layout, frames, seq)) => {
                    let step = index % seq.len();
                    commands.spawn((
                        Sprite::from_atlas_image(
                            image.clone(),
                            TextureAtlas {
                                layout: layout.clone(),
                                index: seq[step],
                            },
                        ),
                        frames[seq[step]].anchor(),
                        Transform::from_translation(at),
                        ShapeSprite {
                            sequence: seq.clone(),
                            frames: frames.clone(),
                            step,
                            playing: true,
                            once: false,
                            rest: None,
                        },
                        star,
                    ));
                }
                None => {
                    commands.spawn((
                        Sprite::from_image(ring.0.clone()),
                        Transform::from_translation(at),
                        star,
                    ));
                }
            }
        }
    }
    *before = now;
}

#[cfg(test)]
mod tests {
    use super::*;
    use islefall_sim::rules::EnergyNeed;
    use islefall_sim::{Config, IslandMap};

    fn world() -> World {
        let cfg = Config::parse(include_str!("../../../data/rules.toml")).unwrap();
        let mut w = World::new(cfg);
        w.energy_enforced = false;
        w.push_island(IslandMap::rect(Cell::new(0, 0), 30, 30), 0);
        w.register_type(
            "temple",
            TypeRules {
                foot_x: 3,
                foot_y: 3,
                produces: Some(Theme::Wind),
                ..TypeRules::plain()
            },
        );
        w.register_type("archer", archer());
        w
    }

    fn archer() -> TypeRules {
        TypeRules {
            foot_x: 3,
            foot_y: 3,
            range: 8,
            hp_per_sec: 10,
            energy: Some(EnergyNeed {
                theme: Theme::Sun,
                themed: 0,
                any: 1,
            }),
            ..TypeRules::plain()
        }
    }

    fn put(w: &mut World, kind: &str, at: Cell) -> u32 {
        let rules = w.types[kind].clone();
        let i = w.drop_structure_for(0, kind, &rules, at).unwrap();
        w.structures[i].id
    }

    #[test]
    fn a_standing_source_shows_no_reach_until_it_is_clicked() {
        let mut w = world();
        let id = put(&mut w, "temple", Cell::new(10, 10));
        assert!(shown(&w, 0, None, None, None).is_empty());
        let clicked = shown(&w, 0, None, Some(id), None);
        assert_eq!(clicked.len(), 1);
        assert_eq!(clicked[0].outline, Outline::Circle(128.0));
        w.structures.clear();
        assert!(shown(&w, 0, None, Some(id), None).is_empty(), "it is gone");
    }

    #[test]
    fn a_weapon_in_hand_shows_its_reach_and_the_energy_it_needs() {
        let mut w = world();
        put(&mut w, "temple", Cell::new(10, 10));
        let rules = archer();
        let there = shown(&w, 0, Some((&rules, Some(Cell::new(20, 20)))), None, None);
        assert_eq!(there.len(), 2, "the Temple's Energy and the weapon's range");
        let away = shown(&w, 0, Some((&rules, None)), None, None);
        assert_eq!(away.len(), 1, "the cursor is off the map");
        let free = TypeRules::plain();
        assert!(
            shown(&w, 0, Some((&free, Some(Cell::new(20, 20)))), None, None).is_empty(),
            "what needs no Energy and does not shoot shows nothing"
        );
    }

    #[test]
    fn the_line_round_a_shooter_holds_just_the_cells_it_can_hit() {
        let w = world();
        let at = Cell::new(20, 20);
        for lanes in [false, true] {
            let rules = TypeRules {
                cardinal_only: lanes,
                ..archer()
            };
            let r = reach_of(&w, &rules, at).unwrap();
            let Outline::Path(p) = &r.outline else {
                panic!("a shooter's reach follows the cells");
            };
            let s = islefall_sim::Structure::new("", at, 3, 3, islefall_sim::Walk::Free);
            for y in 0..40 {
                for x in 0..40 {
                    let c = Cell::new(x, y);
                    let hit = s.distance_to(c) <= 8 && (!lanes || s.in_line(c));
                    let (px, py) = c.centre_px(&w.cfg.grid);
                    let q = Vec2::new(px as f32, -(py as f32)) - r.centre;
                    assert_eq!(inside(p, q), hit, "{c:?} lanes {lanes}");
                }
            }
        }
    }

    #[test]
    fn the_selected_bearer_shows_its_spells_reach_and_only_then() {
        let mut w = world();
        let golem = TypeRules {
            is_unit: true,
            max_hit_points: 100,
            ..TypeRules::plain()
        };
        w.register_type(
            "bombheal",
            TypeRules {
                spell_range: 9,
                ..TypeRules::plain()
            },
        );
        let i = w
            .spawn_unit_for(0, "golem", &golem, Cell::new(15, 15))
            .unwrap();
        assert!(shown(&w, 0, None, None, Some(i)).is_empty(), "no Spell yet");
        w.units[i].spell = Some("bombheal".into());
        assert!(shown(&w, 0, None, None, None).is_empty(), "not selected");
        let r = shown(&w, 0, None, None, Some(i));
        let Outline::Path(p) = &r[0].outline else {
            panic!("a Spell reaches a square of cells");
        };
        let g = &w.cfg.grid;
        assert_eq!(p[1].x - p[0].x, (19 * g.cell_w) as f32);
        assert_eq!(p[0].y - p[2].y, (19 * g.cell_h) as f32);
    }

    fn inside(p: &[Vec2], q: Vec2) -> bool {
        let mut odd = false;
        for i in 0..p.len() {
            let (a, b) = (p[i], p[(i + 1) % p.len()]);
            if (a.y > q.y) != (b.y > q.y) && q.x < (b.x - a.x) * (q.y - a.y) / (b.y - a.y) + a.x {
                odd = !odd;
            }
        }
        odd
    }

    #[test]
    fn stars_stay_on_the_line_all_the_way_round() {
        let square = Outline::Path(vec![
            Vec2::new(-10.0, -10.0),
            Vec2::new(10.0, -10.0),
            Vec2::new(10.0, 10.0),
            Vec2::new(-10.0, 10.0),
        ]);
        assert_eq!(square.length(), 80.0);
        for k in 0..400 {
            let p = square.point(k as f32 * 0.7);
            assert!((p.abs().max_element() - 10.0).abs() < 1e-3, "{p}");
        }
        assert!((Outline::Circle(50.0).point(123.0).length() - 50.0).abs() < 1e-3);
    }
}
