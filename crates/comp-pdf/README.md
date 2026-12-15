# `comp-pdf`

Pure-Rust, zero-`cc`, `#![forbid(unsafe_code)]` PDF document reader component for Dream.

## Features
- Parses PDF `%PDF-x.y` headers, `/Info` metadata (`Title`, `Author`, `Subject`, `Creator`, `Producer`), and page structure.
- Decompresses `/FlateDecode` streams via pure-Rust `miniz_oxide` with a strict decompression ceiling (`MAX_STREAM_DECOMPRESSED_BYTES`) to prevent zip bombs.
- Extracts readable text from PDF content streams (`BT ... ET`, `Tj`, `TJ`, `'`, `"`, `Td`/`TD`/`T*`, literal/hex/UTF-16BE strings).
- Never panics on encrypted, scanned, or malformed PDFs — returns structured `warnings` alongside extracted pages.
