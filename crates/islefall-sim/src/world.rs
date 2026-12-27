// SPDX-FileCopyrightText: 2026 Peter Lemenkov <lemenkov@gmail.com>
// SPDX-License-Identifier: Apache-2.0

//! The whole simulated state and its fixed-rate tick.

use rand::{RngExt as _, SeedableRng};
use rand_pcg::Pcg32;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};

use islefall_data::isle::Theme;

use crate::config::Config;
use crate::grid::Cell;
use crate::ground::Ground;
use crate::island::IslandMap;
use crate::path::find_path_costed;
use crate::pieces::PieceQueue;
use crate::rules::{AirAttack, TypeRules, Walk};
use crate::script::Scripts;
use crate::structure::{Aim, Structure, Weapon};
use crate::unit::{Pos, Task, Unit};
use thiserror::Error;

/// Condition of a bridge cell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BridgeState {
    #[default]
    Normal,
    /// Damaged; collapses when a neighbouring bridge is destroyed.
    Cracked,
    /// Hardened by the Bridge Harden spell; cannot crack.
    Hard,
}

/// What a shot was aimed at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Target {
    Structure(usize),
    Unit(usize),
    /// An enemy bridge cell.
    Bridge(Cell),
}

/// Why a piece could not be placed.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum PieceError {
    /// A piece cell is not sky.
    #[error("{0:?} is not sky")]
    NotSky(Cell),
    /// No piece cell touches an island edge or an open bridge end.
    #[error("must attach to an island edge or an open bridge end")]
    NoAttachment,
    /// The piece touches only ground belonging to someone else.
    #[error("may only be built off your own island or your own bridge end")]
    NotOwnGround,
    /// The only island edge the piece touches has an Edge Farm on it.
    #[error("an Edge Farm grows on {0:?}: bridges may not attach there")]
    EdgeFarm(Cell),
}

/// A barrier between two barricade posts.
#[derive(Clone, Debug, PartialEq)]
pub struct FenceLine {
    pub kind: String,
    pub owner: u8,
    /// Structure indices of the two posts.
    pub posts: (usize, usize),
    /// The posts' centres.
    pub from: Cell,
    pub to: Cell,
    /// The cells strictly between the posts.
    pub cells: Vec<Cell>,
    pub effect: crate::config::FenceEffect,
    pub hp_per_sec: i32,
}

impl FenceLine {
    /// Whether the straight line from `a` to `b` crosses the barrier
    /// between the posts (touching an end counts).
    pub fn crossed_by(&self, a: Cell, b: Cell) -> bool {
        let (ax, ay, bx, by) = (
            a.x as f64 + 0.5,
            a.y as f64 + 0.5,
            b.x as f64 + 0.5,
            b.y as f64 + 0.5,
        );
        if self.from.y == self.to.y {
            let y0 = self.from.y as f64 + 0.5;
            if (ay - y0) * (by - y0) > 0.0 || ay == by {
                return false;
            }
            let x = ax + (bx - ax) * (y0 - ay) / (by - ay);
            let (x1, x2) = (
                self.from.x.min(self.to.x) as f64 + 0.5,
                self.from.x.max(self.to.x) as f64 + 0.5,
            );
            (x1..=x2).contains(&x)
        } else {
            let x0 = self.from.x as f64 + 0.5;
            if (ax - x0) * (bx - x0) > 0.0 || ax == bx {
                return false;
            }
            let y = ay + (by - ay) * (x0 - ax) / (bx - ax);
            let (y1, y2) = (
                self.from.y.min(self.to.y) as f64 + 0.5,
                self.from.y.max(self.to.y) as f64 + 0.5,
            );
            (y1..=y2).contains(&y)
        }
    }
}

/// Why a drop was refused.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum DropError {
    /// A footprint cell is sky and the type cannot make its own island.
    #[error("{0:?} is not ground")]
    NotGround(Cell),
    /// A `createsisland` type in the sky must sit against an open bridge end.
    #[error("must be placed in the sky against an open bridge end")]
    NotAtBridgeEnd,
    /// A `createsisland` type is either wholly on land or wholly in the sky.
    #[error("{0:?}: footprint must be all land or all sky")]
    Straddling(Cell),
    /// A footprint cell is covered by a structure that refuses drops, or by any structure.
    #[error("{0:?} is occupied")]
    Occupied(Cell),
    /// A footprint cell is an island rim and the type may not sit on rims.
    #[error("{0:?} is an island rim")]
    OnRim(Cell),
    /// A unit stands on a footprint cell.
    #[error("a unit stands on {0:?}")]
    UnitInTheWay(Cell),
    /// The player cannot afford the type.
    #[error("costs {cost} Storm Power, have {have}")]
    NotEnoughPower { cost: i32, have: i32 },
    /// The owner lacks the Knowledge for the type.
    #[error("needs Knowledge {0}")]
    UnknownTech(u8),
    /// A drop must touch the dropper's own ground or open bridge end.
    #[error("must be built on your own island or off your own bridge end")]
    NotOwnGround,
    /// Not enough Energy of the right kind reaches the site.
    #[error("needs {} {:?} and {} any Energy here; {themed} {:?} and {any} other reach the site", .need.themed, .need.theme, .need.any, .need.theme)]
    NotEnoughEnergy {
        need: crate::rules::EnergyNeed,
        themed: u8,
        any: u8,
    },
    /// The type is not in production at any of the owner's Workshops.
    #[error("not in production at any Workshop")]
    NotInProduction,
    /// The mission does not allow this type.
    #[error("not allowed in this mission")]
    NotAllowed,
    /// The owner has no Temple, needed for Temple-provided types.
    #[error("needs a Temple")]
    NoTemple,
    /// One was placed a moment ago and the Production window has not
    /// offered the type again yet; `ticks` to go.
    #[error("not back on offer yet ({ticks} ticks to go)")]
    Refreshing { ticks: u32 },
}

/// Something that happened, for sounds and effects. The simulation never
/// reads these back; the app drains them with [`World::take_events`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub what: EventKind,
    /// Type stem of the thing involved: the shooter, the building, the unit.
    pub kind: String,
    pub at: Cell,
    pub owner: u8,
    /// Storm Power of an `Earned` event; nothing for the others.
    #[serde(default)]
    pub amount: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum EventKind {
    /// A structure fired; `kind` is the shooter.
    Fired,
    /// A shot landed; `kind` is the shooter, `at` the target's cell.
    Hit,
    Built,
    Destroyed,
    Salvaged,
    /// A player ordered a unit to move.
    Moved,
    /// A stunned priest was picked up; `kind` is the priest.
    Pickup,
    /// A priest was sacrificed at an altar.
    Sacrificed,
    /// A unit took a crystal from a geyser.
    Harvested,
    /// A Transport set down what it carried: crystals at the Temple, a
    /// priest on the ground; `kind` is the Transport.
    Dropped,
    PiecePlaced,
    BridgeCracked,
    BridgeFell,
    IslandFell,
    UnitLost,
    /// A base sent an aerial attacker up; `kind` is the attacker.
    Launched,
    /// A structure was placed and waits for its stream; `Built` follows.
    Placed,
    /// A player's last High Priest was sacrificed; `owner` is that player.
    Eliminated,
    /// Only one player with a High Priest remains; `owner` is the winner.
    Victory,
    /// A Transport read an Obelisk; `kind` is the Spell.
    Learned,
    /// A cast began; `kind` is the Spell, `at` the caster.
    Casting,
    /// A cast landed.
    Cast,
    /// A stunned priest was picked up by an enemy; `owner` is the priest's.
    PriestCaptured,
    /// A captured priest of an ally was carried home and set free; `owner` is the priest's.
    PriestSaved,
    /// An owner's Temple fell to half its health; `owner` is that owner.
    TempleHalf,
    /// A priest's ground fell away and he floats.
    Floating,
    /// A new geyser island rose during play.
    GeyserRose,
    /// Storm Power came in for a kill or a salvage: `owner` earned
    /// `amount`, `kind` is what was destroyed or salvaged, `at` where.
    Earned,
}

/// Why a type could not be put into production.
#[derive(Clone, Copy, Debug, Error, PartialEq, Eq)]
pub enum ProductionError {
    /// The owner has no Workshop able to produce the type.
    #[error("no Workshop can produce it")]
    NoWorkshop,
    /// Every able Workshop's slots are full.
    #[error("every able Workshop's production slots are full")]
    NoFreeSlot,
    /// The type is not built at a Workshop.
    #[error("not something a Workshop produces")]
    NotProducible,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct World {
    /// The rules this world runs under.
    pub cfg: Config,
    pub tick: u64,
    /// Natural islands.
    pub islands: Vec<IslandMap>,
    /// Owner of each natural island, parallel to `islands`.
    /// Owner of each natural island; `None` for a neutral one.
    pub island_owners: Vec<Option<u8>>,
    /// Theme of each natural island, for its look.
    pub island_themes: Vec<Theme>,
    /// Which islands were neutral to begin with: an Outpost claims them
    /// and its loss lets them go again.
    pub island_neutral: Vec<bool>,
    /// Platforms created under `createsisland` structures dropped on bridges.
    pub platforms: IslandMap,
    /// Owner of each platform cell.
    pub platform_owners: BTreeMap<Cell, u8>,
    /// Incremented whenever islands or platforms change.
    pub terrain_version: u64,
    /// Cells carrying a bridge tile and their condition. Bridges are one cell wide.
    pub bridges: BTreeMap<Cell, BridgeState>,
    /// Who built each bridge cell.
    pub bridge_owners: BTreeMap<Cell, u8>,
    /// Incremented whenever `bridges` changes, so renderers can refresh.
    pub bridge_version: u64,
    pub structures: Vec<Structure>,
    /// Incremented whenever `structures` changes.
    pub structure_version: u64,
    /// The id the next structure taken in gets.
    pub next_structure_id: u32,
    pub units: Vec<Unit>,
    /// Bridge cells that lost their support, with ticks left before they crumble.
    pub doomed: BTreeMap<Cell, u32>,
    /// Unsupported bridge cells still sound, with ticks left before they crack.
    #[serde(default)]
    pub cracking: BTreeMap<Cell, u32>,
    /// The pieces on offer.
    pub queue: PieceQueue,
    /// Other players' piece queues, made on first use.
    pub queues: BTreeMap<u8, PieceQueue>,
    /// Storm Power reserve per owner (index = owner).
    pub powers: Vec<i32>,
    /// Knowledge bits (`techBit`) each owner holds.
    pub known_tech: Vec<BTreeSet<u8>>,
    /// Shots fired during the last tick, for effects and logging.
    pub last_shots: Vec<(usize, Target)>,
    /// Shrapnel of the last tick: from the hit to each other target struck.
    #[serde(default)]
    pub last_splinters: Vec<(Cell, Cell)>,
    /// Happenings since the last [`World::take_events`].
    pub events: Vec<Event>,
    /// Owners who have fielded a High Priest: the players in the game.
    pub players: BTreeSet<u8>,
    /// Players whose every High Priest has been sacrificed.
    pub out: BTreeSet<u8>,
    /// The last player standing, once all others are out.
    pub winner: Option<u8>,
    /// Rules of every known type, for things the world creates itself
    /// (aerial attackers); the app registers them at start-up.
    pub types: BTreeMap<String, TypeRules>,
    /// Knowledge granted to the player by sacrifices.
    pub knowledge: u32,
    /// Owners with a sacrifice whose Knowledge has not been chosen yet,
    /// one entry per sacrifice.
    pub pending_knowledge: Vec<u8>,
    /// Each owner's Altar level: the highest unit level a sacrifice offers.
    #[serde(default)]
    pub altar_levels: Vec<u8>,
    /// The dice for shots that may miss, seeded by the rules.
    #[serde(default = "fresh_dice")]
    pub dice: Pcg32,
    /// Each owner's Rank: how many times they have learnt everything.
    #[serde(default)]
    pub ranks: Vec<u8>,
    /// Whether the player's drops need Energy; off while a map is laid out.
    pub energy_enforced: bool,
    /// Whether island rims refuse structures; off while a map is laid
    /// out, since the original's geyser islands are all rim.
    #[serde(default = "yes")]
    pub rims_enforced: bool,
    /// Types placed a moment ago, per owner, with the ticks until the
    /// Production window offers them again.
    #[serde(default)]
    pub refreshing: Vec<(u8, String, u32)>,
    /// Who is allied with whom (both ways): allies are not shot at, not
    /// captured, and win together.
    #[serde(default)]
    pub allies: BTreeMap<u8, BTreeSet<u8>>,
    /// A mission's gates: no salvaging, no raising the Altar, a captured
    /// priest may be an ally's (to be carried home and set free), and
    /// only these types may be placed (empty: any).
    #[serde(default)]
    pub deny_salvage: bool,
    #[serde(default)]
    pub deny_ascend: bool,
    #[serde(default)]
    pub any_capture: bool,
    #[serde(default)]
    pub tech_allowed: BTreeSet<String>,
    /// Owners whose Temple has been seen at half health, so it is said once.
    #[serde(default)]
    pub temple_halved: BTreeSet<u8>,
    /// Geyser islands go on rising during play, and the ticks since the
    /// last was due.
    #[serde(default)]
    pub more_geysers: bool,
    #[serde(default)]
    pub geyser_wait: u32,
}

fn fresh_dice() -> Pcg32 {
    Pcg32::seed_from_u64(0)
}

fn yes() -> bool {
    true
}

impl World {
    /// A world running under `cfg`.
    pub fn new(cfg: Config) -> World {
        let players = cfg.sim.max_players;
        let dice = Pcg32::seed_from_u64(cfg.combat.dice_seed);
        let queue = PieceQueue::from_defs(
            &cfg.bridges.pieces,
            cfg.bridges.piece_slots,
            cfg.bridges.queue_seed,
        );
        World {
            cfg,
            tick: 0,
            islands: Vec::new(),
            island_owners: Vec::new(),
            island_themes: Vec::new(),
            island_neutral: Vec::new(),
            platforms: IslandMap::new(),
            platform_owners: BTreeMap::new(),
            terrain_version: 0,
            bridges: BTreeMap::new(),
            bridge_owners: BTreeMap::new(),
            bridge_version: 0,
            structures: Vec::new(),
            structure_version: 0,
            next_structure_id: 1,
            units: Vec::new(),
            doomed: BTreeMap::new(),
            cracking: BTreeMap::new(),
            queue,
            queues: BTreeMap::new(),
            powers: vec![0; players],
            known_tech: vec![BTreeSet::new(); players],
            last_splinters: Vec::new(),
            last_shots: Vec::new(),
            events: Vec::new(),
            players: BTreeSet::new(),
            out: BTreeSet::new(),
            winner: None,
            types: BTreeMap::new(),
            knowledge: 0,
            pending_knowledge: Vec::new(),
            altar_levels: vec![1; players],
            ranks: vec![0; players],
            dice,
            energy_enforced: true,
            rims_enforced: true,
            refreshing: Vec::new(),
            allies: BTreeMap::new(),
            deny_salvage: false,
            deny_ascend: false,
            any_capture: false,
            tech_allowed: BTreeSet::new(),
            temple_halved: BTreeSet::new(),
            more_geysers: false,
            geyser_wait: 0,
        }
    }

    /// Make two owners allies, both ways.
    pub fn ally(&mut self, a: u8, b: u8) {
        if a != b {
            self.allies.entry(a).or_default().insert(b);
            self.allies.entry(b).or_default().insert(a);
        }
    }

    /// Whether `a` and `b` are enemies: different owners who are not allied.
    pub fn hostile(&self, a: u8, b: u8) -> bool {
        a != b && !self.allies.get(&a).is_some_and(|s| s.contains(&b))
    }

    /// Whether every player still standing is on one side; then the
    /// game is over and `winner` is one of them.
    pub fn team_won(&self, me: u8) -> Option<bool> {
        let w = self.winner?;
        Some(w == me || !self.hostile(w, me))
    }

    /// Fixed-point steps per cell.
    pub fn subcell(&self) -> i32 {
        self.cfg.walking.subcell
    }

    fn slot(&self, owner: u8) -> usize {
        owner as usize % self.cfg.sim.max_players
    }

    /// Storm Power of the local player.
    pub fn storm_power(&self) -> i32 {
        self.powers[0]
    }

    /// Owner of the ground at `cell`: a natural island, a platform or a bridge.
    pub fn ground_owner(&self, cell: Cell) -> Option<u8> {
        if let Some(i) = self.island_at(cell) {
            return self.island_owners.get(i).copied().flatten();
        }
        if let Some(&o) = self.platform_owners.get(&cell) {
            return Some(o);
        }
        self.bridge_owners.get(&cell).copied()
    }

    /// Index of the natural island holding `cell`.
    pub fn island_at(&self, cell: Cell) -> Option<usize> {
        self.islands.iter().position(|i| i.contains(cell))
    }

    /// Owners whose Temple or Outpost stands on island `i`: the manual says
    /// nothing may be built on an island holding an enemy's.
    fn wardens_of(&self, i: usize) -> BTreeSet<u8> {
        self.structures
            .iter()
            .filter(|s| (s.is_temple || s.is_outpost) && self.island_at(s.centre()) == Some(i))
            .map(|s| s.owner)
            .collect()
    }

    /// Whether `owner` may build on island `i`: their own, or a neutral one
    /// no enemy Temple or Outpost wards.
    pub fn may_build_on_island(&self, owner: u8, i: usize) -> bool {
        match self.island_owners.get(i).copied().flatten() {
            Some(o) => o == owner,
            None => self.wardens_of(i).iter().all(|&w| w == owner),
        }
    }

    /// Add a neutral island: anyone may build on it, nobody off it, until
    /// an Outpost claims it.
    pub fn push_neutral_island(&mut self, island: IslandMap) {
        self.islands.push(island);
        self.island_owners.push(None);
        self.island_themes.push(Theme::Sun);
        self.island_neutral.push(true);
        self.terrain_version += 1;
    }

    /// Give the last-added island a theme.
    pub fn set_island_theme(&mut self, index: usize, theme: Theme) {
        if let Some(t) = self.island_themes.get_mut(index) {
            *t = theme;
        }
    }

    /// The theme of the natural island under `cell`, Sun in the sky.
    pub fn island_theme_at(&self, cell: Cell) -> Theme {
        self.island_at(cell)
            .and_then(|i| self.island_themes.get(i).copied())
            .unwrap_or(Theme::Sun)
    }

    /// Add a natural island with its owner.
    pub fn push_island(&mut self, island: IslandMap, owner: u8) {
        self.islands.push(island);
        self.island_owners.push(Some(owner));
        self.island_themes.push(Theme::Sun);
        self.island_neutral.push(false);
        self.terrain_version += 1;
    }

    /// Whether an island or a platform covers `cell`.
    pub fn is_land(&self, cell: Cell) -> bool {
        self.platforms.contains(cell) || self.islands.iter().any(|i| i.contains(cell))
    }

    /// Whether `cell` is a natural island's edge cell (not a platform).
    pub fn is_rim(&self, cell: Cell) -> bool {
        self.islands.iter().any(|i| {
            i.contains(cell) && i.piece_at(cell) != Some(islefall_data::isle::Piece::Filled)
        })
    }

    pub fn is_bridge(&self, cell: Cell) -> bool {
        self.bridges.contains_key(&cell)
    }

    pub fn bridge_state(&self, cell: Cell) -> Option<BridgeState> {
        self.bridges.get(&cell).copied()
    }

    /// A bridge cell with exactly one connection: a torn end that pieces may attach to.
    pub fn is_open_end(&self, cell: Cell) -> bool {
        self.is_bridge(cell) && self.bridge_connections(cell).count_ones() == 1
    }

    /// Ground of any kind: island, platform or bridge.
    pub fn is_ground(&self, cell: Cell) -> bool {
        self.is_land(cell) || self.is_bridge(cell)
    }

    pub fn structure_at(&self, cell: Cell) -> Option<&Structure> {
        self.structures.iter().find(|s| s.covers(cell))
    }

    /// Cost multiplier for entering `cell`, `None` if it cannot be entered.
    pub fn walk_cost(&self, cell: Cell) -> Option<u32> {
        if !self.is_ground(cell) {
            return None;
        }
        // The edge of an island is for getting on and off it.
        let mut cost = if self.is_rim(cell) {
            self.cfg.walking.rim_cost.max(1)
        } else {
            1
        };
        for s in self.structures.iter().filter(|s| s.covers(cell)) {
            match s.walk {
                Walk::Blocked => return None,
                Walk::Avoid => cost = cost.max(self.cfg.walking.avoid_cost),
                Walk::Free => {}
            }
        }
        Some(cost)
    }

    pub fn is_walkable(&self, cell: Cell) -> bool {
        self.walk_cost(cell).is_some()
    }

    /// A ground unit standing still on `cell`, other than `except`.
    pub fn standing_on(&self, cell: Cell, except: Option<usize>) -> Option<usize> {
        if !self.cfg.walking.units_block {
            return None;
        }
        self.units
            .iter()
            .position(|u| {
                u.alive && !u.is_air && u.carried_by.is_none() && !u.is_moving() && u.cell() == cell
            })
            .filter(|&i| Some(i) != except)
    }

    /// Path cost with standing units in the way, for going round them.
    fn walk_cost_round(&self, cell: Cell, except: usize) -> Option<u32> {
        if self.standing_on(cell, Some(except)).is_some() {
            return None;
        }
        self.walk_cost(cell)
    }

    /// Every unit takes its step, unless a standing unit holds the cell it
    /// would enter: then it waits, and after `wait_seconds` looks for a way
    /// round. Units on the move pass through each other.
    fn walk(&mut self) {
        let wait = self.cfg.ticks(self.cfg.walking.wait_seconds);
        for i in 0..self.units.len() {
            let Some(next) = self.units[i].peek() else {
                continue;
            };
            let u = &self.units[i];
            let (from, into) = (u.cell(), next.cell(u.subcell));
            if !u.is_air && into != from && !self.is_walkable(into) {
                // The ground ahead has gone (a bridge fell) or something was
                // built on it: stop here, and a task will look for another way.
                self.units[i].path.clear();
                self.units[i].waited = 0;
                continue;
            }
            if u.is_air || into == from || self.standing_on(into, Some(i)).is_none() {
                self.units[i].waited = 0;
                self.units[i].step();
                continue;
            }
            self.units[i].waited += 1;
            if self.units[i].waited < wait {
                continue;
            }
            self.units[i].waited = 0;
            let sub = self.subcell();
            let Some(goal) = self.units[i].path.back().map(|p| p.cell(sub)) else {
                continue;
            };
            if self.standing_on(goal, Some(i)).is_some() {
                // Someone stands where this unit was going: stop here, and a
                // task will look for another cell to go to.
                self.units[i].path.clear();
            } else if let Some(path) = find_path_costed(from, goal, |c| self.walk_cost_round(c, i))
            {
                self.units[i].path = path.into_iter().map(|c| Pos::cell_centre(c, sub)).collect();
            }
        }
    }

    /// Whether `unit` may occupy `cell`: flyers go anywhere, walkers need ground.
    pub fn can_stand(&self, unit: usize, cell: Cell) -> bool {
        self.units.get(unit).is_some_and(|u| u.is_air) || self.is_walkable(cell)
    }

    /// Make a type's rules available to the world, for the units it
    /// creates itself (a base's aerial attackers).
    pub fn register_type(&mut self, stem: &str, rules: TypeRules) {
        self.types.insert(stem.to_lowercase(), rules);
    }

    /// A bridge cell may be placed on empty sky next to existing ground.
    /// Diagonal neighbours do not count: bridges connect orthogonally.
    pub fn can_place_bridge(&self, cell: Cell) -> bool {
        !self.is_ground(cell)
            && [(0, -1), (1, 0), (0, 1), (-1, 0)]
                .iter()
                .any(|&(dx, dy)| self.is_ground(cell.offset(dx, dy)))
    }

    pub fn place_bridge(&mut self, cell: Cell) -> bool {
        if !self.can_place_bridge(cell) {
            return false;
        }
        self.bridges.insert(cell, BridgeState::Normal);
        self.bridge_owners.insert(cell, 0);
        self.bridge_version += 1;
        true
    }

    /// Check a whole piece: every cell must be sky, and at least one cell must
    /// touch island land or an open bridge end (the tutorial's rule).
    pub fn can_place_piece(&self, cells: &[Cell]) -> Result<(), PieceError> {
        for &c in cells {
            if self.is_ground(c) {
                return Err(PieceError::NotSky(c));
            }
        }
        let neighbours = || {
            cells.iter().flat_map(|&c| {
                [(0, -1), (1, 0), (0, 1), (-1, 0)]
                    .into_iter()
                    .map(move |(dx, dy)| c.offset(dx, dy))
            })
        };
        let attached = neighbours().any(|n| self.attaches_to(n));
        if attached {
            return Ok(());
        }
        // Land it would have attached to, but for an Edge Farm.
        match neighbours().find(|&n| self.is_land(n) && self.farmed(n)) {
            Some(n) => Err(PieceError::EdgeFarm(n)),
            None => Err(PieceError::NoAttachment),
        }
    }

    /// Whether a bridge piece may attach to `cell`: island land without an
    /// Edge Farm, or an open bridge end.
    fn attaches_to(&self, cell: Cell) -> bool {
        (self.is_land(cell) && !self.farmed(cell)) || self.is_open_end(cell)
    }

    /// Every barrier standing now: two complete posts of a kind and owner
    /// on one row or column within the type's range, and the cells
    /// strictly between them.
    pub fn fence_lines(&self) -> Vec<FenceLine> {
        let posts: Vec<(usize, &Structure)> = self
            .structures
            .iter()
            .enumerate()
            .filter(|(_, s)| s.is_fence && s.complete())
            .collect();
        let mut lines = Vec::new();
        for (a, (i, p)) in posts.iter().enumerate() {
            for (j, q) in posts.iter().skip(a + 1) {
                if p.kind != q.kind || p.owner != q.owner {
                    continue;
                }
                let (c, d) = (p.centre(), q.centre());
                let reach = p.fence_range.min(q.fence_range);
                let cells: Vec<Cell> =
                    if c.y == d.y && (c.x - d.x).abs() <= reach && (c.x - d.x).abs() > 1 {
                        let (x1, x2) = (c.x.min(d.x), c.x.max(d.x));
                        (x1 + 1..x2).map(|x| Cell::new(x, c.y)).collect()
                    } else if c.x == d.x && (c.y - d.y).abs() <= reach && (c.y - d.y).abs() > 1 {
                        let (y1, y2) = (c.y.min(d.y), c.y.max(d.y));
                        (y1 + 1..y2).map(|y| Cell::new(c.x, y)).collect()
                    } else {
                        continue;
                    };
                let Some(&effect) = self.cfg.fences.effects.get(&p.kind) else {
                    continue;
                };
                lines.push(FenceLine {
                    kind: p.kind.clone(),
                    owner: p.owner,
                    posts: (*i, *j),
                    from: c,
                    to: d,
                    cells,
                    effect,
                    hp_per_sec: p.fence_hp_per_sec,
                });
            }
        }
        lines
    }

    /// Whether a shot by `shooter` from `from` to `to` would cross an
    /// enemy's shield barrier.
    pub fn shielded(&self, shooter: u8, from: Cell, to: Cell, lines: &[FenceLine]) -> bool {
        lines
            .iter()
            .filter(|l| {
                self.hostile(l.owner, shooter) && l.effect == crate::config::FenceEffect::Shield
            })
            .any(|l| l.crossed_by(from, to))
    }

    /// The barricades act: acid dissolves enemy walkers between its posts,
    /// arcs strike them once a second.
    fn run_fences(&mut self) {
        let lines = self.fence_lines();
        if lines.is_empty() {
            return;
        }
        let second = self.tick % self.cfg.sim.tick_hz.max(1) as u64 == 0;
        for i in 0..self.units.len() {
            let u = &self.units[i];
            if !u.alive || u.is_air || u.carried_by.is_some() {
                continue;
            }
            let (at, owner) = (u.cell(), u.owner);
            let hostile: Vec<&FenceLine> = lines
                .iter()
                .filter(|l| self.hostile(l.owner, owner) && l.cells.contains(&at))
                .collect();
            for l in hostile {
                match l.effect {
                    crate::config::FenceEffect::Dissolve => {
                        let hp = self.units[i].hp;
                        self.damage_unit(i, hp);
                    }
                    crate::config::FenceEffect::Arc if second => self.damage_unit(i, l.hp_per_sec),
                    _ => {}
                }
            }
        }
    }

    /// Whether a bridge-blocking structure (an Edge Farm) covers the cell.
    pub fn farmed(&self, cell: Cell) -> bool {
        self.structures
            .iter()
            .any(|s| s.blocks_bridges && s.covers(cell))
    }

    pub fn place_piece(&mut self, cells: &[Cell]) -> Result<(), PieceError> {
        self.place_piece_for(0, cells)
    }

    /// Bridge cells placed by the map, owned by nobody in particular.
    pub fn place_map_bridge(&mut self, owner: u8, cell: Cell) -> bool {
        if !self.place_bridge(cell) {
            return false;
        }
        self.bridge_owners.insert(cell, owner);
        true
    }

    /// The tutorial's rule plus ownership: a piece must touch the owner's own
    /// island edge or open bridge end; it may also touch other players' ground.
    pub fn can_place_piece_for(&self, owner: u8, cells: &[Cell]) -> Result<(), PieceError> {
        self.can_place_piece(cells)?;
        let own = cells.iter().any(|&c| {
            [(0, -1), (1, 0), (0, 1), (-1, 0)].iter().any(|&(dx, dy)| {
                let n = c.offset(dx, dy);
                self.attaches_to(n) && self.ground_owner(n) == Some(owner)
            })
        });
        if own {
            Ok(())
        } else {
            Err(PieceError::NotOwnGround)
        }
    }

    pub fn place_piece_for(&mut self, owner: u8, cells: &[Cell]) -> Result<(), PieceError> {
        self.place_piece_as(owner, cells, false)
    }

    /// Lay a piece, cracked if it had not hardened in the window yet.
    pub fn place_piece_as(
        &mut self,
        owner: u8,
        cells: &[Cell],
        cracked: bool,
    ) -> Result<(), PieceError> {
        self.can_place_piece_for(owner, cells)?;
        let state = if cracked {
            BridgeState::Cracked
        } else {
            BridgeState::Normal
        };
        for &c in cells {
            self.bridges.insert(c, state);
            self.bridge_owners.insert(c, owner);
        }
        self.bridge_version += 1;
        self.emit(EventKind::PiecePlaced, "", cells[0], owner);
        // A piece may join a hanging stretch back to standing ground.
        self.settle();
        Ok(())
    }

    /// Crack a bridge cell; hardened cells resist.
    pub fn crack_bridge(&mut self, cell: Cell) -> bool {
        match self.bridges.get_mut(&cell) {
            Some(s @ BridgeState::Normal) => {
                *s = BridgeState::Cracked;
                self.bridge_version += 1;
                true
            }
            _ => false,
        }
    }

    pub fn harden_bridge(&mut self, cell: Cell) -> bool {
        match self.bridges.get_mut(&cell) {
            Some(s) if *s != BridgeState::Hard => {
                *s = BridgeState::Hard;
                self.bridge_version += 1;
                true
            }
            _ => false,
        }
    }

    /// Destroy a bridge cell. The shock collapses adjacent cracked cells,
    /// recursively, and then everything left without a connection to a
    /// natural island falls away.
    pub fn destroy_bridge(&mut self, cell: Cell) -> bool {
        if self.bridges.remove(&cell).is_none() {
            return false;
        }
        let mut shock = VecDeque::from([cell]);
        while let Some(c) = shock.pop_front() {
            for (dx, dy) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
                let n = c.offset(dx, dy);
                if self.bridges.get(&n) == Some(&BridgeState::Cracked) {
                    self.bridges.remove(&n);
                    shock.push_back(n);
                }
            }
        }
        self.prune_bridge_owners();
        self.bridge_version += 1;
        self.settle();
        true
    }

    fn touches_land_static(islands: &[IslandMap], platforms: &IslandMap, c: Cell) -> bool {
        [(0, -1), (1, 0), (0, 1), (-1, 0)].iter().any(|&(dx, dy)| {
            platforms.contains(c.offset(dx, dy))
                || islands.iter().any(|i| i.contains(c.offset(dx, dy)))
        })
    }

    /// Cells of ground connected, through ground, to a natural island.
    fn supported(&self) -> BTreeSet<Cell> {
        let mut reached = BTreeSet::new();
        let mut frontier: Vec<Cell> = self.islands.iter().flat_map(|i| i.cells()).collect();
        reached.extend(frontier.iter().copied());
        while let Some(c) = frontier.pop() {
            for (dx, dy) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
                let n = c.offset(dx, dy);
                if self.is_ground(n) && reached.insert(n) {
                    frontier.push(n);
                }
            }
        }
        reached
    }

    /// Find bridge cells with no connection to a natural island: they crack
    /// and start crumbling. Platforms with no support fall at once, with the
    /// structures and units on them. Returns how many cells fell now.
    pub fn settle(&mut self) -> usize {
        let reached = self.supported();
        // Support that came back saves what has not fallen yet.
        self.doomed.retain(|c, _| !reached.contains(c));
        self.cracking.retain(|c, _| !reached.contains(c));
        // What has just lost its support holds for a while, cracks, holds
        // again, and then falls section by section from the break outwards.
        let mut fresh: BTreeSet<Cell> = self
            .bridges
            .keys()
            .filter(|c| !reached.contains(c) && !self.doomed.contains_key(c))
            .copied()
            .collect();
        let b = &self.cfg.bridges;
        let (hold, crumble, step) = (
            self.cfg.ticks(b.hold_seconds),
            self.cfg.ticks(b.crumble_seconds),
            self.cfg.ticks(b.section_seconds),
        );
        let per_section = b.section_cells.max(1);
        while let Some(&start) = fresh.iter().next() {
            // One detached stretch of bridge.
            let mut part = vec![start];
            fresh.remove(&start);
            let mut k = 0;
            while k < part.len() {
                for (dx, dy) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
                    let n = part[k].offset(dx, dy);
                    if fresh.remove(&n) {
                        part.push(n);
                    }
                }
                k += 1;
            }
            // The break is where the stretch comes nearest to standing ground.
            let gap = |c: &Cell| {
                reached
                    .iter()
                    .map(|r| (r.x - c.x).abs() + (r.y - c.y).abs())
                    .min()
                    .unwrap_or(0)
            };
            let nearest = part.iter().map(gap).min().unwrap_or(0);
            let mut order: BTreeMap<Cell, u32> = part
                .iter()
                .filter(|c| gap(c) == nearest)
                .map(|c| (*c, 0))
                .collect();
            let mut queue: VecDeque<Cell> = order.keys().copied().collect();
            while let Some(c) = queue.pop_front() {
                let d = order[&c];
                for (dx, dy) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
                    let n = c.offset(dx, dy);
                    if part.contains(&n) && !order.contains_key(&n) {
                        order.insert(n, d + 1);
                        queue.push_back(n);
                    }
                }
            }
            for c in part {
                let section = order.get(&c).copied().unwrap_or(0) / per_section;
                self.cracking.insert(c, hold);
                self.doomed.insert(c, hold + crumble + section * step);
            }
        }
        let falling: Vec<Cell> = self
            .platforms
            .cells()
            .filter(|c| !reached.contains(c))
            .collect();
        if falling.is_empty() {
            return 0;
        }
        let owner = self.platform_owners.get(&falling[0]).copied().unwrap_or(0);
        self.emit(EventKind::IslandFell, "", falling[0], owner);
        for c in &falling {
            self.platforms.remove(*c);
            self.platform_owners.remove(c);
        }
        self.terrain_version += 1;
        self.strand(&|c| !reached.contains(&c));
        falling.len()
    }

    /// Forget owners of cells that no longer carry a bridge.
    fn prune_bridge_owners(&mut self) {
        let bridges = &self.bridges;
        self.bridge_owners.retain(|c, _| bridges.contains_key(c));
    }

    /// What stood on ground that is `gone` goes with it: structures fall,
    /// walkers are lost, a priest floats.
    fn strand(&mut self, gone: &dyn Fn(Cell) -> bool) {
        let before = self.structures.len();
        self.structures.retain(|s| !s.cells().any(gone));
        if self.structures.len() != before {
            self.structure_version += 1;
        }
        let mut lost = Vec::new();
        let mut released = Vec::new();
        for u in &mut self.units {
            if u.alive && !u.is_air && !u.is_priest && u.carried_by.is_none() && gone(u.cell()) {
                u.alive = false;
                u.path.clear();
                u.task = Task::Idle;
                if let Some(p) = u.carrying.take() {
                    released.push(p);
                }
                lost.push((u.kind.clone(), u.cell(), u.owner));
            }
        }
        for p in released {
            self.units[p].carried_by = None;
        }
        // The manual: a priest whose bridge is blown does not fall but floats.
        let mut floating = Vec::new();
        for u in &mut self.units {
            if u.alive && u.is_priest && !u.floating && u.carried_by.is_none() && gone(u.cell()) {
                u.floating = true;
                u.path.clear();
                u.task = Task::Idle;
                floating.push((u.kind.clone(), u.cell(), u.owner));
            }
        }
        for (kind, at, owner) in lost {
            self.emit(EventKind::UnitLost, &kind, at, owner);
        }
        for (kind, at, owner) in floating {
            self.emit(EventKind::Floating, &kind, at, owner);
        }
    }

    /// Advance crumbling: doomed cells count down and fall, taking units with them.
    fn crumble(&mut self) {
        // First the crack, once the hold is over.
        let mut cracked: Option<Cell> = None;
        for (c, t) in self.cracking.iter_mut() {
            *t = t.saturating_sub(1);
            if *t == 0 {
                if let Some(state) = self.bridges.get_mut(c) {
                    if *state == BridgeState::Normal {
                        *state = BridgeState::Cracked;
                        cracked.get_or_insert(*c);
                    }
                }
            }
        }
        self.cracking.retain(|_, t| *t > 0);
        if let Some(c) = cracked {
            self.bridge_version += 1;
            let owner = self.bridge_owners.get(&c).copied().unwrap_or(0);
            self.emit(EventKind::BridgeCracked, "", c, owner);
        }
        let mut fell = Vec::new();
        for (c, t) in self.doomed.iter_mut() {
            *t = t.saturating_sub(1);
            if *t == 0 {
                fell.push(*c);
            }
        }
        if fell.is_empty() {
            return;
        }
        let owner = self.bridge_owners.get(&fell[0]).copied().unwrap_or(0);
        self.emit(EventKind::BridgeFell, "", fell[0], owner);
        for c in &fell {
            self.doomed.remove(c);
            self.cracking.remove(c);
            self.bridges.remove(c);
        }
        self.prune_bridge_owners();
        self.bridge_version += 1;
        let reached = self.supported();
        self.strand(&|c| !reached.contains(&c));
        self.settle();
    }

    /// Connection mask of a bridge cell (north 1, east 2, south 4, west 8):
    /// a side connects when the neighbour is bridge or island.
    pub fn bridge_connections(&self, cell: Cell) -> u8 {
        let mut m = 0;
        for (bit, dx, dy) in [(1u8, 0, -1), (2, 1, 0), (4, 0, 1), (8, -1, 0)] {
            if self.is_ground(cell.offset(dx, dy)) {
                m |= bit;
            }
        }
        m
    }

    /// Check whether a structure of `rules` may be dropped with its hotspot at `cell`.
    ///
    /// Buildings need island ground under every cell. A `createsisland` type
    /// may instead be placed wholly in the sky against an open bridge end,
    /// where it will make its own island (the manual's "just off the end of
    /// a bridge piece"). Nothing is ever dropped onto bridge cells.
    pub fn can_drop(&self, rules: &TypeRules, cell: Cell) -> Result<(), DropError> {
        let probe = Structure::new("", cell, rules.foot_x, rules.foot_y, Walk::Free);
        let cells: Vec<Cell> = probe.cells().collect();
        let on_land = cells.iter().filter(|&&c| self.is_land(c)).count();
        if rules.creates_island && on_land == 0 {
            for &c in &cells {
                if self.is_bridge(c) {
                    return Err(DropError::NotGround(c));
                }
            }
            let touches_end = cells.iter().any(|&c| {
                [(0, -1), (1, 0), (0, 1), (-1, 0)]
                    .iter()
                    .any(|&(dx, dy)| self.is_open_end(c.offset(dx, dy)))
            });
            if !touches_end {
                return Err(DropError::NotAtBridgeEnd);
            }
        } else if rules.creates_island && on_land != cells.len() {
            let c = cells
                .iter()
                .find(|&&c| !self.is_land(c))
                .copied()
                .unwrap_or(cell);
            return Err(DropError::Straddling(c));
        }
        for &c in &cells {
            if !rules.creates_island && !self.is_land(c) {
                return Err(DropError::NotGround(c));
            }
            if self.structure_at(c).is_some() {
                return Err(DropError::Occupied(c));
            }
            if !rules.may_drop_on_rim && self.rims_enforced && self.is_rim(c) {
                return Err(DropError::OnRim(c));
            }
            if self.units.iter().any(|u| u.alive && u.cell() == c) {
                return Err(DropError::UnitInTheWay(c));
            }
        }
        Ok(())
    }

    /// Drop a structure of type `kind`. Sky under a `createsisland` type
    /// becomes platform ground.
    pub fn drop_structure(
        &mut self,
        kind: &str,
        rules: &TypeRules,
        cell: Cell,
    ) -> Result<usize, DropError> {
        self.drop_structure_for(0, kind, rules, cell)
    }

    /// Energy sources of `owner` whose circle covers `cell`, counted by theme.
    /// Returns `(themed matches of `theme`, all sources)`.
    pub fn energy_at(&self, owner: u8, cell: Cell, theme: Theme) -> (u8, u8) {
        let g = &self.cfg.grid;
        let (cx, cy) = cell.centre_px(g);
        let r = self.cfg.energy.range_px;
        let mut themed = 0u8;
        let mut all = 0u8;
        for s in &self.structures {
            let Some(t) = s.produces else { continue };
            if s.owner != owner || !s.complete() {
                continue;
            }
            let (sx, sy) = s.centre().centre_px(g);
            let (dx, dy) = (sx - cx, sy - cy);
            if dx * dx + dy * dy <= r * r {
                all = all.saturating_add(1);
                if t == theme {
                    themed = themed.saturating_add(1);
                }
            }
        }
        (themed, all)
    }

    /// Whether `owner` has the Energy to place `rules` with its hotspot at `cell`.
    pub fn check_energy(&self, owner: u8, rules: &TypeRules, cell: Cell) -> Result<(), DropError> {
        let Some(need) = rules.energy else {
            return Ok(());
        };
        let probe = Structure::new("", cell, rules.foot_x, rules.foot_y, Walk::Free);
        let (themed, all) = self.energy_at(owner, probe.centre(), need.theme);
        let themed_ok = need.theme == Theme::Sun || themed >= need.themed;
        if themed_ok && all >= need.total() {
            Ok(())
        } else {
            Err(DropError::NotEnoughEnergy {
                need,
                themed,
                any: all.saturating_sub(themed.min(need.themed)),
            })
        }
    }

    /// Ownership for drops: on land, every footprint cell must be the owner's;
    /// in the sky, the touched open end must be the owner's.
    pub fn check_ownership(
        &self,
        owner: u8,
        rules: &TypeRules,
        cell: Cell,
    ) -> Result<(), DropError> {
        let probe = Structure::new("", cell, rules.foot_x, rules.foot_y, Walk::Free);
        let cells: Vec<Cell> = probe.cells().collect();
        if cells.iter().any(|&c| self.is_land(c)) {
            let allowed = |c: Cell| match self.island_at(c) {
                Some(i) => self.may_build_on_island(owner, i),
                None => self.ground_owner(c) == Some(owner),
            };
            if cells.iter().all(|&c| allowed(c)) {
                Ok(())
            } else {
                Err(DropError::NotOwnGround)
            }
        } else {
            let own_end = cells.iter().any(|&c| {
                [(0, -1), (1, 0), (0, 1), (-1, 0)].iter().any(|&(dx, dy)| {
                    let n = c.offset(dx, dy);
                    self.is_open_end(n) && self.bridge_owners.get(&n) == Some(&owner)
                })
            });
            if own_end {
                Ok(())
            } else {
                Err(DropError::NotOwnGround)
            }
        }
    }

    /// Drop for a given owner. Geysers and map layout aside, the owner pays
    /// the cost, needs the Knowledge, and (for the local player) the Energy.
    pub fn drop_structure_for(
        &mut self,
        owner: u8,
        kind: &str,
        rules: &TypeRules,
        cell: Cell,
    ) -> Result<usize, DropError> {
        self.can_drop(rules, cell)?;
        if self.energy_enforced {
            self.check_ownership(owner, rules, cell)?;
            if !self.tech_allowed.is_empty() && !self.tech_allowed.contains(&kind.to_lowercase()) {
                return Err(DropError::NotAllowed);
            }
            if let Some(bit) = rules.tech_bit {
                if !self.known_tech[self.slot(owner)].contains(&bit) {
                    return Err(DropError::UnknownTech(bit));
                }
            }
            self.check_energy(owner, rules, cell)?;
            self.check_production(owner, kind, rules)?;
        }
        // Geysers are placed by the map, not bought; everything else costs its type's price.
        let slot = self.slot(owner);
        let price = if rules.is_geyser { 0 } else { rules.cost };
        if price > self.powers[slot] {
            return Err(DropError::NotEnoughPower {
                cost: price,
                have: self.powers[slot],
            });
        }
        self.powers[slot] -= price;
        self.start_refresh(owner, kind, rules);
        let mut s = Structure::new(kind, cell, rules.foot_x, rules.foot_y, rules.walk);
        s.drop_blocking = rules.drop_blocking;
        s.blocks_bridges = rules.is_edge_farm;
        s.is_fence = rules.is_fence;
        s.fence_range = rules.fence_range;
        s.fence_hp_per_sec = rules.fence_hp_per_sec;
        s.stock = if rules.is_geyser && self.cfg.economy.geyser_stock_from_cost {
            rules.cost
        } else {
            0
        };
        s.is_temple = rules.is_temple;
        s.is_outpost = rules.is_outpost;
        s.is_obelisk = rules.is_obelisk;
        s.owner = owner;
        s.hp = self.ranked(owner, rules, rules.max_hit_points);
        s.max_hp = s.hp;
        s.cost = rules.cost;
        s.threat = rules.threat;
        s.is_altar = rules.is_altar;
        s.produces = rules.produces;
        s.theme = rules.theme;
        if rules.is_workshop {
            s.slots = self.cfg.production.workshop_slots[0];
        }
        // Rules built without the hook (tests, plain types) shoot at the ground.
        // A barricade post's range and damage belong to its barrier, not a gun.
        let a = rules.air_attack.unwrap_or(AirAttack {
            air_range: 0,
            air_damage: 0,
            ground: true,
        });
        if !rules.is_fence {
            let ground = a.ground && rules.range > 0 && rules.hp_per_sec > 0;
            if ground || a.air_range > 0 {
                let burst = self.cfg.combat.bursts.get(&kind.to_lowercase()).cloned();
                let continuous = burst.as_ref().is_some_and(|b| b.shots == 0);
                let shots = burst.as_ref().map(|b| b.shots.max(1)).unwrap_or(1) as i32;
                let (damage, air_damage, delay) =
                    if let Some(b) = burst.as_ref().filter(|_| continuous) {
                        // Without pause: a shot every interval, each the interval's worth of the rate.
                        let per =
                            |rate: i32| ((rate as f64 * b.interval_seconds).round() as i32).max(1);
                        let air_rate = rules.air_attack.map(|x| x.air_damage).unwrap_or(0);
                        (
                            self.ranked(owner, rules, per(rules.hp_per_sec)),
                            if air_rate > 0 {
                                self.ranked(owner, rules, per(air_rate))
                            } else {
                                0
                            },
                            self.cfg.ticks(b.interval_seconds).max(1),
                        )
                    } else {
                        (
                            (self.ranked(owner, rules, rules.damage_per_shot) / shots).max(1),
                            (self.ranked(owner, rules, rules.air_damage_per_shot) / shots)
                                .max(if a.air_range > 0 { 1 } else { 0 }),
                            self.cfg.ticks(rules.delay_between_shots),
                        )
                    };
                s.weapon = Some(Weapon {
                    range: rules.range,
                    damage,
                    delay,
                    cardinal_only: rules.cardinal_only,
                    ground,
                    air_range: a.air_range,
                    air_damage,
                    burst: if continuous { 1 } else { shots as u32 },
                    burst_gap: if continuous {
                        0
                    } else {
                        burst
                            .map(|b| self.cfg.ticks(b.interval_seconds).max(1))
                            .unwrap_or(0)
                    },
                });
            }
        }
        s.launches = rules.launches.clone();
        if rules.creates_island {
            let mut changed = false;
            for c in s.cells() {
                if !self.is_land(c) {
                    self.platforms.insert(c);
                    self.platform_owners.insert(c, owner);
                    changed = true;
                }
            }
            if changed {
                self.terrain_version += 1;
                // The new island now supports whatever touches it.
                self.doomed
                    .retain(|c, _| !Self::touches_land_static(&self.islands, &self.platforms, *c));
            }
        }
        let centre = s.centre();
        let claims = s.is_outpost;
        // In play, a stream must build the structure; the map's layout stands at once.
        let build_ticks = if self.energy_enforced && !rules.is_geyser && rules.build_seconds > 0.0 {
            self.cfg.ticks(rules.build_seconds)
        } else {
            0
        };
        if build_ticks > 0 {
            s.building = build_ticks;
            s.build_ticks = build_ticks;
            s.hp = Self::shell_health(s.max_hp, self.cfg.construction.start_health_percent, 0.0);
        }
        s.id = self.next_structure_id;
        self.next_structure_id += 1;
        self.structures.push(s);
        self.structure_version += 1;
        if claims {
            // The manual: an Outpost gives you ownership of the neutral island.
            if let Some(i) = self
                .island_at(centre)
                .filter(|&i| self.island_neutral.get(i).copied().unwrap_or(false))
            {
                self.island_owners[i] = Some(owner);
            }
        }
        if build_ticks > 0 {
            self.emit(EventKind::Placed, kind, centre, owner);
        } else {
            self.emit(EventKind::Built, kind, centre, owner);
        }
        Ok(self.structures.len() - 1)
    }

    /// Add a unit of type `kind` at `cell`. Returns its index.
    pub fn spawn_unit(&mut self, kind: &str, rules: &TypeRules, cell: Cell) -> Option<usize> {
        self.spawn_unit_for(0, kind, rules, cell)
    }

    pub fn spawn_unit_for(
        &mut self,
        owner: u8,
        kind: &str,
        rules: &TypeRules,
        cell: Cell,
    ) -> Option<usize> {
        if !rules.is_air && (!self.is_walkable(cell) || self.standing_on(cell, None).is_some()) {
            return None;
        }
        let mut u = Unit::new(
            kind,
            cell,
            speed_per_tick(&self.cfg, rules.speed),
            self.subcell(),
        );
        u.owner = owner;
        u.hp = self.ranked(owner, rules, rules.max_hit_points.max(1));
        u.max_hp = u.hp;
        u.threat = rules.threat;
        u.is_priest = rules.is_priest;
        u.is_transport = rules.is_transport;
        u.is_air = rules.is_air;
        u.is_flyer = rules.is_flyer;
        u.strike = self.ranked(owner, rules, rules.damage_per_shot);
        u.range = rules.range;
        u.delay = self.cfg.ticks(rules.delay_between_shots);
        u.life = self.attacker_life(kind);
        if u.is_priest {
            self.players.insert(owner);
        }
        self.units.push(u);
        Some(self.units.len() - 1)
    }

    /// After a sacrifice: a player with no High Priest left is out, and
    /// the last one standing wins (the manual: to win, capture the enemy
    /// High Priests and Sacrifice them).
    fn judge(&mut self, victim: u8, at: Cell) {
        if !self.players.contains(&victim) || self.out.contains(&victim) {
            return;
        }
        if self
            .units
            .iter()
            .any(|u| u.alive && u.is_priest && u.owner == victim)
        {
            return;
        }
        self.out.insert(victim);
        self.emit(EventKind::Eliminated, "priest", at, victim);
        let standing: Vec<u8> = self.players.difference(&self.out).copied().collect();
        let one_side = standing
            .iter()
            .all(|&a| standing.iter().all(|&b| !self.hostile(a, b)));
        if self.players.len() >= 2 && !standing.is_empty() && one_side && self.winner.is_none() {
            self.winner = Some(standing[0]);
            for &w in &standing {
                self.emit(EventKind::Victory, "", at, w);
            }
        }
    }

    /// A player's unit: pays the cost and, under the rules, needs the
    /// Energy, Knowledge and production a building would.
    pub fn place_unit_for(
        &mut self,
        owner: u8,
        kind: &str,
        rules: &TypeRules,
        cell: Cell,
    ) -> Result<usize, DropError> {
        if !rules.is_air && !self.is_walkable(cell) {
            return Err(DropError::NotGround(cell));
        }
        if !rules.is_air && self.standing_on(cell, None).is_some() {
            return Err(DropError::UnitInTheWay(cell));
        }
        if self.energy_enforced {
            if let Some(bit) = rules.tech_bit {
                if !self.known_tech[self.slot(owner)].contains(&bit) {
                    return Err(DropError::UnknownTech(bit));
                }
            }
            self.check_energy(owner, rules, cell)?;
            self.check_production(owner, kind, rules)?;
        }
        let slot = self.slot(owner);
        if rules.cost > self.powers[slot] {
            return Err(DropError::NotEnoughPower {
                cost: rules.cost,
                have: self.powers[slot],
            });
        }
        self.powers[slot] -= rules.cost;
        let i = self
            .spawn_unit_for(owner, kind, rules, cell)
            .ok_or(DropError::NotGround(cell))?;
        self.start_refresh(owner, kind, rules);
        self.emit(EventKind::Built, kind, cell, owner);
        Ok(i)
    }

    /// Ticks an aerial attacker of `kind` flies before refuelling or falling;
    /// unlimited for kinds the rules do not list.
    fn attacker_life(&self, kind: &str) -> u32 {
        let Some(a) = self.cfg.air.attackers.get(kind) else {
            return u32::MAX;
        };
        let own = self
            .types
            .get(kind)
            .map(|r| r.life_span)
            .filter(|&s| s > 0.0);
        self.cfg.ticks(
            a.life_seconds
                .or(own)
                .unwrap_or(self.cfg.air.default_life_seconds),
        )
    }

    /// Battle units (types that need Energy) must come from a Workshop that
    /// has them in production, except Temple-provided types, which need a Temple.
    pub fn check_production(
        &self,
        owner: u8,
        kind: &str,
        rules: &TypeRules,
    ) -> Result<(), DropError> {
        if self.is_temple_type(kind) {
            if !self
                .structures
                .iter()
                .any(|s| s.is_temple && s.complete() && s.owner == owner)
            {
                return Err(DropError::NoTemple);
            }
            return self.check_refresh(owner, kind);
        }
        if rules.energy.is_none() {
            return Ok(());
        }
        if !self.in_production(owner, kind) {
            return Err(DropError::NotInProduction);
        }
        self.check_refresh(owner, kind)
    }

    /// Whether the Production window offers `kind` again to `owner`.
    fn check_refresh(&self, owner: u8, kind: &str) -> Result<(), DropError> {
        match self.refresh_ticks(owner, kind) {
            Some(ticks) => Err(DropError::Refreshing { ticks }),
            None => Ok(()),
        }
    }

    fn refresh_ticks(&self, owner: u8, kind: &str) -> Option<u32> {
        self.refreshing
            .iter()
            .find(|(o, k, _)| *o == owner && k.eq_ignore_ascii_case(kind))
            .map(|(_, _, t)| *t)
    }

    /// Seconds until `kind` is back on offer to `owner`, if it is not now.
    pub fn refresh_left(&self, owner: u8, kind: &str) -> Option<f64> {
        self.refresh_ticks(owner, kind)
            .map(|t| t as f64 / self.cfg.sim.tick_hz as f64)
    }

    /// A unit was placed: take it off offer for its refresh time.
    fn start_refresh(&mut self, owner: u8, kind: &str, rules: &TypeRules) {
        if !self.energy_enforced || rules.refresh_seconds <= 0.0 {
            return;
        }
        let ticks = self.cfg.ticks(rules.refresh_seconds);
        match self
            .refreshing
            .iter_mut()
            .find(|(o, k, _)| *o == owner && k.eq_ignore_ascii_case(kind))
        {
            Some(r) => r.2 = ticks,
            None => self.refreshing.push((owner, kind.to_lowercase(), ticks)),
        }
    }

    /// Count the refresh waits down.
    fn run_refresh(&mut self) {
        for r in &mut self.refreshing {
            r.2 = r.2.saturating_sub(1);
        }
        self.refreshing.retain(|r| r.2 > 0);
    }

    fn is_temple_type(&self, kind: &str) -> bool {
        self.cfg
            .production
            .temple_types
            .iter()
            .any(|t| t.eq_ignore_ascii_case(kind))
    }

    pub fn in_production(&self, owner: u8, kind: &str) -> bool {
        self.structures
            .iter()
            .any(|s| s.owner == owner && s.production.iter().any(|k| k.eq_ignore_ascii_case(kind)))
    }

    /// Put `kind` into a free slot of one of the owner's Workshops able to
    /// produce it, choosing the first in structure order. Idempotent.
    pub fn put_into_production(
        &mut self,
        owner: u8,
        kind: &str,
        rules: &TypeRules,
        scripts: &Scripts,
    ) -> Result<usize, ProductionError> {
        if rules.energy.is_none() || self.is_temple_type(kind) {
            return Err(ProductionError::NotProducible);
        }
        if let Some(i) = self.structures.iter().position(|s| {
            s.owner == owner && s.production.iter().any(|k| k.eq_ignore_ascii_case(kind))
        }) {
            return Ok(i);
        }
        let mut able = false;
        for (i, s) in self.structures.iter().enumerate() {
            if s.owner != owner || s.slots == 0 || !s.complete() {
                continue;
            }
            if !scripts
                .workshop_can_produce(s.theme, rules.theme, rules.level)
                .unwrap_or(false)
            {
                continue;
            }
            able = true;
            if s.production.len() < s.slots {
                self.structures[i].production.push(kind.to_string());
                self.structure_version += 1;
                return Ok(i);
            }
        }
        Err(if able {
            ProductionError::NoFreeSlot
        } else {
            ProductionError::NoWorkshop
        })
    }

    /// Clear a Workshop's production slot.
    pub fn take_out_of_production(&mut self, workshop: usize, kind: &str) -> bool {
        let Some(s) = self.structures.get_mut(workshop) else {
            return false;
        };
        let before = s.production.len();
        s.production.retain(|k| !k.eq_ignore_ascii_case(kind));
        if s.production.len() != before {
            self.structure_version += 1;
            true
        } else {
            false
        }
    }

    /// Grant a Knowledge bit to an owner.
    pub fn grant_tech(&mut self, owner: u8, bit: u8) -> bool {
        let slot = self.slot(owner);
        self.known_tech[slot].insert(bit)
    }

    pub fn knows_tech(&self, owner: u8, bit: u8) -> bool {
        self.known_tech[self.slot(owner)].contains(&bit)
    }

    /// The level of an owner's Altar: the highest unit level a sacrifice offers.
    pub fn altar_level(&self, owner: u8) -> u8 {
        self.altar_levels
            .get(self.slot(owner))
            .copied()
            .unwrap_or(1)
            .max(1)
    }

    /// How many times the owner has learnt everything and started over.
    pub fn rank(&self, owner: u8) -> u8 {
        self.ranks.get(self.slot(owner)).copied().unwrap_or(0)
    }

    /// The hits and damage of the owner's new Battle units, as a share of the type's.
    fn rank_factor(&self, owner: u8) -> f64 {
        1.0 + self.rank(owner) as f64 * self.cfg.knowledge.rank_bonus_percent as f64 / 100.0
    }

    fn ranked(&self, owner: u8, rules: &TypeRules, value: i32) -> i32 {
        if self.energy_enforced && rules.energy.is_some() {
            (value as f64 * self.rank_factor(owner)).round() as i32
        } else {
            value
        }
    }

    /// Everything known and the Altar at the top: the island returns to
    /// Level One and the Rank rises (the manual).
    fn rank_up(&mut self, owner: u8) {
        let slot = self.slot(owner);
        if self.ranks.len() <= slot {
            self.ranks.resize(slot + 1, 0);
        }
        self.ranks[slot] = self.ranks[slot].saturating_add(1);
        self.known_tech[slot].clear();
        if self.altar_levels.len() <= slot {
            self.altar_levels.resize(slot + 1, 1);
        }
        self.altar_levels[slot] = 1;
    }

    /// Whether the owner has a sacrifice whose Knowledge is still to be chosen.
    pub fn pending_choice(&self, owner: u8) -> bool {
        self.pending_knowledge.contains(&owner)
    }

    /// The types a sacrifice offers the owner now: those with a Knowledge
    /// bit the owner lacks, of a level the Altar allows, lowest level first.
    pub fn knowledge_choices(&self, owner: u8) -> Vec<String> {
        let slot = self.slot(owner);
        let altar = self.altar_level(owner) as i64;
        let mut offered: Vec<(i64, String)> = self
            .types
            .iter()
            .filter_map(|(name, r)| {
                let bit = r.tech_bit?;
                let level = r.level.max(1);
                (!self.known_tech[slot].contains(&bit) && level <= altar)
                    .then(|| (level, name.clone()))
            })
            .collect();
        offered.sort();
        offered.dedup();
        offered.into_iter().map(|(_, n)| n).collect()
    }

    /// The names of the types the owner knows, for the hook.
    pub fn known_kinds(&self, owner: u8) -> Vec<String> {
        let slot = self.slot(owner);
        let mut v: Vec<String> = self
            .types
            .iter()
            .filter(|(_, r)| {
                r.tech_bit
                    .is_some_and(|b| self.known_tech[slot].contains(&b))
            })
            .map(|(n, _)| n.clone())
            .collect();
        v.sort();
        v
    }

    fn take_pending_choice(&mut self, owner: u8) -> Result<(), String> {
        let i = self
            .pending_knowledge
            .iter()
            .position(|&o| o == owner)
            .ok_or("no sacrifice awaits a choice")?;
        self.pending_knowledge.remove(i);
        Ok(())
    }

    /// Spend a sacrifice on the Knowledge of `kind`. Returns its bit.
    pub fn learn(&mut self, owner: u8, kind: &str) -> Result<u8, String> {
        let kind = kind.to_lowercase();
        if !self.knowledge_choices(owner).contains(&kind) {
            return Err(format!("{kind} is not on offer"));
        }
        let bit = self
            .types
            .get(&kind)
            .and_then(|r| r.tech_bit)
            .ok_or("no Knowledge bit")?;
        self.take_pending_choice(owner)?;
        self.grant_tech(owner, bit);
        let at = self
            .structures
            .iter()
            .find(|s| s.is_altar && s.owner == owner)
            .map(|s| s.centre())
            .unwrap_or(Cell::new(0, 0));
        self.emit(EventKind::Learned, &kind, at, owner);
        Ok(bit)
    }

    /// Spend a sacrifice on raising the Altar a level. Returns the new level.
    pub fn upgrade_altar(&mut self, owner: u8) -> Result<u8, String> {
        if self.deny_ascend {
            return Err("this mission does not allow raising the Altar".into());
        }
        let level = self.altar_level(owner);
        if level >= self.cfg.knowledge.altar_levels {
            return Err(format!("the Altar is already at level {level}"));
        }
        self.take_pending_choice(owner)?;
        let slot = self.slot(owner);
        if self.altar_levels.len() <= slot {
            self.altar_levels.resize(slot + 1, 1);
        }
        self.altar_levels[slot] = level + 1;
        Ok(level + 1)
    }

    /// Let the `knowledge_choice` hook spend the owner's pending sacrifice:
    /// what it chose, if anything.
    pub fn auto_choose_knowledge(&mut self, owner: u8, scripts: &Scripts) -> Option<String> {
        if !self.pending_choice(owner) {
            return None;
        }
        let (known, offered) = (self.known_kinds(owner), self.knowledge_choices(owner));
        let choice = scripts
            .knowledge_choice(
                &known,
                &offered,
                self.altar_level(owner) as i64,
                self.cfg.knowledge.altar_levels as i64,
            )
            .ok()
            .flatten();
        let ok = match &choice {
            Some(c) if c.eq_ignore_ascii_case("upgrade") => self.upgrade_altar(owner).is_ok(),
            Some(c) => self.learn(owner, c).is_ok(),
            None => false,
        };
        if !ok {
            // Nothing taken, or a choice the rules refuse: the sacrifice is
            // spent all the same rather than stalling the owner for good.
            let _ = self.take_pending_choice(owner);
            return None;
        }
        choice
    }

    /// Give an Obelisk a Spell from the rules' pool, by weight, from a
    /// draw seeded by the rules and the Obelisk's index: the same map
    /// always holds the same Spells.
    pub fn assign_obelisk_spell(&mut self, index: usize) {
        let Some(s) = self
            .structures
            .get(index)
            .filter(|s| s.is_obelisk && s.spell.is_none())
        else {
            return;
        };
        let pool = &self.cfg.spells.pool;
        let total: u64 = pool.values().map(|&w| w as u64).sum();
        if total == 0 {
            return;
        }
        let mut rng = Pcg32::seed_from_u64(
            self.cfg.spells.seed ^ (index as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15),
        );
        let mut pick = rng.random_range(0..total);
        let _ = s;
        for (name, &w) in pool {
            if pick < w as u64 {
                self.structures[index].spell = Some(name.clone());
                return;
            }
            pick -= w as u64;
        }
    }

    /// Order a Transport to read an Obelisk and learn its Spell.
    pub fn order_read(&mut self, unit: usize, obelisk: usize) -> bool {
        let (Some(u), Some(o)) = (self.units.get(unit), self.structures.get(obelisk)) else {
            return false;
        };
        if !u.alive
            || !u.is_transport
            || u.stunned
            || u.held()
            || !o.is_obelisk
            || o.spell.is_none()
        {
            return false;
        }
        if !self.walk_to_adjacent(unit, obelisk) {
            return false;
        }
        self.units[unit].task = Task::Read { obelisk };
        true
    }

    /// Cast the unit's Spell around it: pays the Spell's cost now, lands
    /// after its cast time. The caster halts meanwhile.
    pub fn order_cast(&mut self, unit: usize) -> Result<(), DropError> {
        let Some(u) = self
            .units
            .get(unit)
            .filter(|u| u.alive && !u.stunned && !u.held() && u.carried_by.is_none())
        else {
            return Err(DropError::NotOwnGround);
        };
        let Some(spell) = u.spell.clone() else {
            return Err(DropError::NotInProduction);
        };
        let Some(rules) = self.types.get(&spell).cloned() else {
            return Err(DropError::NotInProduction);
        };
        let slot = self.slot(u.owner);
        if rules.cost > self.powers[slot] {
            return Err(DropError::NotEnoughPower {
                cost: rules.cost,
                have: self.powers[slot],
            });
        }
        self.powers[slot] -= rules.cost;
        let (at, owner) = (u.cell(), u.owner);
        let u = &mut self.units[unit];
        u.path.clear();
        u.task = Task::Idle;
        u.casting = self.cfg.ticks(rules.cast_seconds);
        self.emit(EventKind::Casting, &spell, at, owner);
        Ok(())
    }

    /// A High Priest prays for the rules' prayer Spell (the manual: a
    /// short period of prayer, at a lower cost than a Transport pays).
    pub fn order_pray(&mut self, unit: usize) -> bool {
        let prayer = self.cfg.spells.prayer.clone();
        let Some(rules) = self.types.get(&prayer) else {
            return false;
        };
        let ticks = self.cfg.ticks(rules.pray_seconds);
        let Some(u) = self.units.get_mut(unit).filter(|u| {
            u.alive && u.is_priest && !u.stunned && !u.held() && u.carried_by.is_none()
        }) else {
            return false;
        };
        if u.spell.is_some() {
            return false;
        }
        u.path.clear();
        u.task = Task::Idle;
        u.praying = ticks;
        true
    }

    /// Casts land, prayers end, paralysis and invisibility wear off.
    fn run_spells(&mut self) {
        let prayer = self.cfg.spells.prayer.clone();
        let mut landing = Vec::new();
        for (i, u) in self.units.iter_mut().enumerate() {
            if !u.alive {
                continue;
            }
            u.paralysed = u.paralysed.saturating_sub(1);
            u.invisible = u.invisible.saturating_sub(1);
            if u.praying > 0 {
                u.praying -= 1;
                if u.praying == 0 {
                    u.spell = Some(prayer.clone());
                }
            }
            if u.casting > 0 {
                u.casting -= 1;
                if u.casting == 0 {
                    landing.push(i);
                }
            }
        }
        for s in &mut self.structures {
            s.paralysed = s.paralysed.saturating_sub(1);
        }
        for i in landing {
            self.land_spell(i);
        }
    }

    fn land_spell(&mut self, caster: usize) {
        let Some(spell) = self.units[caster].spell.clone() else {
            return;
        };
        let (Some(rules), Some(effect)) = (
            self.types.get(&spell).cloned(),
            self.cfg.spells.effects.get(&spell).cloned(),
        ) else {
            return;
        };
        let (at, owner) = (self.units[caster].cell(), self.units[caster].owner);
        let range = rules.spell_range;
        let effect_ticks = self.cfg.ticks(rules.effect_seconds);
        let near = |c: Cell| (c.x - at.x).abs() <= range && (c.y - at.y).abs() <= range;
        let structures: Vec<usize> = (0..self.structures.len())
            .filter(|&i| self.structures[i].distance_to(at) <= range)
            .collect();
        let units: Vec<usize> = (0..self.units.len())
            .filter(|&i| i != caster && self.units[i].alive && near(self.units[i].cell()))
            .collect();
        use crate::config::EffectKind::*;
        match effect.kind {
            Damage => {
                if !effect.air_only {
                    for i in structures.into_iter().rev() {
                        self.damage_structure(i, effect.amount);
                    }
                }
                for i in units {
                    if !effect.air_only || self.units[i].is_air {
                        self.damage_unit(i, effect.amount);
                    }
                }
            }
            Summon => {
                let count = if effect.count > 0 {
                    effect.count
                } else {
                    rules.spawns.max(1)
                };
                if let Some((kind, creature)) = effect.unit.as_deref().and_then(|k| {
                    self.types
                        .get(&k.to_lowercase())
                        .cloned()
                        .map(|r| (k.to_lowercase(), r))
                }) {
                    // They take off in a ring round the caster, over sky or land alike.
                    let ring = [
                        (1, 0),
                        (-1, 0),
                        (0, 1),
                        (0, -1),
                        (1, 1),
                        (-1, -1),
                        (1, -1),
                        (-1, 1),
                    ];
                    for k in 0..count as usize {
                        let (dx, dy) = ring[k % ring.len()];
                        let step = 1 + (k / ring.len()) as i32;
                        let cell = at.offset(dx * step, dy * step);
                        if let Some(u) = self.spawn_unit_for(owner, &kind, &creature, cell) {
                            self.emit(EventKind::Launched, &kind, cell, owner);
                            let _ = u;
                        }
                    }
                }
            }
            Heal => {
                for i in structures {
                    let s = &mut self.structures[i];
                    if s.owner == owner && s.max_hp > 0 && s.complete() {
                        s.hp = s.max_hp;
                        s.paralysed = 0;
                    }
                }
                for i in units {
                    let u = &mut self.units[i];
                    if u.owner == owner {
                        u.hp = u.max_hp;
                        u.paralysed = 0;
                        u.invisible = 0;
                    }
                }
            }
            Harden => {
                let cells: Vec<Cell> = self.bridges.keys().copied().filter(|&c| near(c)).collect();
                for c in cells {
                    self.harden_bridge(c);
                }
            }
            Paralyse => {
                for i in structures {
                    self.structures[i].paralysed = effect_ticks;
                }
                for i in units {
                    let u = &mut self.units[i];
                    u.paralysed = effect_ticks;
                    u.path.clear();
                    u.casting = 0;
                }
            }
            Invisible => {
                for i in units {
                    if self.units[i].owner == owner {
                        self.units[i].invisible = effect_ticks;
                    }
                }
            }
            Treason => {
                for i in units {
                    let turns =
                        !self.units[i].is_priest && self.hostile(self.units[i].owner, owner);
                    let u = &mut self.units[i];
                    if turns {
                        u.owner = owner;
                        u.task = Task::Idle;
                        u.path.clear();
                    }
                }
            }
        }
        self.emit(EventKind::Cast, &spell, at, owner);
    }

    /// Order a Transport to capture a stunned enemy priest.
    pub fn order_capture(&mut self, unit: usize, priest: usize) -> bool {
        let (Some(u), Some(p)) = (self.units.get(unit), self.units.get(priest)) else {
            return false;
        };
        if !u.alive || !u.is_transport || u.carrying.is_some() || u.stunned || u.held() {
            return false;
        }
        let takeable = (p.stunned || (p.floating && u.is_air)) && p.invisible == 0;
        let may = p.owner != u.owner && (self.hostile(p.owner, u.owner) || self.any_capture);
        if !p.alive || !p.is_priest || !takeable || !may || p.carried_by.is_some() {
            return false;
        }
        let target = p.cell();
        if !self.walk_next_to(unit, target) {
            return false;
        }
        self.units[unit].task = Task::Capture { priest };
        true
    }

    /// Order a Transport carrying a priest to sacrifice him on the altar at `altar`.
    pub fn order_sacrifice(&mut self, unit: usize, altar: usize) -> bool {
        let (Some(u), Some(a)) = (self.units.get(unit), self.structures.get(altar)) else {
            return false;
        };
        if !u.alive || u.carrying.is_none() || !a.is_altar || a.owner != u.owner {
            return false;
        }
        // The altar is a building: the carrier brings the priest to its side.
        if !self.walk_to_adjacent(unit, altar) {
            return false;
        }
        self.units[unit].task = Task::Sacrifice { altar };
        true
    }

    /// Path a unit onto `target` or, failing that, to a walkable cell next to it.
    fn walk_next_to(&mut self, unit: usize, target: Cell) -> bool {
        let Some(from) = self.units.get(unit).map(|u| u.cell()) else {
            return false;
        };
        if from == target
            || [(0, -1), (1, 0), (0, 1), (-1, 0)]
                .iter()
                .any(|&(dx, dy)| from.offset(dx, dy) == target)
        {
            self.units[unit].path.clear();
            return true;
        }
        let mut targets: Vec<Cell> = [(0, -1), (1, 0), (0, 1), (-1, 0)]
            .iter()
            .map(|&(dx, dy)| target.offset(dx, dy))
            .filter(|&c| self.can_stand(unit, c) && self.standing_on(c, Some(unit)).is_none())
            .collect();
        targets.sort_by_key(|c| (c.x - from.x).abs() + (c.y - from.y).abs());
        for t in targets {
            if self.order_move(unit, t) {
                return true;
            }
        }
        false
    }

    /// Stun and regeneration for priests, and carried units following their carrier.
    fn run_priests(&mut self) {
        let temples: Vec<(u8, Cell)> = self
            .structures
            .iter()
            .filter(|s| s.is_temple)
            .map(|s| (s.owner, s.centre()))
            .collect();
        let heal_range = self.cfg.priest.temple_heal_range;
        let heal_ticks =
            (self.cfg.sim.tick_hz / self.cfg.priest.heal_per_second.max(1)).max(1) as u64;
        for i in 0..self.units.len() {
            let u = &self.units[i];
            if !u.alive {
                continue;
            }
            if let Some(c) = u.carried_by {
                let pos = self.units[c].pos;
                self.units[i].pos = pos;
                continue;
            }
            if !u.is_priest {
                continue;
            }
            let at = u.cell();
            let near_temple = temples.iter().any(|&(o, c)| {
                o == u.owner && (c.x - at.x).abs() <= heal_range && (c.y - at.y).abs() <= heal_range
            });
            if near_temple && u.hp < u.max_hp && self.tick % heal_ticks == 0 {
                self.units[i].hp += 1;
            }
            let landed = self.units[i].floating && self.is_ground(at);
            let u = &mut self.units[i];
            if landed {
                u.floating = false;
            }
            u.stunned = u.hp * 2 <= u.max_hp;
            if u.stunned {
                u.path.clear();
                u.task = Task::Idle;
            }
        }
    }

    /// Salvage one of the player's structures: part of its cost comes back,
    /// scaled by its remaining health, and nearby bridges take the shock of
    /// its removal but nothing else is damaged.
    pub fn salvage(&mut self, index: usize, scripts: &Scripts) -> Option<i32> {
        self.salvage_for(0, index, scripts)
    }

    pub fn salvage_for(&mut self, owner: u8, index: usize, scripts: &Scripts) -> Option<i32> {
        let s = self.structures.get(index)?;
        if s.owner != owner || self.deny_salvage {
            return None;
        }
        let refund = scripts
            .salvage_refund(
                s.cost as i64,
                s.hp.max(0) as i64,
                s.max_hp as i64,
                self.cfg.economy.salvage_refund_percent as i64,
            )
            .unwrap_or(0);
        let slot = self.slot(owner);
        self.powers[slot] += refund;
        let (centre, kind) = (s.centre(), s.kind.clone());
        self.emit(EventKind::Salvaged, &kind, centre, owner);
        self.emit_earned(&kind, centre, owner, refund);
        self.remove_structure(index);
        self.shock_bridges(centre);
        self.settle();
        Some(refund)
    }

    fn remove_structure(&mut self, index: usize) {
        let gone = self.structures.remove(index);
        self.structure_version += 1;
        // A unit's islet goes with the unit; what hung off it alone will
        // find itself unsupported when the ground next settles.
        let islet: Vec<Cell> = gone
            .cells()
            .filter(|&c| self.platforms.contains(c))
            .collect();
        if !islet.is_empty() {
            for c in &islet {
                self.platforms.remove(*c);
                self.platform_owners.remove(c);
            }
            self.terrain_version += 1;
            self.emit(EventKind::IslandFell, "", islet[0], gone.owner);
            self.strand(&|c| islet.contains(&c));
        }
        if gone.is_outpost {
            // A neutral island stays claimed only while an Outpost of its owner stands there.
            if let Some(i) = self
                .island_at(gone.centre())
                .filter(|&i| self.island_neutral.get(i).copied().unwrap_or(false))
            {
                let held = self.structures.iter().any(|s| {
                    s.is_outpost && s.owner == gone.owner && self.island_at(s.centre()) == Some(i)
                });
                if !held {
                    self.island_owners[i] = None;
                }
            }
        }
        for u in &mut self.units {
            if let Some(b) = u.base {
                u.base = if b == index {
                    None
                } else if b > index {
                    Some(b - 1)
                } else {
                    Some(b)
                };
            }
            if let Task::Harvest { geyser, temple, .. } = u.task {
                if geyser == index || temple == index {
                    u.task = Task::Idle;
                } else if geyser > index || temple > index {
                    u.task = Task::Harvest {
                        geyser: if geyser > index { geyser - 1 } else { geyser },
                        temple: if temple > index { temple - 1 } else { temple },
                        carrying: match u.task {
                            Task::Harvest { carrying, .. } => carrying,
                            _ => 0,
                        },
                        work: 0,
                    };
                }
            }
            // A carrier on its way to an Altar that is gone keeps the
            // priest and waits for orders; other Altars keep their number.
            if let Task::Sacrifice { altar } = u.task {
                if altar == index {
                    u.task = Task::Idle;
                    u.path.clear();
                } else if altar > index {
                    u.task = Task::Sacrifice { altar: altar - 1 };
                }
            }
        }
    }

    /// Bridges near an explosion: cracked cells are destroyed, others crack.
    fn shock_bridges(&mut self, centre: Cell) {
        let mut destroyed = Vec::new();
        let mut changed = false;
        let radius = self.cfg.combat.explosion_radius;
        for (c, state) in self.bridges.iter_mut() {
            if (c.x - centre.x).abs() > radius || (c.y - centre.y).abs() > radius {
                continue;
            }
            match *state {
                BridgeState::Cracked => destroyed.push(*c),
                BridgeState::Normal => {
                    *state = BridgeState::Cracked;
                    changed = true;
                }
                BridgeState::Hard => {}
            }
        }
        for c in destroyed {
            self.bridges.remove(&c);
            changed = true;
        }
        if changed {
            self.prune_bridge_owners();
            self.bridge_version += 1;
        }
    }

    /// A structure is destroyed: it explodes, damaging everything nearby
    /// (which may chain) and shocking bridges, then unsupported ground falls.
    pub fn destroy_structure(&mut self, index: usize) {
        if index >= self.structures.len() {
            return;
        }
        let centre = self.structures[index].centre();
        let (radius, damage) = (
            self.cfg.combat.explosion_radius,
            self.cfg.combat.explosion_damage,
        );
        let (kind, owner) = (
            self.structures[index].kind.clone(),
            self.structures[index].owner,
        );
        self.emit(EventKind::Destroyed, &kind, centre, owner);
        self.remove_structure(index);
        self.shock_bridges(centre);
        let near = |c: Cell| (c.x - centre.x).abs() <= radius && (c.y - centre.y).abs() <= radius;
        let victims: Vec<usize> = (0..self.structures.len())
            .filter(|&i| self.structures[i].distance_to(centre) <= radius)
            .collect();
        for i in victims.into_iter().rev() {
            self.damage_structure(i, damage);
        }
        for i in 0..self.units.len() {
            // Flyers are above the blast.
            if self.units[i].alive && !self.units[i].is_air && near(self.units[i].cell()) {
                self.damage_unit(i, damage);
            }
        }
        self.settle();
    }

    pub fn damage_structure(&mut self, index: usize, amount: i32) {
        let Some(s) = self.structures.get_mut(index) else {
            return;
        };
        if s.max_hp == 0 {
            return;
        }
        s.hp -= amount;
        let (halved, owner, at, kind) = (
            s.is_temple && s.hp * 2 <= s.max_hp,
            s.owner,
            s.centre(),
            s.kind.clone(),
        );
        if halved && self.temple_halved.insert(owner) {
            self.emit(EventKind::TempleHalf, &kind, at, owner);
        }
        if self.structures[index].hp <= 0 {
            self.destroy_structure(index);
        }
    }

    /// A shot at a bridge cell: the `bridge_hit` hook says whether it cracks,
    /// breaks or shrugs it off.
    pub fn shoot_bridge(&mut self, cell: Cell, damage: i32, scripts: &Scripts) {
        let Some(&state) = self.bridges.get(&cell) else {
            return;
        };
        let name = match state {
            BridgeState::Normal => "normal",
            BridgeState::Cracked => "cracked",
            BridgeState::Hard => "hard",
        };
        match scripts.bridge_hit(name, damage as i64).as_deref() {
            Ok("crack") => {
                self.crack_bridge(cell);
            }
            Ok("destroy") => {
                self.destroy_bridge(cell);
            }
            _ => {}
        }
    }

    /// Damage dealt by player `by`, who is rewarded for a kill (the manual:
    /// a share of the victim's Storm Power value).
    pub fn damage_structure_by(
        &mut self,
        index: usize,
        amount: i32,
        by: Option<u8>,
        scripts: &Scripts,
    ) {
        let Some(s) = self.structures.get(index) else {
            return;
        };
        let (victim, cost, kind, at) = (s.owner, s.cost, s.kind.clone(), s.centre());
        let kills = s.max_hp > 0 && s.hp - amount <= 0;
        self.damage_structure(index, amount);
        if kills {
            self.reward_kill(by, victim, cost, &kind, at, scripts);
        }
    }

    pub fn damage_unit_by(&mut self, index: usize, amount: i32, by: Option<u8>, scripts: &Scripts) {
        let Some(u) = self.units.get(index) else {
            return;
        };
        let (victim, alive, kind, at) = (u.owner, u.alive, u.kind.clone(), u.cell());
        let cost = self.types.get(&u.kind).map(|r| r.cost).unwrap_or(0);
        self.damage_unit(index, amount);
        if alive && !self.units[index].alive {
            self.reward_kill(by, victim, cost, &kind, at, scripts);
        }
    }

    fn reward_kill(
        &mut self,
        by: Option<u8>,
        victim: u8,
        cost: i32,
        kind: &str,
        at: Cell,
        scripts: &Scripts,
    ) {
        let Some(k) = by.filter(|&k| k != victim) else {
            return;
        };
        let reward = scripts
            .kill_reward(cost as i64, self.cfg.economy.kill_reward_percent as i64)
            .unwrap_or(0);
        let slot = self.slot(k);
        self.powers[slot] += reward;
        self.emit_earned(kind, at, k, reward);
    }

    /// Ground cells a player's streams reach: everything connected by land
    /// or bridge to one of their complete Temples, Workshops or Outposts.
    /// The shells of `owner` no stream reaches: placed where no ground
    /// connects to one of their complete Temples, Workshops or Outposts.
    pub fn unreached_shells(&self, owner: u8) -> Vec<usize> {
        let reach = self.stream_reach(owner);
        self.structures
            .iter()
            .enumerate()
            .filter(|(_, s)| {
                s.owner == owner && !s.complete() && !s.cells().any(|c| reach.contains(&c))
            })
            .map(|(i, _)| i)
            .collect()
    }

    pub fn stream_reach(&self, owner: u8) -> BTreeSet<Cell> {
        let mut reached = BTreeSet::new();
        let ground = Ground::new(self, &[], 1);
        let mut frontier: Vec<Cell> = self
            .structures
            .iter()
            .filter(|s| {
                s.owner == owner && s.complete() && (s.is_temple || s.is_outpost || s.slots > 0)
            })
            .flat_map(|s| s.cells().collect::<Vec<_>>())
            .filter(|&c| ground.is_ground(self, c))
            .collect();
        reached.extend(frontier.iter().copied());
        while let Some(c) = frontier.pop() {
            for (dx, dy) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
                let n = c.offset(dx, dy);
                if ground.is_ground(self, n) && reached.insert(n) {
                    frontier.push(n);
                }
            }
        }
        reached
    }

    /// The health of an undamaged shell at a given build progress: a share
    /// of the full health at first, all of it when the stream is done.
    fn shell_health(max_hp: i32, start_percent: i32, progress: f32) -> i32 {
        let start = start_percent.clamp(0, 100) as f32 / 100.0;
        ((max_hp as f32 * (start + (1.0 - start) * progress)).round() as i32)
            .clamp(1, max_hp.max(1))
    }

    /// Ticks the stream takes to travel a way of `cells` cells.
    pub fn stream_ticks(&self, cells: usize) -> u32 {
        let speed = self.cfg.construction.stream_cells_per_second;
        if speed <= 0.0 {
            0
        } else {
            (cells as f64 / speed * self.cfg.sim.tick_hz as f64).ceil() as u32
        }
    }

    /// The way from the nearest complete source of `owner` to any cell of
    /// `target`'s footprint over ground, source first; none when no
    /// source connects.
    fn stream_way(&self, owner: u8, target: &Structure) -> Vec<Cell> {
        let goal: BTreeSet<Cell> = target.cells().collect();
        let mut parent: BTreeMap<Cell, Cell> = BTreeMap::new();
        let mut frontier: VecDeque<Cell> = VecDeque::new();
        for s in self.structures.iter().filter(|s| {
            s.owner == owner && s.complete() && (s.is_temple || s.is_outpost || s.slots > 0)
        }) {
            for c in s.cells().filter(|&c| self.is_ground(c)) {
                if parent.insert(c, c).is_none() {
                    frontier.push_back(c);
                }
            }
        }
        while let Some(c) = frontier.pop_front() {
            if goal.contains(&c) {
                let mut way = vec![c];
                let mut at = c;
                while parent[&at] != at {
                    at = parent[&at];
                    way.push(at);
                }
                way.reverse();
                return way;
            }
            for (dx, dy) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
                let n = c.offset(dx, dy);
                if self.is_ground(n) && !parent.contains_key(&n) {
                    parent.insert(n, c);
                    frontier.push_back(n);
                }
            }
        }
        Vec::new()
    }

    /// Where the stream to shell `index` is on its way: the way and how
    /// far along it, 0 to 1; none once it has arrived or when no source
    /// connects.
    pub fn stream_travel(&self, index: usize) -> Option<(&[Cell], f32)> {
        let s = self.structures.get(index)?;
        if s.complete() || s.stream.is_empty() {
            return None;
        }
        let total = self.stream_ticks(s.stream.len());
        if s.stream_tick >= total {
            return None;
        }
        Some((&s.stream, s.stream_tick as f32 / total.max(1) as f32))
    }

    /// Streams build every placed shell they can reach; a shell the stream
    /// cannot reach waits, and one it can waits for the stream to arrive
    /// along the ground from its nearest source. Health grows with the build.
    fn run_construction(&mut self) {
        let owners: BTreeSet<u8> = self
            .structures
            .iter()
            .filter(|s| !s.complete())
            .map(|s| s.owner)
            .collect();
        for owner in owners {
            let reach = self.stream_reach(owner);
            let mut done = Vec::new();
            for i in 0..self.structures.len() {
                let s = &self.structures[i];
                if s.owner != owner || s.complete() {
                    continue;
                }
                if !s.cells().any(|c| reach.contains(&c)) {
                    // Cut off: the stream must set out again once a way returns.
                    let s = &mut self.structures[i];
                    s.stream.clear();
                    s.stream_tick = 0;
                    continue;
                }
                if s.stream.is_empty() {
                    let way = self.stream_way(owner, s);
                    let s = &mut self.structures[i];
                    s.stream = way;
                    s.stream_tick = 0;
                }
                let travel = self.stream_ticks(self.structures[i].stream.len());
                if self.structures[i].stream_tick < travel {
                    self.structures[i].stream_tick += 1;
                    continue;
                }
                let start = self.cfg.construction.start_health_percent;
                let s = &mut self.structures[i];
                // The stream adds health as it builds; what enemy fire took stays taken.
                let before = Self::shell_health(s.max_hp, start, s.progress());
                s.building -= 1;
                let after = Self::shell_health(s.max_hp, start, s.progress());
                s.hp = (s.hp + after - before).min(s.max_hp.max(1));
                if s.complete() {
                    s.stream.clear();
                    done.push((s.kind.clone(), s.centre(), s.owner));
                }
            }
            for (kind, at, owner) in done {
                self.structure_version += 1;
                self.emit(EventKind::Built, &kind, at, owner);
            }
        }
    }

    /// Raise a Workshop to its next level for a share of its price (the
    /// manual: twice at most, to Levels Two and Three).
    pub fn upgrade_workshop(&mut self, owner: u8, index: usize) -> Result<u8, DropError> {
        let levels = self.cfg.production.workshop_slots.len();
        let Some(s) = self
            .structures
            .get(index)
            .filter(|s| s.owner == owner && s.slots > 0 && s.complete())
        else {
            return Err(DropError::NotOwnGround);
        };
        let next = s.level as usize;
        if next >= levels {
            return Err(DropError::NotInProduction);
        }
        let price = s.cost * self.cfg.production.upgrade_cost_percent / 100;
        let slot = self.slot(owner);
        if price > self.powers[slot] {
            return Err(DropError::NotEnoughPower {
                cost: price,
                have: self.powers[slot],
            });
        }
        self.powers[slot] -= price;
        let s = &mut self.structures[index];
        s.level += 1;
        s.slots = self.cfg.production.workshop_slots[next];
        self.structure_version += 1;
        Ok(s.level)
    }

    pub fn damage_unit(&mut self, index: usize, amount: i32) {
        let shield = self.cfg.priest.stun_shield;
        let Some(u) = self.units.get_mut(index) else {
            return;
        };
        if !u.alive {
            return;
        }
        if u.is_priest && shield && amount > 0 {
            // The manual: a stunned priest's shield keeps him from being
            // destroyed; nor does the blow that stuns him kill him.
            if u.hp * 2 <= u.max_hp {
                return;
            }
            u.hp = (u.hp - amount).max(1);
            if u.hp * 2 <= u.max_hp {
                u.stunned = true;
                u.path.clear();
                u.task = Task::Idle;
            }
            return;
        }
        u.hp -= amount;
        if u.hp <= 0 {
            u.alive = false;
            u.path.clear();
            u.task = Task::Idle;
            let (kind, at, owner) = (u.kind.clone(), u.cell(), u.owner);
            if let Some(p) = u.carrying.take() {
                if let Some(priest) = self.units.get_mut(p) {
                    priest.carried_by = None;
                }
            }
            self.emit(EventKind::UnitLost, &kind, at, owner);
        }
    }

    /// A shot's shrapnel: every enemy structure and ground unit within
    /// `range` of the hit, other than what the shot struck, takes `damage`.
    #[allow(clippy::too_many_arguments)]
    fn splinter(
        &mut self,
        at: Cell,
        owner: u8,
        damage: i32,
        range: i32,
        chance: f64,
        struck: Target,
        scripts: &Scripts,
    ) {
        if damage <= 0 {
            return;
        }
        let near = |c: Cell| (c.x - at.x).abs() <= range && (c.y - at.y).abs() <= range;
        let structures: Vec<(usize, Cell)> = self
            .structures
            .iter()
            .enumerate()
            .filter(|(j, t)| {
                self.hostile(t.owner, owner)
                    && t.max_hp > 0
                    && struck != Target::Structure(*j)
                    && t.distance_to(at) <= range
            })
            .map(|(j, t)| (j, t.centre()))
            .collect();
        let units: Vec<(usize, Cell)> = self
            .units
            .iter()
            .enumerate()
            .filter(|(j, u)| {
                u.alive
                    && self.hostile(u.owner, owner)
                    && !u.is_air
                    && u.carried_by.is_none()
                    && struck != Target::Unit(*j)
                    && near(u.cell())
            })
            .map(|(j, u)| (j, u.cell()))
            .collect();
        for (j, c) in units {
            if self.dice.random_range(0.0..1.0) < chance {
                self.last_splinters.push((at, c));
                self.damage_unit_by(j, damage, Some(owner), scripts);
            }
        }
        // Highest index first: a destroyed structure shifts the ones after it.
        for (j, c) in structures.into_iter().rev() {
            if self.dice.random_range(0.0..1.0) < chance {
                self.last_splinters.push((at, c));
                self.damage_structure_by(j, damage, Some(owner), scripts);
            }
        }
    }

    /// Every armed structure picks the highest-threat enemy in range and
    /// fires when its cooldown allows. Cannons only fire along their row or column.
    fn run_combat(&mut self, scripts: &Scripts) {
        let mut shots: Vec<(usize, Target)> = Vec::new();
        let lines = self.fence_lines();
        for (i, s) in self.structures.iter().enumerate() {
            let Some(w) = s.weapon else { continue };
            if s.cooldown > 0 || !s.complete() || s.paralysed > 0 {
                continue;
            }
            // Within reach, in line for a cannon, and not behind an enemy's Sun Barricade.
            let in_range = |c: Cell| {
                s.distance_to(c) <= w.range
                    && (!w.cardinal_only || s.in_line(c))
                    && !self.shielded(s.owner, s.centre(), c, &lines)
            };
            let mut best: Option<(i64, Target)> = None;
            for (j, t) in self.structures.iter().enumerate() {
                if !w.ground
                    || !self.hostile(t.owner, s.owner)
                    || t.max_hp == 0
                    || !in_range(t.centre())
                {
                    continue;
                }
                let current = s.target == Some(Aim::Structure(t.id));
                let key = scripts
                    .target_priority(
                        t.threat as i64,
                        s.distance_to(t.centre()) as i64,
                        false,
                        current,
                    )
                    .unwrap_or(0);
                if best.as_ref().is_none_or(|b| b.0 < key) {
                    best = Some((key, Target::Structure(j)));
                }
            }
            // Enemy bridges are targets too, below anything with a threat.
            if w.ground {
                for (&c, &state) in &self.bridges {
                    if state == BridgeState::Hard
                        || self
                            .bridge_owners
                            .get(&c)
                            .is_none_or(|&o| !self.hostile(o, s.owner))
                        || !in_range(c)
                    {
                        continue;
                    }
                    let current = s.target == Some(Aim::Bridge(c));
                    let key = scripts
                        .target_priority(0, s.distance_to(c) as i64, false, current)
                        .unwrap_or(0);
                    if best.as_ref().is_none_or(|b| b.0 < key) {
                        best = Some((key, Target::Bridge(c)));
                    }
                }
            }
            for (j, u) in self.units.iter().enumerate() {
                if !u.alive
                    || !self.hostile(u.owner, s.owner)
                    || u.carried_by.is_some()
                    || u.invisible > 0
                {
                    continue;
                }
                // Flyers are hit only by air weapons within their own reach.
                let reachable = if u.is_air {
                    w.air_range > 0
                        && s.distance_to(u.cell()) <= w.air_range
                        && !self.shielded(s.owner, s.centre(), u.cell(), &lines)
                } else {
                    w.ground && in_range(u.cell())
                };
                if !reachable {
                    continue;
                }
                let current = s.target == Some(Aim::Unit(j));
                let key = scripts
                    .target_priority(
                        u.threat as i64,
                        s.distance_to(u.cell()) as i64,
                        true,
                        current,
                    )
                    .unwrap_or(0);
                if best.as_ref().is_none_or(|b| b.0 < key) {
                    best = Some((key, Target::Unit(j)));
                }
            }
            if let Some((_, target)) = best {
                shots.push((i, target));
            }
        }
        // Resolve in reverse index order so removals do not shift pending shooters.
        for (i, target) in shots.into_iter().rev() {
            let Some(w) = self.structures.get(i).and_then(|s| s.weapon) else {
                continue;
            };
            // A burst: the next shot follows after the gap, the last after
            // what is left of the delay.
            let s = &mut self.structures[i];
            if s.burst_left == 0 {
                s.burst_left = w.burst.max(1);
            }
            s.burst_left -= 1;
            s.cooldown = if s.burst_left > 0 {
                w.burst_gap
            } else {
                w.delay
                    .saturating_sub((w.burst.max(1) - 1) * w.burst_gap)
                    .max(1)
            };
            self.structures[i].target = Some(match target {
                Target::Structure(j) => {
                    Aim::Structure(self.structures.get(j).map(|t| t.id).unwrap_or(0))
                }
                Target::Unit(j) => Aim::Unit(j),
                Target::Bridge(c) => Aim::Bridge(c),
            });
            self.last_shots.push((i, target));
            let (kind, from, owner) = (
                self.structures[i].kind.clone(),
                self.structures[i].centre(),
                self.structures[i].owner,
            );
            let hit = match target {
                Target::Structure(j) => self.structures.get(j).map(|t| t.centre()),
                Target::Unit(j) => self.units.get(j).map(|u| u.cell()),
                Target::Bridge(c) => Some(c),
            };
            self.emit(EventKind::Fired, &kind, from, owner);
            if let Some(at) = hit {
                self.structures[i].aim = Some(at);
                self.emit(EventKind::Hit, &kind, at, owner);
            }
            match target {
                Target::Structure(j) => self.damage_structure_by(j, w.damage, Some(owner), scripts),
                Target::Unit(j) => {
                    // A vapour-like target: only a share of the shots connect.
                    if let Some(&chance) = self.cfg.combat.hit_chance.get(&self.units[j].kind) {
                        if self.dice.random_range(0.0..1.0) >= chance {
                            continue;
                        }
                    }
                    let dmg = if self.units[j].is_air {
                        w.air_damage
                    } else {
                        w.damage
                    };
                    self.damage_unit_by(j, dmg, Some(owner), scripts);
                }
                Target::Bridge(c) => self.shoot_bridge(c, w.damage, scripts),
            }
            if let (Some(at), Some(sh)) = (
                hit,
                self.cfg.combat.shrapnel.get(&kind.to_lowercase()).cloned(),
            ) {
                self.splinter(
                    at,
                    owner,
                    w.damage * sh.percent / 100,
                    sh.range,
                    sh.chance,
                    target,
                    scripts,
                );
            }
        }
        for s in &mut self.structures {
            s.cooldown = s.cooldown.saturating_sub(1);
        }
    }

    /// Order a unit to harvest from the geyser at `geyser` and deliver to the
    /// nearest temple. Fails if there is no temple, the geyser is empty, or the
    /// geyser cannot be reached.
    pub fn order_harvest(&mut self, unit: usize, geyser: usize) -> bool {
        let Some(g) = self.structures.get(geyser) else {
            return false;
        };
        if g.stock <= 0 {
            return false;
        }
        let Some(u) = self.units.get(unit).filter(|u| u.alive) else {
            return false;
        };
        let from = u.cell();
        let owner = u.owner;
        let Some(temple) = self
            .structures
            .iter()
            .enumerate()
            .filter(|(_, s)| (s.is_temple || s.is_outpost) && s.owner == owner)
            .min_by_key(|(_, s)| (s.cell.x - from.x).abs() + (s.cell.y - from.y).abs())
            .map(|(i, _)| i)
        else {
            return false;
        };
        if !self.walk_to_adjacent(unit, geyser) {
            return false;
        }
        self.units[unit].task = Task::Harvest {
            geyser,
            temple,
            carrying: 0,
            work: 0,
        };
        true
    }

    /// Every cell a walker at `from` can get to, its own included. Diagonal
    /// steps may not cut corners, so they lead nowhere straight ones do not.
    pub fn reachable(&self, from: Cell) -> BTreeSet<Cell> {
        let mut seen = BTreeSet::from([from]);
        let mut open = vec![from];
        while let Some(c) = open.pop() {
            for (dx, dy) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
                let n = c.offset(dx, dy);
                if !seen.contains(&n) && self.walk_cost(n).is_some() {
                    seen.insert(n);
                    open.push(n);
                }
            }
        }
        seen
    }

    /// Path a unit to the nearest reachable cell next to a structure.
    fn walk_to_adjacent(&mut self, unit: usize, structure: usize) -> bool {
        let Some(from) = self.units.get(unit).map(|u| u.cell()) else {
            return false;
        };
        let Some(s) = self.structures.get(structure) else {
            return false;
        };
        if s.is_adjacent(from) {
            self.units[unit].path.clear();
            return true;
        }
        let mut targets: Vec<Cell> = s
            .adjacent_cells()
            .into_iter()
            .filter(|&c| self.can_stand(unit, c) && self.standing_on(c, Some(unit)).is_none())
            .collect();
        targets.sort_by_key(|c| (c.x - from.x).abs() + (c.y - from.y).abs());
        for t in targets {
            if self.order_move(unit, t) {
                return true;
            }
        }
        false
    }

    /// Advance standing tasks for units that are not walking.
    fn run_tasks(&mut self) {
        let wait = self.cfg.ticks(self.cfg.walking.wait_seconds);
        for i in 0..self.units.len() {
            let u = &self.units[i];
            if !u.alive || u.is_moving() {
                continue;
            }
            let at = u.cell();
            // A captured priest of an ally, carried home: set free on the
            // carrier's own island, healed, and safe from capture again.
            if let Some(p) = u.carrying.filter(|&p| {
                self.units
                    .get(p)
                    .is_some_and(|p| !self.hostile(p.owner, u.owner))
            }) {
                let home = self
                    .island_at(at)
                    .is_some_and(|i| self.island_owners.get(i).copied().flatten() == Some(u.owner));
                if home {
                    let (kind, owner) = (self.units[p].kind.clone(), self.units[p].owner);
                    self.units[i].carrying = None;
                    self.units[i].task = Task::Idle;
                    let priest = &mut self.units[p];
                    priest.carried_by = None;
                    priest.stunned = false;
                    priest.hp = priest.max_hp;
                    priest.task = Task::Idle;
                    self.emit(EventKind::PriestSaved, &kind, at, owner);
                    continue;
                }
            }
            match u.task {
                Task::Capture { priest } => {
                    let Some(p) = self.units.get(priest) else {
                        self.units[i].task = Task::Idle;
                        continue;
                    };
                    let takeable = (p.stunned || (p.floating && u.is_air)) && p.invisible == 0;
                    if !p.alive || !takeable || p.carried_by.is_some() {
                        self.units[i].task = Task::Idle;
                        continue;
                    }
                    let pc = p.cell();
                    let adjacent = pc == at
                        || [(0, -1), (1, 0), (0, 1), (-1, 0)]
                            .iter()
                            .any(|&(dx, dy)| at.offset(dx, dy) == pc);
                    if adjacent {
                        self.units[priest].carried_by = Some(i);
                        self.units[priest].floating = false;
                        self.units[priest].task = Task::Idle;
                        self.units[i].carrying = Some(priest);
                        self.units[i].task = Task::Idle;
                        let (kind, owner, whose) = (
                            self.units[priest].kind.clone(),
                            self.units[i].owner,
                            self.units[priest].owner,
                        );
                        self.emit(EventKind::Pickup, &kind, pc, owner);
                        self.emit(EventKind::PriestCaptured, &kind, pc, whose);
                    } else if !self.walk_next_to(i, pc) {
                        self.units[i].task = Task::Idle;
                    }
                    continue;
                }
                Task::Read { obelisk } => {
                    let Some(o) = self.structures.get(obelisk).filter(|o| o.is_obelisk) else {
                        self.units[i].task = Task::Idle;
                        continue;
                    };
                    if o.is_adjacent(at) || o.covers(at) {
                        let spell = o.spell.clone();
                        let (kind, owner) = (self.units[i].kind.clone(), self.units[i].owner);
                        self.units[i].spell = spell.clone();
                        self.units[i].task = Task::Idle;
                        if let Some(spell) = spell {
                            self.emit(EventKind::Learned, &spell, at, owner);
                        }
                        let _ = kind;
                    } else if !self.walk_to_adjacent(i, obelisk) {
                        self.units[i].task = Task::Idle;
                    }
                    continue;
                }
                Task::Sacrifice { altar } => {
                    let owner = u.owner;
                    let (Some(a), Some(p)) = (
                        self.structures
                            .get(altar)
                            .filter(|a| a.is_altar && a.owner == u.owner && a.complete()),
                        u.carrying,
                    ) else {
                        self.units[i].task = Task::Idle;
                        continue;
                    };
                    let (centre, beside) = (a.centre(), a.is_adjacent(at) || a.covers(at));
                    if beside {
                        self.units[p].alive = false;
                        self.units[p].carried_by = None;
                        self.units[i].carrying = None;
                        self.units[i].task = Task::Idle;
                        if owner == 0 {
                            self.knowledge += 1;
                        }
                        // The Furies have something to offer: a unit at the
                        // Altar's level, or a higher Altar. Otherwise
                        // everything is known: the Rank rises instead.
                        if !self.knowledge_choices(owner).is_empty()
                            || self.altar_level(owner) < self.cfg.knowledge.altar_levels
                        {
                            self.pending_knowledge.push(owner);
                        } else {
                            self.rank_up(owner);
                            self.emit(EventKind::Learned, "rank", centre, owner);
                        }
                        let (kind, victim) = (self.units[p].kind.clone(), self.units[p].owner);
                        self.emit(EventKind::Sacrificed, &kind, centre, owner);
                        self.judge(victim, centre);
                    } else if !self.walk_to_adjacent(i, altar) {
                        self.units[i].task = Task::Idle;
                    }
                    continue;
                }
                _ => {}
            }
            let Task::Harvest {
                geyser,
                temple,
                carrying,
                work,
            } = u.task
            else {
                continue;
            };
            let (Some(g), Some(t)) = (self.structures.get(geyser), self.structures.get(temple))
            else {
                self.units[i].task = Task::Idle;
                continue;
            };
            // A way that could not be found is looked for again after the
            // walking wait rather than given up: whoever stood in it, or
            // on the cell the unit was making for, may have moved on.
            if u.waited > 0 {
                self.units[i].waited -= 1;
                continue;
            }
            let work_ticks = self.cfg.ticks(self.cfg.economy.work_seconds);
            if carrying == 0 {
                if g.stock <= 0 {
                    self.units[i].task = Task::Idle;
                } else if g.is_adjacent(at) {
                    if work + 1 < work_ticks {
                        self.units[i].task = Task::Harvest {
                            geyser,
                            temple,
                            carrying,
                            work: work + 1,
                        };
                    } else {
                        let take = self.cfg.economy.nugget_power.min(g.stock);
                        self.structures[geyser].stock -= take;
                        if self.structures[geyser].stock == 0 {
                            self.structures[geyser].kind = "emptygeyser".into();
                            self.structure_version += 1;
                        }
                        self.units[i].task = Task::Harvest {
                            geyser,
                            temple,
                            carrying: take,
                            work: 0,
                        };
                        let (kind, centre, owner) = (
                            self.structures[geyser].kind.clone(),
                            self.structures[geyser].centre(),
                            self.units[i].owner,
                        );
                        self.emit(EventKind::Harvested, &kind, centre, owner);
                        // The unit's own pick-up sound, a Golem's grunt.
                        let kind = self.units[i].kind.clone();
                        self.emit(EventKind::Pickup, &kind, at, owner);
                        if !self.walk_to_adjacent(i, temple) {
                            self.units[i].waited = wait;
                        }
                    }
                } else if !self.walk_to_adjacent(i, geyser) {
                    self.units[i].waited = wait;
                }
            } else if t.is_adjacent(at) {
                if work + 1 < work_ticks {
                    self.units[i].task = Task::Harvest {
                        geyser,
                        temple,
                        carrying,
                        work: work + 1,
                    };
                } else {
                    let owner = self.units[i].owner;
                    let slot = self.slot(owner);
                    self.powers[slot] += carrying;
                    let kind = self.units[i].kind.clone();
                    self.emit(EventKind::Dropped, &kind, at, owner);
                    let more = self.structures[geyser].stock > 0;
                    self.units[i].task = if more {
                        Task::Harvest {
                            geyser,
                            temple,
                            carrying: 0,
                            work: 0,
                        }
                    } else {
                        Task::Idle
                    };
                    if more && !self.walk_to_adjacent(i, geyser) {
                        self.units[i].waited = wait;
                    }
                }
            } else if !self.walk_to_adjacent(i, temple) {
                self.units[i].waited = wait;
            }
        }
    }

    /// Order a unit to walk to `cell` along the cheapest walkable path.
    /// Returns `false` if the cell is unreachable.
    pub fn order_move(&mut self, unit: usize, cell: Cell) -> bool {
        let Some(from) = self
            .units
            .get(unit)
            .filter(|u| u.alive && !u.stunned && !u.floating && !u.held() && u.carried_by.is_none())
            .map(|u| u.cell())
        else {
            return false;
        };
        if self.units[unit].is_air {
            // Flyers cross the sky in a straight line.
            let sub = self.subcell();
            let u = &mut self.units[unit];
            u.path.clear();
            u.path.push_back(Pos::cell_centre(cell, sub));
            return true;
        }
        let Some(path) = find_path_costed(from, cell, |c| self.walk_cost(c)) else {
            return false;
        };
        let sub = self.subcell();
        let u = &mut self.units[unit];
        u.path = path.into_iter().map(|c| Pos::cell_centre(c, sub)).collect();
        if u.path.is_empty() {
            // Already in the cell: walk to its centre so the unit settles.
            u.path.push_back(Pos::cell_centre(cell, sub));
        }
        true
    }

    /// A player's move order: cancels any standing task first.
    pub fn command_move(&mut self, unit: usize, cell: Cell) -> bool {
        if let Some(u) = self.units.get_mut(unit) {
            u.task = Task::Idle;
        }
        let ok = self.order_move(unit, cell);
        if ok {
            let (kind, at, owner) = (
                self.units[unit].kind.clone(),
                self.units[unit].cell(),
                self.units[unit].owner,
            );
            self.emit(EventKind::Moved, &kind, at, owner);
        }
        ok
    }

    fn emit(&mut self, what: EventKind, kind: &str, at: Cell, owner: u8) {
        self.events.push(Event {
            what,
            kind: kind.to_string(),
            at,
            owner,
            amount: 0,
        });
    }

    fn emit_earned(&mut self, kind: &str, at: Cell, owner: u8, amount: i32) {
        if amount > 0 {
            self.events.push(Event {
                what: EventKind::Earned,
                kind: kind.to_string(),
                at,
                owner,
                amount,
            });
        }
    }

    /// Everything that happened since the last call, oldest first.
    pub fn take_events(&mut self) -> Vec<Event> {
        std::mem::take(&mut self.events)
    }

    /// Advance the simulation by one tick.
    pub fn step(&mut self, scripts: &Scripts) {
        self.walk();
        self.run_priests();
        self.run_spells();
        self.run_tasks();
        self.run_construction();
        self.run_fences();
        self.run_refresh();
        self.run_new_geysers();
        self.run_air_bases();
        self.run_flyers(scripts);
        self.last_shots.clear();
        self.last_splinters.clear();
        self.run_combat(scripts);
        self.crumble();
        self.tick += 1;
    }

    /// Where the map asks for it, a new geyser island rises now and then
    /// while fewer than the rules' share of geysers hold crystals.
    fn run_new_geysers(&mut self) {
        if !self.more_geysers || self.winner.is_some() {
            return;
        }
        self.geyser_wait += 1;
        if self.geyser_wait < self.cfg.ticks(self.cfg.new_geysers.every_seconds).max(1) {
            return;
        }
        self.geyser_wait = 0;
        let standing = self.structures.iter().filter(|s| s.stock > 0).count();
        let playing = self.players.difference(&self.out).count().max(1);
        if standing < playing * self.cfg.new_geysers.per_player {
            self.raise_geyser();
        }
    }

    /// Put a geyser on an island of its own in clear sky among the others.
    /// Nothing happens when no clear place turns up.
    fn raise_geyser(&mut self) {
        let kind = self.cfg.fort.geyser.clone();
        let Some(rules) = self.types.get(&kind).cloned() else {
            return;
        };
        let (w, h) = (rules.foot_x.max(3), rules.foot_y.max(3));
        let clear = self.cfg.new_geysers.spacing.max(1);
        let corners = |c: Cell| ((c.x, c.y), (c.x, c.y));
        let Some(((x0, y0), (x1, y1))) = self
            .islands
            .iter()
            .flat_map(|i| i.cells())
            .map(corners)
            .reduce(|(a, b), (c, d)| ((a.0.min(c.0), a.1.min(c.1)), (b.0.max(d.0), b.1.max(d.1))))
        else {
            return;
        };
        if x1 - x0 < w || y1 - y0 < h {
            return;
        }
        for _ in 0..60 {
            let at = Cell::new(
                self.dice.random_range(x0..=x1 - w + 1),
                self.dice.random_range(y0..=y1 - h + 1),
            );
            let mut round = (-clear..h + clear)
                .flat_map(|dy| (-clear..w + clear).map(move |dx| at.offset(dx, dy)));
            let near = |c: Cell| {
                (at.x - clear..at.x + w + clear).contains(&c.x)
                    && (at.y - clear..at.y + h + clear).contains(&c.y)
            };
            if self.units.iter().any(|u| u.alive && near(u.cell()))
                || round.any(|c| self.is_ground(c))
            {
                continue;
            }
            self.push_neutral_island(IslandMap::rect(at, w, h));
            let theme = Theme::parse(&self.cfg.new_geysers.theme).unwrap_or(Theme::Sun);
            self.set_island_theme(self.islands.len() - 1, theme);
            // Placed as the map's own geysers are: its rocks stand on the rim.
            let rims = std::mem::replace(&mut self.rims_enforced, false);
            let enforced = std::mem::replace(&mut self.energy_enforced, false);
            let events = self.events.len();
            let placed = self.drop_structure_for(0, &kind, &rules, at.offset(w - 1, h - 1));
            self.rims_enforced = rims;
            self.energy_enforced = enforced;
            // It rose; nobody built it.
            self.events.truncate(events);
            if placed.is_ok() {
                self.emit(EventKind::GeyserRose, &kind, at.offset(w / 2, h / 2), 0);
            }
            return;
        }
    }

    /// Whether a finished enemy weapon could hit something standing at `cell`.
    pub fn under_threat(&self, owner: u8, cell: Cell) -> bool {
        self.structures
            .iter()
            .any(|s| self.hostile(s.owner, owner) && s.complete() && s.reaches(cell))
    }

    /// Bases launch an aerial attacker when theirs is gone and the respawn
    /// wait is over (the manual: each time one is destroyed the base makes
    /// a new one).
    fn run_air_bases(&mut self) {
        let respawn = self.cfg.ticks(self.cfg.air.respawn_seconds);
        for i in 0..self.structures.len() {
            let Some(kind) = self.structures[i].launches.clone() else {
                continue;
            };
            if !self.structures[i].complete()
                || self.structures[i]
                    .flyer
                    .is_some_and(|f| self.units.get(f).is_some_and(|u| u.alive))
            {
                continue;
            }
            if self.structures[i].respawn > 0 {
                self.structures[i].respawn -= 1;
                continue;
            }
            let Some(rules) = self.types.get(&kind).cloned() else {
                continue;
            };
            let (centre, owner) = (self.structures[i].centre(), self.structures[i].owner);
            if let Some(u) = self.spawn_unit_for(owner, &kind, &rules, centre) {
                self.units[u].base = Some(i);
                self.structures[i].flyer = Some(u);
                self.structures[i].respawn = respawn;
                self.emit(EventKind::Launched, &kind, centre, owner);
            }
        }
    }

    /// Aerial attackers hunt the nearest enemy within their base's range,
    /// strike when close, fly home to refuel when their time runs out (or
    /// fall when they cannot), and crack the bridges they cross if their
    /// kind does.
    fn run_flyers(&mut self, scripts: &Scripts) {
        let strike_range = self.cfg.air.strike_range;
        let near = |a: Cell, b: Cell| (a.x - b.x).abs().max((a.y - b.y).abs());
        for i in 0..self.units.len() {
            let u = &self.units[i];
            if !u.alive || !u.is_flyer || u.paralysed > 0 {
                continue;
            }
            let attacker = self.cfg.air.attackers.get(&u.kind).cloned();
            let (at, owner, kind) = (u.cell(), u.owner, u.kind.clone());
            let base = u
                .base
                .filter(|&b| self.structures.get(b).is_some_and(|s| s.flyer == Some(i)));
            let refuels = attacker.as_ref().is_some_and(|a| a.refuels);
            if self.units[i].cooldown > 0 {
                self.units[i].cooldown -= 1;
            }
            if self.units[i].life > 0 && self.units[i].life != u32::MAX {
                self.units[i].life -= 1;
            }
            if self.units[i].life == 0 && !self.units[i].returning {
                if refuels && base.is_some() {
                    self.units[i].returning = true;
                } else {
                    let hp = self.units[i].hp;
                    self.damage_unit(i, hp);
                    continue;
                }
            }
            if self.units[i].returning {
                let Some(b) = base else {
                    let hp = self.units[i].hp;
                    self.damage_unit(i, hp);
                    continue;
                };
                let home = self.structures[b].centre();
                if near(at, home) <= strike_range {
                    self.units[i].life = self.attacker_life(&kind);
                    self.units[i].returning = false;
                } else {
                    self.order_move(i, home);
                }
                continue;
            }
            if attacker.as_ref().is_some_and(|a| a.cracks_bridges)
                && self.bridge_state(at) == Some(BridgeState::Normal)
            {
                self.crack_bridge(at);
            }
            let origin = base.map(|b| self.structures[b].centre()).unwrap_or(at);
            let range = self.units[i].range;
            let hunts = attacker.as_ref().is_some_and(|a| a.hunts_transports);
            let mut best: Option<(i64, Target, Cell)> = None;
            for (j, t) in self.structures.iter().enumerate() {
                if !self.hostile(t.owner, owner) || t.max_hp == 0 || t.distance_to(origin) > range {
                    continue;
                }
                let Ok(Some(key)) =
                    scripts.air_target_priority(t.distance_to(at) as i64, false, false, hunts)
                else {
                    continue;
                };
                if best.as_ref().is_none_or(|b| b.0 < key) {
                    best = Some((key, Target::Structure(j), t.centre()));
                }
            }
            for (j, v) in self.units.iter().enumerate() {
                if !v.alive
                    || !self.hostile(v.owner, owner)
                    || v.is_air
                    || v.carried_by.is_some()
                    || v.invisible > 0
                    || near(v.cell(), origin) > range
                {
                    continue;
                }
                let Ok(Some(key)) = scripts.air_target_priority(
                    near(v.cell(), at) as i64,
                    true,
                    v.is_transport,
                    hunts,
                ) else {
                    continue;
                };
                if best.as_ref().is_none_or(|b| b.0 < key) {
                    best = Some((key, Target::Unit(j), v.cell()));
                }
            }
            let Some((_, target, cell)) = best else {
                self.units[i].path.clear();
                continue;
            };
            if near(at, cell) > strike_range {
                self.order_move(i, cell);
                continue;
            }
            self.units[i].path.clear();
            if self.units[i].cooldown > 0 {
                continue;
            }
            let strike = self.units[i].strike;
            self.units[i].cooldown = self.units[i].delay;
            self.emit(EventKind::Fired, &kind, at, owner);
            self.emit(EventKind::Hit, &kind, cell, owner);
            let killed = match target {
                Target::Structure(j) => {
                    let before = self.structure_version;
                    self.damage_structure_by(j, strike, Some(owner), scripts);
                    self.structure_version != before
                }
                Target::Unit(j) => {
                    self.damage_unit_by(j, strike, Some(owner), scripts);
                    !self.units[j].alive
                }
                Target::Bridge(_) => false,
            };
            if killed && attacker.as_ref().is_some_and(|a| a.kill_extends_life) {
                self.units[i].life = self.attacker_life(&kind);
            }
        }
    }
}

/// Convert a type's `speed` property (cells per second) to fixed-point steps per tick.
pub fn speed_per_tick(cfg: &Config, cells_per_second: f64) -> i32 {
    ((cells_per_second * cfg.walking.subcell as f64) / cfg.sim.tick_hz as f64)
        .round()
        .max(1.0) as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_config;
    use crate::script::test_scripts;

    fn world() -> World {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 8, 4), 0);
        let speed = speed_per_tick(&w.cfg, 1.0);
        let sub = w.subcell();
        w.units
            .push(Unit::new("priest", Cell::new(0, 1), speed, sub));
        w
    }

    const CRUMBLE_TICKS: u32 = 120;
    const NUGGET_POWER: i32 = 200;
    const HEAL_TICKS: u32 = 15;
    const PIECE_SLOTS: usize = 4;

    fn rules(foot: i32) -> TypeRules {
        TypeRules {
            foot_x: foot,
            foot_y: foot,
            ..TypeRules::plain()
        }
    }

    #[test]
    fn orders_only_onto_land() {
        let mut w = world();
        assert!(!w.order_move(0, Cell::new(9, 9)));
        assert!(w.order_move(0, Cell::new(7, 3)));
        for _ in 0..400 {
            w.step(&test_scripts());
        }
        assert_eq!(w.units[0].cell(), Cell::new(7, 3));
        assert!(!w.units[0].is_moving());
        assert_eq!(w.tick, 400);
    }

    #[test]
    fn what_is_reachable_is_what_a_walker_finds_a_way_to() {
        let mut w = world();
        w.push_island(IslandMap::rect(Cell::new(20, 0), 3, 3), 0);
        w.structures
            .push(Structure::new("wall", Cell::new(4, 3), 1, 3, Walk::Blocked));
        let reach = w.reachable(w.units[0].cell());
        for y in -1..5 {
            for x in -1..24 {
                let c = Cell::new(x, y);
                assert_eq!(w.order_move(0, c), reach.contains(&c), "{c:?}");
            }
        }
    }

    #[test]
    fn walks_around_a_blocking_structure() {
        let mut w = world();
        // A 1x4 wall at x=4 covering the whole island height.
        w.structures
            .push(Structure::new("wall", Cell::new(4, 3), 1, 4, Walk::Blocked));
        assert!(!w.is_walkable(Cell::new(4, 2)));
        assert!(!w.order_move(0, Cell::new(7, 1)), "wall seals the island");
        w.structures[0].foot_y = 3; // open a gap at y=0
        assert!(w.order_move(0, Cell::new(7, 1)));
        let mut visited = Vec::new();
        for _ in 0..600 {
            w.step(&test_scripts());
            visited.push(w.units[0].cell());
            if !w.units[0].is_moving() {
                break;
            }
        }
        assert_eq!(w.units[0].cell(), Cell::new(7, 1));
        assert!(
            visited.iter().all(|&c| w.is_walkable(c)),
            "never stood on the wall"
        );
        assert!(visited.contains(&Cell::new(4, 0)), "went through the gap");
    }

    #[test]
    fn avoided_structures_are_passable_but_costly() {
        let mut w = world();
        w.structures.push(Structure::new(
            "factory",
            Cell::new(4, 3),
            1,
            4,
            Walk::Avoid,
        ));
        assert_eq!(w.walk_cost(Cell::new(4, 2)), Some(w.cfg.walking.avoid_cost));
        assert!(w.order_move(0, Cell::new(7, 1)), "still reachable");
    }

    #[test]
    fn drop_rules() {
        let mut w = world();
        let r = rules(2);
        assert_eq!(
            w.can_drop(&r, Cell::new(9, 3)),
            Err(DropError::NotGround(Cell::new(9, 3)))
        );
        assert_eq!(
            w.can_drop(&r, Cell::new(1, 1)),
            Err(DropError::OnRim(Cell::new(0, 1))),
            "island edge is rim"
        );
        w.units.push(Unit::new("golem", Cell::new(2, 1), 9, 256));
        assert_eq!(
            w.can_drop(&r, Cell::new(3, 2)),
            Err(DropError::UnitInTheWay(Cell::new(2, 1)))
        );
        w.units.pop();
        assert_eq!(
            w.can_drop(&r, Cell::new(7, 3)),
            Err(DropError::OnRim(Cell::new(7, 3))),
            "rectangle edge is rim"
        );
        let rim_ok = TypeRules {
            may_drop_on_rim: true,
            ..rules(2)
        };
        assert!(w.can_drop(&rim_ok, Cell::new(7, 3)).is_ok());
        // Interior 2x2 at (3,2) covers (2..3, 1..2): all filled cells.
        let i = w.drop_structure("thing", &r, Cell::new(3, 2)).unwrap();
        assert_eq!(w.structures[i].cells().count(), 4);
        assert_eq!(w.structure_version, 1);
        assert_eq!(
            w.can_drop(&r, Cell::new(3, 2)),
            Err(DropError::Occupied(Cell::new(3, 2)))
        );
    }

    #[test]
    fn bridges_attach_to_ground_and_connect() {
        let mut w = world();
        assert!(!w.place_bridge(Cell::new(3, 1)), "already land");
        assert!(!w.place_bridge(Cell::new(9, 1)), "not adjacent to ground");
        assert!(w.place_bridge(Cell::new(8, 1)), "east of the island edge");
        assert!(w.place_bridge(Cell::new(9, 1)));
        assert!(w.place_bridge(Cell::new(9, 0)));
        assert_eq!(w.bridge_version, 3);
        assert_eq!(
            w.bridge_connections(Cell::new(8, 1)),
            2 | 8,
            "east to bridge, west to island"
        );
        assert_eq!(w.bridge_connections(Cell::new(9, 1)), 1 | 8);
        assert_eq!(w.bridge_connections(Cell::new(9, 0)), 4);
        assert!(w.is_walkable(Cell::new(9, 0)));
        assert!(w.order_move(0, Cell::new(9, 0)), "units walk over bridges");
    }

    #[test]
    fn pieces_attach_to_island_edges_and_open_ends_only() {
        let mut w = world();
        let three_east = [Cell::new(8, 1), Cell::new(9, 1), Cell::new(10, 1)];
        assert_eq!(
            w.can_place_piece(&[Cell::new(7, 1), Cell::new(8, 1)]),
            Err(PieceError::NotSky(Cell::new(7, 1)))
        );
        assert_eq!(
            w.can_place_piece(&[Cell::new(10, 1), Cell::new(11, 1)]),
            Err(PieceError::NoAttachment)
        );
        w.place_piece(&three_east).unwrap();
        assert!(w.is_open_end(Cell::new(10, 1)));
        assert!(!w.is_open_end(Cell::new(9, 1)), "connected on both sides");
        // Attaching to the side of a bridge cell is not allowed, only to an open end or island edge.
        assert_eq!(
            w.can_place_piece(&[Cell::new(9, 0)]),
            Err(PieceError::NoAttachment)
        );
        assert!(w.place_piece(&[Cell::new(11, 1), Cell::new(11, 0)]).is_ok());
        assert_eq!(w.bridges.len(), 5);
    }

    #[test]
    fn destruction_cascades_through_cracked_cells_and_drops_the_rest() {
        let mut w = world();
        for x in 8..14 {
            assert!(w.place_bridge(Cell::new(x, 1)));
        }
        let golem = TypeRules {
            is_unit: true,
            ..TypeRules::plain()
        };
        let far = w.spawn_unit("sunwalker", &golem, Cell::new(13, 1)).unwrap();
        assert!(w.crack_bridge(Cell::new(10, 1)));
        assert!(w.harden_bridge(Cell::new(11, 1)));
        assert!(!w.crack_bridge(Cell::new(11, 1)), "hard cells do not crack");
        assert!(w.destroy_bridge(Cell::new(9, 1)));
        assert!(
            !w.is_bridge(Cell::new(10, 1)),
            "cracked neighbour collapsed with the shock"
        );
        assert_eq!(
            w.bridge_state(Cell::new(11, 1)),
            Some(BridgeState::Hard),
            "hard cells do not crack"
        );
        assert_eq!(
            w.bridge_state(Cell::new(12, 1)),
            Some(BridgeState::Normal),
            "unsupported cells hold sound for a while"
        );
        assert!(w.is_bridge(Cell::new(8, 1)), "still attached to the island");
        let (hold, crumble, step) = (
            w.cfg.ticks(w.cfg.bridges.hold_seconds),
            CRUMBLE_TICKS,
            w.cfg.ticks(w.cfg.bridges.section_seconds),
        );
        for _ in 0..hold {
            w.step(&test_scripts());
        }
        assert_eq!(
            w.bridge_state(Cell::new(12, 1)),
            Some(BridgeState::Cracked),
            "then they crack"
        );
        assert_eq!(
            w.bridge_state(Cell::new(11, 1)),
            Some(BridgeState::Hard),
            "hard cells still do not"
        );
        assert!(
            w.units[far].alive,
            "the golem stands on a cracked bridge for now"
        );
        for _ in 0..crumble {
            w.step(&test_scripts());
        }
        // Three cells hang loose, (11..13, 1): one section, the break at (11, 1).
        assert!(
            !w.is_bridge(Cell::new(11, 1)),
            "hard but unsupported: it crumbled"
        );
        assert!(!w.is_bridge(Cell::new(13, 1)));
        assert!(!w.units[far].alive, "the golem fell with the bridge");
        let _ = step;
        assert!(
            !w.order_move(far, Cell::new(1, 1)),
            "dead units take no orders"
        );
        assert!(w.doomed.is_empty());
    }

    #[test]
    fn a_detached_bridge_falls_section_by_section_from_the_break() {
        let scripts = test_scripts();
        let mut w = world();
        // Nine cells out from the island's east rim, then the first is blown.
        for x in 8..17 {
            assert!(w.place_bridge(Cell::new(x, 1)));
        }
        assert!(w.destroy_bridge(Cell::new(8, 1)));
        let (hold, crumble, step) = (
            w.cfg.ticks(w.cfg.bridges.hold_seconds),
            CRUMBLE_TICKS,
            w.cfg.ticks(w.cfg.bridges.section_seconds),
        );
        assert_eq!(w.cfg.bridges.section_cells, 3);
        let standing = |w: &World| {
            (9..17)
                .filter(|&x| w.is_bridge(Cell::new(x, 1)))
                .collect::<Vec<i32>>()
        };
        for _ in 0..hold + crumble - 1 {
            w.step(&scripts);
        }
        assert_eq!(
            standing(&w),
            (9..17).collect::<Vec<_>>(),
            "all eight still hang there, cracked"
        );
        w.step(&scripts);
        assert_eq!(
            standing(&w),
            (12..17).collect::<Vec<_>>(),
            "the section next to the break goes first"
        );
        for _ in 0..step {
            w.step(&scripts);
        }
        assert_eq!(standing(&w), (15..17).collect::<Vec<_>>(), "then the next");
        for _ in 0..step {
            w.step(&scripts);
        }
        assert!(standing(&w).is_empty(), "then the last");
        assert!(w.doomed.is_empty() && w.cracking.is_empty());
    }

    #[test]
    fn support_that_returns_saves_what_has_not_fallen() {
        let scripts = test_scripts();
        let mut w = world();
        for x in 8..14 {
            assert!(w.place_bridge(Cell::new(x, 1)));
        }
        assert!(w.destroy_bridge(Cell::new(8, 1)));
        for _ in 0..w.cfg.ticks(w.cfg.bridges.hold_seconds) + 5 {
            w.step(&scripts);
        }
        assert!(w.place_bridge(Cell::new(8, 1)), "the gap is bridged again");
        w.settle();
        for _ in 0..CRUMBLE_TICKS * 3 {
            w.step(&scripts);
        }
        assert!((9..14).all(|x| w.is_bridge(Cell::new(x, 1))), "saved");
        assert_eq!(
            w.bridge_state(Cell::new(10, 1)),
            Some(BridgeState::Cracked),
            "but the cracks stay"
        );
    }

    #[test]
    fn emplacements_are_dropped_in_the_sky_off_a_bridge_end() {
        let mut w = world();
        for x in 8..10 {
            assert!(w.place_bridge(Cell::new(x, 1)));
        }
        let cannon = TypeRules {
            foot_x: 3,
            foot_y: 3,
            creates_island: true,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        // Footprint (10..12, 0..2) in the sky, touching the open end at (9,1).
        assert_eq!(w.can_drop(&cannon, Cell::new(12, 2)), Ok(()));
        // Overlapping the bridge itself is refused, as is floating away from any end.
        assert_eq!(
            w.can_drop(&cannon, Cell::new(11, 2)),
            Err(DropError::NotGround(Cell::new(9, 1)))
        );
        assert_eq!(
            w.can_drop(&cannon, Cell::new(16, 2)),
            Err(DropError::NotAtBridgeEnd)
        );
        // On the island it is fine too, but not half on and half off.
        assert_eq!(w.can_drop(&cannon, Cell::new(3, 2)), Ok(()));
        assert_eq!(
            w.can_drop(&cannon, Cell::new(8, 2)),
            Err(DropError::Straddling(Cell::new(8, 2)))
        );
        w.drop_structure("suncannon", &cannon, Cell::new(12, 2))
            .unwrap();
        assert_eq!(w.platforms.len(), 9);
        assert!(w.is_land(Cell::new(10, 1)));
        assert!(
            !w.is_open_end(Cell::new(9, 1)),
            "the bridge now leads onto the new island"
        );
        // Blow the bridge: the platform and cannon fall at once, the stub crumbles later.
        assert!(w.destroy_bridge(Cell::new(8, 1)));
        assert!(w.platforms.is_empty(), "platform fell");
        assert!(w.structures.is_empty(), "cannon fell with it");
        assert_eq!(
            w.bridge_state(Cell::new(9, 1)),
            Some(BridgeState::Normal),
            "it holds before it cracks"
        );
        for _ in 0..w.cfg.ticks(w.cfg.bridges.hold_seconds) {
            w.step(&test_scripts());
        }
        assert_eq!(w.bridge_state(Cell::new(9, 1)), Some(BridgeState::Cracked));
        for _ in 0..CRUMBLE_TICKS + 1 {
            w.step(&test_scripts());
        }
        assert!(w.bridges.is_empty());
    }

    #[test]
    fn buildings_need_island_ground() {
        let mut w = world();
        let tree = TypeRules {
            foot_x: 2,
            foot_y: 2,
            ..TypeRules::plain()
        };
        for x in 8..10 {
            w.place_bridge(Cell::new(x, 1));
        }
        assert_eq!(
            w.can_drop(&tree, Cell::new(9, 2)),
            Err(DropError::NotGround(Cell::new(9, 2)))
        );
        assert_eq!(w.can_drop(&tree, Cell::new(3, 2)), Ok(()));
    }

    #[test]
    fn piece_queue_refills_after_use() {
        let mut w = world();
        let first = w.queue.slots[0].clone();
        let cells = first.cells_at(Cell::new(8, 1));
        if w.can_place_piece(&cells).is_ok() {
            w.place_piece(&cells).unwrap();
        }
        w.queue.refill(0, 0);
        assert_eq!(w.queue.slots.len(), PIECE_SLOTS);
    }

    fn battlefield(more: bool) -> World {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 9, 9), 0);
        w.push_island(IslandMap::rect(Cell::new(60, 60), 9, 9), 1);
        w.players.extend([0, 1]);
        w.register_type(
            "geyser",
            TypeRules {
                foot_x: 3,
                foot_y: 3,
                cost: 2000,
                is_geyser: true,
                ..TypeRules::plain()
            },
        );
        w.cfg.new_geysers.every_seconds = 1.0;
        w.cfg.new_geysers.per_player = 2;
        w.more_geysers = more;
        w
    }

    #[test]
    fn geyser_islands_rise_during_play_only_where_the_map_asks() {
        let scripts = test_scripts();
        let mut still = battlefield(false);
        let mut w = battlefield(true);
        let mut twin = battlefield(true);
        for tick in 0..600 {
            still.step(&scripts);
            w.step(&scripts);
            twin.step(&scripts);
            if tick == 70 {
                // A snapshot taken between two risings carries on the same.
                twin = World::restore(&twin.snapshot()).unwrap();
            }
        }
        assert_eq!(still.islands.len(), 2);
        assert_eq!(w.structures.len(), 4, "two for each player, then no more");
        assert_eq!(w.islands.len(), 6);
        assert!(w.structures.iter().all(|s| s.stock == 2000));
        assert!(w.island_neutral[2..].iter().all(|n| *n));
        let spacing = w.cfg.new_geysers.spacing;
        for (i, a) in w.islands.iter().enumerate() {
            for b in &w.islands[i + 1..] {
                let near = a.cells().any(|c| {
                    b.cells()
                        .any(|d| (c.x - d.x).abs().max((c.y - d.y).abs()) <= spacing)
                });
                assert!(!near, "every island keeps clear of the others");
            }
        }
        assert_eq!(
            w.take_events()
                .iter()
                .map(|e| e.what)
                .collect::<Vec<EventKind>>(),
            vec![EventKind::GeyserRose; 4]
        );
        twin.take_events();
        assert_eq!(w, twin, "the same battle raises the same islands");
    }

    #[test]
    fn golems_harvest_a_geyser_into_the_temple() {
        let mut w = world();
        w.push_island(IslandMap::rect(Cell::new(10, 0), 6, 6), 0);
        for x in 8..10 {
            w.place_bridge(Cell::new(x, 1));
        }
        let geyser = TypeRules {
            foot_x: 3,
            foot_y: 3,
            cost: 500,
            is_geyser: true,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        let temple = TypeRules {
            foot_x: 2,
            foot_y: 2,
            is_temple: true,
            may_drop_on_rim: true,
            cost: 100,
            ..TypeRules::plain()
        };
        let g = w
            .drop_structure("geyser", &geyser, Cell::new(14, 4))
            .unwrap();
        assert_eq!(w.powers[0], 0, "geysers are free");
        assert_eq!(
            w.drop_structure("residence", &temple, Cell::new(2, 2)),
            Err(DropError::NotEnoughPower { cost: 100, have: 0 })
        );
        w.powers[0] = 100;
        let t = w
            .drop_structure("residence", &temple, Cell::new(2, 2))
            .unwrap();
        assert_eq!(w.powers[0], 0);
        let golem = TypeRules {
            is_unit: true,
            speed: 3.0,
            ..TypeRules::plain()
        };
        let u = w.spawn_unit("sunwalker", &golem, Cell::new(4, 1)).unwrap();
        assert!(w.order_harvest(u, g));
        assert!(matches!(w.units[u].task, Task::Harvest { .. }));
        for _ in 0..6000 {
            w.step(&test_scripts());
            if w.units[u].task == Task::Idle {
                break;
            }
        }
        assert_eq!(
            w.units[u].task,
            Task::Idle,
            "finished after the geyser ran dry"
        );
        assert_eq!(
            w.powers[0], 500,
            "all crystals delivered in trips of at most {NUGGET_POWER}"
        );
        assert_eq!(w.structures[g].stock, 0);
        assert_eq!(w.structures[g].kind, "emptygeyser");
        assert!(!w.order_harvest(u, g), "nothing left to harvest");
        let _ = t;
    }

    #[test]
    fn a_harvester_waits_for_a_fallen_bridge_rather_than_giving_up() {
        let mut w = world();
        w.push_island(IslandMap::rect(Cell::new(10, 0), 6, 6), 0);
        for x in 8..10 {
            w.place_bridge(Cell::new(x, 1));
        }
        let geyser = TypeRules {
            foot_x: 3,
            foot_y: 3,
            cost: 400,
            is_geyser: true,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        let temple = TypeRules {
            foot_x: 2,
            foot_y: 2,
            is_temple: true,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        let g = w
            .drop_structure("geyser", &geyser, Cell::new(14, 4))
            .unwrap();
        w.drop_structure("residence", &temple, Cell::new(2, 2))
            .unwrap();
        let golem = TypeRules {
            is_unit: true,
            is_transport: true,
            max_hit_points: 50,
            speed: 3.0,
            ..TypeRules::plain()
        };
        let u = w.spawn_unit("sunwalker", &golem, Cell::new(4, 1)).unwrap();
        assert!(w.order_harvest(u, g));
        // The way there falls before it gets across: it stops at the edge.
        w.step(&test_scripts());
        assert!(w.destroy_bridge(Cell::new(8, 1)));
        assert!(w.destroy_bridge(Cell::new(9, 1)));
        for _ in 0..200 {
            w.step(&test_scripts());
            assert!(
                w.is_ground(w.units[u].cell()),
                "never walks out over the gap"
            );
        }
        assert!(
            matches!(w.units[u].task, Task::Harvest { .. }),
            "still on the job while the bridge is down"
        );
        assert_eq!(w.units[u].carried_crystals(), 0);
        for x in 8..10 {
            assert!(w.place_bridge(Cell::new(x, 1)));
        }
        let mut seen = (false, false);
        for _ in 0..6000 {
            w.step(&test_scripts());
            for e in w.take_events() {
                seen.0 |= e.what == EventKind::Pickup && e.kind == "sunwalker";
                seen.1 |= e.what == EventKind::Dropped && e.kind == "sunwalker";
            }
            if w.units[u].task == Task::Idle {
                break;
            }
        }
        assert_eq!(
            w.powers[0], 400,
            "delivered everything once the bridge was back"
        );
        assert_eq!(
            w.units[u].task,
            Task::Idle,
            "and stood down when the geyser ran dry"
        );
        assert_eq!(
            seen,
            (true, true),
            "the Golem's own pick-up and drop sounds"
        );
    }

    #[test]
    fn a_placed_unit_leaves_the_offer_until_it_refreshes() {
        let mut w = world();
        w.energy_enforced = true;
        w.powers[0] = 10_000;
        let temple = TypeRules {
            foot_x: 2,
            foot_y: 2,
            is_temple: true,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        w.energy_enforced = false;
        w.drop_structure("residence", &temple, Cell::new(2, 2))
            .unwrap();
        w.step(&test_scripts());
        w.energy_enforced = true;
        // Golems come from the Temple and refresh like anything else.
        w.cfg.production.temple_types = vec!["sunwalker".into()];
        let golem = TypeRules {
            is_unit: true,
            refresh_seconds: 2.0,
            ..TypeRules::plain()
        };
        w.place_unit_for(0, "sunwalker", &golem, Cell::new(5, 1))
            .unwrap();
        let again = w.place_unit_for(0, "sunwalker", &golem, Cell::new(6, 1));
        assert_eq!(
            again,
            Err(DropError::Refreshing {
                ticks: w.cfg.ticks(2.0)
            })
        );
        assert_eq!(
            w.refresh_left(0, "sunwalker").map(|s| s.ceil() as i64),
            Some(2)
        );
        assert!(
            w.refresh_left(1, "sunwalker").is_none(),
            "each owner waits for their own"
        );
        let ticks = w.cfg.ticks(2.0);
        for _ in 0..ticks {
            w.step(&test_scripts());
        }
        assert!(w.refresh_left(0, "sunwalker").is_none());
        w.place_unit_for(0, "sunwalker", &golem, Cell::new(6, 1))
            .unwrap();
        // A type without a refresh time is never held back.
        let free = TypeRules {
            is_unit: true,
            ..TypeRules::plain()
        };
        w.cfg.production.temple_types.push("priest".into());
        w.place_unit_for(0, "priest", &free, Cell::new(7, 1))
            .unwrap();
        w.place_unit_for(0, "priest", &free, Cell::new(7, 2))
            .unwrap();
    }

    #[test]
    fn a_sacrifice_offers_the_altar_level_units_or_an_upgrade() {
        let mut w = world();
        w.register_type(
            "windarcher",
            TypeRules {
                tech_bit: Some(7),
                level: 1,
                ..TypeRules::plain()
            },
        );
        w.register_type(
            "windbattery",
            TypeRules {
                tech_bit: Some(4),
                level: 1,
                ..TypeRules::plain()
            },
        );
        w.register_type(
            "thundercannon",
            TypeRules {
                tech_bit: Some(19),
                level: 2,
                ..TypeRules::plain()
            },
        );
        w.register_type(
            "suncannon",
            TypeRules {
                level: 1,
                ..TypeRules::plain()
            },
        );
        assert_eq!(
            w.learn(0, "windarcher"),
            Err("no sacrifice awaits a choice".into())
        );
        w.pending_knowledge.push(0);
        assert_eq!(
            w.knowledge_choices(0),
            vec!["windarcher".to_string(), "windbattery".to_string()],
            "level one only, no bit-less types"
        );
        assert!(
            w.learn(0, "thundercannon").is_err(),
            "level two needs a raised Altar"
        );
        assert_eq!(w.learn(0, "windarcher"), Ok(7));
        assert!(w.knows_tech(0, 7) && !w.pending_choice(0));
        assert!(
            w.take_events()
                .iter()
                .any(|e| e.what == EventKind::Learned && e.kind == "windarcher")
        );
        w.pending_knowledge.push(0);
        assert_eq!(w.upgrade_altar(0), Ok(2));
        assert_eq!(w.altar_level(0), 2);
        w.pending_knowledge.push(0);
        assert_eq!(
            w.knowledge_choices(0),
            vec!["windbattery".to_string(), "thundercannon".to_string()],
            "level two now on offer, lowest level first"
        );
        // The hook learns what is on offer before raising the Altar.
        assert_eq!(
            w.auto_choose_knowledge(0, &test_scripts()).as_deref(),
            Some("windbattery")
        );
        w.pending_knowledge.push(0);
        assert_eq!(
            w.auto_choose_knowledge(0, &test_scripts()).as_deref(),
            Some("thundercannon")
        );
        w.pending_knowledge.push(0);
        assert_eq!(
            w.auto_choose_knowledge(0, &test_scripts()).as_deref(),
            Some("upgrade")
        );
        w.pending_knowledge.push(0);
        assert_eq!(
            w.auto_choose_knowledge(0, &test_scripts()),
            None,
            "everything known and the Altar at the top"
        );
        assert!(
            !w.pending_choice(0),
            "a sacrifice with nothing to give is still spent"
        );
        assert_eq!(
            w.altar_level(1),
            1,
            "other players keep their own Altar level"
        );
    }

    #[test]
    fn an_aerial_transport_harvests_without_a_bridge() {
        let mut w = world();
        // A geyser island across open sky, no bridge to it.
        w.push_island(IslandMap::rect(Cell::new(14, 0), 6, 6), 0);
        let geyser = TypeRules {
            foot_x: 3,
            foot_y: 3,
            cost: 400,
            is_geyser: true,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        let temple = TypeRules {
            foot_x: 2,
            foot_y: 2,
            is_temple: true,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        let g = w
            .drop_structure("geyser", &geyser, Cell::new(18, 4))
            .unwrap();
        w.drop_structure("residence", &temple, Cell::new(2, 2))
            .unwrap();
        let golem = TypeRules {
            is_unit: true,
            is_transport: true,
            max_hit_points: 50,
            speed: 3.0,
            ..TypeRules::plain()
        };
        let walker = w.spawn_unit("sunwalker", &golem, Cell::new(4, 1)).unwrap();
        assert!(!w.order_harvest(walker, g), "a Golem cannot cross the sky");
        let balloon = TypeRules {
            is_unit: true,
            is_transport: true,
            is_air: true,
            max_hit_points: 50,
            speed: 3.0,
            ..TypeRules::plain()
        };
        let b = w
            .spawn_unit("sunballoon", &balloon, Cell::new(4, 3))
            .unwrap();
        assert!(w.order_harvest(b, g), "a Balloon needs no bridge");
        let mut carried = false;
        for _ in 0..9000 {
            w.step(&test_scripts());
            carried |= w.units[b].carried_crystals() > 0;
            if w.units[b].task == Task::Idle {
                break;
            }
        }
        assert!(carried);
        assert_eq!(w.powers[0], 400, "every crystal flown home");
        assert_eq!(w.structures[g].kind, "emptygeyser");
    }

    #[test]
    fn only_a_share_of_shots_connect_with_a_cloud_floater() {
        let scripts = test_scripts();
        let thrower = TypeRules {
            foot_x: 1,
            foot_y: 1,
            max_hit_points: 400,
            range: 8,
            hp_per_sec: 12,
            damage_per_shot: 12,
            delay_between_shots: 1.0,
            air_attack: Some(AirAttack {
                air_range: 12,
                air_damage: 24,
                ground: true,
            }),
            air_damage_per_shot: 24,
            ..TypeRules::plain()
        };
        let floater = TypeRules {
            is_unit: true,
            is_transport: true,
            is_air: true,
            max_hit_points: 100_000,
            speed: 0.0,
            threat: 15,
            ..TypeRules::plain()
        };
        let hits_after = |chance: Option<f64>, ticks: u32| {
            let mut w = world();
            w.cfg.combat.hit_chance.clear();
            if let Some(c) = chance {
                w.cfg.combat.hit_chance.insert("rainballoon".into(), c);
            }
            w.drop_structure("sunarcher", &thrower, Cell::new(3, 2))
                .unwrap();
            let f = w
                .spawn_unit_for(1, "rainballoon", &floater, Cell::new(6, 2))
                .unwrap();
            for _ in 0..ticks {
                w.step(&scripts);
            }
            (100_000 - w.units[f].hp) / 24
        };
        let ticks = w_ticks(60.0);
        let every = hits_after(None, ticks);
        assert!(
            every >= 55,
            "a type not listed is hit by every shot: {every}"
        );
        assert_eq!(hits_after(Some(0.0), ticks), 0, "nothing connects at zero");
        let tenth = hits_after(Some(0.1), ticks);
        assert!(
            (1..=20).contains(&tenth),
            "about one in ten connects: {tenth} of {every}"
        );
        assert_eq!(
            hits_after(Some(0.1), ticks),
            tenth,
            "the seeded dice roll the same again"
        );
    }

    fn w_ticks(seconds: f64) -> u32 {
        test_config().ticks(seconds)
    }

    #[test]
    fn an_edge_farm_keeps_bridges_off_its_cell() {
        let mut w = world();
        // The island is 8 wide: (7, 1) is its east rim; a piece at (8, 1) attaches there.
        let piece = [Cell::new(8, 1)];
        assert_eq!(w.can_place_piece(&piece), Ok(()));
        let farm = TypeRules {
            foot_x: 1,
            foot_y: 1,
            is_edge_farm: true,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        w.drop_structure("efarm", &farm, Cell::new(7, 1)).unwrap();
        assert_eq!(
            w.can_place_piece(&piece),
            Err(PieceError::EdgeFarm(Cell::new(7, 1)))
        );
        assert_eq!(
            w.can_place_piece_for(0, &piece),
            Err(PieceError::EdgeFarm(Cell::new(7, 1)))
        );
        // The rim cell below is unfarmed; a longer piece reaching it still attaches.
        assert_eq!(
            w.can_place_piece(&[Cell::new(8, 1), Cell::new(8, 2)]),
            Ok(())
        );
        // Far from any land, the message is the usual one.
        assert_eq!(
            w.can_place_piece(&[Cell::new(20, 20)]),
            Err(PieceError::NoAttachment)
        );
    }

    #[test]
    fn a_summons_spell_conjures_creatures_that_fall_when_their_time_is_up() {
        let scripts = test_scripts();
        let mut w = world();
        w.energy_enforced = false;
        let flyer = TypeRules {
            is_unit: true,
            is_flyer: true,
            is_air: true,
            max_hit_points: 50,
            speed: 8.0,
            range: 30,
            hp_per_sec: 15,
            damage_per_shot: 15,
            delay_between_shots: 1.0,
            air_attack: Some(AirAttack {
                air_range: 0,
                air_damage: 0,
                ground: true,
            }),
            ..TypeRules::plain()
        };
        w.register_type("windflyer", flyer);
        w.cfg
            .air
            .attackers
            .get_mut("windflyer")
            .expect("the rules know the Dust Devil")
            .life_seconds = Some(3.0);
        let hydra = TypeRules {
            is_spell: true,
            spell_range: 30,
            cast_seconds: 0.1,
            cost: 0,
            spawns: 2,
            ..TypeRules::plain()
        };
        w.register_type("bombtwister", hydra);
        w.powers[0] = 1000;
        let golem = TypeRules {
            is_unit: true,
            is_transport: true,
            max_hit_points: 50,
            speed: 3.0,
            ..TypeRules::plain()
        };
        let u = w.spawn_unit("sunwalker", &golem, Cell::new(4, 1)).unwrap();
        w.units[u].spell = Some("bombtwister".into());
        w.order_cast(u).unwrap();
        for _ in 0..10 {
            w.step(&scripts);
        }
        let devils: Vec<usize> = w
            .units
            .iter()
            .enumerate()
            .filter(|(_, x)| x.kind == "windflyer" && x.alive)
            .map(|(i, _)| i)
            .collect();
        assert_eq!(devils.len(), 2, "the Whirlwind's `spawns`");
        assert!(
            devils
                .iter()
                .all(|&i| w.units[i].owner == 0 && w.units[i].base.is_none())
        );
        for _ in 0..w.cfg.ticks(3.0) + 5 {
            w.step(&scripts);
        }
        assert!(
            devils.iter().all(|&i| !w.units[i].alive),
            "no base to refuel at: they fall"
        );
    }

    #[test]
    fn knowing_everything_the_next_sacrifice_raises_the_rank() {
        let mut w = world();
        w.energy_enforced = true;
        w.powers[0] = 100_000;
        let energy = Some(crate::rules::EnergyNeed {
            theme: Theme::Sun,
            themed: 0,
            any: 0,
        });
        let archer = TypeRules {
            tech_bit: Some(7),
            level: 1,
            foot_x: 1,
            foot_y: 1,
            max_hit_points: 400,
            range: 8,
            hp_per_sec: 12,
            damage_per_shot: 12,
            delay_between_shots: 1.0,
            energy,
            ..TypeRules::plain()
        };
        w.register_type("windarcher", archer.clone());
        w.cfg.knowledge.altar_levels = 1;
        // Learn the one thing there is, then sacrifice again.
        w.pending_knowledge.push(0);
        assert_eq!(w.learn(0, "windarcher"), Ok(7));
        assert!(w.knowledge_choices(0).is_empty());
        w.structures.clear();
        let golem = TypeRules {
            is_unit: true,
            is_transport: true,
            ..TypeRules::plain()
        };
        w.energy_enforced = false;
        let altar = TypeRules {
            foot_x: 1,
            foot_y: 1,
            is_altar: true,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        let a = w.drop_structure("dais", &altar, Cell::new(3, 2)).unwrap();
        let carrier = w.spawn_unit("sunwalker", &golem, Cell::new(3, 3)).unwrap();
        let victim = w
            .spawn_unit(
                "priest",
                &TypeRules {
                    is_unit: true,
                    is_priest: true,
                    ..TypeRules::plain()
                },
                Cell::new(5, 3),
            )
            .unwrap();
        w.units[victim].owner = 1;
        w.units[victim].carried_by = Some(carrier);
        w.units[carrier].carrying = Some(victim);
        w.units[carrier].task = Task::Sacrifice { altar: a };
        w.energy_enforced = true;
        w.step(&test_scripts());
        assert!(!w.units[victim].alive, "sacrificed");
        assert_eq!(w.rank(0), 1);
        assert!(
            !w.knows_tech(0, 7) && w.altar_level(0) == 1,
            "the island is back at Level One"
        );
        assert!(!w.pending_choice(0));
        // Battle units placed now are a quarter tougher and harder-hitting.
        w.grant_tech(0, 7);
        w.put_into_production(0, "windarcher", &archer, &test_scripts())
            .ok();
        w.cfg.production.temple_types.clear();
        let before = w.structures.len();
        w.energy_enforced = false;
        let i = w
            .drop_structure("windarcher", &archer, Cell::new(6, 2))
            .unwrap();
        assert_eq!(w.structures[i].max_hp, 400, "layout drops are not ranked");
        w.energy_enforced = true;
        let _ = before;
        w.pending_knowledge.clear();
        let j = w
            .drop_structure_for(0, "windarcher", &archer, Cell::new(1, 1))
            .map_err(|e| e.to_string());
        match j {
            Ok(j) => {
                assert_eq!(w.structures[j].max_hp, 500);
                assert_eq!(w.structures[j].weapon.map(|x| x.damage), Some(15));
            }
            Err(e) => assert!(
                e.contains("Workshop") || e.contains("Energy") || e.contains("production"),
                "{e}"
            ),
        }
        assert_eq!(
            w.ranked(1, &archer, 400),
            400,
            "another player's Rank is their own"
        );
    }

    fn fence_type(range: i32, hp_per_sec: i32) -> TypeRules {
        TypeRules {
            foot_x: 1,
            foot_y: 1,
            is_fence: true,
            fence_range: range,
            fence_hp_per_sec: hp_per_sec,
            max_hit_points: 800,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        }
    }

    #[test]
    fn two_posts_in_line_raise_a_barrier_between_them() {
        let mut w = world();
        let acid = fence_type(40, 0);
        w.drop_structure("rainfence", &acid, Cell::new(1, 2))
            .unwrap();
        assert!(w.fence_lines().is_empty(), "one post is no barrier");
        w.drop_structure("rainfence", &acid, Cell::new(5, 2))
            .unwrap();
        let lines = w.fence_lines();
        assert_eq!(lines.len(), 1);
        assert_eq!(
            lines[0].cells,
            vec![Cell::new(2, 2), Cell::new(3, 2), Cell::new(4, 2)]
        );
        assert_eq!(lines[0].effect, crate::config::FenceEffect::Dissolve);
        // Off the line, or another owner's post, or beyond reach: nothing.
        w.drop_structure("rainfence", &acid, Cell::new(5, 0))
            .unwrap();
        assert_eq!(
            w.fence_lines().len(),
            2,
            "the new post pairs with the one below it on its column"
        );
        w.structures.last_mut().unwrap().owner = 1;
        assert_eq!(w.fence_lines().len(), 1);
        assert!(
            FenceLine {
                kind: String::new(),
                owner: 0,
                posts: (0, 1),
                from: Cell::new(1, 2),
                to: Cell::new(5, 2),
                cells: Vec::new(),
                effect: crate::config::FenceEffect::Shield,
                hp_per_sec: 0
            }
            .crossed_by(Cell::new(3, 0), Cell::new(3, 5))
        );
        assert!(
            !FenceLine {
                kind: String::new(),
                owner: 0,
                posts: (0, 1),
                from: Cell::new(1, 2),
                to: Cell::new(5, 2),
                cells: Vec::new(),
                effect: crate::config::FenceEffect::Shield,
                hp_per_sec: 0
            }
            .crossed_by(Cell::new(7, 0), Cell::new(7, 5))
        );
    }

    #[test]
    fn acid_dissolves_and_arcs_strike_the_enemy_between_the_posts() {
        let scripts = test_scripts();
        let mut w = world();
        w.cfg
            .fences
            .effects
            .insert("rainfence".into(), crate::config::FenceEffect::Dissolve);
        w.cfg
            .fences
            .effects
            .insert("thunderfence".into(), crate::config::FenceEffect::Arc);
        let acid = fence_type(40, 0);
        w.drop_structure("rainfence", &acid, Cell::new(1, 1))
            .unwrap();
        w.drop_structure("rainfence", &acid, Cell::new(5, 1))
            .unwrap();
        let arc = fence_type(50, 50);
        w.drop_structure("thunderfence", &arc, Cell::new(1, 3))
            .unwrap();
        w.drop_structure("thunderfence", &arc, Cell::new(5, 3))
            .unwrap();
        let golem = TypeRules {
            is_unit: true,
            is_transport: true,
            max_hit_points: 120,
            ..TypeRules::plain()
        };
        let mine = w
            .spawn_unit_for(0, "sunwalker", &golem, Cell::new(3, 1))
            .unwrap();
        let theirs = w
            .spawn_unit_for(1, "sunwalker", &golem, Cell::new(2, 1))
            .unwrap();
        let struck = w
            .spawn_unit_for(1, "sunwalker", &golem, Cell::new(3, 3))
            .unwrap();
        for _ in 0..w.cfg.ticks(1.0) + 1 {
            w.step(&scripts);
        }
        assert!(w.units[mine].alive, "your own barrier spares you");
        assert!(!w.units[theirs].alive, "dissolved");
        assert_eq!(
            w.units[struck].hp, 20,
            "fifty at the start of each second: two strikes in a second and a tick"
        );
    }

    #[test]
    fn a_sun_barricade_repels_enemy_fire() {
        let scripts = test_scripts();
        let mut w = world();
        w.push_island(IslandMap::rect(Cell::new(10, 0), 6, 6), 1);
        w.cfg
            .fences
            .effects
            .insert("sunfence".into(), crate::config::FenceEffect::Shield);
        let thrower = TypeRules {
            foot_x: 1,
            foot_y: 1,
            max_hit_points: 400,
            range: 12,
            hp_per_sec: 12,
            damage_per_shot: 12,
            delay_between_shots: 1.0,
            ..TypeRules::plain()
        };
        let tree = TypeRules {
            foot_x: 1,
            foot_y: 1,
            max_hit_points: 100,
            threat: 1,
            ..TypeRules::plain()
        };
        w.drop_structure_for(1, "sunarcher", &thrower, Cell::new(12, 2))
            .unwrap();
        let t = w.drop_structure("treetwo", &tree, Cell::new(4, 2)).unwrap();
        // The shield stands across the line of fire, on the tree's side.
        let shield = fence_type(45, 0);
        w.drop_structure("sunfence", &shield, Cell::new(7, 0))
            .unwrap();
        w.drop_structure("sunfence", &shield, Cell::new(7, 3))
            .unwrap();
        for _ in 0..90 {
            w.step(&scripts);
        }
        assert_eq!(
            w.structures[t].hp, 100,
            "the thrower found no target behind the barricade"
        );
        // A post down, the barrier is gone and the shots land.
        let post = w
            .structures
            .iter()
            .position(|s| s.kind == "sunfence")
            .unwrap();
        let hp = w.structures[post].hp;
        w.damage_structure(post, hp);
        for _ in 0..90 {
            w.step(&scripts);
        }
        assert!(w.structures[t].hp < 100, "shot once the post fell");
    }

    #[test]
    fn walkers_keep_off_the_rim_unless_they_are_going_there() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 12, 6), 0);
        let golem = TypeRules {
            is_unit: true,
            speed: 3.0,
            ..TypeRules::plain()
        };
        // Along the bottom: from one bottom-rim corner region to the other.
        let u = w.spawn_unit("sunwalker", &golem, Cell::new(1, 5)).unwrap();
        assert!(w.order_move(u, Cell::new(10, 5)));
        let sub = w.subcell();
        let cells: Vec<Cell> = w.units[u].path.iter().map(|p| p.cell(sub)).collect();
        let on_rim = cells.iter().filter(|c| w.is_rim(**c)).count();
        assert!(on_rim <= 2, "only the last steps touch the edge: {cells:?}");
        assert!(cells.iter().any(|c| c.y == 4), "the way runs a row inside");
        // The rim is still ground: a walker sent there goes there.
        assert_eq!(cells.last(), Some(&Cell::new(10, 5)));
    }

    #[test]
    fn two_golems_share_a_geyser_without_jamming() {
        let mut w = world();
        w.push_island(IslandMap::rect(Cell::new(10, 0), 6, 6), 0);
        for x in 8..10 {
            w.place_bridge(Cell::new(x, 1));
        }
        let geyser = TypeRules {
            foot_x: 3,
            foot_y: 3,
            cost: 800,
            is_geyser: true,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        let temple = TypeRules {
            foot_x: 2,
            foot_y: 2,
            is_temple: true,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        let g = w
            .drop_structure("geyser", &geyser, Cell::new(14, 4))
            .unwrap();
        w.drop_structure("residence", &temple, Cell::new(2, 2))
            .unwrap();
        let golem = TypeRules {
            is_unit: true,
            is_transport: true,
            max_hit_points: 50,
            speed: 3.0,
            ..TypeRules::plain()
        };
        let a = w.spawn_unit("sunwalker", &golem, Cell::new(4, 1)).unwrap();
        let b = w.spawn_unit("sunwalker", &golem, Cell::new(4, 3)).unwrap();
        assert!(w.order_harvest(a, g) && w.order_harvest(b, g));
        let mut carried = [false, false];
        for _ in 0..9000 {
            w.step(&test_scripts());
            for (k, &u) in [a, b].iter().enumerate() {
                if let Task::Harvest { carrying, .. } = w.units[u].task {
                    carried[k] |= carrying > 0;
                }
            }
            if w.units[a].task == Task::Idle && w.units[b].task == Task::Idle {
                break;
            }
        }
        assert_eq!(w.powers[0], 800, "everything came home");
        assert!(
            carried[0] && carried[1],
            "both golems carried crystals ({carried:?}), neither jammed behind the other"
        );
    }

    fn cannon() -> TypeRules {
        TypeRules {
            foot_x: 3,
            foot_y: 3,
            creates_island: true,
            may_drop_on_rim: true,
            max_hit_points: 600,
            range: 6,
            hp_per_sec: 16,
            delay_between_shots: 5.0,
            damage_per_shot: 80,
            cardinal_only: true,
            threat: 5,
            cost: 400,
            ..TypeRules::plain()
        }
    }

    #[test]
    fn cannons_fire_straight_at_enemies_in_range() {
        let mut w = world();
        w.push_island(IslandMap::rect(Cell::new(0, 4), 12, 8), 0);
        w.powers[0] = 1000;
        let mine = w
            .drop_structure("suncannon", &cannon(), Cell::new(3, 6))
            .unwrap();
        assert_eq!(w.powers[0], 600);
        // Enemy cannon in the same rows, 4 cells east: both in range and in line.
        w.island_owners = vec![Some(0), Some(0)];
        w.energy_enforced = false; // the enemy has no ground of its own here
        w.powers[1] = 1000;
        let theirs = w
            .drop_structure_for(1, "suncannon", &cannon(), Cell::new(9, 6))
            .unwrap();
        assert_eq!(w.powers[0], 600, "enemies do not spend our power");
        w.step(&test_scripts());
        assert_eq!(w.structures[mine].hp, 520, "took one 80-point shot");
        assert_eq!(w.structures[theirs].hp, 520);
        assert_eq!(w.last_shots.len(), 2, "both cannons fired this tick");
        w.step(&test_scripts());
        assert_eq!(w.last_shots.len(), 0, "a tick without shots logs none");
        for _ in 0..148 {
            w.step(&test_scripts());
        }
        assert_eq!(w.structures[mine].hp, 520, "cooldown of five seconds");
        w.step(&test_scripts());
        assert_eq!(w.structures[mine].hp, 440);
        // A unit diagonal to the enemy cannon is out of its line of fire.
        let golem = TypeRules {
            is_unit: true,
            max_hit_points: 50,
            ..TypeRules::plain()
        };
        let u = w.spawn_unit("sunwalker", &golem, Cell::new(5, 10)).unwrap();
        for _ in 0..200 {
            w.step(&test_scripts());
        }
        assert!(w.units[u].alive, "diagonal target never shot");
    }

    #[test]
    fn destroyed_structures_explode_and_shock_bridges() {
        let mut w = world();
        for x in 8..14 {
            w.place_bridge(Cell::new(x, 1));
        }
        let battery = TypeRules {
            foot_x: 3,
            foot_y: 3,
            creates_island: true,
            max_hit_points: 100,
            cost: 300,
            ..TypeRules::plain()
        };
        w.powers[0] = 300;
        // In the sky off the open end at (13,1): footprint (14..16, 0..2).
        let b = w
            .drop_structure("sunbattery", &battery, Cell::new(16, 2))
            .unwrap_or_else(|e| panic!("{e}"));
        w.crack_bridge(Cell::new(13, 1));
        w.damage_structure(b, 100);
        assert!(w.structures.is_empty(), "battery destroyed");
        assert!(
            !w.is_bridge(Cell::new(13, 1)),
            "cracked bridge in the blast was destroyed"
        );
        assert_eq!(
            w.bridge_state(Cell::new(12, 1)),
            Some(BridgeState::Normal),
            "outside the blast"
        );
        assert!(
            w.platforms.is_empty(),
            "its platform fell once the bridge was gone"
        );
    }

    #[test]
    fn a_units_islet_goes_with_it_and_so_does_what_hung_off_it_alone() {
        let mut w = world();
        for x in 8..14 {
            w.place_bridge(Cell::new(x, 1));
        }
        let battery = TypeRules {
            foot_x: 3,
            foot_y: 3,
            creates_island: true,
            max_hit_points: 100,
            cost: 300,
            ..TypeRules::plain()
        };
        w.powers[0] = 300;
        let b = w
            .drop_structure("sunbattery", &battery, Cell::new(16, 2))
            .unwrap_or_else(|e| panic!("{e}"));
        // A spur off the islet's far side, held up by nothing else.
        for x in 17..20 {
            w.place_bridge(Cell::new(x, 1));
        }
        w.settle();
        assert!(w.doomed.is_empty(), "the islet carries the spur");
        let scripts = test_scripts();
        assert!(w.salvage(b, &scripts).is_some());
        assert!(w.platforms.is_empty(), "no islet stays behind");
        assert!(
            w.is_bridge(Cell::new(13, 1)) && !w.doomed.contains_key(&Cell::new(13, 1)),
            "the bridge to it stands"
        );
        assert!(
            w.doomed.contains_key(&Cell::new(18, 1)),
            "the spur is doomed"
        );
    }

    #[test]
    fn an_attacker_flies_for_its_types_own_life_span_unless_the_rules_say() {
        let mut w = world();
        w.register_type(
            "windflyer",
            TypeRules {
                life_span: 30.0,
                ..TypeRules::plain()
            },
        );
        w.cfg
            .air
            .attackers
            .get_mut("windflyer")
            .unwrap()
            .life_seconds = None;
        assert_eq!(w.attacker_life("windflyer"), w.cfg.ticks(30.0));
        w.cfg
            .air
            .attackers
            .get_mut("windflyer")
            .unwrap()
            .life_seconds = Some(12.0);
        assert_eq!(w.attacker_life("windflyer"), w.cfg.ticks(12.0));
        w.register_type("sunflyer", TypeRules::plain());
        assert_eq!(
            w.attacker_life("sunflyer"),
            w.cfg.ticks(w.cfg.air.default_life_seconds)
        );
        assert_eq!(w.attacker_life("sunwalker"), u32::MAX, "not an attacker");
    }

    #[test]
    fn events_report_what_happened_and_drain() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 4, 4), 0);
        w.push_island(IslandMap::rect(Cell::new(4, 0), 4, 4), 1);
        w.powers[0] = 10_000;
        w.powers[1] = 10_000;
        let scripts = test_scripts();
        let cannon = TypeRules {
            foot_x: 1,
            foot_y: 1,
            range: 6,
            hp_per_sec: 10,
            delay_between_shots: 1.0,
            damage_per_shot: 1000,
            ..TypeRules::plain()
        };
        let target = TypeRules {
            foot_x: 1,
            foot_y: 1,
            max_hit_points: 100,
            ..TypeRules::plain()
        };
        w.drop_structure("suncannon", &cannon, Cell::new(1, 1))
            .unwrap();
        w.drop_structure_for(1, "treetwo", &target, Cell::new(5, 1))
            .unwrap();
        let kinds: Vec<EventKind> = w.take_events().iter().map(|e| e.what).collect();
        assert_eq!(kinds, [EventKind::Built, EventKind::Built]);
        assert!(w.take_events().is_empty(), "taking drains");
        w.step(&scripts);
        let events = w.take_events();
        let kinds: Vec<EventKind> = events.iter().map(|e| e.what).collect();
        assert_eq!(
            kinds,
            [EventKind::Fired, EventKind::Hit, EventKind::Destroyed]
        );
        assert_eq!(events[0].kind, "suncannon");
        assert_eq!(events[1].at, Cell::new(5, 1), "the hit lands on the target");
        assert_eq!(events[2].kind, "treetwo");
        assert_eq!(events[2].owner, 1);
    }

    #[test]
    fn a_base_launches_an_attacker_that_strikes_and_is_shot_down() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 6, 4), 0);
        w.push_island(IslandMap::rect(Cell::new(10, 0), 6, 4), 1);
        w.powers[0] = 10_000;
        w.powers[1] = 10_000;
        let scripts = test_scripts();
        let air = AirAttack {
            air_range: 0,
            air_damage: 0,
            ground: true,
        };
        let flyer = TypeRules {
            is_unit: true,
            is_flyer: true,
            is_air: true,
            max_hit_points: 50,
            speed: 8.0,
            range: 30,
            hp_per_sec: 15,
            damage_per_shot: 15,
            delay_between_shots: 1.0,
            air_attack: Some(air),
            ..TypeRules::plain()
        };
        w.register_type("sunflyer", flyer);
        let base = TypeRules {
            foot_x: 1,
            foot_y: 1,
            max_hit_points: 400,
            launches: Some("sunflyer".into()),
            ..TypeRules::plain()
        };
        let tree = TypeRules {
            foot_x: 1,
            foot_y: 1,
            max_hit_points: 30,
            ..TypeRules::plain()
        };
        w.drop_structure_for(1, "sunaviary", &base, Cell::new(12, 1))
            .unwrap();
        w.drop_structure("treetwo", &tree, Cell::new(2, 1)).unwrap();
        w.step(&scripts);
        let launched: Vec<&Event> = w
            .events
            .iter()
            .filter(|e| e.what == EventKind::Launched)
            .collect();
        assert_eq!(launched.len(), 1, "the base launches at once");
        let f = w.units.iter().position(|u| u.is_flyer).unwrap();
        assert_eq!(w.units[f].owner, 1);
        for _ in 0..200 {
            w.step(&scripts);
        }
        assert!(
            w.structures.iter().all(|s| s.kind != "treetwo"),
            "the attacker crossed the sky and destroyed the tree"
        );
        assert!(w.units[f].alive);
        // A Disc Thrower with air damage brings it down; a plain shooter cannot.
        let thrower = TypeRules {
            foot_x: 1,
            foot_y: 1,
            max_hit_points: 400,
            range: 8,
            hp_per_sec: 12,
            damage_per_shot: 12,
            delay_between_shots: 1.0,
            air_attack: Some(AirAttack {
                air_range: 12,
                air_damage: 24,
                ground: true,
            }),
            air_damage_per_shot: 24,
            ..TypeRules::plain()
        };
        w.drop_structure("sunarcher", &thrower, Cell::new(3, 2))
            .unwrap();
        for _ in 0..200 {
            w.step(&scripts);
        }
        assert!(!w.units[f].alive, "shot down");
        // After the respawn wait the base sends another.
        for _ in 0..w.cfg.ticks(w.cfg.air.respawn_seconds) + 2 {
            w.step(&scripts);
        }
        assert!(
            w.units.iter().filter(|u| u.is_flyer).count() >= 2,
            "a new attacker took off (and may already be down again)"
        );
    }

    #[test]
    fn a_priest_whose_bridge_falls_floats_until_rescued_or_taken_by_air() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 4, 4), 0);
        w.push_island(IslandMap::rect(Cell::new(20, 0), 4, 4), 1);
        let speed = speed_per_tick(&w.cfg, 4.0);
        let sub = w.subcell();
        w.units
            .push(Unit::new("priest", Cell::new(3, 1), speed, sub));
        w.units[0].is_priest = true;
        w.units[0].hp = 100;
        w.units[0].max_hp = 100;
        for x in 4..8 {
            w.place_bridge(Cell::new(x, 1));
        }
        assert!(w.order_move(0, Cell::new(7, 1)));
        for _ in 0..200 {
            w.step(&test_scripts());
        }
        assert_eq!(w.units[0].cell(), Cell::new(7, 1));
        w.destroy_bridge(Cell::new(4, 1));
        for _ in 0..300 {
            w.step(&test_scripts());
        }
        assert!(!w.is_bridge(Cell::new(7, 1)), "the cut-off bridge crumbled");
        assert!(
            w.units[0].alive && w.units[0].floating,
            "the priest floats instead of falling"
        );
        assert!(
            !w.order_move(0, Cell::new(3, 1)),
            "a floating priest cannot walk"
        );
        let golem = TypeRules {
            is_unit: true,
            is_transport: true,
            max_hit_points: 50,
            speed: 2.0,
            ..TypeRules::plain()
        };
        let g = w
            .spawn_unit_for(1, "sunwalker", &golem, Cell::new(21, 1))
            .unwrap();
        assert!(
            !w.order_capture(g, 0),
            "a Ground Transport cannot reach him"
        );
        let balloon = TypeRules {
            is_unit: true,
            is_air: true,
            is_transport: true,
            max_hit_points: 150,
            speed: 4.0,
            ..TypeRules::plain()
        };
        let b = w
            .spawn_unit_for(1, "sunballoon", &balloon, Cell::new(21, 2))
            .unwrap();
        assert!(
            w.order_capture(b, 0),
            "an Aerial Transport may take a floating priest"
        );
        for _ in 0..300 {
            w.step(&test_scripts());
        }
        assert_eq!(w.units[0].carried_by, Some(b));
        assert!(!w.units[0].floating);
        // A second priest is rescued by rebuilding the bridge under him.
        let p2 = w.units.len();
        w.units
            .push(Unit::new("priest", Cell::new(6, 1), speed, sub));
        w.units[p2].is_priest = true;
        w.units[p2].hp = 100;
        w.units[p2].max_hp = 100;
        w.units[p2].floating = true;
        w.step(&test_scripts());
        assert!(w.units[p2].floating);
        for x in 4..7 {
            assert!(w.place_bridge(Cell::new(x, 1)));
        }
        w.step(&test_scripts());
        assert!(!w.units[p2].floating, "he settles onto the new bridge");
        assert!(w.order_move(p2, Cell::new(3, 1)));
    }

    #[test]
    fn neutral_islands_take_anyones_buildings_but_only_an_outpost_lets_you_bridge_off() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 4, 4), 0);
        w.push_neutral_island(IslandMap::rect(Cell::new(10, 0), 8, 6));
        w.push_island(IslandMap::rect(Cell::new(30, 0), 4, 4), 1);
        w.powers = vec![10_000; 4];
        w.energy_enforced = true;
        let tree = TypeRules {
            foot_x: 1,
            foot_y: 1,
            max_hit_points: 30,
            ..TypeRules::plain()
        };
        let outpost = TypeRules {
            foot_x: 2,
            foot_y: 2,
            max_hit_points: 2000,
            is_outpost: true,
            cost: 600,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        assert!(
            w.drop_structure_for(0, "treetwo", &tree, Cell::new(12, 2))
                .is_ok(),
            "anyone builds on neutral land"
        );
        assert!(
            w.drop_structure_for(1, "treetwo", &tree, Cell::new(15, 2))
                .is_ok()
        );
        assert_eq!(
            w.can_place_piece_for(0, &[Cell::new(18, 2)]),
            Err(PieceError::NotOwnGround),
            "no bridging off a neutral island"
        );
        let o = w
            .drop_structure_for(0, "outpost", &outpost, Cell::new(13, 4))
            .unwrap();
        assert_eq!(w.island_owners[1], Some(0), "the Outpost claims the island");
        assert!(
            w.can_place_piece_for(0, &[Cell::new(18, 2)]).is_ok(),
            "and lets its owner bridge off it"
        );
        assert_eq!(
            w.drop_structure_for(1, "treetwo", &tree, Cell::new(16, 2)),
            Err(DropError::NotOwnGround),
            "the island is warded against the enemy"
        );
        w.destroy_structure(o);
        assert_eq!(w.island_owners[1], None, "the island is neutral again");
        assert!(
            w.drop_structure_for(1, "outpost", &outpost, Cell::new(16, 4))
                .is_ok(),
            "and up for the taking"
        );
        assert_eq!(w.island_owners[1], Some(1));
        assert_eq!(
            w.drop_structure_for(0, "treetwo", &tree, Cell::new(11, 1)),
            Err(DropError::NotOwnGround)
        );
    }

    #[test]
    fn streams_build_placed_structures_over_connected_ground() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 6, 4), 0);
        w.push_island(IslandMap::rect(Cell::new(20, 0), 6, 4), 0);
        w.powers[0] = 10_000;
        let scripts = test_scripts();
        let temple = TypeRules {
            foot_x: 2,
            foot_y: 2,
            is_temple: true,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        w.drop_structure("residence", &temple, Cell::new(2, 2))
            .unwrap();
        w.energy_enforced = true;
        w.cfg.construction.stream_cells_per_second = 0.0;
        let cannon = TypeRules {
            foot_x: 1,
            foot_y: 1,
            max_hit_points: 600,
            cost: 400,
            build_seconds: 2.0,
            range: 6,
            hp_per_sec: 10,
            damage_per_shot: 50,
            ..TypeRules::plain()
        };
        let near = w
            .drop_structure("suncannon", &cannon, Cell::new(4, 1))
            .unwrap();
        let far = w
            .drop_structure("suncannon", &cannon, Cell::new(22, 1))
            .unwrap();
        assert!(
            !w.structures[near].complete() && w.structures[near].hp == 150,
            "a shell at first, with a quarter of its health"
        );
        assert_eq!(
            w.take_events()
                .iter()
                .filter(|e| e.what == EventKind::Placed)
                .count(),
            2
        );
        let ticks = w.cfg.ticks(2.0);
        for _ in 0..ticks {
            w.step(&scripts);
        }
        assert!(
            w.structures[near].complete() && w.structures[near].hp == 600,
            "the stream built it"
        );
        assert!(
            !w.structures[far].complete(),
            "no ground connects the far island to a source"
        );
        assert_eq!(
            w.take_events()
                .iter()
                .filter(|e| e.what == EventKind::Built)
                .count(),
            1
        );
        for x in 6..20 {
            w.place_bridge(Cell::new(x, 1));
        }
        for _ in 0..ticks {
            w.step(&scripts);
        }
        assert!(w.structures[far].complete(), "bridged, the stream arrives");
    }

    #[test]
    fn the_stream_travels_from_the_nearest_source_before_the_build_begins() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 6, 4), 0);
        w.push_island(IslandMap::rect(Cell::new(20, 0), 6, 4), 0);
        w.powers[0] = 10_000;
        let scripts = test_scripts();
        let temple = TypeRules {
            foot_x: 2,
            foot_y: 2,
            is_temple: true,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        w.drop_structure("residence", &temple, Cell::new(2, 2))
            .unwrap();
        for x in 6..20 {
            w.place_bridge(Cell::new(x, 1));
        }
        w.energy_enforced = true;
        w.cfg.construction.stream_cells_per_second = 10.0;
        let cannon = TypeRules {
            foot_x: 1,
            foot_y: 1,
            max_hit_points: 600,
            cost: 400,
            build_seconds: 1.0,
            ..TypeRules::plain()
        };
        let far = w
            .drop_structure("suncannon", &cannon, Cell::new(22, 1))
            .unwrap();
        w.step(&scripts);
        let (way, along) = w.stream_travel(far).expect("the stream is on its way");
        assert_eq!(
            (way[0], *way.last().unwrap()),
            (Cell::new(2, 1), Cell::new(22, 1)),
            "from the temple's nearest cell to the shell"
        );
        assert!(
            way.windows(2)
                .all(|p| (p[0].x - p[1].x).abs() + (p[0].y - p[1].y).abs() == 1),
            "step by step over ground"
        );
        assert!(along > 0.0 && along < 0.2);
        let travel = w.stream_ticks(way.len());
        assert_eq!(travel, w.cfg.ticks(way.len() as f64 / 10.0));
        for _ in 0..travel {
            w.step(&scripts);
        }
        assert!(
            w.stream_travel(far).is_none() && !w.structures[far].complete(),
            "arrived; the build begins"
        );
        for _ in 0..w.cfg.ticks(1.0) {
            w.step(&scripts);
        }
        assert!(w.structures[far].complete());
        // A shell cut off on the way forgets its stream and starts over when reconnected.
        let again = w
            .drop_structure("suncannon", &cannon, Cell::new(24, 1))
            .unwrap();
        for _ in 0..5 {
            w.step(&scripts);
        }
        assert!(w.stream_travel(again).is_some());
        w.destroy_bridge(Cell::new(10, 1));
        w.step(&scripts);
        assert!(w.stream_travel(again).is_none() && w.structures[again].stream.is_empty());
    }

    #[test]
    fn a_shell_cut_off_from_every_source_is_reported_as_unreached() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 6, 4), 0);
        w.push_island(IslandMap::rect(Cell::new(20, 0), 6, 4), 0);
        w.powers[0] = 10_000;
        let temple = TypeRules {
            foot_x: 2,
            foot_y: 2,
            is_temple: true,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        w.drop_structure("residence", &temple, Cell::new(2, 2))
            .unwrap();
        w.energy_enforced = true;
        let cannon = TypeRules {
            foot_x: 1,
            foot_y: 1,
            max_hit_points: 600,
            cost: 400,
            build_seconds: 2.0,
            ..TypeRules::plain()
        };
        let near = w
            .drop_structure("suncannon", &cannon, Cell::new(4, 1))
            .unwrap();
        let far = w
            .drop_structure("suncannon", &cannon, Cell::new(22, 1))
            .unwrap();
        assert_eq!(w.unreached_shells(0), vec![far], "only the far one waits");
        for x in 6..20 {
            w.place_bridge(Cell::new(x, 1));
        }
        assert!(
            w.unreached_shells(0).is_empty(),
            "bridged, both are reached"
        );
        let _ = near;
    }

    #[test]
    fn a_structure_rebuilt_under_fire_is_not_felled_by_the_first_shot() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 12, 8), 0);
        w.powers[0] = 10_000;
        let scripts = test_scripts();
        let temple = TypeRules {
            foot_x: 2,
            foot_y: 2,
            is_temple: true,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        w.drop_structure("residence", &temple, Cell::new(2, 2))
            .unwrap();
        let cannon = TypeRules {
            foot_x: 1,
            foot_y: 1,
            max_hit_points: 0,
            range: 12,
            hp_per_sec: 10,
            damage_per_shot: 50,
            delay_between_shots: 1.0,
            ..TypeRules::plain()
        };
        w.push_island(IslandMap::rect(Cell::new(14, 0), 4, 4), 1);
        w.drop_structure_for(1, "windcannon", &cannon, Cell::new(15, 1))
            .unwrap_or_else(|e| panic!("{e}"));
        w.energy_enforced = true;
        w.cfg.construction.stream_cells_per_second = 0.0;
        let shop = TypeRules {
            foot_x: 3,
            foot_y: 3,
            max_hit_points: 800,
            cost: 400,
            build_seconds: 4.0,
            is_workshop: true,
            ..TypeRules::plain()
        };
        let first = w
            .drop_structure("sunworkshop", &shop, Cell::new(8, 5))
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            w.structures[first].hp, 200,
            "a quarter of its health at first"
        );
        w.destroy_structure(first);
        assert_eq!(w.structures.len(), 2, "the workshop fell");
        let again = w
            .drop_structure("sunworkshop", &shop, Cell::new(8, 5))
            .unwrap_or_else(|e| panic!("{e}"));
        let mut hit = false;
        for _ in 0..w.cfg.ticks(4.0) {
            w.step(&scripts);
            assert_eq!(
                w.structures.len(),
                3,
                "the new workshop stands at tick {}",
                w.tick
            );
            hit |= w.take_events().iter().any(|e| e.what == EventKind::Hit);
        }
        assert!(hit, "the cannon did fire at it");
        let s = &w.structures[again];
        assert!(
            s.complete() && s.hp < s.max_hp && s.hp >= 800 - 5 * 50,
            "built, and the damage stayed: {}",
            s.hp
        );
    }

    #[test]
    fn a_second_generator_off_the_first_islet_builds_as_fast_as_the_first() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 8, 6), 0);
        w.powers[0] = 10_000;
        let scripts = test_scripts();
        let temple = TypeRules {
            foot_x: 2,
            foot_y: 2,
            is_temple: true,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        w.drop_structure("residence", &temple, Cell::new(2, 2))
            .unwrap();
        w.energy_enforced = true;
        for x in 8..14 {
            w.place_bridge(Cell::new(x, 2));
        }
        let battery = TypeRules {
            foot_x: 3,
            foot_y: 3,
            creates_island: true,
            max_hit_points: 300,
            cost: 300,
            build_seconds: 3.0,
            ..TypeRules::plain()
        };
        let first = w
            .drop_structure("sunbattery", &battery, Cell::new(16, 3))
            .unwrap_or_else(|e| panic!("{e}"));
        w.cfg.construction.stream_cells_per_second = 0.0;
        let ticks = w.cfg.ticks(3.0);
        let mut first_done = None;
        for t in 0..ticks * 3 {
            w.step(&scripts);
            if first_done.is_none() && w.structures[first].complete() {
                first_done = Some(t + 1);
            }
        }
        assert_eq!(first_done, Some(ticks), "the first takes its build time");
        for x in 17..21 {
            w.place_bridge(Cell::new(x, 2));
        }
        let second = w
            .drop_structure("sunbattery", &battery, Cell::new(23, 3))
            .unwrap_or_else(|e| panic!("{e}"));
        let mut second_done = None;
        for t in 0..ticks * 3 {
            w.step(&scripts);
            if second_done.is_none() && w.structures[second].complete() {
                second_done = Some(t + 1);
            }
        }
        assert_eq!(
            second_done,
            Some(ticks),
            "and so does the second, off the first's islet"
        );
    }

    #[test]
    fn an_ice_cannon_shot_splinters_into_the_targets_around_the_hit() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 4, 6), 0);
        w.push_island(IslandMap::rect(Cell::new(8, 0), 22, 6), 1);
        w.powers = vec![10_000; 8];
        w.cfg.combat.bursts.clear();
        w.cfg.combat.shrapnel.insert(
            "raincannon".into(),
            crate::config::Shrapnel {
                range: 5,
                percent: 40,
                chance: 1.0,
            },
        );
        let scripts = test_scripts();
        let cannon = TypeRules {
            foot_x: 1,
            foot_y: 1,
            max_hit_points: 600,
            range: 32,
            hp_per_sec: 20,
            damage_per_shot: 100,
            delay_between_shots: 5.0,
            cardinal_only: true,
            ..TypeRules::plain()
        };
        w.drop_structure("raincannon", &cannon, Cell::new(1, 2))
            .unwrap();
        let tower = TypeRules {
            max_hit_points: 1000,
            cost: 100,
            ..TypeRules::plain()
        };
        let struck = w
            .drop_structure_for(1, "sunblocker", &tower, Cell::new(12, 2))
            .unwrap();
        let beside = w
            .drop_structure_for(1, "sunblocker", &tower, Cell::new(15, 4))
            .unwrap();
        let far = w
            .drop_structure_for(1, "sunblocker", &tower, Cell::new(24, 2))
            .unwrap();
        let golem = TypeRules {
            is_unit: true,
            is_transport: true,
            max_hit_points: 200,
            speed: 3.0,
            ..TypeRules::plain()
        };
        let g = w
            .spawn_unit_for(1, "sunwalker", &golem, Cell::new(10, 4))
            .unwrap();
        w.step(&scripts);
        assert_eq!(w.structures[struck].hp, 900, "the shot itself");
        assert_eq!(
            w.structures[beside].hp, 960,
            "a neighbour takes 40 per cent as shrapnel"
        );
        assert_eq!(w.structures[far].hp, 1000, "out of the splinters' reach");
        assert_eq!(w.units[g].hp, 160, "a ground unit near the hit too");
        assert_eq!(w.last_splinters.len(), 2);
        assert!(
            w.last_splinters
                .iter()
                .all(|&(from, _)| from == Cell::new(12, 2))
        );
    }

    #[test]
    fn an_ice_cannon_fires_a_burst_then_waits_out_its_delay() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 4, 6), 0);
        w.push_island(IslandMap::rect(Cell::new(8, 0), 22, 6), 1);
        w.powers = vec![10_000; 8];
        w.cfg.combat.shrapnel.clear();
        w.cfg.combat.bursts.insert(
            "raincannon".into(),
            crate::config::Burst {
                shots: 4,
                interval_seconds: 0.1,
            },
        );
        let scripts = test_scripts();
        let cannon = TypeRules {
            foot_x: 1,
            foot_y: 1,
            max_hit_points: 600,
            range: 32,
            hp_per_sec: 20,
            damage_per_shot: 100,
            delay_between_shots: 2.0,
            cardinal_only: true,
            ..TypeRules::plain()
        };
        let c = w
            .drop_structure("raincannon", &cannon, Cell::new(1, 2))
            .unwrap();
        assert_eq!(
            w.structures[c].weapon.unwrap().damage,
            25,
            "each shot of the burst carries a quarter"
        );
        let tower = TypeRules {
            max_hit_points: 1000,
            cost: 100,
            ..TypeRules::plain()
        };
        let t = w
            .drop_structure_for(1, "sunblocker", &tower, Cell::new(12, 2))
            .unwrap();
        let mut fired_at = Vec::new();
        for tick in 0..w.cfg.ticks(2.5) {
            w.step(&scripts);
            if !w.last_shots.is_empty() {
                fired_at.push(tick);
            }
        }
        let gap = w.cfg.ticks(0.1);
        assert_eq!(
            &fired_at[..4],
            &[0, gap, 2 * gap, 3 * gap],
            "four quick shots"
        );
        assert_eq!(
            fired_at[4],
            w.cfg.ticks(2.0),
            "then the next burst after the delay"
        );
        assert_eq!(w.structures[t].hp, 1000 - 8 * 25, "two bursts landed");
    }

    #[test]
    fn a_continuous_shooter_fires_every_interval_for_its_rate() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 4, 6), 0);
        w.push_island(IslandMap::rect(Cell::new(8, 0), 22, 6), 1);
        w.powers = vec![10_000; 8];
        w.cfg.combat.shrapnel.clear();
        w.cfg.combat.bursts.insert(
            "raincannon".into(),
            crate::config::Burst {
                shots: 0,
                interval_seconds: 0.2,
            },
        );
        let scripts = test_scripts();
        let cannon = TypeRules {
            foot_x: 1,
            foot_y: 1,
            max_hit_points: 600,
            range: 32,
            hp_per_sec: 20,
            damage_per_shot: 100,
            delay_between_shots: 5.0,
            cardinal_only: true,
            ..TypeRules::plain()
        };
        let c = w
            .drop_structure("raincannon", &cannon, Cell::new(1, 2))
            .unwrap();
        let weapon = w.structures[c].weapon.unwrap();
        assert_eq!(
            (weapon.damage, weapon.delay, weapon.burst),
            (4, w.cfg.ticks(0.2), 1),
            "a fifth of a second's worth every fifth of a second"
        );
        let tower = TypeRules {
            max_hit_points: 1000,
            cost: 100,
            ..TypeRules::plain()
        };
        let t = w
            .drop_structure_for(1, "sunblocker", &tower, Cell::new(12, 2))
            .unwrap();
        for _ in 0..w.cfg.ticks(2.0) {
            w.step(&scripts);
        }
        assert_eq!(
            w.structures[t].hp,
            1000 - 10 * 4,
            "twenty a second, without pause"
        );
    }

    #[test]
    fn shrapnel_strikes_by_chance() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 4, 6), 0);
        w.push_island(IslandMap::rect(Cell::new(8, 0), 22, 6), 1);
        w.powers = vec![10_000; 8];
        w.cfg.combat.bursts.clear();
        w.cfg.combat.shrapnel.insert(
            "raincannon".into(),
            crate::config::Shrapnel {
                range: 5,
                percent: 100,
                chance: 0.5,
            },
        );
        let scripts = test_scripts();
        let cannon = TypeRules {
            foot_x: 1,
            foot_y: 1,
            max_hit_points: 600,
            range: 32,
            hp_per_sec: 20,
            damage_per_shot: 10,
            delay_between_shots: 0.5,
            cardinal_only: true,
            ..TypeRules::plain()
        };
        w.drop_structure("raincannon", &cannon, Cell::new(1, 2))
            .unwrap();
        let tower = TypeRules {
            max_hit_points: 10_000,
            cost: 100,
            ..TypeRules::plain()
        };
        let struck = w
            .drop_structure_for(1, "sunblocker", &tower, Cell::new(12, 2))
            .unwrap();
        let beside = w
            .drop_structure_for(1, "sunblocker", &tower, Cell::new(15, 4))
            .unwrap();
        for _ in 0..w.cfg.ticks(20.0) {
            w.step(&scripts);
        }
        let (direct, splinters) = (
            10_000 - w.structures[struck].hp,
            10_000 - w.structures[beside].hp,
        );
        assert_eq!(direct, 400, "forty shots");
        assert!(
            splinters > 100 && splinters < 300,
            "about half of them splintered onto the neighbour: {splinters}"
        );
    }

    #[test]
    fn allies_are_spared_and_win_together() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 6, 6), 0);
        w.push_island(IslandMap::rect(Cell::new(10, 0), 6, 6), 1);
        w.push_island(IslandMap::rect(Cell::new(20, 0), 6, 6), 2);
        for x in 6..10 {
            w.place_bridge(Cell::new(x, 3));
        }
        w.powers = vec![10_000; 8];
        w.cfg.combat.bursts.clear();
        w.cfg.combat.shrapnel.clear();
        let scripts = test_scripts();
        let priest = TypeRules {
            is_unit: true,
            is_priest: true,
            max_hit_points: 100,
            ..TypeRules::plain()
        };
        let mine = w
            .spawn_unit_for(0, "priest", &priest, Cell::new(2, 2))
            .unwrap();
        let friend = w
            .spawn_unit_for(1, "priest", &priest, Cell::new(12, 2))
            .unwrap();
        let foe = w
            .spawn_unit_for(2, "priest", &priest, Cell::new(22, 2))
            .unwrap();
        w.ally(0, 1);
        assert!(!w.hostile(0, 1) && !w.hostile(1, 0) && w.hostile(0, 2) && w.hostile(1, 2));
        // The friend's thrower on his island reaches my priest and the foe's.
        let thrower = TypeRules {
            foot_x: 1,
            foot_y: 1,
            max_hit_points: 300,
            range: 40,
            hp_per_sec: 10,
            damage_per_shot: 10,
            delay_between_shots: 1.0,
            ..TypeRules::plain()
        };
        w.drop_structure_for(1, "sunarcher", &thrower, Cell::new(11, 4))
            .unwrap();
        for _ in 0..w.cfg.ticks(3.0) {
            w.step(&scripts);
        }
        assert_eq!(w.units[mine].hp, 100, "an ally is not shot at");
        assert!(w.units[foe].hp < 100, "the enemy is");
        // An ally's priest cannot be captured unless the mission allows it.
        let golem = TypeRules {
            is_unit: true,
            is_transport: true,
            max_hit_points: 50,
            speed: 3.0,
            ..TypeRules::plain()
        };
        let g = w
            .spawn_unit_for(0, "sunwalker", &golem, Cell::new(3, 3))
            .unwrap();
        w.units[friend].stunned = true;
        assert!(!w.order_capture(g, friend));
        w.any_capture = true;
        assert!(w.order_capture(g, friend));
        // The foe's priest sacrificed: one side stands, both of us win.
        w.units[foe].alive = false;
        w.judge(2, Cell::new(22, 2));
        assert_eq!(w.team_won(0), Some(true));
        assert_eq!(w.team_won(1), Some(true));
        let _ = friend;
    }

    #[test]
    fn a_missions_gates_hold() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 12, 8), 0);
        w.powers[0] = 10_000;
        let scripts = test_scripts();
        let temple = TypeRules {
            foot_x: 2,
            foot_y: 2,
            is_temple: true,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        let t = w
            .drop_structure("residence", &temple, Cell::new(2, 2))
            .unwrap();
        w.energy_enforced = true;
        let tower = TypeRules {
            max_hit_points: 100,
            cost: 10,
            ..TypeRules::plain()
        };
        w.tech_allowed = ["sunblocker".to_string()].into_iter().collect();
        assert!(matches!(
            w.drop_structure("sunarcher", &tower, Cell::new(6, 4)),
            Err(DropError::NotAllowed)
        ));
        let b = w
            .drop_structure("sunblocker", &tower, Cell::new(6, 4))
            .unwrap();
        w.deny_salvage = true;
        assert!(
            w.salvage(b, &scripts).is_none(),
            "no salvaging in this mission"
        );
        w.deny_ascend = true;
        assert!(w.upgrade_altar(0).is_err());
        // The Temple at half health is said once.
        w.take_events();
        w.damage_structure(t, 1);
        assert!(
            w.take_events()
                .iter()
                .all(|e| e.what != EventKind::TempleHalf),
            "one hit point is not half"
        );
        let s = &mut w.structures[t];
        s.max_hp = 1000;
        s.hp = 600;
        w.damage_structure(t, 100);
        assert_eq!(
            w.take_events()
                .iter()
                .filter(|e| e.what == EventKind::TempleHalf)
                .count(),
            1
        );
        w.damage_structure(t, 100);
        assert!(
            w.take_events()
                .iter()
                .all(|e| e.what != EventKind::TempleHalf),
            "said once"
        );
    }

    #[test]
    fn an_allys_priest_carried_home_is_set_free() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 10, 6), 0);
        w.push_island(IslandMap::rect(Cell::new(14, 0), 6, 6), 1);
        for x in 10..14 {
            w.place_bridge(Cell::new(x, 2));
        }
        w.powers = vec![10_000; 8];
        w.ally(0, 1);
        w.any_capture = true;
        let scripts = test_scripts();
        let priest = TypeRules {
            is_unit: true,
            is_priest: true,
            max_hit_points: 100,
            speed: 1.8,
            ..TypeRules::plain()
        };
        let golem = TypeRules {
            is_unit: true,
            is_transport: true,
            max_hit_points: 50,
            speed: 3.0,
            ..TypeRules::plain()
        };
        let p = w
            .spawn_unit_for(1, "priest", &priest, Cell::new(16, 2))
            .unwrap();
        let g = w
            .spawn_unit_for(0, "sunwalker", &golem, Cell::new(15, 3))
            .unwrap();
        w.units[p].hp = 40;
        w.units[p].stunned = true;
        assert!(w.order_capture(g, p));
        for _ in 0..w.cfg.ticks(3.0) {
            w.step(&scripts);
        }
        assert_eq!(w.units[g].carrying, Some(p), "captured");
        assert!(
            w.take_events()
                .iter()
                .any(|e| e.what == EventKind::PriestCaptured && e.owner == 1)
        );
        assert!(w.command_move(g, Cell::new(4, 2)));
        let mut saved = false;
        for _ in 0..w.cfg.ticks(20.0) {
            w.step(&scripts);
            saved |= w
                .take_events()
                .iter()
                .any(|e| e.what == EventKind::PriestSaved && e.owner == 1);
            if saved {
                break;
            }
        }
        assert!(saved, "set free on my island");
        let u = &w.units[p];
        assert!(u.alive && u.carried_by.is_none() && !u.stunned && u.hp == u.max_hp);
    }

    #[test]
    fn kills_reward_the_killer_and_workshops_upgrade() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 6, 6), 0);
        w.push_island(IslandMap::rect(Cell::new(6, 0), 4, 4), 1);
        w.powers = vec![1000; 4];
        let scripts = test_scripts();
        let cannon = TypeRules {
            foot_x: 1,
            foot_y: 1,
            range: 6,
            hp_per_sec: 10,
            delay_between_shots: 1.0,
            damage_per_shot: 1000,
            ..TypeRules::plain()
        };
        let tree = TypeRules {
            foot_x: 1,
            foot_y: 1,
            max_hit_points: 100,
            cost: 400,
            ..TypeRules::plain()
        };
        w.drop_structure("suncannon", &cannon, Cell::new(1, 1))
            .unwrap();
        w.drop_structure_for(1, "treetwo", &tree, Cell::new(7, 1))
            .unwrap();
        w.step(&scripts);
        assert_eq!(w.powers[0], 1000 + 100, "a quarter of the tree's price");
        let earned: Vec<_> = w
            .take_events()
            .into_iter()
            .filter(|e| e.what == EventKind::Earned)
            .collect();
        assert_eq!(earned.len(), 1, "the kill is told once");
        assert_eq!(
            (
                earned[0].owner,
                earned[0].amount,
                earned[0].kind.as_str(),
                earned[0].at
            ),
            (0, 100, "treetwo", Cell::new(7, 1))
        );
        w.cfg.production.workshop_slots = vec![2, 3, 4];
        w.cfg.production.upgrade_cost_percent = 50;
        let workshop = TypeRules {
            foot_x: 2,
            foot_y: 2,
            is_workshop: true,
            cost: 600,
            ..TypeRules::plain()
        };
        let ws = w
            .drop_structure("sunfactory", &workshop, Cell::new(3, 3))
            .unwrap();
        assert_eq!(w.structures[ws].slots, 2);
        assert_eq!(w.upgrade_workshop(0, ws), Ok(2));
        assert_eq!(w.structures[ws].slots, 3);
        assert_eq!(w.powers[0], 1100 - 600 - 300);
        w.powers[0] = 1000;
        assert_eq!(w.upgrade_workshop(0, ws), Ok(3));
        assert!(w.upgrade_workshop(0, ws).is_err(), "twice at most");
        assert!(
            w.upgrade_workshop(1, ws).is_err(),
            "not the enemy's to upgrade"
        );
    }

    #[test]
    fn sacrificing_the_last_enemy_priest_wins() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 10, 6), 0);
        let scripts = test_scripts();
        let priest = TypeRules {
            is_unit: true,
            is_priest: true,
            max_hit_points: 100,
            speed: 2.0,
            ..TypeRules::plain()
        };
        let golem = TypeRules {
            is_unit: true,
            is_transport: true,
            max_hit_points: 50,
            speed: 4.0,
            ..TypeRules::plain()
        };
        let altar = TypeRules {
            foot_x: 1,
            foot_y: 1,
            is_altar: true,
            ..TypeRules::plain()
        };
        w.drop_structure("dais", &altar, Cell::new(2, 2)).unwrap();
        let mine = w
            .spawn_unit_for(0, "priest", &priest, Cell::new(1, 1))
            .unwrap();
        let theirs = w
            .spawn_unit_for(1, "priest", &priest, Cell::new(6, 1))
            .unwrap();
        let g = w
            .spawn_unit_for(0, "sunwalker", &golem, Cell::new(4, 1))
            .unwrap();
        assert_eq!(w.players.len(), 2);
        w.damage_unit(theirs, 60);
        w.step(&scripts);
        assert!(w.units[theirs].stunned);
        assert!(w.order_capture(g, theirs));
        for _ in 0..200 {
            w.step(&scripts);
            if w.units[g].carrying.is_some() {
                break;
            }
        }
        assert!(w.order_sacrifice(g, 0), "carry him to the altar");
        for _ in 0..400 {
            w.step(&scripts);
            if w.winner.is_some() {
                break;
            }
        }
        assert!(w.out.contains(&1), "the enemy is out");
        assert_eq!(w.winner, Some(0));
        assert!(w.units[mine].alive);
        let kinds: Vec<EventKind> = w
            .take_events()
            .iter()
            .map(|e| e.what)
            .filter(|k| matches!(k, EventKind::Eliminated | EventKind::Victory))
            .collect();
        assert_eq!(kinds, [EventKind::Eliminated, EventKind::Victory]);
    }

    #[test]
    fn transports_learn_spells_from_obelisks_and_cast_them() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 12, 6), 0);
        let scripts = test_scripts();
        let devastation = TypeRules {
            is_spell: true,
            spell_range: 3,
            cost: 400,
            cast_seconds: 1.0,
            ..TypeRules::plain()
        };
        let heal = TypeRules {
            is_spell: true,
            spell_range: 9,
            cost: 200,
            cast_seconds: 1.0,
            ..TypeRules::plain()
        };
        let prayer = TypeRules {
            is_spell: true,
            spell_range: 3,
            cost: 100,
            cast_seconds: 1.0,
            pray_seconds: 2.0,
            ..TypeRules::plain()
        };
        w.register_type("bombexplodemedium", devastation);
        w.register_type("bombheal", heal);
        w.register_type("bombspecialone", prayer);
        let obelisk = TypeRules {
            foot_x: 1,
            foot_y: 1,
            is_obelisk: true,
            ..TypeRules::plain()
        };
        let o = w
            .drop_structure("buried", &obelisk, Cell::new(5, 2))
            .unwrap();
        w.assign_obelisk_spell(o);
        assert!(w.structures[o].spell.is_some(), "the pool filled it");
        w.structures[o].spell = Some("bombexplodemedium".into());
        let golem = TypeRules {
            is_unit: true,
            is_transport: true,
            max_hit_points: 50,
            speed: 4.0,
            ..TypeRules::plain()
        };
        let priest = TypeRules {
            is_unit: true,
            is_priest: true,
            max_hit_points: 100,
            speed: 2.0,
            ..TypeRules::plain()
        };
        let g = w.spawn_unit("sunwalker", &golem, Cell::new(1, 1)).unwrap();
        let enemy = w
            .spawn_unit_for(1, "priest", &priest, Cell::new(9, 2))
            .unwrap();
        w.powers[0] = 1000;
        assert!(w.order_read(g, o));
        for _ in 0..200 {
            w.step(&scripts);
            if w.units[g].spell.is_some() {
                break;
            }
        }
        assert_eq!(
            w.units[g].spell.as_deref(),
            Some("bombexplodemedium"),
            "learned by touching the Obelisk"
        );
        assert!(w.take_events().iter().any(|e| e.what == EventKind::Learned));
        assert!(w.command_move(g, Cell::new(8, 2)));
        for _ in 0..200 {
            w.step(&scripts);
            if !w.units[g].is_moving() {
                break;
            }
        }
        assert_eq!(w.order_cast(g), Ok(()));
        assert_eq!(w.powers[0], 600, "the cast cost its price");
        assert!(
            !w.order_move(g, Cell::new(1, 1)),
            "the caster halts while casting"
        );
        for _ in 0..w.cfg.ticks(1.0) + 1 {
            w.step(&scripts);
        }
        // The manual's mission text: the Spell stuns the priest, ready for capture.
        assert_eq!(
            w.units[enemy].hp, 1,
            "Devastation struck the priest, whom the stunning blow cannot kill"
        );
        assert!(w.units[enemy].alive && w.units[enemy].stunned);
        assert_eq!(w.units[g].hp, 50, "spells do not affect the caster");
        // The priest prays for his own Spell.
        let mine = w.spawn_unit("priest", &priest, Cell::new(2, 4)).unwrap();
        assert!(w.order_pray(mine));
        for _ in 0..w.cfg.ticks(2.0) + 1 {
            w.step(&scripts);
        }
        assert_eq!(w.units[mine].spell.as_deref(), Some("bombspecialone"));
    }

    #[test]
    fn nothing_stands_on_or_walks_through_a_building() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 12, 5), 0);
        let scripts = test_scripts();
        // A cannon as the real rules read it: no walk flag, yet a building.
        let cannon = TypeRules {
            foot_x: 3,
            foot_y: 3,
            walk: Walk::Blocked,
            max_hit_points: 600,
            ..TypeRules::plain()
        };
        let c = w
            .drop_structure("suncannon", &cannon, Cell::new(6, 3))
            .unwrap();
        let golem = TypeRules {
            is_unit: true,
            is_transport: true,
            max_hit_points: 50,
            speed: 8.0,
            ..TypeRules::plain()
        };
        w.register_type("sunwalker", golem.clone());
        for cell in w.structures[c].cells().collect::<Vec<_>>() {
            assert!(
                w.place_unit_for(0, "sunwalker", &golem, cell).is_err(),
                "no unit on {cell:?}"
            );
            assert!(w.spawn_unit("sunwalker", &golem, cell).is_none());
        }
        let g = w.spawn_unit("sunwalker", &golem, Cell::new(1, 2)).unwrap();
        assert!(w.command_move(g, Cell::new(10, 2)));
        for _ in 0..600 {
            w.step(&scripts);
            let at = w.units[g].cell();
            assert!(
                !w.structures[c].covers(at),
                "the golem stepped onto the cannon at {at:?}"
            );
            if !w.units[g].is_moving() {
                break;
            }
        }
        assert_eq!(w.units[g].cell(), Cell::new(10, 2), "it went round");
    }

    #[test]
    fn a_standing_unit_blocks_and_walkers_go_round_it() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 12, 5), 0);
        let scripts = test_scripts();
        let golem = TypeRules {
            is_unit: true,
            is_transport: true,
            max_hit_points: 50,
            speed: 6.0,
            ..TypeRules::plain()
        };
        w.register_type("sunwalker", golem.clone());
        let post = w.spawn_unit("sunwalker", &golem, Cell::new(5, 2)).unwrap();
        assert!(
            w.spawn_unit("sunwalker", &golem, Cell::new(5, 2)).is_none(),
            "no second unit on that cell"
        );
        assert!(matches!(
            w.place_unit_for(0, "sunwalker", &golem, Cell::new(5, 2)),
            Err(DropError::UnitInTheWay(_))
        ));
        let g = w.spawn_unit("sunwalker", &golem, Cell::new(1, 2)).unwrap();
        assert!(w.command_move(g, Cell::new(9, 2)));
        let mut shared = false;
        for _ in 0..900 {
            w.step(&scripts);
            shared |= w.units[g].cell() == w.units[post].cell();
            if !w.units[g].is_moving() {
                break;
            }
        }
        assert!(!shared, "never in the standing unit's cell");
        assert_eq!(w.units[g].cell(), Cell::new(9, 2), "went round and arrived");
        assert_eq!(
            w.units[post].cell(),
            Cell::new(5, 2),
            "the standing unit was not pushed"
        );
    }

    #[test]
    fn shooters_crack_then_break_enemy_bridges() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 4, 4), 0);
        w.push_island(IslandMap::rect(Cell::new(12, 0), 4, 4), 1);
        let scripts = test_scripts();
        for x in (8..12).rev() {
            assert!(
                w.place_map_bridge(1, Cell::new(x, 1)),
                "enemy bridge at {x}"
            );
        }
        w.harden_bridge(Cell::new(9, 1));
        let cannon = TypeRules {
            foot_x: 1,
            foot_y: 1,
            range: 6,
            hp_per_sec: 10,
            delay_between_shots: 1.0,
            damage_per_shot: 10,
            ..TypeRules::plain()
        };
        w.drop_structure("suncannon", &cannon, Cell::new(2, 1))
            .unwrap();
        w.step(&scripts);
        assert_eq!(
            w.bridge_state(Cell::new(8, 1)),
            Some(BridgeState::Cracked),
            "the nearest enemy cell cracks first"
        );
        for _ in 0..w.cfg.ticks(1.0) {
            w.step(&scripts);
        }
        assert!(!w.is_bridge(Cell::new(8, 1)), "the second shot breaks it");
        for _ in 0..w.cfg.ticks(20.0) {
            w.step(&scripts);
        }
        assert_eq!(
            w.bridge_state(Cell::new(9, 1)),
            Some(BridgeState::Hard),
            "a hardened cell shrugs shots off"
        );
        assert!(w.is_bridge(Cell::new(9, 1)));
    }

    #[test]
    fn balloons_fly_over_the_sky_and_walkers_do_not() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 4, 4), 0);
        w.push_island(IslandMap::rect(Cell::new(10, 0), 4, 4), 0);
        w.powers[0] = 1000;
        let balloon = TypeRules {
            is_unit: true,
            is_air: true,
            is_transport: true,
            max_hit_points: 150,
            speed: 2.0,
            cost: 600,
            ..TypeRules::plain()
        };
        let golem = TypeRules {
            is_unit: true,
            is_transport: true,
            max_hit_points: 50,
            speed: 2.0,
            ..TypeRules::plain()
        };
        let b = w
            .place_unit_for(0, "sunballoon", &balloon, Cell::new(1, 1))
            .unwrap();
        assert_eq!(w.powers[0], 400, "a balloon costs its price");
        let g = w.spawn_unit("sunwalker", &golem, Cell::new(2, 1)).unwrap();
        assert!(
            w.command_move(b, Cell::new(11, 1)),
            "the balloon crosses the sky"
        );
        assert!(
            !w.command_move(g, Cell::new(11, 1)),
            "the golem has no bridge"
        );
        assert!(
            w.spawn_unit("sunballoon", &balloon, Cell::new(6, 6))
                .is_some(),
            "a balloon may hang in the sky"
        );
        assert!(w.spawn_unit("sunwalker", &golem, Cell::new(6, 6)).is_none());
    }

    #[test]
    fn salvage_refunds_a_quarter_scaled_by_health() {
        let mut w = world();
        w.powers[0] = 1000;
        let r = TypeRules {
            foot_x: 2,
            foot_y: 2,
            cost: 400,
            max_hit_points: 100,
            ..TypeRules::plain()
        };
        let i = w.drop_structure("thing", &r, Cell::new(3, 2)).unwrap();
        assert_eq!(w.powers[0], 600);
        w.take_events();
        assert_eq!(w.salvage(i, &test_scripts()), Some(100));
        assert_eq!(w.powers[0], 700);
        assert!(
            w.take_events()
                .iter()
                .any(|e| e.what == EventKind::Earned && e.amount == 100 && e.owner == 0),
            "the refund is told with its amount"
        );
        let i = w.drop_structure("thing", &r, Cell::new(3, 2)).unwrap();
        w.damage_structure(i, 50);
        assert_eq!(
            w.salvage(i, &test_scripts()),
            Some(50),
            "half health, half refund"
        );
        w.energy_enforced = false;
        w.powers[1] = 1000;
        let e = w
            .drop_structure_for(1, "thing", &r, Cell::new(3, 2))
            .unwrap();
        assert_eq!(
            w.salvage(e, &test_scripts()),
            None,
            "cannot salvage enemy property"
        );
    }

    #[test]
    fn stunned_priest_is_captured_and_sacrificed() {
        let mut w = world();
        w.push_island(IslandMap::rect(Cell::new(0, 4), 12, 8), 0);
        w.powers[0] = 1000;
        let altar = TypeRules {
            foot_x: 3,
            foot_y: 3,
            is_altar: true,
            may_drop_on_rim: true,
            cost: 500,
            ..TypeRules::plain()
        };
        let a = w.drop_structure("dais", &altar, Cell::new(5, 9)).unwrap();
        let priest = TypeRules {
            is_unit: true,
            is_priest: true,
            max_hit_points: 100,
            threat: 25,
            speed: 1.8,
            ..TypeRules::plain()
        };
        let golem = TypeRules {
            is_unit: true,
            is_transport: true,
            max_hit_points: 50,
            speed: 3.0,
            ..TypeRules::plain()
        };
        let p = w
            .spawn_unit_for(1, "priest", &priest, Cell::new(9, 7))
            .unwrap();
        w.island_owners = vec![Some(0), Some(0)];
        let g = w.spawn_unit("sunwalker", &golem, Cell::new(1, 6)).unwrap();
        assert!(
            !w.order_capture(g, p),
            "a healthy priest cannot be captured"
        );
        w.damage_unit(p, 50);
        w.step(&test_scripts());
        assert!(w.units[p].stunned);
        assert!(
            !w.order_move(p, Cell::new(9, 9)),
            "stunned priests cannot move"
        );
        assert!(w.order_capture(g, p));
        for _ in 0..400 {
            w.step(&test_scripts());
            if w.units[g].carrying.is_some() {
                break;
            }
        }
        assert_eq!(w.units[g].carrying, Some(p));
        assert_eq!(w.units[p].carried_by, Some(g));
        assert!(w.order_sacrifice(g, a));
        for _ in 0..400 {
            w.step(&test_scripts());
            if w.units[g].task == Task::Idle && w.units[g].carrying.is_none() {
                break;
            }
        }
        assert!(!w.units[p].alive, "sacrificed");
        assert_eq!(w.knowledge, 1);
        assert!(
            w.structures[a].is_adjacent(w.units[g].cell()),
            "the carrier stands beside the altar, never on it"
        );
    }

    #[test]
    fn a_stunned_priests_shield_keeps_him_alive() {
        let mut w = world();
        let priest = TypeRules {
            is_unit: true,
            is_priest: true,
            max_hit_points: 100,
            threat: 25,
            speed: 1.8,
            ..TypeRules::plain()
        };
        let p = w
            .spawn_unit_for(1, "priest", &priest, Cell::new(3, 1))
            .unwrap();
        w.damage_unit(p, 30);
        assert!(w.units[p].hp == 70 && !w.units[p].stunned);
        w.damage_unit(p, 500);
        assert!(
            w.units[p].alive && w.units[p].stunned,
            "the blow that stuns does not kill"
        );
        let hp = w.units[p].hp;
        for _ in 0..20 {
            w.damage_unit(p, 40);
        }
        assert!(
            w.units[p].alive && w.units[p].hp == hp,
            "the shield takes the rest"
        );
        w.cfg.priest.stun_shield = false;
        w.damage_unit(p, 500);
        assert!(!w.units[p].alive, "without the rule fire finishes him");
    }

    #[test]
    fn an_altar_can_be_destroyed_and_the_carrier_keeps_the_priest() {
        let mut w = world();
        w.push_island(IslandMap::rect(Cell::new(0, 4), 12, 8), 0);
        w.powers[0] = 2000;
        let tower = TypeRules {
            max_hit_points: 100,
            cost: 10,
            ..TypeRules::plain()
        };
        let t = w
            .drop_structure("sunblocker", &tower, Cell::new(10, 5))
            .unwrap();
        let body = TypeRules {
            max_hit_points: 1500,
            ..TypeRules::plain()
        };
        let altar = TypeRules {
            foot_x: 3,
            foot_y: 3,
            is_altar: true,
            may_drop_on_rim: true,
            cost: 500,
            ..TypeRules::plain()
        }
        .with_body(&body);
        let a = w.drop_structure("dais", &altar, Cell::new(8, 10)).unwrap();
        assert_eq!(
            w.structures[a].max_hp, 1500,
            "the dais has the hit points of the altar that stands on it"
        );
        let priest = TypeRules {
            is_unit: true,
            is_priest: true,
            max_hit_points: 100,
            speed: 1.8,
            ..TypeRules::plain()
        };
        let golem = TypeRules {
            is_unit: true,
            is_transport: true,
            max_hit_points: 50,
            speed: 3.0,
            ..TypeRules::plain()
        };
        let p = w
            .spawn_unit_for(1, "priest", &priest, Cell::new(3, 7))
            .unwrap();
        let g = w.spawn_unit("sunwalker", &golem, Cell::new(2, 7)).unwrap();
        w.damage_unit(p, 60);
        let scripts = test_scripts();
        assert!(w.order_capture(g, p));
        for _ in 0..30 {
            w.step(&scripts);
        }
        assert_eq!(w.units[g].carrying, Some(p));
        assert!(w.order_sacrifice(g, a));
        // A structure with a lower number goes: the order still means the Altar.
        w.destroy_structure(t);
        assert!(
            matches!(w.units[g].task, Task::Sacrifice { altar } if w.structures[altar].is_altar)
        );
        let altar_now = w.structures.iter().position(|s| s.is_altar).unwrap();
        w.damage_structure(altar_now, 1500);
        assert!(!w.structures.iter().any(|s| s.is_altar), "the Altar fell");
        for _ in 0..60 {
            w.step(&scripts);
        }
        assert!(
            w.units[p].alive && w.units[g].carrying == Some(p),
            "no Altar, no sacrifice"
        );
        assert!(matches!(w.units[g].task, Task::Idle));
    }

    #[test]
    fn temple_heals_a_priest_out_of_stun() {
        let mut w = world();
        let temple = TypeRules {
            foot_x: 2,
            foot_y: 2,
            is_temple: true,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        w.drop_structure("residence", &temple, Cell::new(2, 2))
            .unwrap();
        let priest = TypeRules {
            is_unit: true,
            is_priest: true,
            max_hit_points: 100,
            ..TypeRules::plain()
        };
        let p = w.spawn_unit("priest", &priest, Cell::new(4, 1)).unwrap();
        w.damage_unit(p, 60);
        w.step(&test_scripts());
        assert!(w.units[p].stunned);
        for _ in 0..(HEAL_TICKS * 12) {
            w.step(&test_scripts());
        }
        assert!(!w.units[p].stunned, "healed above half by the temple");
        assert!(w.units[p].hp > 50);
    }

    #[test]
    fn placement_needs_energy_within_range() {
        use crate::rules::EnergyNeed;
        let mut w = world();
        w.push_island(IslandMap::rect(Cell::new(0, 4), 40, 8), 0);
        w.powers[0] = 5000;
        let temple = TypeRules {
            foot_x: 2,
            foot_y: 2,
            is_temple: true,
            may_drop_on_rim: true,
            produces: Some(Theme::Sun),
            ..TypeRules::plain()
        };
        w.drop_structure("residence", &temple, Cell::new(2, 2))
            .unwrap();
        // A Workshop with room for everything this test builds.
        w.cfg.production.workshop_slots = vec![4];
        let workshop = TypeRules {
            foot_x: 2,
            foot_y: 2,
            is_workshop: true,
            theme: Theme::Wind,
            may_drop_on_rim: true,
            ..TypeRules::plain()
        };
        w.drop_structure("windfactory", &workshop, Cell::new(2, 10))
            .unwrap();
        let scripts = test_scripts();
        let thrower = TypeRules {
            foot_x: 1,
            foot_y: 1,
            energy: Some(EnergyNeed {
                theme: Theme::Sun,
                themed: 0,
                any: 1,
            }),
            ..TypeRules::plain()
        };
        w.put_into_production(0, "sunarcher", &thrower, &scripts)
            .unwrap();
        assert!(
            w.drop_structure("sunarcher", &thrower, Cell::new(5, 6))
                .is_ok(),
            "next to the temple"
        );
        // 128 px is 8 cells east; (2,2) centre to (30,6) is far outside.
        assert!(matches!(
            w.drop_structure("sunarcher", &thrower, Cell::new(30, 6)),
            Err(DropError::NotEnoughEnergy { .. })
        ));
        // A Wind Generator there extends the reach, but wind units need wind.
        let generator = TypeRules {
            foot_x: 1,
            foot_y: 1,
            produces: Some(Theme::Wind),
            energy: Some(EnergyNeed {
                theme: Theme::Sun,
                themed: 0,
                any: 1,
            }),
            ..TypeRules::plain()
        };
        w.put_into_production(0, "windbattery", &generator, &scripts)
            .unwrap();
        assert!(
            w.drop_structure("windbattery", &generator, Cell::new(8, 6))
                .is_ok()
        );
        assert!(
            w.drop_structure("sunarcher", &thrower, Cell::new(14, 6))
                .is_ok(),
            "fed by the generator's Sun-compatible energy"
        );
        let windarcher = TypeRules {
            foot_x: 1,
            foot_y: 1,
            energy: Some(EnergyNeed {
                theme: Theme::Wind,
                themed: 1,
                any: 1,
            }),
            theme: Theme::Wind,
            level: 2,
            ..TypeRules::plain()
        };
        w.put_into_production(0, "windarcher", &windarcher, &scripts)
            .unwrap();
        assert!(
            w.drop_structure("windarcher", &windarcher, Cell::new(6, 7))
                .is_ok(),
            "temple plus generator overlap"
        );
        assert!(
            matches!(
                w.drop_structure("windarcher", &windarcher, Cell::new(14, 7)),
                Err(DropError::NotEnoughEnergy { .. })
            ),
            "only the generator reaches"
        );
        // Other owners' sources do not count; enemies need their own ground.
        assert_eq!(w.energy_at(1, Cell::new(3, 3), Theme::Sun), (0, 0));
        assert_eq!(
            w.drop_structure_for(1, "sunarcher", &thrower, Cell::new(36, 6)),
            Err(DropError::NotOwnGround)
        );
    }

    #[test]
    fn ownership_and_knowledge_gate_building() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 8, 6), 0);
        w.push_island(IslandMap::rect(Cell::new(20, 0), 8, 6), 1);
        w.powers = vec![1000, 1000, 0, 0];
        let piece = [Cell::new(8, 2), Cell::new(9, 2)];
        assert_eq!(
            w.can_place_piece_for(1, &piece),
            Err(PieceError::NotOwnGround),
            "off our island, not theirs"
        );
        assert!(w.place_piece_for(0, &piece).is_ok());
        assert_eq!(
            w.place_piece_for(1, &[Cell::new(10, 2)]),
            Err(PieceError::NotOwnGround),
            "off our open end"
        );
        // The enemy builds west from its own island and may connect to our open end.
        for x in (10..20).rev() {
            assert!(w.place_piece_for(1, &[Cell::new(x, 2)]).is_ok(), "{x}");
        }
        assert_eq!(w.ground_owner(Cell::new(10, 2)), Some(1));
        let thrower = TypeRules {
            foot_x: 1,
            foot_y: 1,
            cost: 250,
            ..TypeRules::plain()
        };
        assert_eq!(
            w.drop_structure_for(1, "sunarcher", &thrower, Cell::new(2, 2)),
            Err(DropError::NotOwnGround)
        );
        assert!(
            w.drop_structure_for(1, "sunarcher", &thrower, Cell::new(22, 2))
                .is_ok()
        );
        assert_eq!(w.powers[1], 750, "the opponent pays too");
        let gated = TypeRules {
            foot_x: 1,
            foot_y: 1,
            tech_bit: Some(4),
            ..TypeRules::plain()
        };
        assert_eq!(
            w.drop_structure("windbattery", &gated, Cell::new(3, 3)),
            Err(DropError::UnknownTech(4))
        );
        assert!(w.grant_tech(0, 4));
        assert!(
            w.drop_structure("windbattery", &gated, Cell::new(3, 3))
                .is_ok()
        );
    }

    #[test]
    fn battle_units_need_a_workshop_in_production() {
        use crate::rules::EnergyNeed;
        let scripts = test_scripts();
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(0, 0), 30, 12), 0);
        w.powers = vec![9000; 4];
        let temple = TypeRules {
            foot_x: 2,
            foot_y: 2,
            is_temple: true,
            produces: Some(Theme::Sun),
            ..TypeRules::plain()
        };
        let thrower = TypeRules {
            foot_x: 1,
            foot_y: 1,
            energy: Some(EnergyNeed {
                theme: Theme::Sun,
                themed: 0,
                any: 1,
            }),
            level: 1,
            ..TypeRules::plain()
        };
        let wind_cannon = TypeRules {
            foot_x: 1,
            foot_y: 1,
            energy: Some(EnergyNeed {
                theme: Theme::Wind,
                themed: 1,
                any: 1,
            }),
            theme: Theme::Wind,
            level: 2,
            ..TypeRules::plain()
        };
        let golem = TypeRules {
            foot_x: 1,
            foot_y: 1,
            is_unit: true,
            ..TypeRules::plain()
        };
        // A golem needs a Temple; a thrower needs a Workshop with it in production.
        assert_eq!(
            w.check_production(0, "sunwalker", &golem),
            Err(DropError::NoTemple)
        );
        w.drop_structure("residence", &temple, Cell::new(3, 3))
            .unwrap();
        assert_eq!(w.check_production(0, "sunwalker", &golem), Ok(()));
        assert_eq!(
            w.drop_structure("sunarcher", &thrower, Cell::new(5, 5)),
            Err(DropError::NotInProduction)
        );
        assert_eq!(
            w.put_into_production(0, "sunarcher", &thrower, &scripts),
            Err(ProductionError::NoWorkshop)
        );
        let workshop = TypeRules {
            foot_x: 3,
            foot_y: 3,
            is_workshop: true,
            theme: Theme::Sun,
            ..TypeRules::plain()
        };
        let ws = w
            .drop_structure("sunfactory", &workshop, Cell::new(8, 8))
            .unwrap();
        assert_eq!(w.structures[ws].slots, 2);
        assert_eq!(
            w.put_into_production(0, "sunarcher", &thrower, &scripts),
            Ok(ws)
        );
        assert_eq!(
            w.put_into_production(0, "sunarcher", &thrower, &scripts),
            Ok(ws),
            "idempotent"
        );
        assert!(
            w.drop_structure("sunarcher", &thrower, Cell::new(5, 5))
                .is_ok()
        );
        // A Sun Workshop refuses a Level Two Wind unit; slots fill up.
        assert_eq!(
            w.put_into_production(0, "windcannon", &wind_cannon, &scripts),
            Err(ProductionError::NoWorkshop)
        );
        assert_eq!(
            w.put_into_production(
                0,
                "suncannon",
                &TypeRules {
                    theme: Theme::Sun,
                    ..thrower.clone()
                },
                &scripts
            ),
            Ok(ws)
        );
        assert_eq!(
            w.put_into_production(
                0,
                "sunbattery",
                &TypeRules {
                    theme: Theme::Sun,
                    ..thrower.clone()
                },
                &scripts
            ),
            Err(ProductionError::NoFreeSlot)
        );
        assert!(w.take_out_of_production(ws, "suncannon"));
        assert!(!w.in_production(0, "suncannon"));
        // Losing the Workshop loses its production.
        w.destroy_structure(ws);
        assert!(!w.in_production(0, "sunarcher"));
        assert_eq!(
            w.drop_structure("sunarcher", &thrower, Cell::new(6, 5)),
            Err(DropError::NotInProduction)
        );
    }

    #[test]
    fn spawns_units_on_walkable_ground_only() {
        let mut w = world();
        let golem = TypeRules {
            is_unit: true,
            speed: 1.8,
            ..TypeRules::plain()
        };
        assert_eq!(w.spawn_unit("sunwalker", &golem, Cell::new(9, 9)), None);
        assert_eq!(w.spawn_unit("sunwalker", &golem, Cell::new(2, 2)), Some(1));
        assert_eq!(w.units[1].speed, speed_per_tick(&w.cfg, 1.8));
    }

    #[test]
    fn speed_conversion() {
        let c = test_config();
        assert_eq!(speed_per_tick(&c, 1.0), 9);
        assert_eq!(speed_per_tick(&c, 0.0), 1);
    }
}
