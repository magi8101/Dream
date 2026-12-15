# `comp-markdown`

Pure-Rust, zero-dependency, `#![forbid(unsafe_code)]` Markdown parser and reader component for Dream.

## Features
- Headings (`#` – `######`)
- Paragraphs with inline formatting (`**bold**`, `*italic*`, `` `inline code` ``, `~~strikethrough~~`, `[links](url)`)
- Fenced code blocks (` ```lang `)
- Blockquotes (`>`)
- Unordered & ordered lists, including GitHub task checkboxes (`- [x]` / `- [ ]`)
- GFM pipe tables (`| Col A | Col B |`)
- Horizontal rules (`---`, `***`, `___`)
- Hard input bounds (`MAX_MARKDOWN_BYTES`) so multi-GB files never freeze preview rendering.
