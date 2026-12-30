//! Beam search over single-type blocks in maximal free spaces, on integers alone.
//!
//! A state is one partly loaded container: its maximal free spaces, the pieces still left and
//! the blocks set so far. A step takes the free space nearest a container corner, ranks every
//! block that fits there by [`BlockBeamSearch::ranked`], and sets one in that corner. A state
//! is worth what a greedy completion of it loads, and the beam keeps the best states of each
//! depth.
//!
//! The search knows nothing of items, rotations or results, and `block_beam.py` is the same
//! search step for step: equal input gives equal blocks in both.

use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::rc::Rc;

pub(crate) type Extents = [i64; 3];
/// `x1, y1, z1, x2, y2, z2`.
pub(crate) type Bounds = [i64; 6];

/// Free spaces one state keeps, the cap the per-item maximal-space solver has.
const MAX_SPACES: usize = 256;
/// Longest container side, in the pieces' common divisor, whose reachable lengths are tabled.
const REACH_TABLE_LIMIT: i64 = 4096;
/// Sets of remaining types whose reachable lengths one search remembers. The memo only saves
/// arithmetic, so a full one is simply not added to.
const REACH_MEMO_LIMIT: usize = 4096;
/// Fractional bits of [`log2_fixed`].
const LOG_FRACTION_BITS: u32 = 16;
/// Mantissa bits of [`log2_fixed`]: a square stays below 2^53, exact in a double as well.
const LOG_MANTISSA_BITS: u32 = 26;

const FILL_ORDERS: [[usize; 3]; 6] = [
    [0, 1, 2],
    [0, 2, 1],
    [1, 0, 2],
    [1, 2, 0],
    [2, 0, 1],
    [2, 1, 0],
];

/// One item type as the search sees it.
pub(crate) struct BlockType {
    /// Each allowed orientation's envelope.
    pub(crate) forms: Vec<Extents>,
    pub(crate) volume: i128,
    pub(crate) weight: i64,
    pub(crate) count: i64,
}

/// A solid lattice of `counts` pieces of one type in one form, at `bounds`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PlacedBlock {
    pub(crate) type_index: usize,
    pub(crate) form_index: usize,
    pub(crate) counts: Extents,
    pub(crate) bounds: Bounds,
}

/// What one container may take, and what makes a load better.
pub(crate) struct LoadRules {
    pub(crate) container: Extents,
    pub(crate) max_pieces: Option<i64>,
    pub(crate) max_weight: Option<i64>,
    pub(crate) by_volume: bool,
}

#[derive(Clone)]
struct State {
    spaces: Vec<Bounds>,
    remaining: Vec<i64>,
    blocks: Vec<PlacedBlock>,
    pieces: i64,
    volume: i128,
    weight: i64,
}

/// A block before it has a place; the derived order is the ranking's canonical one.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct Shape {
    volume: Reverse<i128>,
    box_volume: i128,
    size: Extents,
    type_index: usize,
    form_index: usize,
}

/// A rectangle of a block's face, `u1, u2, v1, v2` from the corner a block is set in.
type Rectangle = [i64; 4];

/// What lies against one side of a space.
enum Face {
    Wall,
    Blocks(Vec<Rectangle>),
}

/// What the remaining types can still fill of a gap, per axis.
struct Reach {
    divisors: Extents,
    tables: [Option<Vec<i64>>; 3],
    shortest: Extents,
}

impl Reach {
    /// The part of `gap` pieces laid end to end can use; all of it, once any piece fits, on an
    /// axis too long to table.
    fn usable(&self, axis: usize, gap: i64) -> i64 {
        match &self.tables[axis] {
            Some(table) => table[to_index(gap / self.divisors[axis])] * self.divisors[axis],
            None if gap >= self.shortest[axis] => gap,
            None => 0,
        }
    }
}

/// `log2(value)` for `value >= 1`, in units of `2^-LOG_FRACTION_BITS`, rounded down.
///
/// The value is first cut to its `LOG_MANTISSA_BITS` leading bits; each fractional bit then
/// squares the mantissa and keeps the same number of bits. Integer steps only, so every
/// language gives the same number. O(1).
fn log2_fixed(value: i128) -> i64 {
    let exponent = value.ilog2();
    let leading = LOG_MANTISSA_BITS - 1;
    let mut mantissa = if exponent > leading {
        value >> (exponent - leading)
    } else {
        value << (leading - exponent)
    };
    let mut result = i64::from(exponent);
    for _ in 0..LOG_FRACTION_BITS {
        mantissa = (mantissa * mantissa) >> leading;
        result <<= 1;
        if mantissa >> LOG_MANTISSA_BITS != 0 {
            mantissa >>= 1;
            result |= 1;
        }
    }
    result
}

/// For each `v` up to `limit`, the longest sum of `lengths`, repeats allowed, within `v`.
/// O(limit * lengths) time and O(limit) space.
fn reachable_lengths(limit: i64, lengths: &[i64]) -> Vec<i64> {
    let mut longest = vec![0];
    for value in 1..=limit {
        let reached = lengths
            .iter()
            .any(|&length| value >= length && longest[to_index(value - length)] == value - length);
        longest.push(if reached {
            value
        } else {
            longest[longest.len() - 1]
        });
    }
    longest
}

/// One container's search. `spend` is asked before every node and ends the search by
/// answering `false`; a node is one choice of a space and its ranked blocks.
///
/// With `T` types of `R` forms, `S` spaces and `B` blocks set, a node is
/// `O(S + T * R * log(T * R) + B)` and setting a block `O(S^2)`; a pass of width `w` over `d`
/// depths runs at most `w^2 * d` completions of `d` nodes. States take `O(w * (S + B + T))`.
pub(crate) struct BlockBeamSearch<'a, F: FnMut() -> bool> {
    rules: &'a LoadRules,
    types: &'a [BlockType],
    spend: F,
    stopped: bool,
    pruned: bool,
    reaches: HashMap<Vec<bool>, Rc<Reach>>,
    shortest: Extents,
}

impl<'a, F: FnMut() -> bool> BlockBeamSearch<'a, F> {
    pub(crate) fn new(rules: &'a LoadRules, types: &'a [BlockType], spend: F) -> Self {
        let shortest = [0, 1, 2].map(|axis| {
            types
                .iter()
                .flat_map(|block_type| &block_type.forms)
                .map(|form| form[axis])
                .min()
                .unwrap_or(1)
        });
        Self {
            rules,
            types,
            spend,
            stopped: false,
            pruned: false,
            reaches: HashMap::new(),
            shortest,
        }
    }

    /// The best load found, its blocks in the order they were set.
    ///
    /// Passes of width 1, 2, 4... run until one keeps every state it met, everything is loaded,
    /// or `spend` refuses. The order of the work does not depend on where it will be stopped
    /// and an answer is only ever replaced by a better one, so more nodes never return a worse
    /// load.
    pub(crate) fn run(mut self) -> Vec<PlacedBlock> {
        let [length, width, height] = self.rules.container;
        let root = State {
            spaces: vec![[0, 0, 0, length, width, height]],
            remaining: self
                .types
                .iter()
                .map(|block_type| block_type.count)
                .collect(),
            blocks: Vec::new(),
            pieces: 0,
            volume: 0,
            weight: 0,
        };
        let greedy = Rc::new(self.complete(root.clone()));
        let mut best = Rc::clone(&greedy);
        let mut beam_width = 1;
        while !self.stopped && best.remaining.iter().any(|&count| count > 0) {
            beam_width *= 2;
            self.pruned = false;
            best = self.pass(&root, &greedy, best, beam_width);
            if !self.pruned {
                break;
            }
        }
        best.blocks.clone()
    }

    fn worth(&self, state: &State) -> (i128, i128) {
        let pieces = i128::from(state.pieces);
        if self.rules.by_volume {
            (state.volume, pieces)
        } else {
            (pieces, state.volume)
        }
    }

    fn pass(
        &mut self,
        root: &State,
        greedy: &Rc<State>,
        mut best: Rc<State>,
        width: usize,
    ) -> Rc<State> {
        let mut frontier = vec![(root.clone(), Rc::clone(greedy))];
        while !frontier.is_empty() && !self.stopped {
            let mut children = Vec::new();
            for (state, completed) in &frontier {
                for (rank, child) in self.children(state, width).into_iter().enumerate() {
                    // The leading child is the step the completion of its parent took.
                    let done = if rank == 0 {
                        Rc::clone(completed)
                    } else {
                        Rc::new(self.complete(child.clone()))
                    };
                    if self.worth(&done) > self.worth(&best) {
                        best = Rc::clone(&done);
                    }
                    children.push((child, done));
                    if self.stopped {
                        return best;
                    }
                }
            }
            frontier = self.leaders(children, width);
        }
        best
    }

    /// The `width` children worth most, one for each distinct remainder of the search.
    fn leaders(
        &mut self,
        mut children: Vec<(State, Rc<State>)>,
        width: usize,
    ) -> Vec<(State, Rc<State>)> {
        children.sort_by(|(left, left_done), (right, right_done)| {
            self.worth(right_done)
                .cmp(&self.worth(left_done))
                .then_with(|| left.remaining.cmp(&right.remaining))
                .then_with(|| left.spaces.cmp(&right.spaces))
        });
        let mut kept: Vec<(State, Rc<State>)> = Vec::new();
        let mut seen = HashSet::new();
        for (child, done) in children {
            let signature = (child.remaining.clone(), child.spaces.clone());
            if seen.contains(&signature) {
                continue;
            }
            if kept.len() == width {
                self.pruned = true;
                break;
            }
            seen.insert(signature);
            kept.push((child, done));
        }
        kept
    }

    fn complete(&mut self, mut state: State) -> State {
        while let Some(next) = self.children(&state, 1).pop() {
            state = next;
        }
        state
    }

    /// The states after each of the `width` leading blocks of the next space that takes any.
    fn children(&mut self, state: &State, width: usize) -> Vec<State> {
        let mut spaces = state.spaces.clone();
        let room = self.room(state);
        if room.iter().all(|&count| count <= 0) {
            return Vec::new();
        }
        while let Some((space, high)) = self.next_space(&spaces) {
            if self.stopped || !(self.spend)() {
                self.stopped = true;
                return Vec::new();
            }
            let shapes = self.shapes(&space, &room);
            if !shapes.is_empty() {
                // A completion takes one block by design; only a pass that leaves some behind
                // has reason to widen.
                self.pruned |= width > 1 && shapes.len() > width;
                return self
                    .ranked(state, &space, high, shapes, width)
                    .iter()
                    .map(|shape| self.set(state, &spaces, &space, high, shape))
                    .collect();
            }
            spaces.retain(|other| *other != space);
        }
        Vec::new()
    }

    /// How many pieces of each type one block may take: stock, piece limit and payload.
    fn room(&self, state: &State) -> Vec<i64> {
        self.types
            .iter()
            .zip(&state.remaining)
            .map(|(block_type, &count)| {
                let mut room = count;
                if let Some(max_pieces) = self.rules.max_pieces {
                    room = room.min(max_pieces - state.pieces);
                }
                if let Some(max_weight) = self.rules.max_weight
                    && block_type.weight > 0
                {
                    room = room.min((max_weight - state.weight) / block_type.weight);
                }
                room
            })
            .collect()
    }

    /// The space nearest a container corner, and the axes on which that corner is the far one.
    /// The floor is always near: a block never hangs from the roof.
    fn next_space(&self, spaces: &[Bounds]) -> Option<(Bounds, [bool; 3])> {
        let [length, width, _] = self.rules.container;
        let space = *spaces.iter().min_by_key(|space| {
            let mut distances = [
                space[0].min(length - space[3]),
                space[1].min(width - space[4]),
                space[2],
            ];
            distances.sort_unstable();
            (distances, Reverse(volume_of(space)), **space)
        })?;
        Some((
            space,
            [
                length - space[3] < space[0],
                width - space[4] < space[1],
                false,
            ],
        ))
    }

    /// Every block that fills its lattice in some axis order without passing `room`.
    fn shapes(&self, space: &Bounds, room: &[i64]) -> Vec<Shape> {
        let mut shapes = Vec::new();
        for (type_index, (block_type, &limit)) in self.types.iter().zip(room).enumerate() {
            if limit <= 0 {
                continue;
            }
            for (form_index, form) in block_type.forms.iter().enumerate() {
                let fits =
                    [0, 1, 2].map(|axis| ((space[axis + 3] - space[axis]) / form[axis]).min(limit));
                if fits.contains(&0) {
                    continue;
                }
                let lattices = if product(fits) <= i128::from(limit) {
                    BTreeSet::from([fits])
                } else {
                    FILL_ORDERS
                        .iter()
                        .map(|order| filled(order, fits, limit))
                        .collect()
                };
                for counts in lattices {
                    let size = [0, 1, 2].map(|axis| counts[axis] * form[axis]);
                    shapes.push(Shape {
                        volume: Reverse(block_type.volume * product(counts)),
                        box_volume: product(size),
                        size,
                        type_index,
                        form_index,
                    });
                }
            }
        }
        shapes
    }

    /// The `width` leading `shapes`, by falling fitness, then in canonical order.
    ///
    /// The fitness is `V * C^4 * L^3 * N^-1/2` until 67.4 % of the container is loaded and
    /// `V * C^2 * L^1.5 * N^-1/2` after: `V` the pieces' volume, `C` the share of the block's
    /// surface on a wall or another block, `L` the space's length, width and height as far as
    /// the block and the remaining pieces can use them, multiplied, `N` the piece count. The
    /// exponents were chosen by measurement and are all halves, so twice the logarithm is a
    /// sum of whole multiples of [`log2_fixed`].
    fn ranked(
        &mut self,
        state: &State,
        space: &Bounds,
        high: [bool; 3],
        shapes: Vec<Shape>,
        width: usize,
    ) -> Vec<Shape> {
        let dense = state.volume * 1000 >= 674 * product(self.rules.container);
        let (contact_weight, usable_weight) = if dense { (4, 3) } else { (8, 6) };
        let reach = self.reach(&state.remaining);
        let size = [0, 1, 2].map(|axis| space[axis + 3] - space[axis]);
        let faces = self.faces(&state.blocks, space, high);
        let mut scored = shapes
            .into_iter()
            .map(|shape| {
                let mut contact = 0;
                for axis in 0..3 {
                    let section = [shape.size[(axis + 1) % 3], shape.size[(axis + 2) % 3]];
                    contact += covered(&faces[axis], section);
                    if shape.size[axis] == size[axis] {
                        contact += covered(&faces[axis + 3], section);
                    }
                }
                if contact == 0 {
                    return (true, Reverse(0), shape);
                }
                let usable = (0..3)
                    .map(|axis| {
                        let extent = shape.size[axis];
                        log2_fixed(i128::from(extent + reach.usable(axis, size[axis] - extent)))
                    })
                    .sum::<i64>();
                let [a, b, c] = shape.size.map(i128::from);
                let surface = 2 * (a * b + a * c + b * c);
                let pieces = shape.volume.0 / self.types[shape.type_index].volume;
                let fitness = 2 * log2_fixed(shape.volume.0)
                    + contact_weight * (log2_fixed(contact) - log2_fixed(surface))
                    + usable_weight * usable
                    - log2_fixed(pieces);
                (false, Reverse(fitness), shape)
            })
            .collect::<Vec<_>>();
        scored.sort_unstable();
        scored.truncate(width);
        scored.into_iter().map(|(_, _, shape)| shape).collect()
    }

    /// What lies against each side of `space`, the three sides a block is set on first.
    ///
    /// A block inside the space touches a far side only by reaching it, so these six planes
    /// hold every contact there can be.
    fn faces(&self, blocks: &[PlacedBlock], space: &Bounds, high: [bool; 3]) -> [Face; 6] {
        std::array::from_fn(|side| {
            let axis = side % 3;
            let at_high = high[axis] != (side >= 3);
            let plane = if at_high {
                space[axis + 3]
            } else {
                space[axis]
            };
            let wall = if at_high {
                self.rules.container[axis]
            } else {
                0
            };
            if plane == wall {
                return Face::Wall;
            }
            let touching = if at_high { axis } else { axis + 3 };
            Face::Blocks(
                blocks
                    .iter()
                    .filter(|block| block.bounds[touching] == plane)
                    .filter_map(|block| {
                        let [u1, u2] = from_corner(&block.bounds, space, high, (axis + 1) % 3)?;
                        let [v1, v2] = from_corner(&block.bounds, space, high, (axis + 2) % 3)?;
                        Some([u1, u2, v1, v2])
                    })
                    .collect(),
            )
        })
    }

    fn reach(&mut self, remaining: &[i64]) -> Rc<Reach> {
        let present = remaining.iter().map(|&count| count > 0).collect::<Vec<_>>();
        if let Some(known) = self.reaches.get(&present) {
            return Rc::clone(known);
        }
        let reach = Rc::new(self.reach_of(&present));
        if self.reaches.len() < REACH_MEMO_LIMIT {
            self.reaches.insert(present, Rc::clone(&reach));
        }
        reach
    }

    fn reach_of(&self, present: &[bool]) -> Reach {
        let lengths: [BTreeSet<i64>; 3] = std::array::from_fn(|axis| {
            self.types
                .iter()
                .zip(present)
                .filter(|(_, there)| **there)
                .flat_map(|(block_type, _)| block_type.forms.iter().map(move |form| form[axis]))
                .collect()
        });
        let divisors = [0, 1, 2].map(|axis| lengths[axis].iter().copied().fold(0, common_divisor));
        Reach {
            divisors,
            tables: std::array::from_fn(|axis| {
                let limit = self.rules.container[axis] / divisors[axis];
                (limit <= REACH_TABLE_LIMIT).then(|| {
                    let steps = lengths[axis]
                        .iter()
                        .map(|length| length / divisors[axis])
                        .collect::<Vec<_>>();
                    reachable_lengths(limit, &steps)
                })
            }),
            shortest: [0, 1, 2].map(|axis| lengths[axis].first().copied().unwrap_or(1)),
        }
    }

    fn set(
        &self,
        state: &State,
        spaces: &[Bounds],
        space: &Bounds,
        high: [bool; 3],
        shape: &Shape,
    ) -> State {
        let low = [0, 1, 2].map(|axis| {
            if high[axis] {
                space[axis + 3] - shape.size[axis]
            } else {
                space[axis]
            }
        });
        let bounds = [
            low[0],
            low[1],
            low[2],
            low[0] + shape.size[0],
            low[1] + shape.size[1],
            low[2] + shape.size[2],
        ];
        let block_type = &self.types[shape.type_index];
        let form = block_type.forms[shape.form_index];
        let counts = [0, 1, 2].map(|axis| shape.size[axis] / form[axis]);
        let pieces = counts[0] * counts[1] * counts[2];
        let mut remaining = state.remaining.clone();
        remaining[shape.type_index] -= pieces;
        let mut blocks = state.blocks.clone();
        blocks.push(PlacedBlock {
            type_index: shape.type_index,
            form_index: shape.form_index,
            counts,
            bounds,
        });
        State {
            spaces: carve(spaces, &bounds, self.shortest),
            remaining,
            blocks,
            pieces: state.pieces + pieces,
            volume: state.volume + shape.volume.0,
            weight: state.weight + pieces * block_type.weight,
        }
    }
}

/// An index into a table of at most `REACH_TABLE_LIMIT + 1` lengths, which are never negative.
fn to_index(length: i64) -> usize {
    usize::try_from(length).expect("a tabled length is small and not negative")
}

fn product(extents: Extents) -> i128 {
    extents.iter().map(|&extent| i128::from(extent)).product()
}

fn volume_of(space: &Bounds) -> i128 {
    product([0, 1, 2].map(|axis| space[axis + 3] - space[axis]))
}

fn common_divisor(first: i64, second: i64) -> i64 {
    if second == 0 {
        first
    } else {
        common_divisor(second, first % second)
    }
}

/// The lattice that fills its axes in `order`, each as far as `limit` pieces allow.
fn filled(order: &[usize; 3], fits: Extents, mut limit: i64) -> Extents {
    let mut counts = [0; 3];
    for &axis in order {
        counts[axis] = fits[axis].min(limit);
        limit /= counts[axis];
    }
    counts
}

/// A block's extent along `axis` inside `space`, from the corner a block is set in.
fn from_corner(block: &Bounds, space: &Bounds, high: [bool; 3], axis: usize) -> Option<[i64; 2]> {
    let start = block[axis].max(space[axis]);
    let end = block[axis + 3].min(space[axis + 3]);
    if start >= end {
        return None;
    }
    Some(if high[axis] {
        [space[axis + 3] - end, space[axis + 3] - start]
    } else {
        [start - space[axis], end - space[axis]]
    })
}

/// The area of a `section` set in the corner that lies on `face`, whose rectangles never overlap.
fn covered(face: &Face, section: [i64; 2]) -> i128 {
    match face {
        Face::Wall => i128::from(section[0]) * i128::from(section[1]),
        Face::Blocks(rectangles) => rectangles
            .iter()
            .filter(|[u1, _, v1, _]| *u1 < section[0] && *v1 < section[1])
            .map(|[u1, u2, v1, v2]| {
                i128::from(u2.min(&section[0]) - u1) * i128::from(v2.min(&section[1]) - v1)
            })
            .sum(),
    }
}

/// The maximal free spaces left once `block` is taken, sorted, without the slabs too thin for
/// any piece. The spaces that `block` misses cannot contain each other, so only the new slabs
/// are checked: O(new * S).
fn carve(spaces: &[Bounds], block: &Bounds, shortest: Extents) -> Vec<Bounds> {
    let mut left = Vec::with_capacity(spaces.len() + 6);
    let mut slabs = Vec::new();
    for space in spaces {
        if (0..3).any(|axis| space[axis] >= block[axis + 3] || block[axis] >= space[axis + 3]) {
            left.push(*space);
            continue;
        }
        for axis in 0..3 {
            if block[axis] - space[axis] >= shortest[axis] {
                let mut slab = *space;
                slab[axis + 3] = block[axis];
                slabs.push(slab);
            }
            if space[axis + 3] - block[axis + 3] >= shortest[axis] {
                let mut slab = *space;
                slab[axis] = block[axis + 3];
                slabs.push(slab);
            }
        }
    }
    slabs.sort_unstable();
    slabs.dedup();
    let missed = left.len();
    for slab in &slabs {
        let contained = left[..missed]
            .iter()
            .chain(&slabs)
            .any(|other| other != slab && contains(other, slab));
        if !contained {
            left.push(*slab);
        }
    }
    if left.len() > MAX_SPACES {
        left.sort_unstable_by_key(|space| (Reverse(volume_of(space)), *space));
        left.truncate(MAX_SPACES);
    }
    left.sort_unstable();
    left
}

fn contains(outer: &Bounds, inner: &Bounds) -> bool {
    (0..3).all(|axis| outer[axis] <= inner[axis] && inner[axis + 3] <= outer[axis + 3])
}

#[cfg(test)]
mod tests {
    use super::*;

    const CONTAINER: Extents = [587, 233, 220];
    const CARTONS: [([i64; 3], i64); 3] =
        [([108, 76, 30], 40), ([110, 43, 25], 33), ([92, 81, 55], 39)];

    fn carton([a, b, c]: Extents, count: i64, weight: i64) -> BlockType {
        BlockType {
            forms: vec![
                [a, b, c],
                [a, c, b],
                [b, a, c],
                [b, c, a],
                [c, a, b],
                [c, b, a],
            ],
            volume: product([a, b, c]),
            weight,
            count,
        }
    }

    fn rules(container: Extents) -> LoadRules {
        LoadRules {
            container,
            max_pieces: None,
            max_weight: None,
            by_volume: true,
        }
    }

    fn search(rules: &LoadRules, types: &[BlockType], nodes: usize) -> (Vec<PlacedBlock>, usize) {
        let mut spent = 0;
        let blocks = BlockBeamSearch::new(rules, types, || {
            let left = spent < nodes;
            spent += usize::from(left);
            left
        })
        .run();
        (blocks, spent)
    }

    fn cartons(weight: i64) -> Vec<BlockType> {
        CARTONS
            .iter()
            .map(|&(size, count)| carton(size, count, weight))
            .collect()
    }

    fn summary(blocks: &[PlacedBlock]) -> Vec<[i64; 8]> {
        blocks
            .iter()
            .map(|block| {
                let [nx, ny, nz] = block.counts;
                let [x, y, z, ..] = block.bounds;
                [
                    block.type_index as i64,
                    block.form_index as i64,
                    nx,
                    ny,
                    nz,
                    x,
                    y,
                    z,
                ]
            })
            .collect()
    }

    fn pieces(blocks: &[PlacedBlock]) -> i128 {
        blocks.iter().map(|block| product(block.counts)).sum()
    }

    #[test]
    fn the_fixed_logarithm_has_the_same_bits_in_every_language() {
        for (value, expected) in [
            (1, 0),
            (2, 1 << 16),
            (3, 103_872),
            (1000, 653_117),
            (1 << 100, 100 << 16),
            (10_i128.pow(30), 6_531_176),
        ] {
            assert_eq!(log2_fixed(value), expected, "{value}");
        }
    }

    #[test]
    fn reachable_lengths_repeat_and_mix_pieces() {
        assert_eq!(
            reachable_lengths(11, &[3, 5]),
            [0, 0, 0, 3, 3, 5, 6, 6, 8, 9, 10, 11]
        );
    }

    // `test_block_beam.py` pins the same loads, so the two searches cannot drift apart.
    #[test]
    fn the_loads_the_python_engine_pins_too() {
        let (free, _) = search(&rules(CONTAINER), &cartons(1), 2000);
        assert_eq!(
            summary(&free),
            [
                [2, 0, 6, 1, 4, 0, 0, 0],
                [2, 2, 3, 1, 4, 0, 141, 0],
                [1, 3, 2, 6, 2, 501, 83, 0],
                [0, 5, 1, 1, 2, 557, 0, 0],
                [0, 3, 6, 2, 2, 0, 81, 0],
                [2, 4, 3, 1, 1, 336, 141, 0],
                [0, 3, 1, 3, 2, 243, 143, 0],
                [0, 3, 2, 3, 1, 349, 143, 81],
                [1, 3, 1, 2, 2, 458, 81, 0],
                [0, 5, 1, 1, 1, 319, 157, 81],
                [0, 0, 1, 1, 1, 393, 157, 189],
            ]
        );
        let by_count = LoadRules {
            max_weight: Some(500),
            by_volume: false,
            ..rules(CONTAINER)
        };
        let (limited, _) = search(&by_count, &cartons(9), 700);
        assert_eq!(
            summary(&limited),
            [
                [2, 2, 7, 1, 4, 0, 0, 0],
                [2, 5, 10, 1, 1, 0, 152, 0],
                [0, 4, 1, 1, 2, 557, 125, 0],
                [0, 3, 7, 2, 1, 0, 92, 0],
                [2, 0, 1, 1, 1, 0, 152, 92],
            ]
        );
        let types = [
            carton([9973, 20, 20], 9, 1),
            carton([7919, 40, 13], 21, 1),
            carton([5003, 31, 9], 60, 1),
        ];
        let (untabled, _) = search(&rules([99_991, 40, 40]), &types, 300);
        assert_eq!(
            summary(&untabled),
            [
                [0, 0, 2, 2, 2, 0, 0, 0],
                [1, 1, 7, 3, 1, 44_558, 0, 0],
                [2, 0, 4, 1, 4, 19_946, 0, 0],
                [2, 1, 4, 1, 1, 19_946, 31, 0],
            ]
        );
    }

    #[test]
    fn more_nodes_never_return_a_worse_load() {
        let rules = rules(CONTAINER);
        let types = cartons(1);
        let loads = [0, 1, 3, 10, 40, 200, 1000, 4000].map(|nodes| {
            let (blocks, spent) = search(&rules, &types, nodes);
            assert!(spent <= nodes);
            blocks
                .iter()
                .map(|block| volume_of(&block.bounds))
                .sum::<i128>()
        });
        assert!(loads.is_sorted());
        assert!(loads[7] > loads[4]);
    }

    #[test]
    fn the_piece_and_payload_limits_hold() {
        let by_pieces = LoadRules {
            max_pieces: Some(17),
            ..rules(CONTAINER)
        };
        assert_eq!(pieces(&search(&by_pieces, &cartons(1), 300).0), 17);
        let by_weight = LoadRules {
            max_weight: Some(100),
            ..rules(CONTAINER)
        };
        assert_eq!(pieces(&search(&by_weight, &cartons(7), 300).0), 14);
    }

    #[test]
    fn a_search_that_met_every_state_ends_by_itself() {
        let types = [BlockType {
            forms: vec![[6, 10, 10]],
            volume: 600,
            weight: 1,
            count: 3,
        }];
        let (blocks, spent) = search(&rules([10, 10, 10]), &types, 100_000);
        assert_eq!(pieces(&blocks), 1);
        assert!(spent < 20);
    }

    #[test]
    fn a_small_load_of_two_types_ends_by_itself_too() {
        let types = [carton([6, 5, 4], 2, 1), carton([7, 3, 2], 2, 1)];
        let limited = LoadRules {
            max_pieces: Some(3),
            ..rules([10, 9, 8])
        };
        let (blocks, spent) = search(&limited, &types, 1_000_000);
        assert_eq!(pieces(&blocks), 3);
        assert!(spent < 1_000_000);
    }

    #[test]
    fn a_crowded_container_keeps_its_largest_spaces() {
        let spaces = (0..300)
            .map(|index| [index, 0, 0, index + 1, 301 - index, 1])
            .collect::<Vec<_>>();
        let left = carve(&spaces, &[1000, 1000, 1000, 1001, 1001, 1001], [1, 1, 1]);
        assert_eq!(left, spaces[..MAX_SPACES]);
    }
}
