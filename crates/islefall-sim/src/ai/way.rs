// SPDX-FileCopyrightText: 2026 Peter Lemenkov <lemenkov@gmail.com>
// SPDX-License-Identifier: Apache-2.0

//! How far a bridge has to go: steps through open sky, round whatever
//! islands and bridges lie between, rather than as the crow flies.

use std::collections::VecDeque;

use crate::grid::Cell;
use crate::ground::Ground;
use crate::world::World;

/// Sky searched beyond everything standing, so a bridge can go round it.
const MARGIN: i32 = 8;

const UNSEEN: i32 = -1;

/// Steps from the nearest of some cells to every sky cell about the map.
pub(super) struct Way {
    pub ground: Ground,
    steps: Vec<i32>,
}

impl Way {
    /// Flood the sky from `from`; those of its cells that are ground, or far
    /// off the map, are left out.
    pub fn new(world: &World, from: impl IntoIterator<Item = Cell>) -> Way {
        let from: Vec<Cell> = from.into_iter().collect();
        let ground = Ground::new(world, &from, MARGIN);
        let mut steps = vec![UNSEEN; ground.len()];
        let mut next: VecDeque<(Cell, i32)> = from.into_iter().map(|c| (c, 0)).collect();
        while let Some((c, n)) = next.pop_front() {
            let Some(i) = ground.index(c) else {
                continue;
            };
            if steps[i] != UNSEEN || ground.is_ground(world, c) {
                continue;
            }
            steps[i] = n;
            for (dx, dy) in [(0, -1), (1, 0), (0, 1), (-1, 0)] {
                next.push_back((c.offset(dx, dy), n + 1));
            }
        }
        Way { ground, steps }
    }

    /// Steps to `c`; `None` for ground and for sky no bridge gets to.
    pub fn steps(&self, c: Cell) -> Option<i32> {
        let i = self.ground.index(c)?;
        Some(self.steps[i]).filter(|&s| s != UNSEEN)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::test_config;
    use crate::island::IslandMap;

    #[test]
    fn the_way_goes_round_an_island_and_not_into_a_closed_ring() {
        let mut w = World::new(test_config());
        w.push_island(IslandMap::rect(Cell::new(5, -5), 1, 11), 0);
        let way = Way::new(&w, [Cell::new(4, 0)]);
        assert_eq!(way.steps(Cell::new(4, 3)), Some(3));
        assert_eq!(way.steps(Cell::new(5, 0)), None, "ground");
        assert_eq!(
            way.steps(Cell::new(6, 0)),
            Some(14),
            "two across and six past either end, there and back"
        );
        for (x, y, len, high) in [(20, 0, 5, 1), (20, 4, 5, 1), (20, 0, 1, 5), (24, 0, 1, 5)] {
            w.push_island(IslandMap::rect(Cell::new(x, y), len, high), 0);
        }
        let way = Way::new(&w, [Cell::new(4, 0)]);
        assert_eq!(way.steps(Cell::new(22, 2)), None, "inside the ring");
        assert!(way.steps(Cell::new(22, 6)).is_some());
    }
}
