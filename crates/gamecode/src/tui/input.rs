use std::fs;
use std::ops::Range;
use std::path::Path;

use crossterm::event::{KeyCode as CtKeyCode, KeyEvent, KeyModifiers};
use vim_line::history::{Recall, Store as HistoryStore};
use vim_line::{Action, Key, KeyCode as VlKeyCode, LineEditor, VimLineEditor};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PickerItem {
    pub label: String,
    pub insert: String,
    pub detail: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PickerKind {
    Slash,
    File,
}

#[derive(Debug, Clone)]
pub struct ActivePicker {
    pub kind: PickerKind,
    pub replace_start: usize,
    pub items: Vec<PickerItem>,
    pub selected: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EditorOutcome {
    None,
    Submit(String),
}

pub struct InputEditor {
    vim: VimLineEditor,
    text: String,
    history: HistoryStore,
    pub picker_selected: usize,
}

impl Default for InputEditor {
    fn default() -> Self {
        let mut editor = Self {
            vim: VimLineEditor::new(),
            text: String::new(),
            history: HistoryStore::new(),
            picker_selected: 0,
        };
        editor.enter_insert_mode();
        editor
    }
}

impl InputEditor {
    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    pub fn cursor_byte(&self) -> usize {
        clamp_char_boundary(&self.text, self.vim.cursor().min(self.text.len()))
    }

    pub fn is_normal_mode(&self) -> bool {
        self.vim.status() == "NORMAL"
    }

    pub fn is_insert_mode(&self) -> bool {
        self.vim.status() == "INSERT"
    }

    pub fn selection(&self) -> Option<Range<usize>> {
        self.vim.selection()
    }

    pub fn cursor_row_col(&self) -> (usize, usize) {
        let pos = self.vim.cursor().min(self.text.len());
        let pos = clamp_char_boundary(&self.text, pos);
        let before = &self.text[..pos];
        let row = before.matches('\n').count();
        let col = before
            .rsplit_once('\n')
            .map(|(_, tail)| tail.chars().count())
            .unwrap_or_else(|| before.chars().count());
        (row, col)
    }

    pub fn enter_insert_mode(&mut self) {
        if !self.is_insert_mode() {
            let _ = self.vim.handle_key(Key::char('i'), &self.text);
        }
    }

    pub fn insert_str(&mut self, s: &str) {
        let normalized = s.replace("\r\n", "\n").replace('\r', "\n");
        let pos = clamp_char_boundary(&self.text, self.vim.cursor().min(self.text.len()));
        self.text.insert_str(pos, &normalized);
        self.vim.set_cursor(pos + normalized.len(), &self.text);
        self.picker_selected = 0;
    }

    pub fn insert_newline(&mut self) {
        if !self.is_insert_mode() {
            self.enter_insert_mode();
        }
        let pos = clamp_char_boundary(&self.text, self.vim.cursor().min(self.text.len()));
        self.text.insert(pos, '\n');
        self.vim.set_cursor(pos + 1, &self.text);
        self.picker_selected = 0;
    }

    /// Process a crossterm key event through `vim-line`, keeping chat-style submit on plain
    /// `Enter` and newline on `Shift+Enter` / `Alt+Enter` / `Ctrl-J`.
    pub fn handle_key(&mut self, key: KeyEvent) -> EditorOutcome {
        match (key.code, key.modifiers) {
            (CtKeyCode::Enter, m)
                if m.contains(KeyModifiers::SHIFT) || m.contains(KeyModifiers::ALT) =>
            {
                self.insert_newline();
                return EditorOutcome::None;
            }
            (CtKeyCode::Char('j'), KeyModifiers::CONTROL) => {
                self.insert_newline();
                return EditorOutcome::None;
            }
            (CtKeyCode::Enter, KeyModifiers::NONE) => {
                return EditorOutcome::Submit(self.take());
            }
            (CtKeyCode::Up, KeyModifiers::NONE)
                if self.is_insert_mode() && self.cursor_row_col().0 == 0 =>
            {
                self.recall_prev();
                return EditorOutcome::None;
            }
            (CtKeyCode::Down, KeyModifiers::NONE)
                if self.is_insert_mode()
                    && self.cursor_row_col().0 == self.text.matches('\n').count() =>
            {
                self.recall_next();
                return EditorOutcome::None;
            }
            _ => {}
        }

        let Some(vkey) = to_vim_key(key) else {
            return EditorOutcome::None;
        };
        let res = self.vim.handle_key(vkey, &self.text);
        for edit in res.edits.into_iter().rev() {
            edit.apply(&mut self.text);
        }
        if !matches!(key.code, CtKeyCode::Up | CtKeyCode::Down | CtKeyCode::Tab) {
            self.picker_selected = 0;
        }

        match res.action {
            Some(Action::Submit) => EditorOutcome::Submit(self.take()),
            Some(Action::HistoryPrev) => {
                self.recall_prev();
                EditorOutcome::None
            }
            Some(Action::HistoryNext) => {
                self.recall_next();
                EditorOutcome::None
            }
            _ => EditorOutcome::None,
        }
    }

    pub fn take(&mut self) -> String {
        let submitted = std::mem::take(&mut self.text);
        if !submitted.trim().is_empty() {
            self.history.push(submitted.clone());
        }
        self.vim.reset();
        self.enter_insert_mode();
        self.picker_selected = 0;
        submitted
    }

    fn recall_prev(&mut self) {
        let recalled = self.history.prev(&self.text).map(|r| match r {
            Recall::Entry(s) | Recall::Draft(s) => s.to_string(),
        });
        if let Some(s) = recalled {
            self.text = s;
            let end = self.text.len();
            self.vim.set_cursor(end, &self.text);
        }
    }

    fn recall_next(&mut self) {
        let recalled = self.history.next().map(|r| match r {
            Recall::Entry(s) | Recall::Draft(s) => s.to_string(),
        });
        if let Some(s) = recalled {
            self.text = s;
            let end = self.text.len();
            self.vim.set_cursor(end, &self.text);
        }
    }

    pub fn active_picker(
        &self,
        slash_catalog: &[PickerItem],
        files: &[String],
    ) -> Option<ActivePicker> {
        if !self.is_insert_mode() {
            return None;
        }
        let cursor = clamp_char_boundary(&self.text, self.vim.cursor().min(self.text.len()));
        let before = &self.text[..cursor];

        if before.starts_with('/') && !before.contains(char::is_whitespace) {
            let needle = before[1..].to_ascii_lowercase();
            let items: Vec<PickerItem> = slash_catalog
                .iter()
                .filter(|item| {
                    item.label.to_ascii_lowercase().contains(&needle)
                        || item.detail.to_ascii_lowercase().contains(&needle)
                })
                .take(8)
                .cloned()
                .collect();
            if !items.is_empty() {
                let selected = self.picker_selected.min(items.len() - 1);
                return Some(ActivePicker {
                    kind: PickerKind::Slash,
                    replace_start: 0,
                    items,
                    selected,
                });
            }
        }

        let tok_start = before
            .rfind(char::is_whitespace)
            .map(|i| i + 1)
            .unwrap_or(0);
        let token = &before[tok_start..];
        if let Some(partial) = token.strip_prefix('@') {
            let needle = partial.to_ascii_lowercase();
            let items: Vec<PickerItem> = files
                .iter()
                .filter(|f| f.to_ascii_lowercase().contains(&needle))
                .take(8)
                .map(|f| PickerItem {
                    label: f.clone(),
                    insert: format!("@{f} "),
                    detail: String::new(),
                })
                .collect();
            if !items.is_empty() {
                let selected = self.picker_selected.min(items.len() - 1);
                return Some(ActivePicker {
                    kind: PickerKind::File,
                    replace_start: tok_start,
                    items,
                    selected,
                });
            }
        }
        None
    }

    pub fn accept_picker(&mut self, picker: &ActivePicker) {
        let Some(chosen) = picker.items.get(picker.selected) else {
            return;
        };
        let cursor = clamp_char_boundary(&self.text, self.vim.cursor().min(self.text.len()));
        self.text
            .replace_range(picker.replace_start..cursor, &chosen.insert);
        let new_pos = picker.replace_start + chosen.insert.len();
        self.vim.set_cursor(new_pos, &self.text);
        self.picker_selected = 0;
    }
}

fn to_vim_key(key: KeyEvent) -> Option<Key> {
    let code = match key.code {
        CtKeyCode::Char(c) => VlKeyCode::Char(c),
        CtKeyCode::Esc => VlKeyCode::Escape,
        CtKeyCode::Backspace => VlKeyCode::Backspace,
        CtKeyCode::Delete => VlKeyCode::Delete,
        CtKeyCode::Left => VlKeyCode::Left,
        CtKeyCode::Right => VlKeyCode::Right,
        CtKeyCode::Up => VlKeyCode::Up,
        CtKeyCode::Down => VlKeyCode::Down,
        CtKeyCode::Home => VlKeyCode::Home,
        CtKeyCode::End => VlKeyCode::End,
        CtKeyCode::Tab => VlKeyCode::Tab,
        CtKeyCode::Enter => VlKeyCode::Enter,
        _ => return None,
    };
    Some(Key {
        code,
        ctrl: key.modifiers.contains(KeyModifiers::CONTROL),
        alt: key.modifiers.contains(KeyModifiers::ALT),
        shift: key.modifiers.contains(KeyModifiers::SHIFT),
    })
}

pub fn scan_project_files(root: &Path, limit: usize) -> Vec<String> {
    let mut out = Vec::new();
    walk_files(root, root, &mut out, limit, 0);
    out.sort();
    out
}

fn walk_files(root: &Path, dir: &Path, out: &mut Vec<String>, limit: usize, depth: usize) {
    if out.len() >= limit || depth > 8 {
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    for entry in rd.filter_map(Result::ok) {
        if out.len() >= limit {
            break;
        }
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if matches!(
            s.as_ref(),
            ".git" | "target" | "node_modules" | ".venv" | "__pycache__" | ".cache"
        ) {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            walk_files(root, &path, out, limit, depth + 1);
        } else if meta.is_file()
            && let Ok(rel) = path.strip_prefix(root)
        {
            out.push(rel.to_string_lossy().into_owned());
        }
    }
}

fn clamp_char_boundary(s: &str, idx: usize) -> usize {
    let mut i = idx.min(s.len());
    while i > 0 && !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    fn press(code: CtKeyCode, modifiers: KeyModifiers) -> KeyEvent {
        KeyEvent::new(code, modifiers)
    }

    #[test]
    fn vim_line_editor_supports_shift_enter_modal_edits_history_and_pickers() {
        let mut ed = InputEditor::default();
        assert!(ed.is_insert_mode());

        for ch in "hello world".chars() {
            ed.handle_key(press(CtKeyCode::Char(ch), KeyModifiers::NONE));
        }
        // Shift+Enter inserts newline without submitting
        assert_eq!(
            ed.handle_key(press(CtKeyCode::Enter, KeyModifiers::SHIFT)),
            EditorOutcome::None
        );
        for ch in "second".chars() {
            ed.handle_key(press(CtKeyCode::Char(ch), KeyModifiers::NONE));
        }
        assert_eq!(ed.cursor_row_col(), (1, 6));

        // Esc -> Normal mode, `dd` deletes "second" line
        ed.handle_key(press(CtKeyCode::Esc, KeyModifiers::NONE));
        assert!(ed.is_normal_mode());
        ed.handle_key(press(CtKeyCode::Char('d'), KeyModifiers::NONE));
        ed.handle_key(press(CtKeyCode::Char('d'), KeyModifiers::NONE));
        assert_eq!(ed.text().trim(), "hello world");

        // Plain Enter submits and resets to Insert mode
        let out = ed.handle_key(press(CtKeyCode::Enter, KeyModifiers::NONE));
        assert_eq!(out, EditorOutcome::Submit("hello world".into()));
        assert!(ed.is_insert_mode());

        // History recall with Up / Down
        ed.handle_key(press(CtKeyCode::Up, KeyModifiers::NONE));
        assert_eq!(ed.text(), "hello world");
        ed.handle_key(press(CtKeyCode::Down, KeyModifiers::NONE));
        assert!(ed.is_empty());

        // Slash & @ pickers work in Insert mode
        let slash_cat = vec![PickerItem {
            label: "/undo".into(),
            insert: "/undo ".into(),
            detail: "Undo".into(),
        }];
        let files = vec!["Cargo.toml".into()];
        for ch in "/un".chars() {
            ed.handle_key(press(CtKeyCode::Char(ch), KeyModifiers::NONE));
        }
        let picker = ed.active_picker(&slash_cat, &files).expect("slash picker");
        ed.accept_picker(&picker);
        assert_eq!(ed.text(), "/undo ");

        for ch in "@car".chars() {
            ed.handle_key(press(CtKeyCode::Char(ch), KeyModifiers::NONE));
        }
        let fp = ed.active_picker(&slash_cat, &files).expect("file picker");
        ed.accept_picker(&fp);
        assert_eq!(ed.text(), "/undo @Cargo.toml ");
    }
}
