// SPDX-FileCopyrightText: 2026 Peter Lemenkov <lemenkov@gmail.com>
// SPDX-License-Identifier: Apache-2.0

//! Island shapes on the grid and the terrain piece each cell needs.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

use islefall_data::isle::Piece;

use crate::grid::Cell;

/// The set of cells that belong to one island.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(from = "Shape")]
pub struct IslandMap {
    cells: BTreeSet<Cell>,
    /// Corners of a box no cell lies outside: most questions about a cell
    /// are about one nowhere near. It does not shrink when cells go.
    #[serde(skip)]
    frame: (Cell, Cell),
}

/// An island as it is written down.
#[derive(Deserialize)]
struct Shape {
    cells: BTreeSet<Cell>,
}

impl From<Shape> for IslandMap {
    fn from(shape: Shape) -> IslandMap {
        let mut m = IslandMap::default();
        for &c in &shape.cells {
            m.stretch(c);
        }
        m.cells = shape.cells;
        m
    }
}

impl Default for IslandMap {
    fn default() -> IslandMap {
        IslandMap {
            cells: BTreeSet::new(),
            frame: (Cell::new(i32::MAX, i32::MAX), Cell::new(i32::MIN, i32::MIN)),
        }
    }
}

impl PartialEq for IslandMap {
    fn eq(&self, other: &IslandMap) -> bool {
        self.cells == other.cells
    }
}

impl Eq for IslandMap {}

impl IslandMap {
    pub fn new() -> IslandMap {
        IslandMap::default()
    }

    /// A solid rectangle with its top-left corner at `origin`.
    pub fn rect(origin: Cell, width: i32, height: i32) -> IslandMap {
        let mut m = IslandMap::new();
        for y in 0..height.max(0) {
            for x in 0..width.max(0) {
                m.insert(origin.offset(x, y));
            }
        }
        m
    }

    fn stretch(&mut self, c: Cell) {
        let (a, b) = self.frame;
        self.frame = (
            Cell::new(a.x.min(c.x), a.y.min(c.y)),
            Cell::new(b.x.max(c.x), b.y.max(c.y)),
        );
    }

    pub fn insert(&mut self, cell: Cell) -> bool {
        self.stretch(cell);
        self.cells.insert(cell)
    }

    pub fn remove(&mut self, cell: Cell) -> bool {
        self.cells.remove(&cell)
    }

    pub fn contains(&self, cell: Cell) -> bool {
        let (a, b) = self.frame;
        (a.x..=b.x).contains(&cell.x) && (a.y..=b.y).contains(&cell.y) && self.cells.contains(&cell)
    }

    pub fn cells(&self) -> impl Iterator<Item = Cell> + '_ {
        self.cells.iter().copied()
    }

    pub fn len(&self) -> usize {
        self.cells.len()
    }

    pub fn is_empty(&self) -> bool {
        self.cells.is_empty()
    }

    /// Terrain piece for a cell of this island, or `None` if the cell is not
    /// part of it. Outside corners take priority over edges, edges over
    /// inside corners; a cell missing opposite neighbours (a one-cell-wide
    /// strip) is drawn as the corner facing the top-left.
    pub fn piece_at(&self, cell: Cell) -> Option<Piece> {
        if !self.contains(cell) {
            return None;
        }
        let at = |dx, dy| self.contains(cell.offset(dx, dy));
        let (l, t, r, b) = (at(-1, 0), at(0, -1), at(1, 0), at(0, 1));
        let piece = match (l, t, r, b) {
            (false, false, _, _) => Piece::CornerTopLeft,
            (_, false, false, _) => Piece::CornerTopRight,
            (_, _, false, false) => Piece::CornerBottomRight,
            (false, _, _, false) => Piece::CornerBottomLeft,
            (true, false, true, false) | (false, true, false, true) => Piece::CornerTopLeft,
            (false, true, true, true) => Piece::EdgeLeft,
            (true, false, true, true) => Piece::EdgeTop,
            (true, true, false, true) => Piece::EdgeRight,
            (true, true, true, false) => Piece::EdgeBottom,
            (true, true, true, true) => {
                if !at(-1, -1) {
                    Piece::InsideTopLeft
                } else if !at(1, -1) {
                    Piece::InsideTopRight
                } else if !at(1, 1) {
                    Piece::InsideBottomRight
                } else if !at(-1, 1) {
                    Piece::InsideBottomLeft
                } else {
                    Piece::Filled
                }
            }
        };
        Some(piece)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rectangle_pieces() {
        let m = IslandMap::rect(Cell::new(0, 0), 4, 3);
        assert_eq!(m.len(), 12);
        assert_eq!(m.piece_at(Cell::new(0, 0)), Some(Piece::CornerTopLeft));
        assert_eq!(m.piece_at(Cell::new(3, 0)), Some(Piece::CornerTopRight));
        assert_eq!(m.piece_at(Cell::new(3, 2)), Some(Piece::CornerBottomRight));
        assert_eq!(m.piece_at(Cell::new(0, 2)), Some(Piece::CornerBottomLeft));
        assert_eq!(m.piece_at(Cell::new(1, 0)), Some(Piece::EdgeTop));
        assert_eq!(m.piece_at(Cell::new(0, 1)), Some(Piece::EdgeLeft));
        assert_eq!(m.piece_at(Cell::new(3, 1)), Some(Piece::EdgeRight));
        assert_eq!(m.piece_at(Cell::new(2, 2)), Some(Piece::EdgeBottom));
        assert_eq!(m.piece_at(Cell::new(1, 1)), Some(Piece::Filled));
        assert_eq!(m.piece_at(Cell::new(9, 9)), None);
    }

    #[test]
    fn an_island_read_back_knows_its_cells() {
        let mut m = IslandMap::rect(Cell::new(-3, 5), 4, 2);
        m.remove(Cell::new(0, 6));
        let back: IslandMap = postcard::from_bytes(&postcard::to_stdvec(&m).unwrap()).unwrap();
        assert_eq!(back, m);
        for y in 3..9 {
            for x in -5..3 {
                let c = Cell::new(x, y);
                assert_eq!(back.contains(c), m.cells.contains(&c), "{c:?}");
            }
        }
        assert!(!IslandMap::new().contains(Cell::new(0, 0)));
    }

    #[test]
    fn inside_corner() {
        // An L shape: the cell at (1,1) has all four neighbours but no
        // diagonal at top-right after removing (2,0).
        let mut m = IslandMap::rect(Cell::new(0, 0), 3, 3);
        m.remove(Cell::new(2, 0));
        assert_eq!(m.piece_at(Cell::new(1, 1)), Some(Piece::InsideTopRight));
        assert_eq!(m.piece_at(Cell::new(1, 0)), Some(Piece::CornerTopRight));
    }
}
