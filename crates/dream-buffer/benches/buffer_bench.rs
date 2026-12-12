use criterion::{Criterion, black_box, criterion_group, criterion_main};
use dream_buffer::{CaretSnapshot, EditBuffer};

fn make_sample_crlf(lines: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(lines * 48);
    for i in 0..lines {
        out.extend_from_slice(format!("fn line_{i:05}() {{ let x = \"🦀\"; }}\r\n").as_bytes());
    }
    out
}

fn make_large_bytes(target_bytes: usize) -> Vec<u8> {
    let line = "fn bench_line_sample() { let emoji = \"🦀\"; }\n".as_bytes();
    let mut out = Vec::with_capacity(target_bytes + line.len());
    while out.len() < target_bytes {
        out.extend_from_slice(line);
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

    c.bench_function("commit_and_undo_mid_file_80kb", |b| {
        let mid = buf.len() / 2;
        b.iter(|| {
            let c0 = CaretSnapshot { anchor: mid, focus: mid };
            let c1 = CaretSnapshot { anchor: mid + 8, focus: mid + 8 };
            buf.commit_transaction(mid..mid, b"// edit\n", c0, c1)
                .unwrap();
            black_box(buf.undo());
        });
    });

    let large_50mb = make_large_bytes(50 * 1024 * 1024);
    let mut buf_50mb = EditBuffer::from_bytes(&large_50mb);
    buf_50mb.allow_large_file_editing();

    c.bench_function("snapshot_o1_arc_clone_50mb", |b| {
        b.iter(|| {
            let snap = buf_50mb.snapshot();
            black_box(snap.len());
        });
    });

    c.bench_function("commit_and_undo_mid_file_50mb", |b| {
        let mid = buf_50mb.len() / 2;
        b.iter(|| {
            let c0 = CaretSnapshot { anchor: mid, focus: mid };
            let c1 = CaretSnapshot { anchor: mid + 8, focus: mid + 8 };
            buf_50mb
                .commit_transaction(mid..mid, b"// edit\n", c0, c1)
                .unwrap();
            black_box(buf_50mb.undo());
        });
    });

    c.bench_function("utf16_pos_roundtrip_50mb", |b| {
        let mid_byte = buf_50mb.len() / 2;
        b.iter(|| {
            let (line, col16) = buf_50mb.byte_to_utf16_pos(black_box(mid_byte));
            let back = buf_50mb.utf16_pos_to_byte(line, col16);
            black_box(back);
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
