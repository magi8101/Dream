use dream_kernel::{FsEntry, FsEntryKind, Kernel};
use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// Flattened visible row in the folder explorer tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TreeRow {
    pub entry: FsEntry,
    pub depth: usize,
    pub expanded: bool,
}

/// Collapsible directory-tree state backed strictly by `dream_kernel::Kernel::list_directory`.
#[derive(Debug, Clone)]
pub struct FolderExplorer {
    pub root: PathBuf,
    pub expanded: HashSet<PathBuf>,
    pub rows: Vec<TreeRow>,
    pub selected: usize,
    pub scroll_top: usize,
    pub show_hidden: bool,
}

const MAX_EXPLORER_DEPTH: usize = 16;
const MAX_EXPLORER_ROWS: usize = 5_000;

impl FolderExplorer {
    /// Creates an explorer rooted at `root` and loads its initial entries via `kernel`.
    #[must_use]
    pub fn new(root: PathBuf, kernel: &Kernel) -> Self {
        let mut explorer = Self {
            root,
            expanded: HashSet::new(),
            rows: Vec::new(),
            selected: 0,
            scroll_top: 0,
            show_hidden: false,
        };
        explorer.refresh(kernel);
        explorer
    }

    /// Rebuilds the visible tree rows from `kernel.list_directory`.
    pub fn refresh(&mut self, kernel: &Kernel) {
        let prev_path = self.selected_row().map(|r| r.entry.path.clone());
        self.rows.clear();
        let root = self.root.clone();
        self.collect_dir(kernel, &root, 0);

        if let Some(prev) = prev_path {
            if let Some(idx) = self.rows.iter().position(|r| r.entry.path == prev) {
                self.selected = idx;
            }
        }
        if self.rows.is_empty() {
            self.selected = 0;
            self.scroll_top = 0;
        } else if self.selected >= self.rows.len() {
            self.selected = self.rows.len() - 1;
        }
    }

    fn collect_dir(&mut self, kernel: &Kernel, dir: &Path, depth: usize) {
        if depth > MAX_EXPLORER_DEPTH || self.rows.len() >= MAX_EXPLORER_ROWS {
            return;
        }
        let Ok(entries) = kernel.list_directory(dir) else {
            return;
        };
        for entry in entries {
            if self.rows.len() >= MAX_EXPLORER_ROWS {
                break;
            }
            if !self.show_hidden && entry.name.starts_with('.') {
                continue;
            }
            let is_dir = entry.kind == FsEntryKind::Directory;
            let expanded = is_dir && self.expanded.contains(&entry.path);
            let child_path = entry.path.clone();
            self.rows.push(TreeRow {
                entry,
                depth,
                expanded,
            });
            if expanded {
                self.collect_dir(kernel, &child_path, depth + 1);
            }
        }
    }

    #[must_use]
    pub fn selected_row(&self) -> Option<&TreeRow> {
        self.rows.get(self.selected)
    }

    /// Returns the directory where a newly created file/folder should be placed.
    #[must_use]
    pub fn target_dir_for_create(&self) -> PathBuf {
        match self.selected_row() {
            Some(row) if row.entry.kind == FsEntryKind::Directory => row.entry.path.clone(),
            Some(row) => row
                .entry
                .path
                .parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| self.root.clone()),
            None => self.root.clone(),
        }
    }

    pub fn move_up(&mut self) {
        self.selected = self.selected.saturating_sub(1);
    }

    pub fn move_down(&mut self) {
        if !self.rows.is_empty() && self.selected + 1 < self.rows.len() {
            self.selected += 1;
        }
    }

    /// Toggles expansion if a directory is selected, or returns `Some(path)` if a file is selected.
    pub fn activate_selected(&mut self, kernel: &Kernel) -> Option<PathBuf> {
        let row = self.selected_row()?.clone();
        if row.entry.kind == FsEntryKind::Directory {
            if self.expanded.contains(&row.entry.path) {
                self.expanded.remove(&row.entry.path);
            } else {
                self.expanded.insert(row.entry.path);
            }
            self.refresh(kernel);
            None
        } else {
            Some(row.entry.path)
        }
    }

    /// Collapses an expanded directory, or jumps selection to the parent directory row.
    pub fn collapse_or_parent(&mut self, kernel: &Kernel) {
        let Some(row) = self.selected_row().cloned() else {
            return;
        };
        if row.entry.kind == FsEntryKind::Directory && row.expanded {
            self.expanded.remove(&row.entry.path);
            self.refresh(kernel);
            return;
        }
        if let Some(parent) = row.entry.path.parent() {
            if let Some(idx) = self.rows.iter().position(|r| r.entry.path == parent) {
                self.selected = idx;
            }
        }
    }

    /// Navigates the explorer root up to its parent directory.
    pub fn go_up_root(&mut self, kernel: &Kernel) {
        if let Some(parent) = self.root.parent() {
            self.root = parent.to_path_buf();
            self.expanded.clear();
            self.selected = 0;
            self.scroll_top = 0;
            self.refresh(kernel);
        }
    }

    /// Toggles visibility of dotfiles (hidden entries starting with `.`).
    pub fn toggle_hidden(&mut self, kernel: &Kernel) {
        self.show_hidden = !self.show_hidden;
        self.refresh(kernel);
    }

    /// Selects the row matching `path` if currently visible.
    pub fn select_path(&mut self, path: &Path) {
        if let Some(idx) = self.rows.iter().position(|r| r.entry.path == path) {
            self.selected = idx;
        }
    }

    /// Ensures `self.selected` stays within `self.scroll_top..self.scroll_top + height`.
    pub fn ensure_visible(&mut self, height: usize) {
        let h = height.max(1);
        if self.selected < self.scroll_top {
            self.scroll_top = self.selected;
        } else if self.selected >= self.scroll_top + h {
            self.scroll_top = self.selected + 1 - h;
        }
    }
}
