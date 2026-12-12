#![cfg(feature = "extensibility")]

use dream_kernel::{
    BufferSource, CommandDescriptor, ComponentContext, DecorationItem, DecorationKind,
    DreamComponent, EditOp, InboxMessage, Kernel, KernelError, KernelEvent, PaneKindDescriptor,
    SlotDescriptor,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

struct MockAnalyzer;

impl DreamComponent for MockAnalyzer {
    fn id(&self) -> &'static str {
        "comp.mock-analyzer"
    }

    fn on_register(&mut self, ctx: &mut ComponentContext<'_>) {
        ctx.register_command(CommandDescriptor {
            command_id: "analyzer.run".to_owned(),
            title: "Run Analyzer".to_owned(),
        });
        ctx.register_pane_kind(PaneKindDescriptor {
            kind_id: "pane.diagnostics".to_owned(),
            title: "Diagnostics".to_owned(),
        });
        ctx.register_slot(SlotDescriptor {
            slot_id: "slot.problems".to_owned(),
            area: "bottom".to_owned(),
            title: "Problems".to_owned(),
        });
        ctx.provide_service("analyzer.version", String::from("1.0.0"));
    }
}

#[test]
fn test_event_ordering_decorations_unregister_and_command_dispatch() {
    let mut k = Kernel::new();
    let comp = k.register_component(MockAnalyzer);
    assert_eq!(k.get_service::<String>("analyzer.version").map(String::as_str), Some("1.0.0"));
    assert_eq!(k.list_commands().len(), 1);
    assert_eq!(k.list_pane_kinds().len(), 1);
    assert_eq!(k.list_slots().len(), 1);

    let buf = k
        .open_buffer(BufferSource::from_bytes("main.rs", b"fn main() {}\n"))
        .unwrap();
    let r0 = k.buffer_info(buf).unwrap().rev;
    let _ = k.drain_events();

    // Edit -> BufferEdited, then set_decorations -> DecorationsChanged
    let receipt = k
        .apply_edit(
            buf,
            EditOp::ReplaceBytes {
                range: 0..2,
                bytes: b"pub fn".to_vec(),
            },
        )
        .unwrap();

    // Stale rev decoration must be rejected
    assert!(matches!(
        k.set_decorations(
            comp,
            buf,
            r0,
            vec![DecorationItem {
                range: 0..3,
                kind: DecorationKind::Error,
                message: Some("stale".to_owned()),
            }],
        ),
        Err(KernelError::StaleRevision { .. })
    ));

    // Current rev decoration succeeds
    k.set_decorations(
        comp,
        buf,
        receipt.rev,
        vec![DecorationItem {
            range: 0..6,
            kind: DecorationKind::Warning,
            message: Some("unused".to_owned()),
        }],
    )
    .unwrap();

    let req_id = k
        .dispatch_command("analyzer.run", Some(r#"{"scope":"file"}"#.to_owned()))
        .unwrap();

    let events = k.drain_events();
    assert_eq!(events.len(), 3);
    assert!(matches!(events[0], KernelEvent::BufferEdited { buffer_id, .. } if buffer_id == buf));
    assert!(matches!(
        events[1],
        KernelEvent::DecorationsChanged {
            buffer_id,
            component_id
        } if buffer_id == buf && component_id == comp
    ));
    assert!(matches!(
        &events[2],
        KernelEvent::CommandDispatched { request_id, command_id, .. }
            if *request_id == req_id && command_id == "analyzer.run"
    ));
    assert_eq!(k.decorations_for(buf).unwrap().len(), 1);

    // Unregistering component cleans up decorations, commands, pane kinds, slots, and services
    k.unregister_component(comp).unwrap();
    assert!(k.decorations_for(buf).unwrap().is_empty());
    assert!(k.list_commands().is_empty());
    assert!(k.list_pane_kinds().is_empty());
    assert!(k.list_slots().is_empty());
    assert!(k.get_service::<String>("analyzer.version").is_none());
}

#[test]
fn test_kernel_inbox_cross_thread_delivery_and_waker() {
    let mut k = Kernel::new();
    let wakes = Arc::new(AtomicUsize::new(0));
    let wakes_clone = Arc::clone(&wakes);
    k.set_waker(Arc::new(move || {
        wakes_clone.fetch_add(1, Ordering::Relaxed);
    }));

    let comp = k.register_declarative_component("py.linter");
    let buf = k
        .open_buffer(BufferSource::from_bytes("app.py", b"x = 1\n"))
        .unwrap();
    let rev = k.buffer_info(buf).unwrap().rev;
    let _ = k.drain_events();

    let inbox = k.inbox();
    let worker = std::thread::spawn(move || {
        inbox
            .send(InboxMessage::SetDecorations {
                component_id: comp,
                buffer_id: buf,
                rev,
                items: vec![DecorationItem {
                    range: 0..1,
                    kind: DecorationKind::Hint,
                    message: Some("rename x".to_owned()),
                }],
            })
            .unwrap();
        inbox
            .send(InboxMessage::ComponentEvent {
                component_id: comp,
                topic: "lint.done".to_owned(),
                payload_json: r#"{"count":1}"#.to_owned(),
            })
            .unwrap();
    });
    worker.join().unwrap();

    assert_eq!(wakes.load(Ordering::Relaxed), 2);
    assert_eq!(k.pump_inbox(), 2);
    assert_eq!(k.decorations_for(buf).unwrap().len(), 1);

    let events = k.drain_events();
    assert_eq!(events.len(), 2);
    assert!(matches!(events[0], KernelEvent::DecorationsChanged { .. }));
    assert!(matches!(
        &events[1],
        KernelEvent::ComponentEvent { topic, .. } if topic == "lint.done"
    ));
}

#[test]
fn test_decorations_track_edits_undo_redo_and_component_isolation() {
    struct PanicOnRegister;
    impl DreamComponent for PanicOnRegister {
        fn id(&self) -> &'static str {
            "panic.reg"
        }
        fn on_register(&mut self, ctx: &mut ComponentContext<'_>) {
            ctx.register_command(CommandDescriptor {
                command_id: "zombie.cmd".to_owned(),
                title: "Zombie".to_owned(),
            });
            panic!("boom during register");
        }
    }

    struct PanicOnUnregister;
    impl DreamComponent for PanicOnUnregister {
        fn id(&self) -> &'static str {
            "panic.unreg"
        }
        fn on_register(&mut self, ctx: &mut ComponentContext<'_>) {
            ctx.register_command(CommandDescriptor {
                command_id: "leak.cmd".to_owned(),
                title: "Leak".to_owned(),
            });
            ctx.provide_service("leak.svc", 42u32);
        }
        fn on_unregister(&mut self, _ctx: &mut ComponentContext<'_>) {
            panic!("boom during unregister");
        }
    }

    let mut k = Kernel::new();
    let buf = k
        .open_buffer(BufferSource::from_bytes("d.txt", b"hello world"))
        .unwrap();
    let comp1 = k.register_declarative_component("c1");
    let comp2 = k.register_declarative_component("c2");

    // 1. Decorations track edits + undo of a pre-decoration edit + redo
    k.apply_edit(
        buf,
        EditOp::ReplaceBytes {
            range: 0..0,
            bytes: b">>> ".to_vec(),
        },
    )
    .unwrap();
    let rev1 = k.buffer_info(buf).unwrap().rev;
    // Buffer is now ">>> hello world"; "world" is at 10..15
    k.set_decorations(
        comp1,
        buf,
        rev1,
        vec![DecorationItem {
            range: 10..15,
            kind: DecorationKind::Warning,
            message: Some("world".to_owned()),
        }],
    )
    .unwrap();

    // Undo the pre-decoration edit: ">>> " removed, "world" moves to 6..11
    k.undo(buf).unwrap();
    assert_eq!(k.decorations_for(buf).unwrap()[0].range, 6..11);
    // Redo: ">>> " re-inserted, "world" moves back to 10..15
    k.redo(buf).unwrap();
    assert_eq!(k.decorations_for(buf).unwrap()[0].range, 10..15);

    // 2. Command hijack rejected
    k.register_command_for(
        comp1,
        CommandDescriptor {
            command_id: "save".to_owned(),
            title: "Original Save".to_owned(),
        },
    );
    k.register_command_for(
        comp2,
        CommandDescriptor {
            command_id: "save".to_owned(),
            title: "Hijacked Save".to_owned(),
        },
    );
    let cmds = k.list_commands();
    assert_eq!(cmds.len(), 1);
    assert_eq!(cmds[0].title, "Original Save");

    // 3. Panic in on_register rolls back zombie command
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        k.register_component(PanicOnRegister);
    }));
    assert!(res.is_err());
    assert!(k.dispatch_command("zombie.cmd", None).is_err());

    // 4. Panic in on_unregister still purges command and service
    let unreg_id = k.register_component(PanicOnUnregister);
    assert_eq!(k.get_service::<u32>("leak.svc"), Some(&42));
    let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let _ = k.unregister_component(unreg_id);
    }));
    assert!(res.is_err());
    assert!(k.dispatch_command("leak.cmd", None).is_err());
    assert!(k.get_service::<u32>("leak.svc").is_none());

    // 5. Forged inbox ComponentEvent (dead component) and CommandResult (unknown req id) dropped
    let _ = k.drain_events();
    let inbox = k.inbox();
    inbox
        .send(InboxMessage::ComponentEvent {
            component_id: unreg_id,
            topic: "forged".to_owned(),
            payload_json: "not-json".to_owned(),
        })
        .unwrap();
    inbox
        .send(InboxMessage::CommandResult {
            request_id: dream_kernel::CommandRequestId(424242),
            ok: true,
            result_json: None,
        })
        .unwrap();
    k.pump_inbox();
    assert!(k.drain_events().is_empty());
}
