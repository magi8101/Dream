#![cfg(feature = "workspace")]

use dream_kernel::{
    BufferSource, ConflictResolution, EditOp, ExternalChangeOutcome, Kernel, KernelError,
};
use std::path::PathBuf;

#[test]
fn test_workspace_edit_group_undo_trust_token_and_disk_change_policy() {
    let mut k = Kernel::new();
    let id1 = k
        .open_buffer(BufferSource::from_bytes("a.rs", b"hello\n"))
        .unwrap();
    let id2 = k
        .open_buffer(BufferSource::from_bytes("b.rs", b"hello\n"))
        .unwrap();

    let ws_receipt = k
        .apply_workspace_edit(vec![
            (
                id1,
                EditOp::ReplaceBytes {
                    range: 0..5,
                    bytes: b"hi".to_vec(),
                },
            ),
            (
                id2,
                EditOp::ReplaceBytes {
                    range: 0..5,
                    bytes: b"hi".to_vec(),
                },
            ),
        ])
        .unwrap();
    k.undo_workspace_group(ws_receipt.group_id).unwrap();
    assert_eq!(&*k.snapshot_buffer(id1).unwrap().bytes, b"hello\n");
    assert_eq!(&*k.snapshot_buffer(id2).unwrap().bytes, b"hello\n");
    assert!(
        k.undo(id2).unwrap().is_none(),
        "no leftover undo entry after group undo"
    );
    assert!(matches!(
        k.undo_workspace_group(ws_receipt.group_id),
        Err(KernelError::InvalidGroup)
    ));

    // Workspace trust gating
    let ws = k.open_workspace(PathBuf::from("/tmp/untrusted"));
    assert!(!k.is_workspace_trusted(ws).unwrap());
    assert!(matches!(
        k.mint_trust_token(ws),
        Err(KernelError::UntrustedWorkspace)
    ));
    k.set_workspace_trusted(ws, true).unwrap();
    assert!(k.mint_trust_token(ws).is_ok());
    k.close_workspace(ws).unwrap();
    assert!(matches!(
        k.is_workspace_trusted(ws),
        Err(KernelError::InvalidHandle)
    ));
}

#[test]
fn test_disk_change_unchanged_reloaded_conflict_and_save_reload() {
    let dir = tempfile::tempdir().unwrap();
    let file_path = dir.path().join("doc.txt");
    dream_platform::atomic_write_bytes(&file_path, b"v1\n").unwrap();

    let mut k = Kernel::new();
    let id = k
        .open_buffer(BufferSource::FilePath(file_path.clone()))
        .unwrap();

    // Identical bytes -> Unchanged
    assert_eq!(
        k.apply_disk_change(id, b"v1\n").unwrap(),
        ExternalChangeOutcome::Unchanged
    );

    // Clean buffer + changed bytes -> Reloaded (undo history stays empty)
    assert_eq!(
        k.apply_disk_change(id, b"v2\n").unwrap(),
        ExternalChangeOutcome::Reloaded
    );
    assert_eq!(&*k.snapshot_buffer(id).unwrap().bytes, b"v2\n");
    assert!(k.undo(id).unwrap().is_none());

    // Dirty buffer + changed bytes -> ConflictFlagged without clobbering edits
    k.apply_edit(
        id,
        EditOp::ReplaceBytes {
            range: 0..2,
            bytes: b"local".to_vec(),
        },
    )
    .unwrap();
    assert_eq!(
        k.apply_disk_change(id, b"external\n").unwrap(),
        ExternalChangeOutcome::ConflictFlagged
    );
    assert!(k.buffer_info(id).unwrap().has_disk_conflict);
    // Saving while conflict is flagged must fail with DiskConflict
    assert!(matches!(k.save_buffer(id), Err(KernelError::DiskConflict)));
    assert_eq!(&*k.snapshot_buffer(id).unwrap().bytes, b"local\n");

    // Resolve by keeping in-memory edits, then save atomically to disk
    k.resolve_conflict(id, ConflictResolution::KeepInMemory)
        .unwrap();
    assert!(!k.buffer_info(id).unwrap().has_disk_conflict);
    k.save_buffer(id).unwrap();
    assert!(!k.buffer_info(id).unwrap().is_dirty);
    assert_eq!(std::fs::read(&file_path).unwrap(), b"local\n");
}

#[test]
fn test_workspace_rollback_preserves_prior_user_edit_and_monotonic_rev() {
    let mut k = Kernel::new();
    let a = k
        .open_buffer(BufferSource::from_bytes("a.txt", b"aaa\n"))
        .unwrap();
    let b = k
        .open_buffer(BufferSource::from_bytes("b.bin", b"\x00\xff\xfe"))
        .unwrap();

    // Prior user edit on `a`
    k.apply_edit(
        a,
        EditOp::ReplaceBytes {
            range: 0..0,
            bytes: b"U".to_vec(),
        },
    )
    .unwrap();
    let rev_before = k.buffer_info(a).unwrap().rev;

    // Workspace edit fails on read-only binary `b` -> rollback must NOT eat user edit or arm redo
    let res = k.apply_workspace_edit(vec![
        (
            a,
            EditOp::ReplaceBytes {
                range: 0..0,
                bytes: b"G".to_vec(),
            },
        ),
        (
            b,
            EditOp::ReplaceBytes {
                range: 0..0,
                bytes: b"X".to_vec(),
            },
        ),
    ]);
    assert!(matches!(res, Err(KernelError::NotEditableText)));
    assert_eq!(&*k.snapshot_buffer(a).unwrap().bytes, b"Uaaa\n");
    assert!(k.redo(a).unwrap().is_none(), "rollback must not arm redo");

    // Clean reload must keep rev strictly monotonic
    k.undo(a).unwrap();
    let rev_clean = k.buffer_info(a).unwrap().rev;
    assert!(rev_clean > rev_before);
    assert_eq!(
        k.apply_disk_change(a, b"reloaded\n").unwrap(),
        ExternalChangeOutcome::Reloaded
    );
    assert!(k.buffer_info(a).unwrap().rev > rev_clean);

    // Two buffers open on the same path: saving one flags DiskConflict on the sibling
    let dir = tempfile::tempdir().unwrap();
    let shared = dir.path().join("shared.txt");
    dream_platform::atomic_write_bytes(&shared, b"v1\n").unwrap();
    let s1 = k.open_buffer(BufferSource::FilePath(shared.clone())).unwrap();
    let s2 = k.open_buffer(BufferSource::FilePath(shared)).unwrap();
    k.apply_edit(s1, EditOp::ReplaceBytes { range: 0..2, bytes: b"A1".to_vec() }).unwrap();
    k.apply_edit(s2, EditOp::ReplaceBytes { range: 0..2, bytes: b"B2".to_vec() }).unwrap();
    k.save_buffer(s1).unwrap();
    assert!(k.buffer_info(s2).unwrap().has_disk_conflict);
    assert!(matches!(k.save_buffer(s2), Err(KernelError::DiskConflict)));
}

#[test]
fn test_trust_token_revocation_and_hardlink_alias_detection() {
    let dir = tempfile::tempdir().unwrap();
    let mut k = Kernel::new();
    let ws = k.open_workspace(dir.path().to_path_buf());
    k.set_workspace_trusted(ws, true).unwrap();
    let token = k.mint_trust_token(ws).unwrap();
    assert!(token.is_active());
    assert_eq!(token.workspace_root(), dir.path());

    // Revoking trust immediately invalidates the already-minted token
    k.set_workspace_trusted(ws, false).unwrap();
    assert!(!token.is_active());
    assert!(dream_platform::trusted_background_command(&token, "echo").is_err());

    // Re-trusting mints a fresh epoch: the old token stays permanently dead
    k.set_workspace_trusted(ws, true).unwrap();
    assert!(!token.is_active());
    assert!(dream_platform::trusted_background_command(&token, "echo").is_err());
    let token2 = k.mint_trust_token(ws).unwrap();
    assert!(token2.is_active());

    // Decoration rollback on failed workspace edit + clear on disk reload shrink
    #[cfg(feature = "extensibility")]
    {
        let comp = k.register_declarative_component("diag");
        let a = k
            .open_buffer(BufferSource::from_bytes("a.txt", b"hello world"))
            .unwrap();
        let bin = k
            .open_buffer(BufferSource::from_bytes("b.bin", b"\x00\xff"))
            .unwrap();
        let rev_a = k.buffer_info(a).unwrap().rev;
        k.set_decorations(
            comp,
            a,
            rev_a,
            vec![
                dream_kernel::DecorationItem {
                    range: 0..11,
                    kind: dream_kernel::DecorationKind::Info,
                    message: Some("overlap".to_owned()),
                },
                dream_kernel::DecorationItem {
                    range: 6..11,
                    kind: dream_kernel::DecorationKind::Warning,
                    message: Some("swallowed".to_owned()),
                },
            ],
        )
        .unwrap();
        let fail = k.apply_workspace_edit(vec![
            (
                a,
                EditOp::ReplaceBytes {
                    range: 0..11,
                    bytes: b"HI".to_vec(),
                },
            ),
            (
                bin,
                EditOp::ReplaceBytes {
                    range: 0..0,
                    bytes: b"X".to_vec(),
                },
            ),
        ]);
        assert!(matches!(fail, Err(KernelError::NotEditableText)));
        // Both overlapping (0..11) and fully swallowed (6..11) decorations must restore verbatim
        let decs = k.decorations_for(a).unwrap();
        assert_eq!(decs.len(), 2);
        assert_eq!(decs[0].range, 0..11);
        assert_eq!(decs[1].range, 6..11);
        // Clean disk reload shrinking buffer must clear stale OOB decorations
        assert_eq!(
            k.apply_disk_change(a, b"hi").unwrap(),
            ExternalChangeOutcome::Reloaded
        );
        assert!(k.decorations_for(a).unwrap().is_empty());
    }

    #[cfg(unix)]
    {
        let f1 = dir.path().join("orig.txt");
        let f2 = dir.path().join("hard.txt");
        std::fs::write(&f1, b"init\n").unwrap();
        std::fs::hard_link(&f1, &f2).unwrap();

        let b1 = k.open_buffer(BufferSource::FilePath(f1.clone())).unwrap();
        let b2 = k.open_buffer(BufferSource::FilePath(f2.clone())).unwrap();
        // Detected immediately at open time via (dev, ino)
        assert_eq!(k.open_aliases(b2).unwrap(), vec![b1]);

        k.apply_edit(
            b1,
            EditOp::ReplaceBytes {
                range: 0..4,
                bytes: b"AAAA".to_vec(),
            },
        )
        .unwrap();
        k.save_buffer(b1).unwrap();
        // Hardlink sibling is flagged with DiskConflict so it cannot silently diverge
        assert!(matches!(k.save_buffer(b2), Err(KernelError::DiskConflict)));
    }
}

#[test]
fn test_v025_paged_disk_change_stays_paged_read_bytes_cap_and_kernel_parent_swap_guard() {
    use std::io::{Seek, SeekFrom, Write};

    let dir = tempfile::tempdir().unwrap();
    let big = dir.path().join("paged300m.log");
    let total_len: u64 = 300 * 1024 * 1024;
    {
        let mut f = std::fs::File::create(&big).unwrap();
        f.set_len(total_len).unwrap();
        f.seek(SeekFrom::Start(0)).unwrap();
        f.write_all(b"HEAD_V1\nSECOND\n").unwrap();
    }

    let mut k = Kernel::new();
    let id = k.open_buffer(BufferSource::FilePath(big.clone())).unwrap();
    assert!(k.is_file_backed(id).unwrap());

    // read_bytes > 16 MiB on paged buffer must error cleanly instead of silently truncating
    assert!(matches!(
        k.read_bytes(id, None, 0..20 * 1024 * 1024),
        Err(KernelError::InvalidRange)
    ));

    // External in-place modification on a >256 MiB paged file must reload as paged (NOT into RAM)
    {
        let mut f = std::fs::OpenOptions::new().write(true).open(&big).unwrap();
        f.seek(SeekFrom::Start(0)).unwrap();
        f.write_all(b"HEAD_V2\n").unwrap();
    }
    assert_eq!(
        k.check_disk_change(id).unwrap(),
        ExternalChangeOutcome::Reloaded
    );
    assert!(
        k.is_file_backed(id).unwrap(),
        "external change on paged file must NOT promote it into RAM"
    );
    assert_eq!(k.read_bytes(id, None, 0..8).unwrap(), b"HEAD_V2\n");
    // F5 opt-in now unlocks OOM-safe Piece-Table editing on 300 MiB while snapshot_buffer
    // still refuses to flatten 300 MiB into RAM!
    k.allow_large_file_editing(id).unwrap();
    assert!(matches!(
        k.snapshot_buffer(id),
        Err(KernelError::NotEditableText)
    ));
    k.apply_edit(
        id,
        EditOp::ReplaceBytes {
            range: 0..7,
            bytes: b"HEAD_V3".to_vec(),
        },
    )
    .unwrap();
    assert_eq!(k.read_bytes(id, None, 0..8).unwrap(), b"HEAD_V3\n");
    k.save_buffer(id).unwrap();
    assert!(k.is_file_backed(id).unwrap());
    assert!(!k.buffer_info(id).unwrap().is_dirty);

    // Metadata-only touch/hardlink on a dirty paged file must NOT trap edits:
    // KeepInMemory refreshes backing stat so Ctrl+S succeeds, and Save-As always works.
    k.apply_edit(
        id,
        EditOp::ReplaceBytes {
            range: 0..7,
            bytes: b"HEAD_V4".to_vec(),
        },
    )
    .unwrap();
    #[cfg(unix)]
    {
        let hl = dir.path().join("paged_hardlink.log");
        std::fs::hard_link(&big, &hl).unwrap(); // bumps ctime without changing bytes
        assert_eq!(
            k.check_disk_change(id).unwrap(),
            ExternalChangeOutcome::ConflictFlagged
        );
        k.resolve_conflict(id, ConflictResolution::KeepInMemory)
            .unwrap();
        k.save_buffer(id).unwrap();
        assert_eq!(k.read_bytes(id, None, 0..8).unwrap(), b"HEAD_V4\n");
    }

    // Crash recovery DRMJRN03 delta journal on 300 MiB Piece-Table file (zero OOM!)
    let rec_dir = dir.path().join("paged_rec");
    k.apply_edit(
        id,
        EditOp::ReplaceBytes {
            range: 0..7,
            bytes: b"CRASHED".to_vec(),
        },
    )
    .unwrap();
    let jpath = k
        .flush_recovery_journal(id, &rec_dir, "paged300m")
        .unwrap();
    let jlen = std::fs::metadata(&jpath).unwrap().len();
    assert!(jlen < 1024, "paged journal must be delta-sized (<1 KiB), got {jlen}");
    k.close_buffer(id).unwrap();

    // Scan and restore onto a lazy PagedFile (no 300 MiB RAM materialization!)
    let pending = k.scan_recoveries(&rec_dir).unwrap();
    assert_eq!(pending.len(), 1);
    assert!(pending[0].bytes.is_empty());
    assert!(pending[0].replayed_deltas.is_some());
    let restored = k.restore_recovery(&pending[0]).unwrap();
    assert!(k.is_file_backed(restored).unwrap());
    assert!(k.buffer_info(restored).unwrap().is_dirty);
    assert_eq!(k.read_bytes(restored, None, 0..8).unwrap(), b"CRASHED\n");
    k.close_buffer(restored).unwrap();

    // If backing file changes externally before replay, scan must refuse & clean up journal
    {
        let mut f = std::fs::OpenOptions::new().write(true).open(&big).unwrap();
        f.seek(SeekFrom::Start(0)).unwrap();
        f.write_all(b"MUTATED\n").unwrap();
    }
    assert!(k.scan_recoveries(&rec_dir).unwrap().is_empty());

    // Kernel-level parent-directory symlink-swap TOCTOU guard (Unix)
    #[cfg(unix)]
    {
        let outside = tempfile::tempdir().unwrap();
        let sub = dir.path().join("sub");
        let out_dir = outside.path().join("out");
        std::fs::create_dir_all(&sub).unwrap();
        std::fs::create_dir_all(&out_dir).unwrap();
        let target = sub.join("secret.txt");
        let victim = out_dir.join("secret.txt");
        std::fs::write(&target, b"hello\n").unwrap();
        std::fs::write(&victim, b"hello\n").unwrap();

        let b = k.open_buffer(BufferSource::FilePath(target)).unwrap();
        k.apply_edit(
            b,
            EditOp::ReplaceBytes {
                range: 0..5,
                bytes: b"PWNED".to_vec(),
            },
        )
        .unwrap();
        std::fs::remove_dir_all(&sub).unwrap();
        std::os::unix::fs::symlink(&out_dir, &sub).unwrap();

        assert!(matches!(k.save_buffer(b), Err(KernelError::Io(_))));
        assert_eq!(std::fs::read(&victim).unwrap(), b"hello\n");
    }
}

#[test]
fn test_v032_over_16mib_chunked_journal_edit_inside_dirty_cap_scoped_lsp_and_symlink_save() {
    use std::io::{Seek, SeekFrom, Write};

    let dir = tempfile::tempdir().unwrap();
    let rec_dir = dir.path().join("rec032");
    let big = dir.path().join("big80m.log");
    let base_len: usize = 80 * 1024 * 1024;
    {
        let mut f = std::fs::File::create(&big).unwrap();
        f.set_len(base_len as u64).unwrap();
        f.seek(SeekFrom::Start(0)).unwrap();
        f.write_all(b"0123456789HEADER\n").unwrap();
    }

    let mut k = Kernel::new();
    let id = k.open_buffer(BufferSource::FilePath(big.clone())).unwrap();
    k.allow_large_file_editing(id).unwrap();

    // 1. Single insert >16 MiB (20 MiB) + edit INSIDE that pending insert BEFORE flush!
    let twenty_mib = vec![b'A'; 20 * 1024 * 1024];
    k.apply_edit(
        id,
        EditOp::ReplaceBytes {
            range: 10..10,
            bytes: twenty_mib,
        },
    )
    .unwrap();
    // Edit inside the unflushed 20 MiB insert at offset 10 + 10 MiB
    let patch_offset = 10 + 10 * 1024 * 1024;
    k.apply_edit(
        id,
        EditOp::ReplaceBytes {
            range: patch_offset..patch_offset + 5,
            bytes: b"PATCH".to_vec(),
        },
    )
    .unwrap();
    let expected_len = base_len + 20 * 1024 * 1024;
    assert_eq!(k.buffer_info(id).unwrap().byte_len, expected_len);

    // Flush journal -> must chunk >16 MiB cleanly and replay BOTH edits in exact order
    let jpath = k.flush_recovery_journal(id, &rec_dir, "big80m").unwrap();
    assert!(
        std::fs::metadata(&jpath).unwrap().len() > 20 * 1024 * 1024,
        "20 MiB insert must be journaled, not silently dropped"
    );
    k.close_buffer(id).unwrap();

    let pending = k.scan_recoveries(&rec_dir).unwrap();
    assert_eq!(pending.len(), 1);
    let restored = k.restore_recovery(&pending[0]).unwrap();
    assert_eq!(k.buffer_info(restored).unwrap().byte_len, expected_len);
    assert_eq!(k.read_bytes(restored, None, 0..15).unwrap(), b"0123456789AAAAA");
    assert_eq!(
        k.read_bytes(restored, None, patch_offset - 2..patch_offset + 7)
            .unwrap(),
        b"AAPATCHAA"
    );

    // 2. Dirty-cap overflow must be atomically refused with DirtyMemoryLimitExceeded
    let before_len = k.buffer_info(restored).unwrap().byte_len;
    let huge_overflow = vec![b'Z'; 250 * 1024 * 1024];
    let err = k
        .apply_edit(
            restored,
            EditOp::ReplaceBytes {
                range: 0..0,
                bytes: huge_overflow,
            },
        )
        .unwrap_err();
    assert!(
        matches!(err, KernelError::DirtyMemoryLimitExceeded { .. }),
        "expected DirtyMemoryLimitExceeded, got {err:?}"
    );
    assert_eq!(
        k.buffer_info(restored).unwrap().byte_len,
        before_len,
        "overflow edit must be atomically refused without partial state"
    );
    k.close_buffer(restored).unwrap();

    // 3. Scoped LSP trust token: does NOT trust workspace globally, blocks other programs,
    //    and dies immediately on set_workspace_trusted(ws, false).
    let ws = k.open_workspace(dir.path().to_path_buf());
    assert!(!k.is_workspace_trusted(ws).unwrap());
    let scoped = k
        .mint_explicit_command_token(ws, "rust-analyzer")
        .unwrap();
    assert!(
        !k.is_workspace_trusted(ws).unwrap(),
        "scoped LSP token must NOT mark workspace globally trusted"
    );
    assert!(matches!(
        k.mint_trust_token(ws),
        Err(KernelError::UntrustedWorkspace)
    ));
    let mut prebuilt =
        dream_platform::trusted_background_command(&scoped, "rust-analyzer").unwrap();
    assert_eq!(
        dream_platform::trusted_background_command(&scoped, "sh").unwrap_err(),
        dream_platform::TrustError::ProgramNotAllowed
    );
    k.set_workspace_trusted(ws, false).unwrap();
    assert!(!scoped.is_active());
    assert!(
        matches!(
            prebuilt.spawn(),
            Err(dream_platform::TrustedSpawnError::Trust(
                dream_platform::TrustError::TokenRevoked
            ))
        ),
        "pre-built TrustedCommand must fail at spawn time after trust revocation"
    );
    assert_eq!(
        dream_platform::trusted_background_command(&scoped, "rust-analyzer").unwrap_err(),
        dream_platform::TrustError::TokenRevoked
    );

    // 4. DiskRef symlink save preserves symlink & surfaces BufferInfo.symlink_target (Unix)
    #[cfg(unix)]
    {
        let link = dir.path().join("link_to_big80m.log");
        std::os::unix::fs::symlink(&big, &link).unwrap();
        let sym_buf = k.open_buffer(BufferSource::FilePath(link.clone())).unwrap();
        let info = k.buffer_info(sym_buf).unwrap();
        assert_eq!(
            info.symlink_target,
            Some(std::fs::canonicalize(&big).unwrap()),
            "BufferInfo must surface resolved symlink_target"
        );
        k.allow_large_file_editing(sym_buf).unwrap();
        k.apply_edit(
            sym_buf,
            EditOp::ReplaceBytes {
                range: 0..4,
                bytes: b"SYML".to_vec(),
            },
        )
        .unwrap();
        k.save_buffer(sym_buf).unwrap();
        assert!(
            std::fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink(),
            "DiskRef save must preserve the symlink rather than forking it"
        );
        let mut head = [0u8; 4];
        use std::io::Read;
        std::fs::File::open(&big)
            .unwrap()
            .read_exact(&mut head)
            .unwrap();
        assert_eq!(&head, b"SYML");

        // 5. External mid-session symlink retarget (even to a target with identical bytes!)
        //    must be caught at save time with DiskConflict, never silently writing to the new target.
        let target_a = dir.path().join("target_a.txt");
        let target_b = dir.path().join("target_b.txt");
        let retarget_link = dir.path().join("retarget.txt");
        std::fs::write(&target_a, b"identical\n").unwrap();
        std::fs::write(&target_b, b"identical\n").unwrap();
        std::os::unix::fs::symlink(&target_a, &retarget_link).unwrap();

        let rb = k
            .open_buffer(BufferSource::FilePath(retarget_link.clone()))
            .unwrap();
        assert_eq!(
            k.buffer_editability(rb).unwrap(),
            dream_buffer::Editability::EditableText
        );
        k.apply_edit(
            rb,
            EditOp::ReplaceBytes {
                range: 0..1,
                bytes: b"X".to_vec(),
            },
        )
        .unwrap();
        // Retarget symlink externally to target_b (same bytes!)
        std::fs::remove_file(&retarget_link).unwrap();
        std::os::unix::fs::symlink(&target_b, &retarget_link).unwrap();
        assert!(
            matches!(k.save_buffer(rb), Err(KernelError::DiskConflict)),
            "external symlink retarget must trigger DiskConflict even when bytes match"
        );
        // Direct save_buffer_as with exact path, `..` traversal spelling, or symlink alias
        // must ALL route through save_buffer guards (never bypassing DiskConflict)!
        assert!(
            matches!(
                k.save_buffer_as(rb, retarget_link.clone()),
                Err(KernelError::DiskConflict)
            ),
            "same-path save_buffer_as must route through save_buffer guards"
        );
        let sub_dir = dir.path().join("sub_spelling");
        std::fs::create_dir_all(&sub_dir).unwrap();
        let dotdot_spelling = sub_dir.join("..").join("retarget.txt");
        assert!(
            matches!(
                k.save_buffer_as(rb, dotdot_spelling),
                Err(KernelError::DiskConflict)
            ),
            "dir/sub/../retarget.txt spelling must route through save_buffer guards"
        );
        let alias_link = dir.path().join("alias_to_retarget.txt");
        std::os::unix::fs::symlink(&retarget_link, &alias_link).unwrap();
        assert!(
            matches!(
                k.save_buffer_as(rb, alias_link),
                Err(KernelError::DiskConflict)
            ),
            "alias symlink -> retarget.txt must route through save_buffer guards"
        );
        assert_eq!(std::fs::read(&target_b).unwrap(), b"identical\n");
    }
}

#[test]
fn test_v036_paged_20k_sequential_and_scattered_edits_undo_redo_and_save() {
    use std::io::{Read, Seek, SeekFrom, Write};

    let dir = tempfile::tempdir().unwrap();
    let big = dir.path().join("paged70m.log");
    let base_len: usize = 70 * 1024 * 1024;
    {
        let mut f = std::fs::File::create(&big).unwrap();
        f.set_len(base_len as u64).unwrap();
        f.seek(SeekFrom::Start(0)).unwrap();
        f.write_all(b"START").unwrap();
    }

    let mut k = Kernel::new();
    let id = k.open_buffer(BufferSource::FilePath(big.clone())).unwrap();
    k.allow_large_file_editing(id).unwrap();

    // 1. 20,000 sequential 1-byte appends at EOF (must stay flat via PieceTree + 4 KiB Mem merge)
    for i in 0..20_000usize {
        let len = k.buffer_info(id).unwrap().byte_len;
        k.apply_edit(
            id,
            EditOp::ReplaceBytes {
                range: len..len,
                bytes: vec![b'a' + (i % 26) as u8],
            },
        )
        .unwrap();
    }
    assert_eq!(k.buffer_info(id).unwrap().byte_len, base_len + 20_000);
    assert_eq!(
        k.read_bytes(id, None, base_len..base_len + 26).unwrap(),
        b"abcdefghijklmnopqrstuvwxyz"
    );

    // 2. Undo 50 merged bytes & redo 25 of them -> exact bytes across merged Piece::Mem
    for _ in 0..50 {
        k.undo(id).unwrap();
    }
    assert_eq!(k.buffer_info(id).unwrap().byte_len, base_len + 19_950);
    for _ in 0..25 {
        k.redo(id).unwrap();
    }
    assert_eq!(k.buffer_info(id).unwrap().byte_len, base_len + 19_975);

    // 3. 2,000 scattered inserts across the 70 MiB file (O(log P) PieceTree)
    for i in 0..2_000usize {
        let off = (i * 31_337) % base_len;
        k.apply_edit(
            id,
            EditOp::ReplaceBytes {
                range: off..off,
                bytes: b"X".to_vec(),
            },
        )
        .unwrap();
    }
    let expected_len = base_len + 19_975 + 2_000;
    assert_eq!(k.buffer_info(id).unwrap().byte_len, expected_len);

    // 4. Atomic save + rebase after 22k edits -> exact on-disk size & contents
    k.save_buffer(id).unwrap();
    assert!(!k.buffer_info(id).unwrap().is_dirty);
    assert_eq!(std::fs::metadata(&big).unwrap().len(), expected_len as u64);
    let mut head = [0u8; 6];
    std::fs::File::open(&big)
        .unwrap()
        .read_exact(&mut head)
        .unwrap();
    assert_eq!(&head, b"XSTART");
}

#[test]
fn test_v053_p1_save_as_refuses_symlink_and_paged_workspace_rollback() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();

    // 1. Save-As must refuse an existing symlink target so precious files are never overwritten
    #[cfg(unix)]
    {
        let mut k = Kernel::new();
        let src = dir.path().join("src.txt");
        let precious = dir.path().join("precious.txt");
        let link = dir.path().join("link_to_precious.txt");
        std::fs::write(&src, "draft\n").unwrap();
        std::fs::write(&precious, "DO_NOT_TOUCH\n").unwrap();
        std::os::unix::fs::symlink(&precious, &link).unwrap();

        let id = k.open_buffer(BufferSource::FilePath(src.clone())).unwrap();
        let err = k.save_buffer_as(id, link).unwrap_err();
        assert!(
            err.to_string().contains("symlink"),
            "expected symlink refusal, got: {err}"
        );
        assert_eq!(std::fs::read_to_string(&precious).unwrap(), "DO_NOT_TOUCH\n");
    }

    // 2. Failed atomic apply_workspace_edit must roll back a >64 MiB paged buffer completely
    let big = dir.path().join("big_rollback.log");
    {
        let mut f = std::fs::File::create(&big).unwrap();
        let block = vec![b'a'; 1024 * 1024];
        for _ in 0..65 {
            f.write_all(&block).unwrap();
        }
        f.sync_all().unwrap();
    }
    let small = dir.path().join("small.txt");
    std::fs::write(&small, "abc").unwrap();

    let mut k = Kernel::new();
    let big_id = k.open_buffer(BufferSource::FilePath(big.clone())).unwrap();
    let small_id = k.open_buffer(BufferSource::FilePath(small.clone())).unwrap();
    assert!(k.is_file_backed(big_id).unwrap());
    k.allow_large_file_editing(big_id).unwrap();

    // Edit 1 mutates the paged buffer; Edit 2 intentionally fails (OOB range on small_id)
    let res = k.apply_workspace_edit(vec![
        (
            big_id,
            EditOp::ReplaceBytes {
                range: 0..4,
                bytes: b"MUT!".to_vec(),
            },
        ),
        (
            small_id,
            EditOp::ReplaceBytes {
                range: 0..999,
                bytes: b"boom".to_vec(),
            },
        ),
    ]);
    assert!(res.is_err(), "OOB second edit must fail the atomic batch");
    assert_eq!(
        k.read_bytes(big_id, None, 0..4).unwrap(),
        b"aaaa",
        "paged buffer must be rolled back verbatim on failed atomic workspace edit"
    );
    assert!(
        !k.buffer_info(big_id).unwrap().is_dirty,
        "rolled-back paged buffer must return to clean state"
    );
    assert!(
        k.redo(big_id).is_err() || k.read_bytes(big_id, None, 0..4).unwrap() == b"aaaa",
        "rollback must not arm redo stack"
    );
}
