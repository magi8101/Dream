use dream_kernel::{
    Bias, BufferRev, BufferSource, EditOp, Kernel, KernelError, KernelErrorCode, PositionEncoding,
    TextPosition, kernel_api_version, kernel_capabilities,
};
use proptest::prelude::*;
use std::sync::Arc;

#[test]
fn test_core_generational_reuse_stale_rev_and_cow_snapshot() {
    let mut k = Kernel::new();
    let id = k
        .open_buffer(BufferSource::from_bytes("a.rs", b"hello\n"))
        .unwrap();
    let r0 = k.buffer_info(id).unwrap().rev;

    // O(1) CoW snapshot shares the same Arc before edits, then forks on edit
    let snap1 = k.snapshot_buffer(id).unwrap();
    let snap2 = k.snapshot_buffer(id).unwrap();
    assert!(Arc::ptr_eq(&snap1.bytes, &snap2.bytes));

    let receipt = k
        .apply_edit(
            id,
            EditOp::ReplaceBytes {
                range: 5..5,
                bytes: b" world".to_vec(),
            },
        )
        .unwrap();
    assert_eq!(&*receipt.inserted, b" world");
    assert!(matches!(
        k.read_lines(id, Some(r0), 0, 1),
        Err(KernelError::StaleRevision { .. })
    ));
    assert!(
        k.read_lines(id, None, 0, 1).is_ok(),
        "None expected_rev must skip stale check"
    );
    assert_eq!(
        &*snap1.bytes, b"hello\n",
        "prior CoW snapshot remains immutable"
    );

    // LIFO free-list reuse: same index, incremented generation -> old handle returns InvalidHandle
    k.close_buffer(id).unwrap();
    let id_reused = k
        .open_buffer(BufferSource::from_bytes("b.rs", b"new\n"))
        .unwrap();
    assert_eq!(id.index(), id_reused.index());
    assert_ne!(id.generation(), id_reused.generation());
    assert!(matches!(
        k.buffer_info(id),
        Err(KernelError::InvalidHandle)
    ));
}

#[test]
fn test_core_marks_utf16_and_capabilities() {
    let mut k = Kernel::new();
    assert_eq!(kernel_api_version(), (0, 1, 0));
    assert!(kernel_capabilities().core);

    let id = k
        .open_buffer(BufferSource::from_bytes("u.rs", "let x = \"🦀\";\n".as_bytes()))
        .unwrap();
    let semi = k
        .pos_to_byte(id, TextPosition { line: 0, col: 14 }, PositionEncoding::Utf8Bytes)
        .unwrap();
    let pos16 = k
        .byte_to_pos(id, semi, PositionEncoding::Utf16CodeUnits)
        .unwrap();
    assert_eq!(pos16, TextPosition { line: 0, col: 12 });

    let m = k.track_mark(id, semi, Bias::Right).unwrap();
    k.apply_edit(
        id,
        EditOp::ReplaceBytes {
            range: 0..0,
            bytes: b"// ".to_vec(),
        },
    )
    .unwrap();
    assert_eq!(k.mark_offset(id, m).unwrap(), Some(semi + 3));
    assert!(k.untrack_mark(id, m).unwrap());
    assert_eq!(k.mark_offset(id, m).unwrap(), None);
}

#[test]
fn test_core_boundary_validation_and_streaming_find_across_leaf_boundary() {
    let mut k = Kernel::new();
    let id = k
        .open_buffer(BufferSource::from_bytes("a.txt", b"hello\n"))
        .unwrap();

    // Reversed & usize::MAX ranges must return InvalidRange, never panic or clamp
    #[allow(clippy::reversed_empty_ranges)]
    let reversed = 4..2;
    assert!(matches!(
        k.apply_edit(
            id,
            EditOp::ReplaceBytes {
                range: reversed,
                bytes: b"x".to_vec(),
            }
        ),
        Err(KernelError::InvalidRange)
    ));
    assert!(matches!(
        k.apply_edit(
            id,
            EditOp::ReplaceBytes {
                range: usize::MAX..usize::MAX,
                bytes: b"x".to_vec(),
            }
        ),
        Err(KernelError::InvalidRange)
    ));

    // Streaming find across a 4 KiB ByteRope leaf boundary (offset 4094..4102)
    let mut data = vec![b'a'; 8192];
    data[4094..4102].copy_from_slice(b"NEEDLE42");
    let big = k
        .open_buffer(BufferSource::from_bytes("big.txt", &data))
        .unwrap();
    assert_eq!(k.find_bytes(big, 0, b"NEEDLE42", false).unwrap(), Some(4094));
    assert_eq!(k.find_bytes(big, 4094, b"NEEDLE42", false).unwrap(), Some(4094));
    assert_eq!(k.find_bytes(big, 4095, b"NEEDLE42", true).unwrap(), Some(4094));
    assert_eq!(k.find_bytes(big, 4095, b"NEEDLE42", false).unwrap(), None);
}

#[test]
fn test_kernel_serializable_types_match_json_golden() {
    let payload = serde_json::json!({
        "edit_op": EditOp::ReplaceBytes {
            range: 0..5,
            bytes: b"hello".to_vec(),
        },
        "error": KernelError::StaleRevision {
            expected: BufferRev(1),
            actual: BufferRev(2),
        },
        "error_code": KernelErrorCode::StaleRevision,
        "position": TextPosition { line: 3, col: 12 },
    });
    let actual = serde_json::to_string_pretty(&payload).unwrap() + "\n";
    let golden = include_str!("golden/kernel_json.golden.json").replace("\r\n", "\n");
    assert_eq!(actual, golden);
}

#[derive(Debug, Clone)]
enum ModelOp {
    Replace { start: usize, len: usize, data: Vec<u8> },
    Undo,
    Redo,
}

fn arb_model_op() -> impl Strategy<Value = ModelOp> {
    prop_oneof![
        4 => (0usize..64, 0usize..16, proptest::collection::vec(b'a'..=b'z', 0..16))
            .prop_map(|(start, len, data)| ModelOp::Replace { start, len, data }),
        2 => Just(ModelOp::Undo),
        2 => Just(ModelOp::Redo),
    ]
}

proptest! {
    #[test]
    fn prop_kernel_apply_edit_undo_redo_matches_vec_model(
        initial in proptest::collection::vec(b'a'..=b'z', 0..32),
        ops in proptest::collection::vec(arb_model_op(), 1..50),
    ) {
        let mut k = Kernel::new();
        let id = k.open_buffer(BufferSource::from_bytes("p.txt", &initial)).unwrap();
        let mut states: Vec<Vec<u8>> = vec![initial];
        let mut cursor = 0usize;

        for op in ops {
            match op {
                ModelOp::Replace { start, len, data } => {
                    let cur = &states[cursor];
                    let s = if cur.is_empty() { 0 } else { start % (cur.len() + 1) };
                    let e = (s + len).min(cur.len());
                    let mut next = cur.clone();
                    next.splice(s..e, data.iter().copied());
                    if next != *cur {
                        states.truncate(cursor + 1);
                        states.push(next);
                        cursor += 1;
                    }

                    k.apply_edit(id, EditOp::ReplaceBytes { range: s..e, bytes: data }).unwrap();
                }
                ModelOp::Undo => {
                    if cursor > 0 {
                        cursor -= 1;
                        prop_assert!(k.undo(id).unwrap().is_some());
                    } else {
                        prop_assert!(k.undo(id).unwrap().is_none());
                    }
                }
                ModelOp::Redo => {
                    if cursor + 1 < states.len() {
                        cursor += 1;
                        prop_assert!(k.redo(id).unwrap().is_some());
                    } else {
                        prop_assert!(k.redo(id).unwrap().is_none());
                    }
                }
            }
            let snap = k.snapshot_buffer(id).unwrap();
            prop_assert_eq!(&*snap.bytes, states[cursor].as_slice());
        }
    }
}
