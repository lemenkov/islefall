// SPDX-FileCopyrightText: 2026 Peter Lemenkov <lemenkov@gmail.com>
// SPDX-License-Identifier: Apache-2.0

//! The rim of an island: a belt of bare rock along the whole outline,
//! rounding its corners, with a cliff face where the ground turns away.

use noise::{NoiseFn, Perlin};

use crate::{Picture, shade};

/// How the rim is made. Lengths are source pixels.
#[derive(Clone, Debug, PartialEq)]
pub struct Rim {
    /// The rock, from the darkest colour to the lightest.
    pub ramp: Vec<[u8; 3]>,
    /// Width of the belt, and how far its two edges wander.
    pub width: f64,
    pub wander: f64,
    /// How far the corners are rounded.
    pub round: u32,
    /// Height of the cliff face under a lower edge.
    pub face: u32,
    /// Sky left inside the cells along an upper edge and along the sides;
    /// a lower edge fills its cells, down to the underside.
    pub inset_top: u32,
    pub inset_side: u32,
}

impl Default for Rim {
    fn default() -> Rim {
        Rim {
            ramp: vec![
                [80, 46, 22],
                [103, 53, 23],
                [142, 98, 53],
                [178, 103, 54],
                [185, 123, 71],
                [197, 149, 60],
                [238, 144, 41],
            ],
            width: 6.0,
            wander: 3.0,
            round: 7,
            face: 3,
            inset_top: 2,
            inset_side: 2,
        }
    }
}

impl Rim {
    /// How deep inside the island each pixel lies, about in pixels from
    /// the outline: from the share of the square around it that is land,
    /// which is a half on a straight edge, less at a corner and more in a
    /// bay, so the line it draws rounds both.
    fn depths(&self, w: u32, h: u32, land: &impl Fn(i64, i64) -> bool) -> Vec<f64> {
        let r = self.round.max(1) as i64;
        let (sw, sh) = (w as i64 + 2 * r + 1, h as i64 + 2 * r + 1);
        // Running sums, so that a square costs four look-ups.
        let mut sum = vec![0u32; ((sw + 1) * (sh + 1)) as usize];
        let ix = |x: i64, y: i64| (y * (sw + 1) + x) as usize;
        for y in 0..sh {
            for x in 0..sw {
                sum[ix(x + 1, y + 1)] = sum[ix(x, y + 1)] + sum[ix(x + 1, y)] - sum[ix(x, y)]
                    + u32::from(land(x - r, y - r));
            }
        }
        let side = 2 * r + 1;
        let mut out = Vec::with_capacity((w * h) as usize);
        for y in 0..h as i64 {
            for x in 0..w as i64 {
                let n = sum[ix(x + side, y + side)] + sum[ix(x, y)]
                    - sum[ix(x, y + side)]
                    - sum[ix(x + side, y)];
                let share = n as f64 / (side * side) as f64;
                out.push((share - 0.5) * side as f64);
            }
        }
        out
    }

    /// Lay the rim over a picture of ground covering the land: rock along
    /// the outline, sky outside it.
    pub fn trim(&self, ground: &Picture, seed: u32) -> Picture {
        let (w, h) = (ground.width, ground.height);
        let land = |x: i64, y: i64| x >= 0 && y >= 0 && ground.alpha(x as u32, y as u32) > 0;
        // The island proper keeps clear of its cells' upper and side edges.
        let (top, side) = (self.inset_top as i64, self.inset_side as i64);
        let shore = |x: i64, y: i64| {
            land(x, y) && land(x, y - top) && land(x - side, y) && land(x + side, y)
        };
        let depths = self.depths(w, h, &shore);
        let (outer, inner) = (Perlin::new(seed), Perlin::new(seed.wrapping_add(17)));
        let grain = Perlin::new(seed.wrapping_add(29));
        let depth = |x: u32, y: u32| {
            let p = [x as f64 / 4.3, y as f64 / 3.3];
            depths[(y * w + x) as usize] - self.wander * (0.35 + 0.65 * outer.get(p)).max(0.0)
        };
        let solid = |x: i64, y: i64| shore(x, y) && depth(x as u32, y as u32) > 0.0;
        let mut pic = Picture::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let (xi, yi) = (x as i64, y as i64);
                if !land(xi, yi) {
                    continue;
                }
                let below = (1..=self.face as i64).find(|d| !solid(xi, yi + d));
                if !solid(xi, yi) {
                    // Ground above drops to the island's own lower edge as
                    // a face of rock, so nothing gapes over the underside.
                    let above = (1..=self.round as i64 + 2).find(|d| solid(xi, yi - d));
                    if let Some(d) = above {
                        let b = 0.22 - 0.03 * d as f64
                            + 0.12 * grain.get([x as f64 / 2.1, y as f64 / 3.7]);
                        pic.put(x, y, shade(&self.ramp, b, x, y));
                    }
                    continue;
                }
                let d = depth(x, y);
                // With land all round, the estimate says no more than that.
                let inland = depths[(y * w + x) as usize] >= self.round.max(1) as f64;
                let belt =
                    self.width + self.wander * inner.get([x as f64 / 6.7, y as f64 / 5.1 + 3.0]);
                if inland || d >= belt {
                    let i = ((y * w + x) * 4) as usize;
                    let p = &ground.rgba[i..i + 3];
                    pic.put(x, y, [p[0], p[1], p[2]]);
                    continue;
                }
                // Lit where it faces up and left, dark at the lower edge.
                let away = |dx: i64, dy: i64| !solid(xi + dx, yi + dy);
                let mut b = 0.68 + 0.3 * grain.get([x as f64 / 2.3 + 0.2, y as f64 / 1.9 + 0.4]);
                if away(-2, 0) || away(0, -2) {
                    b += 0.12;
                }
                if away(1, 0) {
                    b -= 0.4;
                }
                if let Some(d) = below {
                    b = 0.3 - 0.06 * (self.face as f64 - d as f64) + 0.4 * (b - 0.68);
                }
                pic.put(x, y, shade(&self.ramp, b, x, y));
            }
        }
        pic
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRASS: [u8; 3] = [60, 100, 40];

    /// Grass on an L of 16 by 11 cells: a block with its lower right missing.
    fn island() -> Picture {
        let mut p = Picture::new(16 * 8, 11 * 8);
        for y in 0..p.height {
            for x in 0..p.width {
                if x < 64 || y < 44 {
                    p.put(x, y, GRASS);
                }
            }
        }
        p
    }

    fn colour(p: &Picture, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * p.width + x) * 4) as usize;
        [p.rgba[i], p.rgba[i + 1], p.rgba[i + 2]]
    }

    #[test]
    fn rock_runs_along_the_outline_and_the_middle_stays_ground() {
        let (rim, ground) = (Rim::default(), island());
        let p = rim.trim(&ground, 9);
        for y in 12..76 {
            for x in 12..52 {
                assert_eq!(colour(&p, x, y), GRASS, "no rock inland at {x},{y}");
            }
        }
        for (x, y) in [(3, 30), (30, 4), (30, 85), (124, 20), (100, 41), (61, 70)] {
            assert!(rim.ramp.contains(&colour(&p, x, y)), "rock at {x},{y}");
        }
        assert_eq!(p, rim.trim(&ground, 9), "the same seed, the same rim");
    }

    #[test]
    fn sky_shows_inside_the_upper_and_side_cells_but_not_the_lower() {
        let p = Rim::default().trim(&island(), 9);
        let mean = |sky: &dyn Fn(u32) -> u32, from: u32, to: u32| {
            (from..to).map(sky).sum::<u32>() as f64 / (to - from) as f64
        };
        let top = mean(
            &|x| (0..20).take_while(|&y| p.alpha(x, y) == 0).count() as u32,
            15,
            113,
        );
        let left = mean(
            &|y| (0..20).take_while(|&x| p.alpha(x, y) == 0).count() as u32,
            15,
            73,
        );
        assert!((2.0..3.5).contains(&top), "over the top {top}");
        assert!((2.0..3.5).contains(&left), "beside the left {left}");
    }

    #[test]
    fn corners_are_rounded_and_nothing_is_drawn_off_the_land() {
        let ground = island();
        let p = Rim::default().trim(&ground, 9);
        assert_eq!(p.alpha(0, 0), 0);
        assert_eq!(p.alpha(127, 0), 0);
        for y in 0..p.height {
            for x in 0..p.width {
                assert!(p.alpha(x, y) <= ground.alpha(x, y), "{x},{y}");
            }
        }
    }

    #[test]
    fn the_lower_edge_reaches_the_rock_under_it() {
        let p = Rim::default().trim(&island(), 9);
        for x in 10..54 {
            assert!(p.alpha(x, 87) > 0, "no gap over the underside at {x}");
        }
    }
}
