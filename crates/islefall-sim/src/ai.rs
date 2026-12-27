// SPDX-FileCopyrightText: 2026 Peter Lemenkov <lemenkov@gmail.com>
// SPDX-License-Identifier: Apache-2.0

//! A simple opponent: grows bridges from its own ground towards a target,
//! drops shooters at its bridge ends, answers what threatens its island,
//! raises Air Attack Bases, and takes a stunned enemy priest to its Altar. Deterministic: it only looks at the world and its own piece
//! queue.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::config::Config;
use crate::grid::Cell;
use crate::pieces::{Piece, PieceQueue};
use crate::rules::TypeRules;
use crate::script::Scripts;
use crate::unit::Task;
use crate::world::{DropError, World};
use serde::{Deserialize, Serialize};

mod battle;
mod way;

use way::Way;

/// The types an opponent builds with, resolved by the app from the data.
pub struct AiKit {
    pub shooter: (String, TypeRules),
    pub generator: (String, TypeRules),
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Ai {
    pub owner: u8,
    /// Where the bridges head now: a geyser until it has attached as many
    /// as the mission asks, then `enemy_target`.
    pub target: Cell,
    /// The enemy altar, or whatever the mission names as the seat's enemy.
    pub enemy_target: Cell,
    /// Ticks between moves.
    pub every: u32,
    /// Every this many moves, a shooter is dropped instead of a piece.
    pub shooter_every: u32,
    pub shooter_reach: i32,
    pub queue: PieceQueue,
    /// The types this opponent builds with.
    pub shooter: String,
    pub generator: String,
    /// At most this many Transports harvest at once (`aiNCollectors`).
    pub collectors: Option<u32>,
    /// How many geysers it bridges to before going for the enemy
    /// (`aiNGeyserAttachments`).
    pub geyser_attachments: u32,
    /// Storm Power per minute for each point of `aiNMoneyRechargeRate`.
    pub recharge_rate: u32,
    /// One bridge piece every this many moves (`aiNBridgeDrawRate`).
    pub bridge_draw_rate: u32,
    /// Builds itself up from a bare fortress: raises a Workshop, replaces
    /// its Transports and pushes its guns only as far as Energy carries.
    pub settles: bool,
    /// Bridge moves in a row that found no piece to carry the line on.
    #[serde(default)]
    pub stalled: u32,
    /// The original's abilities this mission turns off with `!`.
    pub disabled: BTreeSet<String>,
    ticks: u32,
    moves: u32,
    bridge_moves: u32,
    /// Spots where a shooter found a target, and how often one may still be
    /// put back there.
    proven: BTreeMap<Cell, u32>,
    /// Points round the enemy's island already reached or given up.
    circled: BTreeSet<Cell>,
    /// Fractions of a Storm Power point banked for the next recharge.
    recharge_units: u64,
}

/// What the opponent did in one move, for logging.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AiMove {
    Piece {
        name: String,
        at: Cell,
    },
    Shooter {
        kind: String,
        at: Cell,
    },
    /// A generator dropped so that a later shooter has Energy.
    Generator {
        kind: String,
        at: Cell,
    },
    /// A gun, or something that shoots upwards, against a threat to home.
    Defender {
        kind: String,
        at: Cell,
    },
    AirBase {
        kind: String,
        at: Cell,
    },
    /// A Workshop raised or a Transport made, to build the seat up.
    Settle {
        kind: String,
        at: Cell,
    },
    /// A Transport was sent to take a stunned or floating priest.
    Capture {
        unit: usize,
        priest: usize,
    },
    /// A Transport carrying a priest was sent to an Altar.
    Sacrifice {
        unit: usize,
        altar: usize,
    },
    /// A drop was tried and refused; why, for the log.
    Refused {
        kind: String,
        why: String,
    },
    /// A sacrifice was spent: a type name, or "upgrade" for the Altar.
    Knowledge {
        choice: String,
    },
    Nothing,
}

impl Ai {
    /// An opponent configured from the rules' `[ai]` section.
    pub fn new(owner: u8, target: Cell, cfg: &Config) -> Ai {
        Ai {
            owner,
            target,
            enemy_target: target,
            every: cfg.ticks(cfg.ai.move_seconds),
            shooter_every: cfg.ai.shooter_every.max(1),
            shooter_reach: cfg.ai.shooter_reach,
            queue: PieceQueue::from_defs(
                &cfg.bridges.pieces,
                cfg.bridges.piece_slots,
                cfg.ai.queue_seed.wrapping_add(owner as u64),
            ),
            shooter: cfg.ai.shooter.clone(),
            generator: cfg.ai.generator.clone(),
            collectors: None,
            geyser_attachments: 0,
            recharge_rate: 0,
            bridge_draw_rate: 1,
            settles: false,
            stalled: 0,
            disabled: BTreeSet::new(),
            ticks: 0,
            moves: 0,
            bridge_moves: 0,
            proven: BTreeMap::new(),
            circled: BTreeSet::new(),
            recharge_units: 0,
        }
    }

    /// Whether the mission left this ability on. The original enables them
    /// all unless the header names it after a `!`.
    fn allows(&self, ability: &str) -> bool {
        !self.disabled.contains(ability)
    }

    /// Call once per simulation tick; acts every `every` ticks.
    pub fn tick(&mut self, world: &mut World, kit: &AiKit, scripts: &Scripts) -> Option<AiMove> {
        self.recharge(world);
        if world.pending_choice(self.owner) {
            if let Some(choice) = world.auto_choose_knowledge(self.owner, scripts) {
                return Some(AiMove::Knowledge { choice });
            }
        }
        self.ticks += 1;
        if self.ticks < self.every {
            return None;
        }
        self.ticks = 0;
        self.moves += 1;
        // A priest already in hand is worth more than any new work; then a
        // priest who can be picked up is worth more than harvesting.
        self.remember_successes(world);
        let attaching = self.choose_target(world);
        if self.allows("SACRIFICE_ENEMY_PRIEST") {
            if let Some(m) = self.carry_priest_to_altar(world) {
                return Some(m);
            }
        }
        if self.allows("CAPTURE_ENEMY_PRIEST") {
            if let Some(m) = self.capture_a_priest(world) {
                return Some(m);
            }
        }
        if self.allows("COLLECT_STORM_POWER") {
            self.leave_dangerous_geysers(world);
            self.send_idle_transports_harvesting(world);
        }
        self.keep_in_production(world, kit, scripts);
        self.take_priest_to_safety(world);
        if let Some(m) = self.settle(world, scripts) {
            return Some(m);
        }
        let saving = match self.defend(world, scripts) {
            battle::Defence::Done(m) => return Some(m),
            battle::Defence::Saving => true,
            battle::Defence::Quiet => false,
        };
        // While reaching for geysers the opponent spends its moves on the
        // bridge, not on a line of shooters in the sky.
        // One who builds itself up does turn to an enemy it comes upon.
        let geyser = self.target;
        if attaching && self.settles && self.enemy_in_sight(world, &kit.shooter.1) {
            self.target = self.enemy_target;
        }
        if (!attaching || self.target != geyser) && !saving {
            let m = if self.moves % self.shooter_every == 0 {
                self.raise_air_base(world, scripts)
                    .unwrap_or_else(|| self.drop_battle_unit(world, kit, scripts))
            } else {
                AiMove::Nothing
            };
            if !matches!(m, AiMove::Nothing) {
                return Some(m);
            }
        }
        self.target = geyser;
        if !self.allows("BUILD_BRIDGES") {
            return Some(AiMove::Nothing);
        }
        self.bridge_moves += 1;
        if self.bridge_moves % self.bridge_draw_rate.max(1) != 0 {
            return Some(AiMove::Nothing);
        }
        let leashed = self.settles && !attaching;
        Some(self.extend_bridge(world, leashed))
    }

    /// The mission's `aiMoneyRechargeRate`: so much Storm Power a minute,
    /// banked in integer units so the same ticks always give the same power.
    fn recharge(&mut self, world: &mut World) {
        if self.recharge_rate == 0 || world.out.contains(&self.owner) {
            return;
        }
        let per_minute =
            self.recharge_rate as u64 * world.cfg.ai.recharge_power_per_rate_per_minute as u64;
        let ticks_per_minute = 60 * world.cfg.sim.tick_hz as u64;
        if ticks_per_minute == 0 {
            return;
        }
        self.recharge_units += per_minute;
        let gain = self.recharge_units / ticks_per_minute;
        if gain > 0 {
            self.recharge_units -= gain * ticks_per_minute;
            let slot = self.owner as usize % world.cfg.sim.max_players;
            world.powers[slot] = world.powers[slot].saturating_add(gain as i32);
        }
    }

    /// Aim for the enemy, or first for that many unconnected geysers. Says
    /// whether the opponent is still attaching.
    fn choose_target(&mut self, world: &World) -> bool {
        if self.geyser_attachments == 0 || self.attached_geysers(world) >= self.geyser_attachments {
            self.target = self.next_round_island(world).unwrap_or(self.enemy_target);
            return false;
        }
        // The nearest by the way a bridge has to go; one it cannot get to is
        // no reason to hold back.
        let ends = self.frontier(world);
        let way = Way::new(world, ends.into_iter().flat_map(Self::beside));
        let next = world
            .structures
            .iter()
            .filter(|s| {
                Self::is_geyser(world, s)
                    && s.stock > 0
                    && !Self::geyser_attached(world, s, self.owner)
            })
            .filter_map(|s| {
                let shore = s.cells().flat_map(Self::beside);
                Some((shore.filter_map(|c| way.steps(c)).min()?, s.centre()))
            })
            .min()
            .map(|(_, c)| c);
        match next {
            Some(c) => {
                self.target = c;
                true
            }
            None => {
                self.target = self.enemy_target;
                false
            }
        }
    }

    /// The natural island the enemy target stands on.
    fn enemy_island(&self, world: &World) -> Option<usize> {
        world.island_at(self.enemy_target)
    }

    /// Whether one of the opponent's bridges touches that island.
    fn attached_to(&self, world: &World, island: usize) -> bool {
        world.bridge_owners.iter().any(|(&c, &o)| {
            o == self.owner && Self::beside(c).any(|n| world.islands[island].contains(n))
        })
    }

    fn beside(c: Cell) -> impl Iterator<Item = Cell> {
        [(0, -1), (1, 0), (0, 1), (-1, 0)]
            .into_iter()
            .map(move |(dx, dy)| c.offset(dx, dy))
    }

    /// `ENCIRCLE_ENEMY_ISLAND`: once a bridge touches the enemy's island,
    /// the nearest of the points off its shores and corners still to be
    /// reached.
    fn next_round_island(&mut self, world: &World) -> Option<Cell> {
        if !self.allows("ENCIRCLE_ENEMY_ISLAND") {
            return None;
        }
        let i = self.enemy_island(world)?;
        if !self.attached_to(world, i) {
            return None;
        }
        let xs = || world.islands[i].cells().map(|c| c.x);
        let ys = || world.islands[i].cells().map(|c| c.y);
        let (x0, x1) = (xs().min()?, xs().max()?);
        let (y0, y1) = (ys().min()?, ys().max()?);
        let m = world.cfg.ai.encircle_margin.max(1);
        let (cx, cy) = ((x0 + x1) / 2, (y0 + y1) / 2);
        let near = |p: Cell| {
            world
                .bridge_owners
                .iter()
                .filter(|(_, o)| **o == self.owner)
                .map(|(&c, _)| Self::distance(c, p))
                .min()
                .unwrap_or(i32::MAX)
        };
        let shores = [
            Cell::new(cx, y0 - m),
            Cell::new(x1 + m, y0 - m),
            Cell::new(x1 + m, cy),
            Cell::new(x1 + m, y1 + m),
            Cell::new(cx, y1 + m),
            Cell::new(x0 - m, y1 + m),
            Cell::new(x0 - m, cy),
            Cell::new(x0 - m, y0 - m),
        ];
        let away: Vec<(i32, Cell)> = shores
            .into_iter()
            .filter(|p| !self.circled.contains(p))
            .map(|p| (near(p), p))
            .collect();
        let next = away.iter().filter(|(d, _)| *d > m).min().map(|(_, p)| *p);
        self.circled
            .extend(away.iter().filter(|(d, _)| *d <= m).map(|(_, p)| *p));
        next
    }

    /// `REPEAT_SUCCESSFUL_DROPS`: remember where a shooter found a target.
    fn remember_successes(&mut self, world: &World) {
        if !self.allows("REPEAT_SUCCESSFUL_DROPS") {
            return;
        }
        for s in &world.structures {
            if s.owner == self.owner && s.target.is_some() && s.kind == self.shooter {
                self.proven
                    .entry(s.cell)
                    .or_insert(world.cfg.ai.repeat_drops);
            }
        }
    }

    /// Put a shooter back where one did well and has since fallen.
    fn repeat_a_drop(&mut self, world: &mut World, kit: &AiKit) -> Option<AiMove> {
        if !self.allows("REPEAT_SUCCESSFUL_DROPS") {
            return None;
        }
        let (kind, rules) = &kit.shooter;
        for (&at, left) in self.proven.iter_mut().filter(|(_, left)| **left > 0) {
            if world.structure_at(at).is_none()
                && world
                    .drop_structure_for(self.owner, kind, rules, at)
                    .is_ok()
            {
                *left -= 1;
                return Some(AiMove::Shooter {
                    kind: kind.clone(),
                    at,
                });
            }
        }
        None
    }

    /// Where the opponent's side of the map begins: its Altar, else its
    /// Temple.
    fn home(&self, world: &World) -> Option<Cell> {
        world
            .structures
            .iter()
            .find(|s| s.owner == self.owner && s.is_altar)
            .map(|s| s.centre())
            .or_else(|| {
                world
                    .structures
                    .iter()
                    .find(|s| s.owner == self.owner && s.is_temple)
                    .map(|s| s.centre())
            })
    }

    fn attached_geysers(&self, world: &World) -> u32 {
        world
            .structures
            .iter()
            .filter(|s| Self::is_geyser(world, s) && Self::geyser_attached(world, s, self.owner))
            .count() as u32
    }

    /// A geyser is its type, not merely a structure with stock: an emptied
    /// one is still attached.
    fn is_geyser(world: &World, structure: &crate::structure::Structure) -> bool {
        structure.kind.eq_ignore_ascii_case(&world.cfg.fort.geyser)
    }

    /// Whether one of the opponent's bridges touches this geyser's
    /// footprint.
    fn geyser_attached(world: &World, geyser: &crate::structure::Structure, owner: u8) -> bool {
        geyser.cells().any(|c| {
            [(0, -1), (1, 0), (0, 1), (-1, 0)]
                .iter()
                .any(|&(dx, dy)| world.bridge_owners.get(&c.offset(dx, dy)) == Some(&owner))
        })
    }

    /// Send a Transport carrying a priest to the nearest finished Altar of
    /// its owner. Altars are tried nearest first, then next move if the
    /// path is blocked.
    fn carry_priest_to_altar(&self, world: &mut World) -> Option<AiMove> {
        let carriers: Vec<usize> = world
            .units
            .iter()
            .enumerate()
            .filter(|(_, u)| {
                u.alive
                    && u.owner == self.owner
                    && u.is_transport
                    && u.carrying.is_some()
                    && !matches!(u.task, Task::Sacrifice { .. })
            })
            .map(|(i, _)| i)
            .collect();
        if carriers.is_empty() {
            return None;
        }
        let altars: Vec<usize> = world
            .structures
            .iter()
            .enumerate()
            .filter(|(_, s)| s.is_altar && s.owner == self.owner && s.complete())
            .map(|(i, _)| i)
            .collect();
        for u in carriers {
            let at = world.units[u].cell();
            let mut altars = altars.clone();
            altars.sort_by_key(|&a| (Self::distance(at, world.structures[a].centre()), a));
            for altar in altars {
                if world.order_sacrifice(u, altar) {
                    return Some(AiMove::Sacrifice { unit: u, altar });
                }
            }
        }
        None
    }

    /// Find an idle Transport and a stunned enemy priest (or a floating
    /// priest, if the Transport flies) and send the closest pair together.
    fn capture_a_priest(&self, world: &mut World) -> Option<AiMove> {
        let priests: Vec<usize> = world
            .units
            .iter()
            .enumerate()
            .filter(|(_, p)| {
                p.alive
                    && p.is_priest
                    && p.carried_by.is_none()
                    && p.invisible == 0
                    && world.hostile(p.owner, self.owner)
                    && (p.stunned || p.floating)
            })
            .map(|(i, _)| i)
            .collect();
        if priests.is_empty() {
            return None;
        }
        let transports: Vec<usize> = world
            .units
            .iter()
            .enumerate()
            .filter(|(_, u)| {
                u.alive
                    && u.owner == self.owner
                    && u.is_transport
                    && u.carrying.is_none()
                    && u.carried_by.is_none()
                    && !u.stunned
                    && u.task == Task::Idle
                    && !u.is_moving()
            })
            .map(|(i, _)| i)
            .collect();
        let mut pairs = Vec::new();
        for &unit in &transports {
            let at = world.units[unit].cell();
            for &priest in &priests {
                let p = &world.units[priest];
                if !p.stunned && !(p.floating && world.units[unit].is_air) {
                    continue;
                }
                pairs.push((Self::distance(at, p.cell()), unit, priest));
            }
        }
        pairs.sort_by_key(|&(distance, unit, priest)| (distance, unit, priest));
        for (_, unit, priest) in pairs {
            if world.order_capture(unit, priest) {
                return Some(AiMove::Capture { unit, priest });
            }
        }
        None
    }

    /// Keep the shooter and the generator in production wherever a
    /// Workshop of the opponent's allows; nothing happens without one.
    fn keep_in_production(&self, world: &mut World, kit: &AiKit, scripts: &Scripts) {
        for (kind, rules) in [&kit.shooter, &kit.generator] {
            if !world.in_production(self.owner, kind) {
                let _ = world.put_into_production(self.owner, kind, rules, scripts);
            }
        }
    }

    /// `STOP_COLLECTING_FROM_DANGEROUS_GEYSERS`: whoever is on the way to a
    /// geyser under an enemy's guns with empty hands turns back; those who
    /// carry a crystal bring it home first.
    fn leave_dangerous_geysers(&self, world: &mut World) {
        if !self.allows("STOP_COLLECTING_FROM_DANGEROUS_GEYSERS") {
            return;
        }
        for u in 0..world.units.len() {
            let unit = &world.units[u];
            let Task::Harvest {
                geyser,
                temple,
                carrying: 0,
                ..
            } = unit.task
            else {
                continue;
            };
            if !unit.alive || unit.owner != self.owner {
                continue;
            }
            let danger = world
                .structures
                .get(geyser)
                .is_some_and(|g| world.under_threat(self.owner, g.centre()));
            if !danger {
                continue;
            }
            let from = unit.cell();
            let mut home: Vec<Cell> = world
                .structures
                .get(temple)
                .map(|t| t.adjacent_cells())
                .unwrap_or_default();
            home.sort_by_key(|&c| (Self::distance(c, from), c));
            world.units[u].task = Task::Idle;
            world.units[u].path.clear();
            for c in home {
                if world.order_move(u, c) {
                    break;
                }
            }
        }
    }

    /// Who may be sent harvesting: every Transport, and with none left the
    /// High Priest himself (`USE_PRIEST_TO_COLLECT`).
    fn collects(&self, world: &World) -> impl Fn(&crate::unit::Unit) -> bool + use<> {
        let owner = self.owner;
        let mine = move |u: &crate::unit::Unit| u.alive && u.owner == owner;
        let priests = self.allows("USE_PRIEST_TO_COLLECT")
            && !world.units.iter().any(|u| mine(u) && u.is_transport);
        move |u| mine(u) && (u.is_transport || priests && u.is_priest && !u.stunned && !u.floating)
    }

    /// Idle Transports of the opponent go and harvest the nearest geyser
    /// with stock, up to the mission's `aiNCollectors`.
    fn send_idle_transports_harvesting(&self, world: &mut World) {
        if !self.allows("COLLECT_STORM_POWER") {
            return;
        }
        let has_temple = world
            .structures
            .iter()
            .any(|s| s.is_temple && s.owner == self.owner);
        if !has_temple {
            return;
        }
        let collects = self.collects(world);
        let mut collecting = world
            .units
            .iter()
            .filter(|u| collects(u) && matches!(u.task, Task::Harvest { .. }))
            .count() as u32;
        if self.collectors.is_some_and(|limit| collecting >= limit) {
            return;
        }
        let idle: Vec<usize> = world
            .units
            .iter()
            .enumerate()
            .filter(|(_, u)| {
                collects(u)
                    && u.carrying.is_none()
                    && u.carried_by.is_none()
                    && u.task == Task::Idle
                    && !u.is_moving()
            })
            .map(|(i, _)| i)
            .collect();
        let wary = self.allows("STOP_COLLECTING_FROM_DANGEROUS_GEYSERS");
        let safe: Vec<usize> = (0..world.structures.len())
            .filter(|&i| {
                let s = &world.structures[i];
                s.stock > 0 && !(wary && world.under_threat(self.owner, s.centre()))
            })
            .collect();
        for u in idle {
            if self.collectors.is_some_and(|limit| collecting >= limit) {
                break;
            }
            let at = world.units[u].cell();
            // A search for a way to a geyser nobody can walk to visits every
            // cell there is, so leave those out first.
            let on_foot = !world.units[u].is_air;
            let reach = if on_foot && !safe.is_empty() {
                world.reachable(at)
            } else {
                BTreeSet::new()
            };
            let mut geysers: Vec<usize> = safe
                .iter()
                .copied()
                .filter(|&g| {
                    let mut sides = world.structures[g].adjacent_cells().into_iter();
                    !on_foot || sides.any(|c| reach.contains(&c))
                })
                .collect();
            geysers.sort_by_key(|&i| Self::distance(world.structures[i].cell, at));
            for g in geysers {
                if world.order_harvest(u, g) {
                    collecting += 1;
                    break;
                }
            }
        }
    }

    fn distance(a: Cell, b: Cell) -> i32 {
        (a.x - b.x).abs() + (a.y - b.y).abs()
    }

    /// Cells of the opponent's ground that border the sky: island rims, the
    /// islets its units stand on, and open ends.
    fn frontier(&self, world: &World) -> Vec<Cell> {
        let mut out = Vec::new();
        for (i, island) in world.islands.iter().enumerate() {
            if world.island_owners.get(i).copied().flatten() != Some(self.owner) {
                continue;
            }
            for c in island.cells() {
                if [(0, -1), (1, 0), (0, 1), (-1, 0)]
                    .iter()
                    .any(|&(dx, dy)| !world.is_ground(c.offset(dx, dy)))
                {
                    out.push(c);
                }
            }
        }
        for (&c, &o) in &world.platform_owners {
            if o == self.owner && Self::beside(c).any(|n| !world.is_ground(n)) {
                out.push(c);
            }
        }
        out.extend(self.open_ends(world));
        let supplied = self.supplied(world);
        out.retain(|c| supplied(c));
        out
    }

    /// Whether the stream that builds things gets to a cell. A scenario may
    /// give an opponent outlying ground that nothing joins to its home:
    /// what is dropped off that stays a shell for good. An opponent with no
    /// source of the stream left goes by nothing but its ground.
    fn supplied(&self, world: &World) -> impl Fn(&Cell) -> bool + use<> {
        let reach = world.stream_reach(self.owner);
        move |c| reach.is_empty() || reach.contains(c)
    }

    /// The opponent's open bridge ends that the stream gets to.
    fn open_ends(&self, world: &World) -> Vec<Cell> {
        let supplied = self.supplied(world);
        world
            .bridge_owners
            .iter()
            .filter(|(c, o)| **o == self.owner && world.is_open_end(**c) && supplied(c))
            .map(|(&c, _)| c)
            .collect()
    }

    /// The sky a bridge heading for the target has to get to: round a
    /// geyser, along an island's shore, or the nearest to a target that is
    /// ground of another kind.
    fn landing(&self, world: &World) -> Vec<Cell> {
        let t = self.target;
        if let Some(s) = world.structure_at(t).filter(|s| Self::is_geyser(world, s)) {
            return s.cells().flat_map(Self::beside).collect();
        }
        if let Some(i) = world.island_at(t) {
            return world.islands[i].cells().flat_map(Self::beside).collect();
        }
        (0..32)
            .map(|r| {
                (-r..=r)
                    .flat_map(|dy| (-r..=r).map(move |dx| t.offset(dx, dy)))
                    .filter(|&c| Self::distance(c, t) == r && !world.is_ground(c))
                    .collect::<Vec<_>>()
            })
            .find(|ring| !ring.is_empty())
            .unwrap_or_default()
    }

    /// Place the piece and rotation that leaves the bridge the shortest way
    /// to the target, with an open end to carry on from. On a leash, that
    /// end must have room beside it for a generator within Energy, to follow
    /// and carry the line on.
    fn extend_bridge(&mut self, world: &mut World, leashed: bool) -> AiMove {
        let frontier = self.frontier(world);
        let leashed = leashed
            && world
                .structures
                .iter()
                .any(|s| s.owner == self.owner && s.produces.is_some());
        let lit = if leashed {
            self.powered_cells(world)
        } else {
            BTreeSet::new()
        };
        let way = Way::new(world, self.landing(world));
        let is_ground = |c: Cell| way.ground.is_ground(world, c);
        // How far the bridge has got. On a leash only an end a generator can
        // follow to counts, or one in a corner would hold up all the others.
        let mut current = frontier
            .iter()
            .filter(|&&c| {
                !leashed
                    || world.is_bridge(c)
                        && lit.contains(&c)
                        && Self::room_beside(is_ground, &lit, &[], c)
            })
            .flat_map(|&c| Self::beside(c))
            .filter_map(|c| way.steps(c))
            .min()
            .map_or(i32::MAX, |steps| steps + 1);
        let to_geyser = world
            .structure_at(self.target)
            .is_some_and(|s| Self::is_geyser(world, s));
        // `ATTACH_TO_ENEMY_ISLAND` off: the bridge may come close, not touch.
        // Nor may one going round it, for an end that touches is a dead end.
        let circling = !to_geyser && self.target != self.enemy_target;
        let mut keep_off = !self.allows("ATTACH_TO_ENEMY_ISLAND") || circling;
        if !to_geyser && !circling && self.arrived(world) {
            // An end that touches takes no gun: one who builds itself up
            // sees to it that there is another to fight from.
            if !leashed || self.has_firing_place(world, &lit) {
                return AiMove::Nothing;
            }
            current = i32::MAX;
            keep_off = true;
        }
        let touches_enemy = |world: &World, cells: &[Cell]| {
            cells.iter().flat_map(|&c| Self::beside(c)).any(|n| {
                world
                    .island_at(n)
                    .and_then(|i| world.island_owners.get(i).copied().flatten())
                    .is_some_and(|o| world.hostile(o, self.owner))
            })
        };
        // The same cells come up for many pieces: remember what they are.
        // Only looked up, never walked, so the order does not matter.
        let mut roomy: HashMap<Cell, bool> = HashMap::new();
        let mut tried = BTreeSet::new();
        let anchors: Vec<(Cell, i32)> = frontier
            .iter()
            .flat_map(|&f| Self::beside(f))
            .filter(|&a| tried.insert(a))
            .filter_map(|a| Some((a, way.steps(a)?)))
            .collect();
        // By the steps left, then for a piece that arrives one that leaves
        // an end to go on from.
        let mut best: Option<((i32, bool), usize, Piece, Cell)> = None;
        for (slot, piece) in self.queue.slots.iter().enumerate() {
            let mut p = piece.clone();
            for _ in 0..4 {
                let length = p.cells.len() as i32;
                for &(anchor, steps) in &anchors {
                    // A piece shortens the way by no more than its length.
                    let least = ((steps - length).max(0), false);
                    if least.0 >= current {
                        continue;
                    }
                    if best.as_ref().is_some_and(|b| least >= b.0) {
                        continue;
                    }
                    for &(ox, oy) in &p.cells {
                        let origin = anchor.offset(-ox, -oy);
                        let cells = p.cells_at(origin);
                        if cells.iter().any(|&c| is_ground(c)) {
                            continue;
                        }
                        let left = |c: Cell| way.steps(c).map(|steps| (steps, c));
                        let Some(nearest) = cells.iter().filter_map(|&c| left(c)).min() else {
                            continue;
                        };
                        let open = cells
                            .iter()
                            .filter(|&&c| {
                                let joined = Self::beside(c)
                                    .filter(|n| cells.contains(n) || is_ground(*n))
                                    .count();
                                joined == 1
                            })
                            .filter_map(|&c| left(c))
                            .min();
                        let arrives = nearest.0 == 0;
                        let (score, end) = match open {
                            Some((steps, end)) if !arrives => ((steps, false), end),
                            None if !arrives => continue,
                            open => ((0, open.is_none()), nearest.1),
                        };
                        // The cheap questions first: most sites are no
                        // better than the best so far.
                        if score.0 >= current
                            || best.as_ref().is_some_and(|b| score >= b.0)
                            || leashed
                                && !(*roomy.entry(end).or_insert_with(|| {
                                    Self::room_beside(is_ground, &lit, &[], end)
                                }) && Self::room_beside(is_ground, &lit, &cells, end))
                            || world.can_place_piece(&cells).is_err()
                            || keep_off && touches_enemy(world, &cells)
                        {
                            continue;
                        }
                        best = Some((score, slot, p.clone(), origin));
                    }
                }
                p = p.rotated();
            }
        }
        let Some((_, slot, piece, origin)) = best else {
            if !to_geyser && self.arrived(world) {
                // Nothing gets nearer: leave this side of the island be.
                if circling {
                    self.circled.insert(self.target);
                }
                return AiMove::Nothing;
            }
            // On a leash it may be the generator that is wanting, and the
            // Storm Power for it.
            let broke = world
                .types
                .get(&self.generator.to_lowercase())
                .is_some_and(|g| self.power(world) < g.cost);
            self.stalled = self.stalled.saturating_add(1);
            if leashed && (broke || self.stalled <= self.shooter_every) {
                return AiMove::Nothing;
            }
            return self.lay_aside(world, &way);
        };
        self.stalled = 0;
        self.lay(world, slot, &piece, origin)
    }

    /// Whether a gun could go up beside an open end within Energy and reach
    /// something of an enemy's from there.
    fn has_firing_place(&self, world: &World, lit: &BTreeSet<Cell>) -> bool {
        let range = world
            .types
            .get(&self.shooter.to_lowercase())
            .map_or(0, |r| r.range);
        self.open_ends(world).iter().any(|&e| {
            lit.contains(&e)
                && world.structures.iter().any(|s| {
                    world.hostile(s.owner, self.owner) && s.max_hp > 0 && s.distance_to(e) <= range
                })
        })
    }

    /// Get rid of a piece that is of no use, for the next one on offer: on
    /// the opponent's own shore, as far out of the way as can be.
    fn lay_aside(&mut self, world: &mut World, way: &Way) -> AiMove {
        let mut shore: Vec<(i32, Cell)> = self
            .frontier(world)
            .into_iter()
            .filter(|&c| world.is_land(c))
            .flat_map(Self::beside)
            .filter_map(|c| Some((way.steps(c)?, c)))
            .collect();
        shore.sort_by_key(|&(steps, c)| (std::cmp::Reverse(steps), c));
        shore.dedup();
        let slot = self.bridge_moves as usize % self.queue.slots.len().max(1);
        let Some(piece) = self.queue.slots.get(slot).cloned() else {
            return AiMove::Nothing;
        };
        for (_, at) in shore {
            for &(ox, oy) in &piece.cells {
                let origin = at.offset(-ox, -oy);
                if world.can_place_piece(&piece.cells_at(origin)).is_ok() {
                    return self.lay(world, slot, &piece, origin);
                }
            }
        }
        AiMove::Nothing
    }

    fn lay(&mut self, world: &mut World, slot: usize, piece: &Piece, origin: Cell) -> AiMove {
        let cells = piece.cells_at(origin);
        let harden = world.cfg.ticks(world.cfg.bridges.harden_seconds);
        let fresh =
            world.cfg.bridges.harden_seconds > 0.0 && self.queue.fresh(slot, world.tick, harden);
        if world.place_piece_as(self.owner, &cells, fresh).is_err() {
            return AiMove::Nothing;
        }
        self.queue.refill(slot, world.tick);
        AiMove::Piece {
            name: piece.name.clone(),
            at: origin,
        }
    }

    /// Whether the bridge has got to the enemy's island: touching it, or
    /// beside it when the mission forbids touching.
    fn arrived(&self, world: &World) -> bool {
        let Some(i) = self.enemy_island(world) else {
            return false;
        };
        if self.allows("ATTACH_TO_ENEMY_ISLAND") {
            return self.attached_to(world, i);
        }
        let m = world.cfg.ai.encircle_margin.max(1);
        world.bridge_owners.iter().any(|(&c, &o)| {
            o == self.owner
                && (-m..=m).any(|dy| (-m..=m).any(|dx| world.islands[i].contains(c.offset(dx, dy))))
        })
    }

    /// Whether the open ends nearest the enemy have something to shoot at.
    fn enemy_in_sight(&self, world: &World, gun: &TypeRules) -> bool {
        let mut ends = self.open_ends(world);
        ends.sort_by_key(|&c| Self::distance(c, self.enemy_target));
        ends.iter().take(3).any(|&e| self.prey_near(world, e, gun))
    }

    /// Drop the shooter at the open end nearest the target; when every site
    /// lacks Energy, drop the generator at the nearest site that has it,
    /// so the line of batteries follows the bridge.
    fn drop_battle_unit(&mut self, world: &mut World, kit: &AiKit, scripts: &Scripts) -> AiMove {
        if let Some(m) = self.repeat_a_drop(world, kit) {
            return m;
        }
        let mut ends = self.open_ends(world);
        ends.sort_by_key(|&c| Self::distance(c, self.target));
        if self.settles {
            // A bridge to a geyser may have run on ahead of the Energy.
            let lit = self.powered_cells(world);
            ends.sort_by_key(|c| !lit.contains(c));
        }
        let (kind, rules) = &kit.shooter;
        // One who builds itself up spends nothing on guns with nothing to
        // shoot at: the Energy line goes forward first.
        if self.settles
            && !ends
                .iter()
                .take(3)
                .any(|&e| self.prey_near(world, e, rules))
        {
            let stride = if self.stalled > 0 {
                1
            } else {
                world.cfg.ai.generator_stride
            };
            return self
                .advance_energy(world, 1, stride, kit, scripts)
                .unwrap_or(AiMove::Nothing);
        }
        let mut refused: Vec<DropError> = Vec::new();
        for end in ends.iter().take(3) {
            match self.drop_near(world, *end, kind, rules) {
                Ok(at) => {
                    return AiMove::Shooter {
                        kind: kind.clone(),
                        at,
                    };
                }
                Err(Some(e)) => refused.push(e),
                Err(None) => {}
            }
        }
        let mut why = refused.first().map(|e| e.to_string());
        if refused
            .iter()
            .any(|e| matches!(e, DropError::NotEnoughEnergy { .. }))
        {
            // Chain batteries from the Temple over the island and along the
            // bridge: the site nearest the target that Energy reaches.
            let need = rules.energy.map_or(1, |n| n.total()).max(1) as usize;
            if let Some(m) = self.advance_energy(world, need, 0, kit, scripts) {
                return m;
            }
            why = why.map(|w| format!("{w}; no site for a {} either", kit.generator.0));
        }
        match why {
            Some(why) => AiMove::Refused {
                kind: kind.clone(),
                why,
            },
            None => AiMove::Nothing,
        }
    }

    /// Try the sites around an open end nearest the target first. `Err(None)`
    /// means no site fits at all; `Err(Some(e))` the rule that refused the best.
    fn drop_near(
        &self,
        world: &mut World,
        end: Cell,
        kind: &str,
        rules: &TypeRules,
    ) -> Result<Cell, Option<DropError>> {
        let mut spots = Vec::new();
        for dy in -self.shooter_reach..=self.shooter_reach {
            for dx in -self.shooter_reach..=self.shooter_reach {
                let at = end.offset(dx, dy);
                if world.can_drop(rules, at).is_ok() {
                    spots.push(at);
                }
            }
        }
        // `CONCENTRATE_FIRE`: rather where it shares a target with a gun
        // already standing.
        let engaged: Vec<Cell> = if self.allows("CONCENTRATE_FIRE") && rules.range > 0 {
            world
                .structures
                .iter()
                .filter(|t| world.hostile(t.owner, self.owner) && t.max_hp > 0)
                .map(|t| t.centre())
                .filter(|&c| {
                    world
                        .structures
                        .iter()
                        .any(|s| s.owner == self.owner && s.reaches(c))
                })
                .collect()
        } else {
            Vec::new()
        };
        let joins = |at: Cell| {
            let probe = crate::structure::Structure::new(
                "",
                at,
                rules.foot_x,
                rules.foot_y,
                crate::rules::Walk::Free,
            );
            engaged.iter().any(|&c| {
                probe.distance_to(c) <= rules.range && (!rules.cardinal_only || probe.in_line(c))
            })
        };
        spots.sort_by_key(|&c| (!joins(c), Self::distance(c, self.target)));
        let mut first = None;
        for at in spots {
            match world.drop_structure_for(self.owner, kind, rules, at) {
                Ok(_) => return Ok(at),
                Err(e) => first = first.or(Some(e)),
            }
        }
        Err(first)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_config;
    use crate::island::IslandMap;
    use crate::script::test_scripts;

    #[test]
    fn opponent_bridges_towards_the_target_and_drops_shooters() {
        let mut cfg = test_config();
        cfg.ai.move_seconds = 10.0 / cfg.sim.tick_hz as f64;
        let mut ai = Ai::new(1, Cell::new(2, 2), &cfg);
        let mut w = World::new(cfg);
        w.push_island(IslandMap::rect(Cell::new(0, 0), 6, 6), 0);
        w.push_island(IslandMap::rect(Cell::new(20, 0), 6, 6), 1);
        w.powers[1] = 5000;
        let scripts = test_scripts();
        let thrower = TypeRules {
            foot_x: 3,
            foot_y: 3,
            creates_island: true,
            may_drop_on_rim: true,
            max_hit_points: 400,
            range: 8,
            hp_per_sec: 12,
            damage_per_shot: 12,
            ..TypeRules::plain()
        };
        let battery = TypeRules {
            foot_x: 2,
            foot_y: 2,
            creates_island: true,
            may_drop_on_rim: true,
            max_hit_points: 200,
            ..TypeRules::plain()
        };
        let kit = AiKit {
            shooter: ("sunarcher".into(), thrower),
            generator: ("sunbattery".into(), battery),
        };
        let mut pieces = 0;
        let mut shooters = 0;
        for _ in 0..600 {
            w.step(&scripts);
            match ai.tick(&mut w, &kit, &scripts) {
                Some(AiMove::Piece { .. }) => pieces += 1,
                Some(AiMove::Shooter { .. }) => shooters += 1,
                _ => {}
            }
        }
        assert!(pieces >= 10, "placed {pieces} pieces");
        assert!(shooters >= 1, "dropped {shooters} shooters");
        let closest = w
            .bridge_owners
            .keys()
            .map(|c| Ai::distance(*c, Cell::new(2, 2)))
            .min()
            .unwrap();
        assert!(closest < 14, "bridge got within {closest} of the target");
        assert!(w.bridge_owners.values().all(|&o| o == 1));
        assert!(
            w.structures
                .iter()
                .any(|s| s.owner == 1 && s.kind == "sunarcher")
        );
    }

    #[test]
    fn opponent_captures_a_stunned_priest_and_sacrifices_him() {
        let mut cfg = test_config();
        cfg.ai.move_seconds = 1.0 / cfg.sim.tick_hz as f64;
        let mut ai = Ai::new(1, Cell::new(8, 3), &cfg);
        let mut w = World::new(cfg);
        w.push_island(IslandMap::rect(Cell::new(0, 0), 14, 8), 1);
        w.powers[1] = 1000;
        w.energy_enforced = false;
        let altar = TypeRules {
            foot_x: 3,
            foot_y: 3,
            is_altar: true,
            may_drop_on_rim: true,
            max_hit_points: 1000,
            cost: 500,
            ..TypeRules::plain()
        };
        let a = w
            .drop_structure_for(1, "dais", &altar, Cell::new(8, 3))
            .unwrap();
        let priest = TypeRules {
            is_unit: true,
            is_priest: true,
            max_hit_points: 100,
            threat: 25,
            speed: 1.8,
            ..TypeRules::plain()
        };
        let p = w
            .spawn_unit_for(0, "priest", &priest, Cell::new(11, 5))
            .unwrap();
        let golem = TypeRules {
            is_unit: true,
            is_transport: true,
            max_hit_points: 50,
            speed: 3.0,
            ..TypeRules::plain()
        };
        let g = w
            .spawn_unit_for(1, "sunwalker", &golem, Cell::new(1, 5))
            .unwrap();
        let scripts = test_scripts();
        assert!(!w.units[p].stunned);
        w.damage_unit(p, 50);
        w.step(&scripts);
        assert!(w.units[p].stunned, "half health stuns the priest");
        let kit = AiKit {
            shooter: ("sunarcher".into(), TypeRules::plain()),
            generator: ("sunbattery".into(), TypeRules::plain()),
        };
        let (mut captured, mut sacrificed) = (false, false);
        for _ in 0..2000 {
            w.step(&scripts);
            match ai.tick(&mut w, &kit, &scripts) {
                Some(AiMove::Capture { priest, .. }) if priest == p => captured = true,
                Some(AiMove::Sacrifice { altar, .. }) if altar == a => sacrificed = true,
                _ => {}
            }
            if !w.units[p].alive {
                break;
            }
        }
        assert!(captured, "the opponent went for the stunned priest");
        assert!(sacrificed, "and carried him to its finished Altar");
        assert!(!w.units[p].alive, "the priest was sacrificed");
        assert_eq!(w.units[g].carrying, None);
    }

    #[test]
    fn a_flying_transport_takes_a_floating_priest() {
        use crate::unit::Pos;
        let cfg = test_config();
        let ai = Ai::new(1, Cell::new(4, 4), &cfg);
        let mut w = World::new(cfg);
        w.push_island(IslandMap::rect(Cell::new(0, 0), 14, 8), 1);
        let priest = TypeRules {
            is_unit: true,
            is_priest: true,
            max_hit_points: 100,
            speed: 1.8,
            ..TypeRules::plain()
        };
        let p = w
            .spawn_unit_for(0, "priest", &priest, Cell::new(11, 5))
            .unwrap();
        w.units[p].floating = true;
        w.units[p].pos = Pos::cell_centre(Cell::new(20, 5), w.subcell());
        let balloon = TypeRules {
            is_unit: true,
            is_air: true,
            is_transport: true,
            max_hit_points: 150,
            speed: 4.0,
            ..TypeRules::plain()
        };
        let b = w
            .spawn_unit_for(1, "sunballoon", &balloon, Cell::new(1, 5))
            .unwrap();
        assert_eq!(
            ai.capture_a_priest(&mut w),
            Some(AiMove::Capture { unit: b, priest: p })
        );
        assert_eq!(w.units[b].task, Task::Capture { priest: p });
    }

    #[test]
    fn opponent_leaves_a_healthy_priest_alone() {
        let mut cfg = test_config();
        cfg.ai.move_seconds = 1.0 / cfg.sim.tick_hz as f64;
        let mut ai = Ai::new(1, Cell::new(4, 4), &cfg);
        let mut w = World::new(cfg);
        w.push_island(IslandMap::rect(Cell::new(0, 0), 14, 8), 1);
        let priest = TypeRules {
            is_unit: true,
            is_priest: true,
            max_hit_points: 100,
            speed: 1.8,
            ..TypeRules::plain()
        };
        let p = w
            .spawn_unit_for(0, "priest", &priest, Cell::new(11, 5))
            .unwrap();
        let golem = TypeRules {
            is_unit: true,
            is_transport: true,
            max_hit_points: 50,
            speed: 3.0,
            ..TypeRules::plain()
        };
        w.spawn_unit_for(1, "sunwalker", &golem, Cell::new(1, 5))
            .unwrap();
        let scripts = test_scripts();
        let kit = AiKit {
            shooter: ("sunarcher".into(), TypeRules::plain()),
            generator: ("sunbattery".into(), TypeRules::plain()),
        };
        for _ in 0..300 {
            w.step(&scripts);
            assert!(!matches!(
                ai.tick(&mut w, &kit, &scripts),
                Some(AiMove::Capture { .. })
            ));
        }
        assert!(w.units[p].alive && w.units[p].carrying.is_none());
    }

    #[test]
    fn opponent_chains_generators_when_its_shooters_need_energy() {
        use crate::rules::EnergyNeed;
        use islefall_data::isle::Theme;
        let mut cfg = test_config();
        cfg.ai.move_seconds = 10.0 / cfg.sim.tick_hz as f64;
        let mut ai = Ai::new(1, Cell::new(2, 2), &cfg);
        let mut w = World::new(cfg);
        w.push_island(IslandMap::rect(Cell::new(0, 0), 6, 6), 0);
        w.push_island(IslandMap::rect(Cell::new(30, 0), 8, 8), 1);
        let scripts = test_scripts();
        let temple = TypeRules {
            foot_x: 2,
            foot_y: 2,
            is_temple: true,
            produces: Some(Theme::Sun),
            ..TypeRules::plain()
        };
        let workshop = TypeRules {
            foot_x: 2,
            foot_y: 2,
            is_workshop: true,
            theme: Theme::Sun,
            ..TypeRules::plain()
        };
        w.drop_structure_for(1, "residence", &temple, Cell::new(32, 2))
            .unwrap();
        w.drop_structure_for(1, "sunfactory", &workshop, Cell::new(35, 5))
            .unwrap();
        w.powers[1] = 20_000;
        w.energy_enforced = true;
        let need = Some(EnergyNeed {
            theme: Theme::Sun,
            themed: 0,
            any: 1,
        });
        let thrower = TypeRules {
            foot_x: 3,
            foot_y: 3,
            creates_island: true,
            may_drop_on_rim: true,
            max_hit_points: 400,
            range: 8,
            hp_per_sec: 12,
            damage_per_shot: 12,
            energy: need,
            cost: 250,
            ..TypeRules::plain()
        };
        let battery = TypeRules {
            foot_x: 2,
            foot_y: 2,
            creates_island: true,
            may_drop_on_rim: true,
            max_hit_points: 200,
            produces: Some(Theme::Sun),
            energy: need,
            cost: 300,
            ..TypeRules::plain()
        };
        let kit = AiKit {
            shooter: ("sunarcher".into(), thrower),
            generator: ("sunbattery".into(), battery),
        };
        let (mut shooters, mut generators) = (0, 0);
        for _ in 0..1500 {
            w.step(&scripts);
            match ai.tick(&mut w, &kit, &scripts) {
                Some(AiMove::Shooter { .. }) => shooters += 1,
                Some(AiMove::Generator { .. }) => generators += 1,
                _ => {}
            }
        }
        assert!(
            generators >= 1,
            "a battery went down to feed the line ({generators})"
        );
        assert!(shooters >= 1, "and shooters followed ({shooters})");
        assert!(
            w.structures
                .iter()
                .any(|s| s.owner == 1 && s.slots > 0 && s.production.len() == 2),
            "both types in production"
        );
    }

    fn harvesting_world() -> (World, Ai, AiKit, Scripts) {
        let cfg = test_config();
        let mut w = World::new(cfg.clone());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 14, 8), 1);
        let temple = TypeRules {
            foot_x: 2,
            foot_y: 2,
            is_temple: true,
            ..TypeRules::plain()
        };
        w.drop_structure_for(1, "residence", &temple, Cell::new(2, 2))
            .unwrap();
        let geyser = TypeRules {
            foot_x: 3,
            foot_y: 3,
            cost: 500,
            is_geyser: true,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        w.drop_structure_for(1, "geyser", &geyser, Cell::new(11, 5))
            .unwrap();
        w.powers[1] = 10_000;
        let transport = TypeRules {
            is_unit: true,
            is_transport: true,
            max_hit_points: 50,
            speed: 3.0,
            ..TypeRules::plain()
        };
        for x in [2, 4, 6, 8] {
            w.spawn_unit_for(1, "sunwalker", &transport, Cell::new(x, 6))
                .unwrap();
        }
        let ai = Ai::new(1, Cell::new(0, 0), &cfg);
        let kit = AiKit {
            shooter: ("sunarcher".into(), TypeRules::plain()),
            generator: ("sunbattery".into(), TypeRules::plain()),
        };
        (w, ai, kit, test_scripts())
    }

    #[test]
    fn opponent_keeps_only_the_missions_number_of_collectors_harvesting() {
        let (mut w, mut ai, _, _) = harvesting_world();
        ai.collectors = Some(2);
        ai.send_idle_transports_harvesting(&mut w);
        let collecting = w
            .units
            .iter()
            .filter(|u| matches!(u.task, Task::Harvest { .. }))
            .count();
        assert_eq!(collecting, 2, "two Transports, as aiCollectors says");
    }

    #[test]
    fn a_mission_can_turn_off_collecting_storm_power() {
        let (mut w, mut ai, _, _) = harvesting_world();
        ai.disabled.insert("COLLECT_STORM_POWER".into());
        ai.send_idle_transports_harvesting(&mut w);
        assert!(
            w.units
                .iter()
                .all(|u| !matches!(u.task, Task::Harvest { .. })),
            "no Transport went harvesting"
        );
    }

    /// An enemy gun at `at`, reaching `range` cells.
    fn enemy_gun(w: &mut World, at: Cell, range: i32) -> usize {
        let gun = TypeRules {
            foot_x: 3,
            foot_y: 3,
            range,
            hp_per_sec: 1,
            damage_per_shot: 1,
            max_hit_points: 400,
            ..TypeRules::plain()
        };
        w.energy_enforced = false;
        w.powers[0] = 10_000;
        w.drop_structure_for(0, "sunarcher", &gun, at).unwrap()
    }

    fn harvesters(w: &World) -> usize {
        w.units
            .iter()
            .filter(|u| matches!(u.task, Task::Harvest { .. }))
            .count()
    }

    #[test]
    fn transports_keep_away_from_a_geyser_under_enemy_guns() {
        let (mut w, mut ai, _, _) = harvesting_world();
        w.push_island(IslandMap::rect(Cell::new(20, 0), 6, 6), 0);
        ai.send_idle_transports_harvesting(&mut w);
        assert_eq!(harvesters(&w), 4, "nothing threatens the geyser yet");
        enemy_gun(&mut w, Cell::new(23, 4), 12);
        ai.leave_dangerous_geysers(&mut w);
        ai.send_idle_transports_harvesting(&mut w);
        assert_eq!(harvesters(&w), 0, "the gun reaches it: everyone turns back");
        ai.disabled
            .insert("STOP_COLLECTING_FROM_DANGEROUS_GEYSERS".into());
        for u in &mut w.units {
            u.path.clear();
        }
        for _ in 0..200 {
            w.step(&test_scripts());
        }
        ai.send_idle_transports_harvesting(&mut w);
        ai.leave_dangerous_geysers(&mut w);
        assert!(harvesters(&w) > 0, "unless the mission makes them careless");
    }

    #[test]
    fn the_priest_collects_only_when_no_transport_is_left() {
        let (mut w, mut ai, _, _) = harvesting_world();
        let priest = TypeRules {
            is_unit: true,
            is_priest: true,
            max_hit_points: 100,
            speed: 1.8,
            ..TypeRules::plain()
        };
        let p = w
            .spawn_unit_for(1, "priest", &priest, Cell::new(6, 3))
            .unwrap();
        ai.send_idle_transports_harvesting(&mut w);
        assert_eq!(w.units[p].task, Task::Idle, "the Transports do the work");
        for u in w.units.iter_mut().filter(|u| u.is_transport) {
            u.alive = false;
        }
        ai.disabled.insert("USE_PRIEST_TO_COLLECT".into());
        ai.send_idle_transports_harvesting(&mut w);
        assert_eq!(w.units[p].task, Task::Idle, "the mission forbids it");
        ai.disabled.clear();
        ai.send_idle_transports_harvesting(&mut w);
        assert!(matches!(w.units[p].task, Task::Harvest { .. }));
    }

    /// An opponent of a small enemy island, bridging every tick.
    fn siege(disabled: &[&str]) -> (World, Ai) {
        let mut cfg = test_config();
        cfg.ai.move_seconds = 1.0 / cfg.sim.tick_hz as f64;
        // Bridges here stay as they are laid.
        cfg.bridges.harden_seconds = 0.0;
        let mut ai = Ai::new(1, Cell::new(4, 4), &cfg);
        ai.disabled = disabled.iter().map(|s| s.to_string()).collect();
        let mut w = World::new(cfg);
        w.push_island(IslandMap::rect(Cell::new(0, 0), 9, 9), 0);
        w.push_island(IslandMap::rect(Cell::new(20, 0), 6, 9), 1);
        let kit = AiKit {
            shooter: ("sunarcher".into(), TypeRules::plain()),
            generator: ("sunbattery".into(), TypeRules::plain()),
        };
        let scripts = test_scripts();
        for _ in 0..600 {
            w.step(&scripts);
            ai.tick(&mut w, &kit, &scripts);
        }
        (w, ai)
    }

    fn nearest(w: &World, to: Cell) -> i32 {
        w.bridge_owners
            .keys()
            .map(|&c| Ai::distance(c, to))
            .min()
            .unwrap_or(i32::MAX)
    }

    #[test]
    fn the_opponent_bridges_round_the_enemys_island_unless_told_not_to() {
        let (w, ai) = siege(&[]);
        assert!(ai.attached_to(&w, 0));
        let far_shore = Cell::new(-3, 4);
        assert!(
            nearest(&w, far_shore) <= 3,
            "the bridge came round to the far shore: {}",
            nearest(&w, far_shore)
        );
        let (w, ai) = siege(&["ENCIRCLE_ENEMY_ISLAND"]);
        assert!(ai.attached_to(&w, 0), "it still attaches");
        assert!(nearest(&w, far_shore) > 6, "but stays on its own side");
    }

    #[test]
    fn a_mission_can_forbid_touching_the_enemys_island() {
        let (w, ai) = siege(&["ATTACH_TO_ENEMY_ISLAND", "ENCIRCLE_ENEMY_ISLAND"]);
        assert!(!ai.attached_to(&w, 0));
        assert!(ai.arrived(&w), "the bridge came up to it all the same");
    }

    #[test]
    fn a_shooter_that_did_well_is_put_back_where_it_stood() {
        let (mut w, mut ai, mut kit, _) = harvesting_world();
        w.energy_enforced = false;
        kit.shooter.1 = TypeRules {
            range: 8,
            hp_per_sec: 1,
            damage_per_shot: 1,
            max_hit_points: 100,
            ..TypeRules::plain()
        };
        let at = Cell::new(6, 2);
        let i = w
            .drop_structure_for(1, "sunarcher", &kit.shooter.1, at)
            .unwrap();
        ai.remember_successes(&w);
        assert!(ai.proven.is_empty(), "it has not fired at anything");
        w.structures[i].target = Some(crate::structure::Aim::Unit(0));
        ai.remember_successes(&w);
        assert_eq!(ai.repeat_a_drop(&mut w, &kit), None, "it still stands");
        w.structures.remove(i);
        let back = Some(AiMove::Shooter {
            kind: "sunarcher".into(),
            at,
        });
        for _ in 0..w.cfg.ai.repeat_drops {
            assert_eq!(ai.repeat_a_drop(&mut w, &kit), back);
            w.structures.pop();
        }
        assert_eq!(ai.repeat_a_drop(&mut w, &kit), None, "enough is enough");
    }

    #[test]
    fn a_shooter_goes_where_it_shares_a_target() {
        let shooter = TypeRules {
            range: 7,
            hp_per_sec: 1,
            damage_per_shot: 1,
            max_hit_points: 100,
            ..TypeRules::plain()
        };
        let site = |careless: bool| {
            let cfg = test_config();
            let mut ai = Ai::new(1, Cell::new(20, 2), &cfg);
            if careless {
                ai.disabled.insert("CONCENTRATE_FIRE".into());
            }
            let mut w = World::new(cfg);
            w.push_island(IslandMap::rect(Cell::new(0, 0), 20, 14), 1);
            w.push_island(IslandMap::rect(Cell::new(0, 16), 8, 6), 0);
            w.energy_enforced = false;
            w.powers[1] = 10_000;
            // The enemy's gun below, under fire from one of ours already.
            enemy_gun(&mut w, Cell::new(5, 19), 1);
            w.drop_structure_for(1, "sunarcher", &shooter, Cell::new(4, 12))
                .unwrap_or_else(|e| panic!("{e}"));
            ai.drop_near(&mut w, Cell::new(8, 12), "sunarcher", &shooter)
                .unwrap()
        };
        let (close, alone) = (site(false), site(true));
        let target = Cell::new(4, 18);
        let away = |c: Cell| (c.x - target.x).abs().max((c.y - target.y).abs());
        assert!(away(alone) > 7, "nearest its own goal otherwise: {alone:?}");
        assert!(
            away(close) <= 7,
            "it joins the gun already firing: {close:?}"
        );
    }

    #[test]
    fn a_mission_can_turn_off_bridge_building() {
        let mut cfg = test_config();
        cfg.ai.move_seconds = 1.0 / cfg.sim.tick_hz as f64;
        let mut ai = Ai::new(1, Cell::new(40, 2), &cfg);
        ai.disabled.insert("BUILD_BRIDGES".into());
        let mut w = World::new(cfg);
        w.push_island(IslandMap::rect(Cell::new(0, 0), 6, 6), 1);
        w.powers[1] = 10_000;
        let kit = AiKit {
            shooter: ("sunarcher".into(), TypeRules::plain()),
            generator: ("sunbattery".into(), TypeRules::plain()),
        };
        let scripts = test_scripts();
        for _ in 0..120 {
            w.step(&scripts);
            assert!(!matches!(
                ai.tick(&mut w, &kit, &scripts),
                Some(AiMove::Piece { .. })
            ));
        }
        assert!(w.bridge_owners.is_empty(), "no bridge was drawn");
    }

    #[test]
    fn the_missions_money_recharge_rate_adds_storm_power_each_minute() {
        let cfg = test_config();
        let per_minute = cfg.ai.recharge_power_per_rate_per_minute;
        let mut w = World::new(cfg.clone());
        let mut ai = Ai::new(1, Cell::new(0, 0), &cfg);
        ai.every = u32::MAX;
        ai.recharge_rate = 8;
        let before = w.powers[1];
        let kit = AiKit {
            shooter: ("sunarcher".into(), TypeRules::plain()),
            generator: ("sunbattery".into(), TypeRules::plain()),
        };
        let scripts = test_scripts();
        for _ in 0..(60 * cfg.sim.tick_hz) {
            ai.tick(&mut w, &kit, &scripts);
        }
        assert_eq!(
            w.powers[1] - before,
            8 * per_minute as i32,
            "eight points, one minute"
        );
    }

    #[test]
    fn opponent_attaches_to_geysers_before_heading_for_the_enemy() {
        let mut cfg = test_config();
        cfg.ai.move_seconds = 1.0 / cfg.sim.tick_hz as f64;
        let mut ai = Ai::new(1, Cell::new(40, 2), &cfg);
        ai.geyser_attachments = 1;
        let mut w = World::new(cfg);
        w.push_island(IslandMap::rect(Cell::new(0, 0), 6, 6), 1);
        w.push_island(IslandMap::rect(Cell::new(18, 0), 4, 4), 0);
        w.energy_enforced = false;
        let geyser = TypeRules {
            foot_x: 3,
            foot_y: 3,
            cost: 500,
            is_geyser: true,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        w.drop_structure_for(0, "geyser", &geyser, Cell::new(21, 3))
            .unwrap();
        w.powers[1] = 10_000;
        let kit = AiKit {
            shooter: ("sunarcher".into(), TypeRules::plain()),
            generator: ("sunbattery".into(), TypeRules::plain()),
        };
        let scripts = test_scripts();
        for _ in 0..800 {
            w.step(&scripts);
            ai.tick(&mut w, &kit, &scripts);
        }
        assert!(
            ai.attached_geysers(&w) >= 1,
            "the bridge reached the geyser"
        );
        assert!(
            w.bridge_owners.values().any(|&o| o == 1),
            "and the opponent built it"
        );
    }

    #[test]
    fn the_missions_bridge_rate_slows_the_opponents_bridge() {
        fn pieces(rate: u32) -> usize {
            let mut cfg = test_config();
            cfg.ai.move_seconds = 1.0 / cfg.sim.tick_hz as f64;
            let mut ai = Ai::new(1, Cell::new(200, 2), &cfg);
            ai.bridge_draw_rate = rate;
            let mut w = World::new(cfg);
            w.push_island(IslandMap::rect(Cell::new(0, 0), 6, 6), 1);
            w.powers[1] = 10_000;
            let kit = AiKit {
                shooter: ("sunarcher".into(), TypeRules::plain()),
                generator: ("sunbattery".into(), TypeRules::plain()),
            };
            let scripts = test_scripts();
            for _ in 0..400 {
                w.step(&scripts);
                ai.tick(&mut w, &kit, &scripts);
            }
            w.bridge_owners.values().filter(|&&o| o == 1).count()
        }
        let fast = pieces(1);
        let slow = pieces(8);
        assert!(
            fast > slow,
            "a rate of 1 drew {fast} pieces, a rate of 8 drew {slow}"
        );
    }
}

/// The opponents' state as bytes, for a snapshot: their counters and piece
/// queues live outside the world, and a rejoining player needs them too.
pub fn encode_ais(ais: &[Ai]) -> Vec<u8> {
    postcard::to_stdvec(ais).unwrap_or_default()
}

pub fn decode_ais(bytes: &[u8]) -> Result<Vec<Ai>, String> {
    postcard::from_bytes(bytes).map_err(|e| format!("opponents: {e}"))
}

#[cfg(test)]
mod snapshot_tests {
    use super::*;
    use crate::config::test_config;

    #[test]
    fn the_opponents_state_survives_a_snapshot() {
        let cfg = test_config();
        let mut ai = Ai::new(2, Cell::new(9, 7), &cfg);
        ai.queue.refill(1, 40);
        ai.proven.insert(Cell::new(3, 4), 2);
        ai.circled.insert(Cell::new(5, 6));
        let ais = vec![ai, Ai::new(3, Cell::new(1, 1), &cfg)];
        assert_eq!(decode_ais(&encode_ais(&ais)).unwrap(), ais);
        assert_eq!(decode_ais(&encode_ais(&[])).unwrap(), Vec::new());
    }
}
