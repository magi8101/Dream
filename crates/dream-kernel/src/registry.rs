//! Component lifecycle (`DreamComponent`), declarative FFI-safe registration
//! (pane kinds, slots, commands), inter-component `ServiceRegistry`, and
//! automatic cleanup on `unregister_component`.

use crate::decorations::DecorationItem;
use crate::events::{CommandRequestId, KernelEvent};
use crate::handles::{BufferId, ComponentId, KernelError, SlotArena};
use crate::Kernel;
use dream_buffer::BufferRev;
use serde::{Deserialize, Serialize};
use std::any::Any;
use std::collections::HashMap;

/// Declarative descriptor for a pane kind contributed by a component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneKindDescriptor {
    pub kind_id: String,
    pub title: String,
}

/// Declarative descriptor for a UI slot contribution (sidebar, panel, status bar).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotDescriptor {
    pub slot_id: String,
    pub area: String,
    pub title: String,
}

/// Declarative descriptor for a command registered in the `CommandRegistry`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandDescriptor {
    pub command_id: String,
    pub title: String,
}

/// Type-erased service object published into the kernel's `ServiceRegistry`.
pub type ServiceValue = Box<dyn Any>;

/// Trait implemented by compiled-in Rust components (`comp-*` crates).
pub trait DreamComponent {
    fn id(&self) -> &'static str;
    fn on_register(&mut self, ctx: &mut ComponentContext<'_>);
    fn on_unregister(&mut self, _ctx: &mut ComponentContext<'_>) {}
}

struct RegisteredComponent {
    name: String,
    instance: Option<Box<dyn DreamComponent>>,
}

struct CommandEntry {
    owner: ComponentId,
    descriptor: CommandDescriptor,
}

struct PaneKindEntry {
    owner: ComponentId,
    descriptor: PaneKindDescriptor,
}

struct SlotEntry {
    owner: ComponentId,
    descriptor: SlotDescriptor,
}

struct ServiceEntry {
    owner: ComponentId,
    value: ServiceValue,
}

#[derive(Default)]
pub(crate) struct RegistryState {
    components: SlotArena<RegisteredComponent>,
    commands: HashMap<String, CommandEntry>,
    pane_kinds: HashMap<String, PaneKindEntry>,
    slots: HashMap<String, SlotEntry>,
    services: HashMap<String, ServiceEntry>,
    next_request_id: u64,
}

/// Context passed to [`DreamComponent::on_register`] and `on_unregister`.
pub struct ComponentContext<'a> {
    kernel: &'a mut Kernel,
    component_id: ComponentId,
}

impl<'a> ComponentContext<'a> {
    #[must_use]
    pub const fn component_id(&self) -> ComponentId {
        self.component_id
    }

    pub fn register_command(&mut self, desc: CommandDescriptor) {
        self.kernel
            .register_command_for(self.component_id, desc);
    }

    pub fn register_pane_kind(&mut self, desc: PaneKindDescriptor) {
        self.kernel
            .register_pane_kind_for(self.component_id, desc);
    }

    pub fn register_slot(&mut self, desc: SlotDescriptor) {
        self.kernel.register_slot_for(self.component_id, desc);
    }

    pub fn provide_service<T: Any>(&mut self, name: impl Into<String>, service: T) {
        self.kernel
            .provide_service_for(self.component_id, name, service);
    }
}

impl Kernel {
    /// Registers a compiled-in Rust [`DreamComponent`] and invokes its `on_register` hook.
    pub fn register_component<C: DreamComponent + 'static>(&mut self, mut component: C) -> ComponentId {
        let name = component.id().to_owned();
        let (idx, generation) = self.registry.components.insert(RegisteredComponent {
            name,
            instance: None,
        });
        let comp_id = ComponentId::from_parts(idx, generation);
        {
            let mut ctx = ComponentContext {
                kernel: self,
                component_id: comp_id,
            };
            component.on_register(&mut ctx);
        }
        if let Some(slot) = self.registry.components.get_mut(idx, generation) {
            slot.instance = Some(Box::new(component));
        }
        comp_id
    }

    /// FFI-safe declarative component registration (for Python / C-ABI / JS plugins).
    pub fn register_declarative_component(&mut self, name: impl Into<String>) -> ComponentId {
        let (idx, generation) = self.registry.components.insert(RegisteredComponent {
            name: name.into(),
            instance: None,
        });
        ComponentId::from_parts(idx, generation)
    }

    /// Unregisters `comp_id`, calling `on_unregister` and automatically removing
    /// every command, pane kind, slot, service, and buffer decoration owned by it.
    pub fn unregister_component(&mut self, comp_id: ComponentId) -> Result<(), KernelError> {
        let mut entry = self
            .registry
            .components
            .remove(comp_id.index(), comp_id.generation())
            .ok_or(KernelError::InvalidHandle)?;

        if let Some(mut instance) = entry.instance.take() {
            let mut ctx = ComponentContext {
                kernel: self,
                component_id: comp_id,
            };
            instance.on_unregister(&mut ctx);
        }

        let _ = &entry.name;
        self.registry.commands.retain(|_, v| v.owner != comp_id);
        self.registry.pane_kinds.retain(|_, v| v.owner != comp_id);
        self.registry.slots.retain(|_, v| v.owner != comp_id);
        self.registry.services.retain(|_, v| v.owner != comp_id);

        let affected_buffers = self.decorations.clear_component(comp_id);
        for buf_id in affected_buffers {
            self.events.push(KernelEvent::DecorationsChanged {
                buffer_id: buf_id,
                component_id: comp_id,
            });
        }
        Ok(())
    }

    /// Declaratively registers a command owned by `comp_id` (ignored if `comp_id` is invalid).
    pub fn register_command_for(&mut self, comp_id: ComponentId, desc: CommandDescriptor) {
        if self
            .registry
            .components
            .get(comp_id.index(), comp_id.generation())
            .is_none()
        {
            return;
        }
        self.registry.commands.insert(
            desc.command_id.clone(),
            CommandEntry {
                owner: comp_id,
                descriptor: desc,
            },
        );
    }

    /// Declaratively registers a pane kind owned by `comp_id` (ignored if `comp_id` is invalid).
    pub fn register_pane_kind_for(&mut self, comp_id: ComponentId, desc: PaneKindDescriptor) {
        if self
            .registry
            .components
            .get(comp_id.index(), comp_id.generation())
            .is_none()
        {
            return;
        }
        self.registry.pane_kinds.insert(
            desc.kind_id.clone(),
            PaneKindEntry {
                owner: comp_id,
                descriptor: desc,
            },
        );
    }

    /// Declaratively registers a slot owned by `comp_id` (ignored if `comp_id` is invalid).
    pub fn register_slot_for(&mut self, comp_id: ComponentId, desc: SlotDescriptor) {
        if self
            .registry
            .components
            .get(comp_id.index(), comp_id.generation())
            .is_none()
        {
            return;
        }
        self.registry.slots.insert(
            desc.slot_id.clone(),
            SlotEntry {
                owner: comp_id,
                descriptor: desc,
            },
        );
    }

    /// Publishes a typed service into the kernel's `ServiceRegistry` owned by `comp_id`
    /// (ignored if `comp_id` is invalid).
    pub fn provide_service_for<T: Any>(
        &mut self,
        comp_id: ComponentId,
        name: impl Into<String>,
        service: T,
    ) {
        if self
            .registry
            .components
            .get(comp_id.index(), comp_id.generation())
            .is_none()
        {
            return;
        }
        self.registry.services.insert(
            name.into(),
            ServiceEntry {
                owner: comp_id,
                value: Box::new(service),
            },
        );
    }

    /// Looks up a typed service by name without direct crate coupling between components.
    #[must_use]
    pub fn get_service<T: Any>(&self, name: &str) -> Option<&T> {
        self.registry
            .services
            .get(name)
            .and_then(|e| e.value.downcast_ref::<T>())
    }

    /// Lists all currently registered commands.
    #[must_use]
    pub fn list_commands(&self) -> Vec<CommandDescriptor> {
        let mut out: Vec<_> = self
            .registry
            .commands
            .values()
            .map(|e| e.descriptor.clone())
            .collect();
        out.sort_by(|a, b| a.command_id.cmp(&b.command_id));
        out
    }

    /// Lists all currently registered pane kinds.
    #[must_use]
    pub fn list_pane_kinds(&self) -> Vec<PaneKindDescriptor> {
        let mut out: Vec<_> = self
            .registry
            .pane_kinds
            .values()
            .map(|e| e.descriptor.clone())
            .collect();
        out.sort_by(|a, b| a.kind_id.cmp(&b.kind_id));
        out
    }

    /// Lists all currently registered UI slots.
    #[must_use]
    pub fn list_slots(&self) -> Vec<SlotDescriptor> {
        let mut out: Vec<_> = self
            .registry
            .slots
            .values()
            .map(|e| e.descriptor.clone())
            .collect();
        out.sort_by(|a, b| a.slot_id.cmp(&b.slot_id));
        out
    }

    /// Dispatches a registered command, returning a [`CommandRequestId`] and emitting
    /// [`KernelEvent::CommandDispatched`].
    pub fn dispatch_command(
        &mut self,
        command_id: &str,
        payload_json: Option<String>,
    ) -> Result<CommandRequestId, KernelError> {
        if !self.registry.commands.contains_key(command_id) {
            return Err(KernelError::CommandNotFound(command_id.to_owned()));
        }
        self.registry.next_request_id += 1;
        let request_id = CommandRequestId(self.registry.next_request_id);
        self.events.push(KernelEvent::CommandDispatched {
            request_id,
            command_id: command_id.to_owned(),
            payload_json,
        });
        Ok(request_id)
    }

    /// Sets semantic decorations for `buffer_id` owned by `component_id`.
    ///
    /// Validates `component_id`, rejects stale revisions with [`KernelError::StaleRevision`],
    /// validates every decoration range against the buffer length, and caps items per component.
    pub fn set_decorations(
        &mut self,
        component_id: ComponentId,
        buffer_id: BufferId,
        rev: BufferRev,
        mut items: Vec<DecorationItem>,
    ) -> Result<(), KernelError> {
        const MAX_DECORATIONS_PER_COMPONENT: usize = 10_000;
        if self
            .registry
            .components
            .get(component_id.index(), component_id.generation())
            .is_none()
        {
            return Err(KernelError::InvalidHandle);
        }
        let (actual, buf_len) = {
            let entry = self.get_buffer(buffer_id)?;
            (entry.buffer.rev(), entry.buffer.len())
        };
        if rev != actual {
            return Err(KernelError::StaleRevision {
                expected: rev,
                actual,
            });
        }
        for item in &items {
            if item.range.start > item.range.end || item.range.end > buf_len {
                return Err(KernelError::InvalidRange);
            }
        }
        if items.len() > MAX_DECORATIONS_PER_COMPONENT {
            items.truncate(MAX_DECORATIONS_PER_COMPONENT);
        }
        self.decorations.set(component_id, buffer_id, items);
        self.events.push(KernelEvent::DecorationsChanged {
            buffer_id,
            component_id,
        });
        Ok(())
    }

    /// Returns all active semantic decorations across all components for `buffer_id`.
    pub fn decorations_for(&self, buffer_id: BufferId) -> Result<Vec<DecorationItem>, KernelError> {
        let _ = self.get_buffer(buffer_id)?;
        Ok(self.decorations.get_all(buffer_id))
    }
}
