//! Pure-Rust, `#![forbid(unsafe_code)]` persistent Copy-on-Write B-tree byte rope.
//!
//! - **Leaf pages:** up to 4 KiB (`LEAF_MAX = 4096`) storing raw bytes + cached `\n` count.
//! - **Internal nodes:** up to 32 children (`MAX_CHILDREN = 32`) storing subtree `byte_len` and `newlines`.
//! - **Complexity:**
//!   - Snapshot creation (`Clone`): **O(1)** (`Arc::clone` of root).
//!   - Mid-file insert / delete / replace: **O(log N)** with structural sharing (only nodes along
//!     the modified path are copied when snapshots are live).
//!   - `line_count()`: **O(1)**; `line_start_byte(line)` & `byte_to_line_col(byte)`: **O(log N)**.
//!   - `slice_bytes(range)`: **O(log N + range.len())**.

use std::ops::Range;
use std::sync::Arc;

const LEAF_MAX: usize = 4096;
const MAX_CHILDREN: usize = 32;

#[derive(Debug, Clone)]
enum Node {
    Leaf {
        bytes: Vec<u8>,
        newlines: usize,
    },
    Internal {
        height: u8,
        children: Vec<Arc<Node>>,
        byte_len: usize,
        newlines: usize,
    },
}

impl Node {
    fn empty_leaf() -> Arc<Self> {
        Arc::new(Self::Leaf {
            bytes: Vec::new(),
            newlines: 0,
        })
    }

    fn leaf(bytes: Vec<u8>) -> Arc<Self> {
        let newlines = count_newlines(&bytes);
        Arc::new(Self::Leaf { bytes, newlines })
    }

    fn internal(height: u8, children: Vec<Arc<Self>>) -> Arc<Self> {
        debug_assert!(!children.is_empty());
        let byte_len = children.iter().map(|c| c.byte_len()).sum();
        let newlines = children.iter().map(|c| c.newlines()).sum();
        Arc::new(Self::Internal {
            height,
            children,
            byte_len,
            newlines,
        })
    }

    #[inline]
    fn height(&self) -> u8 {
        match self {
            Self::Leaf { .. } => 0,
            Self::Internal { height, .. } => *height,
        }
    }

    #[inline]
    fn byte_len(&self) -> usize {
        match self {
            Self::Leaf { bytes, .. } => bytes.len(),
            Self::Internal { byte_len, .. } => *byte_len,
        }
    }

    #[inline]
    fn newlines(&self) -> usize {
        match self {
            Self::Leaf { newlines, .. } => *newlines,
            Self::Internal { newlines, .. } => *newlines,
        }
    }
}

#[inline]
fn count_newlines(bytes: &[u8]) -> usize {
    bytes.iter().filter(|&&b| b == b'\n').count()
}

#[inline]
fn find_subslice_fast(haystack: &[u8], needle: &[u8], first: u8) -> Option<usize> {
    let nlen = needle.len();
    if haystack.len() < nlen {
        return None;
    }
    let last_start = haystack.len() - nlen;
    let mut i = 0usize;
    while i <= last_start {
        if let Some(rel) = haystack[i..=last_start].iter().position(|&b| b == first) {
            let pos = i + rel;
            if &haystack[pos..pos + nlen] == needle {
                return Some(pos);
            }
            i = pos + 1;
        } else {
            break;
        }
    }
    None
}

/// Persistent Copy-on-Write B-tree of raw bytes with cached newline summaries.
#[derive(Debug, Clone)]
pub struct ByteRope {
    root: Arc<Node>,
}

impl Default for ByteRope {
    fn default() -> Self {
        Self::new()
    }
}

impl ByteRope {
    /// Creates an empty rope.
    #[must_use]
    pub fn new() -> Self {
        Self {
            root: Node::empty_leaf(),
        }
    }

    /// Builds a balanced rope from a byte slice in O(N) time.
    #[must_use]
    pub fn from_bytes(raw: &[u8]) -> Self {
        if raw.is_empty() {
            return Self::new();
        }
        let leaves: Vec<Arc<Node>> = raw
            .chunks(LEAF_MAX)
            .map(|c| Node::leaf(c.to_vec()))
            .collect();
        Self::from_leaves(leaves)
    }

    /// Streams bytes from `reader` directly into 4 KiB leaves without allocating
    /// a contiguous full-file `Vec<u8>`, returning the balanced rope and its
    /// streaming SHA-256 digest + total byte length.
    pub fn from_reader(mut reader: impl std::io::Read) -> std::io::Result<(Self, u64, [u8; 16])> {
        let mut leaves = Vec::new();
        let mut hasher = crate::hash::FastHash128::new();
        let mut total_len = 0u64;

        loop {
            let mut chunk = vec![0u8; LEAF_MAX];
            let mut filled = 0usize;
            while filled < LEAF_MAX {
                let n = reader.read(&mut chunk[filled..])?;
                if n == 0 {
                    break;
                }
                filled += n;
            }
            if filled == 0 {
                break;
            }
            chunk.truncate(filled);
            chunk.shrink_to_fit();
            hasher.update(&chunk);
            total_len += filled as u64;
            leaves.push(Node::leaf(chunk));
        }

        let rope = if leaves.is_empty() {
            Self::new()
        } else {
            Self::from_leaves(leaves)
        };
        Ok((rope, total_len, hasher.finalize()))
    }

    fn from_leaves(mut level: Vec<Arc<Node>>) -> Self {
        let mut height = 1u8;
        while level.len() > 1 {
            let mut next = Vec::with_capacity(level.len().div_ceil(MAX_CHILDREN));
            let mut iter = level.into_iter();
            loop {
                let mut group = Vec::with_capacity(MAX_CHILDREN);
                for _ in 0..MAX_CHILDREN {
                    if let Some(node) = iter.next() {
                        group.push(node);
                    } else {
                        break;
                    }
                }
                if group.is_empty() {
                    break;
                }
                next.push(Node::internal(height, group));
            }
            level = next;
            height += 1;
        }
        Self {
            root: level.pop().unwrap_or_else(Node::empty_leaf),
        }
    }

    /// Total byte length in O(1).
    #[must_use]
    pub fn len(&self) -> usize {
        self.root.byte_len()
    }

    /// Returns `true` if the rope has 0 bytes.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Returns the number of lines (`newline_count + 1`) in O(1).
    #[must_use]
    pub fn line_count(&self) -> usize {
        self.root.newlines() + 1
    }

    /// Returns the root `Arc` pointer (used to verify O(1) snapshot sharing).
    #[must_use]
    pub fn root_ptr(&self) -> *const () {
        Arc::as_ptr(&self.root).cast()
    }

    /// Replaces `range` with `inserted` in O(log N + range.len() + inserted.len()),
    /// returning the deleted bytes.
    pub fn replace(&mut self, range: Range<usize>, inserted: &[u8]) -> Vec<u8> {
        let total = self.len();
        let start = range.start.min(total);
        let end = range.end.min(total).max(start);

        let (left, rest) = split_node(&self.root, start);
        let (deleted_node, right) = match rest {
            Some(r) => split_node(&r, end - start),
            None => (None, None),
        };

        let deleted = match deleted_node {
            Some(d) => {
                let mut out = Vec::with_capacity(d.byte_len());
                collect_all(&d, &mut out);
                out
            }
            None => Vec::new(),
        };

        let mid = if inserted.is_empty() {
            None
        } else {
            Some(Self::from_bytes(inserted).root)
        };

        let left_mid = concat_opt(left, mid);
        let combined = concat_opt(left_mid, right);
        self.root = combined.unwrap_or_else(Node::empty_leaf);
        deleted
    }

    /// Copies the bytes in `range` into a `Vec<u8>` in O(log N + range.len()).
    #[must_use]
    pub fn slice_bytes(&self, range: Range<usize>) -> Vec<u8> {
        let total = self.len();
        let start = range.start.min(total);
        let end = range.end.min(total).max(start);
        let mut out = Vec::with_capacity(end - start);
        if start < end {
            collect_range(&self.root, start..end, &mut out);
        }
        out
    }

    /// Returns `true` iff `range` is in-bounds and equals `expected` byte-for-byte,
    /// in O(log N + expected.len()) time with zero allocations (never flattens the rope).
    #[must_use]
    pub fn slice_equals(&self, range: Range<usize>, expected: &[u8]) -> bool {
        if range.start > range.end || range.end > self.len() {
            return false;
        }
        if range.end - range.start != expected.len() {
            return false;
        }
        if expected.is_empty() {
            return true;
        }
        let mut cursor = expected;
        node_slice_equals(&self.root, range, &mut cursor) && cursor.is_empty()
    }

    /// Materializes the entire rope into a contiguous `Vec<u8>`.
    #[must_use]
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.len());
        collect_all(&self.root, &mut out);
        out
    }

    /// Zero-allocation streaming iterator over leaf `&[u8]` chunks (up to 4 KiB each).
    #[must_use]
    pub fn chunks(&self) -> ChunkIter<'_> {
        ChunkIter::new(&self.root)
    }

    /// Streams over 4 KiB leaf slices in place to find the first occurrence of
    /// `needle` at or after `start_offset` (wrapping around to `0..start_offset`
    /// if `wrap` is `true`).
    ///
    /// Uses **O(1) extra memory** (only a `needle.len() - 1` overlap buffer across
    /// leaf boundaries) — never flattens the rope.
    #[must_use]
    pub fn find_bytes(&self, start_offset: usize, needle: &[u8], wrap: bool) -> Option<usize> {
        if needle.is_empty() || needle.len() > self.len() {
            return None;
        }
        let start = start_offset.min(self.len());
        if let Some(pos) = self.find_in_range(start, self.len(), needle) {
            return Some(pos);
        }
        if wrap && start > 0 {
            let wrap_end = start.saturating_add(needle.len() - 1).min(self.len());
            return self.find_in_range(0, wrap_end, needle);
        }
        None
    }

    fn find_in_range(&self, range_start: usize, range_end: usize, needle: &[u8]) -> Option<usize> {
        if range_end <= range_start || range_end - range_start < needle.len() {
            return None;
        }
        let first = needle[0];
        let nlen = needle.len();
        let mut chunk_base = 0usize;
        let mut tail: Vec<u8> = Vec::with_capacity(nlen.saturating_sub(1) * 2);

        for chunk in self.chunks() {
            let chunk_end = chunk_base + chunk.len();
            if chunk_end <= range_start {
                chunk_base = chunk_end;
                continue;
            }
            if chunk_base >= range_end {
                break;
            }

            let lo = range_start.saturating_sub(chunk_base);
            let hi = range_end.min(chunk_end) - chunk_base;
            let slice = &chunk[lo..hi];
            let slice_abs = chunk_base + lo;

            if !tail.is_empty() && nlen > 1 {
                let tail_len = tail.len();
                let take = (nlen - 1).min(slice.len());
                let bridge_start_abs = slice_abs - tail_len;
                let mut bridge = Vec::with_capacity(tail_len + take);
                bridge.extend_from_slice(&tail);
                bridge.extend_from_slice(&slice[..take]);
                if let Some(rel) = find_subslice_fast(&bridge, needle, first) {
                    return Some(bridge_start_abs + rel);
                }
            }

            if slice.len() >= nlen {
                if let Some(rel) = find_subslice_fast(slice, needle, first) {
                    return Some(slice_abs + rel);
                }
            }

            if nlen > 1 {
                let keep = nlen - 1;
                if slice.len() >= keep {
                    tail.clear();
                    tail.extend_from_slice(&slice[slice.len() - keep..]);
                } else {
                    tail.extend_from_slice(slice);
                    if tail.len() > keep {
                        let excess = tail.len() - keep;
                        tail.drain(..excess);
                    }
                }
            }

            chunk_base = chunk_end;
        }
        None
    }

    /// Returns the starting byte offset of 0-based `line` in O(log N).
    #[must_use]
    pub fn line_start_byte(&self, line: usize) -> usize {
        if line == 0 {
            return 0;
        }
        if line > self.root.newlines() {
            return self.len();
        }
        find_nth_newline_end(&self.root, line)
    }

    /// Returns the byte range of 0-based `line` (including its trailing `\n` if any) in O(log N).
    #[must_use]
    pub fn line_range(&self, line: usize) -> Range<usize> {
        let max_line = self.line_count().saturating_sub(1);
        let line = line.min(max_line);
        let start = self.line_start_byte(line);
        let end = if line + 1 < self.line_count() {
            self.line_start_byte(line + 1)
        } else {
            self.len()
        };
        start..end
    }

    /// Converts a byte offset into `(line, col_utf8_bytes)` in O(log N).
    #[must_use]
    pub fn byte_to_line_col(&self, byte: usize) -> (usize, usize) {
        let clamped = byte.min(self.len());
        let line = count_newlines_before(&self.root, clamped);
        let line_start = self.line_start_byte(line);
        (line, clamped - line_start)
    }

    /// Converts `(line, col_utf8_bytes)` into a byte offset (floored to UTF-8 char boundary).
    #[must_use]
    pub fn line_col_to_byte(&self, line: usize, col: usize) -> usize {
        let range = self.line_range(line);
        let mut target = range.start.saturating_add(col).min(range.end);
        let line_bytes = self.slice_bytes(range.clone());
        if let Ok(line_str) = std::str::from_utf8(&line_bytes) {
            let mut rel = target - range.start;
            while rel > 0 && !line_str.is_char_boundary(rel) {
                rel -= 1;
            }
            target = range.start + rel;
        }
        target
    }

    /// Converts a byte offset into an LSP `(line, col_utf16)` position in O(log N + line_len).
    #[must_use]
    pub fn byte_to_utf16_pos(&self, byte: usize) -> (u32, u32) {
        let clamped = byte.min(self.len());
        let (line, col_bytes) = self.byte_to_line_col(clamped);
        let line_start = clamped - col_bytes;
        let slice = self.slice_bytes(line_start..clamped);
        let utf16: usize = match std::str::from_utf8(&slice) {
            Ok(s) => s.chars().map(char::len_utf16).sum(),
            Err(_) => String::from_utf8_lossy(&slice)
                .chars()
                .map(char::len_utf16)
                .sum(),
        };
        (line as u32, utf16 as u32)
    }

    /// Converts an LSP `(line, col_utf16)` position into a byte offset in O(log N + line_len).
    #[must_use]
    pub fn utf16_pos_to_byte(&self, line: u32, col_utf16: u32) -> usize {
        let range = self.line_range(line as usize);
        let line_bytes = self.slice_bytes(range.clone());
        let Ok(line_str) = std::str::from_utf8(&line_bytes) else {
            return range.start.saturating_add(col_utf16 as usize).min(range.end);
        };
        let mut acc_utf16 = 0u32;
        for (byte_idx, ch) in line_str.char_indices() {
            if acc_utf16 >= col_utf16 {
                return range.start + byte_idx;
            }
            acc_utf16 = acc_utf16.saturating_add(ch.len_utf16() as u32);
        }
        range.end
    }
}

/// Streaming iterator over leaf `&[u8]` slices in a [`ByteRope`].
pub struct ChunkIter<'a> {
    stack: Vec<(&'a [Arc<Node>], usize)>,
    root_leaf: Option<&'a [u8]>,
}

impl<'a> ChunkIter<'a> {
    fn new(root: &'a Node) -> Self {
        match root {
            Node::Leaf { bytes, .. } => Self {
                stack: Vec::new(),
                root_leaf: if bytes.is_empty() { None } else { Some(bytes) },
            },
            Node::Internal { children, .. } => Self {
                stack: vec![(children.as_slice(), 0)],
                root_leaf: None,
            },
        }
    }
}

impl<'a> Iterator for ChunkIter<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<Self::Item> {
        if let Some(leaf) = self.root_leaf.take() {
            return Some(leaf);
        }
        while let Some((children, idx)) = self.stack.last_mut() {
            if *idx >= children.len() {
                self.stack.pop();
                continue;
            }
            let child = &children[*idx];
            *idx += 1;
            match child.as_ref() {
                Node::Leaf { bytes, .. } => {
                    if !bytes.is_empty() {
                        return Some(bytes.as_slice());
                    }
                }
                Node::Internal { children, .. } => {
                    self.stack.push((children.as_slice(), 0));
                }
            }
        }
        None
    }
}

fn split_node(node: &Arc<Node>, offset: usize) -> (Option<Arc<Node>>, Option<Arc<Node>>) {
    if offset == 0 {
        return (None, if node.byte_len() == 0 { None } else { Some(Arc::clone(node)) });
    }
    if offset >= node.byte_len() {
        return (if node.byte_len() == 0 { None } else { Some(Arc::clone(node)) }, None);
    }

    match node.as_ref() {
        Node::Leaf { bytes, .. } => {
            let l = Node::leaf(bytes[..offset].to_vec());
            let r = Node::leaf(bytes[offset..].to_vec());
            (Some(l), Some(r))
        }
        Node::Internal {
            height, children, ..
        } => {
            let mut rem = offset;
            for (i, child) in children.iter().enumerate() {
                let clen = child.byte_len();
                if rem < clen {
                    let (cl, cr) = split_node(child, rem);
                    let left_prefix = if i > 0 {
                        Some(nodes_to_tree(*height, children[..i].to_vec()))
                    } else {
                        None
                    };
                    let right_suffix = if i + 1 < children.len() {
                        Some(nodes_to_tree(*height, children[i + 1..].to_vec()))
                    } else {
                        None
                    };
                    return (concat_opt(left_prefix, cl), concat_opt(cr, right_suffix));
                }
                rem -= clen;
            }
            (Some(Arc::clone(node)), None)
        }
    }
}

fn nodes_to_tree(height: u8, mut children: Vec<Arc<Node>>) -> Arc<Node> {
    if children.len() == 1 {
        children.pop().unwrap()
    } else {
        Node::internal(height, children)
    }
}

fn concat_opt(left: Option<Arc<Node>>, right: Option<Arc<Node>>) -> Option<Arc<Node>> {
    match (left, right) {
        (None, r) => r,
        (l, None) => l,
        (Some(l), Some(r)) => {
            if l.byte_len() == 0 {
                return Some(r);
            }
            if r.byte_len() == 0 {
                return Some(l);
            }
            Some(concat_nodes(l, r))
        }
    }
}

fn concat_nodes(left: Arc<Node>, right: Arc<Node>) -> Arc<Node> {
    let parts = concat_inner(left, right);
    if parts.len() == 1 {
        parts.into_iter().next().unwrap()
    } else {
        let h = parts[0].height() + 1;
        Node::internal(h, parts)
    }
}

/// Returns 1 or 2 nodes of equal height `max(left.height, right.height)`.
fn concat_inner(left: Arc<Node>, right: Arc<Node>) -> Vec<Arc<Node>> {
    let lh = left.height();
    let rh = right.height();

    if lh == rh {
        if lh == 0 {
            if left.byte_len() + right.byte_len() <= LEAF_MAX {
                let mut merged = Vec::with_capacity(left.byte_len() + right.byte_len());
                if let Node::Leaf { bytes, .. } = left.as_ref() {
                    merged.extend_from_slice(bytes);
                }
                if let Node::Leaf { bytes, .. } = right.as_ref() {
                    merged.extend_from_slice(bytes);
                }
                return vec![Node::leaf(merged)];
            }
            return vec![left, right];
        }

        let (Node::Internal { children: lc, .. }, Node::Internal { children: rc, .. }) =
            (left.as_ref(), right.as_ref())
        else {
            unreachable!()
        };

        if lc.len() + rc.len() <= MAX_CHILDREN {
            let mut merged = Vec::with_capacity(lc.len() + rc.len());
            merged.extend(lc.iter().cloned());
            merged.extend(rc.iter().cloned());
            return vec![Node::internal(lh, merged)];
        }
        return vec![left, right];
    }

    if lh > rh {
        let Node::Internal { children: lc, .. } = left.as_ref() else {
            unreachable!()
        };
        let mut new_children: Vec<Arc<Node>> = lc[..lc.len() - 1].to_vec();
        let last = Arc::clone(lc.last().unwrap());
        let joined = concat_inner(last, right);
        new_children.extend(joined);
        return split_if_overflow(lh, new_children);
    }

    // rh > lh
    let Node::Internal { children: rc, .. } = right.as_ref() else {
        unreachable!()
    };
    let first = Arc::clone(&rc[0]);
    let mut new_children = concat_inner(left, first);
    new_children.extend(rc[1..].iter().cloned());
    split_if_overflow(rh, new_children)
}

fn split_if_overflow(height: u8, mut children: Vec<Arc<Node>>) -> Vec<Arc<Node>> {
    if children.len() <= MAX_CHILDREN {
        vec![Node::internal(height, children)]
    } else {
        let mid = children.len() / 2;
        let right = children.split_off(mid);
        vec![Node::internal(height, children), Node::internal(height, right)]
    }
}

fn collect_all(node: &Node, out: &mut Vec<u8>) {
    match node {
        Node::Leaf { bytes, .. } => out.extend_from_slice(bytes),
        Node::Internal { children, .. } => {
            for c in children {
                collect_all(c, out);
            }
        }
    }
}

fn collect_range(node: &Node, range: Range<usize>, out: &mut Vec<u8>) {
    if range.start >= range.end {
        return;
    }
    match node {
        Node::Leaf { bytes, .. } => {
            let s = range.start.min(bytes.len());
            let e = range.end.min(bytes.len());
            out.extend_from_slice(&bytes[s..e]);
        }
        Node::Internal { children, .. } => {
            let mut offset = 0usize;
            for c in children {
                let clen = c.byte_len();
                let cend = offset + clen;
                if range.end <= offset {
                    break;
                }
                if range.start < cend {
                    let sub_start = range.start.saturating_sub(offset);
                    let sub_end = range.end.min(cend) - offset;
                    collect_range(c, sub_start..sub_end, out);
                }
                offset = cend;
            }
        }
    }
}

fn node_slice_equals(node: &Node, range: Range<usize>, expected: &mut &[u8]) -> bool {
    if range.start >= range.end {
        return true;
    }
    match node {
        Node::Leaf { bytes, .. } => {
            let s = range.start.min(bytes.len());
            let e = range.end.min(bytes.len());
            let slice = &bytes[s..e];
            if expected.len() < slice.len() || &expected[..slice.len()] != slice {
                return false;
            }
            *expected = &expected[slice.len()..];
            true
        }
        Node::Internal { children, .. } => {
            let mut offset = 0usize;
            for c in children {
                let clen = c.byte_len();
                let cend = offset + clen;
                if range.end <= offset {
                    break;
                }
                if range.start < cend {
                    let sub_start = range.start.saturating_sub(offset);
                    let sub_end = range.end.min(cend) - offset;
                    if !node_slice_equals(c, sub_start..sub_end, expected) {
                        return false;
                    }
                }
                offset = cend;
            }
            true
        }
    }
}

/// Finds the byte offset immediately after the `target_newline`-th (1-based) `\n`.
fn find_nth_newline_end(node: &Node, mut target_newline: usize) -> usize {
    match node {
        Node::Leaf { bytes, .. } => {
            for (i, &b) in bytes.iter().enumerate() {
                if b == b'\n' {
                    target_newline -= 1;
                    if target_newline == 0 {
                        return i + 1;
                    }
                }
            }
            bytes.len()
        }
        Node::Internal { children, .. } => {
            let mut byte_acc = 0usize;
            for c in children {
                let c_nl = c.newlines();
                if target_newline <= c_nl {
                    return byte_acc + find_nth_newline_end(c, target_newline);
                }
                target_newline -= c_nl;
                byte_acc += c.byte_len();
            }
            byte_acc
        }
    }
}

fn count_newlines_before(node: &Node, mut byte: usize) -> usize {
    match node {
        Node::Leaf { bytes, .. } => count_newlines(&bytes[..byte.min(bytes.len())]),
        Node::Internal { children, .. } => {
            let mut nl_acc = 0usize;
            for c in children {
                let clen = c.byte_len();
                if byte <= clen {
                    return nl_acc + count_newlines_before(c, byte);
                }
                nl_acc += c.newlines();
                byte -= clen;
            }
            nl_acc
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #[test]
        fn prop_byte_rope_matches_vec_model(
            initial in proptest::collection::vec(prop_oneof![Just(b'\n'), b'a'..=b'z'], 0..9000),
            edits in proptest::collection::vec(
                (0usize..9000, 0usize..256, proptest::collection::vec(prop_oneof![Just(b'\n'), b'a'..=b'z'], 0..256)),
                1..40,
            ),
        ) {
            let mut rope = ByteRope::from_bytes(&initial);
            let mut model = initial;

            for (raw_start, del_len, ins) in edits {
                let start = if model.is_empty() { 0 } else { raw_start % (model.len() + 1) };
                let end = (start + del_len).min(model.len());

                let expected_del: Vec<u8> = model.splice(start..end, ins.iter().copied()).collect();
                let got_del = rope.replace(start..end, &ins);
                prop_assert_eq!(got_del, expected_del);
                prop_assert_eq!(rope.len(), model.len());
                prop_assert_eq!(rope.to_bytes(), model.as_slice());

                // Verify streaming chunks concatenate identically
                let mut streamed = Vec::with_capacity(rope.len());
                for chunk in rope.chunks() {
                    streamed.extend_from_slice(chunk);
                }
                prop_assert_eq!(streamed, model.as_slice());

                // Verify line_count and byte_to_line_col at start, mid, end
                let expected_lines = model.iter().filter(|&&b| b == b'\n').count() + 1;
                prop_assert_eq!(rope.line_count(), expected_lines);
                let mid = model.len() / 2;
                let (line, col) = rope.byte_to_line_col(mid);
                prop_assert_eq!(rope.line_start_byte(line) + col, mid);
            }
        }
    }
}
