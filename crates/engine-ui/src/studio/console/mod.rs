//! Docked command console. The native input backend observes the same focus flag.
mod command;
mod editor;

use super::{PanelId, StudioView};
use command::Action;
use editor::Editor;
use gpui::{
    Context, CursorStyle, IntoElement, KeyDownEvent, ScrollHandle, SharedString, Window, div,
    prelude::*, px, rgb,
};
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

const LOG_LINES: usize = 128;
const PROMPT: u32 = 0x68e1c2;
const OUTPUT: u32 = 0xc9d5e3;
const ERROR: u32 = 0xff9b86;

pub(super) struct Console {
    editor: Editor,
    output: VecDeque<(u32, SharedString)>,
    scroll: ScrollHandle,
    focus: Arc<AtomicBool>,
    painted_focus: bool,
    last_console_reply: Option<u64>,
}

impl Console {
    pub(super) fn new(focus: Arc<AtomicBool>) -> Self {
        let mut console = Self {
            editor: Editor::default(),
            output: VecDeque::new(),
            scroll: ScrollHandle::new(),
            focus,
            painted_focus: false,
            last_console_reply: None,
        };
        console.write(OUTPUT, "Type help for commands or ui list for panels.");
        console.write(
            0x91a6bb,
            "Try   ui assets    ·    ui hide    ·    hud on    ·    ecs.stats",
        );
        console
    }

    fn focused(&self) -> bool {
        self.focus.load(Ordering::Acquire)
    }

    pub(super) fn focus_changed(&self) -> bool {
        self.painted_focus != self.focused()
    }

    pub(super) fn console_reply(&mut self, reply: Option<(u64, &str)>) -> bool {
        let Some((seq, message)) = reply else {
            return false;
        };
        if self.last_console_reply == Some(seq) {
            return false;
        }
        self.last_console_reply = Some(seq);
        for line in message.lines().take(LOG_LINES) {
            self.write(OUTPUT, line.to_owned());
        }
        true
    }

    pub(super) fn project_event(
        &mut self,
        project: &engine_telemetry::SceneProjectSnapshot,
    ) -> bool {
        if let Some(error) = &project.last_error {
            self.write(ERROR, error.clone());
        } else if let Some(message) = &project.status_message {
            self.write(OUTPUT, message.clone());
        } else {
            return false;
        }
        true
    }

    fn write(&mut self, color: u32, text: impl Into<SharedString>) {
        if self.output.len() == LOG_LINES {
            self.output.pop_front();
        }
        self.output.push_back((color, text.into()));
        self.scroll.scroll_to_bottom();
    }

    fn insert(&mut self, value: &str) {
        if let Err(error) = self.editor.insert(value) {
            self.write(ERROR, error);
        }
    }
}

impl StudioView {
    fn execute_line(&mut self, cx: &mut Context<Self>) {
        let Some(line) = self.console.editor.submit() else {
            return;
        };
        self.console.write(PROMPT, format!("> {line}"));
        let plugins = self.custom_panels.iter().map(|p| p.id());
        let t = self.bridge.telemetry_rx.current();
        match command::parse(&line, plugins) {
            Err(error) => self.console.write(ERROR, error),
            Ok(Action::Clear) => self.console.output.clear(),
            Ok(Action::Panel(panel)) => self.activate_tab(panel, cx),
            Ok(Action::Send(command)) => {
                if self.bridge.cmd_tx.send(command).is_err() {
                    self.console.write(ERROR, "Engine disconnected.");
                }
            }
            Ok(Action::Panels) => {
                let mut names: Vec<_> = PanelId::BUILTINS.iter().map(|(id, _)| id.0).collect();
                for panel in &self.custom_panels {
                    let name = panel.id().0;
                    if !names.contains(&name) {
                        names.push(name);
                    }
                }
                self.console
                    .write(OUTPUT, format!("ui <panel>    {}", names.join("  ·  ")));
                self.console
                    .write(OUTPUT, "Use ui hide to close the panel.");
            }
            Ok(Action::Help) => {
                for line in command::HELP {
                    self.console.write(OUTPUT, line);
                }
            }
            Ok(Action::Stats) => self.console.write(OUTPUT, command::stats(t)),
            Ok(Action::Ecs) => self.console.write(OUTPUT, command::ecs(t)),
            Ok(Action::Stream) => {
                for line in command::streaming(t) {
                    self.console.write(OUTPUT, line);
                }
            }
        }
    }

    pub(super) fn on_console_key(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let stroke = &event.keystroke;
        let key = stroke.key.as_str();
        let mods = stroke.modifiers;
        if mods.alt || mods.platform {
            return;
        }
        let focused = self.console.focused();
        if !mods.control && matches!(key, "`" | "~") {
            if !event.is_held {
                self.console.focus.store(!focused, Ordering::Release);
            }
        } else if !focused {
            return;
        } else if mods.control {
            match key {
                "l" => self.console.output.clear(),
                "u" => self.console.editor.clear(),
                "v" if !event.is_held => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                        self.console.insert(&text);
                    }
                }
                _ => return,
            }
        } else {
            match key {
                "escape" => self.console.focus.store(false, Ordering::Release),
                "enter" if !event.is_held => self.execute_line(cx),
                "left" => self.console.editor.left(),
                "right" => self.console.editor.right(),
                "home" => self.console.editor.home(),
                "end" => self.console.editor.end(),
                "delete" => self.console.editor.delete(),
                "backspace" => self.console.editor.backspace(),
                "up" => self.console.editor.previous(),
                "down" => self.console.editor.next(),
                "space" => self.console.insert(" "),
                _ => {
                    if let Some(text) = stroke.key_char.as_deref() {
                        self.console.insert(text);
                    } else if key.chars().count() == 1 {
                        self.console.insert(key);
                    } else {
                        return;
                    }
                }
            }
        }
        window.prevent_default();
        cx.stop_propagation();
        cx.notify();
    }

    pub(super) fn render_console(
        &mut self,
        width: f32,
        height: f32,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let active = self.console.focused();
        self.console.painted_focus = active;
        let accent = if active { PROMPT } else { 0x8ca6bd };
        let rows = (height / 248.).floor().clamp(2., 5.);
        let log = div()
            .id("console-output")
            .track_scroll(&self.console.scroll)
            .overflow_y_scroll()
            .flex_1()
            .min_h_0()
            .w_full()
            .px(px(16.))
            .py(px(5.))
            .children(
                self.console
                    .output
                    .iter()
                    .map(|(color, text)| div().text_color(rgb(*color)).child(text.clone())),
            );
        let columns = ((width - 260.) / 8.).max(8.) as usize;
        let (before, after) = self.console.editor.visible(columns);
        let mut line = div()
            .flex()
            .items_center()
            .flex_1()
            .min_w_0()
            .whitespace_nowrap()
            .overflow_hidden()
            .text_color(rgb(0xf1f6fc));
        if !active && before.is_empty() && after.is_empty() {
            line = line
                .text_color(rgb(0x93a6bb))
                .child("Click to enter a command");
        } else {
            line = line.child(div().flex_shrink_0().child(before.to_owned()));
            if active {
                line = line.child(div().w(px(2.)).h(px(16.)).flex_shrink_0().bg(rgb(PROMPT)));
            }
            line = line.child(div().flex_shrink_0().child(after.to_owned()));
        }

        let prompt = div()
            .flex()
            .flex_shrink_0()
            .items_center()
            .gap(px(12.))
            .h(px(36.))
            .px(px(16.))
            .bg(rgb(if active { 0x16252b } else { 0x141d28 }))
            .child(div().text_color(rgb(accent)).child("CONSOLE  >"))
            .child(line)
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(rgb(0xa2b4c8))
                    .child(if active { "Esc  Viewport" } else { "`  Focus" }),
            );

        div()
            .id("studio-console")
            .flex()
            .flex_col()
            .flex_shrink_0()
            .w_full()
            .h(px(rows * 18. + 47.))
            .bg(rgb(0x0c121b))
            .border_t_1()
            .border_color(rgb(0x2c3948))
            .font_family("Consolas")
            .text_size(px(13.))
            .line_height(px(18.))
            .cursor(CursorStyle::IBeam)
            .on_click(cx.listener(|this, _, window, cx| {
                window.focus(&this.focus_handle, cx);
                this.console.focus.store(true, Ordering::Release);
                cx.notify();
            }))
            .child(log)
            .child(prompt)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_telemetry_does_not_reprint_the_same_reply_after_clear() {
        let mut console = Console::new(Arc::default());
        assert!(console.console_reply(Some((0, "No gamepad"))));
        console.output.clear();
        assert!(!console.console_reply(Some((0, "No gamepad"))));
        assert!(!console.console_reply(None));
        assert!(console.console_reply(Some((1, "Gamepad connected"))));
        assert_eq!(console.output.len(), 1);
        assert_eq!(console.output[0].1, "Gamepad connected");
        assert!(console.console_reply(Some((2, "graph\nnotify"))));
        assert!(!console.console_reply(Some((2, "graph\nnotify"))));
        assert_eq!(console.output.len(), 3);
        assert_eq!(console.output[1].1, "graph");
        assert_eq!(console.output[2].1, "notify");
    }
}
