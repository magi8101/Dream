# `comp-boa` (Boa JS) & `comp-vscode` Architecture Plan (`v0.6.0+`)

> **Goal:** Run pure-JS Dream extensions and a sandboxed subset of `vscode.*` extensions inside the Dream GUI (`dream-ui`, built on **GPUI**) using **Boa (`boa_engine`)** — 100% pure Rust, zero Node.js, zero V8/C++, zero `cc` build dependencies, and zero impact on `dream-kernel` / `dream-tui` startup (`1.11 ms`) or binary size (`1.86 MB`).

---

## 1. Layered Component Isolation

Boa is strictly isolated inside its own component crate (`crates/comp-boa`) and **never** leaked into `dream-kernel`, `dream-tui`, or `dream-sdk`'s default features.

```text
                ┌──────────────────────────────────────┐
                │          dream-ui (GPUI)             │
                └──────────────────┬───────────────────┘
                                   │
                ┌──────────────────▼───────────────────┐
                │              dream-sdk               │
                │  (sync fast-path + async GUI bridge) │
                └───────┬──────────┬──────────┬────────┘
                        │          │          │
        ┌───────────────▼──┐  ┌────▼─────┐  ┌─▼────────────────────┐
        │     comp-lsp     │  │ comp-boa │  │     comp-vscode      │
        │  (LSP servers)   │  │  (Boa)   │◄─┤  (safe vscode.* shim)│
        └──────────────────┘  └──────────┘  └──────────────────────┘
```

- **Lazy initialization:** Neither `comp-boa` nor `comp-vscode` spawns a worker thread until an extension is actually enabled (`0 ms` startup and `0 MB` RAM penalty when unused).
- **No Boa types escape `comp-boa`:** `boa_engine::Context`, `JsValue`, etc. remain 100% private inside `comp-boa` so the underlying JS engine can be upgraded or swapped without breaking `dream-sdk`, `comp-vscode`, or `dream-ui`.

---

## 2. `comp-boa` — Minimal, Sealed Boa Sandbox Component

`comp-boa` exposes **only** a tiny, capability-gated execution API:

| Public API | Purpose |
|---|---|
| `JsSandbox::spawn(config, component_id, trust_status, inbox)` | Starts an isolated Boa `Context` on its own dedicated worker thread (`Context` is `!Send`, actor model like `comp-lsp`). |
| `register_host_fn(name, handler)` | Explicitly injects a named host bridge function (JSON/plain-value boundary). No ambient `fs`, `net`, `env`, or `process` globals exist. |
| `exec(source_name, code)` | Evaluates a JS module/script under strict Boa `RuntimeLimits` and returns a plain `Result<serde_json::Value, JsError>`. |
| `call(fn_name, args)` | Invokes an exported extension callback off-thread (never blocks the 60/120 Hz GUI thread). |
| `cancel()` / `shutdown()` | Terminates the sandbox worker thread cleanly and strips all `ComponentId`-owned commands and decorations from `dream-kernel`. |

### Built-In Safety Guardrails & Honest Isolation Boundaries
1. **Boa `RuntimeLimits` (verified API):** Enforces `loop_iteration_limit`, `recursion_limit`, and `stack_size_limit` (throwing non-catchable `RuntimeLimitError`). **Important:** Boa has **no** built-in heap allocation budget, and loop limits do not interrupt a single huge native built-in call (e.g. `String.prototype.repeat(1e9)` or catastrophic regex backtracking), nor can a Rust `std::thread` be forcibly killed.
   - **In-process Boa worker (`comp-boa`):** Cooperative guardrails + wall-clock watchdog (marks a hung extension unresponsive and stops dispatching to it) — suitable for **trusted / user-installed** extensions.
   - **Hard OS isolation (for untrusted / third-party extensions):** Run `comp-boa` in a dedicated helper subprocess (`dream-ext-host`, same stdio JSON-RPC pattern as `comp-lsp`, launched via `TrustedCommand`) so the OS can enforce hard memory caps (`RLIMIT_AS` / cgroup / Windows Job Object) and `SIGKILL` a stuck script cleanly.
2. **Per-extension `ComponentId` isolation:** Every extension owns its own `ComponentId` — it cannot modify or delete another extension's (or `comp-lsp`'s) decorations or commands.
3. **Async JS runtime plumbing (`comp-boa`):** Includes Boa's `JobQueue` + host-driven `setTimeout` / `clearTimeout` + microtask pumping (`context.run_jobs()`) so `Promise`s and `async`/`await` resolve cleanly, plus a sandboxed module loader strictly confined to the extension's own `extensionPath` (blocking `..` escapes and external symlinks).
4. **Panic & crash isolation:** Treat any panic inside a Boa worker as **fatal to that sandbox** — tear down and never reuse a panicked `Context` (never assume `catch_unwind` leaves `boa_gc`'s `unsafe` heap clean; real crash isolation uses the `dream-ext-host` subprocess boundary). Verify with an actual forced-panic test.
5. **Workspace trust enforcement:**
   - Untrusted workspaces (`is_workspace_trusted == false`) **never** auto-load repository-local JS extensions.
   - Each sandbox holds a `TrustStatus` handle; calling `set_workspace_trusted(ws, false)` or `close_workspace(ws)` revokes it immediately.
6. **`unsafe` honesty:** `#![forbid(unsafe_code)]` applies to all Dream workspace crates (`comp-boa`, `comp-vscode`, `dream-kernel`, etc.); third-party dependencies such as `boa_gc` inside `boa_engine` use `unsafe` internally.

---

## 3. `comp-vscode` — Sandboxed `vscode.*` Compatibility Component

Built strictly on top of `comp-boa` + `dream-sdk`, `comp-vscode` implements a curated Tier-1 subset of the `vscode.*` API plus pure-Rust declarative `.vsix` asset & LSP manifest loading:

### A. Milestone A — Declarative-Only `.vsix` & LSP Manifest Handoff (Zero JS First)
Ship this milestone **before** building any `vscode.*` JS shims, and measure what extensions users actually load:
- Color themes (`contributes.themes`) and file/UI icon themes (`contributes.iconThemes`)
- Syntax highlighting grammars (`contributes.grammars`) installed on demand from VS Code marketplace `.vsix` packages (keeping `dream-ui` `v0.5.0` free of bundled language lexers; per-line length cap `8 KiB` prevents backtracking stalls on minified files)
- Snippets (`contributes.snippets`) and language configurations (`contributes.languages`)
- **Declarative LSP handoff to `comp-lsp`:** Extensions declare language servers in manifest metadata (`languageId → { command, args, initializationOptions }`) rather than calling Node `child_process`. The manifest loader verifies user consent / workspace trust, mints a scoped `TrustedCommand` (`mint_explicit_command_token(ws, program)`), and hands it straight to **`comp-lsp`**.

### B. Milestone B — Demand-Driven Sandboxed `vscode.*` JS Shim (Deferred Until Post-Declarative)
Only implement JS shims driven by real extension usage (avoiding premature surface sprawl around `activeTextEditor.edit`, selections, and events):
| `vscode.*` Surface | Dream Mapping |
|---|---|
| `activate(context)` / `deactivate()` & `ExtensionContext` | Lifecycle hooks + `{ subscriptions, extensionPath, globalState, workspaceState }` with automatic `Disposable` teardown on unload |
| `vscode.window.activeTextEditor` / `visibleTextEditors` | Active buffer handle, `document`, `selection`, `selections`, and `edit(editBuilder)` → atomic `EditOp` via `KernelInbox` |
| `vscode.window.showQuickPick` / `showInputBox` | Dispatched to GUI command palette via `KernelInbox`, resolving a JS `Promise` via Boa `JobQueue` |
| `vscode.window.showInformationMessage` / `showWarningMessage` / status bar items | Non-modal GUI notifications & status items via `KernelInbox` (never hijacks typing) |
| `vscode.workspace.getConfiguration` / `workspaceFolders` / `Uri` | Scoped settings lookup, workspace root list, and `WorkspacePath` URI conversion |
| `vscode.commands.registerCommand` / `executeCommand` | `Kernel::register_command` / `dispatch_command` (tagged with extension `ComponentId`) |
| `vscode.languages.createDiagnosticCollection` | `DecorationItem` updates pushed via `KernelInbox` (isolated per `ComponentId`) |
| `vscode.workspace.textDocuments` / `getText` / `applyEdit` | O(1) `BufferSnapshot` reads + `EditOp` transactions via `KernelInbox` |
| `vscode.Position` / `vscode.Range` / `vscode.Selection` | Mapped to `TextPosition` + `PositionEncoding::Utf16CodeUnits` (`byte_to_pos` / `pos_to_byte`) |
| `vscode.workspace.onDidChangeTextDocument` / `onDidSaveTextDocument` | Subscribed to `KernelEvent::BufferEdited` / save notifications |

### C. Explicit Non-Goals / Denied by Default
- **No Node.js stdlib (`fs`, `net`, `http`, `child_process`, `Buffer`, `.node` native addons):** Denied by default inside Boa. Pure-JS / declarative VS Code extensions work cleanly; Node-native extensions remain cleanly unsupported by design (keeping zero Node.js and zero `cc` in Dream).
- **Explicit capability grants only:** If an extension declares an LSP server binary or formatter, launching it requires explicit user approval via `TrustedCommand` (never arbitrary shell execution).

---

## 4. Verification Checklist (When Implemented)
- `cargo tree -i cc` remains **0 matches** even with `comp-boa` enabled.
- Infinite-loop JS test (`while (true) {}`) hits Boa `RuntimeLimits` and exits cleanly without hanging the worker or UI thread.
- Extension A cannot clear or alter Extension B's or `comp-lsp`'s decorations (`ComponentId` isolation test).
- Revoking workspace trust (`set_workspace_trusted(ws, false)`) immediately stops the extension sandbox and blocks any `TrustedCommand` spawn.
- Unloading an extension removes 100% of its registered commands and decorations.
- Zero `comp-boa` / `boa_engine` symbols compiled into `dream-tui` or default `dream-kernel`.
