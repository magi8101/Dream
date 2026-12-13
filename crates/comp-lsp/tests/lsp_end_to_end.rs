use comp_lsp::{LspClient, LspComponent, LspError, jsonrpc};
use dream_kernel::{BufferSource, DecorationKind, EditOp, Kernel};
use serde_json::json;
use std::io::{BufReader, Cursor};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

#[test]
fn test_lsp_component_trust_gate_diagnostics_and_semantic_tokens_with_utf16_emoji() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("main.rs");
    // Line 0 has a 4-byte emoji ("🦀" = 2 UTF-16 code units), so "bad" starts at UTF-16 col 11
    let src = "let x = \"🦀\"; bad();\n";
    std::fs::write(&file, src).unwrap();

    let mut k = Kernel::new();
    let ws = k.open_workspace(dir.path().to_path_buf());
    let comp_id = k.register_component(LspComponent);
    assert!(k.list_commands().iter().any(|c| c.command_id == "lsp.restart"));

    // 1. Revoked TrustToken must refuse spawning a language server
    k.set_workspace_trusted(ws, true).unwrap();
    let token = k.mint_trust_token(ws).unwrap();
    k.set_workspace_trusted(ws, false).unwrap();
    let err = LspClient::spawn(&token, "rust-analyzer", [""; 0], comp_id, k.inbox())
        .err()
        .expect("revoked token must fail");
    assert!(matches!(err, LspError::Trust(_)));

    // 2. End-to-end JSON-RPC framing -> background reader thread -> KernelInbox -> waker -> DecorationStore
    let buf_id = k.open_buffer(BufferSource::FilePath(file.clone())).unwrap();
    let snap = k.snapshot_buffer(buf_id).unwrap();

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_clone = Arc::clone(&wakes);
    k.set_waker(Arc::new(move || {
        wakes_clone.fetch_add(1, Ordering::Relaxed);
    }));

    // Build a framed mock server response stream containing:
    // (a) textDocument/publishDiagnostics pointing at "bad" (UTF-16 col 14..17)
    // (b) textDocument/semanticTokens/full (id=1) marking "let" (col 0, len 3, keyword=15)
    let uri = dream_platform::WorkspacePath::from_path(&file)
        .to_file_url()
        .unwrap()
        .to_string();
    let mut server_wire = Vec::new();
    jsonrpc::write_message(
        &mut server_wire,
        &json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": uri,
                "diagnostics": [{
                    "range": {
                        "start": { "line": 0, "character": 14 },
                        "end": { "line": 0, "character": 17 }
                    },
                    "severity": 1,
                    "message": "cannot find function `bad`"
                }]
            }
        }),
    )
    .unwrap();
    jsonrpc::write_message(
        &mut server_wire,
        &json!({
            "jsonrpc": "2.0",
            "id": 1,
            "result": { "data": [0, 0, 3, 15, 0] }
        }),
    )
    .unwrap();

    // Feed a delayed reader via a channel-backed pipe so did_open + request_semantic_tokens
    // register before the mock server messages arrive.
    let (wire_tx, wire_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    struct ChanReader {
        rx: std::sync::mpsc::Receiver<Vec<u8>>,
        cur: Cursor<Vec<u8>>,
    }
    impl std::io::Read for ChanReader {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.cur.read(buf)?;
            if n > 0 {
                return Ok(n);
            }
            match self.rx.recv() {
                Ok(chunk) => {
                    self.cur = Cursor::new(chunk);
                    self.cur.read(buf)
                }
                Err(_) => Ok(0),
            }
        }
    }

    let client = LspClient::from_transport(
        BufReader::new(ChanReader {
            rx: wire_rx,
            cur: Cursor::new(Vec::new()),
        }),
        std::io::sink(),
        comp_id,
        k.inbox(),
    );

    let opened_uri = client.did_open(&file, "rust", buf_id, snap).unwrap();
    assert_eq!(opened_uri, uri);
    let req_id = client.request_semantic_tokens(&uri).unwrap();
    assert_eq!(req_id, 1);

    // Deliver mock server messages and close the stream
    wire_tx.send(server_wire).unwrap();
    drop(wire_tx);

    // Wait for background reader thread to fire waker for both messages
    let deadline = Instant::now() + Duration::from_secs(2);
    while wakes.load(Ordering::Relaxed) < 2 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert!(wakes.load(Ordering::Relaxed) >= 2);
    assert!(k.pump_inbox() >= 2);

    // Verify UTF-16 -> UTF-8 byte mapping across the 4-byte emoji ("bad" is at bytes 16..19!)
    let decs = k.decorations_for(buf_id).unwrap();
    assert_eq!(decs.len(), 2);
    assert_eq!(decs[0].kind, DecorationKind::Error);
    assert_eq!(&src.as_bytes()[decs[0].range.clone()], b"bad");
    assert_eq!(
        decs[0].message.as_deref(),
        Some("cannot find function `bad`")
    );
    assert_eq!(
        decs[1].kind,
        DecorationKind::Custom("syntax.keyword".to_owned())
    );
    assert_eq!(&src.as_bytes()[decs[1].range.clone()], b"let");

    // Verify editing the buffer shifts both LSP diagnostics and semantic tokens automatically
    k.apply_edit(
        buf_id,
        EditOp::ReplaceBytes {
            range: 0..0,
            bytes: b"// ".to_vec(),
        },
    )
    .unwrap();
    let shifted = k.decorations_for(buf_id).unwrap();
    assert_eq!(shifted[0].range, 19..22);
    assert_eq!(shifted[1].range, 3..6);

    // Unregistering comp-lsp cleans up its commands and all LSP decorations automatically
    k.unregister_component(comp_id).unwrap();
    assert!(k.decorations_for(buf_id).unwrap().is_empty());
    assert!(k.list_commands().is_empty());

    // Mid-surrogate UTF-16 column clamps cleanly to char start (not EOL)
    let emoji = "a🦀b";
    assert_eq!(comp_lsp::utf16::utf16_pos_to_byte(emoji.as_bytes(), 0, 1), 1);
    assert_eq!(comp_lsp::utf16::utf16_pos_to_byte(emoji.as_bytes(), 0, 2), 1);
    assert_eq!(comp_lsp::utf16::utf16_pos_to_byte(emoji.as_bytes(), 0, 3), 5);
}

#[test]
fn test_lsp_resilient_reader_and_stale_diagnostic_drop() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("resilient.rs");
    std::fs::write(&file, "let a = 1;\n").unwrap();

    let mut k = Kernel::new();
    let comp_id = k.register_component(LspComponent);
    let buf_id = k.open_buffer(BufferSource::FilePath(file.clone())).unwrap();
    // Bump buffer rev to 1 so version=0 diagnostics are stale
    k.apply_edit(
        buf_id,
        EditOp::ReplaceBytes {
            range: 0..0,
            bytes: b" ".to_vec(),
        },
    )
    .unwrap();
    let snap = k.snapshot_buffer(buf_id).unwrap();
    assert_eq!(snap.rev.0, 1);

    let uri = dream_platform::WorkspacePath::from_path(&file)
        .to_file_url()
        .unwrap()
        .to_string();

    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_clone = Arc::clone(&wakes);
    k.set_waker(Arc::new(move || {
        wakes_clone.fetch_add(1, Ordering::Relaxed);
    }));

    // Build wire stream with:
    // 1. Malformed JSON frame (must NOT kill reader thread)
    // 2. Stale publishDiagnostics (version=0 != rev 1 -> must be dropped)
    // 3. Valid publishDiagnostics (version=1 -> must be delivered!)
    let mut wire = Vec::new();
    wire.extend_from_slice(b"Content-Length: 9\r\n\r\n{bad json");
    jsonrpc::write_message(
        &mut wire,
        &json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": uri,
                "version": 0,
                "diagnostics": [{
                    "range": { "start": { "line": 0, "character": 0 }, "end": { "line": 0, "character": 3 } },
                    "severity": 1,
                    "message": "stale"
                }]
            }
        }),
    )
    .unwrap();
    jsonrpc::write_message(
        &mut wire,
        &json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": uri,
                "version": 1,
                "diagnostics": [{
                    "range": { "start": { "line": 0, "character": 1 }, "end": { "line": 0, "character": 4 } },
                    "severity": 2,
                    "message": "fresh"
                }]
            }
        }),
    )
    .unwrap();

    let (wire_tx, wire_rx) = std::sync::mpsc::channel::<Vec<u8>>();
    struct Pipe {
        rx: std::sync::mpsc::Receiver<Vec<u8>>,
        cur: Cursor<Vec<u8>>,
    }
    impl std::io::Read for Pipe {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let n = self.cur.read(buf)?;
            if n > 0 {
                return Ok(n);
            }
            match self.rx.recv() {
                Ok(c) => {
                    self.cur = Cursor::new(c);
                    self.cur.read(buf)
                }
                Err(_) => Ok(0),
            }
        }
    }

    let client = LspClient::from_transport(
        BufReader::new(Pipe {
            rx: wire_rx,
            cur: Cursor::new(Vec::new()),
        }),
        std::io::sink(),
        comp_id,
        k.inbox(),
    );
    client.did_open(&file, "rust", buf_id, snap).unwrap();
    wire_tx.send(wire).unwrap();
    drop(wire_tx);

    let deadline = Instant::now() + Duration::from_secs(2);
    while wakes.load(Ordering::Relaxed) < 1 && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(5));
    }
    assert_eq!(wakes.load(Ordering::Relaxed), 1);
    assert_eq!(k.pump_inbox(), 1);
    let decs = k.decorations_for(buf_id).unwrap();
    assert_eq!(decs.len(), 1);
    assert_eq!(decs[0].message.as_deref(), Some("fresh"));
}

#[test]
fn test_lsp_bounded_stream_diagnostics_and_proactive_idle_revocation() {
    // 1. Streaming parser must cap diagnostics at 10,000 without full-DOM allocation
    let mut raw = Vec::new();
    let mut diags = Vec::with_capacity(12_000);
    for i in 0..12_000u32 {
        diags.push(json!({
            "range": {
                "start": { "line": i % 100, "character": 0 },
                "end": { "line": i % 100, "character": 1 }
            },
            "severity": 1,
            "message": "flood"
        }));
    }
    jsonrpc::write_message(
        &mut raw,
        &json!({
            "jsonrpc": "2.0",
            "method": "textDocument/publishDiagnostics",
            "params": {
                "uri": "file:///tmp/flood.rs",
                "version": 1,
                "diagnostics": diags
            }
        }),
    )
    .unwrap();
    let mut cursor = BufReader::new(Cursor::new(raw));
    match jsonrpc::read_frame(&mut cursor).unwrap() {
        jsonrpc::FrameRead::PublishDiagnostics(p) => {
            assert_eq!(p.uri, "file:///tmp/flood.rs");
            assert_eq!(p.version, Some(1));
            assert_eq!(p.diagnostics.len(), 10_000);
        }
        other => panic!("expected fast-path PublishDiagnostics, got {other:?}"),
    }

    // 2. Proactive idle-server revocation (Unix): revoking workspace trust must kill an idle
    // server within ~250ms WITHOUT any subsequent outbound LSP call.
    #[cfg(unix)]
    {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("lsp.pid");
        let script = format!("echo $$ > {}; exec sleep 30", pid_file.display());

        let mut k = Kernel::new();
        let comp_id = k.register_component(LspComponent);
        let ws = k.open_workspace(dir.path().to_path_buf());
        k.set_workspace_trusted(ws, true).unwrap();
        let token = k.mint_trust_token(ws).unwrap();

        let _client = LspClient::spawn(&token, "sh", ["-c", &script], comp_id, k.inbox()).unwrap();

        // Wait until the child has written its PID
        let pid_deadline = Instant::now() + Duration::from_secs(2);
        let mut pid = String::new();
        while Instant::now() < pid_deadline {
            if let Ok(s) = std::fs::read_to_string(&pid_file) {
                let trimmed = s.trim().to_string();
                if !trimmed.is_empty() {
                    pid = trimmed;
                    break;
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!pid.is_empty(), "child should have written its PID");

        // Revoke trust and make ZERO outbound LSP calls on `_client`
        k.set_workspace_trusted(ws, false).unwrap();

        // Wait for the 50ms watchdog in writer_thread to kill & reap the idle child
        let kill_deadline = Instant::now() + Duration::from_secs(2);
        let mut exited = false;
        while Instant::now() < kill_deadline {
            let alive = std::process::Command::new("kill")
                .args(["-0", &pid])
                .stderr(std::process::Stdio::null())
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            if !alive {
                exited = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        assert!(exited, "idle LSP server (pid {pid}) should be killed proactively on revocation without any outbound call");
    }
}
