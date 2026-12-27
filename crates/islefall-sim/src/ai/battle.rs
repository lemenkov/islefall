// SPDX-FileCopyrightText: 2026 Peter Lemenkov <lemenkov@gmail.com>
// SPDX-License-Identifier: Apache-2.0

//! How the opponent looks after its own: a gun against every gun that
//! reaches its island, something that shoots upwards where an enemy's
//! aerial attackers hunt, its High Priest out of the line of fire; and the
//! Air Attack Bases it raises itself. It chooses among all the types it has
//! the Knowledge of, and pays and waits for them like anyone else.

use std::collections::BTreeSet;

use super::way::Way;
use crate::grid::Cell;
use crate::rules::{TypeRules, Walk};
use crate::script::Scripts;
use crate::structure::Structure;
use crate::unit::Task;
use crate::world::{DropError, ProductionError, World};

use super::{Ai, AiKit, AiMove};

/// What looking to the defences came to.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Defence {
    /// Nothing threatens, or nothing can be done about it.
    Quiet,
    /// An answer exists but costs more than there is: keep the money.
    Saving,
    Done(AiMove),
}

/// A production slot lent to a type for one drop.
struct Loan {
    workshop: usize,
    displaced: Option<String>,
}

fn hits_ground(r: &TypeRules) -> bool {
    r.range > 0 && r.hp_per_sec > 0 && !r.is_fence && r.air_attack.is_none_or(|a| a.ground)
}

fn air_range(r: &TypeRules) -> i32 {
    match r.air_attack {
        Some(a) if a.air_damage > 0 && !r.is_fence => a.air_range,
        _ => 0,
    }
}

fn probe(rules: &TypeRules, at: Cell) -> Structure {
    Structure::new("", at, rules.foot_x, rules.foot_y, Walk::Free)
}

impl Ai {
    /// Structure types the opponent may build that are `wanted`: its own
    /// shooter first, then the cheapest.
    fn arsenal(
        &self,
        world: &World,
        wanted: impl Fn(&TypeRules) -> bool,
    ) -> Vec<(String, TypeRules)> {
        let mut out: Vec<(String, TypeRules)> = world
            .types
            .iter()
            .filter(|(kind, r)| {
                !r.is_unit
                    && !r.is_spell
                    && r.energy.is_some()
                    && r.tech_bit.is_none_or(|b| world.knows_tech(self.owner, b))
                    && (world.tech_allowed.is_empty() || world.tech_allowed.contains(*kind))
                    && wanted(r)
            })
            .map(|(kind, r)| (kind.clone(), r.clone()))
            .collect();
        out.sort_by_key(|(kind, r)| {
            (
                !kind.eq_ignore_ascii_case(&self.shooter),
                r.cost,
                kind.clone(),
            )
        });
        out
    }

    pub(super) fn power(&self, world: &World) -> i32 {
        world.powers[self.owner as usize % world.cfg.sim.max_players]
    }

    fn on_own_island(&self, world: &World, cell: Cell) -> bool {
        world
            .island_at(cell)
            .is_some_and(|i| world.island_owners.get(i).copied().flatten() == Some(self.owner))
    }

    /// Hotspots worth trying for a type: anywhere on the opponent's own
    /// islands and round its open bridge ends, best `score` first, leaving
    /// out those without one.
    fn sites<K: Ord>(
        &self,
        world: &World,
        rules: &TypeRules,
        score: impl Fn(&Structure) -> Option<K>,
    ) -> Vec<Cell> {
        let mut cells = BTreeSet::new();
        for (i, island) in world.islands.iter().enumerate() {
            if world.island_owners.get(i).copied().flatten() == Some(self.owner) {
                cells.extend(island.cells());
            }
        }
        let supplied = self.supplied(world);
        cells.retain(|c| supplied(c));
        let r = self.shooter_reach;
        for end in self.open_ends(world) {
            cells.extend((-r..=r).flat_map(|dy| (-r..=r).map(move |dx| end.offset(dx, dy))));
        }
        let mut scored: Vec<(K, Cell)> = cells
            .into_iter()
            .filter_map(|c| Some((score(&probe(rules, c))?, c)))
            .collect();
        scored.sort();
        scored.into_iter().map(|(_, c)| c).collect()
    }

    /// Drop `kind` at the first of `sites` that takes it. A type that is not
    /// in production borrows a Workshop's slot for the drop, as a player
    /// swaps what the Production window offers. `Err` holds what refused it:
    /// a lack of Energy if that was ever the reason.
    fn place(
        &self,
        world: &mut World,
        kind: &str,
        rules: &TypeRules,
        sites: &[Cell],
        scripts: &Scripts,
    ) -> Result<Cell, Option<DropError>> {
        if sites.is_empty() {
            return Err(None);
        }
        let loan = self.borrow_slot(world, kind, rules, scripts)?;
        let mut result = Err(None);
        for &at in sites {
            match world.drop_structure_for(self.owner, kind, rules, at) {
                Ok(_) => {
                    result = Ok(at);
                    break;
                }
                Err(e @ DropError::NotEnoughEnergy { .. }) => result = Err(Some(e)),
                // These hold wherever it is dropped.
                Err(
                    e @ (DropError::NotEnoughPower { .. }
                    | DropError::Refreshing { .. }
                    | DropError::NotAllowed
                    | DropError::UnknownTech(_)
                    | DropError::NotInProduction),
                ) => {
                    result = Err(Some(e));
                    break;
                }
                Err(e) => {
                    if result == Err(None) {
                        result = Err(Some(e));
                    }
                }
            }
        }
        if let Some(loan) = loan {
            world.take_out_of_production(loan.workshop, kind);
            if let Some(back) = loan.displaced {
                world.structures[loan.workshop].production.push(back);
            }
        }
        result
    }

    fn borrow_slot(
        &self,
        world: &mut World,
        kind: &str,
        rules: &TypeRules,
        scripts: &Scripts,
    ) -> Result<Option<Loan>, Option<DropError>> {
        if !world.energy_enforced || world.in_production(self.owner, kind) {
            return Ok(None);
        }
        match world.put_into_production(self.owner, kind, rules, scripts) {
            Ok(workshop) => {
                return Ok(Some(Loan {
                    workshop,
                    displaced: None,
                }));
            }
            Err(ProductionError::NoFreeSlot) => {}
            Err(_) => return Err(Some(DropError::NotInProduction)),
        }
        for i in 0..world.structures.len() {
            if world.structures[i].owner != self.owner {
                continue;
            }
            let Some(out) = world.structures[i].production.pop() else {
                continue;
            };
            if let Ok(workshop) = world.put_into_production(self.owner, kind, rules, scripts) {
                // The only free slot is the one just cleared.
                return Ok(Some(Loan {
                    workshop,
                    displaced: Some(out),
                }));
            }
            world.structures[i].production.push(out);
        }
        Err(Some(DropError::NotInProduction))
    }

    /// Answer the guns that reach home, then the attackers in the air.
    pub(super) fn defend(&self, world: &mut World, scripts: &Scripts) -> Defence {
        if !world.cfg.ai.defend {
            return Defence::Quiet;
        }
        match self.answer_guns(world, scripts) {
            Defence::Quiet => self.answer_attackers(world, scripts),
            d => d,
        }
    }

    /// Enemy guns that reach something on the opponent's own island and
    /// that none of its own guns reaches, nearest first.
    fn unanswered_guns(&self, world: &World) -> Vec<Cell> {
        let mine: Vec<Cell> = world
            .structures
            .iter()
            .filter(|s| s.owner == self.owner && s.max_hp > 0)
            .map(|s| s.centre())
            .filter(|&c| self.on_own_island(world, c))
            .collect();
        let mut guns: Vec<(i32, Cell)> = world
            .structures
            .iter()
            .filter(|g| world.hostile(g.owner, self.owner) && g.max_hp > 0)
            .filter_map(|g| {
                let c = g.centre();
                let reached = mine.iter().filter(|&&m| g.reaches(m));
                Some((reached.map(|&m| Self::distance(c, m)).min()?, c))
            })
            .filter(|&(_, c)| {
                !world
                    .structures
                    .iter()
                    .any(|s| s.owner == self.owner && s.reaches(c))
            })
            .collect();
        guns.sort();
        guns.into_iter().map(|(_, c)| c).collect()
    }

    fn answer_guns(&self, world: &mut World, scripts: &Scripts) -> Defence {
        let guns = self.unanswered_guns(world);
        if guns.is_empty() {
            return Defence::Quiet;
        }
        let arsenal = self.arsenal(world, hits_ground);
        let mut saving = false;
        for gun in guns {
            for (kind, rules) in &arsenal {
                // Rather from where nothing shoots back, then close by.
                let sites = self.sites(world, rules, |p| {
                    let reaches = p.distance_to(gun) <= rules.range
                        && (!rules.cardinal_only || p.in_line(gun));
                    reaches.then(|| {
                        let c = p.centre();
                        (world.under_threat(self.owner, c), Self::distance(c, gun))
                    })
                });
                match self.post(world, kind, rules, &sites, scripts) {
                    Defence::Quiet => {}
                    Defence::Saving => saving = true,
                    done => return done,
                }
            }
        }
        if saving {
            Defence::Saving
        } else {
            Defence::Quiet
        }
    }

    /// The opponent's structures nearest to each enemy Air Attack Base that
    /// hunts among them, where nothing of its own shoots upwards yet.
    fn unguarded_from_the_air(&self, world: &World) -> Vec<Cell> {
        let mut out = Vec::new();
        for b in &world.structures {
            if !world.hostile(b.owner, self.owner) {
                continue;
            }
            let Some(attacker) = b.launches.as_ref().and_then(|k| world.types.get(k)) else {
                continue;
            };
            let from = b.centre();
            let prey = world
                .structures
                .iter()
                .filter(|s| {
                    s.owner == self.owner && s.max_hp > 0 && s.distance_to(from) <= attacker.range
                })
                .map(|s| (s.distance_to(from), s.centre()))
                .min();
            let Some((_, prey)) = prey else { continue };
            let guarded = world.structures.iter().any(|s| {
                s.owner == self.owner
                    && s.weapon
                        .is_some_and(|w| w.air_range > 0 && s.distance_to(prey) <= w.air_range)
            });
            if !guarded && !out.contains(&prey) {
                out.push(prey);
            }
        }
        out
    }

    fn answer_attackers(&self, world: &mut World, scripts: &Scripts) -> Defence {
        let open = self.unguarded_from_the_air(world);
        if open.is_empty() {
            return Defence::Quiet;
        }
        let arsenal = self.arsenal(world, |r| air_range(r) > 0);
        let mut saving = false;
        for prey in open {
            for (kind, rules) in &arsenal {
                let sites = self.sites(world, rules, |p| {
                    (p.distance_to(prey) <= air_range(rules)).then(|| {
                        let c = p.centre();
                        (world.under_threat(self.owner, c), Self::distance(c, prey))
                    })
                });
                match self.post(world, kind, rules, &sites, scripts) {
                    Defence::Quiet => {}
                    Defence::Saving => saving = true,
                    done => return done,
                }
            }
        }
        if saving {
            Defence::Saving
        } else {
            Defence::Quiet
        }
    }

    /// Put a defender on one of `sites`, or say that it wants money.
    fn post(
        &self,
        world: &mut World,
        kind: &str,
        rules: &TypeRules,
        sites: &[Cell],
        scripts: &Scripts,
    ) -> Defence {
        // Only sites that would take it are worth saving for.
        let sites: Vec<Cell> = sites
            .iter()
            .copied()
            .filter(|&at| world.can_drop(rules, at).is_ok())
            .collect();
        if rules.cost > self.power(world) {
            let fits = sites.iter().any(|&at| {
                !world.energy_enforced || world.check_energy(self.owner, rules, at).is_ok()
            });
            return if fits {
                Defence::Saving
            } else {
                Defence::Quiet
            };
        }
        match self.place(world, kind, rules, &sites, scripts) {
            Ok(at) => Defence::Done(AiMove::Defender {
                kind: kind.to_string(),
                at,
            }),
            Err(_) => Defence::Quiet,
        }
    }

    /// A High Priest standing idle where an enemy gun reaches walks to the
    /// nearest spot at home where none does.
    pub(super) fn take_priest_to_safety(&self, world: &mut World) {
        if !world.cfg.ai.defend {
            return;
        }
        for u in 0..world.units.len() {
            let unit = &world.units[u];
            let idle = unit.alive
                && unit.owner == self.owner
                && unit.is_priest
                && !unit.stunned
                && !unit.floating
                && unit.carried_by.is_none()
                && unit.task == Task::Idle
                && !unit.is_moving();
            let from = unit.cell();
            if !idle || !world.under_threat(self.owner, from) {
                continue;
            }
            let mut safe: Vec<(i32, Cell)> = world
                .islands
                .iter()
                .enumerate()
                .filter(|(i, _)| world.island_owners.get(*i).copied().flatten() == Some(self.owner))
                .flat_map(|(_, island)| island.cells())
                .filter(|&c| world.is_walkable(c) && !world.under_threat(self.owner, c))
                .map(|c| (Self::distance(c, from), c))
                .collect();
            safe.sort();
            // A few tries: the nearest may be walled in or taken.
            for (_, c) in safe.into_iter().take(8) {
                if world.order_move(u, c) {
                    break;
                }
            }
        }
    }

    /// Raise an Air Attack Base once a few guns stand, up to
    /// `[ai].air_bases` of them, where its attacker reaches the enemy:
    /// rather the target itself, out of the guns' way and close to home.
    /// Short of Energy at home, a generator goes down there first.
    pub(super) fn raise_air_base(&self, world: &mut World, scripts: &Scripts) -> Option<AiMove> {
        let count = |world: &World, f: &dyn Fn(&Structure) -> bool| {
            world
                .structures
                .iter()
                .filter(|s| s.owner == self.owner && f(s))
                .count() as u32
        };
        if count(world, &|s| s.launches.is_some()) >= world.cfg.ai.air_bases
            || count(world, &|s| s.weapon.is_some()) < world.cfg.ai.air_base_after_guns
        {
            return None;
        }
        let home = self.home(world).unwrap_or(self.enemy_target);
        let enemies: Vec<Cell> = world
            .structures
            .iter()
            .filter(|s| world.hostile(s.owner, self.owner) && s.max_hp > 0)
            .map(|s| s.centre())
            .collect();
        for (kind, rules) in self.arsenal(world, |r| r.launches.is_some()) {
            if rules.cost > self.power(world) {
                continue;
            }
            let Some(range) = rules
                .launches
                .as_ref()
                .and_then(|k| world.types.get(k))
                .map(|a| a.range)
            else {
                continue;
            };
            let near = |a: Cell, b: Cell| (a.x - b.x).abs().max((a.y - b.y).abs());
            let sites = self.sites(world, &rules, |p| {
                let c = p.centre();
                enemies.iter().any(|&e| near(c, e) <= range).then(|| {
                    (
                        near(c, self.enemy_target) > range,
                        world.under_threat(self.owner, c),
                        Self::distance(c, home),
                    )
                })
            });
            match self.place(world, &kind, &rules, &sites, scripts) {
                Ok(at) => return Some(AiMove::AirBase { kind, at }),
                Err(Some(DropError::NotEnoughEnergy { .. })) => {
                    if let Some(m) = self.power_home(world, home, scripts) {
                        return Some(m);
                    }
                }
                Err(_) => {}
            }
        }
        None
    }

    /// A generator at the site nearest the target that Energy reaches,
    /// so the line of them follows the bridge: at least `stride` steps on
    /// from the last, and no more than `need` to one place.
    pub(super) fn advance_energy(
        &self,
        world: &mut World,
        need: usize,
        stride: i32,
        kit: &AiKit,
        scripts: &Scripts,
    ) -> Option<AiMove> {
        let (kind, rules) = &kit.generator;
        // Outlying ones nothing joins to home are no part of the line.
        let supplied = self.supplied(world);
        // As far as a bridge has to go from it; inland, behind all of those.
        let way = Way::new(world, self.landing(world));
        let left = |s: &Structure| {
            let steps = s.adjacent_cells().into_iter().filter_map(|c| way.steps(c));
            let inland = Self::distance(s.centre(), self.target);
            steps.min().map_or((true, inland), |steps| (false, steps))
        };
        let sources: Vec<(bool, i32)> = world
            .structures
            .iter()
            .filter(|s| s.owner == self.owner && s.produces.is_some())
            .filter(|s| s.cells().any(|c| supplied(&c)))
            .map(left)
            .collect();
        let sites = self.sites(world, rules, |p| {
            let d = left(p);
            // Inland there is no telling; the way out to the shore is short.
            let on = (d.0, d.1.saturating_add(if d.0 { 0 } else { stride }));
            let crowded = sources.iter().filter(|&&s| s <= d || s < on).count() >= need;
            let powered =
                !world.energy_enforced || world.check_energy(self.owner, rules, p.cell).is_ok();
            (!crowded && powered).then_some(d)
        });
        self.place(world, kind, rules, &sites, scripts)
            .ok()
            .map(|at| AiMove::Generator {
                kind: kind.clone(),
                at,
            })
    }

    /// Whether an enemy's structure or bridge is about within twice a
    /// gun's range of `end`: something for it to shoot at soon.
    pub(super) fn prey_near(&self, world: &World, end: Cell, gun: &TypeRules) -> bool {
        let reach = 2 * gun.range;
        world.structures.iter().any(|s| {
            world.hostile(s.owner, self.owner) && s.max_hp > 0 && s.distance_to(end) <= reach
        }) || world.bridge_owners.iter().any(|(c, &o)| {
            world.hostile(o, self.owner) && (c.x - end.x).abs().max((c.y - end.y).abs()) <= reach
        })
    }

    /// Every cell the opponent's sources of Energy reach.
    pub(super) fn powered_cells(&self, world: &World) -> BTreeSet<Cell> {
        let g = &world.cfg.grid;
        let r = world.cfg.energy.range_px;
        let (rx, ry) = (r / g.cell_w.max(1), r / g.cell_h.max(1));
        world
            .structures
            .iter()
            .filter(|s| s.owner == self.owner && s.produces.is_some() && s.complete())
            .flat_map(|s| {
                let c = s.centre();
                (-ry..=ry).flat_map(move |dy| (-rx..=rx).map(move |dx| (c, dx, dy)))
            })
            .filter(|&(_, dx, dy)| {
                let (x, y) = (dx * g.cell_w, dy * g.cell_h);
                x * x + y * y <= r * r
            })
            .map(|(c, dx, dy)| c.offset(dx, dy))
            .collect()
    }

    /// Whether a generator, three cells square as they all are, would fit
    /// beside `end` of the piece on `cells`, its middle on one of the `lit`.
    pub(super) fn room_beside(
        is_ground: impl Fn(Cell) -> bool,
        lit: &BTreeSet<Cell>,
        cells: &[Cell],
        end: Cell,
    ) -> bool {
        let round = (-1..=1).flat_map(|k| [(k, -2), (k, 2), (-2, k), (2, k)]);
        round.map(|(dx, dy)| end.offset(dx, dy)).any(|m| {
            lit.contains(&m)
                && (-1..=1)
                    .flat_map(|dy| (-1..=1).map(move |dx| m.offset(dx, dy)))
                    .all(|c| !cells.contains(&c) && !is_ground(c))
        })
    }

    /// Build the seat up: a Transport while there are fewer than wanted, and
    /// for an opponent that `settles` a Workshop able to make its shooter.
    pub(super) fn settle(&self, world: &mut World, scripts: &Scripts) -> Option<AiMove> {
        self.make_a_transport(world)
            .or_else(|| self.raise_a_workshop(world, scripts))
    }

    /// The mission's `aiNCollectors`, or `[ai].transports` for one that
    /// settles; nobody else replaces what it lost.
    fn make_a_transport(&self, world: &mut World) -> Option<AiMove> {
        let wanted = match (self.collectors, self.settles) {
            (Some(n), _) => n,
            (None, true) => world.cfg.ai.transports,
            (None, false) => 0,
        };
        let have = world
            .units
            .iter()
            .filter(|u| u.alive && u.owner == self.owner && u.is_transport)
            .count() as u32;
        if have >= wanted || !self.allows("COLLECT_STORM_POWER") {
            return None;
        }
        let temple = world
            .structures
            .iter()
            .find(|s| s.owner == self.owner && s.is_temple && s.complete())?
            .clone();
        let kinds = world.cfg.production.temple_types.clone();
        for kind in kinds {
            let Some(rules) = world.types.get(&kind.to_lowercase()).cloned() else {
                continue;
            };
            if !rules.is_transport {
                continue;
            }
            for at in temple.adjacent_cells() {
                match world.place_unit_for(self.owner, &kind, &rules, at) {
                    Ok(_) => return Some(AiMove::Settle { kind, at }),
                    Err(DropError::NotGround(_) | DropError::UnitInTheWay(_)) => {}
                    Err(_) => break,
                }
            }
        }
        None
    }

    fn raise_a_workshop(&self, world: &mut World, scripts: &Scripts) -> Option<AiMove> {
        let has = world
            .structures
            .iter()
            .any(|s| s.owner == self.owner && s.slots > 0);
        if !self.settles || has {
            return None;
        }
        let shooter = world.types.get(&self.shooter.to_lowercase())?.clone();
        let home = self.home(world)?;
        let mut workshops: Vec<(i32, String)> = world
            .types
            .iter()
            .filter(|(_, r)| {
                r.is_workshop
                    && r.tech_bit.is_none_or(|b| world.knows_tech(self.owner, b))
                    && scripts
                        .workshop_can_produce(r.theme, shooter.theme, shooter.level)
                        .unwrap_or(false)
            })
            .map(|(k, r)| (r.cost, k.clone()))
            .collect();
        workshops.sort();
        for (cost, kind) in workshops {
            if self.power(world) < cost {
                break;
            }
            let rules = world.types[&kind].clone();
            // Whether it fits at all is much the cheapest question.
            let sites = self.sites(world, &rules, |p| {
                let c = p.centre();
                (world.can_drop(&rules, p.cell).is_ok() && self.on_own_island(world, c))
                    .then(|| (world.under_threat(self.owner, c), Self::distance(c, home)))
            });
            for at in sites {
                match world.drop_structure_for(self.owner, &kind, &rules, at) {
                    Ok(_) => return Some(AiMove::Settle { kind, at }),
                    Err(DropError::NotEnoughPower { .. }) => break,
                    Err(_) => {}
                }
            }
        }
        None
    }

    /// Another generator on the opponent's own island, up to
    /// `[ai].home_generators`.
    fn power_home(&self, world: &mut World, home: Cell, scripts: &Scripts) -> Option<AiMove> {
        let standing = world
            .structures
            .iter()
            .filter(|s| {
                s.owner == self.owner
                    && s.kind.eq_ignore_ascii_case(&self.generator)
                    && self.on_own_island(world, s.centre())
            })
            .count() as u32;
        if standing >= world.cfg.ai.home_generators {
            return None;
        }
        let rules = world.types.get(&self.generator.to_lowercase())?.clone();
        let sites = self.sites(world, &rules, |p| {
            let c = p.centre();
            self.on_own_island(world, c)
                .then(|| (world.under_threat(self.owner, c), Self::distance(c, home)))
        });
        let kind = self.generator.clone();
        self.place(world, &kind, &rules, &sites, scripts)
            .ok()
            .map(|at| AiMove::Generator { kind, at })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_config;
    use crate::island::IslandMap;
    use crate::rules::{AirAttack, EnergyNeed};
    use crate::script::test_scripts;
    use islefall_data::isle::Theme;

    fn gun(range: i32, cost: i32) -> TypeRules {
        TypeRules {
            foot_x: 3,
            foot_y: 3,
            creates_island: true,
            may_drop_on_rim: true,
            max_hit_points: 400,
            range,
            hp_per_sec: 1,
            damage_per_shot: 1,
            cost,
            energy: Some(EnergyNeed {
                theme: Theme::Sun,
                themed: 0,
                any: 1,
            }),
            ..TypeRules::plain()
        }
    }

    fn building(foot: i32) -> TypeRules {
        TypeRules {
            foot_x: foot,
            foot_y: foot,
            may_drop_on_rim: true,
            max_hit_points: 400,
            ..TypeRules::plain()
        }
    }

    /// Player 0 on the left, the opponent on the right with a Temple, a
    /// Workshop, and a cannon and a generator in production.
    fn world() -> (World, Ai) {
        let cfg = test_config();
        let mut ai = Ai::new(1, Cell::new(4, 4), &cfg);
        ai.shooter = "cannon".into();
        ai.generator = "battery".into();
        let mut w = World::new(cfg);
        w.push_island(IslandMap::rect(Cell::new(0, 0), 10, 10), 0);
        w.push_island(IslandMap::rect(Cell::new(20, 0), 14, 14), 1);
        w.powers = vec![10_000; w.powers.len()];
        let temple = TypeRules {
            is_temple: true,
            produces: Some(Theme::Sun),
            ..building(2)
        };
        w.drop_structure_for(1, "residence", &temple, Cell::new(28, 7))
            .unwrap();
        let workshop = TypeRules {
            is_workshop: true,
            ..building(2)
        };
        w.drop_structure_for(1, "sunfactory", &workshop, Cell::new(32, 12))
            .unwrap();
        let cannon = TypeRules {
            cardinal_only: true,
            ..gun(22, 400)
        };
        let thrower = TypeRules {
            air_attack: Some(AirAttack {
                air_range: 12,
                air_damage: 24,
                ground: true,
            }),
            air_damage_per_shot: 24,
            ..gun(8, 250)
        };
        let battery = TypeRules {
            range: 0,
            hp_per_sec: 0,
            produces: Some(Theme::Sun),
            ..gun(0, 300)
        };
        let base = TypeRules {
            range: 0,
            hp_per_sec: 0,
            launches: Some("whirligig".into()),
            ..gun(0, 400)
        };
        let whirligig = TypeRules {
            is_unit: true,
            is_air: true,
            is_flyer: true,
            range: 35,
            max_hit_points: 50,
            ..TypeRules::plain()
        };
        for (kind, r) in [
            ("cannon", &cannon),
            ("thrower", &thrower),
            ("battery", &battery),
            ("whirlibase", &base),
            ("whirligig", &whirligig),
        ] {
            w.register_type(kind, r.clone());
        }
        let scripts = test_scripts();
        for (kind, r) in [("cannon", &cannon), ("battery", &battery)] {
            w.put_into_production(1, kind, r, &scripts).unwrap();
        }
        w.energy_enforced = true;
        (w, ai)
    }

    /// The enemy's, placed by the map: free of Energy and Workshops.
    fn enemy(w: &mut World, kind: &str, rules: &TypeRules, at: Cell) -> usize {
        w.energy_enforced = false;
        let i = w.drop_structure_for(0, kind, rules, at).unwrap();
        w.energy_enforced = true;
        i
    }

    fn placed(d: Defence) -> (String, Cell) {
        match d {
            Defence::Done(AiMove::Defender { kind, at }) => (kind, at),
            other => panic!("no defender: {other:?}"),
        }
    }

    #[test]
    fn a_gun_that_reaches_the_opponents_island_is_answered_once() {
        let (mut w, ai) = world();
        let scripts = test_scripts();
        assert_eq!(ai.defend(&mut w, &scripts), Defence::Quiet);
        let g = enemy(&mut w, "bow", &gun(22, 0), Cell::new(9, 6));
        let at = w.structures[g].centre();
        let (kind, _) = placed(ai.defend(&mut w, &scripts));
        assert_eq!(kind, "cannon", "its own shooter comes first");
        assert!(w.structures.last().unwrap().reaches(at));
        assert_eq!(ai.defend(&mut w, &scripts), Defence::Quiet, "one will do");
    }

    #[test]
    fn a_gun_out_of_every_answers_reach_does_not_hold_the_opponent_up() {
        let (mut w, ai) = world();
        w.push_island(IslandMap::rect(Cell::new(-40, 0), 6, 6), 0);
        enemy(&mut w, "long", &gun(80, 0), Cell::new(-36, 4));
        let before = w.structures.len();
        w.powers[1] = 0;
        assert_eq!(ai.defend(&mut w, &test_scripts()), Defence::Quiet);
        assert_eq!(w.structures.len(), before);
    }

    #[test]
    fn the_opponent_saves_for_a_defender_it_cannot_afford_yet() {
        let (mut w, ai) = world();
        enemy(&mut w, "bow", &gun(22, 0), Cell::new(9, 6));
        w.powers[1] = 100;
        assert_eq!(ai.defend(&mut w, &test_scripts()), Defence::Saving);
        w.cfg.ai.defend = false;
        assert_eq!(ai.defend(&mut w, &test_scripts()), Defence::Quiet);
    }

    #[test]
    fn something_that_shoots_upwards_goes_where_aerial_attackers_hunt() {
        let (mut w, ai) = world();
        let base = w.types["whirlibase"].clone();
        enemy(&mut w, "whirlibase", &base, Cell::new(5, 5));
        let before = w.structures[1].production.clone();
        assert_eq!(before.len(), w.structures[1].slots, "no slot is free");
        let (kind, _) = placed(ai.defend(&mut w, &test_scripts()));
        assert_eq!(kind, "thrower", "a cannon cannot shoot upwards");
        let mut after = w.structures[1].production.clone();
        after.sort();
        let mut sorted = before;
        sorted.sort();
        assert_eq!(after, sorted, "the slot is given back");
        assert_eq!(ai.defend(&mut w, &test_scripts()), Defence::Quiet);
    }

    #[test]
    fn a_type_without_the_knowledge_is_not_used() {
        let (mut w, ai) = world();
        let base = w.types["whirlibase"].clone();
        enemy(&mut w, "whirlibase", &base, Cell::new(5, 5));
        w.types.get_mut("thrower").unwrap().tech_bit = Some(9);
        assert_eq!(ai.defend(&mut w, &test_scripts()), Defence::Quiet);
        w.grant_tech(1, 9);
        assert_eq!(placed(ai.defend(&mut w, &test_scripts())).0, "thrower");
    }

    #[test]
    fn the_priest_walks_out_of_the_line_of_fire() {
        let (mut w, ai) = world();
        let priest = TypeRules {
            is_unit: true,
            is_priest: true,
            max_hit_points: 100,
            speed: 1.8,
            ..TypeRules::plain()
        };
        let p = w
            .spawn_unit_for(1, "priest", &priest, Cell::new(21, 4))
            .unwrap();
        ai.take_priest_to_safety(&mut w);
        assert!(!w.units[p].is_moving(), "nothing threatens him");
        enemy(&mut w, "bow", &gun(16, 0), Cell::new(9, 6));
        assert!(w.under_threat(1, w.units[p].cell()));
        ai.take_priest_to_safety(&mut w);
        assert!(w.units[p].is_moving());
        let goal = w.units[p].path.back().unwrap().cell(w.subcell());
        assert!(!w.under_threat(1, goal) && w.islands[1].contains(goal));
    }

    #[test]
    fn air_attack_bases_go_up_after_the_first_guns_and_only_so_many() {
        let (mut w, ai) = world();
        let scripts = test_scripts();
        enemy(&mut w, "hut", &building(2), Cell::new(5, 5));
        assert_eq!(ai.raise_air_base(&mut w, &scripts), None, "guns first");
        let cannon = w.types["cannon"].clone();
        for at in [Cell::new(24, 4), Cell::new(24, 8)] {
            w.energy_enforced = false;
            w.drop_structure_for(1, "cannon", &cannon, at).unwrap();
            w.energy_enforced = true;
        }
        let mut raised = 0;
        for _ in 0..5 {
            if let Some(AiMove::AirBase { kind, at }) = ai.raise_air_base(&mut w, &scripts) {
                assert_eq!(kind, "whirlibase");
                assert!(w.islands[1].contains(at), "at home, out of harm's way");
                raised += 1;
            }
            // Its refresh time passes.
            w.refreshing.clear();
        }
        assert_eq!(raised, w.cfg.ai.air_bases);
    }

    #[test]
    fn a_base_short_of_energy_gets_a_generator_at_home_first() {
        let (mut w, mut ai) = world();
        let scripts = test_scripts();
        w.cfg.ai.air_base_after_guns = 0;
        enemy(&mut w, "hut", &building(2), Cell::new(5, 5));
        w.types.get_mut("whirlibase").unwrap().energy = Some(EnergyNeed {
            theme: Theme::Sun,
            themed: 0,
            any: 2,
        });
        ai.generator = "battery".into();
        assert!(matches!(
            ai.raise_air_base(&mut w, &scripts),
            Some(AiMove::Generator { .. })
        ));
        for s in &mut w.structures {
            s.building = 0;
        }
        assert!(matches!(
            ai.raise_air_base(&mut w, &scripts),
            Some(AiMove::AirBase { .. })
        ));
    }
    /// A bare fortress and its Temple, far from an enemy's.
    fn bare_fortress() -> (World, Ai, AiKit) {
        let (full, mut ai) = world();
        let mut w = World::new(test_config());
        w.types = full.types.clone();
        w.push_island(IslandMap::rect(Cell::new(0, 0), 8, 8), 0);
        w.push_island(IslandMap::rect(Cell::new(60, 0), 14, 14), 1);
        let temple = TypeRules {
            is_temple: true,
            produces: Some(Theme::Sun),
            ..building(2)
        };
        w.drop_structure_for(1, "residence", &temple, Cell::new(67, 7))
            .unwrap();
        w.drop_structure_for(0, "hut", &building(2), Cell::new(4, 4))
            .unwrap();
        w.register_type(
            "sunfactory",
            TypeRules {
                is_workshop: true,
                cost: 600,
                may_drop_on_rim: false,
                ..building(3)
            },
        );
        w.register_type(
            "sunwalker",
            TypeRules {
                is_unit: true,
                is_transport: true,
                max_hit_points: 50,
                speed: 3.0,
                ..TypeRules::plain()
            },
        );
        w.powers = vec![20_000; w.powers.len()];
        w.energy_enforced = true;
        ai.shooter = "thrower".into();
        let kit = AiKit {
            shooter: ("thrower".into(), w.types["thrower"].clone()),
            generator: ("battery".into(), w.types["battery"].clone()),
        };
        (w, ai, kit)
    }

    fn count(w: &World, kind: &str) -> usize {
        w.structures.iter().filter(|s| s.kind == kind).count()
    }

    #[test]
    fn an_opponent_that_settles_builds_up_and_brings_its_guns_to_the_enemy() {
        let (mut w, mut ai, kit) = bare_fortress();
        ai.settles = true;
        ai.every = 10;
        let scripts = test_scripts();
        let mut in_reach = false;
        for _ in 0..12_000 {
            w.step(&scripts);
            if let Some(AiMove::Shooter { at, .. }) = ai.tick(&mut w, &kit, &scripts) {
                in_reach |= ai.prey_near(&w, at, &kit.shooter.1);
            }
            if in_reach && count(&w, "hut") == 0 {
                break;
            }
        }
        assert_eq!(count(&w, "sunfactory"), 1, "one Workshop");
        let golems = w.units.iter().filter(|u| u.is_transport).count();
        assert_eq!(golems as u32, w.cfg.ai.transports);
        assert!(count(&w, "battery") >= 3, "a line of generators");
        assert!(in_reach, "and guns at the end of it");
        assert_eq!(count(&w, "hut"), 0, "that bring the enemy down");
    }

    #[test]
    fn ground_nothing_joins_to_home_is_neither_bridged_off_nor_part_of_the_line() {
        let (mut w, mut ai, kit) = bare_fortress();
        ai.settles = true;
        // An outlying generator half way to the enemy, as scenarios have them.
        w.energy_enforced = false;
        w.push_island(IslandMap::rect(Cell::new(30, 2), 3, 3), 1);
        w.drop_structure_for(1, "battery", &kit.generator.1, Cell::new(32, 4))
            .unwrap();
        w.energy_enforced = true;
        assert!(
            ai.frontier(&w).iter().all(|c| c.x >= 60),
            "bridges start where the stream gets to"
        );
        let scripts = test_scripts();
        w.put_into_production(1, "battery", &kit.generator.1, &scripts)
            .ok();
        let mut nearest = i32::MAX;
        for _ in 0..6_000 {
            w.step(&scripts);
            if let Some(AiMove::Generator { at, .. }) = ai.tick(&mut w, &kit, &scripts) {
                nearest = nearest.min(at.x);
            }
        }
        assert!(nearest < 60, "the line sets out from home all the same");
    }

    #[test]
    fn a_window_of_useless_pieces_does_not_hold_the_bridge_up() {
        let (mut w, mut ai, _) = bare_fortress();
        ai.settles = true;
        let before = ai.queue.slots.clone();
        // Hemmed in on the side of the enemy, no piece brings it nearer.
        w.push_island(IslandMap::rect(Cell::new(59, -20), 1, 60), 0);
        let way = Way::new(&w, [Cell::new(40, 7)]);
        assert!(matches!(ai.lay_aside(&mut w, &way), AiMove::Piece { .. }));
        assert!(
            w.bridge_owners.keys().all(|c| c.x > 59),
            "laid out of the way"
        );
        assert_eq!(before.len(), ai.queue.slots.len(), "and another on offer");
    }

    #[test]
    fn an_opponent_the_map_does_not_let_settle_stays_as_it_was_put() {
        let (mut w, mut ai, _) = bare_fortress();
        let scripts = test_scripts();
        assert_eq!(ai.settle(&mut w, &scripts), None);
        // But a mission that asks for collectors gets them back.
        ai.collectors = Some(1);
        assert!(matches!(
            ai.settle(&mut w, &scripts),
            Some(AiMove::Settle { .. })
        ));
        assert_eq!(ai.settle(&mut w, &scripts), None);
    }
}
