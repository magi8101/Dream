use criterion::{Criterion, black_box, criterion_group, criterion_main};
use dream_buffer::{CaretSnapshot, EditBuffer};

fn make_sample_crlf(lines: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(lines * 48);
    for i in 0..lines {
        out.extend_from_slice(format!("fn line_{i:05}() {{ let x = \"🦀\"; }}\r\n").as_bytes());
    }
    out
}

fn bench_buffer_ops(c: &mut Criterion) {
    let sample = make_sample_crlf(2_000);
    let mut buf = EditBuffer::from_bytes(&sample);

    c.bench_function("snapshot_o1_arc_clone_80kb", |b| {
        b.iter(|| {
            let snap = buf.snapshot();
            black_box(snap.len());
        });
    });

    c.bench_function("utf16_pos_roundtrip_2000_lines", |b| {
        let mid_byte = buf.line_col_to_byte(1_000, 12);
        b.iter(|| {
            let (line, col16) = buf.byte_to_utf16_pos(black_box(mid_byte));
            let back = buf.utf16_pos_to_byte(line, col16);
            black_box(back);
        });
    });

    c.bench_function("commit_and_undo_single_edit_80kb", |b| {
        b.iter(|| {
            let c0 = CaretSnapshot { anchor: 0, focus: 0 };
            let c1 = CaretSnapshot { anchor: 8, focus: 8 };
            buf.commit_transaction(0..0, b"// edit\n", c0, c1);
            black_box(buf.undo());
        });
    });

    let decoded = buf.decoded_utf8().unwrap();
    let edited = decoded.replacen("line_01000", "LINE_01000", 1);
    c.bench_function("patch_edited_utf8_crlf_2000_lines", |b| {
        b.iter(|| {
            let mut local = buf.clone();
            let edit = local.patch_edited_utf8(black_box(&edited)).unwrap();
            black_box(edit.deleted_range);
        });
    });
}

criterion_group!(benches, bench_buffer_ops);
criterion_main!(benches);
