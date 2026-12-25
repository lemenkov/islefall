// SPDX-FileCopyrightText: 2026 Peter Lemenkov <lemenkov@gmail.com>
// SPDX-License-Identifier: Apache-2.0

//! The tutorials' step triggers.
//!
//! The original's lesson pages do not all wait for a click. A page that says
//! "The tutorial will continue when..." turns by itself once the player has
//! done the step. The archive names no such condition: the engine matched the
//! tutorial number and page against its own lesson state. This module keeps
//! that table for the six tutorials, watches the simulation and its events,
//! and reports the one moment a page should turn.
//!
//! Conditions that the original watched as a click (the Temple's Energy
//! range, a Whirlibase) are passed in as [`StructureSeen`]: the world has no
//! notion of "selected", so the client records the click.

use std::collections::BTreeMap;

use islefall_sim::{Event, EventKind, Task, World};

/// A structure the player clicked, for the two lesson steps that ask the
/// player to look at something.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct StructureSeen {
    pub owner: u8,
    /// A Temple or Generator: something that radiates Energy.
    pub produces_energy: bool,
    /// A base that launches aerial attackers, such as a Whirlibase.
    pub launches: bool,
    /// The world tick of the click, so an older click does not count for a
    /// page shown later.
    pub tick: u64,
}

/// What the player has done since a lesson page was first shown.
#[derive(Clone, Debug, Default)]
struct Counts {
    bridge_pieces: u32,
    built: BTreeMap<String, u32>,
    built_on_enemy_island: BTreeMap<String, u32>,
    built_temples: u32,
    built_workshops: u32,
    delivered: BTreeMap<String, u32>,
    salvaged: u32,
    sacrificed: u32,
    learned: u32,
    stone_tower_hits: u32,
}

/// Watches one lesson page at a time. A new page starts with fresh counts.
#[derive(Clone, Debug)]
pub(crate) struct LessonWatch {
    tutorial: u8,
    page: Option<String>,
    counts: Counts,
    /// The world tick the current page was first seen, so a click made
    /// before it does not count.
    shown_at: Option<u64>,
    /// The tick a click condition was first met, for "a few seconds later".
    met_at: Option<u64>,
    fired: bool,
    /// The player went home (`F4`) while the page asked for it.
    home: bool,
    /// The last click judged for a correction.
    judged_click: Option<StructureSeen>,
}

/// Whether a section is one of the lesson's own pages (`c1.`), not a
/// correction or a trigger's.
pub(crate) fn is_lettered(page: &str) -> bool {
    let page = page.trim();
    page.ends_with('.') && page.starts_with(|c: char| c.is_ascii_alphabetic())
}

impl LessonWatch {
    pub(crate) fn new(tutorial: u8) -> LessonWatch {
        LessonWatch {
            tutorial,
            page: None,
            counts: Counts::default(),
            shown_at: None,
            met_at: None,
            fired: false,
            home: false,
            judged_click: None,
        }
    }

    /// Show a page. Re-showing the same page keeps its progress; moving to
    /// another starts the next step from nothing.
    pub(crate) fn show(&mut self, page: &str) {
        let page = page.trim().to_ascii_lowercase();
        if !is_lettered(&page) {
            return;
        }
        if self.page.as_deref() != Some(page.as_str()) {
            self.page = Some(page);
            self.counts = Counts::default();
            self.shown_at = None;
            self.met_at = None;
            self.fired = false;
        }
    }

    /// Whether the page asks for `F4`, the original's key to go home.
    pub(crate) fn wants_home(&self) -> bool {
        (self.tutorial, self.page()) == (1, Some("a1."))
    }

    pub(crate) fn went_home(&mut self) {
        self.home = true;
    }

    /// The correction page for something done too early or to the wrong
    /// building: bridges while the first lesson is about scrolling, and the
    /// Temple clicked where the second asks for the Workshop. `NotVortex`
    /// says word for word what `NotFactory` does, so one of them serves.
    pub(crate) fn correction(
        &mut self,
        player: u8,
        seen: Option<StructureSeen>,
        holding_bridge: bool,
    ) -> Option<&'static str> {
        let click = seen.filter(|_| self.judged_click != seen);
        self.judged_click = seen;
        match (self.tutorial, self.page()?) {
            (1, "a." | "a1.") if holding_bridge => Some("[nobridgeyet]"),
            (2, "c.") => click
                .filter(|s| {
                    s.owner == player
                        && s.produces_energy
                        && s.tick >= self.shown_at.unwrap_or(u64::MAX)
                })
                .map(|_| "[notfactory]"),
            _ => None,
        }
    }

    /// The page whose step is being watched, if one has been shown.
    pub(crate) fn page(&self) -> Option<&str> {
        self.page.as_deref()
    }

    /// Feed this frame to the watch. Returns true once, when the page's step
    /// has been done and any "a few seconds later" pause has passed.
    pub(crate) fn update(
        &mut self,
        world: &World,
        player: u8,
        events: &[Event],
        seen: Option<StructureSeen>,
    ) -> bool {
        if self.fired {
            return false;
        }
        let Some(page) = self.page.clone() else {
            return false;
        };
        if self.shown_at.is_none() {
            self.shown_at = Some(world.tick);
        }
        self.count(world, player, events);
        if !self.done(world, player, seen) {
            self.met_at = None;
            return false;
        }
        let delay = self.delay(&page);
        let wait = if delay > 0.0 {
            world.cfg.ticks(delay) as u64
        } else {
            0
        };
        let now = world.tick;
        let since = *self.met_at.get_or_insert(now);
        if now < since.saturating_add(wait) {
            return false;
        }
        self.fired = true;
        true
    }

    fn count(&mut self, world: &World, player: u8, events: &[Event]) {
        for e in events {
            if e.what == EventKind::Hit
                && e.owner != player
                && world
                    .structure_at(e.at)
                    .is_some_and(|s| s.owner == player && s.kind.eq_ignore_ascii_case("sunblocker"))
            {
                self.counts.stone_tower_hits += 1;
            }
            if e.owner != player {
                continue;
            }
            let kind = e.kind.to_ascii_lowercase();
            match e.what {
                EventKind::PiecePlaced => self.counts.bridge_pieces += 1,
                EventKind::Built => {
                    *self.counts.built.entry(kind.clone()).or_default() += 1;
                    if let Some(rules) = world.types.get(&kind) {
                        if rules.is_temple {
                            self.counts.built_temples += 1;
                        }
                        if rules.is_workshop {
                            self.counts.built_workshops += 1;
                        }
                    }
                    let enemy = world
                        .island_at(e.at)
                        .and_then(|i| world.island_owners.get(i).copied().flatten())
                        .is_some_and(|owner| world.hostile(player, owner));
                    if enemy {
                        *self.counts.built_on_enemy_island.entry(kind).or_default() += 1;
                    }
                }
                EventKind::Dropped => {
                    *self.counts.delivered.entry(kind).or_default() += 1;
                }
                EventKind::Salvaged => self.counts.salvaged += 1,
                EventKind::Sacrificed => self.counts.sacrificed += 1,
                EventKind::Learned => self.counts.learned += 1,
                _ => {}
            }
        }
    }

    /// How long after the step the original paused before turning the page.
    fn delay(&self, page: &str) -> f64 {
        match (self.tutorial, page) {
            (2, "f1.") | (5, "c1.") => 3.0,
            _ => 0.0,
        }
    }

    fn done(&self, world: &World, player: u8, seen: Option<StructureSeen>) -> bool {
        let page = self.page.as_deref().unwrap_or_default();
        let built = |kind: &str| self.counts.built.get(kind).copied().unwrap_or(0);
        let delivered = |kind: &str| self.counts.delivered.get(kind).copied().unwrap_or(0);
        let clicked = |test: &dyn Fn(StructureSeen) -> bool| {
            seen.is_some_and(|s| s.tick >= self.shown_at.unwrap_or(u64::MAX) && test(s))
        };
        match (self.tutorial, page) {
            // Bridge the Gap!
            (1, "a1.") => self.home,
            (1, "b.") | (1, "c1.") => self.counts.bridge_pieces >= 3,
            (1, "d1.") => bridge_to_geyser(world, player),
            (1, "e.") => !self.counts.delivered.is_empty(),
            (1, "f.") => power(world, player) >= 600,

            // Secret Workshop
            (2, "a2.") => self.counts.built_temples > 0,
            (2, "b1.") => self.counts.built_workshops > 0,
            (2, "c.") => world.in_production(player, "sunarcher"),
            (2, "d1.") => built("sunarcher") >= 1,
            (2, "e.") => built("sunarcher") >= 1,
            (2, "f1.") => clicked(&|s| s.owner == player && s.produces_energy),
            (2, "g.") => built("sunarcher") >= 2,
            (2, "h1.") => self.counts.salvaged > 0,

            // Capture the Priest
            (3, "a1.") => !self.counts.delivered.is_empty(),
            (3, "b1.") => bridge_to_enemy_island(world, player),
            (3, "c.") => world.in_production(player, "sunarcher"),
            (3, "d1.") => world.in_production(player, "windbattery"),
            (3, "e1.") => {
                self.counts
                    .built_on_enemy_island
                    .get("sunarcher")
                    .copied()
                    .unwrap_or(0)
                    >= 1
            }
            (3, "f.") => enemy_priest_stunned(world, player),
            (3, "g.") => captured_enemy_priest(world, player),

            // Tactical Combat
            (4, "a1.") => {
                world.in_production(player, "sunarcher")
                    && world.in_production(player, "windbattery")
            }
            (4, "b1.") => !enemy_cannons_left(world, player),
            (4, "c1.") => {
                world.in_production(player, "suncannon")
                    && own_structure(world, player, |s| s.slots > 0 && s.level >= 2)
            }
            (4, "d.") => !enemy_ground_shooters_left(world, player),
            (4, "e1.") => captured_enemy_priest(world, player),
            (4, "f.") => own_structure(world, player, |s| s.is_altar),
            (4, "g.") => carrying_to_altar(world, player),
            (4, "h.") => self.counts.sacrificed > 0,

            // Subtle Defense
            (5, "a1.") => self.counts.stone_tower_hits > 0,
            (5, "b.") => {
                world.in_production(player, "sunarcher")
                    && world.in_production(player, "suncannon")
                    && world.in_production(player, "windbattery")
            }
            (5, "c1.") => clicked(&|s| world.hostile(player, s.owner) && s.launches),
            (5, "d1.") => {
                !enemy_cannons_left(world, player) && !enemy_launchers_left(world, player)
            }
            (5, "e.") => self.counts.learned > 0,
            (5, "f1.") => self.counts.sacrificed > 0,

            // Raw Power!
            (6, "a3.") => own_unit(world, player, |kind| kind == "windballoon"),
            (6, "b.") => delivered("windballoon") >= 1,
            (6, "c.") => world.in_production(player, "windarcher"),
            (6, "d.") => {
                own_structure(world, player, |s| s.kind.eq_ignore_ascii_case("windarcher"))
            }
            (6, "e.") => {
                !enemy_cannons_left(world, player)
                    && !enemy_launchers_left(world, player)
                    && !enemy_ground_shooters_left(world, player)
            }

            _ => false,
        }
    }
}

fn power(world: &World, player: u8) -> i32 {
    world
        .powers
        .get(player as usize % world.cfg.sim.max_players)
        .copied()
        .unwrap_or(0)
}

fn own_structure(
    world: &World,
    player: u8,
    test: impl Fn(&islefall_sim::Structure) -> bool,
) -> bool {
    world
        .structures
        .iter()
        .any(|s| s.owner == player && s.complete() && test(s))
}

fn own_unit(world: &World, player: u8, test: impl Fn(&str) -> bool) -> bool {
    world
        .units
        .iter()
        .any(|u| u.alive && u.owner == player && test(&u.kind.to_ascii_lowercase()))
}

/// Whether one of the player's bridges touches the edge of `island`.
fn bridge_to_island(world: &World, player: u8, island: usize) -> bool {
    world.bridges.keys().any(|&cell| {
        world.bridge_owners.get(&cell) == Some(&player)
            && [(0, -1), (1, 0), (0, 1), (-1, 0)]
                .iter()
                .any(|&(dx, dy)| world.island_at(cell.offset(dx, dy)) == Some(island))
    })
}

fn bridge_to_geyser(world: &World, player: u8) -> bool {
    world
        .structures
        .iter()
        .filter(|s| is_geyser(world, &s.kind))
        .filter_map(|s| world.island_at(s.centre()))
        .any(|island| bridge_to_island(world, player, island))
}

fn bridge_to_enemy_island(world: &World, player: u8) -> bool {
    world.island_owners.iter().enumerate().any(|(i, owner)| {
        owner.is_some_and(|owner| world.hostile(player, owner))
            && bridge_to_island(world, player, i)
    })
}

fn is_geyser(world: &World, kind: &str) -> bool {
    world
        .types
        .get(&kind.to_ascii_lowercase())
        .is_some_and(|r| r.is_geyser)
}

fn is_cannon(world: &World, kind: &str) -> bool {
    let kind = kind.to_ascii_lowercase();
    kind.ends_with("cannon")
        || world
            .types
            .get(&kind)
            .is_some_and(|r| r.range > 0 && r.cardinal_only)
}

fn is_launcher(_world: &World, s: &islefall_sim::Structure) -> bool {
    s.launches.is_some()
}

fn is_ground_shooter(world: &World, kind: &str) -> bool {
    world
        .types
        .get(&kind.to_ascii_lowercase())
        .is_some_and(|r| {
            !r.is_air && !r.is_fence && r.range > 0 && !r.cardinal_only && r.launches.is_none()
        })
}

fn enemy_cannons_left(world: &World, player: u8) -> bool {
    world
        .structures
        .iter()
        .any(|s| world.hostile(player, s.owner) && is_cannon(world, &s.kind))
}

fn enemy_launchers_left(world: &World, player: u8) -> bool {
    world
        .structures
        .iter()
        .any(|s| world.hostile(player, s.owner) && is_launcher(world, s))
}

fn enemy_ground_shooters_left(world: &World, player: u8) -> bool {
    let structures = world
        .structures
        .iter()
        .any(|s| world.hostile(player, s.owner) && is_ground_shooter(world, &s.kind));
    let units = world
        .units
        .iter()
        .any(|u| u.alive && world.hostile(player, u.owner) && is_ground_shooter(world, &u.kind));
    structures || units
}

fn enemy_priest_stunned(world: &World, player: u8) -> bool {
    world
        .units
        .iter()
        .any(|u| u.alive && u.is_priest && world.hostile(player, u.owner) && u.stunned)
}

fn captured_enemy_priest(world: &World, player: u8) -> bool {
    world.units.iter().any(|u| {
        u.alive
            && u.owner == player
            && u.carrying.is_some_and(|p| {
                world
                    .units
                    .get(p)
                    .is_some_and(|p| p.is_priest && world.hostile(player, p.owner))
            })
    })
}

fn carrying_to_altar(world: &World, player: u8) -> bool {
    world.units.iter().any(|u| {
        u.alive
            && u.owner == player
            && matches!(u.task, Task::Sacrifice { .. })
            && u.carrying.is_some_and(|p| {
                world
                    .units
                    .get(p)
                    .is_some_and(|p| p.is_priest && world.hostile(player, p.owner))
            })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use islefall_sim::grid::Cell;
    use islefall_sim::{Config, IslandMap, Structure, TypeRules, Unit};

    fn world() -> World {
        let cfg = Config::parse(include_str!("../../../data/rules.toml")).unwrap();
        World::new(cfg)
    }

    fn event(what: EventKind, kind: &str, owner: u8, at: Cell) -> Event {
        Event {
            what,
            kind: kind.to_string(),
            at,
            owner,
            amount: 0,
        }
    }

    fn structure(world: &mut World, kind: &str, owner: u8, at: Cell) -> usize {
        let s = Structure::new(kind, at, 1, 1, islefall_sim::Walk::Free);
        world.structures.push(Structure {
            owner,
            hp: 1,
            max_hp: 1,
            ..s
        });
        world.structures.len() - 1
    }

    fn unit(world: &mut World, kind: &str, owner: u8, at: Cell) -> usize {
        let u = Unit::new(kind, at, 1, 100);
        world.units.push(Unit { owner, ..u });
        world.units.len() - 1
    }

    #[test]
    fn a_few_bridge_pieces_turn_the_first_lesson_page() {
        let w = world();
        let mut watch = LessonWatch::new(1);
        watch.show("B.");
        assert!(!watch.update(&w, 0, &[], None));
        for n in 1..=2 {
            let events = [event(EventKind::PiecePlaced, "", 0, Cell::new(n, 0))];
            assert!(!watch.update(&w, 0, &events, None), "piece {n}");
        }
        let third = [event(EventKind::PiecePlaced, "", 0, Cell::new(3, 0))];
        assert!(
            watch.update(&w, 0, &third, None),
            "the third piece turns the page"
        );
        assert!(!watch.update(&w, 0, &third, None), "a page turns only once");
    }

    #[test]
    fn a_lesson_page_starts_its_count_afresh() {
        let w = world();
        let mut watch = LessonWatch::new(2);
        let events = [event(EventKind::Built, "sunarcher", 0, Cell::new(1, 1))];
        watch.show("D1.");
        assert!(watch.update(&w, 0, &events, None));
        watch.show("E.");
        assert!(
            !watch.update(&w, 0, &[], None),
            "the archer built on the previous page does not count again"
        );
    }

    #[test]
    fn a_geyser_step_needs_a_bridge_touching_its_island() {
        let mut w = world();
        w.islands.push(IslandMap::rect(Cell::new(10, 10), 3, 3));
        w.island_owners.push(None);
        w.island_themes.push(islefall_data::isle::Theme::Sun);
        w.island_neutral.push(false);
        w.types.insert("geyser".into(), TypeRules::plain());
        w.types.get_mut("geyser").unwrap().is_geyser = true;
        structure(&mut w, "geyser", 0, Cell::new(11, 11));
        let mut watch = LessonWatch::new(1);
        watch.show("D1.");
        assert!(
            !watch.update(&w, 0, &[], None),
            "no bridge reaches the geyser island yet"
        );
        w.bridges
            .insert(Cell::new(9, 11), islefall_sim::BridgeState::Normal);
        w.bridge_owners.insert(Cell::new(9, 11), 0);
        assert!(
            watch.update(&w, 0, &[], None),
            "a bridge on the island's edge connects it"
        );
    }

    #[test]
    fn an_upgraded_workshop_with_sun_cannons_in_production_turns_the_page() {
        let mut w = world();
        w.types.insert("suncannon".into(), TypeRules::plain());
        w.types.get_mut("suncannon").unwrap().is_unit = true;
        w.types.get_mut("suncannon").unwrap().range = 22;
        w.types.get_mut("suncannon").unwrap().cardinal_only = true;
        let i = structure(&mut w, "sunfactory", 0, Cell::new(3, 3));
        w.structures[i].slots = 2;
        w.structures[i].production = vec!["suncannon".into()];
        let mut watch = LessonWatch::new(4);
        watch.show("C1.");
        assert!(
            !watch.update(&w, 0, &[], None),
            "a level one Workshop is not enough"
        );
        w.structures[i].level = 2;
        assert!(watch.update(&w, 0, &[], None));
    }

    #[test]
    fn looking_at_an_energy_source_turns_the_page_after_a_pause() {
        let mut w = world();
        let mut watch = LessonWatch::new(2);
        watch.show("F1.");
        let seen = StructureSeen {
            owner: 0,
            produces_energy: true,
            launches: false,
            tick: 0,
        };
        assert!(!watch.update(&w, 0, &[], Some(seen)));
        w.tick = 1;
        assert!(!watch.update(&w, 0, &[], Some(seen)), "not yet");
        w.tick = w.cfg.ticks(3.0) as u64;
        assert!(watch.update(&w, 0, &[], Some(seen)), "the pause passed");
    }

    #[test]
    fn the_real_tutorials_name_the_pages_the_watcher_turns() {
        let Ok(dir) = std::env::var("NETSTORM_DIR") else {
            eprintln!("NETSTORM_DIR not set; skipping real-tutorial test");
            return;
        };
        let inst = islefall_data::install::Installation::load(dir).expect("load the installation");
        let wanted: [(usize, &[&str]); 6] = [
            (1, &["b.", "c1.", "d1.", "e.", "f."]),
            (2, &["a2.", "b1.", "c.", "d1.", "e.", "f1.", "g.", "h1."]),
            (3, &["a1.", "b1.", "c.", "d1.", "e1.", "f.", "g."]),
            (4, &["a1.", "b1.", "c1.", "d.", "e1.", "f.", "g.", "h."]),
            (5, &["a1.", "b.", "c1.", "d1.", "e.", "f1."]),
            (6, &["a3.", "b.", "c.", "d.", "e."]),
        ];
        for (number, pages) in wanted {
            let stem = format!("tutorial{number}");
            let mission = islefall_data::mission::Mission::load(&inst.archive, &stem)
                .unwrap_or_else(|| panic!("no {stem}.english"));
            assert_eq!(
                mission.int("tutorialnumber"),
                Some(number as i64),
                "{stem} names its lesson"
            );
            let actual = mission.pages();
            for page in pages {
                assert!(
                    actual.iter().any(|p| p == page),
                    "{stem} has the page {page}: {actual:?}"
                );
            }
        }
    }

    #[test]
    fn a_temple_already_standing_does_not_finish_create_a_temple() {
        let mut w = world();
        w.types.insert("windvortex".into(), TypeRules::plain());
        w.types.get_mut("windvortex").unwrap().is_temple = true;
        structure(&mut w, "windvortex", 0, Cell::new(4, 4));
        let mut watch = LessonWatch::new(2);
        watch.show("A2.");
        assert!(
            !watch.update(&w, 0, &[], None),
            "the starting Temple is not the one the page asks for"
        );
        let events = [event(EventKind::Built, "windvortex", 0, Cell::new(6, 6))];
        assert!(
            watch.update(&w, 0, &events, None),
            "a newly built Temple turns the page"
        );
    }

    #[test]
    fn clicking_the_temple_where_the_workshop_is_wanted_is_corrected_once() {
        let w = world();
        let mut watch = LessonWatch::new(2);
        watch.show("C.");
        watch.update(&w, 0, &[], None);
        let temple = StructureSeen {
            owner: 0,
            produces_energy: true,
            launches: false,
            tick: 0,
        };
        assert_eq!(
            watch.correction(0, Some(temple), false),
            Some("[notfactory]")
        );
        assert_eq!(
            watch.correction(0, Some(temple), false),
            None,
            "once a click"
        );
        let workshop = StructureSeen {
            produces_energy: false,
            ..temple
        };
        assert_eq!(watch.correction(0, Some(workshop), false), None);
        watch.show("[notfactory]");
        assert_eq!(watch.page(), Some("c."), "the lesson waits where it was");
        watch.show("F1.");
        watch.update(&w, 0, &[], None);
        assert_eq!(
            watch.correction(0, Some(temple), false),
            None,
            "asked for here"
        );
    }

    #[test]
    fn the_scrolling_lesson_waits_for_the_way_home_and_not_for_bridges() {
        let w = world();
        let mut watch = LessonWatch::new(1);
        watch.show("A1.");
        assert!(watch.wants_home());
        assert_eq!(watch.correction(0, None, true), Some("[nobridgeyet]"));
        assert!(!watch.update(&w, 0, &[], None));
        watch.went_home();
        assert!(watch.update(&w, 0, &[], None));
        watch.show("B.");
        assert!(!watch.wants_home());
        assert_eq!(
            watch.correction(0, None, true),
            None,
            "bridges are the lesson"
        );
    }

    #[test]
    fn the_real_tutorials_carry_the_correction_pages() {
        let Ok(dir) = std::env::var("NETSTORM_DIR") else {
            eprintln!("NETSTORM_DIR not set; skipping correction-page test");
            return;
        };
        let inst = islefall_data::install::Installation::load(dir).expect("load the installation");
        for (stem, page) in [
            ("tutorial1", "[nobridgeyet]"),
            ("tutorial2", "[notfactory]"),
            ("tutorial5", "[vortexdestroyed]"),
            ("tutorial5", "[factorydestroyed]"),
        ] {
            let m = islefall_data::mission::Mission::load(&inst.archive, stem).unwrap();
            assert!(m.page(page).is_some(), "{stem} has {page}");
        }
    }

    #[test]
    fn a_click_made_before_the_page_does_not_turn_it() {
        let mut w = world();
        w.tick = 5;
        let mut watch = LessonWatch::new(2);
        watch.show("F1.");
        let old = StructureSeen {
            owner: 0,
            produces_energy: true,
            launches: false,
            tick: 4,
        };
        assert!(!watch.update(&w, 0, &[], Some(old)));
    }

    #[test]
    fn only_fire_on_the_stone_tower_finishes_the_defense_step() {
        let mut w = world();
        structure(&mut w, "residence", 0, Cell::new(3, 3));
        structure(&mut w, "sunblocker", 0, Cell::new(6, 6));
        let mut watch = LessonWatch::new(5);
        watch.show("A1.");
        let temple_hit = [event(EventKind::Hit, "thundercannon", 1, Cell::new(3, 3))];
        assert!(
            !watch.update(&w, 0, &temple_hit, None),
            "the Temple is already under fire; that is not the step"
        );
        let tower_hit = [event(EventKind::Hit, "thundercannon", 1, Cell::new(6, 6))];
        assert!(watch.update(&w, 0, &tower_hit, None));
    }

    #[test]
    fn a_captured_enemy_priest_turns_the_capture_lesson_page() {
        let mut w = world();
        let priest = unit(&mut w, "priest", 1, Cell::new(3, 3));
        w.units[priest].is_priest = true;
        let carrier = unit(&mut w, "sunwalker", 0, Cell::new(3, 4));
        w.units[carrier].carrying = Some(priest);
        w.units[priest].carried_by = Some(carrier);
        let mut watch = LessonWatch::new(3);
        watch.show("G.");
        assert!(watch.update(&w, 0, &[], None));
    }

    #[test]
    fn no_enemy_cannons_turns_the_tactical_lesson_page() {
        let mut w = world();
        w.types.insert("suncannon".into(), TypeRules::plain());
        w.types.get_mut("suncannon").unwrap().range = 22;
        w.types.get_mut("suncannon").unwrap().cardinal_only = true;
        let cannon = structure(&mut w, "suncannon", 1, Cell::new(8, 8));
        let mut watch = LessonWatch::new(4);
        watch.show("B1.");
        assert!(
            !watch.update(&w, 0, &[], None),
            "a standing cannon keeps the page"
        );
        w.structures.remove(cannon);
        assert!(watch.update(&w, 0, &[], None), "destroyed");
    }

    #[test]
    fn a_crossbow_is_an_emplacement_for_the_raw_power_step() {
        let mut w = world();
        structure(&mut w, "windarcher", 0, Cell::new(4, 4));
        let mut watch = LessonWatch::new(6);
        watch.show("D.");
        assert!(
            watch.update(&w, 0, &[], None),
            "a Crossbow is a structure, and building one turns the page"
        );
    }

    #[test]
    fn barricade_posts_are_not_ground_shooters_for_the_raw_power_goal() {
        let mut w = world();
        w.types.insert("sunfence".into(), TypeRules::plain());
        let fence = w.types.get_mut("sunfence").unwrap();
        fence.range = 6;
        fence.is_fence = true;
        structure(&mut w, "sunfence", 1, Cell::new(7, 7));
        let mut watch = LessonWatch::new(6);
        watch.show("E.");
        assert!(
            watch.update(&w, 0, &[], None),
            "a barricade post is not one of the units the goal names"
        );
    }

    #[test]
    fn an_enemy_disc_thrower_is_a_structure_for_the_tactical_step() {
        let mut w = world();
        w.types.insert("sunarcher".into(), TypeRules::plain());
        w.types.get_mut("sunarcher").unwrap().range = 8;
        let thrower = structure(&mut w, "sunarcher", 1, Cell::new(9, 9));
        let mut watch = LessonWatch::new(4);
        watch.show("D.");
        assert!(
            !watch.update(&w, 0, &[], None),
            "a standing Disc Thrower keeps the page"
        );
        w.structures.remove(thrower);
        assert!(watch.update(&w, 0, &[], None), "destroyed");
    }
}
