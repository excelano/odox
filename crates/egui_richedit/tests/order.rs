//! Editing a paragraph drawn in another order than it is written. Capital
//! letters stand for a script that reads right to left, so that no font but
//! egui's own is needed.
//
// Author: David M. Anderson
// Built with AI assistance (Claude, Anthropic)

use egui::text::{CCursor, CharIndex, LayoutJob};
use egui::{
    Context, Event, Id, Key, Modifiers, PointerButton, Pos2, RawInput, Rect, Sense, TextFormat,
    vec2,
};
use egui_richedit::{
    Direction, DrawnLine, DrawnRun, Edit, Laid, Model, OffsetMap, ParagraphJob, Position, RichEdit,
    Selection, reorder,
};

/// One paragraph, as lines of runs from left to right: what is written there
/// and the character it starts at. A run of capitals is drawn reversed.
type Lines = &'static [&'static [(usize, &'static str)]];

struct One(String);

impl Model for One {
    type Paragraph = usize;

    fn first(&self) -> Option<usize> {
        Some(0)
    }

    fn last(&self) -> Option<usize> {
        Some(0)
    }

    fn next(&self, _: &usize) -> Option<usize> {
        None
    }

    fn previous(&self, _: &usize) -> Option<usize> {
        None
    }

    fn text(&self, paragraph: &usize) -> Option<String> {
        (*paragraph == 0).then(|| self.0.clone())
    }

    fn apply(&mut self, edit: Edit<'_, usize>, _: bool) -> Option<Position<usize>> {
        let Edit::Replace { from, to, text } = edit else {
            return None;
        };
        self.0.replace_range(from.offset..to.offset, text);
        Some(Position::new(0, from.offset + text.len()))
    }
}

struct Page {
    ctx: Context,
    editor: RichEdit<usize>,
    model: One,
    lines: Lines,
    right_to_left: bool,
    time: f64,
    map: OffsetMap,
    galley: Option<std::sync::Arc<egui::Galley>>,
    origin: Pos2,
}

impl Page {
    fn new(text: &str, lines: Lines, right_to_left: bool) -> Self {
        let mut page = Self {
            ctx: Context::default(),
            editor: RichEdit::new(Id::unique("editor")),
            model: One(text.to_owned()),
            lines,
            right_to_left,
            time: 0.0,
            map: OffsetMap::default(),
            galley: None,
            origin: Pos2::ZERO,
        };
        page.frame(Vec::new());
        page
    }

    fn frame(&mut self, events: Vec<Event>) {
        // Far enough apart that two clicks are not a double-click.
        self.time += 1.0;
        let input = RawInput {
            events,
            time: Some(self.time),
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(400.0, 400.0))),
            ..RawInput::default()
        };
        let Self {
            ctx,
            editor,
            model,
            lines,
            right_to_left,
            map,
            galley,
            origin,
            ..
        } = self;
        let mut output = ctx.run_ui(input, |ui| {
            editor.input(ui, model);
            let mut job = ParagraphJob::new(LayoutJob::default());
            job.text(&model.0, TextFormat::default());
            let (written, offsets) = job.into_parts();
            let mut shown = String::new();
            let mut drawn = Vec::new();
            for (index, line) in lines.iter().enumerate() {
                if index > 0 {
                    shown.push('\n');
                }
                let mut runs = Vec::new();
                for &(start, run) in *line {
                    let turned = run.chars().any(char::is_uppercase);
                    if turned {
                        shown.extend(run.chars().rev());
                    } else {
                        shown.push_str(run);
                    }
                    runs.push(DrawnRun {
                        chars: start..start + run.len(),
                        glyphs: run.len(),
                        direction: if turned {
                            Direction::Reversed
                        } else {
                            Direction::LeftToRight
                        },
                    });
                }
                let start = line.iter().map(|run| run.0).min().unwrap_or(0);
                drawn.push(DrawnLine { start, runs });
            }
            let laid = ui.fonts_mut(|fonts| {
                fonts.layout_job(LayoutJob::single_section(shown, TextFormat::default()))
            });
            let plain = laid.clone();
            let (laid, offsets) = match reorder(laid, written, &drawn, *right_to_left) {
                Some((laid, order)) => (laid, offsets.in_order(order)),
                // An edit has changed the text from what the test describes.
                None => (plain, offsets),
            };
            let (rect, response) =
                ui.allocate_exact_size(vec2(300.0, laid.size().y), Sense::click_and_drag());
            *map = offsets.clone();
            *galley = Some(laid.clone());
            *origin = rect.min;
            let laid = Laid {
                galley: laid,
                map: offsets,
                origin: rect.min,
            };
            editor.paragraph(ui, &response, &0, laid);
        });
        output.textures_delta.clear();
    }

    fn caret(&mut self, offset: usize) {
        self.editor
            .select(Selection::caret(Position::new(0, offset)));
        self.frame(Vec::new());
    }

    fn press(&mut self, key: Key, modifiers: Modifiers) -> usize {
        self.frame(vec![Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        }]);
        self.focus()
    }

    fn focus(&self) -> usize {
        self.editor.selection().expect("a caret").focus.offset
    }

    /// The offsets one key goes through, until it stops moving.
    fn walk(&mut self, from: usize, key: Key) -> Vec<usize> {
        self.caret(from);
        let mut walked = vec![from];
        loop {
            let to = self.press(key, Modifiers::NONE);
            if walked.last() == Some(&to) {
                return walked;
            }
            walked.push(to);
        }
    }

    fn x(&self, offset: usize) -> f32 {
        let galley = self.galley.as_ref().expect("it was drawn");
        let cursor = CCursor {
            index: CharIndex(offset),
            prefer_next_row: true,
        };
        self.map.caret(galley, cursor).left()
    }
}

const MIXED: Lines = &[&[(0, "ab "), (3, "CDEF"), (7, " gh")]];
const WRAPPED: Lines = &[&[(3, "cd"), (0, "AB ")], &[(6, "EFGH")]];

#[test]
fn an_arrow_goes_the_way_it_points_and_stops_at_every_place_once() {
    let mut page = Page::new("ab CDEF gh", MIXED, false);
    assert_eq!(
        page.walk(0, Key::ArrowRight),
        [0, 1, 2, 3, 6, 5, 4, 7, 8, 9, 10]
    );
    assert_eq!(
        page.walk(10, Key::ArrowLeft),
        [10, 9, 8, 7, 4, 5, 6, 3, 2, 1, 0]
    );
}

#[test]
fn in_a_paragraph_that_reads_right_to_left_the_left_arrow_goes_on_to_the_next_line() {
    // "AB cd" wrapped before "EFGH", the space between them not drawn.
    let mut page = Page::new("AB cd EFGH", WRAPPED, true);
    let walked = page.walk(0, Key::ArrowLeft);
    assert_eq!(walked, [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10]);
    assert_eq!(page.press(Key::Home, Modifiers::NONE), 6);
    assert_eq!(page.press(Key::End, Modifiers::NONE), 10);
}

#[test]
fn a_word_is_stepped_over_the_way_the_paragraph_reads() {
    let mut page = Page::new("AB cd EFGH", WRAPPED, true);
    page.caret(0);
    let onward = page.press(Key::ArrowLeft, Modifiers::CTRL);
    assert!(onward >= 2, "{onward}");
    assert_eq!(page.press(Key::ArrowRight, Modifiers::CTRL), 0);
}

#[test]
fn up_and_down_keep_to_the_column() {
    let mut page = Page::new("AB cd EFGH", WRAPPED, true);
    page.caret(0);
    let below = page.press(Key::ArrowDown, Modifiers::NONE);
    let expected = (6..=10)
        .min_by(|&a, &b| {
            let far = |offset| (page.x(offset) - page.x(0)).abs();
            far(a).total_cmp(&far(b))
        })
        .expect("an offset");
    assert_eq!(below, expected);
    assert_eq!(page.press(Key::ArrowUp, Modifiers::NONE), 0);
}

#[test]
fn a_click_puts_the_caret_where_it_lands() {
    let mut page = Page::new("ab CDEF gh", MIXED, false);
    for offset in 0..=10 {
        let at = page.origin + vec2(page.x(offset), 5.0);
        let button = |pressed| Event::PointerButton {
            pos: at,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        page.frame(vec![Event::PointerMoved(at)]);
        page.frame(vec![button(true)]);
        page.frame(vec![button(false)]);
        assert_eq!(page.focus(), offset);
    }
}

#[test]
fn a_selection_covers_what_is_selected_where_it_is_drawn() {
    let page = Page::new("ab CDEF gh", MIXED, false);
    let galley = page.galley.clone().expect("it was drawn");
    // "b CD": the C and the D are at the far end of their word.
    let spans = page.map.spans(&galley, 1..5);
    assert_eq!(spans.len(), 2);
    assert!((spans[0].left() - page.x(1)).abs() < 0.01);
    assert!((spans[0].right() - page.x(3)).abs() < 0.01);
    assert!((spans[1].left() - page.x(5)).abs() < 0.01);
    assert!((spans[1].right() - page.x(7)).abs() < 0.01);

    let mut lit = galley.clone();
    page.map.highlight(&mut lit, &egui::Visuals::dark(), 1..5);
    let (before, after) = (&galley.rows[0].visuals, &lit.rows[0].visuals);
    assert_eq!(after.mesh.indices.len(), before.mesh.indices.len() + 12);
    let ink = egui::Visuals::dark().selection.stroke.color;
    let coloured = |from: usize| {
        let first = lit.rows[0].glyphs[from].first_vertex as usize;
        after.mesh.vertices[first].color == ink
    };
    assert!(coloured(1) && coloured(3) && coloured(4));
    assert!(!coloured(0) && !coloured(5) && !coloured(7));
}

#[test]
fn typing_goes_in_where_the_caret_is_written() {
    let mut page = Page::new("ab CDEF gh", MIXED, false);
    page.caret(5);
    page.frame(vec![Event::Text("X".to_owned())]);
    assert_eq!(page.model.0, "ab CDXEF gh");
    assert_eq!(page.focus(), 6);
}

#[test]
fn a_galley_its_lines_do_not_describe_is_refused() {
    let ctx = Context::default();
    let mut output = ctx.run_ui(RawInput::default(), |ui| {
        let job = LayoutJob::single_section("abc".to_owned(), TextFormat::default());
        let galley = ui.fonts_mut(|fonts| fonts.layout_job(job.clone()));
        assert!(reorder(galley.clone(), job.clone(), &[], true).is_none());
        let short = DrawnLine {
            start: 0,
            runs: vec![DrawnRun {
                chars: 0..2,
                glyphs: 2,
                direction: Direction::Reversed,
            }],
        };
        assert!(reorder(galley, job, &[short], true).is_none());
    });
    output.textures_delta.clear();
}
