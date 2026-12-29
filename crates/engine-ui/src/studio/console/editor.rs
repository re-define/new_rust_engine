//! Single-line command history. The caret is always a byte offset on a UTF-8 boundary.
use std::collections::VecDeque;

const HISTORY_LEN: usize = 64;
const LINE_BYTES: usize = 1024;

#[derive(Default)]
struct Draft {
    text: String,
    caret: usize,
}

#[derive(Default)]
pub(super) struct Editor {
    line: Draft,
    history: VecDeque<String>,
    recalled: Option<usize>,
    draft: Draft,
}

impl Editor {
    /// Clipboard text is treated as one line. Only Enter can submit it.
    pub(super) fn insert(&mut self, value: &str) -> Result<(), &'static str> {
        let value = value
            .split(['\n', '\r'])
            .next()
            .unwrap()
            .trim_matches(char::is_control);
        if value.is_empty() {
            return Ok(());
        }
        if self.line.text.len() + value.len() > LINE_BYTES {
            return Err("The command is too long. The limit is 1024 bytes.");
        }
        self.recalled = None;
        self.line.text.insert_str(self.line.caret, value);
        self.line.caret += value.len();
        Ok(())
    }

    pub(super) fn left(&mut self) {
        self.line.caret = self.line.text[..self.line.caret]
            .char_indices()
            .next_back()
            .map_or(0, |(i, _)| i);
    }

    pub(super) fn right(&mut self) {
        if let Some(c) = self.line.text[self.line.caret..].chars().next() {
            self.line.caret += c.len_utf8();
        }
    }

    pub(super) fn home(&mut self) {
        self.line.caret = 0;
    }

    pub(super) fn end(&mut self) {
        self.line.caret = self.line.text.len();
    }

    pub(super) fn backspace(&mut self) {
        if self.line.caret != 0 {
            self.left();
            self.delete();
        }
    }

    pub(super) fn delete(&mut self) {
        if self.line.caret < self.line.text.len() {
            self.recalled = None;
            self.line.text.remove(self.line.caret);
        }
    }

    pub(super) fn clear(&mut self) {
        self.line = Draft::default();
        self.draft = Draft::default();
        self.recalled = None;
    }

    pub(super) fn submit(&mut self) -> Option<String> {
        let line = self.line.text.trim().to_owned();
        self.clear();
        if line.is_empty() {
            return None;
        }
        if self.history.back() != Some(&line) {
            if self.history.len() == HISTORY_LEN {
                self.history.pop_front();
            }
            self.history.push_back(line.clone());
        }
        Some(line)
    }

    pub(super) fn previous(&mut self) {
        let Some(index) = self.recalled.unwrap_or(self.history.len()).checked_sub(1) else {
            return;
        };
        if self.recalled.is_none() {
            self.draft = std::mem::take(&mut self.line);
        }
        self.recall(index);
    }

    pub(super) fn next(&mut self) {
        let Some(index) = self.recalled else { return };
        if index + 1 == self.history.len() {
            self.recalled = None;
            self.line = std::mem::take(&mut self.draft);
        } else {
            self.recall(index + 1);
        }
    }

    fn recall(&mut self, index: usize) {
        self.recalled = Some(index);
        self.line.text.clone_from(&self.history[index]);
        self.end();
    }

    /// Keep the caret on screen when a pasted command outgrows the prompt.
    pub(super) fn visible(&self, columns: usize) -> (&str, &str) {
        let (before, after) = self.line.text.split_at(self.line.caret);
        let start = before
            .char_indices()
            .rev()
            .nth(columns)
            .map_or(0, |(i, c)| i + c.len_utf8());
        (&before[start..], after)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn history_restores_unsubmitted_text_and_caret_and_preserves_original_entries() {
        let mut editor = Editor::default();
        for s in ["ui gpu", "hud on", "hud on"] {
            editor.insert(s).unwrap();
            editor.submit();
        }
        editor.insert("ui chunk").unwrap();
        editor.left();
        editor.previous();
        editor.previous();
        assert_eq!(editor.visible(40), ("ui gpu", ""));
        editor.next();
        editor.next();
        assert_eq!(editor.visible(40), ("ui chun", "k"));
        editor.previous();
        editor.backspace();
        editor.previous();
        assert_eq!(editor.visible(40), ("hud on", ""));
    }

    #[test]
    fn paste_cannot_submit_another_line_or_split_a_unicode_character() {
        let mut editor = Editor::default();
        editor.insert("ui 场景🌱\r\nreload").unwrap();
        assert_eq!(editor.visible(2), ("景🌱", ""));
        editor.left();
        editor.backspace();
        editor.insert("地").unwrap();
        assert!(editor.insert(&"x".repeat(LINE_BYTES)).is_err());
        editor.delete();
        assert_eq!(editor.submit().as_deref(), Some("ui 场地"));
    }
}
