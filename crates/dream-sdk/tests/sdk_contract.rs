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

    // Single worker + small queue to test both search superseding and QueueFull cleanly
    let runtime = DreamRuntime::with_capacity(1, 2, None);

    // Launch slow search #1, immediately supersede with search #2 on same BufferId
    let s1 = runtime
        .search_snapshot_async(id, snap.clone(), 0, b"NOT_FOUND_ZZZZ".to_vec(), false)
        .unwrap();
    let s2 = runtime
        .search_snapshot_async(id, snap.clone(), 0, b"TARGET".to_vec(), false)
        .unwrap();

    assert_eq!(block_on(s1), Err(SdkError::Cancelled));
    assert_eq!(block_on(s2), Ok(Some(7 * 1024 * 1024)));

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
}
