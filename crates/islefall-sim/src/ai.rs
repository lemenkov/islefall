// SPDX-FileCopyrightText: 2026 Peter Lemenkov <lemenkov@gmail.com>
// SPDX-License-Identifier: Apache-2.0

//! A simple opponent: grows bridges from its own ground towards a target,
//! drops shooters at its bridge ends, and takes a stunned enemy priest to
//! its Altar. Deterministic: it only looks at the world and its own piece
//! queue.

use std::collections::BTreeSet;

use crate::config::Config;
use crate::grid::Cell;
use crate::pieces::{Piece, PieceQueue};
use crate::rules::TypeRules;
use crate::script::Scripts;
use crate::unit::Task;
use crate::world::{DropError, World};
use serde::{Deserialize, Serialize};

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
    /// The original's abilities this mission turns off with `!`.
    pub disabled: BTreeSet<String>,
    ticks: u32,
    moves: u32,
    bridge_moves: u32,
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
            disabled: BTreeSet::new(),
            ticks: 0,
            moves: 0,
            bridge_moves: 0,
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
            self.send_idle_transports_harvesting(world);
        }
        self.keep_in_production(world, kit, scripts);
        // While reaching for geysers the opponent spends its moves on the
        // bridge, not on a line of shooters in the sky.
        if !attaching {
            let m = if self.moves % self.shooter_every == 0 {
                self.drop_battle_unit(world, kit)
            } else {
                AiMove::Nothing
            };
            if !matches!(m, AiMove::Nothing) {
                return Some(m);
            }
        }
        if !self.allows("BUILD_BRIDGES") {
            return Some(AiMove::Nothing);
        }
        self.bridge_moves += 1;
        if self.bridge_moves % self.bridge_draw_rate.max(1) != 0 {
            return Some(AiMove::Nothing);
        }
        Some(self.extend_bridge(world))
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
        if self.geyser_attachments == 0 {
            self.target = self.enemy_target;
            return false;
        }
        let attached = self.attached_geysers(world);
        if attached >= self.geyser_attachments {
            self.target = self.enemy_target;
            return false;
        }
        let from = self.home(world).unwrap_or(self.enemy_target);
        let next = world
            .structures
            .iter()
            .filter(|s| {
                Self::is_geyser(world, s)
                    && s.stock > 0
                    && !Self::geyser_attached(world, s, self.owner)
            })
            .min_by_key(|s| Self::distance(s.centre(), from))
            .map(|s| s.centre());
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
        let mut collecting = world
            .units
            .iter()
            .filter(|u| {
                u.alive
                    && u.owner == self.owner
                    && u.is_transport
                    && matches!(u.task, Task::Harvest { .. })
            })
            .count() as u32;
        if self.collectors.is_some_and(|limit| collecting >= limit) {
            return;
        }
        let idle: Vec<usize> = world
            .units
            .iter()
            .enumerate()
            .filter(|(_, u)| {
                u.alive
                    && u.owner == self.owner
                    && u.is_transport
                    && u.carrying.is_none()
                    && u.task == Task::Idle
                    && !u.is_moving()
            })
            .map(|(i, _)| i)
            .collect();
        for u in idle {
            if self.collectors.is_some_and(|limit| collecting >= limit) {
                break;
            }
            let at = world.units[u].cell();
            let mut geysers: Vec<usize> = (0..world.structures.len())
                .filter(|&i| world.structures[i].stock > 0)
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

    /// Cells of the opponent's ground that border the sky: island rims and open ends.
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
        for (&c, &o) in &world.bridge_owners {
            if o == self.owner && world.is_open_end(c) {
                out.push(c);
            }
        }
        out
    }

    /// Place the piece and rotation that brings the bridge closest to the target.
    fn extend_bridge(&mut self, world: &mut World) -> AiMove {
        let frontier = self.frontier(world);
        let current = frontier
            .iter()
            .map(|&c| Self::distance(c, self.target))
            .min()
            .unwrap_or(i32::MAX);
        let mut best: Option<(i32, usize, Piece, Cell)> = None;
        for (slot, piece) in self.queue.slots.iter().enumerate() {
            let mut p = piece.clone();
            for _ in 0..4 {
                for &f in &frontier {
                    for (dx, dy) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
                        let anchor = f.offset(dx, dy);
                        for &(ox, oy) in &p.cells {
                            let origin = anchor.offset(-ox, -oy);
                            let cells = p.cells_at(origin);
                            if world.can_place_piece(&cells).is_err() {
                                continue;
                            }
                            let score = cells
                                .iter()
                                .map(|&c| Self::distance(c, self.target))
                                .min()
                                .unwrap_or(i32::MAX);
                            if best.as_ref().is_none_or(|b| score < b.0) {
                                best = Some((score, slot, p.clone(), origin));
                            }
                        }
                    }
                }
                p = p.rotated();
            }
        }
        let Some((score, slot, piece, origin)) = best else {
            return AiMove::Nothing;
        };
        if score >= current && current <= 1 {
            return AiMove::Nothing; // already touching the target
        }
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

    /// Drop a shooter in the sky next to the open end nearest the target.
    /// Drop the shooter at the open end nearest the target; when every site
    /// lacks Energy, drop the generator at the nearest site that has it,
    /// so the line of batteries follows the bridge.
    fn drop_battle_unit(&mut self, world: &mut World, kit: &AiKit) -> AiMove {
        let mut ends: Vec<Cell> = world
            .bridge_owners
            .iter()
            .filter(|(c, o)| **o == self.owner && world.is_open_end(**c))
            .map(|(&c, _)| c)
            .collect();
        ends.sort_by_key(|&c| Self::distance(c, self.target));
        let (kind, rules) = &kit.shooter;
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
            // Chain batteries from the island's edge along the bridge: the
            // site nearest the target that Energy already reaches.
            let (kind, rules) = &kit.generator;
            let mut anchors = self.frontier(world);
            anchors.sort_by_key(|&c| Self::distance(c, self.target));
            let mut generator_why: Option<DropError> = None;
            for anchor in anchors {
                match self.drop_near(world, anchor, kind, rules) {
                    Ok(at) => {
                        return AiMove::Generator {
                            kind: kind.clone(),
                            at,
                        };
                    }
                    Err(e) => generator_why = generator_why.or(e),
                }
            }
            if let Some(e) = generator_why {
                why = Some(format!(
                    "{}; no site for a {kind} either: {e}",
                    why.unwrap_or_default()
                ));
            }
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
        spots.sort_by_key(|&c| Self::distance(c, self.target));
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
        let ais = vec![ai, Ai::new(3, Cell::new(1, 1), &cfg)];
        assert_eq!(decode_ais(&encode_ais(&ais)).unwrap(), ais);
        assert_eq!(decode_ais(&encode_ais(&[])).unwrap(), Vec::new());
    }
}
