# `comp-data`

Pure-Rust, zero-`cc`, `#![forbid(unsafe_code)]` structured JSON tree inspector and Hex dump viewer component for Dream.

## Features
- **JSON Tree Inspector:** Flattens any JSON document (bounded safely to `MAX_JSON_ROWS`) into color-coded key/value rows with nesting depth and container item counts.
- **Hex Dump Viewer:** Streams any binary/raw slice into classic 16-byte offset + hex + ASCII rows (`O(viewport)` memory — safe on multi-GB binary files).
