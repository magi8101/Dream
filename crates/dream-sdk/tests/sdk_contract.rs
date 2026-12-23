#![forbid(unsafe_code)]

use dream_sdk::prelude::*;

#[test]
fn test_sdk_core_sync_edit_and_snapshot() {
    let mut kernel = Kernel::new();
    let id = kernel
        .open_buffer(BufferSource::from_bytes("core.txt", b"hello"))
        .unwrap();
    kernel
        .apply_edit(
            id,
            EditOp::ReplaceBytes {
                range: 5..5,
                bytes: b" sdk".to_vec(),
            },
        )
        .unwrap();
    let snap = kernel.snapshot_buffer(id).unwrap();
    assert_eq!(kernel.read_bytes(id, Some(snap.rev), 0..9).unwrap(), b"hello sdk");
}

#[cfg(all(feature = "async", not(target_arch = "wasm32")))]
mod async_tests {
    use dream_sdk::prelude::*;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};

    struct DummyComponent;

    impl DreamComponent for DummyComponent {
        fn id(&self) -> &'static str {
            "dummy-sdk-test"
        }

        fn on_register(&mut self, _ctx: &mut ComponentContext<'_>) {}
    }

    #[test]
    fn test_sdk_async_open_save_and_concurrent_edit_preserves_dirty_state() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("doc.txt");
    std::fs::write(&path, "hello world\n").unwrap();

    let mut kernel = Kernel::new();
    let runtime = DreamRuntime::new(None);

    // 1. Open off-thread and attach without double-reading
    let loaded = block_on(runtime.open_file_async(path.clone()).unwrap()).unwrap();
    assert_eq!(loaded.byte_len(), 12);
    let id = loaded.attach(&mut kernel);

    // 2. Sync fast-path edit
    kernel
        .apply_edit(
            id,
            EditOp::ReplaceBytes {
                range: 6..11,
                bytes: b"Dream".to_vec(),
            },
        )
        .unwrap();

    // 3. Dispatch async save, then make a NEW edit while save is in flight!
    let save = runtime.save_buffer_async(&mut kernel, id).unwrap();
    kernel
        .apply_edit(
            id,
            EditOp::ReplaceBytes {
                range: 11..11,
                bytes: b"!".to_vec(),
            },
        )
        .unwrap();

    // 4. Wait for save of earlier rev -> commit returns Ok(false) (stays dirty because "!" wasn't saved!)
    let outcome = block_on(save).unwrap();
    let became_clean = outcome.commit(&mut kernel).unwrap();
    assert!(
        !became_clean,
        "buffer must stay dirty when edits arrived during async save"
    );
    assert!(kernel.buffer_info(id).unwrap().is_dirty);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello Dream\n");
    assert_eq!(
        kernel.read_bytes(id, None, 0..13).unwrap(),
        b"hello Dream!\n"
    );

    // 5. Second save with no concurrent edits marks buffer clean
    let outcome2 = block_on(runtime.save_buffer_async(&mut kernel, id).unwrap()).unwrap();
    assert!(outcome2.commit(&mut kernel).unwrap());
    assert!(!kernel.buffer_info(id).unwrap().is_dirty);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "hello Dream!\n");
}

#[test]
fn test_sdk_save_detach_to_completion_and_abort_before_rename() {
    let dir = tempfile::tempdir().unwrap();
    let detached_path = dir.path().join("detached.txt");
    std::fs::write(&detached_path, "old").unwrap();

    let mut kernel = Kernel::new();
    let runtime = DreamRuntime::new(None);
    let id = kernel
        .open_buffer(BufferSource::FilePath(detached_path.clone()))
        .unwrap();
    kernel
        .apply_edit(
            id,
            EditOp::ReplaceBytes {
                range: 0..3,
                bytes: b"DETACHED_OK".to_vec(),
            },
        )
        .unwrap();

    // Dropping SaveHandle MUST detach-to-completion (never discard user save or leave torn file)
    let handle = runtime.save_buffer_async(&mut kernel, id).unwrap();
    drop(handle);

    let deadline = Instant::now() + Duration::from_secs(3);
    while Instant::now() < deadline {
        if std::fs::read_to_string(&detached_path).ok().as_deref() == Some("DETACHED_OK") {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        std::fs::read_to_string(&detached_path).unwrap(),
        "DETACHED_OK"
    );

    // Explicit abort_before_rename on a pre-cancelled large snapshot leaves target untouched + 0 temp files
    let abort_path = dir.path().join("abort.txt");
    std::fs::write(&abort_path, "ORIGINAL").unwrap();
    let big_id = kernel
        .open_buffer(BufferSource::from_bytes_with_path(
            "abort.txt",
            abort_path.clone(),
            &vec![b'Z'; 4 * 1024 * 1024],
        ))
        .unwrap();
    let snap = kernel.snapshot_buffer(big_id).unwrap();
    let save_handle = runtime
        .save_snapshot_async(big_id, abort_path.clone(), snap)
        .unwrap();
    save_handle.abort_before_rename();
    let res = block_on(save_handle);
    // Either aborted cleanly before rename (target == ORIGINAL) or completed atomically (never torn!)
    match res {
        Err(SdkError::Cancelled) => {
            assert_eq!(std::fs::read_to_string(&abort_path).unwrap(), "ORIGINAL");
        }
        Ok(_) => {
            assert_eq!(std::fs::metadata(&abort_path).unwrap().len(), 4 * 1024 * 1024);
        }
        other => panic!("unexpected result: {other:?}"),
    }
    // Zero leftover temp files in directory
    let leftovers: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .filter_map(Result::ok)
        .filter(|e| e.file_name().to_string_lossy().contains("dream-sdk-tmp"))
        .collect();
    assert!(leftovers.is_empty(), "leftover temp files: {leftovers:?}");
}

#[test]
fn test_sdk_search_coalescing_stale_suppression_and_queue_backpressure() {
    let mut kernel = Kernel::new();
    let mut big = vec![b'a'; 8 * 1024 * 1024];
    big[7 * 1024 * 1024..7 * 1024 * 1024 + 6].copy_from_slice(b"TARGET");
    let id = kernel
        .open_buffer(BufferSource::from_bytes("big.txt", &big))
        .unwrap();
    let snap = kernel.snapshot_buffer(id).unwrap();

    // Single worker + small queue to test both search superseding and QueueFull cleanly.
    // Occupy the single worker with a search on a separate buffer so `s1` is deterministically
    // queued and superseded by `s2` even on fast CPUs (e.g. Apple Silicon).
    let id_busy = kernel
        .open_buffer(BufferSource::from_bytes("busy.txt", &big))
        .unwrap();
    let snap_busy = kernel.snapshot_buffer(id_busy).unwrap();
    let runtime = DreamRuntime::with_capacity(1, 3, None);

    let s_busy = runtime
        .search_snapshot_async(id_busy, snap_busy, 0, b"NOT_FOUND_BUSY".to_vec(), false)
        .unwrap();
    let s1 = runtime
        .search_snapshot_async(id, snap.clone(), 0, b"NOT_FOUND_ZZZZ".to_vec(), false)
        .unwrap();
    let s2 = runtime
        .search_snapshot_async(id, snap.clone(), 0, b"TARGET".to_vec(), false)
        .unwrap();

    assert_eq!(block_on(s1), Err(SdkError::Cancelled));
    assert_eq!(block_on(s2), Ok(Some(7 * 1024 * 1024)));
    assert_eq!(block_on(s_busy), Ok(None));

    // Verify QueueFull backpressure when submitting unkeyed jobs faster than 1 worker drains
    let dir = tempfile::tempdir().unwrap();
    let f1 = dir.path().join("f1.txt");
    std::fs::write(&f1, "x").unwrap();
    let mut saw_queue_full = false;
    let mut tasks = Vec::new();
    for i in 0..32 {
        let p = dir.path().join(format!("q_{i}.txt"));
        match runtime.create_file_async(p) {
            Ok(t) => tasks.push(t),
            Err(SdkError::QueueFull) => {
                saw_queue_full = true;
                break;
            }
            Err(other) => panic!("unexpected error: {other:?}"),
        }
    }
    for t in tasks {
        let _ = block_on(t);
    }
    assert!(saw_queue_full, "expected bounded queue to return QueueFull under flood");
}

#[test]
fn test_sdk_redraw_coalescer_prevents_waker_storm_with_kernel_inbox() {
    let wakes = Arc::new(AtomicUsize::new(0));
    let w = Arc::clone(&wakes);
    let coalescer = RedrawCoalescer::new(move || {
        w.fetch_add(1, Ordering::Relaxed);
    });

    let mut kernel = Kernel::new();
    kernel.set_waker(coalescer.as_waker_fn());
    let inbox = kernel.inbox();
    let buf_id = kernel
        .open_buffer(BufferSource::from_bytes("a.rs", b"fn a() {}\n"))
        .unwrap();
    let rev = kernel.buffer_rev(buf_id).unwrap();
    let comp_id = kernel.register_component(DummyComponent);

    // Flood 2,000 inbox messages before the UI frame runs -> MUST wake GUI at most ONCE!
    for _ in 0..2_000 {
        inbox
            .send(InboxMessage::SetDecorations {
                component_id: comp_id,
                buffer_id: buf_id,
                rev,
                items: Vec::new(),
            })
            .unwrap();
    }
    assert_eq!(
        wakes.load(Ordering::Relaxed),
        1,
        "2,000 inbox messages must coalesce into 1 GUI wakeup"
    );

    // Begin frame BEFORE pumping inbox -> clears pending flag cleanly
    coalescer.begin_frame();
    assert_eq!(kernel.pump_inbox(), 2_000);

    // Next message after begin_frame wakes GUI again (zero lost wakeups!)
    inbox
        .send(InboxMessage::SetDecorations {
            component_id: comp_id,
            buffer_id: buf_id,
            rev,
            items: Vec::new(),
        })
        .unwrap();
    assert_eq!(wakes.load(Ordering::Relaxed), 2);
}

#[test]
fn test_sdk_async_explorer_fs_ops_disk_check_recovery_and_embedded_tui() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = DreamRuntime::new(None);

    let sub = dir.path().join("alpha");
    block_on(runtime.create_dir_async(sub.clone()).unwrap()).unwrap();
    let f = sub.join("note.txt");
    block_on(runtime.create_file_async(f.clone()).unwrap()).unwrap();
    std::fs::write(&f, "hi").unwrap();

    let entries = block_on(runtime.list_directory_async(dir.path().to_path_buf()).unwrap()).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "alpha");
    assert_eq!(entries[0].kind, FsEntryKind::Directory);

    let fp = DiskFingerprint::from_bytes(b"hi");
    let mut kernel = Kernel::new();
    let id = kernel.open_buffer(BufferSource::FilePath(f.clone())).unwrap();
    assert_eq!(
        block_on(
            runtime
                .check_disk_change_async(id, f.clone(), Some(fp))
                .unwrap()
        )
        .unwrap(),
        DiskCheckResult::Unchanged
    );

    std::fs::write(&f, "changed!").unwrap();
    assert!(matches!(
        block_on(
            runtime
                .check_disk_change_async(id, f.clone(), Some(fp))
                .unwrap()
        )
        .unwrap(),
        DiskCheckResult::Changed(_)
    ));

    let f2 = sub.join("renamed.txt");
    block_on(runtime.rename_path_async(f, f2.clone(), false).unwrap()).unwrap();
    assert!(f2.exists());

    let rec_dir = dir.path().join("rec");
    let recs = block_on(runtime.scan_recoveries_async(rec_dir.clone()).unwrap()).unwrap();
    assert!(recs.is_empty());

    // Default-enabled embedded TUI through dream_sdk::tui
    #[cfg(feature = "tui")]
    {
        let app = TuiApp::open(Some(f2.clone()), rec_dir).unwrap();
        assert_eq!(app.view_mode, ViewMode::Text);
    }
    #[cfg(not(feature = "tui"))]
    let _ = (f2, rec_dir);

    block_on(runtime.delete_path_async(sub.clone()).unwrap()).unwrap();
    assert!(!sub.exists());
}

    #[test]
    fn test_sdk_v041_reserved_save_and_journal_lane_never_gets_queue_full() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("priority.txt");
        std::fs::write(&path, "old").unwrap();

        let mut kernel = Kernel::new();
        let id = kernel
            .open_buffer(BufferSource::FilePath(path.clone()))
            .unwrap();
        kernel
            .apply_edit(
                id,
                EditOp::ReplaceBytes {
                    range: 0..3,
                    bytes: b"NEW_V1".to_vec(),
                },
            )
            .unwrap();

        // 1 worker + general queue bound 1: saturate worker + general queue with searches/scans
        let big = vec![b'a'; 12 * 1024 * 1024];
        let big_id = kernel
            .open_buffer(BufferSource::from_bytes("big.txt", &big))
            .unwrap();
        let big_snap = kernel.snapshot_buffer(big_id).unwrap();

        let runtime = DreamRuntime::with_capacity(1, 1, None);
        let slow_search = runtime
            .search_snapshot_async(big_id, big_snap, 0, b"MISSING_ZZZZ".to_vec(), false)
            .unwrap();
        // Fill general queue bound (1) with a directory scan
        let _q1 = runtime.list_directory_async(dir.path().to_path_buf());
        let mut saw_general_full = false;
        let mut extra_scans = Vec::new();
        for i in 0..8 {
            match runtime.list_directory_async(dir.path().join(format!("d{i}"))) {
                Ok(t) => extra_scans.push(t),
                Err(SdkError::QueueFull) => {
                    saw_general_full = true;
                    break;
                }
                Err(other) => panic!("unexpected error: {other:?}"),
            }
        }
        assert!(
            saw_general_full,
            "general queue must still return retryable QueueFull under saturation"
        );

        // Reserved durable lane: Ctrl+S save MUST be accepted even while general queue is full!
        let save_v1 = runtime.save_buffer_async(&mut kernel, id).unwrap();

        // Repeated save while queued coalesces sanely (latest state wins)
        kernel
            .apply_edit(
                id,
                EditOp::ReplaceBytes {
                    range: 0..6,
                    bytes: b"NEW_V2".to_vec(),
                },
            )
            .unwrap();
        let save_v2 = runtime.save_buffer_async(&mut kernel, id).unwrap();

        // Journal flush also uses the reserved durable lane (never QueueFull)
        let rec_dir = dir.path().join("rec");
        let jrn_task = runtime
            .flush_journal_async(&mut kernel, id, rec_dir.clone(), "doc-priority".to_owned())
            .unwrap();

        // Let slow search cancel cleanly so worker drains durable jobs immediately
        slow_search.cancel();
        let _ = block_on(slow_search);
        for t in extra_scans {
            t.cancel();
            let _ = block_on(t);
        }

        // v1 either superseded (Cancelled) or completed before v2; v2 MUST succeed and win on disk!
        let _ = block_on(save_v1);
        let out_v2 = block_on(save_v2).unwrap();
        assert!(out_v2.commit(&mut kernel).unwrap());
        assert!(!kernel.buffer_info(id).unwrap().is_dirty);
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "NEW_V2");

        let jrn_path = block_on(jrn_task).unwrap();
        assert!(jrn_path.exists());
    }

    #[test]
    fn test_sdk_v041_shutdown_and_drop_drain_queued_saves_and_cancel_non_durable() {
        let dir = tempfile::tempdir().unwrap();

        // Probe A: queued detached save survives Drop of DreamRuntime
        let path_a = dir.path().join("drop_drain.txt");
        std::fs::write(&path_a, "old").unwrap();
        let mut kernel = Kernel::new();
        let id_a = kernel
            .open_buffer(BufferSource::FilePath(path_a.clone()))
            .unwrap();
        kernel
            .apply_edit(
                id_a,
                EditOp::ReplaceBytes {
                    range: 0..3,
                    bytes: b"SAVED_ON_DROP".to_vec(),
                },
            )
            .unwrap();
        let big = vec![b'x'; 16 * 1024 * 1024];
        let big_id = kernel
            .open_buffer(BufferSource::from_bytes("big.txt", &big))
            .unwrap();
        let big_snap = kernel.snapshot_buffer(big_id).unwrap();

        {
            let runtime = DreamRuntime::with_capacity(1, 4, None);
            let _slow = runtime
                .search_snapshot_async(big_id, big_snap.clone(), 0, b"NOPE_ZZZ".to_vec(), false)
                .unwrap();
            let save_handle = runtime.save_buffer_async(&mut kernel, id_a).unwrap();
            drop(save_handle); // detach-to-completion
            // Dropping runtime MUST drain queued durable save before joining!
        }
        assert_eq!(std::fs::read_to_string(&path_a).unwrap(), "SAVED_ON_DROP");

        // Probe B: explicit shutdown() drains queued save with Ok (not Cancelled) while cancelling queued non-durable work
        let path_b = dir.path().join("shutdown_drain.txt");
        std::fs::write(&path_b, "old").unwrap();
        let id_b = kernel
            .open_buffer(BufferSource::FilePath(path_b.clone()))
            .unwrap();
        kernel
            .apply_edit(
                id_b,
                EditOp::ReplaceBytes {
                    range: 0..3,
                    bytes: b"SAVED_ON_SHUTDOWN".to_vec(),
                },
            )
            .unwrap();

        let mut runtime = DreamRuntime::with_capacity(1, 4, None);
        let slow = runtime
            .search_snapshot_async(big_id, big_snap, 0, b"NOPE_ZZZ".to_vec(), false)
            .unwrap();
        let queued_scan = runtime
            .list_directory_async(dir.path().to_path_buf())
            .unwrap();
        let save_handle = runtime.save_buffer_async(&mut kernel, id_b).unwrap();

        runtime.shutdown();

        let out = block_on(save_handle).expect("drained save handle must resolve Ok, not Cancelled");
        assert!(out.commit(&mut kernel).unwrap());
        assert_eq!(std::fs::read_to_string(&path_b).unwrap(), "SAVED_ON_SHUTDOWN");
        // Non-durable queued/in-flight work cancelled on shutdown
        let _ = block_on(slow);
        let scan_res = block_on(queued_scan);
        assert!(
            matches!(scan_res, Err(SdkError::Cancelled) | Ok(_)),
            "unexpected scan result: {scan_res:?}"
        );
    }

    #[test]
    fn test_sdk_v041_paged_70mib_async_save_search_symlink_conflict_concurrent_edit_and_abort() {
        let dir = tempfile::tempdir().unwrap();
        let real_path = dir.path().join("real_70mib.bin");
        // Create 70 MiB file (>64 MiB disk-paged threshold)
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&real_path).unwrap();
            let block = vec![b'A'; 1024 * 1024];
            for _ in 0..70 {
                f.write_all(&block).unwrap();
            }
            f.sync_all().unwrap();
        }

        // On Unix, open through a symlink to verify truename routing preserves the symlink!
        #[cfg(unix)]
        let open_path = {
            let link_path = dir.path().join("link_70mib.bin");
            std::os::unix::fs::symlink(&real_path, &link_path).unwrap();
            link_path
        };
        #[cfg(not(unix))]
        let open_path = real_path.clone();

        let mut kernel = Kernel::new();
        let runtime = DreamRuntime::new(None);

        let loaded = block_on(runtime.open_file_async(open_path.clone()).unwrap()).unwrap();
        assert_eq!(loaded.byte_len(), 70 * 1024 * 1024);
        let id = loaded.attach(&mut kernel);
        assert_eq!(
            kernel.buffer_editability(id).unwrap(),
            Editability::LargeFileReadOnly
        );

        // Before F5 opt-in, save_buffer_async cleanly refuses read-only paged file
        assert_eq!(
            runtime.save_buffer_async(&mut kernel, id).unwrap_err(),
            SdkError::Kernel(KernelError::NotEditableText)
        );

        // Enable F5 large-file editing and apply an edit near the start and end
        kernel.allow_large_file_editing(id).unwrap();
        kernel
            .apply_edit(
                id,
                EditOp::ReplaceBytes {
                    range: 0..6,
                    bytes: b"PAGED1".to_vec(),
                },
            )
            .unwrap();
        let tail_off = 70 * 1024 * 1024 - 8;
        kernel
            .apply_edit(
                id,
                EditOp::ReplaceBytes {
                    range: tail_off..tail_off + 8,
                    bytes: b"ENDMARK!".to_vec(),
                },
            )
            .unwrap();

        // Unified async search works on >64 MiB disk-paged buffers!
        let found = block_on(
            runtime
                .search_buffer_async(&mut kernel, id, 0, b"ENDMARK!".to_vec(), false)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(found, Some(tail_off));

        // 1. Paged async save + concurrent edit mid-save -> commit returns Ok(false), stays dirty
        let save1 = runtime.save_buffer_async(&mut kernel, id).unwrap();
        kernel
            .apply_edit(
                id,
                EditOp::ReplaceBytes {
                    range: 6..12,
                    bytes: b"MIDEDT".to_vec(),
                },
            )
            .unwrap();
        let out1 = block_on(save1).unwrap();
        let clean1 = out1.commit(&mut kernel).unwrap();
        assert!(!clean1, "mid-save edit on paged buffer must keep dirty flag");
        assert!(kernel.buffer_info(id).unwrap().is_dirty);

        // 2. Second paged async save with no concurrent edit -> commits clean + rebases
        let save2 = runtime.save_buffer_async(&mut kernel, id).unwrap();
        let out2 = block_on(save2).unwrap();
        let clean2 = out2.commit(&mut kernel).unwrap();
        assert!(clean2, "clean paged async save must mark buffer clean");
        assert!(!kernel.buffer_info(id).unwrap().is_dirty);

        // Verify symlink preserved on Unix and bytes exact at head & tail
        #[cfg(unix)]
        assert!(
            std::fs::symlink_metadata(&open_path)
                .unwrap()
                .file_type()
                .is_symlink(),
            "paged async save must preserve symlink via truename routing"
        );
        {
            use std::io::{Read, Seek, SeekFrom};
            let mut f = std::fs::File::open(&real_path).unwrap();
            let mut head = [0u8; 12];
            f.read_exact(&mut head).unwrap();
            assert_eq!(&head, b"PAGED1MIDEDT");
            f.seek(SeekFrom::Start(tail_off as u64)).unwrap();
            let mut tail = [0u8; 8];
            f.read_exact(&mut tail).unwrap();
            assert_eq!(&tail, b"ENDMARK!");
        }

        // 3. Abort-before-rename on paged save: never torn, zero temp leftovers
        kernel
            .apply_edit(
                id,
                EditOp::ReplaceBytes {
                    range: 0..6,
                    bytes: b"ABORTX".to_vec(),
                },
            )
            .unwrap();
        let abort_handle = runtime.save_buffer_async(&mut kernel, id).unwrap();
        abort_handle.abort_before_rename();
        let abort_res = block_on(abort_handle);
        match abort_res {
            Err(SdkError::Cancelled) => {
                use std::io::Read;
                let mut f = std::fs::File::open(&real_path).unwrap();
                let mut head = [0u8; 6];
                f.read_exact(&mut head).unwrap();
                assert_eq!(&head, b"PAGED1");
            }
            Ok(out) => {
                let _ = out.commit(&mut kernel);
            }
            other => panic!("unexpected paged abort result: {other:?}"),
        }
        let leftovers: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains("dream-paged-tmp"))
            .collect();
        assert!(leftovers.is_empty(), "leftover paged temp files: {leftovers:?}");

        // 4. External modification conflict on 70 MiB paged buffer -> refused with DiskConflict!
        {
            use std::io::{Seek, SeekFrom, Write};
            let mut f = std::fs::OpenOptions::new()
                .write(true)
                .open(&real_path)
                .unwrap();
            f.seek(SeekFrom::Start(100)).unwrap();
            f.write_all(b"EXTERNAL_TOUCH").unwrap();
            f.sync_all().unwrap();
        }
        assert_eq!(
            runtime.save_buffer_async(&mut kernel, id).unwrap_err(),
            SdkError::Kernel(KernelError::DiskConflict)
        );
    }

    #[test]
    fn test_sdk_v041_paged_line_count_exact_cycle_and_char_boundary_seams() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lines_70mib.txt");
        // 70 MiB of 60-byte lines -> 1,223,339 lines + trailing 40 bytes = 73,400,320 bytes
        let line = b"01234567890123456789012345678901234567890123456789012345678\n"; // 60 bytes
        let total_newlines = 1_223_338usize;
        {
            use std::io::Write;
            let mut f = std::fs::File::create(&path).unwrap();
            let mut batch = Vec::with_capacity(60 * 1024);
            for _ in 0..1024 {
                batch.extend_from_slice(line);
            }
            let mut rem = total_newlines;
            while rem >= 1024 {
                f.write_all(&batch).unwrap();
                rem -= 1024;
            }
            for _ in 0..rem {
                f.write_all(line).unwrap();
            }
            f.write_all(b"tail").unwrap();
            f.sync_all().unwrap();
        }
        let expected_lines = total_newlines + 1; // 1,223,339

        let mut kernel = Kernel::new();
        let runtime = DreamRuntime::new(None);
        let loaded = block_on(runtime.open_file_async(path.clone()).unwrap()).unwrap();
        let id = loaded.attach(&mut kernel);

        // 1. Immediately after open: line_count_exact MUST be false and line_count a lower bound
        let info0 = kernel.buffer_info(id).unwrap();
        assert!(!info0.line_count_exact, "fresh >64MiB paged buffer must not claim exact line_count");
        assert!(info0.line_count < expected_lines);

        // 2. After full scan to EOF (byte_to_pos at EOF): flips true + exact count
        let eof = info0.byte_len;
        let _ = kernel.byte_to_pos(id, eof, PositionEncoding::Utf8Bytes).unwrap();
        let info1 = kernel.buffer_info(id).unwrap();
        assert!(info1.line_count_exact, "scanned paged buffer must report line_count_exact = true");
        assert_eq!(info1.line_count, expected_lines);

        // 3. Mid-file edit invalidating checkpoints flips line_count_exact back to false
        kernel.allow_large_file_editing(id).unwrap();
        // Insert a 4-byte emoji + newline across a Disk/Mem seam
        kernel
            .apply_edit(
                id,
                EditOp::ReplaceBytes {
                    range: 60..60,
                    bytes: "🦀\n".as_bytes().to_vec(),
                },
            )
            .unwrap();
        let info2 = kernel.buffer_info(id).unwrap();
        assert!(!info2.line_count_exact, "mid-file edit must flip line_count_exact back to false");

        // 4. Rescanning to EOF flips true again with updated exact count (+1 newline)
        let _ = kernel
            .byte_to_pos(id, info2.byte_len, PositionEncoding::Utf8Bytes)
            .unwrap();
        let info3 = kernel.buffer_info(id).unwrap();
        assert!(info3.line_count_exact);
        assert_eq!(info3.line_count, expected_lines + 1);

        // 5. Char-boundary step semantics across DiskRef/Mem seams, exact boundaries, mid-codepoint, 0/EOF, orphan 0x80
        // At byte 60: DiskRef ends with '\n' (59..60), Mem has "🦀\n" (60..65), DiskRef resumes '0' at 65
        assert_eq!(kernel.prev_char_boundary(id, 0).unwrap(), 0);
        assert_eq!(kernel.next_char_boundary(id, info3.byte_len).unwrap(), info3.byte_len);
        // Exact boundary 60: prev steps backward to 59 ('\n'), next steps forward to 64 (end of '🦀')
        assert_eq!(kernel.prev_char_boundary(id, 60).unwrap(), 59);
        assert_eq!(kernel.next_char_boundary(id, 60).unwrap(), 64);
        // Exact boundary 64: prev steps backward to 60 (start of '🦀'), next steps forward to 65 ('\n')
        assert_eq!(kernel.prev_char_boundary(id, 64).unwrap(), 60);
        assert_eq!(kernel.next_char_boundary(id, 64).unwrap(), 65);
        // Mid-codepoint inside '🦀' (61, 62, 63): prev snaps back to 60, next snaps forward to 64
        for mid in [61usize, 62, 63] {
            assert_eq!(kernel.prev_char_boundary(id, mid).unwrap(), 60);
            assert_eq!(kernel.next_char_boundary(id, mid).unwrap(), 64);
        }

        // Invalid UTF-8 / orphan continuation bytes in a raw-byte buffer: strict 1-byte step, zero loop
        let raw_id = kernel
            .open_buffer(BufferSource::from_bytes("raw.bin", &[b'a', 0x80, 0xBF, 0xFF, b'b']))
            .unwrap();
        assert!(kernel.buffer_info(raw_id).unwrap().line_count_exact);
        assert_eq!(kernel.prev_char_boundary(raw_id, 2).unwrap(), 1);
        assert_eq!(kernel.next_char_boundary(raw_id, 1).unwrap(), 2);
        assert_eq!(kernel.prev_char_boundary(raw_id, 4).unwrap(), 3);
        assert_eq!(kernel.next_char_boundary(raw_id, 3).unwrap(), 4);
    }

    #[test]
    fn test_sdk_v041_redraw_coalescer_notifies_on_cancelled_and_failed_saves_but_not_sync_errors() {
        let dir = tempfile::tempdir().unwrap();
        let wakes = Arc::new(AtomicUsize::new(0));
        let w = Arc::clone(&wakes);
        let coalescer = RedrawCoalescer::new(move || {
            w.fetch_add(1, Ordering::Relaxed);
        });

        let runtime = DreamRuntime::with_capacity(1, 1, Some(coalescer.clone()));
        let mut kernel = Kernel::new();

        // 1. Synchronous submission error (NoPathAssigned) does NOT fire notify()
        let untitled = kernel
            .open_buffer(BufferSource::from_bytes("u.txt", b"hi"))
            .unwrap();
        assert_eq!(
            runtime.save_buffer_async(&mut kernel, untitled).unwrap_err(),
            SdkError::Kernel(KernelError::NoPathAssigned)
        );
        assert_eq!(wakes.load(Ordering::Relaxed), 0);

        // 2. Cancelled SaveHandle (abort_before_rename) DOES fire notify()
        let p = dir.path().join("notify.txt");
        std::fs::write(&p, "init").unwrap();
        let big = vec![b'Z'; 4 * 1024 * 1024];
        let id = kernel
            .open_buffer(BufferSource::from_bytes_with_path("notify.txt", p.clone(), &big))
            .unwrap();
        let snap = kernel.snapshot_buffer(id).unwrap();
        coalescer.begin_frame();
        let h_cancel = runtime.save_snapshot_async(id, p.clone(), snap.clone()).unwrap();
        h_cancel.abort_before_rename();
        let _ = block_on(h_cancel);
        assert!(
            wakes.load(Ordering::Relaxed) >= 1,
            "cancelled/completed SaveHandle must trigger RedrawCoalescer::notify()"
        );

        // 3. Failed SaveHandle (Io error writing into a directory path) DOES fire notify()
        let before_fail = wakes.load(Ordering::Relaxed);
        coalescer.begin_frame();
        let dir_target = dir.path().join("is_a_dir");
        std::fs::create_dir(&dir_target).unwrap();
        let h_fail = runtime.save_snapshot_async(id, dir_target, snap).unwrap();
        assert!(matches!(block_on(h_fail), Err(SdkError::Io(_))));
        assert!(
            wakes.load(Ordering::Relaxed) > before_fail,
            "failed SaveHandle must trigger RedrawCoalescer::notify()"
        );
    }

    #[test]
    fn paged_buffer_refuses_in_memory_only_apis_instead_of_returning_empty() {
        use std::io::{Seek, SeekFrom, Write};

        let dir = tempfile::tempdir().unwrap();
        let big = dir.path().join("paged_70mib.log");
        let total_len: u64 = 70 * 1024 * 1024;
        {
            let mut f = std::fs::File::create(&big).unwrap();
            f.set_len(total_len).unwrap();
            f.seek(SeekFrom::Start(0)).unwrap();
            f.write_all(b"first_line_ok\nsecond_line_ok\n").unwrap();
        }

        // Direct EditBuffer contract
        let mut buf = EditBuffer::load_path(&big).unwrap();
        assert!(buf.is_file_backed());
        assert_eq!(buf.decoded_utf8(), None);
        assert_eq!(
            buf.try_snapshot().unwrap_err(),
            BufferError::PagedBufferUnsupported
        );
        assert_eq!(
            buf.try_raw_bytes().unwrap_err(),
            BufferError::PagedBufferUnsupported
        );
        assert!(matches!(
            buf.try_chunks(),
            Err(BufferError::PagedBufferUnsupported)
        ));
        buf.allow_large_file_editing();
        assert_eq!(buf.decoded_utf8(), None);
        assert_eq!(
            buf.try_snapshot().unwrap_err(),
            BufferError::PagedBufferUnsupported
        );

        // Kernel + SDK contract
        let mut kernel = Kernel::new();
        let runtime = DreamRuntime::new(None);
        let loaded = block_on(runtime.open_file_async(big).unwrap()).unwrap();
        let id = loaded.attach(&mut kernel);
        assert!(kernel.is_file_backed(id).unwrap());
        assert_eq!(
            kernel.snapshot_buffer(id).unwrap_err(),
            KernelError::NotEditableText
        );
        let lines = kernel.read_lines(id, None, 0, 2).unwrap();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0], LineText::Utf8("first_line_ok".to_owned()));
        assert_eq!(
            kernel.read_bytes(id, None, 0..14).unwrap(),
            b"first_line_ok\n"
        );
    }

    #[test]
    fn sdk_version_and_platform_prelude_exports_available() {
        assert_eq!(SDK_API_VERSION, (0, 5, 6));
        let _arch: HostArch = HostArch::current();
        let _os: HostOs = HostOs::current();
        let _display: DisplayState = probe_display();
        let _dirs: DreamDirs = DreamDirs::resolve();
        const {
            assert!(dream_sdk::buffer::recovery::MAX_RECOVERY_JOURNAL_BYTES > 0);
        }
    }

    #[cfg(feature = "readers")]
    #[test]
    fn readers_feature_exposes_pure_rust_readers() {
        let md = dream_sdk::readers::markdown::parse("# Hello Dream\n");
        assert!(!md.blocks.is_empty());

        let csv = dream_sdk::readers::csv::build_viewport(
            Some("a,b"),
            &["1,2".to_owned()],
            1,
            Some("sample.csv"),
        );
        assert_eq!(csv.headers, vec!["a", "b"]);

        let hex = dream_sdk::readers::data::format_hex_rows(0, b"DREAM");
        assert_eq!(hex.len(), 1);
    }
}
