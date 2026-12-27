// SPDX-FileCopyrightText: 2026 Peter Lemenkov <lemenkov@gmail.com>
// SPDX-License-Identifier: Apache-2.0

//! A picture of where there is ground, for searches that ask about
//! thousands of cells: `World::is_ground` looks through every island.

use crate::grid::Cell;
use crate::world::World;

/// The most cells pictured each way, whatever a map puts where.
const WIDEST: i32 = 1024;

pub(crate) struct Ground {
    corner: Cell,
    width: i32,
    height: i32,
    cells: Vec<bool>,
}

impl Ground {
    /// Picture everything standing now, `also` some cells, and `margin`
    /// cells of sky about them.
    pub fn new(world: &World, also: &[Cell], margin: i32) -> Ground {
        let ground = || {
            world
                .islands
                .iter()
                .flat_map(|i| i.cells())
                .chain(world.platforms.cells())
                .chain(world.bridges.keys().copied())
        };
        let mut span: Option<(Cell, Cell)> = None;
        for c in ground().chain(also.iter().copied()) {
            let (a, b) = span.unwrap_or((c, c));
            span = Some((
                Cell::new(a.x.min(c.x), a.y.min(c.y)),
                Cell::new(b.x.max(c.x), b.y.max(c.y)),
            ));
        }
        let (a, b) = span.unwrap_or((Cell::new(0, 0), Cell::new(0, 0)));
        let across = |a: i32, b: i32| {
            b.saturating_sub(a)
                .saturating_add(1 + 2 * margin)
                .min(WIDEST)
        };
        let (width, height) = (across(a.x, b.x), across(a.y, b.y));
        let mut picture = Ground {
            corner: Cell::new(a.x.saturating_sub(margin), a.y.saturating_sub(margin)),
            width,
            height,
            cells: vec![false; (width * height) as usize],
        };
        for c in ground() {
            if let Some(i) = picture.index(c) {
                picture.cells[i] = true;
            }
        }
        picture
    }

    /// Cells in the picture.
    pub fn len(&self) -> usize {
        self.cells.len()
    }

    /// The place of `c` in the picture; `None` outside it.
    pub fn index(&self, c: Cell) -> Option<usize> {
        let x = c.x.saturating_sub(self.corner.x);
        let y = c.y.saturating_sub(self.corner.y);
        ((0..self.width).contains(&x) && (0..self.height).contains(&y))
            .then_some((y * self.width + x) as usize)
    }

    /// Whether `c` is ground, as `World::is_ground` has it.
    pub fn is_ground(&self, world: &World, c: Cell) -> bool {
        match self.index(c) {
            Some(i) => self.cells[i],
            None => world.is_ground(c),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_config;
    use crate::island::IslandMap;

    #[test]
    fn the_picture_agrees_with_the_world_in_and_out_of_its_frame() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(-4, 2), 5, 3), 0);
        w.push_island(IslandMap::rect(Cell::new(3000, 0), 2, 2), 1);
        let picture = Ground::new(&w, &[], 2);
        for y in -6..10 {
            for x in (-12..12).chain(2990..3010) {
                let c = Cell::new(x, y);
                assert_eq!(picture.is_ground(&w, c), w.is_ground(c), "{c:?}");
            }
        }
    }
}
