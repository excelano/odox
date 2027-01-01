//! The window's one view: a sheet drawn as a grid, and the cell a person picked.
//
// Author: David M. Anderson
// Built with AI assistance (Claude, Anthropic)

use std::collections::HashSet;
use std::path::Path;

use eframe::egui::{
    self, Align, Event, FontId, ImeEvent, Key, Modifiers, Rect, Sense, Stroke, StrokeKind, Ui,
    pos2, vec2,
};
use odox_core::doc::{
    Block, Blocked, Message, Recalculated, Restructure, Sheet, SheetDocument, Value, Verdict,
};
use odox_core::edit::html;
use odox_core::formula;
use odox_core::language::Languages;
use odox_core::{Document, Refused};
use odox_ui::find::{Match, Options, Replaced, ranges, replace_ranges};
use odox_ui::format::{self, DEFAULT_SIZE};
use odox_ui::i18n::{fill, t};
use odox_ui::line_edit::{self, LineEdit};
use odox_ui::mnemonic;
use odox_ui::{Canvas, Editing, Export, Found, Notice, View, Zoom, fonts};

use crate::access;
use crate::format::Formatting;
use crate::grid::{Metrics, address, column_name};

/// A spreadsheet, open or not.
#[derive(Default)]
pub struct SheetView {
    document: Option<SheetDocument>,
    sheet: usize,
    selected: (usize, usize),
    /// The corner of the selection opposite `selected`, which is where it was
    /// begun: the two are the corners of the range a copy takes.
    anchor: (usize, usize),
    /// Where the grid is to scroll when it is next drawn.
    scroll: Scroll,
    metrics: Option<Metrics>,
    /// What the metrics were measured for, so that they are measured again when
    /// the sheet or the zoom changes and not on every frame.
    measured: (usize, f32),
    /// The cell being typed into, while one is.
    editor: Option<CellEditor>,
    /// Why the picked cell could not be edited, shown until the pick moves.
    notice: Option<String>,
    /// What a search found, by sheet and by the cell's row and column.
    found: Found,
    /// What the Sheet menu last chose.
    sheet_command: Option<SheetCommand>,
    /// The View menu asked to freeze or unfreeze.
    freeze_asked: bool,
    /// What the Sheet menu or a tab's menu asked of a sheet, and which.
    book_command: Option<(BookCommand, usize)>,
    /// The sheet being renamed, while the question is up.
    renaming: Option<Renaming>,
    /// How a block is to be sorted, while the question is up.
    sorting: Option<Sorting>,
    /// The comment being written, while the question is up.
    commenting: Option<Commenting>,
    formatting: Option<Formatting>,
    /// How many rows the grid last showed, which is how far Page Up and Page
    /// Down go.
    page_rows: usize,
    /// What the selection holds, kept for the sheet and range it was counted
    /// over until the document changes.
    summary: Option<(usize, Range, Summary)>,
    /// A column or row whose edge is being dragged, with the size it has so
    /// far, in points.
    resizing: Option<Resize>,
    /// The formula cells, by sheet, row and column, whose result a change
    /// may have left out of date because it could not be worked out again.
    stale: HashSet<(usize, usize, usize)>,
    export: Export,
    /// The pictures of the sheets' drawings, decoded once.
    pictures: odox_ui::Pictures,
    /// A validity rule's warning about what is being written, asking whether
    /// to write it anyway.
    warning: Option<Warning>,
}

/// A write a validity rule warned about, waiting for the person to say.
struct Warning {
    message: Message,
    then: Pending,
    /// Where the pick goes once a typed value is written.
    step: Step,
}

/// A write held back for a warning.
enum Pending {
    /// A value typed into a cell.
    Typed(usize, usize, Value),
    /// A block pasted with its top left corner at a cell.
    Pasted((usize, usize), Vec<Vec<Value>>),
    /// A fill from a block, down or across, of so many rows or columns, as a
    /// series or a copy.
    Filled(Block, bool, usize, bool),
}

/// What the validity rules of the cells a write reaches make of it: the first
/// refusal, with its cell, or else the first warning, or else the first
/// thing to tell.
enum Checked {
    Allowed,
    Refused((usize, usize), Message),
    Warned(Message),
    Informed(Message),
}

/// Check what a write puts in each cell against the cell's validity rule.
fn check<'a>(
    document: &SheetDocument,
    sheet: usize,
    cells: impl IntoIterator<Item = (usize, usize, &'a Value)>,
) -> Checked {
    let mut warned = None;
    let mut informed = None;
    for (row, column, value) in cells {
        let Some(rule) = document.validation(sheet, row, column) else {
            continue;
        };
        match rule.check(value) {
            Verdict::Allowed => {}
            Verdict::Refused(message) => return Checked::Refused((row, column), message),
            Verdict::Warned(message) => {
                warned.get_or_insert(message);
            }
            Verdict::Informed(message) => {
                informed.get_or_insert(message);
            }
        }
    }
    match (warned, informed) {
        (Some(message), _) => Checked::Warned(message),
        (None, Some(message)) => Checked::Informed(message),
        (None, None) => Checked::Allowed,
    }
}

/// A refusal of a paste or a fill, naming the first cell refused.
fn refused_at(row: usize, column: usize, message: &Message) -> String {
    fill(
        t("{cell} does not take this: {message}"),
        &[("cell", &address(row, column)), ("message", &said(message))],
    )
}

/// A rule's message as a notice says it: its title, where it has one, and
/// its text.
fn said(message: &Message) -> String {
    match (message.title.is_empty(), message.text.is_empty()) {
        (true, true) => t("This value is not allowed here.").to_owned(),
        (true, false) => message.text.clone(),
        (false, true) => message.title.clone(),
        (false, false) => format!("{}: {}", message.title, message.text),
    }
}

/// Where the grid scrolls to.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Scroll {
    /// Where it is.
    #[default]
    Stay,
    /// To the picked cell.
    Picked,
    /// Back to its start, which a frozen cell being picked does not ask for
    /// by itself.
    Start,
}

/// A column's width or a row's height, being changed.
#[derive(Clone, Copy, PartialEq)]
struct Resize {
    column: bool,
    index: usize,
    size: f32,
}

/// Where a cell is drawn: from the grid's origin, which scrolls, or for a
/// frozen row or column from where the frozen ones stay.
#[derive(Clone, Copy)]
struct Place {
    origin: egui::Pos2,
    pinned: egui::Pos2,
    /// The frozen rows and columns.
    frozen: (usize, usize),
}

impl Place {
    fn x(self, metrics: &Metrics, column: usize) -> f32 {
        let from = if column < self.frozen.1 {
            self.pinned.x
        } else {
            self.origin.x
        };
        from + metrics.column(column).0
    }

    fn y(self, metrics: &Metrics, row: usize) -> f32 {
        let from = if row < self.frozen.0 {
            self.pinned.y
        } else {
            self.origin.y
        };
        from + metrics.row(row).0
    }

    /// Where a cell's top left corner is to the pane another cell is in.
    fn within(
        self,
        metrics: &Metrics,
        (pane_row, pane_column): (usize, usize),
        (row, column): (usize, usize),
    ) -> egui::Pos2 {
        pos2(
            self.x(metrics, pane_column) - metrics.column(pane_column).0 + metrics.column(column).0,
            self.y(metrics, pane_row) - metrics.row(pane_row).0 + metrics.row(row).0,
        )
    }

    /// A cell's top left corner.
    fn at(self, metrics: &Metrics, row: usize, column: usize) -> egui::Pos2 {
        pos2(self.x(metrics, column), self.y(metrics, row))
    }
}

/// Work formulas out again after cells changed, at the moment it is now.
fn recalculate(document: &mut SheetDocument, changed: &[odox_core::doc::Place]) -> Recalculated {
    document.now = Some(odox_ui::now());
    document.recalculate(changed)
}

/// Work every formula out again, at the moment it is now.
fn recalculate_all(document: &mut SheetDocument) -> Recalculated {
    document.now = Some(odox_ui::now());
    document.recalculate_all()
}

/// A sheet as it is drawn this frame, for its drawings to be placed over it.
struct Sheets<'a> {
    index: usize,
    sheet: &'a Sheet,
    metrics: &'a Metrics,
    place: Place,
    zoom: f32,
    palette: format::Palette,
}

/// The sheet's pictures and shapes, over its cells: each placed from the
/// cell it stands in, in the pane of frozen or scrolling cells that cell is
/// drawn in. One that reaches out of the frozen cells goes on in the panes
/// beside them, where it scrolls with the cells it is over there.
fn drawings(
    ui: &mut Ui,
    document: &SheetDocument,
    pictures: &mut odox_ui::Pictures,
    drawn: &Sheets<'_>,
    pane: impl Fn(usize, usize) -> Rect,
) {
    let Sheets {
        index,
        sheet,
        metrics,
        place,
        zoom,
        palette,
    } = *drawn;
    let (rows, columns) = (metrics.rows.len() - 1, metrics.columns.len() - 1);
    for drawing in document.drawings(index) {
        let (Some([x, y, across, down]), Some((row, column, within))) = (
            document.drawing_place(sheet, &drawing),
            document.drawing_cell(sheet, &drawing),
        ) else {
            continue;
        };
        if !drawing.shown(true) || row >= rows || column >= columns {
            continue;
        }
        let within = vec2(within.0, within.1) * zoom;
        let (width, height) = metrics.size();
        for (pane_row, pane_column) in panes_reached(place.frozen, (row, column)) {
            let corner = place.within(metrics, (pane_row, pane_column), (row, column)) + within;
            let clip = pane(pane_row, pane_column);
            let own = (pane_row, pane_column) == (row, column);
            let covers = Rect::from_min_size(corner, vec2(across, down) * zoom);
            if !own && !covers.intersects(clip) {
                continue;
            }
            let canvas_page = Rect::from_min_size(corner - vec2(x, y) * zoom, vec2(width, height));
            ui.scope(|ui| {
                ui.set_clip_rect(clip);
                let mut canvas =
                    Canvas::new(&document.document, pictures, canvas_page, zoom, palette);
                canvas.shape(ui, drawing.element);
            });
        }
    }
}

/// A cell in each pane that something standing in a cell can reach: the
/// cell's own, and from a frozen row or column the ones it does not freeze.
fn panes_reached(
    frozen: (usize, usize),
    (row, column): (usize, usize),
) -> impl Iterator<Item = (usize, usize)> {
    let rows = std::iter::once(row).chain((row < frozen.0).then_some(frozen.0));
    rows.flat_map(move |r| {
        std::iter::once(column)
            .chain((column < frozen.1).then_some(frozen.1))
            .map(move |c| (r, c))
    })
}

/// What a frame paints cells with.
struct Paint<'a> {
    document: &'a SheetDocument,
    sheet: &'a Sheet,
    metrics: &'a Metrics,
    palette: format::Palette,
    zoom: f32,
    sheet_index: usize,
    stale: &'a HashSet<(usize, usize, usize)>,
    highlights: Option<odox_ui::Highlights<'a>>,
}

impl Paint<'_> {
    /// The grid's lines between some rows and columns, first, so that a cell
    /// with a fill covers them the way a spreadsheet's do.
    fn lines(
        &self,
        painter: &egui::Painter,
        place: Place,
        rows: &std::ops::Range<usize>,
        columns: &std::ops::Range<usize>,
        colour: egui::Color32,
    ) {
        let metrics = self.metrics;
        let (last_row, last_column) = (rows.end - 1, columns.end - 1);
        let left = place.x(metrics, columns.start);
        let right = place.x(metrics, last_column) + metrics.column(last_column).1;
        let top = place.y(metrics, rows.start);
        let bottom = place.y(metrics, last_row) + metrics.row(last_row).1;
        for row in rows.clone().filter(|&row| metrics.row(row).1 > 0.0) {
            let y = place.y(metrics, row) + metrics.row(row).1;
            painter.hline(left..=right, y, Stroke::new(1.0, colour));
        }
        for column in columns.clone().filter(|&c| metrics.column(c).1 > 0.0) {
            let x = place.x(metrics, column) + metrics.column(column).1;
            painter.vline(x, top..=bottom, Stroke::new(1.0, colour));
        }
    }

    /// One cell: its fill, its borders and its text.
    fn cell(&self, ui: &Ui, painter: &egui::Painter, place: Place, row: usize, column: usize) {
        let (document, sheet, metrics, palette, zoom) = (
            self.document,
            self.sheet,
            self.metrics,
            self.palette,
            self.zoom,
        );
        let (_, row_height) = metrics.row(row);
        let (_, column_width) = metrics.column(column);
        let cell = document.cell(sheet, row, column);
        if cell.as_ref().is_some_and(|cell| cell.covered) {
            return;
        }
        let style = document.shown_style(sheet, cell.as_ref(), row, column);

        // A merged cell is one cell over several columns and rows. Its fill,
        // its borders and its text all belong to the whole rectangle rather
        // than to the first column of it, so the extent is worked out before
        // anything is painted.
        let across = cell
            .as_ref()
            .map_or(1, odox_core::doc::Cell::columns_spanned);
        let down = cell.as_ref().map_or(1, odox_core::doc::Cell::rows_spanned);
        let width: f32 = (0..across).map(|n| metrics.column(column + n).1).sum();
        let height: f32 = (0..down).map(|n| metrics.row(row + n).1).sum();
        let rect = Rect::from_min_size(
            place.at(metrics, row, column),
            vec2(width.max(column_width), height.max(row_height)),
        );
        // Hidden, or the whole of a merge is.
        if rect.width() <= 0.0 || rect.height() <= 0.0 {
            return;
        }

        let mut ground = palette;
        if let Some(fill) = style.cell.background {
            painter.rect_filled(rect, 0.0, format::color32(fill));
            ground = palette.on(format::color32(fill));
        } else if across > 1 || down > 1 {
            // One cell, so the grid's lines stop at its edge.
            painter.rect_filled(rect.shrink(0.5), 0.0, palette.paper);
        }
        for (from, to, border) in [
            (rect.left_top(), rect.left_bottom(), style.cell.border.left),
            (
                rect.right_top(),
                rect.right_bottom(),
                style.cell.border.right,
            ),
            (rect.left_top(), rect.right_top(), style.cell.border.top),
            (
                rect.left_bottom(),
                rect.right_bottom(),
                style.cell.border.bottom,
            ),
        ] {
            if let Some(border) = border {
                painter.line_segment(
                    [from, to],
                    Stroke::new(
                        (border.width.points() * zoom).max(1.0),
                        format::ink_or(border.color, ground),
                    ),
                );
            }
        }

        if let Some(cell) = cell {
            self.text(ui, painter, rect, &cell, &style, (row, column));
            // A comment is marked by a small red corner, as every
            // spreadsheet marks one.
            if cell
                .element
                .child(&odox_core::Ns::Office, "annotation")
                .is_some()
            {
                let size = (6.0 * zoom).max(4.0);
                let corner = rect.right_top();
                painter.add(egui::Shape::convex_polygon(
                    vec![corner, corner - vec2(size, 0.0), corner + vec2(0.0, size)],
                    egui::Color32::from_rgb(0xd0, 0x20, 0x20),
                    Stroke::NONE,
                ));
            }
        }
    }

    /// A cell's text, inside the rectangle it is drawn in.
    fn text(
        &self,
        ui: &Ui,
        painter: &egui::Painter,
        rect: Rect,
        cell: &odox_core::doc::Cell<'_>,
        style: &odox_core::Properties,
        (row, column): (usize, usize),
    ) {
        let (palette, zoom) = (self.palette, self.zoom);
        let text = cell.text();
        if text.is_empty() {
            return;
        }
        let ground = style
            .cell
            .background
            .map_or(palette, |fill| palette.on(format::color32(fill)));
        let mut format = format::text_format(&style.text, DEFAULT_SIZE, zoom, ground);
        if let Some(colour) = self.document.value_colour(self.sheet, row, column) {
            format.color = format::color32(colour);
        }
        if let Some(highlights) = &self.highlights {
            let hits = highlights.within(&[row, column]);
            if !hits.is_empty() {
                let current = hits.iter().any(|&(_, current)| current);
                painter.rect_filled(rect, 0.0, format::match_fill(current));
                format.color = egui::Color32::BLACK;
                if current && highlights.reveal() {
                    ui.scroll_to_rect(rect, Some(Align::Center));
                }
            }
        }
        // A formula whose result could not be worked out again after a
        // change is drawn faint, because it may be out of date. DESIGN.md §11.
        if self.stale.contains(&(self.sheet_index, row, column)) {
            format.color = format.color.gamma_multiply(0.45);
        }
        let align = match style.paragraph.align {
            Some(odox_core::TextAlign::Center) => Align::Center,
            Some(odox_core::TextAlign::End) => Align::Max,
            // Text against the left edge and every other type against the
            // right, which is ODF's own rule.
            None if cell.value().aligns_right() => Align::Max,
            _ => Align::Min,
        };
        let padding = 3.0 * zoom;
        let painter = painter.with_clip_rect(rect.intersect(painter.clip_rect()));
        let wrapped = style.cell.wrap == Some(true);
        let room = (rect.width() - padding * 2.0).max(1.0);
        let right_to_left = style.paragraph.right_to_left == Some(true);
        let lay = |text: String| {
            let mut job = egui::text::LayoutJob::single_section(text, format.clone());
            if wrapped {
                job.wrap.max_width = room;
                job.halign = align;
            }
            if odox_core::bidi::needed(&job.text, right_to_left) {
                return odox_ui::flow::in_visual_order(ui, &job, &[], right_to_left);
            }
            ui.fonts_mut(|fonts| fonts.layout_job(job))
        };
        let mut galley = lay(text);
        let figure = !matches!(cell.value(), Value::Text(_) | Value::Empty);
        if figure && !wrapped && galley.rect.width() > room {
            let hash = lay("#".to_owned()).rect.width().max(1.0);
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let count = (room / hash).floor().max(1.0) as usize;
            galley = lay("#".repeat(count));
        }
        let size = galley.rect.size();
        let x = match align {
            Align::Min => rect.left() + padding,
            Align::Center if wrapped => rect.center().x,
            Align::Center => rect.center().x - size.x / 2.0,
            Align::Max if wrapped => rect.right() - padding,
            Align::Max => rect.right() - padding - size.x,
        };
        let y = match style.cell.vertical_align {
            Some(odox_core::VerticalAlign::Top) => rect.top(),
            Some(odox_core::VerticalAlign::Middle) => rect.center().y - size.y / 2.0,
            _ => rect.bottom() - size.y,
        };
        painter.galley(pos2(x, y.max(rect.top())), galley, format.color);
    }
}

/// What a header's edge was asked for in a frame.
enum Edge {
    /// Dragged to this size, or still being dragged.
    Dragging(Resize),
    /// Let go at this size.
    Released(Resize),
}

/// The first and last row and the first and last column, each counted in.
type Range = ((usize, usize), (usize, usize));

/// What a selection holds: the numbers in it and every cell that says
/// anything.
#[derive(Clone, Copy, Default)]
struct Summary {
    sum: f64,
    numbers: usize,
    filled: usize,
}

/// A cell being typed into.
///
/// A spreadsheet edits without a mode, by every spreadsheet's convention:
/// typing on the picked cell replaces it, Enter or F2 opens it with what it
/// holds, Enter commits and moves down, Tab commits and moves right, Escape
/// puts it back. The text box sits in the cell, in the cell's own font.
struct CellEditor {
    row: usize,
    column: usize,
    line: LineEdit,
    /// What the cell held when the editor opened, so that leaving it as it was
    /// is not an edit and does not retype a currency as a number.
    original: String,
    /// What an input method sent the picked cell, which opened the editor and
    /// is the editor's to take when it has the keyboard.
    composed: Vec<Event>,
    /// The editor has yet to take the focus, which it does once no question
    /// is up over it.
    opened: bool,
}

/// The spell check over the text being typed into a cell, in the cell's
/// language: a wave under each word its dictionary does not know, and what
/// its menu put in place of one. A formula is not words.
fn spell_cell(
    ui: &mut Ui,
    shown: &line_edit::Shown,
    line: &LineEdit,
    languages: &Languages,
    zoom: f32,
) -> Option<(std::ops::Range<usize>, String)> {
    let text = line.text();
    if text.starts_with('=') || line.is_composing() {
        return None;
    }
    odox_ui::spell::Speller::shared().wake(ui.ctx());
    let wrong = odox_ui::spell::wrong_in(text, &[(0, languages.clone())], &[]);
    odox_ui::spell::mark(
        ui,
        (&shown.response, shown.response.interact_pointer_pos()),
        (&shown.galley, &shown.map, shown.origin),
        text,
        &wrong,
        zoom,
    )
}

/// Ask for an input method at the picked cell, so that what it composes opens
/// the cell as a typed letter does.
fn take_composing(ui: &Ui, cell: Rect) {
    if ui.ctx().egui_wants_keyboard_input() {
        return;
    }
    let to_global = ui
        .ctx()
        .layer_transform_to_global(ui.layer_id())
        .unwrap_or_default();
    ui.output_mut(|output| {
        output.ime = Some(egui::output::IMEOutput {
            purpose: egui::IMEPurpose::Normal,
            rect: to_global * cell,
            cursor_rect: to_global * Rect::from_min_size(cell.min, vec2(1.0, cell.height())),
            should_interrupt_composition: false,
        });
    });
}

/// What a key pressed in the cell being typed into closes it with. Enter and
/// Tab are taken, so the line does not see them.
fn closing_key(ui: &Ui) -> Option<Outcome> {
    ui.input_mut(|input| {
        let outcome = if input.key_pressed(Key::Escape) {
            Outcome::Cancel
        } else if input.key_pressed(Key::Enter) {
            Outcome::Commit(Step::Down)
        } else if input.key_pressed(Key::Tab) {
            Outcome::Commit(Step::Right)
        } else {
            return None;
        };
        input.events.retain(|event| {
            !matches!(
                event,
                Event::Key {
                    key: Key::Enter | Key::Tab,
                    ..
                }
            )
        });
        Some(outcome)
    })
}

/// A cell's text beside its address, each stretch in the order it reads.
fn in_bar(
    ui: &mut Ui,
    text: String,
    style: egui::TextStyle,
    color: egui::Color32,
    right_to_left: bool,
) {
    if !odox_core::bidi::needed(&text, right_to_left) {
        ui.label(egui::RichText::new(text).text_style(style).color(color));
        return;
    }
    let job = egui::text::LayoutJob::simple_singleline(text, style.resolve(ui.style()), color);
    ui.label(odox_ui::flow::in_visual_order(ui, &job, &[], right_to_left));
}

/// What the Sheet menu asked for, applied when the grid is next drawn.
#[derive(Clone, Copy)]
enum SheetCommand {
    RowAbove,
    RowBelow,
    ColumnLeft,
    ColumnRight,
    DeleteRows,
    DeleteColumns,
    HideRows,
    ShowRows,
    HideColumns,
    ShowColumns,
    Merge,
    Unmerge,
    FillDown,
    FillRight,
    Sort,
    Comment,
    Format,
}

/// What is asked of one of the workbook's sheets.
#[derive(Clone, Copy)]
enum BookCommand {
    Add,
    Rename,
    Delete,
    Left,
    Right,
}

/// A sheet's new name, as it is typed.
/// What the Comment question was answered with.
enum Said {
    Save(String),
    Delete,
    Cancel,
}

/// A comment being written on a cell, and whether the cell had one.
struct Commenting {
    row: usize,
    column: usize,
    text: String,
    had: bool,
    opened: bool,
}

/// The Sort question's answers so far.
struct Sorting {
    block: Block,
    column: usize,
    descending: bool,
    header: bool,
}

struct Renaming {
    sheet: usize,
    name: String,
    /// Why the name typed so far was not taken.
    problem: Option<String>,
    /// The question was put up this frame and has yet to take the focus.
    opened: bool,
}

/// What the editor asked for when it closed.
#[derive(Clone, Copy)]
enum Outcome {
    Commit(Step),
    Cancel,
}

/// Where the pick goes after a commit.
#[derive(Clone, Copy)]
enum Step {
    Stay,
    Down,
    Right,
}

impl View for SheetView {
    fn open(&mut self, ctx: &egui::Context, bytes: &[u8], path: &Path) -> Result<(), String> {
        let mut document = SheetDocument::read(bytes).map_err(|e| {
            fill(
                t("{file} could not be opened: {reason}"),
                &[
                    (
                        "file",
                        &path.file_name().unwrap_or_default().to_string_lossy(),
                    ),
                    ("reason", &e.to_string()),
                ],
            )
        })?;
        document.this_year = Some(odox_ui::today().0);
        document.now = Some(odox_ui::now());
        let mut parts = vec![&document.document.content];
        if let Some(styles) = &document.document.styles_part {
            parts.push(styles);
        }
        fonts::install(ctx, &parts);

        // The first sheet a person can see, which is not always the first sheet:
        // a workbook may open on a hidden one.
        self.sheet = document
            .sheets()
            .iter()
            .position(|s| s.visible)
            .unwrap_or(0);
        self.document = Some(document);
        self.stale.clear();
        self.pick((0, 0));
        self.metrics = None;
        self.editor = None;
        self.notice = None;
        self.warning = None;
        self.found.clear();
        self.export = Export::default();
        Ok(())
    }

    fn blank(&self, language: &str) -> Vec<u8> {
        odox_core::blank::spreadsheet(language, &fill(t("Sheet{number}"), &[("number", "1")]))
    }

    fn close(&mut self) {
        self.document = None;
        self.metrics = None;
        self.editor = None;
        self.warning = None;
        self.notice = None;
        self.found.clear();
        self.export = Export::default();
    }

    fn is_open(&self) -> bool {
        self.document.is_some()
    }

    fn title(&self) -> Option<String> {
        self.document.as_ref()?.document.meta.title.clone()
    }

    fn document_mut(&mut self) -> Option<&mut Document> {
        Some(&mut self.document.as_mut()?.document)
    }

    fn reindex(&mut self) {
        self.warning = None;
        if let Some(document) = &mut self.document {
            document.reindex();
            // An undo can take away the sheet being looked at.
            if document
                .sheets()
                .get(self.sheet)
                .is_none_or(|sheet| !sheet.visible)
            {
                self.sheet = document
                    .sheets()
                    .iter()
                    .position(|s| s.visible)
                    .unwrap_or(0);
                self.pick((0, 0));
            }
        }
        self.metrics = None;
        self.editor = None;
    }

    fn find(&mut self, query: &str, options: Options) -> usize {
        let matches = self
            .document
            .as_ref()
            .map(|document| matches_in(document, query, options))
            .unwrap_or_default();
        self.found.set(matches);
        self.found.len()
    }

    fn show_match(&mut self, index: usize) {
        let Some(found) = self.found.show(index).cloned() else {
            return;
        };
        if found.scope != self.sheet {
            self.sheet = found.scope;
            self.metrics = None;
            self.editor = None;
        }
        if let [row, column] = found.paragraph[..] {
            self.pick((row, column));
        }
        self.notice = None;
    }

    fn menus(&mut self, ui: &mut Ui, editing: &Editing) {
        let can = !editing.asking && self.editor.is_none() && !self.asking();
        mnemonic::menu(ui, true, t("&Sheet"), |ui| {
            let entries = [
                (t("Insert &row above"), SheetCommand::RowAbove),
                (t("Insert row &below"), SheetCommand::RowBelow),
                (t("&Insert column left"), SheetCommand::ColumnLeft),
                (t("I&nsert column right"), SheetCommand::ColumnRight),
                (t("D&elete row"), SheetCommand::DeleteRows),
                (t("&Delete column"), SheetCommand::DeleteColumns),
            ];
            let shown = [
                (t("Hide rows"), SheetCommand::HideRows),
                (t("&Show hidden rows"), SheetCommand::ShowRows),
                (t("&Hide columns"), SheetCommand::HideColumns),
                (t("Show hidden col&umns"), SheetCommand::ShowColumns),
            ];
            let merged = [
                (t("Mer&ge cells"), SheetCommand::Merge),
                (t("Unmerge cells"), SheetCommand::Unmerge),
            ];
            let fills = [
                (t("Fill do&wn"), SheetCommand::FillDown),
                (t("Fill right"), SheetCommand::FillRight),
                (t("&Format cells…"), SheetCommand::Format),
                (t("S&ort…"), SheetCommand::Sort),
                (t("&Comment…"), SheetCommand::Comment),
            ];
            for group in [&entries[..], &shown[..], &merged[..], &fills[..]] {
                for &(name, command) in group {
                    let keys = match command {
                        SheetCommand::FillDown => Some(ui.ctx().format_shortcut(&FILL_DOWN)),
                        SheetCommand::Format => Some(ui.ctx().format_shortcut(&FORMAT)),
                        _ => None,
                    };
                    if mnemonic::add(ui, can, name, |label| {
                        let button = egui::Button::new(label);
                        match keys {
                            Some(keys) => button.shortcut_text(keys),
                            None => button,
                        }
                    })
                    .clicked()
                    {
                        self.sheet_command = Some(command);
                        ui.close();
                    }
                }
                ui.separator();
            }
            self.book_menu(ui, self.sheet, can, true);
        });
    }

    fn can_replace(&self, _editing: &Editing) -> bool {
        self.document.is_some()
    }

    /// Replace in the cells that hold text. A formula, and a cell holding a
    /// number, a date or a boolean, would be read again as something else or
    /// lose its format, so those are left and counted.
    fn replace(&mut self, with: &str, all: bool, editing: &mut Editing) -> Replaced {
        let matches: Vec<Match> = if all {
            self.found.all().to_vec()
        } else {
            self.found.current_match().cloned().into_iter().collect()
        };
        let Some(document) = &mut self.document else {
            return Replaced::default();
        };
        let mut done = Replaced::default();
        let mut writes = Vec::new();
        let mut at = 0;
        while at < matches.len() {
            let [row, column] = matches[at].paragraph[..] else {
                at += 1;
                continue;
            };
            let scope = matches[at].scope;
            let mut cell_ranges = Vec::new();
            while at < matches.len()
                && matches[at].scope == scope
                && matches[at].paragraph == [row, column]
            {
                cell_ranges.push(matches[at].range.clone());
                at += 1;
            }
            let Some(sheet) = document.sheets().get(scope) else {
                continue;
            };
            let Some(cell) = document.cell(sheet, row, column) else {
                continue;
            };
            if cell.formula().is_some() || !matches!(cell.value(), Value::Text(_)) {
                done.skipped += cell_ranges.len();
                continue;
            }
            let text = replace_ranges(&cell.text(), &cell_ranges, with);
            done.replaced += cell_ranges.len();
            writes.push((scope, row, column, Value::Text(text)));
        }
        if !writes.is_empty() {
            editing.record(&document.document.content);
            let mut changed = Vec::new();
            for (sheet, row, column, value) in &writes {
                if document.set_cell(*sheet, *row, *column, value).is_ok() {
                    changed.push((*sheet, *row, *column));
                }
            }
            let done = recalculate(document, &changed);
            self.recalculated(done);
            self.metrics = None;
        }
        done
    }

    fn central(&mut self, ui: &mut Ui, zoom: &mut Zoom, editing: &mut Editing) {
        if self.document.is_none() {
            return;
        }
        if let Some(command) = self.sheet_command.take() {
            self.change_sheet(command, editing);
        }
        if std::mem::take(&mut self.freeze_asked) {
            self.freeze(editing);
        }
        if let Some((command, sheet)) = self.book_command.take() {
            self.change_book(command, sheet, editing);
        }
        self.warning_question(ui.ctx(), editing);
        self.rename_question(ui.ctx(), editing);
        self.sort_question(ui.ctx(), editing);
        self.comment_question(ui.ctx(), editing);
        self.format_question(ui.ctx(), editing);
        if let Some(document) = &mut self.document {
            self.export.show(ui.ctx(), document, editing);
        }
        let can = !editing.asking && self.editor.is_none() && !self.asking();
        egui::Panel::top("cell").show(ui, |ui| self.cell_bar(ui));
        if can {
            self.sheet_keys(ui);
        }
        egui::Panel::bottom("sheets").show(ui, |ui| self.sheet_tabs(ui, can));
        self.grid(ui, zoom.scale(), editing);
        self.found.drawn();
    }

    fn print(&mut self, path: Option<&Path>) {
        self.export.print(path);
    }

    fn file_menu(&mut self, ui: &mut Ui, path: Option<&Path>) {
        ui.separator();
        self.export.menu(ui, path);
    }

    fn take_notice(&mut self) -> Option<Notice> {
        self.export.take_notice()
    }

    fn view_menu(&mut self, ui: &mut Ui) {
        let Some(document) = &self.document else {
            return;
        };
        let Some(sheet) = document.sheets().get(self.sheet) else {
            return;
        };
        ui.separator();
        let label = if sheet.frozen == odox_core::doc::Frozen::default() {
            t("Freeze &rows and columns")
        } else {
            t("&Unfreeze rows and columns")
        };
        if mnemonic::button(ui, true, label).clicked() {
            self.freeze_asked = true;
            ui.close();
        }
        if mnemonic::button(ui, true, t("&Copy the sheet as tab-separated text")).clicked() {
            ui.ctx().copy_text(as_text(document, sheet));
            ui.close();
        }
    }
}

impl SheetView {
    /// Insert or delete the rows or columns the selection covers, as one step
    /// to undo, and select what was put in; or say what is in the way.
    fn change_sheet(&mut self, command: SheetCommand, editing: &mut Editing) {
        let ((top, left), (bottom, right)) = self.range();
        let (rows, columns) = (bottom - top + 1, right - left + 1);
        let change = match command {
            SheetCommand::RowAbove => Restructure::InsertRows {
                at: top,
                count: rows,
            },
            SheetCommand::RowBelow => Restructure::InsertRows {
                at: bottom + 1,
                count: rows,
            },
            SheetCommand::ColumnLeft => Restructure::InsertColumns {
                at: left,
                count: columns,
            },
            SheetCommand::ColumnRight => Restructure::InsertColumns {
                at: right + 1,
                count: columns,
            },
            SheetCommand::DeleteRows => Restructure::DeleteRows {
                at: top,
                count: rows,
            },
            SheetCommand::DeleteColumns => Restructure::DeleteColumns {
                at: left,
                count: columns,
            },
            SheetCommand::HideRows
            | SheetCommand::ShowRows
            | SheetCommand::HideColumns
            | SheetCommand::ShowColumns => {
                self.change_shown(command, editing);
                return;
            }
            SheetCommand::Merge | SheetCommand::Unmerge => {
                self.change_merged(command, editing);
                return;
            }
            SheetCommand::FillDown | SheetCommand::FillRight => {
                self.fill_selection(matches!(command, SheetCommand::FillDown), editing);
                return;
            }
            SheetCommand::Sort => {
                self.ask_sort();
                return;
            }
            SheetCommand::Comment => {
                self.ask_comment();
                return;
            }
            SheetCommand::Format => {
                self.ask_format();
                return;
            }
        };
        let Some(document) = &mut self.document else {
            return;
        };
        let before = document.document.content.clone();
        if let Err(blocked) = document.restructure(self.sheet, change) {
            self.notice = Some(blocked_notice(&blocked));
            return;
        }
        editing.record_snapshot(before, None);
        let done = recalculate_all(document);
        self.stale.clear();
        self.recalculated(done);
        self.metrics = None;
        self.editor = None;
        let new = match command {
            SheetCommand::RowAbove | SheetCommand::ColumnLeft => {
                Some(((top, left), (bottom, right)))
            }
            SheetCommand::RowBelow => Some(((bottom + 1, left), (bottom + rows, right))),
            SheetCommand::ColumnRight => Some(((top, right + 1), (bottom, right + columns))),
            _ => None,
        };
        match new {
            Some((from, to)) => {
                self.pick(from);
                self.extend(to);
            }
            None => self.pick((top, left)),
        }
    }

    /// Hide the rows or the columns the selection covers, or show the hidden
    /// ones in it and next to it, as one step to undo. What is picked moves
    /// off a row or column that is hidden under it.
    fn change_shown(&mut self, command: SheetCommand, editing: &mut Editing) {
        let ((top, left), (bottom, right)) = self.range();
        let rows = matches!(command, SheetCommand::HideRows | SheetCommand::ShowRows);
        // As far as the grid is drawn.
        let (last_row, last_column) = self
            .metrics
            .as_ref()
            .map_or((bottom, right), |m| (m.rows.len() - 2, m.columns.len() - 2));
        let Some(document) = &mut self.document else {
            return;
        };
        let Some(sheet) = document.sheets().get(self.sheet) else {
            return;
        };
        let show = matches!(command, SheetCommand::ShowRows | SheetCommand::ShowColumns);
        let (from, to) = if rows { (top, bottom) } else { (left, right) };
        let shown = |n: usize| {
            if rows {
                sheet.row_shown(n)
            } else {
                sheet.column_shown(n)
            }
        };
        let lines = if show {
            // Out over the hidden ones on either side, which cannot be picked
            // to be selected.
            let end = if rows { last_row } else { last_column };
            let first = (0..from)
                .rev()
                .take_while(|&n| !shown(n))
                .last()
                .unwrap_or(from);
            let last = (to + 1..=end)
                .take_while(|&n| !shown(n))
                .last()
                .unwrap_or(to);
            if (first..=last).all(shown) {
                return;
            }
            first..=last
        } else {
            from..=to
        };
        let before = document.document.content.clone();
        let done = if rows {
            document.set_rows_shown(self.sheet, lines, show)
        } else {
            document.set_columns_shown(self.sheet, lines, show)
        };
        match done {
            Ok(()) => editing.record_snapshot(before, None),
            Err(refused) => {
                self.notice = Some(notice(&refused));
                return;
            }
        }
        self.metrics = None;
        let Some(sheet) = document.sheets().get(self.sheet) else {
            return;
        };
        let (row, column) = self.selected;
        let picked = (
            shown_near(row, true, last_row + 1, |r| sheet.row_shown(r)).unwrap_or(row),
            shown_near(column, true, last_column + 1, |c| sheet.column_shown(c)).unwrap_or(column),
        );
        if picked != self.selected {
            self.pick(picked);
        }
    }

    /// Merge the selection into its top left cell, or take apart the merge
    /// the picked cell is in, as one step to undo.
    fn change_merged(&mut self, command: SheetCommand, editing: &mut Editing) {
        let ((top, left), (bottom, right)) = self.range();
        let (row, column) = self.selected;
        let Some(document) = &mut self.document else {
            return;
        };
        let Some(sheet) = document.sheets().get(self.sheet) else {
            return;
        };
        let merge = matches!(command, SheetCommand::Merge);
        if merge && (top, left) == (bottom, right) {
            return;
        }
        if !merge && document.merge_at(sheet, row, column).is_none() {
            return;
        }
        let before = document.document.content.clone();
        let done = if merge {
            document.merge(self.sheet, top..=bottom, left..=right)
        } else {
            document.unmerge(self.sheet, row, column)
        };
        match done {
            Ok(()) => editing.record_snapshot(before, None),
            Err(Refused::Structure) => {
                self.notice =
                    Some(t("A merged cell crosses the edge of the selection.").to_owned());
                return;
            }
            Err(refused) => {
                self.notice = Some(notice(&refused));
                return;
            }
        }
        self.metrics = None;
        self.editor = None;
        if merge {
            self.pick((top, left));
        }
    }

    /// Ctrl+Page Down and Ctrl+Tab look at the next sheet a person can see,
    /// Ctrl+Page Up and Ctrl+Shift+Tab the one before, round from the last to
    /// the first and back. Ctrl on a Mac too, where Command+Tab is the
    /// system's.
    fn asking(&self) -> bool {
        self.warning.is_some()
            || self.renaming.is_some()
            || self.sorting.is_some()
            || self.commenting.is_some()
            || self.formatting.is_some()
    }

    fn sheet_keys(&mut self, ui: &Ui) {
        let step = ui.input_mut(|input| {
            let shifted = Modifiers::CTRL | Modifiers::SHIFT;
            if input.consume_key(shifted, Key::Tab)
                || input.consume_key(Modifiers::CTRL, Key::PageUp)
            {
                Some(false)
            } else if input.consume_key(Modifiers::CTRL, Key::Tab)
                || input.consume_key(Modifiers::CTRL, Key::PageDown)
            {
                Some(true)
            } else {
                None
            }
        });
        let (Some(forward), Some(document)) = (step, &self.document) else {
            return;
        };
        let shown: Vec<usize> = document
            .sheets()
            .iter()
            .enumerate()
            .filter(|(_, sheet)| sheet.visible)
            .map(|(index, _)| index)
            .collect();
        let Some(at) = shown.iter().position(|&index| index == self.sheet) else {
            return;
        };
        let to = if forward {
            (at + 1) % shown.len()
        } else {
            (at + shown.len() - 1) % shown.len()
        };
        if shown[to] != self.sheet {
            self.show_sheet(shown[to]);
        }
    }

    /// Look at another sheet, from its first cell.
    fn show_sheet(&mut self, index: usize) {
        self.sheet = index;
        self.pick((0, 0));
        self.metrics = None;
        self.editor = None;
        self.notice = None;
    }

    /// The items that add, rename, delete and move a sheet, for the Sheet
    /// menu, with their letters, and for a tab's own, which is drawn after
    /// the keys are read and so has none.
    fn book_menu(&mut self, ui: &mut Ui, sheet: usize, can: bool, lettered: bool) {
        let Some(document) = &self.document else {
            return;
        };
        let shown: Vec<usize> = document
            .sheets()
            .iter()
            .enumerate()
            .filter(|(_, s)| s.visible)
            .map(|(index, _)| index)
            .collect();
        let entries = [
            (t("&Add a sheet"), BookCommand::Add, true),
            (t("Rename &the sheet…"), BookCommand::Rename, true),
            (t("De&lete the sheet"), BookCommand::Delete, shown.len() > 1),
            (
                t("&Move the sheet left"),
                BookCommand::Left,
                shown.first().is_some_and(|&first| first < sheet),
            ),
            (
                t("Mo&ve the sheet right"),
                BookCommand::Right,
                shown.last().is_some_and(|&last| last > sheet),
            ),
        ];
        for (name, command, possible) in entries {
            let chosen = if lettered {
                mnemonic::button(ui, can && possible, name)
            } else {
                ui.add_enabled(can && possible, egui::Button::new(mnemonic::plain(name)))
            };
            if chosen.clicked() {
                self.book_command = Some((command, sheet));
                ui.close();
            }
        }
    }

    /// Add, delete or move a sheet as one step to undo, or put up the
    /// question that renames one.
    fn change_book(&mut self, command: BookCommand, sheet: usize, editing: &mut Editing) {
        let Some(document) = &mut self.document else {
            return;
        };
        if let BookCommand::Rename = command {
            let name = document
                .sheets()
                .get(sheet)
                .map(|s| s.name.clone())
                .unwrap_or_default();
            self.renaming = Some(Renaming {
                sheet,
                name,
                problem: None,
                opened: true,
            });
            return;
        }
        let before = document.document.content.clone();
        let shown = |document: &SheetDocument, forward: bool| {
            let visible = |&index: &usize| document.sheets()[index].visible;
            if forward {
                (sheet + 1..document.sheets().len()).find(visible)
            } else {
                (0..sheet).rev().find(visible)
            }
        };
        let done = match command {
            BookCommand::Add => {
                let name = fresh_name(document);
                document.add_sheet(sheet, &name)
            }
            BookCommand::Delete => document.delete_sheet(sheet).map(|()| {
                let after = document.sheets().len().saturating_sub(1).min(sheet);
                (0..=after)
                    .rev()
                    .chain(after..document.sheets().len())
                    .find(|&index| document.sheets()[index].visible)
                    .unwrap_or(0)
            }),
            BookCommand::Left | BookCommand::Right => {
                match shown(document, matches!(command, BookCommand::Right)) {
                    Some(to) => document.move_sheet(sheet, to).map(|()| to),
                    None => return,
                }
            }
            BookCommand::Rename => return,
        };
        match done {
            Ok(index) => {
                editing.record_snapshot(before, None);
                self.show_sheet(index);
            }
            Err(blocked) => self.notice = Some(blocked_notice(&blocked)),
        }
    }

    /// A validity rule's warning, asking whether to write what it warned
    /// about anyway, while it is up.
    fn warning_question(&mut self, ctx: &egui::Context, editing: &mut Editing) {
        let Some(warning) = &self.warning else {
            return;
        };
        let mut answer = None;
        egui::Modal::new(egui::Id::unique("validity-warning")).show(ctx, |ui| {
            if !warning.message.title.is_empty() {
                ui.heading(&warning.message.title);
            }
            if warning.message.text.is_empty() {
                ui.label(t("This value is not allowed here."));
            } else {
                ui.label(&warning.message.text);
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button(t("OK")).clicked() {
                    answer = Some(true);
                }
                if ui.button(t("Cancel")).clicked()
                    || ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape))
                {
                    answer = Some(false);
                }
            });
        });
        match answer {
            Some(true) => {
                let Some(warning) = self.warning.take() else {
                    return;
                };
                match warning.then {
                    Pending::Typed(row, column, value) => {
                        self.write(row, column, &value, editing);
                        self.editor = None;
                        self.pick(match warning.step {
                            Step::Stay => (row, column),
                            Step::Down => (row + 1, column),
                            Step::Right => (row, column + 1),
                        });
                    }
                    Pending::Pasted(at, block) => self.put_block(at, &block, editing),
                    Pending::Filled(source, down, count, series) => {
                        self.fill_from(source, down, count, series, false, editing);
                    }
                }
            }
            Some(false) => {
                self.warning = None;
                if let Some(editor) = &mut self.editor {
                    editor.opened = true;
                }
            }
            None => {}
        }
    }

    /// The question that renames a sheet, while it is up.
    fn rename_question(&mut self, ctx: &egui::Context, editing: &mut Editing) {
        let Some(renaming) = &mut self.renaming else {
            return;
        };
        let mut answer = None;
        egui::Modal::new(egui::Id::unique("rename-sheet")).show(ctx, |ui| {
            ui.heading(t("Rename the sheet"));
            let response = ui.add(
                egui::TextEdit::singleline(&mut renaming.name)
                    .id(egui::Id::unique("sheet-name"))
                    .desired_width(260.0),
            );
            if renaming.opened {
                renaming.opened = false;
                response.request_focus();
            }
            if let Some(problem) = &renaming.problem {
                ui.colored_label(ui.visuals().warn_fg_color, problem);
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let entered = response.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
                if ui.button(t("Rename")).clicked() || entered {
                    answer = Some(true);
                }
                if ui.button(t("Cancel")).clicked()
                    || ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape))
                {
                    answer = Some(false);
                }
            });
        });
        match answer {
            Some(true) => {
                let Some(document) = &mut self.document else {
                    return;
                };
                let (before, parts) = (document.document.content.clone(), document.keep_settings());
                match document.rename_sheet(renaming.sheet, renaming.name.trim()) {
                    Ok(()) => {
                        editing.record_step(before, parts, None);
                        self.renaming = None;
                    }
                    Err(blocked) => renaming.problem = Some(blocked_notice(&blocked)),
                }
            }
            Some(false) => self.renaming = None,
            None => {}
        }
    }

    /// Put the Comment question up for the picked cell, with its comment.
    fn ask_comment(&mut self) {
        let Some(document) = &self.document else {
            return;
        };
        let (row, column) = self.selected;
        if let Err(refused) = document.can_edit(self.sheet, row, column) {
            self.notice = Some(notice(&refused));
            return;
        }
        let comment = document
            .sheets()
            .get(self.sheet)
            .and_then(|sheet| document.cell(sheet, row, column))
            .and_then(|cell| cell.comment());
        self.commenting = Some(Commenting {
            row,
            column,
            had: comment.is_some(),
            text: comment.map(|c| c.text).unwrap_or_default(),
            opened: true,
        });
    }

    /// The Comment question: the comment's text, to save or to delete.
    fn comment_question(&mut self, ctx: &egui::Context, editing: &mut Editing) {
        let Some(commenting) = &mut self.commenting else {
            return;
        };
        let mut answer = None;
        egui::Modal::new(egui::Id::unique("comment")).show(ctx, |ui| {
            ui.heading(fill(
                t("Comment on {cell}"),
                &[("cell", &address(commenting.row, commenting.column))],
            ));
            let response = ui.add(
                egui::TextEdit::multiline(&mut commenting.text)
                    .id(egui::Id::unique("comment-text"))
                    .desired_rows(4)
                    .desired_width(320.0),
            );
            if std::mem::take(&mut commenting.opened) {
                response.request_focus();
            }
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                let written = !commenting.text.trim().is_empty();
                if ui
                    .add_enabled(written, egui::Button::new(t("Save")))
                    .clicked()
                {
                    answer = Some(Said::Save(commenting.text.trim_end().to_owned()));
                }
                if commenting.had && ui.button(t("Delete")).clicked() {
                    answer = Some(Said::Delete);
                }
                if ui.button(t("Cancel")).clicked()
                    || ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape))
                {
                    answer = Some(Said::Cancel);
                }
            });
        });
        let Some(answer) = answer else {
            return;
        };
        let Some(Commenting { row, column, .. }) = self.commenting.take() else {
            return;
        };
        let text = match answer {
            Said::Save(text) => Some(text),
            Said::Delete => None,
            Said::Cancel => return,
        };
        let Some(document) = &mut self.document else {
            return;
        };
        let before = document.document.content.clone();
        let date = odox_ui::comments::now();
        match document.set_comment(
            self.sheet,
            row,
            column,
            text.as_deref(),
            odox_ui::comments::author().as_deref(),
            &date,
        ) {
            Ok(()) => editing.record_snapshot(before, None),
            Err(refused) => {
                document.document.content = before;
                document.reindex();
                self.notice = Some(notice(&refused));
            }
        }
    }

    fn ask_format(&mut self) {
        let Some(document) = &self.document else {
            return;
        };
        let ((top, left), (bottom, right)) = self.range();
        let block = Block {
            top,
            left,
            bottom,
            right,
        };
        self.formatting = Formatting::of(document, self.sheet, block, self.selected);
    }

    fn format_question(&mut self, ctx: &egui::Context, editing: &mut Editing) {
        let Some(formatting) = &mut self.formatting else {
            return;
        };
        match formatting.show(ctx) {
            Some(true) => {
                let format = formatting.changes();
                let block = formatting.block;
                self.formatting = None;
                self.format(block, &format, editing);
            }
            Some(false) => self.formatting = None,
            None => {}
        }
    }

    fn mark_keys(&mut self, ui: &Ui, editing: &mut Editing) {
        let pressed = |key| {
            ui.input_mut(|input| {
                input.consume_shortcut(&egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, key))
            })
        };
        let key = [Key::B, Key::I, Key::U]
            .into_iter()
            .find(|&key| pressed(key));
        let (Some(key), Some(document)) = (key, &self.document) else {
            return;
        };
        let Some(sheet) = document.sheets().get(self.sheet) else {
            return;
        };
        let (row, column) = self.selected;
        let cell = document.cell(sheet, row, column);
        let text = document
            .cell_style(sheet, cell.as_ref(), column)
            .text
            .clone();
        let mut format = odox_core::doc::CellFormat::default();
        match key {
            Key::B => format.bold = Some(text.bold != Some(true)),
            Key::I => format.italic = Some(text.italic != Some(true)),
            _ => format.underline = Some(text.underline != Some(true)),
        }
        let ((top, left), (bottom, right)) = self.range();
        let block = Block {
            top,
            left,
            bottom,
            right,
        };
        self.format(block, &format, editing);
    }

    fn format(&mut self, block: Block, format: &odox_core::doc::CellFormat, editing: &mut Editing) {
        let Some(document) = &mut self.document else {
            return;
        };
        if *format == odox_core::doc::CellFormat::default() {
            return;
        }
        let before = document.document.content.clone();
        match document.format_cells(self.sheet, block, format) {
            Ok(()) => {
                editing.record_snapshot(before, None);
                self.summary = None;
            }
            Err(refused) => {
                document.document.content = before;
                document.reindex();
                self.notice = Some(notice(&refused));
            }
        }
    }

    /// Put the Sort question up for the selection, or for the block of filled
    /// cells around the picked cell when it is the whole selection, by the
    /// picked cell's column.
    fn ask_sort(&mut self) {
        let Some(document) = &self.document else {
            return;
        };
        let ((top, left), (bottom, right)) = self.range();
        let block = if (top, left) == (bottom, right) {
            document.region(self.sheet, top, left)
        } else {
            Block {
                top,
                left,
                bottom,
                right,
            }
        };
        if block.bottom == block.top {
            self.notice = Some(t("There is only one row here to sort.").to_owned());
            return;
        }
        self.sorting = Some(Sorting {
            block,
            column: self.selected.1.clamp(block.left, block.right),
            descending: false,
            header: document.has_header(self.sheet, block),
        });
    }

    /// The Sort question: which column, which way, and whether the first row
    /// is a header. Sorted, the block is selected.
    fn sort_question(&mut self, ctx: &egui::Context, editing: &mut Editing) {
        let (Some(sorting), Some(document)) = (&mut self.sorting, &self.document) else {
            return;
        };
        let Some(sheet) = document.sheets().get(self.sheet) else {
            return;
        };
        let headings: Vec<(usize, String)> = (sorting.block.left..=sorting.block.right)
            .map(|column| {
                let text = document
                    .cell(sheet, sorting.block.top, column)
                    .map(|cell| cell.text())
                    .unwrap_or_default();
                (column, text)
            })
            .collect();
        let name = |column: usize, header: bool| {
            let heading = headings
                .iter()
                .find(|(c, _)| *c == column)
                .map(|(_, text)| text.as_str())
                .filter(|text| header && !text.is_empty());
            match heading {
                Some(heading) => format!("{} \u{2014} {heading}", column_name(column)),
                None => fill(t("Column {name}"), &[("name", &column_name(column))]),
            }
        };
        let mut answer = None;
        egui::Modal::new(egui::Id::unique("sort")).show(ctx, |ui| {
            ui.heading(t("Sort"));
            ui.add_space(6.0);
            let header = sorting.header;
            egui::Grid::new(egui::Id::unique("sort-grid")).show(ui, |ui| {
                ui.label(t("Sort by"));
                egui::ComboBox::from_id_salt("sort-column")
                    .selected_text(name(sorting.column, header))
                    .show_ui(ui, |ui| {
                        for column in sorting.block.left..=sorting.block.right {
                            ui.selectable_value(&mut sorting.column, column, name(column, header));
                        }
                    });
                ui.end_row();
                ui.label("");
                ui.horizontal(|ui| {
                    ui.radio_value(&mut sorting.descending, false, t("Ascending"));
                    ui.radio_value(&mut sorting.descending, true, t("Descending"));
                });
                ui.end_row();
            });
            ui.checkbox(&mut sorting.header, t("The first row is a header"));
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                if ui.button(t("Sort")).clicked()
                    || ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Enter))
                {
                    answer = Some(true);
                }
                if ui.button(t("Cancel")).clicked()
                    || ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, Key::Escape))
                {
                    answer = Some(false);
                }
            });
        });
        match answer {
            Some(true) => {
                if let Some(sorting) = self.sorting.take() {
                    self.sort(&sorting, editing);
                }
            }
            Some(false) => self.sorting = None,
            None => {}
        }
    }

    /// Sort a block as one step to undo, work out again what reads it, and
    /// select it.
    fn sort(&mut self, sorting: &Sorting, editing: &mut Editing) {
        let Some(document) = &mut self.document else {
            return;
        };
        let before = document.document.content.clone();
        let sorted = document.sort(
            self.sheet,
            sorting.block,
            sorting.column,
            sorting.descending,
            sorting.header,
        );
        match sorted {
            Ok(written) => {
                if !written.is_empty() {
                    editing.record_snapshot(before, None);
                    let done = recalculate(document, &written);
                    self.recalculated(done);
                }
                self.metrics = None;
                self.pick((sorting.block.top, sorting.block.left));
                self.extend((sorting.block.bottom, sorting.block.right));
            }
            Err(refused) => {
                document.document.content = before;
                document.reindex();
                self.notice = Some(notice(&refused));
            }
        }
    }

    /// Freeze the rows above and the columns left of the picked cell, or,
    /// with any frozen, unfreeze them, as one step to undo.
    fn freeze(&mut self, editing: &mut Editing) {
        let Some(document) = &mut self.document else {
            return;
        };
        let Some(sheet) = document.sheets().get(self.sheet) else {
            return;
        };
        let frozen = if sheet.frozen == odox_core::doc::Frozen::default() {
            odox_core::doc::Frozen {
                rows: self.selected.0,
                columns: self.selected.1,
            }
        } else {
            odox_core::doc::Frozen::default()
        };
        let (before, parts) = (document.document.content.clone(), document.keep_settings());
        match document.set_frozen(self.sheet, frozen) {
            Ok(()) => editing.record_step(before, parts, None),
            Err(refused) => self.notice = Some(notice(&refused)),
        }
        self.scroll = Scroll::Picked;
    }

    /// Select one cell, which is then the whole selection.
    fn pick(&mut self, cell: (usize, usize)) {
        self.selected = cell;
        self.anchor = cell;
        self.scroll = Scroll::Picked;
        self.notice = None;
    }

    /// Stretch the selection from where it began to a cell.
    fn extend(&mut self, cell: (usize, usize)) {
        self.selected = cell;
        self.scroll = Scroll::Picked;
        self.notice = None;
    }

    /// The selected cells as the first and last row and the first and last
    /// column, each counted in.
    fn range(&self) -> Range {
        let ((a_row, a_column), (row, column)) = (self.anchor, self.selected);
        (
            (a_row.min(row), a_column.min(column)),
            (a_row.max(row), a_column.max(column)),
        )
    }

    /// The bar above the grid: which cell is picked, and what is in it.
    fn cell_bar(&mut self, ui: &mut Ui) {
        let Some(document) = &self.document else {
            return;
        };
        let Some(sheet) = document.sheets().get(self.sheet) else {
            return;
        };
        let (row, column) = self.selected;
        let cell = document.cell(sheet, row, column);

        let (first, last) = self.range();
        let label = if first == last {
            address(row, column)
        } else {
            format!("{}:{}", address(first.0, first.1), address(last.0, last.1))
        };
        ui.horizontal(|ui| {
            ui.monospace(label);
            ui.separator();
            let text = cell
                .as_ref()
                .map(odox_core::doc::Cell::text)
                .unwrap_or_default();
            let right_to_left = document
                .cell_style(sheet, cell.as_ref(), column)
                .paragraph
                .right_to_left
                == Some(true);
            let ink = ui.visuals().text_color();
            // A formula is what the cell says; the text is what it shows, and
            // both are worth seeing at once. A cell with no formula shows only
            // the text, which is all it has.
            let written = cell
                .as_ref()
                .and_then(|cell| cell.element.attr(&odox_core::Ns::Table, "formula"));
            if let Some(written) = written {
                let typed = formula::to_typed(written);
                in_bar(ui, typed, egui::TextStyle::Monospace, ink, right_to_left);
                let weak = ui.visuals().weak_text_color();
                in_bar(ui, text, egui::TextStyle::Body, weak, right_to_left);
            } else {
                in_bar(ui, text, egui::TextStyle::Body, ink, right_to_left);
            }
            if first != last {
                let range = (first, last);
                let summary = match self.summary {
                    Some((sheet, counted, summary))
                        if sheet == self.sheet && counted == range && self.metrics.is_some() =>
                    {
                        summary
                    }
                    _ => {
                        let summary = summarize(document, sheet, range);
                        self.summary = Some((self.sheet, range, summary));
                        summary
                    }
                };
                ui.separator();
                if summary.numbers > 0 {
                    #[allow(clippy::cast_precision_loss)]
                    let average = summary.sum / summary.numbers as f64;
                    ui.label(fill(t("Sum: {sum}"), &[("sum", &shown(summary.sum))]));
                    ui.label(fill(
                        t("Average: {average}"),
                        &[("average", &shown(average))],
                    ));
                }
                ui.label(fill(
                    t("Count: {count}"),
                    &[("count", &summary.filled.to_string())],
                ));
            }
            if let Some(notice) = &self.notice {
                ui.separator();
                ui.colored_label(ui.visuals().warn_fg_color, notice);
            }
        });
    }

    /// The tabs along the bottom, one per sheet a person can see.
    fn sheet_tabs(&mut self, ui: &mut Ui, can: bool) {
        let Some(document) = &self.document else {
            return;
        };
        let names: Vec<(usize, String)> = document
            .sheets()
            .iter()
            .enumerate()
            .filter(|(_, sheet)| sheet.visible)
            .map(|(index, sheet)| (index, sheet.name.clone()))
            .collect();
        // `auto_shrink` vertically, or the scroll area claims every point the
        // panel could give it and leaves a dead band between the grid and the
        // tabs. It scrolls sideways because a workbook may have more sheets than
        // fit; it never scrolls down.
        egui::ScrollArea::horizontal()
            .auto_shrink([false, true])
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    for (index, name) in names {
                        let picked = index == self.sheet;
                        let response = ui.selectable_label(picked, name);
                        if response.clicked() {
                            self.show_sheet(index);
                        }
                        if response.double_clicked() && can {
                            self.book_command = Some((BookCommand::Rename, index));
                        }
                        response.context_menu(|ui| self.book_menu(ui, index, can, false));
                    }
                });
            });
    }

    /// The grid, painting the cells the window covers and no others.
    #[allow(clippy::too_many_lines)]
    fn grid(&mut self, ui: &mut Ui, zoom: f32, editing: &mut Editing) {
        let was_editing = self.editor.is_some();
        let Some(document) = &self.document else {
            return;
        };
        let Some(sheet) = document.sheets().get(self.sheet) else {
            return;
        };

        if self.metrics.is_none() || self.measured != (self.sheet, zoom) {
            self.metrics = Some(Metrics::of(document, sheet, zoom));
            self.measured = (self.sheet, zoom);
        }
        let Some(metrics) = &self.metrics else { return };

        let header_height = 18.0 * zoom;
        let header_width = 46.0 * zoom;
        // The grid is a page and carries the document's own colours; the headers
        // around it are chrome and follow the desktop. `format::Palette` says why.
        let palette = format::Palette::for_theme(ui.visuals().dark_mode);
        let faint = palette.ink.gamma_multiply(0.18);
        let header_fill = ui.visuals().faint_bg_color;
        let header_text = ui.visuals().text_color();
        let paint = Paint {
            document,
            sheet,
            metrics,
            palette,
            zoom,
            sheet_index: self.sheet,
            stale: &self.stale,
            highlights: self.found.highlights(self.sheet),
        };
        // No more frozen than the grid has.
        let frozen = (
            sheet.frozen.rows.min(metrics.rows.len() - 1),
            sheet.frozen.columns.min(metrics.columns.len() - 1),
        );
        // How much of the grid the frozen rows and columns take.
        let band = vec2(metrics.column(frozen.1).0, metrics.row(frozen.0).0);
        let mut pointed = None;
        let scroll = std::mem::take(&mut self.scroll);
        let (range_start, range_end) = self.range();
        let selected = self.selected;
        let editor = &mut self.editor;
        let mut outcome = None;
        let mut picked = None;
        let mut page_rows = self.page_rows;
        let resizing = self.resizing;
        let mut edge = None;
        let mut filled = None;

        egui::ScrollArea::both()
            .auto_shrink([false, false])
            .show_viewport(ui, |ui, viewport| {
                let (width, height) = metrics.size();
                let (area, response) = ui.allocate_exact_size(
                    vec2(width + header_width, height + header_height),
                    Sense::click_and_drag(),
                );
                let origin = area.min + vec2(header_width, header_height);
                // Where the frozen rows and columns stay: at the edge of what
                // is in view, under the headers.
                let pinned = area.min + viewport.min.to_vec2() + vec2(header_width, header_height);
                let place = Place {
                    origin,
                    pinned,
                    frozen,
                };
                let painter = ui.painter().clone();
                painter.rect_filled(Rect::from_min_max(origin, area.max), 0.0, palette.paper);

                // The rows and columns that scroll, from the first one the
                // frozen ones leave in view.
                let rows =
                    metrics.rows_between(viewport.min.y + band.y, viewport.max.y - header_height);
                let rows = rows.start.max(frozen.0)..rows.end.max(frozen.0);
                let columns =
                    metrics.columns_between(viewport.min.x + band.x, viewport.max.x - header_width);
                let columns = columns.start.max(frozen.1)..columns.end.max(frozen.1);
                // The last row is seldom all in view, and a page keeps one row of
                // the one before it in sight.
                page_rows = rows.len().saturating_sub(2);

                let visible = ui.clip_rect();
                let body = Rect::from_min_max(pinned + band, visible.max);
                // Four panes, each drawn inside its own edges so that what
                // scrolls under the frozen rows and columns is not seen: the
                // part that scrolls both ways, the frozen rows above it, the
                // frozen columns beside it, and the corner where they meet.
                let panes = [
                    (rows.clone(), columns.clone(), body),
                    (
                        0..frozen.0,
                        columns.clone(),
                        Rect::from_min_max(
                            pos2(body.min.x, pinned.y),
                            pos2(body.max.x, body.min.y),
                        ),
                    ),
                    (
                        rows.clone(),
                        0..frozen.1,
                        Rect::from_min_max(
                            pos2(pinned.x, body.min.y),
                            pos2(body.min.x, body.max.y),
                        ),
                    ),
                    (
                        0..frozen.0,
                        0..frozen.1,
                        Rect::from_min_max(pinned, body.min),
                    ),
                ];
                let pane_of = |row: usize, column: usize| {
                    panes[usize::from(row < frozen.0) + 2 * usize::from(column < frozen.1)].2
                };
                for (rows, columns, clip) in &panes {
                    if rows.is_empty() || columns.is_empty() {
                        continue;
                    }
                    let painter = painter.with_clip_rect(clip.intersect(visible));
                    painter.rect_filled(*clip, 0.0, palette.paper);
                    paint.lines(&painter, place, rows, columns, faint);
                    for row in rows.clone() {
                        for column in columns.clone() {
                            paint.cell(ui, &painter, place, row, column);
                        }
                    }
                    // The selected range, tinted over the cells of it in this
                    // pane.
                    let top = range_start.0.max(rows.start);
                    let bottom = range_end.0.min(rows.end - 1);
                    let left = range_start.1.max(columns.start);
                    let right = range_end.1.min(columns.end - 1);
                    if range_start != range_end && top <= bottom && left <= right {
                        painter.rect_filled(
                            Rect::from_min_max(
                                place.at(metrics, top, left),
                                place.at(metrics, bottom, right)
                                    + vec2(metrics.column(right).1, metrics.row(bottom).1),
                            ),
                            0.0,
                            ui.visuals().selection.bg_fill.gamma_multiply(0.35),
                        );
                    }
                }

                drawings(
                    ui,
                    document,
                    &mut self.pictures,
                    &Sheets {
                        index: self.sheet,
                        sheet,
                        metrics,
                        place,
                        zoom,
                        palette,
                    },
                    |row, column| pane_of(row, column).intersect(visible),
                );

                // The picked cell, over everything in it.
                let (row, column) = selected;
                let at = place.at(metrics, row, column);
                let (down, across) = metrics.extent(row, column);
                let size = vec2(
                    across.map(|c| metrics.column(c).1).sum(),
                    down.map(|r| metrics.row(r).1).sum(),
                );
                if scroll == Scroll::Start {
                    ui.scroll_to_rect(Rect::from_min_size(area.min, vec2(1.0, 1.0)), None);
                } else if scroll == Scroll::Picked {
                    // Out from under the headers and the frozen rows and
                    // columns, which cover the grid's edge; a frozen row or
                    // column is in view already and is not scrolled to.
                    let min = pos2(
                        if column < frozen.1 {
                            at.x
                        } else {
                            at.x - header_width - band.x
                        },
                        if row < frozen.0 {
                            at.y
                        } else {
                            at.y - header_height - band.y
                        },
                    );
                    ui.scroll_to_rect(Rect::from_min_max(min, at + size), None);
                }
                picked = Some(Rect::from_min_size(at, size));
                painter
                    .with_clip_rect(pane_of(row, column).intersect(visible))
                    .rect_stroke(
                        Rect::from_min_size(at, size),
                        0.0,
                        Stroke::new(2.0, ui.visuals().selection.stroke.color),
                        StrokeKind::Inside,
                    );

                let shown = |range: std::ops::Range<usize>, size: &dyn Fn(usize) -> f32| {
                    range.filter(|&n| size(n) > 0.0).collect::<Vec<_>>()
                };
                let told = access::Told {
                    document,
                    sheet,
                    rows: shown(0..frozen.0, &|r| metrics.row(r).1)
                        .into_iter()
                        .chain(shown(rows.clone(), &|r| metrics.row(r).1))
                        .collect(),
                    columns: shown(0..frozen.1, &|c| metrics.column(c).1)
                        .into_iter()
                        .chain(shown(columns.clone(), &|c| metrics.column(c).1))
                        .collect(),
                    extent: (metrics.rows.len() - 1, metrics.columns.len() - 1),
                    picked: selected,
                    range: (range_start, range_end),
                };
                access::tell(ui, &told, |row, column| {
                    let (down, across) = metrics.extent(row, column);
                    Rect::from_min_size(
                        place.at(metrics, row, column),
                        vec2(
                            across.map(|c| metrics.column(c).1).sum(),
                            down.map(|r| metrics.row(r).1).sum(),
                        ),
                    )
                });

                // The cell being typed into, as a text box where the cell is.
                if let Some(editor) = editor.as_mut() {
                    let in_view = (editor.row < frozen.0 || rows.contains(&editor.row))
                        && (editor.column < frozen.1 || columns.contains(&editor.column));
                    if in_view {
                        let at = place.at(metrics, editor.row, editor.column);
                        let (_, row_height) = metrics.row(editor.row);
                        let (_, column_width) = metrics.column(editor.column);
                        // Wide enough to type in, whatever the column is.
                        let rect = Rect::from_min_size(
                            at,
                            vec2(column_width.max(120.0 * zoom), row_height),
                        );
                        let cell = document.cell(sheet, editor.row, editor.column);
                        let style = document.cell_style(sheet, cell.as_ref(), editor.column);
                        let format = format::text_format(&style.text, DEFAULT_SIZE, zoom, palette);
                        let unblocked = ui.memory(|memory| memory.top_modal_layer().is_none());
                        let opened = editor.opened && unblocked;
                        let keyed = if opened {
                            editor.opened = false;
                            editor.line.focus();
                            let composed = std::mem::take(&mut editor.composed);
                            if !composed.is_empty() {
                                ui.input_mut(|input| {
                                    input.events.splice(0..0, composed);
                                });
                                // egui stops the input method in a pass that
                                // gives a widget the keyboard. In the pass run
                                // again in its place the line has it already.
                                ui.ctx()
                                    .request_discard("a composed letter opened the cell");
                            }
                            None
                        } else if unblocked && !editor.line.is_composing() {
                            closing_key(ui)
                        } else {
                            None
                        };
                        let shown = editor.line.show(
                            ui,
                            rect,
                            &line_edit::Style {
                                format,
                                background: palette.paper,
                                margin: 3.0 * zoom,
                                right_to_left: style.paragraph.right_to_left == Some(true),
                            },
                        );
                        if let Some((range, word)) =
                            spell_cell(ui, &shown, &editor.line, &style.text.languages, zoom)
                        {
                            editor.line.replace(range, &word);
                        }
                        // What a screen reader calls the box: the cell.
                        ui.ctx().accesskit_node_builder(shown.response.id, |node| {
                            node.set_role(egui::accesskit::Role::TextInput);
                            node.set_label(address(editor.row, editor.column));
                        });
                        if keyed.is_some() {
                            outcome = keyed;
                        } else if !opened && unblocked && !editor.line.has_focus(ui) {
                            outcome = Some(Outcome::Commit(Step::Stay));
                        }
                    } else {
                        // Scrolled out of sight, which takes the focus with
                        // it: what was typed is kept rather than lost.
                        outcome = Some(Outcome::Commit(Step::Stay));
                    }
                }

                // The headers last and at the edge of what is visible, so that they
                // stay where a person is looking while the grid scrolls under them;
                // a frozen row's or column's stays with it.
                let header_font = FontId::proportional(11.0 * zoom);
                let top = pinned.y - header_height;
                let left = pinned.x - header_width;
                let header = |rect: Rect, clip: Rect, label: String| {
                    let painter = painter.with_clip_rect(clip.intersect(visible));
                    painter.rect_filled(rect, 0.0, header_fill);
                    painter.rect_stroke(rect, 0.0, Stroke::new(1.0, faint), StrokeKind::Inside);
                    painter.text(
                        rect.center(),
                        egui::Align2::CENTER_CENTER,
                        label,
                        header_font.clone(),
                        header_text,
                    );
                };
                // A hidden row or column has no header, and a stroke where
                // it would be, over the headers beside it, says that something
                // is hidden there.
                let mut hidden = Vec::new();
                for column in (0..frozen.1).chain(columns.clone()) {
                    let x = place.x(metrics, column);
                    let clip = if column < frozen.1 {
                        Rect::from_min_max(pos2(pinned.x, top), pos2(body.min.x, pinned.y))
                    } else {
                        Rect::from_min_max(pos2(body.min.x, top), pos2(body.max.x, pinned.y))
                    };
                    let width = metrics.column(column).1;
                    if width <= 0.0 {
                        hidden.push((clip, [pos2(x, top), pos2(x, pinned.y)]));
                        continue;
                    }
                    let rect = Rect::from_min_size(pos2(x, top), vec2(width, header_height));
                    header(rect, clip, column_name(column));
                }
                for row in (0..frozen.0).chain(rows.clone()) {
                    let y = place.y(metrics, row);
                    let clip = if row < frozen.0 {
                        Rect::from_min_max(pos2(left, pinned.y), pos2(pinned.x, body.min.y))
                    } else {
                        Rect::from_min_max(pos2(left, body.min.y), pos2(pinned.x, body.max.y))
                    };
                    let height = metrics.row(row).1;
                    if height <= 0.0 {
                        hidden.push((clip, [pos2(left, y), pos2(pinned.x, y)]));
                        continue;
                    }
                    let rect = Rect::from_min_size(pos2(left, y), vec2(header_width, height));
                    header(rect, clip, (row + 1).to_string());
                }
                let stroke = Stroke::new(2.0 * zoom, header_text.gamma_multiply(0.6));
                for (clip, ends) in hidden {
                    painter
                        .with_clip_rect(clip.intersect(visible))
                        .line_segment(ends, stroke);
                }
                // The square where the two headers meet, which would otherwise show
                // the grid scrolling behind them.
                painter.rect_filled(
                    Rect::from_min_size(pos2(left, top), vec2(header_width, header_height)),
                    0.0,
                    header_fill,
                );
                // Where the frozen rows and columns end.
                let line = Stroke::new(1.5, palette.ink.gamma_multiply(0.5));
                if frozen.0 > 0 {
                    painter.hline(pinned.x..=body.max.x, body.min.y, line);
                }
                if frozen.1 > 0 {
                    painter.vline(body.min.x, pinned.y..=body.max.y, line);
                }

                // The edge of a column's or a row's header is dragged to
                // resize it, and a column's is double-clicked to fit its text.
                // One that has scrolled under the frozen ones is not there to
                // take hold of.
                for column in (0..frozen.1).chain(columns.clone()) {
                    let x = place.x(metrics, column) + metrics.column(column).1;
                    let width = metrics.column(column).1;
                    if (column >= frozen.1 && x < body.min.x) || width <= 0.0 {
                        continue;
                    }
                    let rect = Rect::from_min_size(pos2(x - 3.0, top), vec2(6.0, header_height));
                    let response = ui
                        .interact(
                            rect,
                            ui.scope_id().with(("column-edge", column)),
                            Sense::click_and_drag(),
                        )
                        .on_hover_cursor(egui::CursorIcon::ResizeColumn);
                    let fit = response
                        .double_clicked()
                        .then(|| widest(ui, document, sheet, column, zoom, palette));
                    if let Some(Some(size)) = fit {
                        edge = Some(Edge::Released(Resize {
                            column: true,
                            index: column,
                            size,
                        }));
                    } else if let Some(change) =
                        dragged(&response, resizing, true, column, width / zoom, zoom)
                    {
                        edge = Some(change);
                    }
                }
                for row in (0..frozen.0).chain(rows.clone()) {
                    let y = place.y(metrics, row) + metrics.row(row).1;
                    let height = metrics.row(row).1;
                    if (row >= frozen.0 && y < body.min.y) || height <= 0.0 {
                        continue;
                    }
                    let rect = Rect::from_min_size(pos2(left, y - 3.0), vec2(header_width, 6.0));
                    let response = ui
                        .interact(rect, ui.scope_id().with(("row-edge", row)), Sense::drag())
                        .on_hover_cursor(egui::CursorIcon::ResizeRow);
                    if let Some(change) =
                        dragged(&response, resizing, false, row, height / zoom, zoom)
                    {
                        edge = Some(change);
                    }
                }

                // A press picks the cell under it, or with Shift stretches the
                // selection to it, and a drag goes on stretching it. The cell
                // is the one under where the button went down: a frame can
                // see the press and the pointer's travel together.
                let cell_at = |at: egui::Pos2| {
                    (at.x > pinned.x && at.y > pinned.y).then(|| {
                        (
                            if at.y < body.min.y {
                                metrics.row_at(at.y - pinned.y)
                            } else {
                                metrics.row_at(at.y - origin.y)
                            },
                            if at.x < body.min.x {
                                metrics.column_at(at.x - pinned.x)
                            } else {
                                metrics.column_at(at.x - origin.x)
                            },
                        )
                    })
                };
                let (pressed, press_origin, shift) = ui.input(|input| {
                    (
                        input.pointer.primary_pressed(),
                        input.pointer.press_origin(),
                        input.modifiers.shift,
                    )
                });
                let at = response.interact_pointer_pos();
                if response.is_pointer_button_down_on()
                    && pressed
                    && let Some(cell) = press_origin.and_then(cell_at)
                {
                    pointed = Some((cell, shift));
                } else if response.clicked()
                    && let Some(cell) = at.and_then(cell_at)
                {
                    pointed = Some((cell, shift));
                } else if response.dragged()
                    && let Some(cell) = at.and_then(cell_at)
                {
                    pointed = Some((cell, true));
                }

                // The fill handle at the selection's far corner: dragged down
                // or right, it shows how far the selection will be filled, and
                // let go, fills it.
                let (last_row, last_column) = range_end;
                let corner = place.at(metrics, last_row, last_column)
                    + vec2(metrics.column(last_column).1, metrics.row(last_row).1);
                let clip = pane_of(last_row, last_column).intersect(visible);
                if clip.contains(corner - vec2(1.0, 1.0)) {
                    let handle = Rect::from_center_size(corner, vec2(7.0, 7.0));
                    let colour = ui.visuals().selection.stroke.color;
                    painter.rect_filled(handle, 0.0, colour);
                    let grip = ui
                        .interact(
                            handle.expand(3.0),
                            ui.scope_id().with("fill-handle"),
                            Sense::drag(),
                        )
                        .on_hover_cursor(egui::CursorIcon::Crosshair);
                    let reach =
                        grip.interact_pointer_pos()
                            .and_then(cell_at)
                            .and_then(|(row, column)| {
                                let below = row.saturating_sub(last_row);
                                let beside = column.saturating_sub(last_column);
                                if below >= beside && below > 0 {
                                    Some((true, below))
                                } else if beside > 0 {
                                    Some((false, beside))
                                } else {
                                    None
                                }
                            });
                    if let Some((down, count)) =
                        reach.filter(|_| grip.dragged() || grip.drag_stopped())
                    {
                        let (to_row, to_column) = if down {
                            (last_row + count, last_column)
                        } else {
                            (last_row, last_column + count)
                        };
                        painter.with_clip_rect(visible).rect_stroke(
                            Rect::from_min_max(
                                place.at(metrics, range_start.0, range_start.1),
                                place.at(metrics, to_row, to_column)
                                    + vec2(metrics.column(to_column).1, metrics.row(to_row).1),
                            ),
                            0.0,
                            Stroke::new(1.5, colour),
                            StrokeKind::Inside,
                        );
                        if grip.drag_stopped() {
                            filled = Some((down, count));
                        }
                    }
                }

                // A comment beside its cell: the one under the pointer, or
                // else the picked cell's, while no cell is being typed in.
                let hovered = ui
                    .input(|input| input.pointer.hover_pos())
                    .filter(|at| visible.contains(*at))
                    .and_then(cell_at);
                let commented = |(row, column): (usize, usize)| {
                    document
                        .cell(sheet, row, column)
                        .and_then(|cell| cell.comment())
                        .map(|comment| ((row, column), comment))
                };
                let shown = hovered.and_then(commented).or_else(|| commented(selected));
                if editor.is_none()
                    && let Some(((row, column), comment)) = shown
                {
                    let corner =
                        place.at(metrics, row, column) + vec2(metrics.column(column).1 + 4.0, 0.0);
                    egui::Area::new(egui::Id::unique("cell-comment"))
                        .order(egui::Order::Tooltip)
                        .fixed_pos(corner)
                        .interactable(false)
                        .show(ui.ctx(), |ui| {
                            egui::Frame::popup(ui.style()).show(ui, |ui| {
                                ui.set_max_width(260.0);
                                let said = match (&comment.author, &comment.date) {
                                    (Some(author), Some(date)) => Some(format!(
                                        "{author}, {}",
                                        date.get(..10).unwrap_or(date)
                                    )),
                                    (Some(author), None) => Some(author.clone()),
                                    (None, Some(date)) => {
                                        Some(date.get(..10).unwrap_or(date).to_owned())
                                    }
                                    (None, None) => None,
                                };
                                if let Some(said) = said {
                                    ui.weak(said);
                                }
                                ui.label(&comment.text);
                            });
                        });
                }
            });

        self.page_rows = page_rows;
        if let Some((down, count)) = filled {
            let ((top, left), (bottom, right)) = (range_start, range_end);
            let source = Block {
                top,
                left,
                bottom,
                right,
            };
            if self.fill_from(source, down, count, true, true, editing) {
                let end = if down {
                    (bottom + count, right)
                } else {
                    (bottom, right + count)
                };
                self.extend(end);
            }
        }
        match edge {
            Some(Edge::Dragging(resize)) => {
                if let Some(metrics) = &mut self.metrics {
                    if resize.column {
                        metrics.set_column(resize.index, resize.size * zoom);
                    } else {
                        metrics.set_row(resize.index, resize.size * zoom);
                    }
                }
                self.resizing = Some(resize);
            }
            Some(Edge::Released(resize)) => {
                self.resizing = None;
                self.resize(resize, editing);
            }
            None => {}
        }
        let Some(document) = &self.document else {
            return;
        };
        let Some(sheet) = document.sheets().get(self.sheet) else {
            return;
        };
        let used = (sheet.used_rows, sheet.used_columns);
        let grid = self
            .metrics
            .as_ref()
            .map_or(used, |m| (m.rows.len() - 1, m.columns.len() - 1));
        if let Some(outcome) = outcome {
            self.finish_editing(outcome, editing);
        }
        // A press anywhere on a merged cell picks it, at its corner.
        let pointed = pointed.map(|(cell, extend)| match (&self.metrics, extend) {
            (Some(metrics), false) => {
                let (rows, columns) = metrics.extent(cell.0, cell.1);
                ((*rows.start(), *columns.start()), false)
            }
            _ => (cell, extend),
        });
        match pointed {
            Some((cell, true)) if cell != self.selected => self.extend(cell),
            Some((cell, false)) if cell != self.selected || cell != self.anchor => self.pick(cell),
            _ => {}
        }
        if self.editor.is_some() || editing.asking || self.asking() {
            return;
        }
        if !was_editing {
            self.clipboard(ui, editing);
            if ui.input_mut(|input| input.consume_shortcut(&FILL_DOWN)) {
                self.fill_selection(true, editing);
            }
            if ui.input_mut(|input| input.consume_shortcut(&FORMAT)) {
                self.ask_format();
            }
            self.mark_keys(ui, editing);
            self.begin_editing(ui, editing);
        }
        if self.editor.is_none() {
            self.arrow_keys(ui, grid, used);
        }
        if let Some(picked) = picked {
            take_composing(ui, picked);
        }
    }

    /// Fill the selection from its first row down, or its first column
    /// across, with copies; a selection one row deep, or one column wide, is
    /// filled from the row above it or the column to its left.
    fn fill_selection(&mut self, down: bool, editing: &mut Editing) {
        let ((top, left), (bottom, right)) = self.range();
        let (first, last) = if down { (top, bottom) } else { (left, right) };
        let (from, count) = if last > first {
            (first, last - first)
        } else if first > 0 {
            (first - 1, 1)
        } else {
            return;
        };
        let source = if down {
            Block {
                top: from,
                left,
                bottom: from,
                right,
            }
        } else {
            Block {
                top,
                left: from,
                bottom,
                right: from,
            }
        };
        self.fill_from(source, down, count, false, true, editing);
    }

    /// Fill `count` rows below a block or columns to its right from it, as one
    /// step to undo, and work out again what reads the cells written.
    fn fill_from(
        &mut self,
        source: Block,
        down: bool,
        count: usize,
        series: bool,
        checked: bool,
        editing: &mut Editing,
    ) -> bool {
        let Some(document) = &mut self.document else {
            return false;
        };
        let before = document.document.content.clone();
        match document.fill(self.sheet, source, down, count, series) {
            Ok(written) => {
                if checked {
                    let values: Vec<(usize, usize, Value)> = written
                        .iter()
                        .filter_map(|&(sheet, row, column)| {
                            let index = document.sheets().get(sheet)?;
                            let cell = document.cell(index, row, column)?;
                            cell.formula()
                                .is_none()
                                .then(|| (row, column, cell.value()))
                        })
                        .collect();
                    let verdict = check(
                        document,
                        self.sheet,
                        values
                            .iter()
                            .map(|(row, column, value)| (*row, *column, value)),
                    );
                    match verdict {
                        Checked::Refused((row, column), message) => {
                            document.document.content = before;
                            document.reindex();
                            self.notice = Some(refused_at(row, column, &message));
                            return false;
                        }
                        Checked::Warned(message) => {
                            document.document.content = before;
                            document.reindex();
                            self.warning = Some(Warning {
                                message,
                                then: Pending::Filled(source, down, count, series),
                                step: Step::Stay,
                            });
                            return false;
                        }
                        Checked::Informed(message) => self.notice = Some(said(&message)),
                        Checked::Allowed => {}
                    }
                }
                editing.record_snapshot(before, None);
                let done = recalculate(document, &written);
                self.recalculated(done);
                self.metrics = None;
                true
            }
            Err(refused) => {
                document.document.content = before;
                document.reindex();
                self.notice = Some(notice(&refused));
                false
            }
        }
    }

    /// Write a column's width or a row's height into the document, as one
    /// step to undo.
    fn resize(&mut self, resize: Resize, editing: &mut Editing) {
        let Some(document) = &mut self.document else {
            return;
        };
        let before = document.document.content.clone();
        let size = odox_core::Length(resize.size.max(1.0));
        let done = if resize.column {
            document.set_column_width(self.sheet, resize.index, size)
        } else {
            document.set_row_height(self.sheet, resize.index, size)
        };
        match done {
            Ok(()) => editing.record_snapshot(before, None),
            Err(refused) => self.notice = Some(notice(&refused)),
        }
        self.metrics = None;
    }

    /// Open the editor on the picked cell when the keys ask for it: Enter or
    /// F2 with what the cell holds, a typed character in its place. Delete
    /// clears the cell without opening anything.
    fn begin_editing(&mut self, ui: &Ui, editing: &mut Editing) {
        if ui.ctx().egui_wants_keyboard_input() {
            return;
        }
        let (typed, composed, open, delete) = ui.input(|input| {
            let composed: Vec<Event> = input
                .events
                .iter()
                .filter(|event| match event {
                    Event::Ime(ImeEvent::Preedit { text, .. } | ImeEvent::Commit(text)) => {
                        !text.is_empty()
                    }
                    _ => false,
                })
                .cloned()
                .collect();
            let typed: String = input
                .events
                .iter()
                .filter_map(|event| match event {
                    Event::Text(text) => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            let typed = (!typed.is_empty()).then_some(typed);
            (
                typed,
                composed,
                input.key_pressed(Key::Enter) || input.key_pressed(Key::F2),
                input.key_pressed(Key::Delete),
            )
        });
        if typed.is_none() && composed.is_empty() && !open && !delete {
            return;
        }
        let (row, column) = self.selected;
        let Some(document) = &self.document else {
            return;
        };
        if delete {
            self.clear_range(editing);
            return;
        }
        if let Err(refused) = document.can_edit(self.sheet, row, column) {
            self.notice = Some(notice(&refused));
            return;
        }
        let original = document
            .sheets()
            .get(self.sheet)
            .and_then(|sheet| document.cell(sheet, row, column))
            .and_then(|cell| {
                cell.element
                    .attr(&odox_core::Ns::Table, "formula")
                    .map(formula::to_typed)
            })
            .unwrap_or_else(|| document.input_text(self.sheet, row, column));
        let text = match typed {
            Some(typed) => typed,
            None if !composed.is_empty() => String::new(),
            None => original.clone(),
        };
        self.notice = None;
        self.editor = Some(CellEditor {
            row,
            column,
            line: LineEdit::new(egui::Id::unique("cell-editor"), text),
            original,
            composed,
            opened: true,
        });
    }

    /// Close the editor, writing what was typed if it was committed and is
    /// not what the cell already held.
    fn finish_editing(&mut self, outcome: Outcome, editing: &mut Editing) {
        let Some(editor) = self.editor.take() else {
            return;
        };
        let Outcome::Commit(step) = outcome else {
            return;
        };
        if editor.line.text() != editor.original
            && !self.commit(editor.row, editor.column, editor.line.text(), editing)
        {
            self.editor = Some(CellEditor {
                opened: true,
                ..editor
            });
            if let Some(warning) = &mut self.warning {
                warning.step = step;
            }
            return;
        }
        self.pick(match step {
            Step::Stay => (editor.row, editor.column),
            Step::Down => (editor.row + 1, editor.column),
            Step::Right => (editor.row, editor.column + 1),
        });
    }

    /// Copy, cut and paste, which go through the selected cells as tab
    /// separated text, the way every spreadsheet's clipboard does.
    fn clipboard(&mut self, ui: &Ui, editing: &mut Editing) {
        if ui.ctx().egui_wants_keyboard_input() {
            return;
        }
        let events: Vec<Event> = ui.input(|input| {
            input
                .events
                .iter()
                .filter(|event| matches!(event, Event::Copy | Event::Cut | Event::Paste(_)))
                .cloned()
                .collect()
        });
        for event in events {
            match event {
                Event::Copy => self.copy(ui),
                Event::Cut => {
                    self.copy(ui);
                    self.clear_range(editing);
                }
                Event::Paste(text) => self.paste(&text, editing),
                _ => {}
            }
        }
    }

    /// Put what the selected cells show on the clipboard.
    fn copy(&self, ui: &Ui) {
        let Some(document) = &self.document else {
            return;
        };
        let Some(sheet) = document.sheets().get(self.sheet) else {
            return;
        };
        let ((top, left), (bottom, right)) = self.range();
        let cells = cells_of_range(document, sheet, top..bottom + 1, left..right + 1);
        odox_ui::clipboard::put(ui.ctx(), &tab_separated(&cells), Some(&html::table(&cells)));
    }

    /// Empty the selected cells that are shown. A cell under a merged
    /// neighbour holds nothing to empty and is left, as is one in a hidden row
    /// or column; a formula refuses the whole of it.
    fn clear_range(&mut self, editing: &mut Editing) {
        let ((top, left), (bottom, right)) = self.range();
        let block: Vec<Vec<Value>> = (top..=bottom)
            .map(|_| (left..=right).map(|_| Value::Empty).collect())
            .collect();
        self.write_block((top, left), &block, true, editing);
    }

    /// Put copied cells down with their top left corner at the selection's,
    /// and select them.
    fn paste(&mut self, text: &str, editing: &mut Editing) {
        let ((top, left), _) = self.range();
        let Some(document) = &self.document else {
            return;
        };
        let block = cells_of(text, |down, across, input| {
            document.read_input(self.sheet, top + down, left + across, input)
        });
        let cells = block.iter().enumerate().flat_map(|(down, row)| {
            row.iter()
                .enumerate()
                .filter(|(_, value)| !matches!(value, Value::Empty))
                .map(move |(across, value)| (top + down, left + across, value))
        });
        match check(document, self.sheet, cells) {
            Checked::Refused((row, column), message) => {
                self.notice = Some(refused_at(row, column, &message));
            }
            Checked::Warned(message) => {
                self.warning = Some(Warning {
                    message,
                    then: Pending::Pasted((top, left), block),
                    step: Step::Stay,
                });
            }
            Checked::Informed(message) => {
                self.put_block((top, left), &block, editing);
                self.notice = Some(said(&message));
            }
            Checked::Allowed => self.put_block((top, left), &block, editing),
        }
    }

    /// Write a pasted block and select it.
    fn put_block(
        &mut self,
        (top, left): (usize, usize),
        block: &[Vec<Value>],
        editing: &mut Editing,
    ) {
        if self.write_block((top, left), block, false, editing) {
            let width = block.iter().map(Vec::len).max().unwrap_or(1);
            self.pick((top, left));
            self.extend((top + block.len() - 1, left + width - 1));
        }
    }

    /// Write a block of values with its top left corner at a cell, as one
    /// step to undo. Nothing is written unless every cell can be: the first
    /// one that cannot is what the notice says. A block of empty values leaves
    /// alone a cell that is not there, and with `leave_unseen` one that is
    /// under a merge or hidden. Answers whether anything was written.
    fn write_block(
        &mut self,
        (top, left): (usize, usize),
        block: &[Vec<Value>],
        leave_unseen: bool,
        editing: &mut Editing,
    ) -> bool {
        let Some(document) = &mut self.document else {
            return false;
        };
        let sheet = self.sheet;
        let mut writes = Vec::new();
        for (down, row) in block.iter().enumerate() {
            for (across, value) in row.iter().enumerate() {
                let (r, c) = (top + down, left + across);
                let current = document.sheets().get(sheet);
                let existing = current.and_then(|sheet| document.cell(sheet, r, c));
                let hidden =
                    current.is_some_and(|sheet| !sheet.row_shown(r) || !sheet.column_shown(c));
                if matches!(value, Value::Empty)
                    && existing
                        .as_ref()
                        .is_none_or(|cell| leave_unseen && (cell.covered || hidden))
                {
                    continue;
                }
                if let Err(refused) = document.can_edit(sheet, r, c) {
                    self.notice = Some(notice(&refused));
                    return false;
                }
                writes.push((r, c, value));
            }
        }
        if writes.is_empty() {
            return false;
        }
        editing.record(&document.document.content);
        let mut changed = Vec::new();
        let mut refusal = None;
        for (r, c, value) in writes {
            if let Err(refused) = document.set_cell(sheet, r, c, value) {
                refusal = Some(notice(&refused));
                break;
            }
            changed.push((sheet, r, c));
        }
        let done = recalculate(document, &changed);
        self.recalculated(done);
        self.metrics = None;
        self.notice = refusal;
        true
    }

    /// Put a value in a cell, recording the tree first so that it can be
    /// undone.
    fn write(&mut self, row: usize, column: usize, value: &Value, editing: &mut Editing) {
        let Some(document) = &mut self.document else {
            return;
        };
        if let Err(refused) = document.can_edit(self.sheet, row, column) {
            self.notice = Some(notice(&refused));
            return;
        }
        editing.record(&document.document.content);
        match document.set_cell(self.sheet, row, column, value) {
            Ok(()) => {
                let done = recalculate(document, &[(self.sheet, row, column)]);
                self.recalculated(done);
                self.metrics = None;
            }
            Err(refused) => self.notice = Some(notice(&refused)),
        }
    }

    /// Write what was typed into a cell: a formula where it begins with `=`,
    /// and otherwise a value read in the cell's format. Answers false for a
    /// formula that cannot be read, which stays in the editor to be put right.
    fn commit(&mut self, row: usize, column: usize, typed: &str, editing: &mut Editing) -> bool {
        let Some(document) = &mut self.document else {
            return true;
        };
        let typed_formula = typed.trim_start().starts_with('=') && typed.trim().len() > 1;
        if !typed_formula {
            let value = document.read_input(self.sheet, row, column, typed);
            match check(document, self.sheet, [(row, column, &value)]) {
                Checked::Refused(_, message) => {
                    self.notice = Some(said(&message));
                    return false;
                }
                Checked::Warned(message) => {
                    self.warning = Some(Warning {
                        message,
                        then: Pending::Typed(row, column, value),
                        step: Step::Stay,
                    });
                    return false;
                }
                Checked::Informed(message) => {
                    self.write(row, column, &value, editing);
                    self.notice = Some(said(&message));
                }
                Checked::Allowed => self.write(row, column, &value, editing),
            }
            return true;
        }
        let Ok(stored) = formula::to_stored(typed) else {
            self.notice = Some(
                t("This formula could not be read. Put it right, or press Escape to leave the cell as it was.")
                    .to_owned(),
            );
            return false;
        };
        if let Err(refused) = document.can_edit(self.sheet, row, column) {
            self.notice = Some(notice(&refused));
            return true;
        }
        editing.record(&document.document.content);
        match document.set_formula(self.sheet, row, column, &stored) {
            Ok(()) => {
                let done = recalculate(document, &[(self.sheet, row, column)]);
                self.recalculated(done);
                self.metrics = None;
            }
            Err(refused) => self.notice = Some(notice(&refused)),
        }
        true
    }

    /// Keep what a recalculation could not work out drawn faint, and draw what
    /// it did work out as it is.
    fn recalculated(&mut self, done: odox_core::doc::Recalculated) {
        for place in done.updated {
            self.stale.remove(&place);
        }
        self.stale.extend(done.stale);
    }

    /// Move the picked cell from the keyboard, which is how a person walks a
    /// sheet without reaching for the pointer. Shift with any move stretches
    /// the selection instead.
    fn arrow_keys(&mut self, ui: &Ui, grid: (usize, usize), used: (usize, usize)) {
        // The arrows go as far as the grid is drawn, empty cells included, so
        // that a person can walk to one to type in it. End is the last column
        // the document wrote.
        let last_row = grid.0.saturating_sub(1);
        let last_column = grid.1.saturating_sub(1);
        let last_used = (used.0.saturating_sub(1), used.1.saturating_sub(1));
        let page = self.page_rows.max(1);
        // Each key's own modifiers rather than the frame's: a press and its
        // release can arrive in one frame, which leaves the frame's modifiers
        // saying nothing was held.
        let pressed = ui.input(|input| {
            input.events.iter().find_map(|event| match event {
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } if MOVES.contains(key) => Some((*key, modifiers.command, modifiers.shift)),
                _ => None,
            })
        });
        let Some((key, jump, extend)) = pressed else {
            return;
        };
        if key == Key::A {
            if jump {
                self.pick((0, 0));
                self.extend(last_used);
                // All of it is selected, and the grid stays where the person is looking.
                self.scroll = Scroll::Stay;
            }
            return;
        }
        let Some(document) = &self.document else {
            return;
        };
        let Some(sheet) = document.sheets().get(self.sheet) else {
            return;
        };
        let filled = |row: usize, column: usize| {
            document.cell(sheet, row, column).is_some_and(|cell| {
                !cell.covered && (cell.formula().is_some() || !cell.text().is_empty())
            })
        };
        let (row, column) = self.selected;
        // A merged cell is stepped off from its far side.
        let (rows, columns) = self
            .metrics
            .as_ref()
            .map_or((row..=row, column..=column), |m| m.extent(row, column));
        let cell = match (key, jump) {
            (Key::ArrowDown, false) => (rows.end() + 1, column),
            (Key::ArrowUp, false) => (rows.start().saturating_sub(1), column),
            (Key::ArrowRight, false) => (row, columns.end() + 1),
            (Key::ArrowLeft, false) => (row, columns.start().saturating_sub(1)),
            (Key::ArrowDown, true) => (edge(row, last_row, true, |r| filled(r, column)), column),
            (Key::ArrowUp, true) => (edge(row, last_row, false, |r| filled(r, column)), column),
            (Key::ArrowRight, true) => (row, edge(column, last_column, true, |c| filled(row, c))),
            (Key::ArrowLeft, true) => (row, edge(column, last_column, false, |c| filled(row, c))),
            (Key::PageDown, _) => (row + page, column),
            (Key::PageUp, _) => (row.saturating_sub(page), column),
            (Key::Home, false) => (row, 0),
            (Key::Home, true) => (0, 0),
            (Key::End, false) => (row, last_used.1),
            _ => last_used,
        };
        let cell = (cell.0.min(last_row), cell.1.min(last_column));
        // Never onto a hidden row or column: on past it the way the key was
        // going, or back where there is nothing shown past it.
        let cell = (
            shown_near(cell.0, cell.0 >= row, last_row, |r| sheet.row_shown(r)).unwrap_or(row),
            shown_near(cell.1, cell.1 >= column, last_column, |c| {
                sheet.column_shown(c)
            })
            .unwrap_or(column),
        );
        // Onto a merged cell at its corner, unless the selection is stretching.
        let cell = match &self.metrics {
            Some(metrics) if !extend => {
                let (rows, columns) = metrics.extent(cell.0, cell.1);
                (*rows.start(), *columns.start())
            }
            _ => cell,
        };
        if cell != self.selected {
            if extend {
                self.extend(cell);
            } else {
                self.pick(cell);
            }
        }
        if (key, jump) == (Key::Home, true) {
            self.scroll = Scroll::Start;
        }
    }
}

/// Fill down, as every spreadsheet has it. Fill right has no key, because
/// Ctrl+R is Reload in all three windows.
const FILL_DOWN: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, Key::D);

const FORMAT: egui::KeyboardShortcut =
    egui::KeyboardShortcut::new(egui::Modifiers::COMMAND, Key::Num1);

/// The keys that move the picked cell, with Ctrl and Shift or without.
const MOVES: [Key; 9] = [
    Key::ArrowDown,
    Key::ArrowUp,
    Key::ArrowRight,
    Key::ArrowLeft,
    Key::PageDown,
    Key::PageUp,
    Key::Home,
    Key::End,
    Key::A,
];

/// What a drag on a header's edge did this frame: a size, from the one the
/// column or row had when the drag began and the pointer's travel since.
fn dragged(
    response: &egui::Response,
    resizing: Option<Resize>,
    column: bool,
    index: usize,
    size: f32,
    zoom: f32,
) -> Option<Edge> {
    let ours = resizing.filter(|r| r.column == column && r.index == index);
    let travel = if column {
        response.drag_delta().x
    } else {
        response.drag_delta().y
    };
    let resize = Resize {
        column,
        index,
        size: (ours.map_or(size, |r| r.size) + travel / zoom).max(2.0),
    };
    if response.drag_stopped() {
        Some(Edge::Released(resize))
    } else if response.dragged() {
        Some(Edge::Dragging(resize))
    } else {
        None
    }
}

/// The width a column needs for the widest text in it, in points, padding
/// included: `None` for a column with no text.
fn widest(
    ui: &Ui,
    document: &SheetDocument,
    sheet: &Sheet,
    column: usize,
    zoom: f32,
    palette: format::Palette,
) -> Option<f32> {
    (0..sheet.used_rows)
        .filter_map(|row| {
            let cell = document.cell(sheet, row, column)?;
            if cell.covered || cell.columns_spanned() > 1 {
                return None;
            }
            let text = cell.text();
            if text.is_empty() {
                return None;
            }
            let style = document.shown_style(sheet, Some(&cell), row, column);
            let format = format::text_format(&style.text, DEFAULT_SIZE, zoom, palette);
            let width = ui.fonts_mut(|fonts| {
                text.lines()
                    .map(|line| {
                        fonts
                            .layout_no_wrap(line.to_owned(), format.font_id.clone(), format.color)
                            .size()
                            .x
                    })
                    .fold(0.0_f32, f32::max)
            });
            Some(width / zoom + 6.0 + 2.0)
        })
        .reduce(f32::max)
}

/// Where Ctrl and an arrow go along one row or column, from `from` towards 0
/// or towards `last`: to the end of the block of filled cells it is in, or,
/// starting at that end or in an empty cell, to the next filled cell, and to
/// the edge when there is none.
fn edge(from: usize, last: usize, forward: bool, filled: impl Fn(usize) -> bool) -> usize {
    let step = |at: usize| {
        if forward {
            (at < last).then_some(at + 1)
        } else {
            at.checked_sub(1)
        }
    };
    let Some(mut at) = step(from) else {
        return from;
    };
    if filled(from) && filled(at) {
        while let Some(next) = step(at).filter(|&next| filled(next)) {
            at = next;
        }
    } else {
        while !filled(at) {
            match step(at) {
                Some(next) => at = next,
                None => break,
            }
        }
    }
    at
}

/// The shown line nearest `at`, looking towards `last` when `forward` and
/// towards 0 otherwise, and the other way when there is none that way.
fn shown_near(
    at: usize,
    forward: bool,
    last: usize,
    shown: impl Fn(usize) -> bool,
) -> Option<usize> {
    let ahead = (at..=last).find(|&n| shown(n));
    let behind = (0..=at.min(last)).rev().find(|&n| shown(n));
    if forward {
        ahead.or(behind)
    } else {
        behind.or(ahead)
    }
}

/// A name for a new sheet that no sheet has: "Sheet" and the first number
/// from the count of sheets on that is free.
fn fresh_name(document: &SheetDocument) -> String {
    // As many numbers as there are sheets, and one more, hold one that is
    // free.
    let count = document.sheets().len();
    (count + 1..=count * 2 + 1)
        .map(|number| fill(t("Sheet{number}"), &[("number", &number.to_string())]))
        .find(|name| document.check_sheet_name(name, None).is_ok())
        .unwrap_or_default()
}

/// What the cell bar says when rows or columns could not be inserted or
/// deleted.
fn blocked_notice(blocked: &Blocked) -> String {
    match blocked {
        Blocked::NotFound => t("There is nothing there to change.").to_owned(),
        Blocked::Merged => t("A merged cell is in the way: this would cut through it.").to_owned(),
        Blocked::Unreadable(reference) => fill(
            t("A formula holds [{reference}], which this version cannot read."),
            &[("reference", reference)],
        ),
        Blocked::Deleted(reference) => fill(
            t("A formula points at [{reference}], which would be deleted."),
            &[("reference", reference)],
        ),
        Blocked::Taken => t("Another sheet already has that name.").to_owned(),
        Blocked::Unnamed => {
            t("A sheet's name cannot be empty or hold [ ] * ? : / or \\.").to_owned()
        }
        Blocked::Last => t("A workbook keeps at least one sheet to show.").to_owned(),
        Blocked::Names(what) => {
            let what = match *what {
                "conditional formats" => t("conditional formats"),
                "validations" => t("validations"),
                "database ranges" => t("database ranges"),
                "pivot tables" => t("pivot tables"),
                "consolidations" => t("consolidations"),
                "charts and objects" => t("charts and objects"),
                "print ranges" => t("print ranges"),
                _ => t("shapes anchored to cells"),
            };
            fill(
                t("This document has {what}, which this version cannot update to match."),
                &[("what", what)],
            )
        }
    }
}

/// What the cell bar says about a cell that cannot be edited.
fn notice(refused: &Refused) -> String {
    match refused {
        Refused::Covered => t("This cell is covered by the one that spans it.").to_owned(),
        Refused::NotFound => t("There is no cell there.").to_owned(),
        Refused::Structure => {
            t("A merged cell lies in the range, so it is left as it was.").to_owned()
        }
        other => odox_ui::refusal::message(other),
    }
}

/// Count what a range shows, as far as the sheet has cells: a selection
/// stretched into the empty grid past them holds nothing more, and a hidden
/// row or column holds nothing counted.
fn summarize(
    document: &SheetDocument,
    sheet: &Sheet,
    ((top, left), (bottom, right)): Range,
) -> Summary {
    let mut summary = Summary::default();
    let rows =
        (top..=bottom.min(sheet.used_rows.saturating_sub(1))).filter(|&r| sheet.row_shown(r));
    for row in rows {
        let columns = (left..=right.min(sheet.used_columns.saturating_sub(1)))
            .filter(|&c| sheet.column_shown(c));
        for column in columns {
            let Some(cell) = document.cell(sheet, row, column).filter(|c| !c.covered) else {
                continue;
            };
            match cell.value() {
                Value::Number(n) | Value::Percentage(n) | Value::Currency(n, _) => {
                    summary.sum += n;
                    summary.numbers += 1;
                    summary.filled += 1;
                }
                Value::Empty => {}
                _ => summary.filled += 1,
            }
        }
    }
    summary
}

/// A number as the summary shows it: to six decimal places at most, so that
/// the sum of 0.1 and 0.2 is 0.3, with the reader's decimal separator.
fn shown(number: f64) -> String {
    let text = format!("{number:.6}");
    let text = text.trim_end_matches('0').trim_end_matches('.');
    let text = if text == "-0" { "0" } else { text };
    match text.split_once('.') {
        Some((whole, fraction)) => fill(
            t("{whole}.{fraction}"),
            &[("whole", whole), ("fraction", fraction)],
        ),
        None => text.to_owned(),
    }
}

/// A sheet as text, for handing to something else.
fn as_text(document: &SheetDocument, sheet: &Sheet) -> String {
    tab_separated(&cells_of_range(
        document,
        sheet,
        0..sheet.used_rows,
        0..sheet.used_columns,
    ))
}

/// The cells of the rows and columns of a sheet that are shown, each as the
/// document displays it, because that is the string the producing application
/// formatted and the one a person sees.
fn cells_of_range(
    document: &SheetDocument,
    sheet: &Sheet,
    rows: std::ops::Range<usize>,
    columns: std::ops::Range<usize>,
) -> Vec<Vec<String>> {
    rows.filter(|&r| sheet.row_shown(r))
        .map(|row| {
            columns
                .clone()
                .filter(|&c| sheet.column_shown(c))
                .map(|column| {
                    // A cell under a merge keeps what it held, which is not shown.
                    document
                        .cell(sheet, row, column)
                        .filter(|c| !c.covered)
                        .map(|cell| cell.text())
                        .unwrap_or_default()
                })
                .collect()
        })
        .collect()
}

/// Rows of cells as tab separated text. A tab or a newline inside a cell would
/// make the row unreadable as a row, so each becomes a space.
fn tab_separated(cells: &[Vec<String>]) -> String {
    let mut out = String::new();
    for row in cells {
        let row: Vec<String> = row
            .iter()
            .map(|cell| cell.replace(['\t', '\n'], " "))
            .collect();
        out.push_str(&row.join("\t"));
        out.push('\n');
    }
    out
}

/// What the clipboard held, as rows of cells: a line is a row and a tab ends a
/// cell. A final newline ends the last row and does not begin another. `read`
/// is given each cell's place in the block, rows then columns down from its
/// top left, and its text.
fn cells_of(text: &str, read: impl Fn(usize, usize, &str) -> Value) -> Vec<Vec<Value>> {
    let text = text.replace("\r\n", "\n");
    let text = text.strip_suffix('\n').unwrap_or(&text);
    text.split('\n')
        .enumerate()
        .map(|(down, line)| {
            line.split('\t')
                .enumerate()
                .map(|(across, cell)| read(down, across, cell))
                .collect()
        })
        .collect()
}

/// Every place a query occurs in the cells of the sheets a person can see.
fn matches_in(document: &SheetDocument, query: &str, options: Options) -> Vec<Match> {
    let mut found = Vec::new();
    if query.is_empty() {
        return found;
    }
    for (scope, sheet) in document.sheets().iter().enumerate() {
        if !sheet.visible {
            continue;
        }
        for row in 0..sheet.used_rows {
            for column in 0..sheet.used_columns {
                let Some(cell) = document.cell(sheet, row, column).filter(|c| !c.covered) else {
                    continue;
                };
                for range in ranges(&cell.text(), query, options) {
                    found.push(Match {
                        scope,
                        paragraph: vec![row, column],
                        range,
                    });
                }
            }
        }
    }
    found
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_range_refused_for_a_merged_cell_says_so() {
        use odox_core::Refused;
        assert!(super::notice(&Refused::Structure).contains("merged"));
        assert_eq!(
            super::notice(&Refused::Namespace),
            odox_ui::refusal::message(&Refused::Namespace)
        );
        assert_eq!(super::notice(&Refused::NotFound), "There is no cell there.");
    }

    use super::*;

    fn opened() -> (SheetView, Editing) {
        let bytes = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../corpus/libreoffice/calc.ods"),
        )
        .expect("the corpus sheet");
        let view = SheetView {
            document: Some(SheetDocument::read(&bytes).expect("it reads")),
            ..SheetView::default()
        };
        let mut editing = Editing::default();
        editing.reset();
        (view, editing)
    }

    fn text_at(view: &SheetView, row: usize, column: usize) -> String {
        let document = view.document.as_ref().expect("open");
        let sheet = &document.sheets()[0];
        document
            .cell(sheet, row, column)
            .map(|cell| cell.text())
            .unwrap_or_default()
    }

    #[test]
    fn a_drawing_in_the_frozen_cells_reaches_the_panes_beside_them() {
        let reached = |cell| super::panes_reached((2, 1), cell).collect::<Vec<_>>();
        assert_eq!(reached((0, 0)), [(0, 0), (0, 1), (2, 0), (2, 1)]);
        assert_eq!(reached((1, 3)), [(1, 3), (2, 3)]);
        assert_eq!(reached((5, 0)), [(5, 0), (5, 1)]);
        assert_eq!(reached((5, 3)), [(5, 3)]);
    }

    #[test]
    fn clipboard_text_is_rows_of_cells() {
        let block = cells_of("a\t1\r\nTRUE\t\n", |_, _, cell| Value::from_input(cell));
        assert_eq!(block.len(), 2);
        assert!(matches!(&block[0][0], Value::Text(t) if t == "a"));
        assert!(matches!(block[0][1], Value::Number(n) if (n - 1.0).abs() < f64::EPSILON));
        assert!(matches!(block[1][0], Value::Boolean(true)));
        assert!(matches!(block[1][1], Value::Empty));
    }

    #[test]
    fn a_paste_lands_at_the_selection_as_one_undo_step() {
        let (mut view, mut editing) = opened();
        view.pick((6, 1));
        view.paste("x\t7\ny\t8\n", &mut editing);
        assert_eq!(text_at(&view, 6, 1), "x");
        assert_eq!(text_at(&view, 7, 2), "8");
        assert_eq!(view.range(), ((6, 1), (7, 2)));
        assert!(editing.modified());
        let document = view.document.as_mut().expect("open");
        editing
            .undo(&mut document.document, None)
            .expect("one step");
        document.reindex();
        assert!(!editing.can_undo(), "the paste was a single step");
        assert_eq!(text_at(&view, 6, 1), "");
    }

    #[test]
    fn a_paste_over_a_formula_puts_the_value_in_its_place() {
        let (mut view, mut editing) = opened();
        let (row, column) = (1..5)
            .flat_map(|r| (0..6).map(move |c| (r, c)))
            .find(|&(r, c)| {
                let document = view.document.as_ref().expect("open");
                document
                    .cell(&document.sheets()[0], r, c)
                    .is_some_and(|cell| cell.formula().is_some())
            })
            .expect("the sheet has a formula");
        view.pick((row, column - 1));
        view.paste("changed\tchanged\n", &mut editing);
        assert_eq!(text_at(&view, row, column), "changed");
        let document = view.document.as_ref().expect("open");
        let cell = document
            .cell(&document.sheets()[0], row, column)
            .expect("cell");
        assert!(cell.formula().is_none());
        assert!(editing.can_undo(), "the paste was one step");
    }

    #[test]
    fn deleting_a_range_empties_each_cell_in_it() {
        let (mut view, mut editing) = opened();
        view.pick((1, 0));
        view.extend((2, 1));
        view.clear_range(&mut editing);
        for (row, column) in [(1, 0), (1, 1), (2, 0), (2, 1)] {
            assert_eq!(text_at(&view, row, column), "", "{row},{column}");
        }
        assert!(editing.can_undo());
    }

    fn pressed(view: &mut SheetView, key: egui::Key, modifiers: egui::Modifiers) {
        let ctx = egui::Context::default();
        let events = vec![
            Event::ModifiersChanged(modifiers),
            Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers,
            },
        ];
        let input = egui::RawInput {
            events,
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(400.0, 400.0))),
            ..egui::RawInput::default()
        };
        let mut output = ctx.run_ui(input, |ui| view.arrow_keys(ui, (45, 44), (5, 7)));
        output.textures_delta.clear();
    }

    #[test]
    fn the_arrows_walk_past_the_data_into_the_empty_grid() {
        let (mut view, _) = opened();
        view.pick((4, 6));
        pressed(&mut view, Key::ArrowDown, egui::Modifiers::NONE);
        pressed(&mut view, Key::ArrowRight, egui::Modifiers::NONE);
        assert_eq!(view.selected, (5, 7));
        pressed(&mut view, Key::ArrowDown, egui::Modifiers::SHIFT);
        assert_eq!(
            view.range(),
            ((5, 7), (6, 7)),
            "Shift stretches past the data too"
        );
    }

    #[test]
    fn ctrl_and_an_arrow_go_to_the_edge_of_the_data() {
        let (mut view, _) = opened();
        view.pick((0, 1));
        pressed(&mut view, Key::ArrowDown, egui::Modifiers::COMMAND);
        assert_eq!(view.selected, (4, 1), "the end of the filled column");
        pressed(&mut view, Key::ArrowRight, egui::Modifiers::COMMAND);
        assert_eq!(
            view.selected,
            (4, 3),
            "over the empty cell to the next filled one"
        );
        pressed(&mut view, Key::ArrowDown, egui::Modifiers::COMMAND);
        assert_eq!(
            view.selected,
            (44, 3),
            "nothing below: the edge of the grid"
        );
        pressed(&mut view, Key::ArrowUp, egui::Modifiers::COMMAND);
        assert_eq!(view.selected, (4, 3), "back to the last filled cell");
    }

    #[test]
    fn ctrl_home_and_ctrl_end_go_to_the_corners_of_the_data() {
        let (mut view, _) = opened();
        view.pick((2, 2));
        pressed(&mut view, Key::End, egui::Modifiers::COMMAND);
        assert_eq!(view.selected, (4, 6));
        pressed(
            &mut view,
            Key::Home,
            egui::Modifiers::COMMAND | egui::Modifiers::SHIFT,
        );
        assert_eq!(view.range(), ((0, 0), (4, 6)));
    }

    #[test]
    fn ctrl_a_selects_what_the_sheet_holds() {
        let (mut view, _) = opened();
        view.pick((2, 2));
        pressed(&mut view, Key::A, egui::Modifiers::COMMAND);
        assert_eq!(view.range(), ((0, 0), (4, 6)));
        pressed(&mut view, Key::A, egui::Modifiers::NONE);
        assert_eq!(
            view.range(),
            ((0, 0), (4, 6)),
            "a plain A is typing, not a move"
        );
    }

    #[test]
    fn page_down_and_up_move_by_what_the_grid_showed() {
        let (mut view, _) = opened();
        view.page_rows = 20;
        view.pick((3, 1));
        pressed(&mut view, Key::PageDown, egui::Modifiers::NONE);
        assert_eq!(view.selected, (23, 1));
        pressed(&mut view, Key::PageDown, egui::Modifiers::NONE);
        assert_eq!(view.selected, (43, 1));
        pressed(&mut view, Key::PageDown, egui::Modifiers::NONE);
        assert_eq!(view.selected, (44, 1), "no further than the grid");
        pressed(&mut view, Key::PageUp, egui::Modifiers::SHIFT);
        assert_eq!(view.range(), ((24, 1), (44, 1)));
    }

    #[test]
    fn the_summary_counts_numbers_and_every_filled_cell() {
        let (view, _) = opened();
        let document = view.document.as_ref().expect("open");
        let sheet = &document.sheets()[0];
        let summary = summarize(document, sheet, ((0, 1), (40, 1)));
        assert_eq!(summary.numbers, 4, "12, 300, 88 and 400");
        assert_eq!(summary.filled, 5, "and the heading");
        assert!((summary.sum - 800.0).abs() < 1e-9);
    }

    #[test]
    fn hidden_cells_are_not_copied_counted_or_cleared() {
        let (mut view, mut editing) = opened();
        let numbers = |view: &SheetView| {
            let document = view.document.as_ref().expect("open");
            (0..=40)
                .filter(|&row| {
                    document
                        .cell(&document.sheets()[0], row, 1)
                        .is_some_and(|cell| matches!(cell.value(), Value::Number(_)))
                })
                .collect::<Vec<_>>()
        };
        let row = numbers(&view)[0];
        let kept = text_at(&view, row, 1);
        view.pick((row, 0));
        view.change_sheet(SheetCommand::HideRows, &mut editing);
        let document = view.document.as_ref().expect("open");
        let sheet = &document.sheets()[0];
        assert_eq!(summarize(document, sheet, ((0, 1), (40, 1))).numbers, 3);
        let text = tab_separated(&cells_of_range(document, sheet, row - 1..row + 2, 1..2));
        assert_eq!(text.lines().count(), 2, "the hidden row left out");
        assert!(!text.contains(&kept));
        let after = numbers(&view)[1];
        view.pick((row - 1, 1));
        view.extend((after, 1));
        view.clear_range(&mut editing);
        assert_eq!(text_at(&view, row, 1), kept, "a hidden cell is left");
        assert_eq!(text_at(&view, after, 1), "", "a shown one is emptied");
    }

    #[test]
    fn a_merge_is_one_step_and_unmerges_from_any_cell_in_it() {
        let (mut view, mut editing) = opened();
        let merged = |view: &SheetView, row, column| {
            let document = view.document.as_ref().expect("open");
            document.merge_at(&document.sheets()[0], row, column)
        };
        view.pick((20, 0));
        view.extend((21, 2));
        view.change_sheet(SheetCommand::Merge, &mut editing);
        assert_eq!(merged(&view, 21, 2), Some((20..=21, 0..=2)));
        assert_eq!(view.range(), ((20, 0), (20, 0)), "the corner picked");
        view.pick((21, 1));
        view.change_sheet(SheetCommand::Unmerge, &mut editing);
        assert!(merged(&view, 20, 0).is_none());
        let document = view.document.as_mut().expect("open");
        editing
            .undo(&mut document.document, None)
            .expect("one step");
        document.reindex();
        assert!(merged(&view, 20, 0).is_some(), "the unmerge undone");
    }

    #[test]
    fn a_screen_reader_is_told_the_cells_in_view_and_the_picked_one() {
        use egui::accesskit::Role;
        let (mut view, mut editing) = opened();
        view.pick((1, 1));
        view.extend((2, 1));
        let ctx = egui::Context::default();
        ctx.enable_accesskit();
        let document = &view.document.as_ref().expect("open").document;
        let mut parts = vec![&document.content];
        parts.extend(document.styles_part.as_ref());
        ctx.set_fonts(odox_ui::fonts::for_document(&parts));
        let input = || egui::RawInput {
            screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0))),
            ..egui::RawInput::default()
        };
        let mut update = None;
        for _ in 0..2 {
            let mut output = ctx.run_ui(input(), |ui| view.grid(ui, 1.0, &mut editing));
            output.textures_delta.clear();
            update = output.platform_output.accesskit_update.take().or(update);
        }
        let update = update.expect("a tree update");
        let node = |id: &egui::accesskit::NodeId| {
            update
                .nodes
                .iter()
                .find(|(n, _)| n == id)
                .map(|(_, node)| node)
                .expect("a node it names")
        };
        let (_, grid) = update
            .nodes
            .iter()
            .find(|(_, node)| node.role() == Role::Grid)
            .expect("a grid");
        let rows: Vec<_> = grid.children().iter().map(node).collect();
        assert!(rows.iter().filter(|row| row.role() == Role::Row).count() > 5);
        let first: Vec<_> = rows[0].children().iter().map(node).collect();
        assert_eq!(first[0].role(), Role::Cell);
        assert_eq!(first[0].label(), Some("Item"));
        assert_eq!(first[1].column_index_text(), Some("B"));

        let picked = node(&grid.active_descendant().expect("the picked cell"));
        assert_eq!(
            (picked.row_index(), picked.column_index()),
            (Some(2), Some(1))
        );
        assert_eq!(picked.is_selected(), Some(true));
        assert!(
            update.nodes.iter().any(|(_, node)| {
                node.live() == Some(egui::accesskit::Live::Polite)
                    && node.value() == Some("B3, 300")
            }),
            "the picked cell said aloud"
        );
    }

    #[test]
    fn a_shown_number_drops_the_noise_of_binary_fractions() {
        assert_eq!(shown(0.1 + 0.2), "0.3");
        assert_eq!(shown(136.4), "136.4");
        assert_eq!(shown(800.0), "800");
        assert_eq!(shown(-0.000_000_1), "0");
        assert_eq!(shown(76.826_428_571_4), "76.826429");
        assert_eq!(shown(-2.5), "-2.5");
    }

    #[test]
    fn end_goes_to_the_last_column_the_document_wrote() {
        let (mut view, _) = opened();
        view.pick((1, 0));
        pressed(&mut view, Key::End, egui::Modifiers::NONE);
        assert_eq!(view.selected, (1, 6));
    }

    #[test]
    fn replace_all_changes_text_cells_in_one_step_and_leaves_the_rest() {
        let (mut view, mut editing) = opened();
        assert_eq!(view.find("m6", Options::default()), 2, "Bolt M6 and Nut M6");
        let done = view.replace("M8", true, &mut editing);
        assert_eq!(
            done,
            Replaced {
                replaced: 2,
                skipped: 0
            }
        );
        assert_eq!(text_at(&view, 1, 0), "Bolt M8");
        assert_eq!(text_at(&view, 2, 0), "Nut M8");
        assert_eq!(text_at(&view, 3, 0), "Washer");
        let document = view.document.as_mut().expect("open");
        editing
            .undo(&mut document.document, None)
            .expect("one step");
        assert!(!editing.can_undo(), "both cells were one step");
    }

    #[test]
    fn replace_leaves_numbers_and_formulas_alone_and_says_so() {
        let (mut view, mut editing) = opened();
        let found = view.find("1", Options::default());
        assert!(found > 0);
        let done = view.replace("9", true, &mut editing);
        assert_eq!(done.replaced, 0);
        assert_eq!(done.skipped, found);
        assert!(!editing.modified(), "nothing was written");
        assert_eq!(text_at(&view, 4, 3), "136.4");
    }

    #[test]
    fn replace_one_takes_the_current_match_only() {
        let (mut view, mut editing) = opened();
        view.find("m6", Options::default());
        view.show_match(1);
        view.replace("X", false, &mut editing);
        assert_eq!(text_at(&view, 1, 0), "Bolt M6");
        assert_eq!(text_at(&view, 2, 0), "Nut X");
    }

    #[test]
    fn rows_inserted_above_the_selection_are_selected_and_undo_takes_them_back() {
        let (mut view, mut editing) = opened();
        view.pick((1, 0));
        view.extend((2, 1));
        view.change_sheet(SheetCommand::RowAbove, &mut editing);
        assert_eq!(text_at(&view, 1, 0), "");
        assert_eq!(
            text_at(&view, 3, 0),
            "Bolt M6",
            "the rows moved down by the two inserted"
        );
        assert_eq!(
            view.range(),
            ((1, 0), (2, 1)),
            "the new rows are what is selected"
        );
        let document = view.document.as_mut().expect("open");
        editing
            .undo(&mut document.document, None)
            .expect("one step");
        document.reindex();
        assert_eq!(text_at(&view, 1, 0), "Bolt M6");
        assert!(!editing.can_undo());
    }

    #[test]
    fn what_is_in_the_way_is_said_and_nothing_changes() {
        let (mut view, mut editing) = opened();
        view.pick((0, 1));
        view.change_sheet(SheetCommand::DeleteColumns, &mut editing);
        let notice = view.notice.clone().expect("a notice");
        assert!(
            notice.contains("[.B2]") || notice.contains("[."),
            "{notice}"
        );
        assert!(!editing.modified());
        assert_eq!(text_at(&view, 1, 1), "12");
    }

    #[test]
    fn the_selection_is_the_rectangle_between_its_corners() {
        let (mut view, _) = opened();
        view.pick((4, 3));
        view.extend((1, 5));
        assert_eq!(view.range(), ((1, 3), (4, 5)));
    }

    #[test]
    fn a_freeze_is_undone_and_redone() {
        let (mut view, mut editing) = opened();
        view.pick((1, 1));
        view.freeze(&mut editing);
        let frozen = |view: &SheetView| view.document.as_ref().expect("open").sheets()[0].frozen;
        assert_eq!(frozen(&view).rows, 1);
        assert!(editing.modified());
        let document = view.document.as_mut().expect("open");
        editing
            .undo(&mut document.document, None)
            .expect("one step");
        document.reindex();
        assert_eq!(frozen(&view), odox_core::doc::Frozen::default());
        assert!(!editing.modified(), "back to what the file holds");
        let document = view.document.as_mut().expect("open");
        editing
            .redo(&mut document.document, None)
            .expect("one step");
        document.reindex();
        assert_eq!(frozen(&view).columns, 1);
    }

    #[test]
    fn hidden_rows_are_stepped_over_and_shown_from_beside_them() {
        let (mut view, mut editing) = opened();
        view.pick((1, 0));
        view.extend((2, 0));
        view.change_sheet(SheetCommand::HideRows, &mut editing);
        let shown = |view: &SheetView, row| {
            view.document.as_ref().expect("open").sheets()[0].row_shown(row)
        };
        assert!(!shown(&view, 1) && !shown(&view, 2));
        assert_eq!(view.selected, (3, 0), "off the hidden rows");
        pressed(&mut view, Key::ArrowUp, egui::Modifiers::NONE);
        assert_eq!(view.selected, (0, 0), "over them");
        pressed(&mut view, Key::ArrowDown, egui::Modifiers::NONE);
        assert_eq!(view.selected, (3, 0));
        view.change_sheet(SheetCommand::ShowRows, &mut editing);
        assert!(
            shown(&view, 1) && shown(&view, 2),
            "shown from the row below"
        );
        let document = view.document.as_mut().expect("open");
        editing
            .undo(&mut document.document, None)
            .expect("one step");
        document.reindex();
        assert!(!shown(&view, 1), "the show undone");
    }

    fn ruled() -> (SheetView, Editing) {
        let bytes = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../corpus/libreoffice/validation.ods"),
        )
        .expect("the validation sheet");
        let view = SheetView {
            document: Some(SheetDocument::read(&bytes).expect("it reads")),
            ..SheetView::default()
        };
        let mut editing = Editing::default();
        editing.reset();
        (view, editing)
    }

    #[test]
    fn a_typed_value_a_rule_refuses_stays_in_the_editor_and_is_not_written() {
        let (mut view, mut editing) = ruled();
        assert!(!view.commit(0, 0, "11", &mut editing));
        assert_eq!(text_at(&view, 0, 0), "5");
        assert!(
            view.notice
                .as_deref()
                .is_some_and(|said| said.contains("1 to 10"))
        );
        assert!(view.commit(0, 0, "7", &mut editing));
        assert_eq!(text_at(&view, 0, 0), "7");
    }

    #[test]
    fn a_warned_value_waits_for_the_person_to_say() {
        let (mut view, mut editing) = ruled();
        assert!(!view.commit(0, 1, "-1", &mut editing));
        assert_eq!(text_at(&view, 0, 1), "2.5");
        assert!(view.warning.is_some());
        let Some(Warning {
            then: Pending::Typed(row, column, value),
            ..
        }) = view.warning.take()
        else {
            panic!("the typed value waits");
        };
        view.write(row, column, &value, &mut editing);
        assert_eq!(text_at(&view, 0, 1), "-1");
    }

    #[test]
    fn a_paste_one_cell_refuses_writes_nothing_and_names_the_cell() {
        let (mut view, mut editing) = ruled();
        view.pick((1, 0));
        view.paste("3\t2.5\tpink", &mut editing);
        assert_eq!(text_at(&view, 1, 0), "");
        assert!(
            view.notice
                .as_deref()
                .is_some_and(|said| said.contains("C2")),
            "{:?}",
            view.notice
        );
        view.paste("3\t2.5\tgreen", &mut editing);
        assert_eq!(text_at(&view, 1, 2), "green");
    }

    #[test]
    fn a_fill_a_rule_refuses_leaves_the_sheet_as_it_was() {
        let (mut view, mut editing) = ruled();
        view.write(0, 0, &Value::Number(2.5), &mut editing);
        let before = view
            .document
            .as_ref()
            .expect("open")
            .document
            .content
            .clone();
        let one = Block {
            top: 0,
            left: 0,
            bottom: 0,
            right: 0,
        };
        let filled = view.fill_from(one, true, 1, true, true, &mut editing);
        assert!(!filled, "A2 {:?}", text_at(&view, 1, 0));
        assert_eq!(
            view.document.as_ref().expect("open").document.content,
            before
        );
        assert!(
            view.notice
                .as_deref()
                .is_some_and(|said| said.contains("A2")),
            "{:?}",
            view.notice
        );
    }

    #[test]
    fn a_filled_formula_is_not_checked() {
        let (mut view, mut editing) = ruled();
        assert!(view.commit(0, 2, "=\"pink\"", &mut editing));
        let one = Block {
            top: 0,
            left: 2,
            bottom: 0,
            right: 2,
        };
        assert!(
            view.fill_from(one, true, 1, false, true, &mut editing),
            "{:?}",
            view.notice
        );
    }

    #[test]
    fn an_empty_cell_in_a_paste_is_not_checked() {
        let (mut view, mut editing) = ruled();
        view.pick((1, 1));
        view.paste("1\t\t", &mut editing);
        assert_eq!(text_at(&view, 1, 1), "1", "{:?}", view.notice);
    }

    /// The grid and a person at it, a frame for each batch of events.
    struct Grid {
        ctx: egui::Context,
        view: SheetView,
        editing: Editing,
    }

    impl Grid {
        fn new() -> Self {
            let (view, editing) = opened();
            let ctx = egui::Context::default();
            let document = &view.document.as_ref().expect("open").document;
            let mut parts = vec![&document.content];
            parts.extend(document.styles_part.as_ref());
            ctx.set_fonts(odox_ui::fonts::for_document(&parts));
            let mut grid = Self { ctx, view, editing };
            grid.frame(Vec::new());
            grid
        }

        /// One frame, and what it says of the input method.
        fn frame(&mut self, events: Vec<Event>) -> Option<egui::output::IMEOutput> {
            let input = egui::RawInput {
                screen_rect: Some(Rect::from_min_size(pos2(0.0, 0.0), vec2(800.0, 600.0))),
                events,
                ..egui::RawInput::default()
            };
            let (view, editing) = (&mut self.view, &mut self.editing);
            let mut output = self.ctx.run_ui(input, |ui| view.grid(ui, 1.0, editing));
            output.textures_delta.clear();
            output.platform_output.ime
        }

        /// Type text, and give the editor it opens a frame to take the keys.
        fn typed(&mut self, text: &str) {
            self.frame(vec![Event::Text(text.to_owned())]);
            self.frame(Vec::new());
        }

        fn key(&mut self, key: Key) {
            self.frame(vec![Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            }]);
            self.frame(Vec::new());
        }

        fn line(&self) -> Option<&str> {
            self.view.editor.as_ref().map(|editor| editor.line.text())
        }
    }

    #[test]
    fn enter_writes_what_was_typed_and_moves_down_and_escape_leaves_the_cell() {
        let mut grid = Grid::new();
        grid.view.pick((1, 0));
        grid.typed("ab");
        grid.typed("c");
        assert_eq!(grid.line(), Some("abc"));
        grid.key(Key::Enter);
        assert_eq!(grid.line(), None);
        assert_eq!(text_at(&grid.view, 1, 0), "abc");
        assert_eq!(grid.view.selected, (2, 0));

        let before = text_at(&grid.view, 2, 0);
        grid.typed("x");
        grid.key(Key::Escape);
        assert_eq!(grid.line(), None);
        assert_eq!(text_at(&grid.view, 2, 0), before);

        grid.typed("y");
        grid.key(Key::Tab);
        assert_eq!(text_at(&grid.view, 2, 0), "y");
        assert_eq!(grid.view.selected, (2, 1));
    }

    #[test]
    fn what_an_input_method_composes_on_a_picked_cell_opens_it() {
        let preedit = |text: &str| {
            Event::Ime(egui::ImeEvent::Preedit {
                text: text.to_owned(),
                active_range_chars: None,
            })
        };
        let mut grid = Grid::new();
        grid.view.pick((1, 0));
        let mut left_on = Vec::new();
        left_on.push(grid.frame(vec![preedit("")]));
        assert_eq!(grid.line(), None, "nothing composed yet");
        left_on.push(grid.frame(vec![preedit("に")]));
        assert_eq!(grid.line(), Some(""), "in place of what the cell held");
        left_on.push(grid.frame(Vec::new()));
        assert!(
            grid.view
                .editor
                .as_ref()
                .is_some_and(|e| e.line.is_composing())
        );
        assert!(
            left_on
                .iter()
                .all(|ime| ime.is_some_and(|ime| !ime.should_interrupt_composition)),
            "the input method is not stopped as the cell opens"
        );
        grid.frame(vec![
            preedit(""),
            Event::Ime(egui::ImeEvent::Commit("二".to_owned())),
        ]);
        grid.key(Key::Enter);
        assert_eq!(text_at(&grid.view, 1, 0), "二");
    }

    #[test]
    fn a_click_on_another_cell_keeps_what_was_typed_and_what_was_being_composed() {
        let mut grid = Grid::new();
        grid.view.pick((1, 0));
        grid.typed("a");
        grid.frame(vec![Event::Ime(egui::ImeEvent::Preedit {
            text: "に".to_owned(),
            active_range_chars: Some(1..1),
        })]);
        assert_eq!(grid.line(), Some("a"), "not the cell's yet");
        let at = pos2(500.0, 400.0);
        let button = |pressed| Event::PointerButton {
            pos: at,
            button: egui::PointerButton::Primary,
            pressed,
            modifiers: egui::Modifiers::NONE,
        };
        grid.frame(vec![Event::PointerMoved(at)]);
        grid.frame(vec![button(true)]);
        grid.frame(vec![button(false)]);
        grid.frame(Vec::new());
        assert_eq!(grid.line(), None);
        assert_eq!(text_at(&grid.view, 1, 0), "aに");
        assert_ne!(grid.view.selected, (1, 0));
    }
}
