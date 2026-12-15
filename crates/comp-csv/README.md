# `comp-csv`

Pure-Rust, zero-dependency, `#![forbid(unsafe_code)]` streaming CSV/TSV table reader component for Dream.

Designed specifically to sit on top of Dream's disk-paged `Kernel::read_lines` — parses **only the visible viewport rows + header** (`O(viewport)` RAM), so even a **50 GB CSV** renders smoothly as a structured table at 120 Hz without loading the file into memory.
