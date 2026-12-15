# `dream-ui`

Cross-platform GPU desktop IDE workbench for **Dream**, built on **GPUI (`0.3.0`, Apache-2.0)**, **`dream-workbench`**, and **`dream-sdk`** (`default-features = false, features = ["core", "workspace", "extensibility", "async", "lsp"]`).

> **Workspace isolation:** `dream-ui` is an isolated crate (`exclude = ["crates/dream-ui"]` in root `Cargo.toml`) so the 7 pure-Rust core crates (`dream-platform` → `dream-sdk` → `dream-workbench`) preserve strict zero-`cc` builds and fast `wasm32` checks while `dream-ui` pulls GPUI's native GPU/windowing stack.

## Building & Running

```bash
cargo run --manifest-path crates/dream-ui/Cargo.toml -- path/to/workspace
```

## License

Licensed under the [MIT License](../../LICENSE).
