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
    assert_eq!(&*k.snapshot_buffer(id).unwrap().bytes, b"local\n");

    // Resolve by keeping in-memory edits, then save atomically to disk
    k.resolve_conflict(id, ConflictResolution::KeepInMemory)
        .unwrap();
    assert!(!k.buffer_info(id).unwrap().has_disk_conflict);
    k.save_buffer(id).unwrap();
    assert!(!k.buffer_info(id).unwrap().is_dirty);
    assert_eq!(std::fs::read(&file_path).unwrap(), b"local\n");
}
