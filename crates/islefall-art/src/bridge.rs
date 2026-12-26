// SPDX-FileCopyrightText: 2026 Peter Lemenkov <lemenkov@gmail.com>
// SPDX-License-Identifier: Apache-2.0

//! Bridges: a cell of boarded deck with a stone rail along every side
//! that leads nowhere, a girder showing under its lower edge, and a
//! broken end where only one side is joined.

use noise::{NoiseFn, Perlin};

use crate::{Picture, shade};

/// The sides a cell of bridge is joined on, as bits.
pub const NORTH: u8 = 1;
pub const EAST: u8 = 2;
pub const SOUTH: u8 = 4;
pub const WEST: u8 = 8;

/// How the deck is made. Lengths are source pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Deck {
    /// The boards, from the darkest colour to the lightest.
    pub ramp: Vec<[u8; 3]>,
    /// The rail, lit and shaded.
    pub rail: [u8; 3],
    pub rail_dark: [u8; 3],
    /// The girder, the cracks and the broken edge.
    pub girder: [u8; 3],
    /// Width of a board.
    pub board: u32,
    /// How much single pixels differ from their neighbours.
    pub grain: f64,
    /// Rows of girder under the deck.
    pub skirt: u32,
    /// Rows of sky over an upper rail, and how far the lower rail hangs
    /// below the cell.
    pub inset: u32,
    pub drop: u32,
    /// The cell.
    pub width: u32,
    pub height: u32,
}

impl Default for Deck {
    fn default() -> Deck {
        Deck {
            ramp: vec![
                [142, 98, 53],
                [156, 107, 60],
                [162, 123, 70],
                [185, 123, 71],
                [202, 137, 89],
            ],
            rail: [82, 90, 99],
            rail_dark: [41, 28, 31],
            girder: [45, 25, 19],
            board: 4,
            grain: 0.35,
            skirt: 6,
            inset: 2,
            drop: 1,
            width: 16,
            height: 11,
        }
    }
}

fn hash(a: u32, b: u32) -> u32 {
    let mut h = a.wrapping_mul(0x9E37_79B1) ^ b.wrapping_mul(0x85EB_CA6B);
    h ^= h >> 15;
    h = h.wrapping_mul(0x2C1B_3C6D);
    h ^ (h >> 12)
}

impl Deck {
    fn boards(&self, x: u32, y: u32, across: bool, seed: u32, grain: &Perlin) -> [u8; 3] {
        // Boards lie across the way one walks.
        let along = if across { x } else { y };
        let board = along / self.board.max(1);
        let tone = (hash(seed, board) % 100) as f64 / 100.0;
        let seam = along % self.board.max(1) == self.board.max(1) - 1;
        let b = 0.5
            + 0.25 * (tone - 0.5)
            + self.grain * grain.get([x as f64 / 1.7 + 0.31, y as f64 / 1.7 + 0.17])
            - if seam { 0.28 } else { 0.0 };
        shade(&self.ramp, b, x, y)
    }

    /// How far the deck of a broken end reaches from its joined side, for
    /// each pixel across it: a ragged line past the middle of the cell.
    fn broken(&self, length: u32, across: u32, seed: u32) -> u32 {
        let tooth = hash(seed ^ 0xB0A7, across / 3) % 100;
        let share = 0.5 + 0.4 * tooth as f64 / 100.0;
        ((length as f64 * share) as u32 + across % 2).min(length)
    }

    /// The first row of the deck and the row after its last. Seen from
    /// above and in front, a bridge lies a little low in its cells: sky
    /// shows over an upper rail and the lower rail hangs below the cell.
    /// A deck joined to the north starts at the cell's edge, over the last
    /// rows of the one above it.
    fn rows(&self, mask: u8) -> (u32, u32) {
        let h = self.height.max(6);
        let top = if mask & NORTH != 0 {
            0
        } else {
            self.inset.min(h / 2)
        };
        (top, h + self.drop)
    }

    /// One cell, joined on the sides in `mask`: `width` wide, and `drop`
    /// and `skirt` rows taller than the cell for what hangs below it.
    pub fn tile(&self, mask: u8, cracked: bool, seed: u32) -> Picture {
        let w = self.width.max(6);
        let (top, foot) = self.rows(mask);
        let mut pic = Picture::new(w, foot + self.skirt);
        let grain = Perlin::new(seed);
        let joined = |side: u8| mask & side != 0;
        let across = joined(EAST) || joined(WEST);
        let end = mask.count_ones() == 1;
        let decked = |x: u32, y: u32| {
            if y < top || y >= foot {
                return false;
            }
            if !end {
                return true;
            }
            match mask {
                NORTH => y - top < self.broken(foot - top, x, seed),
                SOUTH => foot - 1 - y < self.broken(foot - top, x, seed),
                WEST => x < self.broken(w, y, seed),
                _ => w - 1 - x < self.broken(w, y, seed),
            }
        };
        // A cell joined on every side but by nothing (mask 0) is a full deck.
        let closed = |side: u8| !joined(side) && mask != 0 && !end;
        let flank = |side: u8| {
            closed(side)
                || end
                    && match mask {
                        NORTH | SOUTH => side == EAST || side == WEST,
                        _ => side == NORTH || side == SOUTH,
                    }
        };
        for y in top..foot {
            for x in 0..w {
                if !decked(x, y) {
                    continue;
                }
                // How far in from the nearest railed side.
                let mut rail = u32::MAX;
                for (side, d) in [
                    (NORTH, y - top),
                    (WEST, x),
                    (EAST, w - 1 - x),
                    (SOUTH, foot - 1 - y),
                ] {
                    if flank(side) {
                        rail = rail.min(d);
                    }
                }
                // Where two joined sides meet, the neighbours' rails end in
                // a post: as deep as the sky over the upper rail beside it.
                let corner = !end
                    && (x < 2 && joined(WEST) || x + 2 >= w && joined(EAST))
                    && (joined(NORTH) && y <= self.inset || joined(SOUTH) && y + 1 == foot);
                let ragged = end
                    && [(-1i32, 0i32), (1, 0), (0, -1), (0, 1)]
                        .iter()
                        .any(|(dx, dy)| {
                            let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                            nx >= 0
                                && ny >= top as i32
                                && nx < w as i32
                                && ny < foot as i32
                                && !decked(nx as u32, ny as u32)
                        });
                let colour = if ragged {
                    self.girder
                } else if rail == 0 || corner && (x == 0 || x + 1 == w) {
                    self.rail
                } else if rail == 1 || corner {
                    self.rail_dark
                } else {
                    self.boards(x, y, across, seed, &grain)
                };
                pic.put(x, y, colour);
            }
        }
        if cracked {
            self.cracks(&mut pic, foot, seed);
        }
        self.girders(&mut pic, foot, across && !joined(SOUTH));
        pic
    }

    /// Two or three cracks wandering over the boards.
    fn cracks(&self, pic: &mut Picture, h: u32, seed: u32) {
        let w = pic.width;
        for k in 0..3 {
            let mut x = 3 + (hash(seed, 900 + k) % (w - 6).max(1)) as i32;
            let mut y = 2 + (hash(seed, 920 + k) % (h - 4).max(1)) as i32;
            let step = if hash(seed, 940 + k) % 2 == 0 { 1 } else { -1 };
            for n in 0..7 {
                let inside = x > 1 && y > 1 && x < w as i32 - 2 && y < h as i32 - 2;
                if inside && pic.alpha(x as u32, y as u32) > 0 {
                    pic.put(x as u32, y as u32, self.girder);
                }
                let turn = hash(seed, 1000 + 20 * k + n) % 3;
                x += if turn == 0 { 0 } else { step };
                y += if turn == 1 { 0 } else { 1 };
            }
        }
    }

    /// The girder under the deck's lower edge: an arch with a pale lip
    /// where the bridge runs sideways, a beam with a stub otherwise.
    fn girders(&self, pic: &mut Picture, h: u32, arch: bool) {
        let w = pic.width;
        for x in 0..w {
            let Some(low) = (0..h).rev().find(|&y| pic.alpha(x, y) > 0) else {
                continue;
            };
            let u = (x as f64 + 0.5 - w as f64 / 2.0).abs() / (w as f64 / 2.0);
            let deep = if arch {
                (self.skirt as f64 * (0.6 + 0.4 * u * u)).round() as u32
            } else if u < 0.2 {
                self.skirt.min(5)
            } else {
                self.skirt.min(3)
            };
            for d in 1..=deep {
                let colour = if arch && d == deep {
                    self.rail
                } else if d == 1 {
                    self.rail_dark
                } else {
                    self.girder
                };
                pic.put(x, low + d, colour);
            }
        }
    }

    /// The boards a bridge lays on the shore: a rounded tongue on the cell
    /// of land that lies on `side` of the bridge.
    pub fn landing(&self, side: u8, seed: u32) -> Picture {
        let (w, h) = (self.width.max(6), self.height.max(6));
        // Beside a bridge the tongue lies as low as its deck.
        let (top, foot) = match side {
            EAST | WEST => self.rows(side),
            _ => (0, h),
        };
        let mut pic = Picture::new(w, foot);
        let grain = Perlin::new(seed);
        for y in top..foot {
            for x in 0..w {
                let (xf, yf) = (x as f64 + 0.5, (y - top) as f64 + 0.5);
                let (wf, hf) = (w as f64, (foot - top) as f64);
                let (off, reach, lateral) = match side {
                    NORTH => (hf - yf, hf * 0.55, (xf / wf - 0.5) * 2.0),
                    SOUTH => (yf, hf * 0.55, (xf / wf - 0.5) * 2.0),
                    EAST => (xf, wf * 0.55, (yf / hf - 0.5) * 2.0),
                    _ => (wf - xf, wf * 0.55, (yf / hf - 0.5) * 2.0),
                };
                let r = (off / reach).powi(2) + lateral.powi(2);
                if r < 1.0 {
                    let across = side == EAST || side == WEST;
                    let colour = if r > 0.82 {
                        self.rail_dark
                    } else {
                        self.boards(x, y, across, seed, &grain)
                    };
                    pic.put(x, y, colour);
                }
            }
        }
        pic
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(p: &Picture, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * p.width + x) * 4) as usize;
        [p.rgba[i], p.rgba[i + 1], p.rgba[i + 2]]
    }

    #[test]
    fn a_rail_runs_along_every_side_that_is_not_joined() {
        let d = Deck::default();
        for mask in 1..16u8 {
            if mask.count_ones() < 2 {
                continue;
            }
            let p = d.tile(mask, false, 3);
            for (side, x, y) in [(NORTH, 8, 2), (EAST, 15, 5), (SOUTH, 8, 11), (WEST, 0, 5)] {
                assert_eq!(
                    at(&p, x, y) == d.rail,
                    mask & side == 0,
                    "mask {mask} side {side}"
                );
            }
        }
    }

    #[test]
    fn an_end_is_whole_at_its_joined_side_and_broken_at_the_other() {
        let d = Deck::default();
        for seed in 0..20 {
            let p = d.tile(NORTH, false, seed);
            assert!((0..16).all(|x| p.alpha(x, 0) > 0));
            let p = d.tile(WEST, false, seed);
            assert!((2..12).all(|y| p.alpha(0, y) > 0));
            assert!(
                (2..12).any(|y| p.alpha(15, y) == 0),
                "the far side is ragged"
            );
        }
    }

    #[test]
    fn a_bridge_lies_low_in_its_cells_and_joins_the_one_above_without_a_gap() {
        let d = Deck::default();
        let p = d.tile(EAST | WEST, false, 3);
        assert!((0..16).all(|x| p.alpha(x, 1) == 0 && p.alpha(x, 2) > 0));
        assert_eq!(at(&p, 8, 11), d.rail, "the lower rail is under the cell");
        assert!(p.height <= 18, "no deeper than the original's tiles");
        let p = d.tile(NORTH | SOUTH, false, 3);
        assert!((0..12).all(|y| p.alpha(8, y) > 0));
    }

    #[test]
    fn cracks_show_and_the_same_seed_gives_the_same_bridge() {
        let d = Deck::default();
        let all = NORTH | EAST | SOUTH | WEST;
        assert_eq!(d.tile(all, true, 5), d.tile(all, true, 5));
        assert_ne!(d.tile(all, true, 5), d.tile(all, false, 5));
        assert_eq!(d.tile(all, false, 5).height, d.height + d.drop + d.skirt);
    }

    #[test]
    fn a_landing_touches_the_side_the_bridge_is_on() {
        let d = Deck::default();
        // The land lies north of the bridge, so the tongue is at its foot.
        let p = d.landing(NORTH, 1);
        assert!(p.alpha(8, 10) > 0 && p.alpha(8, 0) == 0);
        let p = d.landing(EAST, 1);
        assert!(p.alpha(0, 5) > 0 && p.alpha(15, 5) == 0);
    }
}
