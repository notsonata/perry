//! How the devices stand: a grid without an end, in which each device has a cell.
//!
//! The cells are counted from this computer, which is not in the [`Layout`] itself. The pointer
//! leaves a device to the next one in that direction, also across empty cells. So in a row of
//! three, the way to the third leads through the second.

use crate::Position;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// columns to the right of this computer, and rows below it
#[derive(
    Clone, Copy, Debug, Default, Eq, Hash, Ord, PartialEq, PartialOrd, Serialize, Deserialize,
)]
pub struct Cell {
    pub x: i32,
    pub y: i32,
}

/// the devices that are used, without this computer
pub type Layout<K> = BTreeMap<K, Cell>;

/// where this computer is
pub const HERE: Cell = Cell::new(0, 0);

/// Nobody has so many devices. Keeps the arithmetic in range, whatever comes in.
const FAR: i32 = 1000;

/// this order decides if several would do
pub const POSITIONS: [Position; 4] = [
    Position::Right,
    Position::Left,
    Position::Top,
    Position::Bottom,
];

impl Cell {
    pub const fn new(x: i32, y: i32) -> Self {
        Self { x, y }
    }

    /// the cell next to this one
    pub fn beside(self, position: Position) -> Self {
        let Self { x, y } = self;
        match position {
            Position::Left => Self::new(x - 1, y),
            Position::Right => Self::new(x + 1, y),
            Position::Top => Self::new(x, y - 1),
            Position::Bottom => Self::new(x, y + 1),
        }
    }

    /// The same cell, counted from `origin`. `None` if that is absurdly far.
    pub fn from(self, origin: Self) -> Option<Self> {
        let x = self.x.checked_sub(origin.x)?;
        let y = self.y.checked_sub(origin.y)?;
        let is_near = |v: i32| (-FAR..=FAR).contains(&v);
        (is_near(x) && is_near(y)).then_some(Self { x, y })
    }

    /// the side of this computer it is at, roughly
    pub fn side(self) -> Position {
        match self {
            Self { x, y } if y.unsigned_abs() > x.unsigned_abs() => match y < 0 {
                true => Position::Top,
                false => Position::Bottom,
            },
            Self { x, .. } if x > 0 => Position::Right,
            _ => Position::Left,
        }
    }

    fn distance(self, other: Self) -> i64 {
        let square = |a: i32, b: i32| (i64::from(a) - i64::from(b)).pow(2);
        square(self.x, other.x) + square(self.y, other.y)
    }

    /// how far it is in this direction, if it is straight ahead
    fn ahead(self, other: Self, position: Position) -> Option<i32> {
        let (dx, dy) = (other.x - self.x, other.y - self.y);
        let (along, across) = match position {
            Position::Left => (-dx, dy),
            Position::Right => (dx, dy),
            Position::Top => (-dy, dx),
            Position::Bottom => (dy, dx),
        };
        (across == 0 && along > 0).then_some(along)
    }
}

/// Where the pointer gets to from `from` in this direction: the device, or `None` for this
/// computer.
fn next<K: Copy>(layout: &Layout<K>, from: Cell, position: Position) -> Option<(Option<K>, Cell)> {
    let devices = layout.iter().map(|(key, cell)| (Some(*key), *cell));
    let all = devices.chain([(None, HERE)]);
    all.filter_map(|(key, cell)| Some((from.ahead(cell, position)?, key, cell)))
        .min_by_key(|(distance, ..)| *distance)
        .map(|(_, key, cell)| (key, cell))
}

/// the devices the pointer gets to directly from this computer
pub fn neighbours<K: Copy + Ord>(layout: &Layout<K>) -> BTreeMap<K, Position> {
    let at = |position| Some((next(layout, HERE, position)?.0?, position));
    POSITIONS.into_iter().filter_map(at).collect()
}

/// how the pointer gets to a device
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Way<K> {
    /// the device it comes from, `None` if that is this computer
    pub from: Option<K>,
    /// the side of that one
    pub position: Position,
}

/// The shortest way to each device. Those that cannot be reached are missing.
pub fn ways<K: Copy + Ord>(layout: &Layout<K>) -> BTreeMap<K, Way<K>> {
    let mut ways = BTreeMap::new();
    let mut reached = vec![(None, HERE)];
    let mut i = 0;
    while let Some((from, cell)) = reached.get(i).copied() {
        i += 1;
        for position in POSITIONS {
            if let Some((Some(key), cell)) = next(layout, cell, position) {
                ways.entry(key).or_insert_with(|| {
                    reached.push((Some(key), cell));
                    Way { from, position }
                });
            }
        }
    }
    ways
}

/// The empty cells beside this computer and the devices, where another one can be put.
pub fn free<K>(layout: &Layout<K>) -> BTreeSet<Cell> {
    free_beside(&layout.values().copied().chain([HERE]).collect())
}

/// the same for any cells that are taken
pub fn free_beside(taken: &BTreeSet<Cell>) -> BTreeSet<Cell> {
    let beside = taken
        .iter()
        .flat_map(|cell| POSITIONS.map(|p| cell.beside(p)));
    beside.filter(|cell| !taken.contains(cell)).collect()
}

/// the pairs of cells between which the pointer crosses, each of them once
pub fn links<K: Copy>(layout: &Layout<K>) -> Vec<(Cell, Cell)> {
    let all = layout.values().copied().chain([HERE]);
    let onward = all.flat_map(|from| {
        let ways = [Position::Right, Position::Bottom];
        ways.map(|position| next(layout, from, position).map(|(_, to)| (from, to)))
    });
    onward.flatten().collect()
}

/// `wanted` if nothing is there, or else the empty cell next to it that another device can be
/// put into.
pub fn free_near<K>(layout: &Layout<K>, wanted: Cell) -> Cell {
    let taken = wanted == HERE || layout.values().any(|cell| *cell == wanted);
    if !taken {
        return wanted;
    }
    nearest(free(layout), wanted)
}

/// Of several, one in the same row: most desks have one.
fn nearest(cells: impl IntoIterator<Item = Cell>, wanted: Cell) -> Cell {
    let order = |cell: &Cell| (cell.distance(wanted), (cell.y - wanted.y).abs(), -cell.x);
    let nearest = cells.into_iter().min_by_key(order);
    nearest.expect("there are always some around this computer")
}

/// Put a device into a cell. The one that is there takes the place it had, if it had one.
pub fn put<K: Copy + Ord>(layout: &mut Layout<K>, key: K, cell: Cell) {
    if cell == HERE {
        // this computer changes places with it
        if let Some(from) = layout.get(&key).copied() {
            put_here(layout, from);
        }
        return;
    }
    let there = layout.iter().find(|(_, c)| **c == cell).map(|(k, _)| *k);
    let from = layout.insert(key, cell);
    if let Some(other) = there.filter(|other| *other != key) {
        layout.remove(&other);
        let to = from.unwrap_or(cell);
        layout.insert(other, free_near(layout, to));
    }
    settle(layout);
    close_up(layout);
}

/// Put this computer into a cell. The device that is there takes its place.
pub fn put_here<K: Copy + Ord>(layout: &mut Layout<K>, cell: Cell) {
    let there = layout.iter().find(|(_, c)| **c == cell).map(|(k, _)| *k);
    if let Some(other) = there {
        layout.insert(other, HERE);
    }
    for c in layout.values_mut() {
        *c = c.from(cell).unwrap_or(HERE);
    }
    settle(layout);
    close_up(layout);
}

/// Take out the columns and rows nothing is in, which a device leaves that is moved away.
fn close_up<K>(layout: &mut Layout<K>) {
    let xs: BTreeSet<_> = layout.values().map(|c| c.x).chain([HERE.x]).collect();
    let ys: BTreeSet<_> = layout.values().map(|c| c.y).chain([HERE.y]).collect();
    // how many of those that are used are between this computer and `v`
    let count = |used: &BTreeSet<i32>, v: i32| match v < 0 {
        true => -(used.range(v..0).count() as i32),
        false => used.range(0..v).count() as i32,
    };
    for cell in layout.values_mut() {
        *cell = Cell::new(count(&xs, cell.x), count(&ys, cell.y));
    }
}

/// Bring those together that the pointer would not get to, and that are in the same cell.
/// Nothing happens if all is well.
pub fn settle<K: Copy + Ord>(layout: &mut Layout<K>) {
    let mut settled = Layout::new();
    for (key, cell) in std::mem::take(layout) {
        let cell = cell.from(HERE).unwrap_or(HERE);
        let cell = free_near(&settled, cell);
        settled.insert(key, cell);
    }
    loop {
        let ways = ways(&settled);
        let (near, lost): (Layout<K>, Layout<K>) =
            (settled.iter()).partition(|(key, _)| ways.contains_key(key));
        let taken: BTreeSet<_> = settled.values().copied().collect();
        // the one with the shortest way to the others first, so that the rest may follow
        let moves = lost.iter().map(|(key, cell)| {
            let free = free(&near).into_iter().filter(|c| !taken.contains(c));
            let to = nearest(free.chain(free_far(&settled)), *cell);
            (to.distance(*cell), *key, to)
        });
        let Some((_, key, to)) = moves.min_by_key(|(distance, key, _)| (*distance, *key)) else {
            break;
        };
        settled.insert(key, to);
    }
    *layout = settled;
}

/// a cell to the right of everything in the row of this computer, which is always empty
fn free_far<K>(layout: &Layout<K>) -> Option<Cell> {
    let row = layout.values().filter(|cell| cell.y == 0);
    let last = row.map(|cell| cell.x).max().unwrap_or(0).max(0);
    Some(Cell::new(last + 1, 0))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layout(cells: &[(i32, i32)]) -> Layout<usize> {
        let cells = cells.iter().map(|(x, y)| Cell::new(*x, *y));
        cells.enumerate().map(|(i, c)| (i + 1, c)).collect()
    }

    fn way(from: Option<usize>, position: Position) -> Way<usize> {
        Way { from, position }
    }

    #[test]
    fn in_a_row_each_device_leads_to_the_next() {
        let row = layout(&[(1, 0), (2, 0)]);
        assert_eq!(neighbours(&row), [(1, Position::Right)].into());
        let expected = [
            (1, way(None, Position::Right)),
            (2, way(Some(1), Position::Right)),
        ];
        assert_eq!(ways(&row), expected.into());
        // the same row, as the one in the middle sees it
        let seen: Layout<_> = [("mac", Cell::new(-1, 0)), ("second", Cell::new(1, 0))].into();
        let expected = [("mac", Position::Left), ("second", Position::Right)];
        assert_eq!(neighbours(&seen), expected.into());
    }

    #[test]
    fn a_gap_is_crossed_and_the_nearest_wins() {
        let gap = layout(&[(3, 0), (5, 0), (0, -2), (-1, 1)]);
        let expected = [(1, Position::Right), (3, Position::Top)];
        assert_eq!(neighbours(&gap), expected.into());
        assert_eq!(ways(&gap).get(&4), None);
        let cells = |a: (i32, i32), b: (i32, i32)| (Cell::new(a.0, a.1), Cell::new(b.0, b.1));
        let links: BTreeSet<_> = links(&gap).into_iter().collect();
        let expected = [
            cells((0, -2), (0, 0)),
            cells((0, 0), (3, 0)),
            cells((3, 0), (5, 0)),
        ];
        assert_eq!(links, expected.into());
    }

    #[test]
    fn devices_change_places() {
        let mut row = layout(&[(1, 0), (2, 0)]);
        put(&mut row, 2, Cell::new(1, 0));
        assert_eq!(row, layout(&[(2, 0), (1, 0)]));
        // one that had no place takes one: the other makes room
        put(&mut row, 3, Cell::new(1, 0));
        assert_eq!(row[&3], Cell::new(1, 0));
        assert_eq!(ways(&row).len(), 3);
        assert_eq!(row.values().collect::<BTreeSet<_>>().len(), 3);
    }

    #[test]
    fn this_computer_can_be_moved_as_well() {
        // here, 1, 2 => 1, here, 2
        let mut row = layout(&[(1, 0), (2, 0)]);
        put_here(&mut row, Cell::new(1, 0));
        assert_eq!(row, layout(&[(-1, 0), (1, 0)]));
        // to the other end
        put_here(&mut row, Cell::new(2, 0));
        assert_eq!(row, layout(&[(-2, 0), (-1, 0)]), "without a gap");
        // a device that is dropped on it
        put(&mut row, 2, HERE);
        assert_eq!(neighbours(&row).len(), 2);
    }

    #[test]
    fn nothing_is_left_behind() {
        // the corner of an L went away
        let mut l = layout(&[(1, 1), (1, 2)]);
        settle(&mut l);
        assert_eq!(ways(&l).len(), 2, "{l:?}");
        // all in one place, where this computer is
        let mut same = layout(&[(0, 0), (0, 0), (0, 0), (7, 9)]);
        settle(&mut same);
        assert_eq!(ways(&same).len(), 4, "{same:?}");
        let mut far = layout(&[(i32::MAX, i32::MIN), (i32::MIN, 3)]);
        settle(&mut far);
        assert_eq!(ways(&far).len(), 2, "{far:?}");
        let mut well = layout(&[(1, 0), (4, 0), (4, 2)]);
        let before = well.clone();
        settle(&mut well);
        assert_eq!(well, before);
    }

    /// Whatever is done, all devices can be reached and no two are in the same cell.
    #[test]
    fn every_arrangement_works() {
        let mut state = 7_u64;
        let mut random = |below: i32| {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            ((state >> 33) % below as u64) as i32
        };
        let mut layout = Layout::new();
        for _ in 0..3000 {
            let cell = Cell::new(random(7) - 3, random(7) - 3);
            match random(5) {
                0 => put_here(&mut layout, cell),
                1 => {
                    layout.remove(&random(7));
                    settle(&mut layout);
                }
                _ => put(&mut layout, random(7), cell),
            }
            assert_eq!(ways(&layout).len(), layout.len(), "{layout:?}");
            let cells: BTreeSet<_> = layout.values().copied().chain([HERE]).collect();
            assert_eq!(cells.len(), layout.len() + 1, "{layout:?}");
        }
    }

    #[test]
    fn sides() {
        for position in POSITIONS {
            assert_eq!(HERE.beside(position).side(), position);
        }
        assert_eq!(Cell::new(2, 1).side(), Position::Right);
        assert_eq!(Cell::new(-1, -2).side(), Position::Top);
    }
}
