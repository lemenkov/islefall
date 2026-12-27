// SPDX-FileCopyrightText: 2026 Peter Lemenkov <lemenkov@gmail.com>
// SPDX-License-Identifier: Apache-2.0

//! The original's campaign scenarios as maps: the geyser and extra
//! islands, bridges and structures of a `.fort` file's world table, and
//! its players' fortresses seated round them on islands of our own
//! making, since the file holds neither a fortress's shape nor its place
//! (see `islefall_data::fort`). The mission text supplies start money and
//! each computer player's technologies.

use std::collections::{BTreeMap, BTreeSet};

use islefall_data::fort::{self, Fort, Item};
use islefall_data::mission::Mission;

use crate::config::Config;
use crate::generate::{Rng, blob, footprint, seat};
use crate::grid::Cell;
use crate::map::{BridgeDef, IslandDef, MapDef, OpponentDef, PlacementDef, UnitDef};

/// What the conversion could not place, for the log.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Report {
    pub unknown_codes: BTreeMap<u8, usize>,
    pub notes: Vec<String>,
}

fn code_key(code: u8) -> String {
    format!("{code:02x}")
}

/// Convert a scenario. `foot` gives a type's footprint for shaping the
/// fortress islands round their buildings.
pub fn fort_to_map(
    fortfile: &Fort,
    mission: Option<&Mission>,
    cfg: &Config,
    name: &str,
    foot: &dyn Fn(&str) -> (i32, i32),
) -> (MapDef, Report) {
    let fc = &cfg.fort;
    let mut report = Report::default();
    let mut map = MapDef {
        name: mission
            .and_then(|m| m.get("title"))
            .unwrap_or(name)
            .to_string(),
        start_power: mission
            .and_then(|m| m.int("mystartmoney"))
            .map(|p| p as i32)
            .unwrap_or(fc.start_power),
        camera: [0, 0],
        ..MapDef::default()
    };

    // Who sits where: the seat the file was saved from is the player, or the
    // one numbered 1 where no Temple says so; the others become opponents in
    // file order. A fortress of nothing but a High Priest is a seat nobody
    // took, and must not pass for the player whose number its place suggests.
    let mut seats: BTreeMap<usize, u8> = BTreeMap::new(); // fortress index -> file player number
    for (k, f) in fortfile.fortresses.iter().enumerate() {
        let vacant = f
            .items
            .iter()
            .all(|i| fc.units.get(&code_key(i.code)) == Some(&fc.priest));
        if vacant {
            continue;
        }
        let number = f
            .items
            .iter()
            .filter(|i| i.code == fort::CODE_TEMPLE || fort::CODE_ALTARS.contains(&i.code))
            .find_map(Item::owner)
            .unwrap_or(k as u8 + 1);
        seats.insert(k, number);
    }
    let marked = |k: &usize| {
        let f = &fortfile.fortresses[*k];
        f.items.iter().any(Item::is_local_temple)
    };
    let local = seats
        .keys()
        .copied()
        .find(marked)
        .or_else(|| seats.iter().find(|(_, n)| **n == 1).map(|(&k, _)| k))
        .or_else(|| seats.keys().next().copied());
    let mut ours: BTreeMap<u8, u8> = BTreeMap::new();
    let mut order: Vec<usize> = local.into_iter().collect();
    order.extend(seats.keys().copied().filter(|&k| Some(k) != local));
    for (our, k) in order.iter().enumerate() {
        ours.insert(seats[k], our as u8);
    }
    let owner_of = |item: &Item| {
        item.owner()
            .and_then(|p| ours.get(&p).copied())
            .unwrap_or(0)
    };

    // Islands of the world table, by flood fill over the ground cells.
    let mut ground: BTreeMap<Cell, u8> = BTreeMap::new();
    for (x, y, theme) in fortfile.ground() {
        ground.insert(Cell::new(x, y), theme);
    }
    let mut unvisited: BTreeSet<Cell> = ground.keys().copied().collect();
    let mut island_of: BTreeMap<Cell, usize> = BTreeMap::new();
    while let Some(&start) = unvisited.iter().next() {
        let mut cells = Vec::new();
        let mut stack = vec![start];
        while let Some(c) = stack.pop() {
            if !unvisited.remove(&c) {
                continue;
            }
            cells.push(c);
            stack.extend(
                [
                    c.offset(1, 0),
                    c.offset(-1, 0),
                    c.offset(0, 1),
                    c.offset(0, -1),
                ]
                .into_iter()
                .filter(|n| unvisited.contains(n)),
            );
        }
        let theme_byte = ground[&start] as usize;
        let theme = fc
            .ground_themes
            .get(theme_byte)
            .cloned()
            .unwrap_or_else(|| "sun".to_string());
        let (x0, y0) = (
            cells.iter().map(|c| c.x).min().unwrap_or(0),
            cells.iter().map(|c| c.y).min().unwrap_or(0),
        );
        let (x1, y1) = (
            cells.iter().map(|c| c.x).max().unwrap_or(0),
            cells.iter().map(|c| c.y).max().unwrap_or(0),
        );
        let index = map.islands.len();
        for c in &cells {
            island_of.insert(*c, index);
        }
        map.islands.push(IslandDef {
            owner: None,
            theme,
            origin: [x0, y0],
            size: [x1 - x0 + 1, y1 - y0 + 1],
            remove: Vec::new(),
            cells: cells.iter().map(|c| [c.x, c.y]).collect(),
        });
    }

    // Everything else in the world table.
    let mut bridges: BTreeMap<u8, Vec<[i32; 2]>> = BTreeMap::new();
    // Breaking Through! has the player's Temple on a bridge in mid-sky,
    // where none can stand: such a one goes to its owner's fortress.
    let mut homeless: BTreeSet<u8> = BTreeSet::new();
    for item in &fortfile.items {
        let at = Cell::new(item.x, item.y);
        match item.code {
            fort::CODE_TEMPLE
                if !ground.contains_key(&at)
                    && item.owner().is_some_and(|n| ours.contains_key(&n)) =>
            {
                homeless.insert(owner_of(item));
            }
            fort::CODE_GROUND => {}
            c if fort::CODE_BRIDGES.contains(&c) => bridges
                .entry(fc.bridge_owner)
                .or_default()
                .push([item.x, item.y]),
            fort::CODE_GEYSER => map.structures.push(PlacementDef {
                owner: 0,
                kind: fc.geyser.clone(),
                at: [item.x, item.y],
                spell: None,
                frame: None,
                health: None,
            }),
            _ => {
                let island = island_of.get(&at).copied();
                place_item(item, at, owner_of(item), fc, &mut map, &mut report, island);
            }
        }
    }
    for (owner, cells) in bridges {
        map.bridges.push(BridgeDef { owner, cells });
    }

    // Fortresses round a ring about the world table.
    let world = Cell::new(cfg.generate.world[0], cfg.generate.world[1]);
    let (centre, radius) = match fortfile.bounds() {
        Some((x0, y0, x1, y1)) => {
            let half =
                ((((x1 - x0) as f32).powi(2) + ((y1 - y0) as f32).powi(2)).sqrt() / 2.0) as i32;
            (
                Cell::new((x0 + x1) / 2, (y0 + y1) / 2),
                half + fc.ring_margin,
            )
        }
        None => (Cell::new(world.x / 2, world.y / 2), fc.ring_margin),
    };
    let mut rng = Rng::new(fortfile.items.len() as u64 * 131 + fortfile.fortresses.len() as u64);
    let n = order.len();
    for (our, &k) in order.iter().enumerate() {
        let f = &fortfile.fortresses[k];
        let (cw, ch) = f.canvas_size();
        let s = seat(centre, radius, our, n);
        let origin = Cell::new(
            (s.x - cw / 2).clamp(0, (world.x - cw).max(0)),
            (s.y - ch / 2).clamp(0, (world.y - ch).max(0)),
        );
        let number = seats[&k];
        // Tutorials and scripted battles can switch the computer player off
        // and take its Temple away while leaving its buildings in place.
        let ai_off = our > 0 && mission.and_then(|m| m.ai_int(number as usize, "off")) == Some(1);
        let no_temple =
            our > 0 && mission.and_then(|m| m.ai_int(number as usize, "notemple")) == Some(1);
        let techs = if our == 0 {
            mission.map(|m| m.techs("mytech")).unwrap_or_default()
        } else {
            mission
                .map(|m| m.ai_techs(number as usize))
                .unwrap_or_default()
        };
        let theme = f
            .items
            .iter()
            .find(|i| fort::CODE_ALTARS.contains(&i.code))
            .and_then(|a| fc.altar_themes.get(&code_key(a.code)).cloned())
            .filter(|t| !t.is_empty())
            .unwrap_or_else(|| {
                if techs.iter().any(|t| t.starts_with("wind"))
                    && !techs
                        .iter()
                        .any(|t| t.starts_with("sun") && !t.ends_with("walker"))
                {
                    "wind".to_string()
                } else if our == 0 {
                    fc.human_theme.clone()
                } else {
                    "sun".to_string()
                }
            });
        let temple_kind = fc
            .temples
            .get(&theme)
            .cloned()
            .unwrap_or_else(|| fc.temples.values().next().cloned().unwrap_or_default());
        // Buildings first, so the island can be shaped round them.
        let mut keep = Vec::new();
        let mut placements = Vec::new();
        let mut units = Vec::new();
        for item in &f.items {
            let at = Cell::new(item.x, item.y);
            let kind = if item.code == fort::CODE_TEMPLE {
                (!no_temple).then(|| temple_kind.clone())
            } else if fort::CODE_ALTARS.contains(&item.code) {
                Some(fc.altar.clone())
            } else if let Some(u) = fc.units.get(&code_key(item.code)) {
                units.push((u.clone(), at));
                keep.push(at);
                None
            } else {
                match fc.codes.get(&code_key(item.code)) {
                    Some(k) if k.is_empty() => None,
                    Some(k) => Some(k.clone()),
                    None => {
                        *report.unknown_codes.entry(item.code).or_default() += 1;
                        None
                    }
                }
            };
            if let Some(kind) = kind {
                keep.extend(footprint(at, foot(&kind)));
                placements.push((kind, at));
            }
        }
        if homeless.contains(&(our as u8)) && !no_temple {
            let taken: BTreeSet<Cell> = keep.iter().copied().collect();
            let (w, h) = foot(&temple_kind);
            let middle = Cell::new((cw + w) / 2, (ch + h) / 2);
            let spot = (h..ch - 1)
                .flat_map(|y| (w..cw - 1).map(move |x| Cell::new(x, y)))
                .filter(|&at| footprint(at, (w, h)).iter().all(|c| !taken.contains(c)))
                .min_by_key(|at| ((at.x - middle.x).abs() + (at.y - middle.y).abs(), *at));
            match spot {
                Some(at) => {
                    keep.extend(footprint(at, (w, h)));
                    placements.push((temple_kind.clone(), at));
                }
                None => report
                    .notes
                    .push(format!("no room at home for the Temple of seat {number}")),
            }
        }
        let island = blob(&mut rng, cw, ch, cfg.generate.fill, &keep);
        map.islands.push(IslandDef {
            owner: Some(our as u8),
            theme: theme.clone(),
            origin: [origin.x, origin.y],
            size: [cw, ch],
            remove: Vec::new(),
            cells: island
                .cells()
                .map(|c| [c.x + origin.x, c.y + origin.y])
                .collect(),
        });
        for (kind, at) in placements {
            map.structures.push(PlacementDef {
                owner: our as u8,
                kind,
                at: [at.x + origin.x, at.y + origin.y],
                spell: None,
                frame: None,
                health: None,
            });
        }
        for (kind, at) in units {
            map.units.push(UnitDef {
                owner: our as u8,
                kind,
                at: [at.x + origin.x, at.y + origin.y],
                move_to: None,
                harvest: None,
            });
        }
        if our == 0 {
            map.camera = [origin.x + cw / 2, origin.y + ch / 2];
            map.player_tech = techs;
            map.player_production = mission.map(|m| m.techs("myprod")).unwrap_or_default();
        } else if !ai_off {
            let shooter = techs
                .iter()
                .find(|t| t.ends_with("cannon") || t.ends_with("archer"))
                .cloned();
            let generator = techs.iter().find(|t| t.ends_with("battery")).cloned();
            let power = mission
                .and_then(|m| m.ai_int(number as usize, "startmoney"))
                .map(|p| p as i32)
                .or(Some(fc.ai_power));
            let move_seconds = mission
                .and_then(|m| m.ai_int(number as usize, "timebetweenmoves"))
                .map(|s| s as f64);
            let enemy = mission
                .and_then(|m| m.ai_int(number as usize, "enemy"))
                .and_then(|n| ours.get(&(n as u8)).copied());
            let count = |key: &str| {
                mission
                    .and_then(|m| m.ai_int(number as usize, key))
                    .map(|v| v.clamp(0, u32::MAX as i64) as u32)
            };
            let disabled_abilities = mission
                .map(|m| m.ai_disabled_abilities(number as usize))
                .unwrap_or_default();
            map.opponents.push(OpponentDef {
                owner: our as u8,
                target: None,
                shooter,
                generator,
                knowledge: Vec::new(),
                tech: techs,
                power,
                move_seconds,
                enemy,
                collectors: count("collectors"),
                settles: fc.opponents_settle,
                geyser_attachments: count("geyserattachments"),
                recharge_rate: count("moneyrechargerate"),
                bridge_draw_rate: count("bridgedrawrate").map(|r| r.max(1)),
                disabled_abilities,
            });
        }
        map.numbers.insert(our as u8, number);
        if let Some(name) = mission.and_then(|m| {
            m.get(&format!("ai{number}name"))
                .or_else(|| if our > 0 { m.get("ainame") } else { None })
        }) {
            map.names.insert(our as u8, name.to_string());
        }
        if let Some(colour) = mission.and_then(|m| {
            m.get(&format!("ai{number}color"))
                .or_else(|| if our > 0 { m.get("aicolor") } else { None })
        }) {
            map.colours.insert(our as u8, colour.to_ascii_lowercase());
        }
    }
    // Alliances: `aiNAllyList` names the numbers N is allied with, and
    // `aiAllyList` those every opponent is.
    if let Some(m) = mission {
        for (&number, &owner) in &ours {
            let mut list = m.numbers(&format!("ai{number}allylist"));
            if owner > 0 {
                list.extend(m.numbers("aiallylist"));
            }
            for n in list {
                if let Some(&other) = ours.get(&n) {
                    if other != owner
                        && !map.allies.contains(&[other, owner])
                        && !map.allies.contains(&[owner, other])
                    {
                        map.allies.push([owner, other]);
                    }
                }
            }
        }
        // Tutorial Two's header denies salvage while its lesson asks for it.
        // The lesson the player reads wins.
        map.deny_salvage = m.int("denysalvage") == Some(1) && !m.asks_to_salvage();
        map.deny_ascend = m.int("denyascend") == Some(1);
        map.any_capture = m.int("allowanycapture") == Some(1);
        map.more_geysers = m.int("moregeysers") == Some(1);
        map.tech_allowed = m.tech_allowed();
        if let Some((x, y)) = m.view_spot() {
            map.camera = [x, y];
        }
    }
    if map.camera == [0, 0] {
        map.camera = [centre.x, centre.y];
    }
    if map.numbers.is_empty() {
        map.numbers.insert(0, 1);
    }
    report.notes.push(format!(
        "{} islands from the world table, {} fortresses seated {} cells round {:?}",
        map.islands.len() - n,
        n,
        radius,
        centre
    ));
    (map, report)
}

/// A world-table structure or unit; an island it stands on becomes its owner's.
fn place_item(
    item: &Item,
    at: Cell,
    owner: u8,
    fc: &crate::config::FortRules,
    map: &mut MapDef,
    report: &mut Report,
    island: Option<usize>,
) {
    let key = code_key(item.code);
    if let Some(u) = fc.units.get(&key) {
        map.units.push(UnitDef {
            owner,
            kind: u.clone(),
            at: [at.x, at.y],
            move_to: None,
            harvest: None,
        });
        return;
    }
    let kind = if item.code == fort::CODE_TEMPLE {
        fc.temples.values().next().cloned().unwrap_or_default()
    } else if fort::CODE_ALTARS.contains(&item.code) {
        fc.altar.clone()
    } else {
        match fc.codes.get(&key) {
            Some(k) if k.is_empty() => return,
            Some(k) => k.clone(),
            None => {
                *report.unknown_codes.entry(item.code).or_default() += 1;
                return;
            }
        }
    };
    if let (Some(i), Some(_)) = (island, item.owner()) {
        map.islands[i].owner = Some(owner);
    }
    map.structures.push(PlacementDef {
        owner,
        kind,
        at: [at.x, at.y],
        spell: None,
        frame: None,
        health: None,
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use islefall_data::fort::{CODE_GEYSER, CODE_GROUND, CODE_PRIEST, CODE_TEMPLE, encode};

    #[test]
    fn converts_a_scenario_into_islands_fortresses_and_opponents() {
        let cfg = Config::parse(include_str!("../../../data/rules.toml")).unwrap();
        let mut table = vec![Vec::new(); 256];
        for c in 0..3u8 {
            for r in 0..3u8 {
                table[100].push((c << 4 | r, CODE_GROUND, vec![0]));
            }
        }
        table[100].push((0x22, CODE_GEYSER, vec![0]));
        table[100].push((0x55, 0xfd, vec![0x29]));
        // Seat 2 is the file's own player, seat 1 an opponent with a Disc Thrower.
        let mine = vec![
            vec![(0x7d, 0x7b, vec![2, 1, 0x85, 0])],
            vec![
                (0x41, CODE_TEMPLE, vec![0x81, 2, 0]),
                (0x40, CODE_PRIEST, vec![2]),
            ],
        ];
        let theirs = vec![
            vec![(0x7d, 0x7c, vec![1, 1, 0x85, 0]), (0x33, 0x47, vec![1])],
            vec![
                (0x41, CODE_TEMPLE, vec![1, 1, 0]),
                (0x40, CODE_PRIEST, vec![1]),
            ],
        ];
        let f = Fort::parse(&encode(14, "Player", &table, &[theirs, mine])).unwrap();
        let mission = Mission::parse(
            "[Header]\nmyStartMoney = 2000\nmyTech = \"sunArcher\"\nai1Tech = \"rainCannon;rainBattery\"\nai1StartMoney = 500\nai1color=LightBlue\nmoreGeysers = 1\ntitle = \"Test\"\n",
        );
        let foot = |k: &str| {
            if k == "dais" {
                (7, 7)
            } else if k.ends_with("vortex") {
                (8, 6)
            } else {
                (3, 3)
            }
        };
        let (m, report) = fort_to_map(&f, Some(&mission), &cfg, "test", &foot);
        assert_eq!(m.name, "Test");
        assert_eq!(m.start_power, 2000);
        assert_eq!(m.islands.len(), 3, "a geyser island and two fortresses");
        assert!(m.more_geysers);
        assert_eq!(
            m.colours,
            BTreeMap::from([(1, "lightblue".to_string())]),
            "the opponent's seat has its colour"
        );
        assert_eq!(m.islands[0].cells.len(), 9);
        assert!(
            m.structures
                .iter()
                .any(|s| s.kind == cfg.fort.geyser && s.at == [66, 98])
        );
        assert_eq!(m.bridges.len(), 1);
        let mine_island = m.islands.iter().find(|i| i.owner == Some(0)).unwrap();
        let theirs_island = m.islands.iter().find(|i| i.owner == Some(1)).unwrap();
        assert_eq!(
            mine_island.theme, "wind",
            "the seat's temple (0x81) is a Wind Temple"
        );
        assert_eq!(
            theirs_island.theme, "rain",
            "altar code 7c marks the Rain faction"
        );
        assert!(m.units.iter().filter(|u| u.kind == "priest").count() == 2);
        assert_eq!(m.opponents.len(), 1);
        let op = &m.opponents[0];
        assert_eq!(
            (
                op.owner,
                op.shooter.as_deref(),
                op.generator.as_deref(),
                op.power
            ),
            (1, Some("raincannon"), Some("rainbattery"), Some(500))
        );
        assert!(
            m.structures
                .iter()
                .any(|s| s.kind == "sunarcher" && s.owner == 1)
        );
        assert!(
            report.unknown_codes.is_empty(),
            "{:?}",
            report.unknown_codes
        );
        // Every fortress building stands on its island.
        for s in m.structures.iter().filter(|s| s.kind != cfg.fort.geyser) {
            let island = m.islands.iter().find(|i| i.owner == Some(s.owner)).unwrap();
            assert!(
                island.cells.contains(&s.at),
                "{} at {:?} is on land",
                s.kind,
                s.at
            );
        }
    }

    fn two_seat_fort() -> Fort {
        let table = vec![Vec::new(); 256];
        let mine = vec![
            vec![(0x7d, 0x7b, vec![2, 1, 0x85, 0])],
            vec![
                (0x41, CODE_TEMPLE, vec![0x81, 2, 0]),
                (0x40, CODE_PRIEST, vec![2]),
            ],
        ];
        let theirs = vec![
            vec![(0x7d, 0x7c, vec![1, 1, 0x85, 0])],
            vec![
                (0x41, CODE_TEMPLE, vec![1, 1, 0]),
                (0x40, CODE_PRIEST, vec![1]),
            ],
        ];
        Fort::parse(&encode(14, "Player", &table, &[theirs, mine])).unwrap()
    }

    #[test]
    fn without_a_marked_temple_the_player_is_number_one() {
        let cfg = Config::parse(include_str!("../../../data/rules.toml")).unwrap();
        // As in Breaking Through: the enemy first, the player without a Temple.
        let theirs = vec![vec![
            (0x7d, 0x7b, vec![2, 1, 0x85, 0]),
            (0x18, CODE_TEMPLE, vec![2, 2, 0]),
        ]];
        let mine = vec![vec![(0x7d, 0x7c, vec![1, 1, 0x85, 0])]];
        let f = Fort::parse(&encode(12, "Fred", &[], &[theirs, mine])).unwrap();
        let mission = Mission::parse("[Header]\nai2Name = \"Prince\"\n");
        let (m, _) = fort_to_map(&f, Some(&mission), &cfg, "test", &|_| (3, 3));
        assert_eq!(m.numbers, BTreeMap::from([(0, 1), (1, 2)]));
        assert_eq!(m.names.get(&1).map(String::as_str), Some("Prince"));
        assert_eq!(m.opponents.len(), 1);
        assert!(m.opponents[0].settles, "[fort].opponents_settle");
    }

    #[test]
    fn a_temple_in_mid_sky_goes_to_its_owners_fortress() {
        let cfg = Config::parse(include_str!("../../../data/rules.toml")).unwrap();
        let mut table = vec![Vec::new(); 256];
        table[100].push((0x55, 0xfe, vec![0x20]));
        table[100].push((0x55, CODE_TEMPLE, vec![0x81, 1, 0]));
        let mine = vec![vec![(0x9a, 0x7c, vec![1, 1, 0x85, 0])]; 1];
        let f = Fort::parse(&encode(12, "Fred", &table, &[mine])).unwrap();
        let foot = |k: &str| if k == "dais" { (7, 7) } else { (8, 6) };
        let (m, _) = fort_to_map(&f, None, &cfg, "test", &foot);
        let temple = m
            .structures
            .iter()
            .find(|s| s.kind == "rainvortex")
            .expect("the player has a Temple");
        let altar = m.structures.iter().find(|s| s.kind == "dais").unwrap();
        let home = m.islands.iter().find(|i| i.owner == Some(0)).unwrap();
        let cells = |s: &PlacementDef| -> BTreeSet<Cell> {
            footprint(Cell::new(s.at[0], s.at[1]), foot(&s.kind))
                .into_iter()
                .collect()
        };
        assert!(
            cells(temple)
                .iter()
                .all(|c| home.cells.contains(&[c.x, c.y]))
        );
        assert!(
            cells(temple).is_disjoint(&cells(altar)),
            "clear of the Altar"
        );
    }

    #[test]
    fn a_seat_nobody_took_neither_plays_nor_takes_anothers_number() {
        let cfg = Config::parse(include_str!("../../../data/rules.toml")).unwrap();
        // As in Enemy Territory: a lone priest in second place, and the real
        // number 2 after it.
        let seat = |n: u8, top: u8| {
            vec![vec![
                (0x7d, 0x7b, vec![n, 1, 0x85, 0]),
                (0x18, CODE_TEMPLE, vec![top | n, n, 0]),
            ]]
        };
        let vacant = vec![vec![(0x7b, CODE_PRIEST, vec![1])]];
        let f = Fort::parse(&encode(
            14,
            "Player",
            &[],
            &[seat(3, 0), vacant, seat(1, 0x80), seat(2, 0)],
        ))
        .unwrap();
        let mission = Mission::parse("[Header]\nai3AllyList = \"2\"\n");
        let (m, _) = fort_to_map(&f, Some(&mission), &cfg, "test", &|_| (3, 3));
        assert_eq!(m.numbers, BTreeMap::from([(0, 1), (1, 3), (2, 2)]));
        assert_eq!(m.opponents.len(), 2);
        assert_eq!(m.allies, vec![[1, 2]]);
    }

    #[test]
    fn a_missions_opponent_habits_reach_the_map() {
        let cfg = Config::parse(include_str!("../../../data/rules.toml")).unwrap();
        let f = two_seat_fort();
        let mission = Mission::parse(
            "[Header]\nmyProd = \"sunArcher\"\nai1Collectors = 2\nai1GeyserAttachments = 3\nai1MoneyRechargeRate = 8 // One sun cannon per minute\nai1BridgeDrawRate = 4\nai1Ability = \"!COLLECT_STORM_POWER;!CAPTURE_ENEMY_PRIEST\"\nai1NoTemple = 1\ntitle = \"Habits\"\n",
        );
        let foot = |k: &str| {
            if k == "dais" {
                (7, 7)
            } else if k.ends_with("vortex") {
                (8, 6)
            } else {
                (3, 3)
            }
        };
        let (m, _) = fort_to_map(&f, Some(&mission), &cfg, "test", &foot);
        assert_eq!(m.player_production, vec!["sunarcher".to_string()]);
        let op = &m.opponents[0];
        assert_eq!(op.collectors, Some(2));
        assert_eq!(op.geyser_attachments, Some(3));
        assert_eq!(op.recharge_rate, Some(8));
        assert_eq!(op.bridge_draw_rate, Some(4));
        assert!(
            op.disabled_abilities.contains("COLLECT_STORM_POWER")
                && op.disabled_abilities.contains("CAPTURE_ENEMY_PRIEST"),
            "{:?}",
            op.disabled_abilities
        );
        assert!(
            !m.structures
                .iter()
                .any(|s| s.owner == 1 && cfg.fort.temples.values().any(|t| t == &s.kind)),
            "aiNoTemple takes the opponent's Temple away"
        );
    }

    #[test]
    fn a_mission_can_switch_an_opponent_off() {
        let cfg = Config::parse(include_str!("../../../data/rules.toml")).unwrap();
        let f = two_seat_fort();
        let mission = Mission::parse("[Header]\nai1Off = 1\ntitle = \"No opponent\"\n");
        let foot = |k: &str| {
            if k == "dais" {
                (7, 7)
            } else if k.ends_with("vortex") {
                (8, 6)
            } else {
                (3, 3)
            }
        };
        let (m, _) = fort_to_map(&f, Some(&mission), &cfg, "test", &foot);
        assert!(
            m.opponents.is_empty(),
            "aiOff leaves the seat without a computer player"
        );
        assert!(
            m.structures.iter().any(|s| s.owner == 1),
            "its buildings still stand"
        );
    }

    #[test]
    fn a_salvage_lesson_overrides_the_missions_salvage_gate() {
        let cfg = Config::parse(include_str!("../../../data/rules.toml")).unwrap();
        let f = two_seat_fort();
        let foot = |kind: &str| {
            if kind == "dais" {
                (7, 7)
            } else if kind.ends_with("vortex") {
                (8, 6)
            } else {
                (3, 3)
            }
        };
        let lesson = Mission::parse(
            "[Header]\ndenySalvage = 1\ntitle = \"Salvage\"\n[A.]\n<I>The tutorial will continue when you have salvaged anything.</I>\n",
        );
        let (m, _) = fort_to_map(&f, Some(&lesson), &cfg, "test", &foot);
        assert!(
            !m.deny_salvage,
            "the lesson the player reads wins over the header"
        );
        let ordinary = Mission::parse("[Header]\ndenySalvage = 1\n[A.]\nHello\n");
        let (m, _) = fort_to_map(&f, Some(&ordinary), &cfg, "test", &foot);
        assert!(m.deny_salvage, "without such a lesson the gate holds");
    }

    #[test]
    fn the_real_tutorials_switch_their_opponents_off() {
        let Ok(dir) = std::env::var("NETSTORM_DIR") else {
            eprintln!("NETSTORM_DIR not set; skipping real-mission test");
            return;
        };
        let inst = islefall_data::install::Installation::load(dir).expect("load installation");
        let cfg = Config::parse(include_str!("../../../data/rules.toml")).unwrap();
        let foot = |kind: &str| {
            inst.type_def(kind)
                .map(|d| {
                    (
                        d.get_i64("foot_x").unwrap_or(1) as i32,
                        d.get_i64("foot_y").unwrap_or(1) as i32,
                    )
                })
                .unwrap_or((1, 1))
        };
        let load = |stem: &str| {
            let mission =
                Mission::load(&inst.archive, stem).unwrap_or_else(|| panic!("no {stem}.english"));
            let fort_name = mission
                .fort_name(stem, &inst.archive)
                .unwrap_or_else(|| panic!("{stem} names no fort"));
            let index = inst
                .archive
                .find(&format!("{fort_name}.fort"))
                .unwrap_or_else(|| panic!("no {fort_name}.fort"));
            let fort = Fort::parse(&inst.archive.read(index)).unwrap();
            assert_eq!(fort.skipped_chunks, 0, "{fort_name} is read whole");
            fort_to_map(&fort, Some(&mission), &cfg, &fort_name, &foot).0
        };
        let is_temple = |kind: &str| cfg.fort.temples.values().any(|t| t == kind);
        let tutorial2 = load("tutorial2");
        assert!(
            !tutorial2.deny_salvage,
            "Tutorial Two asks the player to salvage, so its lesson lifts the gate"
        );
        let tutorial3 = load("tutorial3");
        assert!(tutorial3.opponents.is_empty(), "tutorial3 has aiOff");
        assert!(
            !tutorial3
                .structures
                .iter()
                .any(|s| s.owner == 1 && is_temple(&s.kind)),
            "tutorial3 has aiNoTemple"
        );
        assert_eq!(
            tutorial3.player_production,
            vec!["sunarcher".to_string()],
            "tutorial3 has myProd"
        );
        let tutorial5 = load("tutorial5");
        assert!(tutorial5.opponents.is_empty(), "tutorial5 has aiOff");
        assert!(
            tutorial5
                .structures
                .iter()
                .any(|s| s.owner == 1 && is_temple(&s.kind)),
            "tutorial5 has no aiNoTemple, so its Temple stays"
        );
        for stem in ["breakingthrough", "runforit"] {
            let m = load(stem);
            assert_eq!(m.opponents.len(), 1, "{stem} has its enemy");
            for owner in 0..2 {
                let temples = m.structures.iter().filter(|s| is_temple(&s.kind));
                assert_eq!(temples.filter(|s| s.owner == owner).count(), 1, "{stem}");
            }
        }
        let enemy_territory = load("enemyterritory");
        assert_eq!(enemy_territory.opponents.len(), 3, "and no vacant seats");
        assert!(
            enemy_territory
                .opponents
                .iter()
                .any(|o| o.recharge_rate == Some(8)),
            "the line's trailing comment is not part of aiMoneyRechargeRate"
        );
        // Every campaign mission the normal chapters name must still convert.
        for chapter in islefall_data::campaign::chapters(&inst.archive, Default::default()) {
            for entry in chapter.missions {
                let _ = load(&entry.mission);
            }
        }
    }
}
