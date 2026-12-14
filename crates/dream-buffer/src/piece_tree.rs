//! Height-balanced B-tree piece table (`PieceTree`) for O(log P) sequential and
//! scattered edits on `>64 MiB` / multi-GiB disk-backed files.
//!
//! - Coalesces adjacent contiguous `Piece::Disk` spans (O(1) undo/delete hygiene).
//! - Merges adjacent small `Piece::Mem` spans up to `MAX_MEM_MERGE_BYTES` (4 KiB),
//!   collapsing 20,000 sequential 1-byte appends into ~5 pieces while never copying
//!   multi-KiB / multi-MiB `Arc<[u8]>` buffers (preserving 1.0× dirty-cap RSS).
//! - Uses leaf/internal hysteresis (`LEAF_MIN_PIECES = 16`, `LEAF_MAX_PIECES = 64`)
//!   to prevent split/merge ping-pong thrashing at boundaries.
//! - Caches `(byte_len, mem_bytes, piece_count)` in every node for O(1) length and
//!   dirty-memory accounting.

use std::sync::Arc;

/// Maximum pieces stored in a single B-tree leaf before splitting in half.
const LEAF_MAX_PIECES: usize = 64;
/// Hysteresis lower bound for rebalancing sibling leaves during joins.
const LEAF_MIN_PIECES: usize = 16;
/// Maximum children stored in a single internal node before splitting in half.
const INTERNAL_MAX_CHILDREN: usize = 32;
/// Hysteresis lower bound for rebalancing sibling internal nodes during joins.
const INTERNAL_MIN_CHILDREN: usize = 8;
/// Maximum combined byte size for merging two adjacent `Piece::Mem` spans (4 KiB).
/// Keeps multi-KiB / multi-MiB inserts zero-copy while coalescing keystroke typing.
pub(crate) const MAX_MEM_MERGE_BYTES: usize = 4096;

#[derive(Debug, Clone)]
pub(crate) enum Piece {
    /// Untouched byte span in the currently open backing file (0 RAM).
    Disk { offset: u64, len: usize },
    /// Edited byte span in RAM (counted toward `MAX_DIRTY_MEMORY_BYTES`).
    Mem(Arc<[u8]>),
}

impl Piece {
    #[inline]
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::Disk { len, .. } => *len,
            Self::Mem(b) => b.len(),
        }
    }

    #[inline]
    pub(crate) fn mem_bytes(&self) -> usize {
        match self {
            Self::Disk { .. } => 0,
            Self::Mem(b) => b.len(),
        }
    }

    pub(crate) fn slice(&self, start: usize, end: usize) -> Self {
        match self {
            Self::Disk { offset, .. } => Self::Disk {
                offset: offset + start as u64,
                len: end - start,
            },
            Self::Mem(b) => {
                if start == 0 && end == b.len() {
                    Self::Mem(Arc::clone(b))
                } else {
                    Self::Mem(Arc::from(&b[start..end]))
                }
            }
        }
    }

    #[inline]
    fn can_merge_pair(left: &Self, right: &Self) -> bool {
        match (left, right) {
            (
                Self::Disk {
                    offset: lo,
                    len: ll,
                },
                Self::Disk { offset: ro, .. },
            ) => *lo + *ll as u64 == *ro,
            (Self::Mem(lb), Self::Mem(rb)) => {
                lb.len().saturating_add(rb.len()) <= MAX_MEM_MERGE_BYTES
            }
            _ => false,
        }
    }

    /// Merges `right` onto the end of `self` if contiguous `Disk` or `Mem` with
    /// combined length `<= MAX_MEM_MERGE_BYTES`.
    fn try_merge_append(&mut self, right: &Self) -> bool {
        match (self, right) {
            (
                Self::Disk {
                    offset: lo,
                    len: ll,
                },
                Self::Disk {
                    offset: ro,
                    len: rl,
                },
            ) if *lo + *ll as u64 == *ro => {
                *ll += *rl;
                true
            }
            (Self::Mem(lb), Self::Mem(rb))
                if lb.len().saturating_add(rb.len()) <= MAX_MEM_MERGE_BYTES =>
            {
                let mut combined = Vec::with_capacity(lb.len() + rb.len());
                combined.extend_from_slice(lb);
                combined.extend_from_slice(rb);
                *lb = Arc::from(combined);
                true
            }
            _ => false,
        }
    }

    /// Merges `left` onto the front of `self` if contiguous `Disk` or `Mem` with
    /// combined length `<= MAX_MEM_MERGE_BYTES`.
    fn try_merge_prepend(&mut self, left: &Self) -> bool {
        match (left, self) {
            (
                Self::Disk {
                    offset: lo,
                    len: ll,
                },
                Self::Disk {
                    offset: ro,
                    len: rl,
                },
            ) if *lo + *ll as u64 == *ro => {
                *ro = *lo;
                *rl += *ll;
                true
            }
            (Self::Mem(lb), Self::Mem(rb))
                if lb.len().saturating_add(rb.len()) <= MAX_MEM_MERGE_BYTES =>
            {
                let mut combined = Vec::with_capacity(lb.len() + rb.len());
                combined.extend_from_slice(lb);
                combined.extend_from_slice(rb);
                *rb = Arc::from(combined);
                true
            }
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct PieceSummary {
    byte_len: u64,
    mem_bytes: usize,
    piece_count: usize,
}

impl PieceSummary {
    #[inline]
    fn of_piece(p: &Piece) -> Self {
        Self {
            byte_len: p.len() as u64,
            mem_bytes: p.mem_bytes(),
            piece_count: 1,
        }
    }

    #[inline]
    fn add_assign(&mut self, other: Self) {
        self.byte_len = self.byte_len.saturating_add(other.byte_len);
        self.mem_bytes = self.mem_bytes.saturating_add(other.mem_bytes);
        self.piece_count = self.piece_count.saturating_add(other.piece_count);
    }

    fn from_pieces(pieces: &[Piece]) -> Self {
        let mut s = Self::default();
        for p in pieces {
            s.add_assign(Self::of_piece(p));
        }
        s
    }

    fn from_nodes(children: &[PieceNode]) -> Self {
        let mut s = Self::default();
        for c in children {
            s.add_assign(c.summary());
        }
        s
    }
}

#[derive(Debug, Clone)]
enum PieceNode {
    Leaf {
        pieces: Vec<Piece>,
        summary: PieceSummary,
    },
    Internal {
        height: u8,
        children: Vec<PieceNode>,
        summary: PieceSummary,
    },
}

enum JoinResult {
    Single(PieceNode),
    Split(PieceNode, PieceNode),
}

impl PieceNode {
    #[inline]
    fn height(&self) -> u8 {
        match self {
            Self::Leaf { .. } => 0,
            Self::Internal { height, .. } => *height,
        }
    }

    #[inline]
    fn summary(&self) -> PieceSummary {
        match self {
            Self::Leaf { summary, .. } | Self::Internal { summary, .. } => *summary,
        }
    }

    fn leaf(pieces: Vec<Piece>) -> Option<Self> {
        if pieces.is_empty() {
            return None;
        }
        let summary = PieceSummary::from_pieces(&pieces);
        Some(Self::Leaf { pieces, summary })
    }

    fn internal(mut children: Vec<PieceNode>) -> Option<Self> {
        match children.len() {
            0 => None,
            1 => children.pop(),
            _ => {
                let height = children[0].height() + 1;
                let summary = PieceSummary::from_nodes(&children);
                Some(Self::Internal {
                    height,
                    children,
                    summary,
                })
            }
        }
    }

    fn rightmost_piece(&self) -> &Piece {
        match self {
            Self::Leaf { pieces, .. } => pieces.last().expect("non-empty leaf"),
            Self::Internal { children, .. } => {
                children.last().expect("non-empty internal").rightmost_piece()
            }
        }
    }

    fn leftmost_piece(&self) -> &Piece {
        match self {
            Self::Leaf { pieces, .. } => pieces.first().expect("non-empty leaf"),
            Self::Internal { children, .. } => {
                children.first().expect("non-empty internal").leftmost_piece()
            }
        }
    }

    fn try_merge_rightmost(&mut self, right: &Piece) -> bool {
        match self {
            Self::Leaf { pieces, summary } => {
                if let Some(last) = pieces.last_mut()
                    && last.try_merge_append(right)
                {
                    summary.byte_len += right.len() as u64;
                    summary.mem_bytes += right.mem_bytes();
                    return true;
                }
                false
            }
            Self::Internal {
                children, summary, ..
            } => {
                if let Some(last) = children.last_mut()
                    && last.try_merge_rightmost(right)
                {
                    summary.byte_len += right.len() as u64;
                    summary.mem_bytes += right.mem_bytes();
                    return true;
                }
                false
            }
        }
    }

    fn try_merge_leftmost(&mut self, left: &Piece) -> bool {
        match self {
            Self::Leaf { pieces, summary } => {
                if let Some(first) = pieces.first_mut()
                    && first.try_merge_prepend(left)
                {
                    summary.byte_len += left.len() as u64;
                    summary.mem_bytes += left.mem_bytes();
                    return true;
                }
                false
            }
            Self::Internal {
                children, summary, ..
            } => {
                if let Some(first) = children.first_mut()
                    && first.try_merge_leftmost(left)
                {
                    summary.byte_len += left.len() as u64;
                    summary.mem_bytes += left.mem_bytes();
                    return true;
                }
                false
            }
        }
    }

    fn pop_rightmost(self) -> (Option<Self>, Piece) {
        match self {
            Self::Leaf { mut pieces, .. } => {
                let p = pieces.pop().expect("non-empty leaf");
                (Self::leaf(pieces), p)
            }
            Self::Internal { mut children, .. } => {
                let last = children.pop().expect("non-empty internal");
                let (new_last, p) = last.pop_rightmost();
                let left = Self::internal(children);
                (concat_opt(left, new_last), p)
            }
        }
    }

    fn collect_into(&self, out: &mut Vec<Piece>) {
        match self {
            Self::Leaf { pieces, .. } => out.extend(pieces.iter().cloned()),
            Self::Internal { children, .. } => {
                for c in children {
                    c.collect_into(out);
                }
            }
        }
    }

    fn read_spans_into(&self, offset: u64, end: u64, out: &mut Vec<Piece>) {
        if offset >= end {
            return;
        }
        match self {
            Self::Leaf { pieces, .. } => {
                let mut cursor = 0u64;
                for p in pieces {
                    let plen = p.len() as u64;
                    let p_end = cursor + plen;
                    if p_end > offset && cursor < end {
                        let lo = offset.saturating_sub(cursor) as usize;
                        let hi = (end.min(p_end) - cursor) as usize;
                        out.push(p.slice(lo, hi));
                    }
                    cursor = p_end;
                    if cursor >= end {
                        break;
                    }
                }
            }
            Self::Internal { children, .. } => {
                let mut cursor = 0u64;
                for c in children {
                    let clen = c.summary().byte_len;
                    let c_end = cursor + clen;
                    if c_end > offset && cursor < end {
                        let sub_lo = offset.saturating_sub(cursor);
                        let sub_hi = end.min(c_end) - cursor;
                        c.read_spans_into(sub_lo, sub_hi, out);
                    }
                    cursor = c_end;
                    if cursor >= end {
                        break;
                    }
                }
            }
        }
    }
}

fn split_at_node(node: PieceNode, offset: u64) -> (Option<PieceNode>, Option<PieceNode>) {
    let total = node.summary().byte_len;
    if offset == 0 {
        return (None, Some(node));
    }
    if offset >= total {
        return (Some(node), None);
    }
    match node {
        PieceNode::Leaf { pieces, .. } => {
            let mut left = Vec::new();
            let mut right = Vec::new();
            let mut cursor = 0u64;
            for p in pieces {
                let plen = p.len() as u64;
                let p_end = cursor + plen;
                if p_end <= offset {
                    left.push(p);
                } else if cursor >= offset {
                    right.push(p);
                } else {
                    let cut = (offset - cursor) as usize;
                    if cut > 0 {
                        left.push(p.slice(0, cut));
                    }
                    if cut < p.len() {
                        right.push(p.slice(cut, p.len()));
                    }
                }
                cursor = p_end;
            }
            (PieceNode::leaf(left), PieceNode::leaf(right))
        }
        PieceNode::Internal { children, .. } => {
            let mut left_children = Vec::new();
            let mut right_children = Vec::new();
            let mut mid_split: Option<(Option<PieceNode>, Option<PieceNode>)> = None;
            let mut cursor = 0u64;
            for c in children {
                let clen = c.summary().byte_len;
                let c_end = cursor + clen;
                if mid_split.is_none() {
                    if c_end <= offset {
                        left_children.push(c);
                    } else if cursor >= offset {
                        right_children.push(c);
                    } else {
                        mid_split = Some(split_at_node(c, offset - cursor));
                    }
                } else {
                    right_children.push(c);
                }
                cursor = c_end;
            }
            let (mid_l, mid_r) = mid_split.unwrap_or((None, None));
            let left = concat_opt(PieceNode::internal(left_children), mid_l);
            let right = concat_opt(mid_r, PieceNode::internal(right_children));
            (left, right)
        }
    }
}

fn join_equal_height(left: PieceNode, right: PieceNode) -> JoinResult {
    debug_assert_eq!(left.height(), right.height());
    match (left, right) {
        (
            PieceNode::Leaf {
                pieces: mut lp, ..
            },
            PieceNode::Leaf { pieces: rp, .. },
        ) => {
            let total = lp.len() + rp.len();
            if total <= LEAF_MAX_PIECES {
                lp.extend(rp);
                JoinResult::Single(PieceNode::leaf(lp).expect("non-empty leaf"))
            } else if lp.len() < LEAF_MIN_PIECES || rp.len() < LEAF_MIN_PIECES {
                lp.extend(rp);
                let mid = lp.len() / 2;
                let right_half = lp.split_off(mid);
                JoinResult::Split(
                    PieceNode::leaf(lp).expect("non-empty left half"),
                    PieceNode::leaf(right_half).expect("non-empty right half"),
                )
            } else {
                JoinResult::Split(
                    PieceNode::leaf(lp).expect("non-empty left"),
                    PieceNode::leaf(rp).expect("non-empty right"),
                )
            }
        }
        (
            PieceNode::Internal {
                children: mut lc, ..
            },
            PieceNode::Internal { children: rc, .. },
        ) => {
            let total = lc.len() + rc.len();
            if total <= INTERNAL_MAX_CHILDREN {
                lc.extend(rc);
                JoinResult::Single(PieceNode::internal(lc).expect("non-empty internal"))
            } else if lc.len() < INTERNAL_MIN_CHILDREN || rc.len() < INTERNAL_MIN_CHILDREN {
                lc.extend(rc);
                let mid = lc.len() / 2;
                let right_half = lc.split_off(mid);
                JoinResult::Split(
                    PieceNode::internal(lc).expect("non-empty left half"),
                    PieceNode::internal(right_half).expect("non-empty right half"),
                )
            } else {
                JoinResult::Split(
                    PieceNode::internal(lc).expect("non-empty left"),
                    PieceNode::internal(rc).expect("non-empty right"),
                )
            }
        }
        _ => unreachable!("equal heights must match node variants"),
    }
}

fn finish_internal_join(mut children: Vec<PieceNode>) -> JoinResult {
    if children.len() <= INTERNAL_MAX_CHILDREN {
        JoinResult::Single(PieceNode::internal(children).expect("non-empty internal"))
    } else {
        let mid = children.len() / 2;
        let right_half = children.split_off(mid);
        JoinResult::Split(
            PieceNode::internal(children).expect("non-empty left half"),
            PieceNode::internal(right_half).expect("non-empty right half"),
        )
    }
}

fn merge_right(left: PieceNode, right: PieceNode, height_diff: u8) -> JoinResult {
    let PieceNode::Internal { mut children, .. } = left else {
        unreachable!("height_diff > 0 requires Internal node");
    };
    let last = children.pop().expect("non-empty internal");
    let joined = if height_diff == 1 {
        join_equal_height(last, right)
    } else {
        merge_right(last, right, height_diff - 1)
    };
    match joined {
        JoinResult::Single(n) => children.push(n),
        JoinResult::Split(a, b) => {
            children.push(a);
            children.push(b);
        }
    }
    finish_internal_join(children)
}

fn merge_left(left: PieceNode, right: PieceNode, height_diff: u8) -> JoinResult {
    let PieceNode::Internal { mut children, .. } = right else {
        unreachable!("height_diff > 0 requires Internal node");
    };
    let first = children.remove(0);
    let joined = if height_diff == 1 {
        join_equal_height(left, first)
    } else {
        merge_left(left, first, height_diff - 1)
    };
    match joined {
        JoinResult::Single(n) => children.insert(0, n),
        JoinResult::Split(a, b) => {
            children.insert(0, b);
            children.insert(0, a);
        }
    }
    finish_internal_join(children)
}

fn concat_nodes(left: PieceNode, right: PieceNode) -> PieceNode {
    let ha = left.height();
    let hb = right.height();
    let res = if ha == hb {
        join_equal_height(left, right)
    } else if ha > hb {
        merge_right(left, right, ha - hb)
    } else {
        merge_left(left, right, hb - ha)
    };
    match res {
        JoinResult::Single(n) => n,
        JoinResult::Split(a, b) => PieceNode::internal(vec![a, b]).expect("two children"),
    }
}

fn concat_opt(left: Option<PieceNode>, right: Option<PieceNode>) -> Option<PieceNode> {
    match (left, right) {
        (None, r) => r,
        (l, None) => l,
        (Some(l), Some(r)) => Some(concat_nodes(l, r)),
    }
}

fn coalesce_vec(pieces: Vec<Piece>) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::with_capacity(pieces.len());
    for p in pieces {
        if p.len() == 0 {
            continue;
        }
        if let Some(last) = out.last_mut()
            && last.try_merge_append(&p)
        {
            continue;
        }
        out.push(p);
    }
    out
}

#[derive(Debug, Clone, Default)]
pub(crate) struct PieceTree {
    root: Option<PieceNode>,
}

impl PieceTree {
    pub(crate) fn from_pieces(pieces: Vec<Piece>) -> Self {
        let coalesced = coalesce_vec(pieces);
        let mut root: Option<PieceNode> = None;
        let mut iter = coalesced.into_iter();
        loop {
            let chunk: Vec<Piece> = iter.by_ref().take(LEAF_MAX_PIECES).collect();
            if chunk.is_empty() {
                break;
            }
            root = concat_opt(root, PieceNode::leaf(chunk));
        }
        Self { root }
    }

    #[inline]
    pub(crate) fn byte_len(&self) -> u64 {
        self.root.as_ref().map_or(0, |n| n.summary().byte_len)
    }

    #[inline]
    pub(crate) fn mem_bytes(&self) -> usize {
        self.root.as_ref().map_or(0, |n| n.summary().mem_bytes)
    }

    #[inline]
    pub(crate) fn piece_count(&self) -> usize {
        self.root.as_ref().map_or(0, |n| n.summary().piece_count)
    }

    pub(crate) fn collect_pieces(&self) -> Vec<Piece> {
        let mut out = Vec::with_capacity(self.piece_count());
        if let Some(ref root) = self.root {
            root.collect_into(&mut out);
        }
        out
    }

    /// Returns the piece slices covering `[logical_offset, logical_offset + len)`
    /// in O(log P + overlapping pieces).
    pub(crate) fn read_spans(&self, logical_offset: u64, len: usize) -> Vec<Piece> {
        let mut out = Vec::new();
        let Some(ref root) = self.root else {
            return out;
        };
        let end = logical_offset
            .saturating_add(len as u64)
            .min(root.summary().byte_len);
        if logical_offset < end {
            root.read_spans_into(logical_offset, end, &mut out);
        }
        out
    }

    /// Replaces logical byte range `start..end` with `replacement` in O(log P),
    /// coalescing adjacent contiguous `Disk` spans and adjacent small `Mem` spans
    /// (`<= 4 KiB`), and returning the exact removed `Vec<Piece>`.
    pub(crate) fn splice(&mut self, start: usize, end: usize, replacement: Vec<Piece>) -> Vec<Piece> {
        let mut repl = coalesce_vec(replacement);
        let root = self.root.take();

        let (left_and_del, mut suffix) = match root {
            Some(r) => split_at_node(r, end as u64),
            None => (None, None),
        };
        let (mut prefix, deleted_node) = match left_and_del {
            Some(r) => split_at_node(r, start as u64),
            None => (None, None),
        };

        let mut deleted = Vec::new();
        if let Some(del) = deleted_node {
            del.collect_into(&mut deleted);
        }

        // Coalesce left seam (prefix rightmost <-> repl[0])
        while !repl.is_empty() {
            if let Some(ref mut pref) = prefix
                && pref.try_merge_rightmost(&repl[0])
            {
                repl.remove(0);
            } else {
                break;
            }
        }
        // Coalesce right seam (repl.last() <-> suffix leftmost)
        while !repl.is_empty() {
            if let Some(ref mut suff) = suffix
                && suff.try_merge_leftmost(repl.last().expect("non-empty repl"))
            {
                repl.pop();
            } else {
                break;
            }
        }
        // If replacement was empty (or completely absorbed), coalesce prefix <-> suffix seam
        if repl.is_empty() && prefix.is_some() && suffix.is_some() {
            let pref = prefix.take().unwrap();
            let suff = suffix.take().unwrap();
            if Piece::can_merge_pair(pref.rightmost_piece(), suff.leftmost_piece()) {
                let (new_pref, popped) = pref.pop_rightmost();
                let mut suff_mut = suff;
                let merged = suff_mut.try_merge_leftmost(&popped);
                debug_assert!(merged);
                prefix = new_pref;
                suffix = Some(suff_mut);
            } else {
                prefix = Some(pref);
                suffix = Some(suff);
            }
        }

        let mid = Self::from_pieces(repl).root;
        self.root = concat_opt(concat_opt(prefix, mid), suffix);
        deleted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn materialize(tree: &PieceTree, disk: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(tree.byte_len() as usize);
        for p in tree.collect_pieces() {
            match p {
                Piece::Disk { offset, len } => {
                    out.extend_from_slice(&disk[offset as usize..offset as usize + len]);
                }
                Piece::Mem(b) => out.extend_from_slice(&b),
            }
        }
        out
    }

    fn assert_invariants(tree: &PieceTree) {
        let pieces = tree.collect_pieces();
        let sum_len: u64 = pieces.iter().map(|p| p.len() as u64).sum();
        let sum_mem: usize = pieces.iter().map(Piece::mem_bytes).sum();
        assert_eq!(tree.byte_len(), sum_len);
        assert_eq!(tree.mem_bytes(), sum_mem);
        assert_eq!(tree.piece_count(), pieces.len());
    }

    #[test]
    fn test_piece_tree_20k_sequential_appends_merge_and_stay_tiny() {
        let disk = vec![b'D'; 64 * 1024];
        let mut tree = PieceTree::from_pieces(vec![Piece::Disk {
            offset: 0,
            len: disk.len(),
        }]);
        for i in 0..20_000usize {
            let end = tree.byte_len() as usize;
            let b = [b'a' + (i % 26) as u8];
            tree.splice(end, end, vec![Piece::Mem(Arc::from(&b[..]))]);
        }
        assert_invariants(&tree);
        assert_eq!(tree.byte_len(), (disk.len() + 20_000) as u64);
        assert_eq!(tree.mem_bytes(), 20_000);
        // 1 Disk piece + ceil(20000 / 4096) = 5 Mem pieces -> 6 pieces total!
        assert!(
            tree.piece_count() <= 8,
            "expected <= 8 merged pieces after 20k appends, got {}",
            tree.piece_count()
        );
    }

    #[test]
    fn test_piece_tree_alternating_insert_delete_no_fragmentation() {
        let disk = vec![b'X'; 100_000];
        let mut tree = PieceTree::from_pieces(vec![Piece::Disk {
            offset: 0,
            len: disk.len(),
        }]);
        for _ in 0..5_000 {
            tree.splice(50_000, 50_000, vec![Piece::Mem(Arc::from(&b"Z"[..]))]);
            tree.splice(50_000, 50_001, Vec::new());
        }
        assert_invariants(&tree);
        assert_eq!(tree.piece_count(), 1);
        assert_eq!(tree.mem_bytes(), 0);
        assert_eq!(materialize(&tree, &disk), disk);
    }

    #[test]
    fn test_piece_tree_scattered_fuzz_matches_vec_model() {
        let disk: Vec<u8> = (0..10_000usize).map(|i| b'a' + (i % 26) as u8).collect();
        let mut model = disk.clone();
        let mut tree = PieceTree::from_pieces(vec![Piece::Disk {
            offset: 0,
            len: disk.len(),
        }]);

        let mut seed: u64 = 0x9E37_79B9_7F4A_7C15;
        let mut next_rand = || -> usize {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
            (seed >> 33) as usize
        };

        for step in 0..3_000 {
            let len = model.len();
            let start = if len == 0 { 0 } else { next_rand() % (len + 1) };
            let max_del = (len - start).min(64);
            let del = if max_del == 0 { 0 } else { next_rand() % (max_del + 1) };
            let ins_len = next_rand() % 32;
            let ins: Vec<u8> = (0..ins_len)
                .map(|j| b'A' + ((step + j) % 26) as u8)
                .collect();

            let repl = if ins.is_empty() {
                Vec::new()
            } else {
                vec![Piece::Mem(Arc::from(ins.as_slice()))]
            };
            let removed = tree.splice(start, start + del, repl);
            let removed_len: usize = removed.iter().map(Piece::len).sum();
            assert_eq!(removed_len, del);

            model.splice(start..start + del, ins);
            assert_eq!(tree.byte_len() as usize, model.len());
            if step % 250 == 0 {
                assert_invariants(&tree);
                assert_eq!(materialize(&tree, &disk), model);
            }
        }
        assert_invariants(&tree);
        assert_eq!(materialize(&tree, &disk), model);

        // Verify read_spans matches model across random slices
        for _ in 0..100 {
            let len = model.len();
            let lo = next_rand() % len;
            let take = (next_rand() % 512).min(len - lo);
            let spans = tree.read_spans(lo as u64, take);
            let mut got = Vec::new();
            for p in spans {
                match p {
                    Piece::Disk { offset, len } => {
                        got.extend_from_slice(&disk[offset as usize..offset as usize + len]);
                    }
                    Piece::Mem(b) => got.extend_from_slice(&b),
                }
            }
            assert_eq!(got, model[lo..lo + take]);
        }
    }
}
