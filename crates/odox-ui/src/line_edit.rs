//! A box one line of text is typed into, over the same editor the pages use,
//! so that text read right to left and text an input method is composing are
//! drawn as they are on a page.
//
// Author: David M. Anderson
// Built with AI assistance (Claude, Anthropic)

use std::ops::Range;
use std::sync::Arc;

use eframe::egui::text::LayoutJob;
use eframe::egui::{
    Color32, Event, Galley, Id, Key, KeyboardShortcut, Modifiers, Pos2, Rect, Response, ScrollArea,
    Sense, StrokeKind, TextFormat, Ui, UiBuilder, pos2, scroll_area::ScrollBarVisibility, vec2,
};
use egui_richedit::{Edit, Laid, Model, OffsetMap, ParagraphJob, Position, RichEdit, Selection};

/// The line being edited, from one frame to the next.
pub struct LineEdit {
    id: Id,
    editor: RichEdit<()>,
    line: Line,
}

/// How a line is drawn.
pub struct Style {
    /// The text's font and color.
    pub format: TextFormat,
    /// Behind the text.
    pub background: Color32,
    /// The space left beside the text.
    pub margin: f32,
    /// The line reads from right to left.
    pub right_to_left: bool,
}

/// A line as it was drawn.
pub struct Shown {
    /// The box's, which senses clicks and drags.
    pub response: Response,
    /// The text as it was laid out.
    pub galley: Arc<Galley>,
    /// Where each character of the text is in it.
    pub map: OffsetMap,
    /// Where it was painted.
    pub origin: Pos2,
}

/// The text, and what undo brings back.
#[derive(Default)]
struct Line {
    text: String,
    undo: Vec<Step>,
    redo: Vec<Step>,
}

/// The text at one time and where the caret was.
struct Step {
    text: String,
    caret: usize,
}

impl LineEdit {
    /// A line that holds `text`. It takes the keyboard when [`Self::focus`]
    /// says so.
    pub fn new(id: Id, text: String) -> Self {
        Self {
            id,
            editor: RichEdit::new(id),
            line: Line {
                text,
                ..Line::default()
            },
        }
    }

    /// What the line holds.
    pub fn text(&self) -> &str {
        &self.line.text
    }

    /// Take the keyboard, with the caret at the end.
    pub fn focus(&mut self) {
        let end = self.line.text.chars().count();
        self.editor.select(caret(end));
    }

    /// Whether an input method is composing text in the line.
    pub fn is_composing(&self) -> bool {
        self.editor.composing(&()).is_some()
    }

    /// Put `text` in place of a range of characters, as one step to undo.
    pub fn replace(&mut self, range: Range<usize>, text: &str) {
        let edit = Edit::Replace {
            from: Position::new((), range.start),
            to: Position::new((), range.end),
            text,
        };
        if let Some(at) = self.line.apply(edit, true) {
            self.editor.select(Selection::caret(at));
        }
    }

    /// Draw the line in `rect` and take what is typed into it.
    pub fn show(&mut self, ui: &mut Ui, rect: Rect, style: &Style) -> Shown {
        if self.editor.has_focus(ui.ctx()) {
            self.undo_keys(ui);
            paste_on_one_line(ui);
        }
        let visuals = ui.visuals();
        let (radius, ring) = (
            visuals.widgets.active.corner_radius,
            visuals.selection.stroke,
        );
        ui.painter().rect_filled(rect, radius, style.background);
        let shown = ui
            .scope_builder(UiBuilder::new().max_rect(rect), |ui| {
                ScrollArea::horizontal()
                    .id_salt(self.id)
                    .scroll_bar_visibility(ScrollBarVisibility::AlwaysHidden)
                    .auto_shrink(false)
                    .show(ui, |ui| self.line(ui, rect.size(), style))
                    .inner
            })
            .inner;
        // A click that ends off a widget takes the keyboard from it, and the
        // editor's own widget is under the line.
        if shown.response.secondary_clicked() || shown.response.middle_clicked() {
            ui.memory_mut(|memory| memory.request_focus(self.id));
        }
        if self.editor.has_focus(ui.ctx()) {
            ui.painter()
                .rect_stroke(rect, radius, ring, StrokeKind::Inside);
        } else {
            self.editor.finish_composing(ui, &mut self.line);
        }
        shown
    }

    /// Whether the line has the keyboard.
    pub fn has_focus(&self, ui: &Ui) -> bool {
        self.editor.has_focus(ui.ctx())
    }

    fn line(&mut self, ui: &mut Ui, size: eframe::egui::Vec2, style: &Style) -> Shown {
        self.editor.input(ui, &mut self.line);

        let mut job = ParagraphJob::new(LayoutJob::default());
        job.text(&self.line.text, style.format.clone());
        // An empty line still has a height for the caret.
        if job.is_empty() {
            job.atom(" ", 0, style.format.clone());
        }
        if let Some((at, text)) = self.editor.composing(&()) {
            job.compose(at, text);
        }
        let (galley, map) = crate::flow::lay_out_edited(ui, job, style.right_to_left);

        let text = galley.size();
        let wide = (text.x + style.margin * 2.0).max(size.x);
        let (rect, response) = ui.allocate_exact_size(vec2(wide, size.y), Sense::click_and_drag());
        let left = if style.right_to_left {
            rect.right() - style.margin - text.x
        } else {
            rect.left() + style.margin
        };
        let origin = pos2(left, rect.center().y - text.y / 2.0);
        let laid = Laid {
            galley: galley.clone(),
            map: map.clone(),
            origin,
        };
        self.editor.paragraph(ui, &response, &(), laid);
        Shown {
            response,
            galley,
            map,
            origin,
        }
    }

    fn undo_keys(&mut self, ui: &Ui) {
        let pressed = |modifiers, key| {
            ui.input_mut(|input| input.consume_shortcut(&KeyboardShortcut::new(modifiers, key)))
        };
        // The shifted one first, because Ctrl+Shift+Z is not Ctrl+Z.
        let redo = pressed(Modifiers::COMMAND | Modifiers::SHIFT, Key::Z)
            || pressed(Modifiers::COMMAND, Key::Y);
        let undo = !redo && pressed(Modifiers::COMMAND, Key::Z);
        let here = self.editor.selection().map_or(0, |s| s.focus.offset);
        let to = if undo {
            self.line.step_back(here)
        } else if redo {
            self.line.step_forward(here)
        } else {
            None
        };
        if let Some(to) = to {
            self.editor.select(caret(to));
        }
    }
}

/// A pasted line break or tab is a space in a line.
fn paste_on_one_line(ui: &Ui) {
    ui.input_mut(|input| {
        for event in &mut input.events {
            if let Event::Paste(text) = event {
                *text = text
                    .trim_end_matches(['\r', '\n'])
                    .replace("\r\n", " ")
                    .replace(['\n', '\r', '\t'], " ");
            }
        }
    });
}

fn caret(at: usize) -> Selection<()> {
    Selection::caret(Position::new((), at))
}

impl Line {
    fn step_back(&mut self, caret: usize) -> Option<usize> {
        let step = self.undo.pop()?;
        let text = std::mem::replace(&mut self.text, step.text);
        self.redo.push(Step { text, caret });
        Some(step.caret)
    }

    fn step_forward(&mut self, caret: usize) -> Option<usize> {
        let step = self.redo.pop()?;
        let text = std::mem::replace(&mut self.text, step.text);
        self.undo.push(Step { text, caret });
        Some(step.caret)
    }
}

impl Model for Line {
    type Paragraph = ();

    fn text(&self, (): &()) -> Option<String> {
        Some(self.text.clone())
    }

    fn next(&self, (): &()) -> Option<()> {
        None
    }

    fn previous(&self, (): &()) -> Option<()> {
        None
    }

    fn first(&self) -> Option<()> {
        Some(())
    }

    fn last(&self) -> Option<()> {
        Some(())
    }

    fn apply(&mut self, edit: Edit<'_, ()>, new_step: bool) -> Option<Position<()>> {
        let Edit::Replace { from, to, text } = edit else {
            return None;
        };
        let byte = |offset: usize| {
            self.text
                .char_indices()
                .nth(offset)
                .map_or(self.text.len(), |(at, _)| at)
        };
        let range = byte(from.offset)..byte(to.offset);
        if new_step {
            self.undo.push(Step {
                text: self.text.clone(),
                caret: to.offset,
            });
            self.redo.clear();
        }
        self.text.replace_range(range, text);
        Some(Position::new((), from.offset + text.chars().count()))
    }
}

#[cfg(test)]
mod tests {
    use eframe::egui::{self, FontId, ImeEvent};

    use super::*;

    struct Harness {
        ctx: egui::Context,
        line: LineEdit,
    }

    impl Harness {
        fn new(text: &str) -> Self {
            let ctx = egui::Context::default();
            ctx.set_fonts(crate::fonts::for_document(&[]));
            let mut line = LineEdit::new(Id::unique("line"), text.to_owned());
            line.focus();
            let mut harness = Self { ctx, line };
            harness.frame(Vec::new());
            harness
        }

        fn frame(&mut self, events: Vec<Event>) -> Shown {
            let input = egui::RawInput {
                events,
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 100.0))),
                ..egui::RawInput::default()
            };
            let style = Style {
                format: TextFormat::simple(FontId::proportional(14.0), Color32::BLACK),
                background: Color32::WHITE,
                margin: 3.0,
                right_to_left: false,
            };
            let rect = Rect::from_min_size(pos2(10.0, 10.0), vec2(80.0, 20.0));
            let mut shown = None;
            let line = &mut self.line;
            let mut output = self.ctx.run_ui(input, |ui| {
                shown = Some(line.show(ui, rect, &style));
            });
            output.textures_delta.clear();
            shown.expect("it was drawn")
        }

        fn typed(&mut self, text: &str) -> Shown {
            self.frame(vec![Event::Text(text.to_owned())])
        }

        fn key(&mut self, key: Key, modifiers: Modifiers) {
            self.frame(vec![Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            }]);
        }

        fn caret(&self) -> usize {
            self.line.editor.selection().expect("a caret").focus.offset
        }
    }

    #[test]
    fn typing_goes_on_at_the_end_and_a_line_break_is_a_space() {
        let mut h = Harness::new("ab");
        h.typed("c");
        h.frame(vec![Event::Paste("d\ne".to_owned())]);
        assert_eq!(h.line.text(), "abcd e");
        assert_eq!(h.caret(), 6);
    }

    #[test]
    fn undo_takes_back_a_run_of_typing_and_redo_brings_it_again() {
        let mut h = Harness::new("ab");
        h.typed("c");
        h.typed("d");
        h.key(Key::Z, Modifiers::COMMAND);
        h.frame(Vec::new());
        assert_eq!((h.line.text(), h.caret()), ("ab", 2));
        h.key(Key::Y, Modifiers::COMMAND);
        h.frame(Vec::new());
        assert_eq!((h.line.text(), h.caret()), ("abcd", 4));
        h.key(Key::Z, Modifiers::COMMAND);
        h.typed("x");
        h.key(Key::Z, Modifiers::COMMAND | Modifiers::SHIFT);
        assert_eq!(h.line.text(), "abx", "typing leaves nothing to redo");
    }

    #[test]
    fn hebrew_is_drawn_and_walked_from_right_to_left() {
        let mut h = Harness::new("");
        let shown = h.typed("שלום");
        assert_eq!(h.line.text(), "שלום");
        let x = |at: usize| {
            shown
                .map
                .caret(&shown.galley, egui::text::CCursor::new(at))
                .center()
                .x
        };
        assert!(x(1) > x(2) && x(2) > x(3), "each letter left of the last");
    }

    #[test]
    fn composed_text_is_drawn_and_not_the_lines_until_it_is_done() {
        let mut h = Harness::new("ab");
        let preedit = |text: &str| {
            Event::Ime(ImeEvent::Preedit {
                text: text.to_owned(),
                active_range_chars: None,
            })
        };
        let shown = h.frame(vec![preedit("に")]);
        assert_eq!(shown.galley.job.text, "abに");
        assert_eq!(h.line.text(), "ab");
        h.frame(vec![
            preedit(""),
            Event::Ime(ImeEvent::Commit("二".to_owned())),
        ]);
        assert_eq!(h.line.text(), "ab二");
    }

    #[test]
    fn a_line_longer_than_its_box_is_scrolled_to_the_caret() {
        let mut h = Harness::new("a line a good deal longer than the box it is in");
        for _ in 0..40 {
            h.frame(Vec::new());
        }
        let shown = h.frame(Vec::new());
        let right = shown.origin.x + shown.galley.size().x;
        assert!(
            (60.0..=90.0).contains(&right),
            "the end is in view: {right}"
        );
    }
}
