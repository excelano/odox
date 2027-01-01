//! Drawing an ODF body: the block renderer all three applications share.
//!
//! ODF's content model is the same in a text document, a spreadsheet cell and a
//! slide's text frame — `text:p`, `text:span`, `text:list`, `table:table`,
//! `draw:frame` — so this is written against that model and not against a format.
//! A text document hands it the body; a spreadsheet hands it a cell; a
//! presentation hands it a frame.
//!
//! What it does not do is paginate. A page layout says how wide a line may be and
//! that width is what it is given; page boxes, widows, floats and columns are
//! typesetting, and a reading view is what this draws.
//
// Author: David M. Anderson
// Built with AI assistance (Claude, Anthropic)

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;
use std::sync::Arc;

use eframe::egui::emath::TSTransform;
use eframe::egui::text_selection::accesskit_text::update_accesskit_for_text_widget;
use eframe::egui::{
    Align, Align2, Color32, ColorImage, Context, CursorIcon, Galley, Pos2, Rect, Response, Role,
    Sense, Stroke, StrokeKind, TextFormat, TextureHandle, TextureOptions, Ui, UiBuilder, Vec2,
    WidgetInfo, pos2,
    text::{CCursor, LayoutJob},
    text_selection::LabelSelectionState,
    vec2,
};
use egui_richedit::{Direction, DrawnLine, DrawnRun, Laid, OffsetMap, Order, ParagraphJob};
use odox_core::language::Languages;
use odox_core::{
    Border, Document, Element, Family, Gradient, Node, Ns, Offset, Properties, SMALL_CAPS, TabKind,
    TextAlign, TextProperties, Tiling, bidi,
    edit::{self, ListCounters},
};

use eframe::egui::epaint::text::ByteRangeExt as _;

use crate::find::Highlights;
use crate::flow_model::PageEditor;
use crate::format::{self, DEFAULT_SIZE};
use crate::i18n::{fill, t};
use crate::links;
use crate::note_popup::{self, NoteContent, NoteResponse};

/// Pictures already decoded, kept for as long as the document is open.
///
/// A failed decode is remembered as a failure, so that a picture in a format
/// nothing here reads is not decoded again on every frame.
#[derive(Default)]
pub struct Pictures {
    textures: HashMap<String, Option<TextureHandle>>,
    tiles: HashMap<String, Option<Tile>>,
    gradients: HashMap<(String, u32), TextureHandle>,
}

/// A picture made ready to fill a shape tile by tile.
pub struct Tile {
    /// One tile, or for tiles whose alternate rows or columns are moved, two
    /// rows or two columns of them, each moved as the second is; or for a
    /// picture placed once, the picture inside a clear border its edge
    /// stretches into.
    pub texture: TextureHandle,
    /// The picture's own size in pixels.
    pub pixels: [usize; 2],
}

impl Pictures {
    /// The texture for a picture the document refers to, decoding it once.
    pub fn get(
        &mut self,
        ctx: &Context,
        document: &Document,
        href: &str,
    ) -> Option<&TextureHandle> {
        if !self.textures.contains_key(href) {
            let texture = document
                .picture(href)
                .and_then(decode)
                .map(|image| ctx.load_texture(href, image, TextureOptions::LINEAR));
            self.textures.insert(href.to_owned(), texture);
        }
        self.textures.get(href).and_then(Option::as_ref)
    }

    /// The texture that fills a shape with a picture laid as `tiling` says,
    /// built once for each picture and way of laying it.
    pub fn tile(
        &mut self,
        ctx: &Context,
        document: &Document,
        href: &str,
        tiling: &Tiling,
    ) -> Option<&Tile> {
        let key = format!("{href}\n{}\n{:?}", tiling.repeat, tiling.offset);
        if !self.tiles.contains_key(&key) {
            let tile = document.picture(href).and_then(decode).map(|image| {
                let pixels = image.size;
                let (laid, options) = laid(&image, tiling);
                Tile {
                    texture: ctx.load_texture(&key, laid, options),
                    pixels,
                }
            });
            self.tiles.insert(key.clone(), tile);
        }
        self.tiles.get(&key).and_then(Option::as_ref)
    }

    /// A gradient drawn as a picture to stretch over a shape of `size`, for
    /// the styles whose colour does not run straight across it. The picture
    /// depends only on the shape's proportions, and one is kept for each.
    pub fn gradient(
        &mut self,
        ctx: &Context,
        name: &str,
        gradient: &Gradient,
        size: Vec2,
    ) -> &TextureHandle {
        const LONGEST: f32 = 256.0;
        let aspect = (size.x / size.y.max(f32::EPSILON)).clamp(1.0 / LONGEST, LONGEST);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let key = (name.to_owned(), (aspect * 100.0).round() as u32);
        self.gradients.entry(key).or_insert_with(|| {
            let drawn = if aspect >= 1.0 {
                vec2(LONGEST, LONGEST / aspect)
            } else {
                vec2(LONGEST * aspect, LONGEST)
            };
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let [width, height] = [
                drawn.x.ceil().max(2.0) as usize,
                drawn.y.ceil().max(2.0) as usize,
            ];
            let mut image = ColorImage::filled([width, height], Color32::TRANSPARENT);
            #[allow(clippy::cast_precision_loss)]
            for y in 0..height {
                for x in 0..width {
                    let point = ((x as f32 + 0.5), (y as f32 + 0.5));
                    let level = gradient.level(point, (width as f32, height as f32));
                    image.pixels[y * width + x] =
                        format::blend(gradient.start, gradient.end, level);
                }
            }
            ctx.load_texture(format!("gradient {name}"), image, TextureOptions::LINEAR)
        })
    }

    /// Forget every picture, for a window that has closed its document.
    pub fn clear(&mut self) {
        self.textures.clear();
        self.tiles.clear();
        self.gradients.clear();
    }
}

/// The picture as the texture a tiled fill samples: repeating, with a second
/// row or column moved where alternate ones are, or held inside a clear
/// border where the picture is placed once.
fn laid(image: &ColorImage, tiling: &Tiling) -> (ColorImage, TextureOptions) {
    let [width, height] = image.size;
    let at = |x: usize, y: usize| image.pixels[y * width + x];
    let moved = |fraction: f32, length: usize| {
        #[allow(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            clippy::cast_precision_loss
        )]
        let pixels = (fraction.rem_euclid(1.0) * length as f32).round() as usize;
        pixels % length.max(1)
    };
    if !tiling.repeat {
        let mut framed = ColorImage::filled([width + 2, height + 2], Color32::TRANSPARENT);
        for y in 0..height {
            for x in 0..width {
                framed.pixels[(y + 1) * (width + 2) + x + 1] = at(x, y);
            }
        }
        return (framed, TextureOptions::LINEAR);
    }
    let laid = match tiling.offset {
        None => image.clone(),
        Some(Offset::Rows(fraction)) => {
            let shift = moved(fraction, width);
            let mut laid = ColorImage::filled([width, height * 2], Color32::TRANSPARENT);
            for y in 0..height {
                for x in 0..width {
                    laid.pixels[y * width + x] = at(x, y);
                    laid.pixels[(y + height) * width + x] = at((x + width - shift) % width, y);
                }
            }
            laid
        }
        Some(Offset::Columns(fraction)) => {
            let shift = moved(fraction, height);
            let mut laid = ColorImage::filled([width * 2, height], Color32::TRANSPARENT);
            for y in 0..height {
                for x in 0..width {
                    laid.pixels[y * width * 2 + x] = at(x, y);
                    laid.pixels[y * width * 2 + width + x] = at(x, (y + height - shift) % height);
                }
            }
            laid
        }
    };
    (laid, TextureOptions::LINEAR_REPEAT)
}

pub(crate) fn decode(bytes: &[u8]) -> Option<ColorImage> {
    let decoded = image::load_from_memory(bytes).ok()?.to_rgba8();
    let size = [decoded.width() as usize, decoded.height() as usize];
    Some(ColorImage::from_rgba_unmultiplied(size, decoded.as_raw()))
}

/// A flow laid out upright where nothing of it is seen and drawn turned onto
/// a shape: the pointer is taken on the shape, and the page editor sees it
/// turned back into the upright layout.
#[derive(Clone)]
pub struct Turned {
    /// The shape's own response, which takes the clicks the upright
    /// paragraphs cannot.
    pub response: Response,
    /// Where the pointer is, turned back into the upright layout.
    pub pointer: Option<Pos2>,
}

/// A document's tracked changes, for a view to keep between frames.
#[derive(Default)]
pub struct Tracked {
    /// Each change by its id, with its author's place in the order the
    /// authors first appear in.
    by_id: HashMap<String, (edit::Change, usize)>,
}

impl Tracked {
    /// The changes a document's content, or its styles part, records.
    pub fn read(content: &Element) -> Self {
        let mut authors: Vec<Option<String>> = Vec::new();
        let by_id = edit::changes(content)
            .into_iter()
            .map(|change| {
                let author = authors
                    .iter()
                    .position(|a| *a == change.author)
                    .unwrap_or_else(|| {
                        authors.push(change.author.clone());
                        authors.len() - 1
                    });
                (change.id.clone(), (change, author))
            })
            .collect();
        Self { by_id }
    }

    /// Whether there are none.
    pub fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }
}

/// The state a run of blocks is drawn with.
pub struct Flow<'a> {
    /// The document, for its styles and its pictures.
    pub document: &'a Document,
    /// Pictures decoded so far.
    pub pictures: &'a mut Pictures,
    /// Which part of the page this is, where a view draws several whose
    /// paths begin at roots of their own, so that a box in one is not taken
    /// for the box at the same path in another.
    pub part: &'static str,
    /// Screen points per ODF point.
    pub zoom: f32,
    /// The colours to draw in where the document names none.
    pub palette: format::Palette,
    /// The heading, counted from zero in document order, to bring into view.
    ///
    /// Set by a panel that lists a document's headings. It is answered while the
    /// body is drawn, because the only moment a heading's position is known is
    /// the moment it is laid out.
    pub scroll_to_heading: Option<usize>,
    /// A place in the document to bring into view: a bookmark's name, or a
    /// heading's text written `Name|outline`. Answered while the body is drawn,
    /// for the same reason `scroll_to_heading` is.
    pub scroll_to_place: Option<String>,
    /// A place in the document that a link just followed asked for, for the
    /// view to set `scroll_to_place` to on the next frame.
    pub followed: Option<String>,
    /// A column edge dragged in edit mode and let go: the table's path, the
    /// column left of the edge, and the width it was dragged to, in points,
    /// for the view to give it.
    pub resized: Option<(Vec<usize>, usize, f32)>,
    /// A comment's box was used: the paragraph's path, the comment's place
    /// among the paragraph's comments, and what was done, for the view to
    /// do.
    pub noted: Option<(Vec<usize>, usize, NoteResponse)>,
    /// A footnote's or an endnote's box was used: the note's path, and what
    /// was done, for the view to do.
    pub note_done: Option<(Vec<usize>, NoteResponse)>,
    /// How many headings have been drawn this pass.
    headings_seen: usize,
    /// The page editor, which puts a caret in every paragraph under the root
    /// and paints them. Outside edit mode there is none.
    pub page: Option<&'a mut PageEditor>,
    /// The matches of a search, drawn behind the text they are in.
    pub find: Option<Highlights<'a>>,
    /// Whether text in the page can be dragged over to select it. Off on a
    /// slide in edit mode, where a drag moves the shape instead.
    pub selectable: bool,
    /// The style of the shape the flow is drawn in, under each paragraph's
    /// own, as [`Properties::in_shape`] lays them.
    pub under: Option<Rc<Properties>>,
    /// Where the flow is laid out upright and drawn turned onto a shape.
    pub turned: Option<Turned>,
    /// Whether formatting marks are drawn over the text ([`crate::marks`]).
    pub marks: bool,
    /// A tracked change's box was used: the change, and whether it is to be
    /// accepted, for the view to do.
    pub decided: Option<(String, bool)>,
    /// The paragraphs a slideshow's builds have not shown yet.
    veil: Veil,
    /// A word the spell check's menu replaced: the paragraph, the
    /// characters, and what to put there, for the view to do.
    pub corrected: Option<(Vec<usize>, Range<usize>, String)>,
    /// Where text in other languages begins in the paragraph being laid out,
    /// by drawn character, as its runs say.
    spoken: std::cell::RefCell<Vec<(usize, Languages)>>,
    /// The document's tracked changes, given by [`Self::track`] or read the
    /// first time a paragraph asks.
    tracked: std::cell::OnceCell<Rc<Tracked>>,
    /// Today, which a date that follows the day shows.
    today: (i64, i64, i64),
    /// The insertion the text being laid out is in, and its ink.
    inserting: std::cell::RefCell<Option<(String, Color32)>>,
    /// Where the flow is, as a path of child indices from the root, or from
    /// wherever [`Self::start_at`] said the root sits.
    path: Vec<usize>,
    /// Inside a frame anchored in a paragraph, which is reached by a clone
    /// and not by a path, or in the second and later copies of a repeated
    /// cell, whose copies share one path: nothing in either can be edited in
    /// place.
    detached: bool,
}

/// The paragraphs a flow lays out, so that the others keep their places, and
/// does not show.
#[derive(Default)]
struct Veil {
    /// Which they are, by identity: a repeated cell draws one several times,
    /// and a covered one not at all.
    over: Vec<*const Element>,
    /// Inside a veiled paragraph: laid out, and neither seen nor answering
    /// the pointer.
    hiding: bool,
}

/// A list label, ending just before the text begins at `start`, in the
/// gutter the list opened for it. Painting left of the paragraph's rectangle
/// is deliberate: the gutter is space the caller reserved and nothing else
/// draws there.
fn paint_label(ui: &Ui, label: &str, base: &TextFormat, start: Pos2, zoom: f32) {
    let mut label_job = LayoutJob::default();
    label_job.append(label, 0.0, base.clone());
    let label_galley = ui.ctx().fonts_mut(|fonts| fonts.layout_job(label_job));
    let x = start.x - label_galley.size().x - LABEL_GAP * zoom;
    ui.painter()
        .galley(pos2(x, start.y), label_galley, base.color);
}

impl<'a> Flow<'a> {
    /// A flow over a document, drawing at a zoom.
    pub fn new(document: &'a Document, pictures: &'a mut Pictures, zoom: f32) -> Self {
        Self {
            document,
            pictures,
            part: "",
            zoom,
            palette: format::Palette::default(),
            scroll_to_heading: None,
            scroll_to_place: None,
            followed: None,
            resized: None,
            noted: None,
            note_done: None,
            headings_seen: 0,
            page: None,
            find: None,
            selectable: true,
            under: None,
            turned: None,
            marks: false,
            decided: None,
            veil: Veil::default(),
            corrected: None,
            spoken: std::cell::RefCell::new(Vec::new()),
            tracked: std::cell::OnceCell::new(),
            inserting: std::cell::RefCell::new(None),
            today: crate::today(),
            path: Vec::new(),
            detached: false,
        }
    }

    /// Name where the root this flow draws sits under something larger, so
    /// that every path it reports and matches is from that larger root: a
    /// slide's label is drawn from the shape and edited from the page.
    pub fn start_at(&mut self, prefix: Vec<usize>) {
        self.path = prefix;
    }
}

/// How far each list level is indented, in ODF points.
const LIST_STEP: f32 = 18.0;
/// The space a list label is drawn in, left of its item's text.
const LIST_GUTTER: f32 = 20.0;
/// The gap between a label and the text it belongs to.
const LABEL_GAP: f32 = 5.0;

/// A paragraph's margins and first-line indent, in screen points.
struct Spacing {
    /// Space outside the paragraph's left edge.
    left: f32,
    /// Space outside its right edge.
    right: f32,
    /// The first line's extra indent, negative for a hanging one.
    indent: f32,
    /// Space above the paragraph.
    before: f32,
    /// Space below it.
    after: f32,
}

impl Spacing {
    fn of(properties: &odox_core::ParagraphProperties, zoom: f32) -> Self {
        let points = |length: Option<odox_core::Length>| {
            length.map_or(0.0, odox_core::Length::points) * zoom
        };
        Self {
            left: points(properties.margin.left),
            right: points(properties.margin.right),
            indent: points(properties.text_indent),
            before: points(properties.margin.top),
            after: points(properties.margin.bottom),
        }
    }
}

/// What a run of text inherits from the text it sits inside.
///
/// One argument rather than four, because a span inside a link inside a
/// paragraph passes all of them down together and they only ever travel as a set.
#[derive(Clone, Copy)]
struct Run<'a> {
    /// The character properties in force.
    inherited: &'a TextProperties,
    /// The size in points those properties resolve to, which is what a relative
    /// size inside this run is relative to.
    size: f32,
    /// What egui draws the run with.
    format: &'a TextFormat,
    /// The colours to use where the document names none.
    palette: format::Palette,
    /// How far it is raised off the baseline of the text it sits in, in
    /// screen points.
    rise: f32,
    /// Whether it is inside a link, which every run in it is drawn as.
    link: bool,
}

impl Flow<'_> {
    /// Draw every block under an element, in order.
    ///
    /// `width` is the space available in screen points, and is what a paragraph
    /// wraps to.
    pub fn blocks(&mut self, ui: &mut Ui, parent: &Element, width: f32) {
        let mut counters = ListCounters::default();
        self.blocks_with(ui, parent, width, &mut counters);
    }

    fn blocks_with(
        &mut self,
        ui: &mut Ui,
        parent: &Element,
        width: f32,
        counters: &mut ListCounters,
    ) {
        for (index, element) in parent.elements_indexed() {
            self.path.push(index);
            match () {
                () if element.is(&Ns::Text, "p") || element.is(&Ns::Text, "h") => {
                    self.paragraph(ui, element, width, None);
                }
                () if element.is(&Ns::Text, "list") => {
                    // Numbering belongs to a list, not to the body: a second
                    // list starts at one again unless it says it is continuing
                    // the one before it, which is what `text:continue-numbering`
                    // and `text:continue-list` are for.
                    let continues = element.attr(&Ns::Text, "continue-numbering") == Some("true")
                        || element.attr(&Ns::Text, "continue-list").is_some();
                    if !continues {
                        *counters = ListCounters::default();
                    }
                    self.list(ui, element, width, 0, None, counters);
                }
                () if element.is(&Ns::Table, "table") => self.table(ui, element, width),
                () if element.is(&Ns::Draw, "frame") => self.frame(ui, element, width),
                () if element.is(&Ns::Text, "soft-page-break") => self.page_break(ui, width),
                () if edit::is_block_container(element) => {
                    self.blocks_with(ui, element, width, counters);
                }
                () => {}
            }
            self.path.pop();
        }
    }

    /// The resolved style of a paragraph or heading.
    fn style_of(&self, element: &Element, family: &Family) -> Rc<Properties> {
        let name = element
            .attr(&Ns::Text, "style-name")
            .or_else(|| element.attr(&Ns::Table, "style-name"))
            .unwrap_or("Standard");
        self.document.styles.resolve(family, name)
    }

    /// A paragraph's style, over the shape's it is drawn in where there is one.
    fn paragraph_style(&self, element: &Element) -> Rc<Properties> {
        let properties = self.style_of(element, &Family::Paragraph);
        match &self.under {
            Some(shape) => std::rc::Rc::new(properties.in_shape(shape)),
            None => properties,
        }
    }

    /// Colour the matches of a search in a paragraph, and scroll to the current
    /// one when a search has just moved to it.
    fn show_matches(&self, ui: &Ui, galley: &mut Arc<Galley>, map: &OffsetMap, origin: Pos2) {
        let Some(find) = self.find.as_ref().filter(|_| !self.detached) else {
            return;
        };
        let hits = find.within(&self.path);
        if hits.is_empty() {
            return;
        }
        let at = |offset: usize| map.to_galley(offset.min(map.model_len()));
        for (range, current) in hits {
            let mut visuals = ui.visuals().clone();
            visuals.selection.bg_fill = format::match_fill(current);
            visuals.selection.stroke.color = Color32::BLACK;
            map.highlight(galley, &visuals, at(range.start)..at(range.end));
            if current && find.reveal() {
                let start = map.caret(galley, CCursor::new(at(range.start)));
                let end = map.caret(galley, CCursor::new(at(range.end)));
                ui.scroll_to_rect(
                    start.union(end).translate(origin.to_vec2()),
                    Some(Align::Center),
                );
            }
        }
    }

    /// A link under the pointer shows where it goes, and is followed by a click
    /// where the text is being read and by Ctrl and a click where it is being
    /// edited, a plain click there being how the caret is put down.
    #[allow(clippy::too_many_arguments)]
    fn follow_link(
        &mut self,
        ui: &Ui,
        response: &Response,
        links: &[(std::ops::Range<usize>, &str)],
        galley: &Galley,
        map: &OffsetMap,
        origin: Pos2,
        editing: bool,
    ) {
        let Some(pointer) = response
            .hover_pos()
            .or_else(|| response.interact_pointer_pos())
        else {
            return;
        };
        let Some(character) = map.character_at(galley, pointer - origin) else {
            return;
        };
        let offset = map.to_model(character);
        let Some(href) = links
            .iter()
            .find(|(range, _)| range.contains(&offset))
            .map(|&(_, href)| href)
        else {
            return;
        };
        let Some(target) = links::target(href) else {
            return;
        };
        let reaching = !editing || ui.input(|input| input.modifiers.command);
        if reaching {
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        if response.hovered() {
            response.clone().on_hover_text(href);
        }
        if reaching && response.clicked() {
            match target {
                links::Target::External(address) => links::open(ui.ctx(), address),
                links::Target::Within(place) => self.followed = Some(place.to_owned()),
            }
        }
    }

    /// Lay these paragraphs of what is drawn out without showing them.
    pub fn veil<'e>(&mut self, paragraphs: impl Iterator<Item = &'e Element>) {
        self.veil.over = paragraphs.map(std::ptr::from_ref).collect();
    }

    /// One paragraph or heading, with an optional list label drawn in its margin.
    fn paragraph(&mut self, ui: &mut Ui, element: &Element, width: f32, label: Option<&str>) {
        let veiled = self.veil.over.contains(&std::ptr::from_ref(element));
        let was = self.veil.hiding;
        self.veil.hiding = was || veiled;
        let opacity = ui.opacity();
        if self.veil.hiding {
            ui.set_opacity(0.0);
        }
        self.paragraph_drawn(ui, element, width, label);
        ui.set_opacity(opacity);
        self.veil.hiding = was;
    }

    fn paragraph_drawn(&mut self, ui: &mut Ui, element: &Element, width: f32, label: Option<&str>) {
        let properties = self.paragraph_style(element);
        let zoom = self.zoom;
        let size = format::size_of(&properties.text, DEFAULT_SIZE);

        let Spacing {
            left,
            right,
            indent,
            before,
            after,
        } = Spacing::of(&properties.paragraph, zoom);

        // The first line's indent may be negative — a hanging indent — and the
        // text then starts left of the rest of the paragraph, which is where a
        // list label goes.
        let body_width = (width - left - right).max(1.0);
        let wrap = (body_width - indent.max(0.0)).max(1.0);

        if before > 0.0 {
            ui.add_space(before);
        }

        let palette = self.palette;
        if let Some(fill) = properties.paragraph.background {
            self.palette = palette.on(format::color32(fill));
        }
        let base = format::text_format(&properties.text, DEFAULT_SIZE, zoom, self.palette);

        let (mut job, frames) = self.layout_job(element, &properties, &base, size, wrap);
        let edited = !self.detached && self.page.is_some();
        if edited {
            self.compose(&mut job);
        }
        let ground = self.palette;
        self.palette = palette;
        let leaders = place_tabs(ui, &mut job, &properties.paragraph, indent.max(0.0), zoom);
        let right_to_left = properties.paragraph.right_to_left == Some(true);
        let (galley, map) = lay_out_edited(ui, job, right_to_left);
        let height = galley.size().y;
        // Click and drag, and not merely hover: the selection plugin begins a
        // selection only on a response whose sense includes drag, which is what
        // `Label` adds to its own when it is selectable, and the click half is
        // what lets a double-click take a word and a triple-click a line.
        // Without the drag the pointer reaches the scroll area instead and
        // nothing is selected — measured, not read. The page editor selects
        // the same way, and on a slide in edit mode, where a drag moves the
        // shape, it takes clicks alone.
        let sense = if self.veil.hiding {
            Sense::hover()
        } else if self.selectable {
            Sense::click_and_drag()
        } else {
            Sense::click()
        };
        if properties.paragraph.break_before == Some(odox_core::Break::Page) {
            page_break(ui, width, zoom, self.palette.ink);
        }
        let (rect, response) = ui.allocate_exact_size(vec2(width, height), sense);

        if element.is(&Ns::Text, "h") {
            if self.scroll_to_heading == Some(self.headings_seen) {
                ui.scroll_to_rect(rect, Some(Align::TOP));
            }
            self.headings_seen += 1;
        }
        if let Some(place) = &self.scroll_to_place
            && holds_place(element, place)
        {
            ui.scroll_to_rect(rect, Some(Align::TOP));
        }

        if let Some(fill) = properties.paragraph.background {
            ui.painter().rect_filled(rect, 0.0, format::color32(fill));
        }
        paint_borders(ui, rect, &properties.paragraph.border, zoom, ground);

        // The anchor the galley was laid out around: its rows are positioned
        // relative to this, which is what makes a centred paragraph centre each
        // of its rows rather than its block.
        let anchor = match properties.paragraph.align.unwrap_or(TextAlign::Start) {
            TextAlign::Center => rect.left() + left + indent.max(0.0) + wrap / 2.0,
            TextAlign::End => rect.left() + left + indent.max(0.0) + wrap,
            _ => rect.left() + left + indent.max(0.0),
        };
        // Through the page editor in edit mode, and through egui's selection
        // plugin otherwise, rather than the painter: either is what lets a
        // person drag across the page and press Ctrl+C. Both paint the galley
        // themselves, at the same anchor the painter would have taken, so
        // alignment is untouched. Both are called for every paragraph and not
        // only the visible ones: the plugin drops a selection whose ends it did
        // not see this frame, and the editor moves Up and Down through where
        // each paragraph was drawn.
        let origin = pos2(anchor, rect.top());
        paint_leaders(ui, &leaders, origin, &base);
        if self.veil.hiding {
        } else {
            let over = self.marks
                || holds_change_mark(element)
                || element.descendant(&Ns::Office, "annotation").is_some()
                || element.descendant(&Ns::Text, "note").is_some();
            let kept =
                (over && ui.is_rect_visible(rect)).then(|| (Arc::clone(&galley), map.clone()));
            self.text(ui, element, &response, (galley, map), origin, &base, edited);
            if let Some(laid) = kept {
                self.over_text(ui, element, rect, laid, origin, ground.ink);
            }
        }

        if let Some(label) = label.filter(|_| !self.veil.hiding) {
            paint_label(ui, label, &base, pos2(rect.left() + left, rect.top()), zoom);
        }

        // Reached by a clone rather than by a path, so nothing inside is
        // edited in place.
        let was_detached = self.detached;
        self.detached = true;
        for frame in frames {
            let start = rect.left() + left;
            self.anchored_frame(ui, &frame, start, body_width, indent, &properties);
        }
        self.detached = was_detached;
        if after > 0.0 {
            ui.add_space(after);
        }
    }

    /// Under each word a dictionary for its language does not know, a red
    /// wave; a replacement chosen from its menu is for the view to make. A
    /// turned label's paragraphs are laid out where nothing is seen, so its
    /// own response takes the right click, under the id of the paragraph the
    /// pointer is over.
    fn spell(
        &mut self,
        ui: &mut Ui,
        response: &Response,
        (galley, map): (Arc<Galley>, OffsetMap),
        origin: Pos2,
    ) {
        if !ui.is_rect_visible(response.rect) {
            return;
        }
        crate::spell::Speller::shared().wake(ui.ctx());
        let spoken = self.spoken.borrow().clone();
        let drawn = galley.text();
        let wrong = crate::spell::wrong_in(drawn, &spoken, &map.atoms());
        let turned = self.turned.as_ref().and_then(|turned| {
            let pointer = turned.pointer.filter(|&at| response.rect.contains(at))?;
            let mut moved = turned.response.clone();
            moved.id = response.id;
            moved.rect = response.rect;
            moved.interact_rect = response.interact_rect;
            Some((moved, Some(pointer)))
        });
        let clicked = match &turned {
            Some((moved, pointer)) => (moved, *pointer),
            None => (response, response.interact_pointer_pos()),
        };
        if let Some((range, word)) = crate::spell::mark(
            ui,
            clicked,
            (&galley, &map, origin),
            drawn,
            &wrong,
            self.zoom,
        ) {
            let model = map.to_model(range.start)..map.to_model(range.end);
            if !model.is_empty() {
                self.corrected = Some((self.path.clone(), model, word));
            }
        }
    }

    /// A frame anchored in a paragraph whose text starts at `start`: as a
    /// character, where the paragraph's alignment puts its text; otherwise at
    /// the paragraph's start, which is `LibreOffice`'s `from-left` default, as
    /// `style:horizontal-pos` is not read.
    fn anchored_frame(
        &mut self,
        ui: &mut Ui,
        frame: &Element,
        start: f32,
        body_width: f32,
        indent: f32,
        properties: &Properties,
    ) {
        let (x, span, align) = if frame.attr(&Ns::Text, "anchor-type") == Some("as-char") {
            let first_line = indent.max(0.0);
            (
                start + first_line,
                (body_width - first_line).max(1.0),
                halign(properties.paragraph.align),
            )
        } else {
            (start, body_width, Align::Min)
        };
        let place = Rect::from_min_size(pos2(x, ui.cursor().top()), vec2(span, f32::INFINITY));
        ui.scope_builder(
            UiBuilder::new()
                .max_rect(place)
                .layout(eframe::egui::Layout::top_down(align)),
            |ui| self.frame(ui, frame, span),
        );
    }

    /// Draw a paragraph's text, through the page editor in edit mode and egui's
    /// selection otherwise, with its links. egui selects text only in the order
    /// it is written, so a paragraph drawn in another is not selectable there.
    #[allow(clippy::too_many_arguments)]
    fn text(
        &mut self,
        ui: &mut Ui,
        element: &Element,
        response: &Response,
        (galley, map): (Arc<Galley>, OffsetMap),
        origin: Pos2,
        base: &TextFormat,
        edited: bool,
    ) {
        let mut galley = galley;
        let spelled = edited.then(|| (Arc::clone(&galley), map.clone()));
        self.show_matches(ui, &mut galley, &map, origin);
        let readable = Arc::clone(&galley);
        let links = edit::links(element);
        let hit = (!links.is_empty()).then(|| (Arc::clone(&galley), map.clone()));
        if let Some(page) = self.page.as_deref_mut().filter(|_| edited) {
            let laid = Laid {
                galley,
                map,
                origin,
            };
            match &self.turned {
                Some(turned) => {
                    let mut moved = turned.response.clone();
                    moved.rect = response.rect;
                    moved.interact_rect = response.interact_rect;
                    page.paragraph_moved(ui, &moved, &self.path, laid, turned.pointer);
                }
                None => page.paragraph(ui, response, &self.path, laid),
            }
        } else if map.is_reordered() {
            ui.painter().galley(origin, galley, base.color);
        } else {
            LabelSelectionState::label_text_selection(
                ui,
                response,
                origin,
                galley,
                base.color,
                Stroke::NONE,
            );
        }

        expose(ui, response, element, &readable, origin, edited);

        if let Some((galley, map)) = hit {
            self.follow_link(ui, response, &links, &galley, &map, origin, edited);
        }
        if let Some(laid) = spelled {
            self.spell(ui, response, laid, origin);
        }
    }

    /// The layout job for a paragraph, and the frames anchored inside it,
    /// which are drawn after it.
    fn layout_job(
        &self,
        element: &Element,
        properties: &Properties,
        base: &TextFormat,
        size: f32,
        wrap: f32,
    ) -> (ParagraphJob, Vec<Element>) {
        let job = LayoutJob {
            wrap: eframe::egui::text::TextWrapping {
                max_width: wrap,
                ..Default::default()
            },
            halign: halign(properties.paragraph.align),
            justify: properties.paragraph.align == Some(TextAlign::Justify),
            ..LayoutJob::default()
        };
        let mut job = ParagraphJob::new(job);
        let mut frames = Vec::new();
        self.spoken.borrow_mut().clear();
        let run = Run {
            inherited: &properties.text,
            size,
            format: base,
            palette: self.palette,
            rise: rise_of(&properties.text, size, self.zoom),
            link: false,
        };
        self.runs(element, &run, &mut job, &mut frames);

        // An empty paragraph is a blank line and has to take its height, which an
        // empty layout job would not.
        if job.is_empty() {
            job.atom(" ", 0, base.clone());
        }
        if let Some(measure) = properties.paragraph.line_height {
            // A proportional line height is a proportion of each run's own
            // size, so a span set larger than its paragraph takes a taller
            // line; an absolute one is the same for every run.
            for format in job.formats_mut() {
                let own = format.font_id.size / self.zoom;
                format.line_height = Some(measure.resolve(own) * self.zoom);
            }
        }
        (job, frames)
    }

    /// Put what an input method is composing in the paragraph among its text.
    fn compose(&self, job: &mut ParagraphJob) {
        let Some((offset, text)) = self
            .page
            .as_deref()
            .and_then(|page| page.composing(&self.path))
            .filter(|(_, text)| !text.is_empty())
        else {
            return;
        };
        let before = job.drawn_len();
        let at = job.compose(offset, text);
        let added = job.drawn_len() - before;
        for (start, _) in self.spoken.borrow_mut().iter_mut() {
            if *start > 0 && *start >= at {
                *start += added;
            }
        }
    }

    /// Append the text of a paragraph's children to a layout job.
    ///
    /// Anything that is not text is either resolved into characters — ODF spells
    /// out runs of spaces, tabs and line breaks rather than writing them
    /// literally — or collected to be drawn after the paragraph, which is what
    /// happens to a picture anchored inside one.
    ///
    /// Each piece is recorded against the characters [`edit::text`] gives the
    /// paragraph, so that a caret placed in what is drawn lands in the text an
    /// edit changes: where the two differ, as a tab drawn as spaces or a field
    /// drawn as its value, the piece is an atom the caret steps over.
    fn runs(
        &self,
        parent: &Element,
        run: &Run<'_>,
        job: &mut ParagraphJob,
        frames: &mut Vec<Element>,
    ) {
        let Run {
            inherited,
            size,
            format,
            palette,
            rise,
            link,
        } = *run;
        let mut small = format.clone();
        small.font_id.size *= SMALL_CAPS;
        let put = |job: &mut ParagraphJob, shown: &str, model_len: usize| {
            let mut spoken = self.spoken.borrow_mut();
            if spoken.last().map(|(_, languages)| languages) != Some(&inherited.languages) {
                spoken.push((job.drawn_len(), inherited.languages.clone()));
            }
            drop(spoken);
            let same_length = shown.chars().count() == model_len;
            for (piece, drawn_small) in inherited.cased(shown) {
                let plain = if drawn_small { &small } else { format };
                let tinted = self
                    .inserting
                    .borrow()
                    .as_ref()
                    .map(|(_, ink)| inserted(plain, *ink));
                let format = tinted.as_ref().unwrap_or(plain);
                if same_length {
                    job.text(&piece, format.clone());
                } else {
                    job.atom(&piece, model_len, format.clone());
                }
            }
        };
        for child in &parent.children {
            job.set_rise(rise);
            match child {
                Node::Text(text) | Node::CData(text) => put(job, text, text.chars().count()),
                Node::Comment(_) | Node::ProcessingInstruction(_) => {}
                Node::Element(element) => {
                    if element.is(&Ns::Text, "s") {
                        let count = element.attr_usize(&Ns::Text, "c").unwrap_or(1);
                        put(job, &" ".repeat(count.min(256)), count);
                    } else if element.is(&Ns::Text, "tab") {
                        job.tab(format.clone());
                    } else if element.is(&Ns::Text, "line-break") {
                        put(job, "\n", 1);
                    } else if element.is(&Ns::Text, "span") || element.is(&Ns::Text, "a") {
                        let link = link || element.is(&Ns::Text, "a");
                        let style = self.style_of(element, &Family::Text);
                        let merged = style.text.over(inherited);
                        let inner_size = format::size_of(&merged, size);
                        let inner = if link {
                            format::link_format(&merged, size, self.zoom, palette)
                        } else {
                            format::text_format(&merged, size, self.zoom, palette)
                        };
                        let run = Run {
                            inherited: &merged,
                            size: inner_size,
                            format: &inner,
                            palette,
                            rise: rise_of(&merged, inner_size, self.zoom),
                            link,
                        };
                        self.runs(element, &run, job, frames);
                    } else if element.is(&Ns::Draw, "frame") {
                        frames.push(element.clone());
                    } else if self.change_mark(element, format, job) {
                    } else if element.is(&Ns::Text, "note") {
                        // The citation is part of the text; the body is a
                        // footnote and belongs at the foot of a page this view
                        // does not have.
                        if let Some(citation) = element.child(&Ns::Text, "note-citation") {
                            let mut raised = format.clone();
                            raised.font_id.size *= 0.7;
                            job.set_rise(odox_core::Position::SUPER.rise * size * self.zoom);
                            job.atom(&citation.plain_text(), 0, raised);
                        }
                    } else if element.is(&Ns::Text, "ruby-text") {
                        job.atom(&edit::ruby_shown(element), 0, format.clone());
                    } else if edit::is_inline_passthrough(element) {
                        self.passthrough(element, run, job, frames);
                    }
                }
            }
        }
    }

    /// A list, and the lists nested inside it.
    fn list(
        &mut self,
        ui: &mut Ui,
        element: &Element,
        width: f32,
        level: usize,
        inherited_style: Option<&str>,
        counters: &mut ListCounters,
    ) {
        let style_name = element
            .attr(&Ns::Text, "style-name")
            .or(inherited_style)
            .unwrap_or_default()
            .to_owned();
        // The indent is absolute rather than relative, because a nested list is
        // drawn by a recursive call and not inside an indented region: a level
        // knows how deep it is and puts itself there.
        #[allow(clippy::cast_precision_loss)]
        let indent = LIST_STEP * self.zoom * (level as f32 + 1.0);
        let gutter = LIST_GUTTER * self.zoom;

        for (item_index, item) in element.elements_indexed() {
            let numbered = item.is(&Ns::Text, "list-item");
            if !numbered && !item.is(&Ns::Text, "list-header") {
                continue;
            }
            self.path.push(item_index);
            let label = if numbered {
                let level_style = self.level_style(&style_name, level);
                counters.count(item, level, level_style.as_ref());
                counters.label(level, |at| self.level_style(&style_name, at))
            } else {
                // A list header is the paragraph a list may begin with, and it
                // is not numbered and does not count.
                String::new()
            };

            let mut first = true;
            for (block_index, block) in item.elements_indexed() {
                self.path.push(block_index);
                if block.is(&Ns::Text, "list") {
                    self.list(ui, block, width, level + 1, Some(&style_name), counters);
                    self.path.pop();
                    continue;
                }
                let on_this_block = if first && !label.is_empty() {
                    Some(label.as_str())
                } else {
                    None
                };
                if block.is(&Ns::Text, "p") || block.is(&Ns::Text, "h") {
                    first = false;
                    // The label is drawn in the gutter this space opens, left
                    // of where the text begins, so that a wide label crowds the
                    // indent rather than the first word.
                    ui.horizontal_top(|ui| {
                        ui.add_space(indent + gutter);
                        self.paragraph(ui, block, width - indent - gutter, on_this_block);
                    });
                } else if block.is(&Ns::Table, "table") {
                    first = false;
                    ui.horizontal_top(|ui| {
                        ui.add_space(indent + gutter);
                        self.table(ui, block, width - indent - gutter);
                    });
                } else if block.is(&Ns::Draw, "frame") {
                    first = false;
                    ui.horizontal_top(|ui| {
                        ui.add_space(indent + gutter);
                        self.frame(ui, block, width - indent - gutter);
                    });
                }
                self.path.pop();
            }
            self.path.pop();
        }
    }

    /// The level style of a list, which says whether the level is numbered or
    /// bulleted and how.
    fn level_style(&self, list_style: &str, level: usize) -> Option<Element> {
        let style = self.document.styles.list_style(list_style)?;
        style
            .elements()
            .find(|e| e.attr_usize(&Ns::Text, "level") == Some(level + 1))
            .cloned()
    }

    /// A table, drawn as a grid of cells with the document's own widths.
    fn table(&mut self, ui: &mut Ui, table: &Element, width: f32) {
        let columns = column_widths(self.document, table, width, self.zoom);
        if columns.is_empty() {
            return;
        }
        ui.add_space(4.0 * self.zoom);
        let (left, top) = (ui.cursor().left(), ui.cursor().top());
        self.rows(ui, table, &columns);
        if self.page.is_some() && !self.detached {
            self.column_edges(ui, &columns, left, top, ui.cursor().top());
        }
        ui.add_space(4.0 * self.zoom);
    }

    /// The edges between a table's columns, which a drag moves: a guide while
    /// the pointer is down, and the width asked for in `resized` once it is
    /// let go.
    fn column_edges(&mut self, ui: &Ui, columns: &[f32], left: f32, top: f32, bottom: f32) {
        let mut x = left;
        for (column, width) in columns
            .iter()
            .enumerate()
            .take(columns.len().saturating_sub(1))
        {
            let start = x;
            x += width;
            let edge = Rect::from_x_y_ranges(x - 3.0..=x + 3.0, top..=bottom);
            let id = ui
                .scope_id()
                .with(("column-edge", self.path.clone(), column));
            let response = ui.interact(edge, id, Sense::drag());
            if response.hovered() || response.dragged() {
                ui.ctx().set_cursor_icon(CursorIcon::ResizeHorizontal);
            }
            let Some(pointer) = ui.input(|input| input.pointer.interact_pos()) else {
                continue;
            };
            if response.dragged() {
                let stroke = Stroke::new(1.0, self.palette.ink.gamma_multiply(0.6));
                ui.painter().vline(pointer.x, top..=bottom, stroke);
            }
            if response.drag_stopped() {
                self.resized = Some((self.path.clone(), column, (pointer.x - start) / self.zoom));
            }
        }
    }

    fn rows(&mut self, ui: &mut Ui, parent: &Element, columns: &[f32]) {
        for (index, element) in parent.elements_indexed() {
            self.path.push(index);
            if element.is(&Ns::Table, "table-row") {
                self.row(ui, element, columns);
            } else if element.is(&Ns::Table, "table-header-rows")
                || element.is(&Ns::Table, "table-rows")
                || element.is(&Ns::Table, "table-row-group")
            {
                self.rows(ui, element, columns);
            }
            self.path.pop();
        }
    }

    fn row(&mut self, ui: &mut Ui, row: &Element, columns: &[f32]) {
        // The backgrounds and the borders have to be painted behind the text, and
        // the row's height is only known once the text is laid out, so the shapes
        // are reserved now and filled in after.
        let reserved = ui.painter().add(eframe::egui::Shape::Noop);
        let mut painted = Vec::new();

        let response = ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = 0.0;
            let mut column = 0usize;
            for (cell_index, cell) in row.elements_indexed() {
                let covered = cell.is(&Ns::Table, "covered-table-cell");
                if !covered && !cell.is(&Ns::Table, "table-cell") {
                    continue;
                }
                let repeat = cell
                    .attr_usize(&Ns::Table, "number-columns-repeated")
                    .unwrap_or(1)
                    .max(1);
                let spanned = cell
                    .attr_usize(&Ns::Table, "number-columns-spanned")
                    .unwrap_or(1)
                    .max(1);
                for copy in 0..repeat {
                    // The width covers every column the cell spans; the position
                    // advances by one. ODF writes a `table:covered-table-cell`
                    // for each further column a span reaches, so advancing by the
                    // span here as well would count those columns twice and push
                    // the rest of the row off the end of the table.
                    let width: f32 = columns
                        .iter()
                        .skip(column)
                        .take(spanned)
                        .sum::<f32>()
                        .max(8.0);
                    if !covered {
                        let properties = self.style_of(cell, &Family::TableCell);
                        let padding = properties
                            .cell
                            .padding
                            .left
                            .map_or(2.0, odox_core::Length::points)
                            * self.zoom;
                        let inner = ui
                            .allocate_ui_with_layout(
                                vec2(width, 0.0),
                                eframe::egui::Layout::top_down(Align::Min),
                                |ui| {
                                    ui.add_space(padding);
                                    ui.set_min_width(width);
                                    ui.set_max_width(width);
                                    let content = (width - padding * 2.0).max(8.0);
                                    self.path.push(cell_index);
                                    let was_detached = self.detached;
                                    self.detached |= copy > 0;
                                    let palette = self.palette;
                                    if let Some(fill) = properties.cell.background {
                                        self.palette = palette.on(format::color32(fill));
                                    }
                                    ui.horizontal_top(|ui| {
                                        ui.add_space(padding);
                                        ui.vertical(|ui| {
                                            ui.set_max_width(content);
                                            self.blocks(ui, cell, content);
                                        });
                                    });
                                    self.palette = palette;
                                    self.detached = was_detached;
                                    self.path.pop();
                                    ui.add_space(padding);
                                },
                            )
                            .response
                            .rect;
                        painted.push((inner, properties));
                    }
                    column += 1;
                }
            }
        });

        let row_rect = response.response.rect;
        let mut shapes = Vec::new();
        for (rect, properties) in painted {
            let cell_rect = Rect::from_min_max(
                pos2(rect.left(), row_rect.top()),
                pos2(rect.right(), row_rect.bottom()),
            );
            let mut palette = self.palette;
            if let Some(fill) = properties.cell.background {
                let fill = format::color32(fill);
                shapes.push(eframe::egui::Shape::rect_filled(cell_rect, 0.0, fill));
                palette = palette.on(fill);
            }
            for (from, to, stroke) in
                border_lines(cell_rect, &properties.cell.border, self.zoom, palette)
            {
                shapes.push(eframe::egui::Shape::line_segment([from, to], stroke));
            }
        }
        ui.painter().set(reserved, eframe::egui::Shape::Vec(shapes));
    }

    /// A frame: a box with a picture, a text box or an object in it.
    ///
    /// Public because a slide reaches it directly. Everywhere else a frame is
    /// found among a parent's children by [`Self::blocks`], but a shape on a
    /// slide *is* the frame, and asking `blocks` to draw it would look inside it
    /// for blocks and find a `draw:image`, which is not one.
    pub fn frame(&mut self, ui: &mut Ui, frame: &Element, width: f32) {
        let zoom = self.zoom;
        let declared = |local: &str| {
            frame
                .attr(&Ns::Svg, local)
                .and_then(odox_core::Length::parse)
                .map(|l| l.points() * zoom)
        };

        // A frame states its picture more than once where the producer had more
        // than one rendering of it — an SVG and then a PNG of the same drawing,
        // which is how the presentation templates carry their decorations — in
        // the producer's order of preference. The first one that decodes is the
        // answer, so a reader of two formats still draws a template that
        // prefers a third.
        let found = frame
            .elements()
            .filter(|child| child.is(&Ns::Draw, "image"))
            .find_map(|image| {
                let href = image.attr(&Ns::Xlink, "href")?.to_owned();
                self.pictures
                    .get(ui.ctx(), self.document, &href)
                    .map(|texture| (texture.id(), texture.size()))
            });
        if let Some((id, [pixels_wide, pixels_high])) = found {
            #[allow(clippy::cast_precision_loss)]
            let aspect = if pixels_wide == 0 {
                1.0
            } else {
                pixels_high as f32 / pixels_wide as f32
            };
            let w = declared("width").unwrap_or(width).min(width);
            let h = declared("height").unwrap_or(w * aspect);
            let size = vec2(w, h);
            ui.add(eframe::egui::Image::new((id, size)).fit_to_exact_size(size));
            return;
        }

        // A text box draws the blocks inside it; anything else — an embedded
        // object, a chart, a formula — is a box the size the document asked for,
        // so that the page does not silently lose the space it occupied.
        if let Some((box_index, box_)) = frame
            .elements_indexed()
            .find(|(_, e)| e.is(&Ns::Draw, "text-box"))
        {
            let w = declared("width").unwrap_or(width).min(width);
            ui.allocate_ui_with_layout(
                vec2(w, 0.0),
                eframe::egui::Layout::top_down(Align::Min),
                |ui| {
                    ui.set_max_width(w);
                    eframe::egui::Frame::group(ui.style()).show(ui, |ui| {
                        self.path.push(box_index);
                        self.blocks(ui, box_, w - 16.0 * zoom);
                        self.path.pop();
                    });
                },
            );
            return;
        }

        let w = declared("width").unwrap_or(width).min(width);
        let h = declared("height").unwrap_or(48.0 * zoom);
        let (rect, _) = ui.allocate_exact_size(vec2(w, h), Sense::hover());
        ui.painter().rect_stroke(
            rect,
            2.0,
            Stroke::new(1.0, self.palette.ink.gamma_multiply(0.3)),
            StrokeKind::Inside,
        );
    }

    /// Where the document says a page ended.
    ///
    /// Not a page: this view does not paginate, and drawing the break the
    /// producer recorded is how a reader sees that the document has them.
    fn page_break(&mut self, ui: &mut Ui, width: f32) {
        ui.add_space(8.0 * self.zoom);
        let (rect, _) = ui.allocate_exact_size(vec2(width, 1.0), Sense::hover());
        ui.painter().hline(
            rect.x_range(),
            rect.center().y,
            Stroke::new(1.0, self.palette.ink.gamma_multiply(0.3)),
        );
        ui.add_space(8.0 * self.zoom);
    }
}

/// How far a run with these properties is raised off the baseline of the
/// text it sits in, whose size is `size`, in screen points.
fn rise_of(properties: &TextProperties, size: f32, zoom: f32) -> f32 {
    properties
        .position
        .map_or(0.0, |position| position.rise * size * zoom)
}

/// Where a paragraph's alignment puts what it holds across a line.
fn halign(align: Option<TextAlign>) -> Align {
    match align.unwrap_or(TextAlign::Start) {
        TextAlign::Center => Align::Center,
        TextAlign::End => Align::Max,
        _ => Align::Min,
    }
}

/// Which edge of a cell a border belongs to.
#[derive(Clone, Copy)]
enum Edge {
    Left,
    Right,
    Top,
    Bottom,
}

fn edges(rect: Rect) -> [(Edge, Pos2, Pos2); 4] {
    [
        (Edge::Left, rect.left_top(), rect.left_bottom()),
        (Edge::Right, rect.right_top(), rect.right_bottom()),
        (Edge::Top, rect.left_top(), rect.right_top()),
        (Edge::Bottom, rect.left_bottom(), rect.right_bottom()),
    ]
}

fn edge_of(borders: &odox_core::Edges<Border>, edge: Edge) -> Option<Border> {
    match edge {
        Edge::Left => borders.left,
        Edge::Right => borders.right,
        Edge::Top => borders.top,
        Edge::Bottom => borders.bottom,
    }
}

impl Flow<'_> {
    /// A tracked change by its id, with the ink of its author.
    fn tracked(&self, id: &str) -> Option<(&edit::Change, Color32)> {
        const LIGHT: [[u8; 3]; 5] = [
            [0x2a, 0x60, 0x99],
            [0xc9, 0x21, 0x1e],
            [0x15, 0x84, 0x66],
            [0x80, 0x00, 0x80],
            [0xb8, 0x5c, 0x00],
        ];
        const DARK: [[u8; 3]; 5] = [
            [0x72, 0x9f, 0xcf],
            [0xff, 0x80, 0x80],
            [0x8a, 0xe2, 0x34],
            [0xd6, 0x9e, 0xf0],
            [0xff, 0xbf, 0x60],
        ];
        let (change, author) = self
            .tracked
            .get_or_init(|| Rc::new(Tracked::read(&self.document.content)))
            .by_id
            .get(id)?;
        let dark = self.palette.paper.intensity() < 0.5;
        let inks = if dark { DARK } else { LIGHT };
        let [r, g, b] = inks[author % inks.len()];
        Some((change, Color32::from_rgb(r, g, b)))
    }

    /// Draw with tracked changes read already, rather than read them from the
    /// document when a paragraph asks.
    pub fn track(&mut self, tracked: Rc<Tracked>) {
        self.tracked = std::cell::OnceCell::from(tracked);
    }

    /// Draw a mark or a field. A mark's contents are the paragraph's text; a
    /// field is one character of it drawn as its value, in the case its span
    /// asks for, shaded faintly, and a date that follows the day shows
    /// today's.
    fn passthrough(
        &self,
        element: &Element,
        run: &Run<'_>,
        job: &mut ParagraphJob,
        frames: &mut Vec<Element>,
    ) {
        if !edit::is_field(element) {
            self.runs(element, run, job, frames);
            return;
        }
        let mut shaded = self
            .inserting
            .borrow()
            .as_ref()
            .map_or_else(|| run.format.clone(), |(_, ink)| inserted(run.format, *ink));
        shaded.background = run.palette.ink.gamma_multiply(0.12);
        let value = odox_core::doc::date_shown(element, self.today, &self.document.styles)
            .unwrap_or_else(|| element.plain_text());
        let shown: String = run
            .inherited
            .cased(&value)
            .into_iter()
            .map(|(piece, _)| piece)
            .collect();
        job.atom(&shown, 1, shaded);
    }

    /// Draw a tracked change's mark, answering whether the element was one:
    /// the start or end of an insertion sets or clears the ink the text
    /// between is drawn in, and a deletion's text is drawn struck through,
    /// adding nothing to the paragraph's.
    fn change_mark(&self, element: &Element, format: &TextFormat, job: &mut ParagraphJob) -> bool {
        let change = || {
            element
                .attr(&Ns::Text, "change-id")
                .and_then(|id| self.tracked(id))
        };
        if element.is(&Ns::Text, "change-start") {
            if let Some((change, ink)) = change()
                && change.kind == edit::ChangeKind::Insertion
            {
                *self.inserting.borrow_mut() = Some((change.id.clone(), ink));
            }
        } else if element.is(&Ns::Text, "change-end") {
            let mut inserting = self.inserting.borrow_mut();
            if inserting.as_ref().map(|(id, _)| id.as_str()) == element.attr(&Ns::Text, "change-id")
            {
                *inserting = None;
            }
        } else if element.is(&Ns::Text, "change") {
            if let Some((change, ink)) = change()
                && let Some(deleted) = &change.deleted
            {
                let mut struck = format.clone();
                struck.color = ink;
                struck.strikethrough = Stroke::new(1.0 * self.zoom, ink);
                job.atom(&deleted.replace('\n', " \u{b6} "), 0, struck);
            }
        } else {
            return false;
        }
        true
    }

    /// A paragraph's tracked changes: a box beside each, under the pointer,
    /// with who made it and when, and in edit mode Accept and Reject.
    fn changes(
        &mut self,
        ui: &Ui,
        paragraph: &Element,
        (galley, map): (&Galley, &OffsetMap),
        origin: Pos2,
    ) {
        let at_offset = |offset: usize| map.to_galley(offset.min(map.model_len()));
        let around =
            |from: usize, to: usize| bounds(galley, map, from..to).translate(origin.to_vec2());
        let mut starts: HashMap<String, usize> = HashMap::new();
        let mut found: Vec<(String, Rect)> = Vec::new();
        for (at, kind, id) in edit::change_marks(paragraph) {
            match kind {
                "start" => {
                    starts.insert(id, at);
                }
                "end" => {
                    let from = starts.remove(&id).unwrap_or(0);
                    found.push((id, around(at_offset(from), at_offset(at))));
                }
                _ => {
                    let shown = self
                        .tracked(&id)
                        .and_then(|(c, _)| c.deleted.as_ref())
                        .map_or(0, |d| d.chars().count() + 2);
                    let start = at_offset(at);
                    found.push((id, around(start, start + shown)));
                }
            }
        }
        let end = edit::text(paragraph).chars().count();
        for (id, from) in starts {
            found.push((id, around(at_offset(from), at_offset(end))));
        }
        let editable = self.page.is_some() && !self.detached;
        for (id, rect) in found {
            let Some(change) = self.tracked(&id).map(|(change, _)| change.clone()) else {
                continue;
            };
            let what = match change.kind {
                edit::ChangeKind::Insertion => t("Inserted"),
                edit::ChangeKind::Deletion => t("Deleted"),
                edit::ChangeKind::Format => t("Formatted"),
            };
            let header = [
                what.to_owned(),
                change.author.unwrap_or_default(),
                change.date.unwrap_or_default().replace('T', " "),
            ]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" \u{b7} ");
            let content = NoteContent {
                header,
                text: String::new(),
            };
            let key =
                eframe::egui::Id::unique(("odox-change", self.part, self.path.clone(), id.clone()));
            let wanted = ui.rect_contains_pointer(rect);
            if let Some(accept) = note_popup::change(ui, rect, key, &content, wanted, editable) {
                self.decided = Some((id, accept));
            }
        }
    }

    /// What is drawn over a paragraph's text once it is laid out: the
    /// formatting marks where they are shown, and its comments.
    fn over_text(
        &mut self,
        ui: &Ui,
        element: &Element,
        rect: Rect,
        (galley, map): (Arc<Galley>, OffsetMap),
        origin: Pos2,
        ink: Color32,
    ) {
        if self.marks {
            let flat = odox_core::edit::text(element);
            crate::marks::paint(ui, &galley, &map, origin, &flat, ink);
        }
        if element.descendant(&Ns::Office, "annotation").is_some() {
            self.comments(ui, element, rect, (&galley, &map), origin);
        }
        if element.descendant(&Ns::Text, "note").is_some() {
            self.notes(ui, element, (&galley, &map), origin);
        }
        if holds_change_mark(element) {
            self.changes(ui, element, (&galley, &map), origin);
        }
    }

    /// A paragraph's footnotes and endnotes: each one's text in a box beside
    /// its citation while the citation is under the pointer or the caret is
    /// at it, editable where the page is.
    fn notes(
        &mut self,
        ui: &Ui,
        paragraph: &Element,
        (galley, map): (&Galley, &OffsetMap),
        origin: Pos2,
    ) {
        let caret = self
            .page
            .as_ref()
            .and_then(|page| page.selection())
            .filter(|selection| selection.focus.paragraph == self.path)
            .map(|selection| selection.focus.offset);
        let mut before = (usize::MAX, 0);
        for (at, path) in edit::notes_in(paragraph) {
            let Some(note) = paragraph.at(&path) else {
                continue;
            };
            let citation = note
                .child(&Ns::Text, "note-citation")
                .map(Element::plain_text)
                .unwrap_or_default();
            // Citations at one place are drawn one after another there.
            let shown_before = if before.0 == at { before.1 } else { 0 };
            before = (at, shown_before + citation.chars().count());
            let start = map.to_galley(at.min(map.model_len())) + shown_before;
            let anchor = bounds(galley, map, start..start + citation.chars().count())
                .translate(origin.to_vec2());
            let header = if note.attr(&Ns::Text, "note-class") == Some("endnote") {
                fill(t("Endnote {number}"), &[("number", &citation)])
            } else {
                fill(t("Footnote {number}"), &[("number", &citation)])
            };
            let content = NoteContent {
                header,
                text: edit::note_text(note),
            };
            let at_caret = caret == Some(at);
            let editable = self.page.is_some() && !self.detached;
            let opened = editable && at_caret && content.text.is_empty();
            let wanted = ui.rect_contains_pointer(anchor) || at_caret;
            let id =
                eframe::egui::Id::unique(("odox-note", self.part, self.path.clone(), path.clone()));
            if let Some(done) = note_popup::show(ui, anchor, id, &content, wanted, opened, editable)
            {
                self.note_done = Some(([self.path.as_slice(), &path].concat(), done));
            }
        }
    }

    /// A paragraph's comments: a mark in the margin beside each, its range
    /// tinted, and its box while the mark is under the pointer or the caret
    /// is at it, editable where the page is.
    fn comments(
        &mut self,
        ui: &Ui,
        paragraph: &Element,
        rect: Rect,
        (galley, map): (&Galley, &OffsetMap),
        origin: Pos2,
    ) {
        let amber = Color32::from_rgb(0xf2, 0xb7, 0x05);
        let caret = self
            .page
            .as_ref()
            .and_then(|page| page.selection())
            .filter(|selection| selection.focus.paragraph == self.path)
            .map(|selection| selection.focus.offset);
        let at_offset = |offset: usize| map.to_galley(offset.min(map.model_len()));
        for (index, (at, note)) in edit::annotations_in(paragraph).into_iter().enumerate() {
            let here = map
                .caret(galley, CCursor::new(at_offset(at)))
                .translate(origin.to_vec2());
            if let Some(end) = note.end {
                for tint in map.spans(galley, at_offset(at)..at_offset(end)) {
                    let tint = tint.translate(origin.to_vec2());
                    ui.painter()
                        .rect_filled(tint, 0.0, amber.gamma_multiply(0.25));
                }
            }
            ui.painter().vline(
                here.left(),
                here.y_range(),
                Stroke::new(1.5 * self.zoom, amber),
            );
            let mark = Rect::from_min_size(
                pos2(rect.right() + 4.0 * self.zoom, here.top()),
                vec2(8.0, 10.0) * self.zoom,
            );
            ui.painter().rect_filled(mark, 2.0, amber);
            let id =
                eframe::egui::Id::unique(("odox-comment", self.part, self.path.clone(), index));
            let hovered = ui.rect_contains_pointer(mark);
            let at_caret =
                caret.is_some_and(|c| c == at || note.end.is_some_and(|e| at <= c && c <= e));
            let header = [
                note.author.clone().unwrap_or_default(),
                note.date.clone().unwrap_or_default().replace('T', " "),
            ]
            .into_iter()
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" \u{b7} ");
            let content = NoteContent {
                header,
                text: note.text,
            };
            let editable = self.page.is_some() && !self.detached;
            let opened = editable && at_caret && content.text.is_empty();
            let wanted = hovered || at_caret;
            let done = note_popup::show(ui, mark, id, &content, wanted, opened, editable);
            if let Some(done) = done {
                self.noted = Some((self.path.clone(), index, done));
            }
        }
    }
}

/// Whether a paragraph holds a tracked change's mark.
fn holds_change_mark(paragraph: &Element) -> bool {
    ["change", "change-start", "change-end"]
        .into_iter()
        .any(|local| paragraph.descendant(&Ns::Text, local).is_some())
}

/// A format tinted as inserted text: in its author's ink, underlined.
fn inserted(format: &TextFormat, ink: Color32) -> TextFormat {
    let mut tinted = format.clone();
    tinted.color = ink;
    tinted.underline = Stroke::new(1.0, ink);
    tinted
}

/// Where a page break begins the next paragraph: the window does not
/// paginate, so a dashed rule across the page with a faint label stands for
/// the page's end.
fn page_break(ui: &mut Ui, width: f32, zoom: f32, ink: Color32) {
    let faint = ink.gamma_multiply(0.45);
    let font = eframe::egui::FontId::proportional(9.0 * zoom);
    let label = ui
        .painter()
        .layout_no_wrap(t("Page break").to_owned(), font, faint);
    let (strip, _) = ui.allocate_exact_size(vec2(width, label.size().y * 1.6), Sense::hover());
    let y = strip.center().y;
    let gap = label.size().x + 12.0 * zoom;
    let middle = strip.center().x;
    let dash = Stroke::new(1.0, faint);
    for (from, to) in [
        (strip.left(), middle - gap / 2.0),
        (middle + gap / 2.0, strip.right()),
    ] {
        ui.painter().extend(eframe::egui::Shape::dashed_line(
            &[pos2(from, y), pos2(to, y)],
            dash,
            4.0 * zoom,
            3.0 * zoom,
        ));
    }
    let at = pos2(middle - label.size().x / 2.0, y - label.size().y / 2.0);
    ui.painter().galley(at, label, faint);
}

fn paint_borders(
    ui: &Ui,
    rect: Rect,
    borders: &odox_core::Edges<Border>,
    zoom: f32,
    palette: format::Palette,
) {
    for (from, to, stroke) in border_lines(rect, borders, zoom, palette) {
        ui.painter().line_segment([from, to], stroke);
    }
}

/// The lines a box's borders are drawn as, a pure black one in the ink of
/// the ground it is on.
fn border_lines(
    rect: Rect,
    borders: &odox_core::Edges<Border>,
    zoom: f32,
    palette: format::Palette,
) -> impl Iterator<Item = (Pos2, Pos2, Stroke)> {
    edges(rect).into_iter().filter_map(move |(edge, from, to)| {
        let border = edge_of(borders, edge)?;
        let stroke = Stroke::new(
            (border.width.points() * zoom).max(1.0),
            format::ink_or(border.color, palette),
        );
        Some((from, to, stroke))
    })
}

/// The width of each of a table's columns in screen points.
///
/// A column style usually gives one. Where none does, the available width is
/// divided evenly, which is what a producer that wrote no widths meant.
fn column_widths(document: &Document, table: &Element, width: f32, zoom: f32) -> Vec<f32> {
    let mut declared = Vec::new();
    collect_columns(document, table, &mut declared);
    if declared.is_empty() {
        return Vec::new();
    }
    let total: f32 = declared.iter().filter_map(|w| *w).sum();
    let unstated = declared.iter().filter(|w| w.is_none()).count();

    // A table wider than the space is scaled down rather than clipped, which is
    // what a reading view owes a document written for a wider page.
    let scaled = total * zoom;
    let factor = if scaled > width && scaled > 0.0 {
        width / scaled
    } else {
        1.0
    };
    #[allow(clippy::cast_precision_loss)]
    let share = if unstated == 0 {
        0.0
    } else {
        ((width - scaled * factor) / unstated as f32).max(16.0)
    };
    declared
        .into_iter()
        .map(|w| w.map_or(share, |points| points * zoom * factor))
        .collect()
}

fn collect_columns(document: &Document, parent: &Element, into: &mut Vec<Option<f32>>) {
    for element in parent.elements() {
        if element.is(&Ns::Table, "table-column") {
            let repeat = element
                .attr_usize(&Ns::Table, "number-columns-repeated")
                .unwrap_or(1)
                .clamp(1, 1024);
            let width = element
                .attr(&Ns::Table, "style-name")
                .map(|name| document.styles.resolve(&Family::TableColumn, name))
                .and_then(|p| p.column_width)
                .map(odox_core::Length::points);
            for _ in 0..repeat {
                into.push(width);
            }
        } else if element.is(&Ns::Table, "table-columns")
            || element.is(&Ns::Table, "table-header-columns")
            || element.is(&Ns::Table, "table-column-group")
        {
            collect_columns(document, element, into);
        }
    }
}

/// Tell assistive technology what a paragraph is: its text, and a heading's
/// level. Where the page editor draws the paragraph it has already said the
/// text and where the caret is, and only the role is put right.
fn expose(
    ui: &Ui,
    response: &Response,
    element: &Element,
    galley: &Galley,
    origin: Pos2,
    edited: bool,
) {
    let heading = edit::heading_level(element);
    if !edited {
        let to_global = ui
            .ctx()
            .layer_transform_to_global(ui.layer_id())
            .unwrap_or_default();
        response.widget_info(|| {
            WidgetInfo::new(if heading.is_some() {
                Role::Heading
            } else {
                Role::Paragraph
            })
        });
        update_accesskit_for_text_widget(
            ui.ctx(),
            response.id,
            None,
            to_global * TSTransform::from_translation(origin.to_vec2()),
            galley,
        );
    }
    if let Some(level) = heading {
        ui.ctx().accesskit_node_builder(response.id, |node| {
            node.set_role(Role::Heading);
            node.set_level(usize::from(level));
        });
    }
}

/// Whether a paragraph is what an internal link names: a bookmark in it, by
/// name, or a heading by its text, which `LibreOffice` writes `Name|outline`.
fn holds_place(element: &Element, place: &str) -> bool {
    if let Some(name) = place.strip_suffix("|outline") {
        return element.is(&Ns::Text, "h") && element.plain_text().trim() == name.trim();
    }
    element.elements().any(|e| {
        let marks = e.is(&Ns::Text, "bookmark") || e.is(&Ns::Text, "bookmark-start");
        (marks && e.attr(&Ns::Text, "name") == Some(place)) || holds_place(e, place)
    })
}

/// The gap a tab with a leader leaves, from where the tab begins to where the
/// text after it does, on the row whose top is `top`, in galley coordinates.
struct Leader {
    fill: char,
    from: f32,
    to: f32,
    top: f32,
}

/// The default tab distance where no style gives one: 1.25 cm.
const TAB_DISTANCE: f32 = 1.25 / 2.54 * 72.0;

/// Give each tab in a paragraph the room that takes the text after it to its
/// stop: the next stop the paragraph sets past where the tab stands, or the
/// next of the evenly spaced default ones. A left stop starts the text there,
/// a right one ends it there, a centre one centres it and a decimal one puts
/// its decimal character there. Each tab is measured on the paragraph laid out
/// with the tabs before it already placed. Stops count from the left margin,
/// and the galley starts `offset` right of it. Answers the gaps to fill with
/// leaders.
fn place_tabs(
    ui: &Ui,
    job: &mut ParagraphJob,
    paragraph: &odox_core::ParagraphProperties,
    offset: f32,
    zoom: f32,
) -> Vec<Leader> {
    let mut leaders = Vec::new();
    let stops = paragraph.tab_stops.clone().unwrap_or_default();
    let distance = paragraph
        .tab_distance
        .map_or(TAB_DISTANCE, odox_core::Length::points)
        * zoom;
    for tab in 0..job.tab_count() {
        let Some(start) = job.tab_char(tab) else {
            continue;
        };
        job.set_tab_advance(tab, 0.0);
        let galley = ui
            .ctx()
            .fonts_mut(|fonts| fonts.layout_job(job.layout_job().clone()));
        let at = |index: usize| galley.pos_from_cursor(CCursor::new(index));
        let here = at(start);
        let (x, top) = (here.min.x, here.min.y);
        let space = at(start + 1).min.x - x;
        let text: Vec<char> = galley.text().chars().collect();
        let end = job
            .tab_char(tab + 1)
            .filter(|&next| (at(next).min.y - top).abs() < 0.5)
            .unwrap_or_else(|| {
                (start + 1..text.len())
                    .find(|&i| text[i] == '\n' || (at(i).min.y - top).abs() > 0.5)
                    .unwrap_or(text.len())
            });
        let after = x + space;
        let segment = at(end).min.x.max(after) - after;
        let from_margin = x + space + offset;
        let stop = stops
            .iter()
            .find(|stop| stop.position.points() * zoom > from_margin + 0.5);
        let (target, kind, leader) = if let Some(stop) = stop {
            (
                stop.position.points() * zoom - offset,
                stop.kind,
                stop.leader,
            )
        } else {
            let next = ((from_margin / distance).floor() + 1.0) * distance;
            (next - offset, TabKind::Left, None)
        };
        let reach = match kind {
            TabKind::Left => 0.0,
            TabKind::Right => segment,
            TabKind::Center => segment / 2.0,
            TabKind::Char(mark) => (start + 1..end)
                .find(|&i| text[i] == mark)
                .map_or(segment, |i| at(i).min.x - after),
        };
        let room = (target - reach - after).max(0.0);
        job.set_tab_advance(tab, room);
        if let Some(fill) = leader.filter(|_| room > 0.0) {
            leaders.push(Leader {
                fill,
                from: after,
                to: after + room,
                top,
            });
        }
    }
    leaders
}

/// Fill the gaps tabs with leaders leave, in the paragraph's own font.
fn paint_leaders(ui: &Ui, leaders: &[Leader], origin: Pos2, format: &TextFormat) {
    for leader in leaders {
        let one = leader.fill.to_string();
        let width = ui.ctx().fonts_mut(|fonts| {
            fonts
                .layout_no_wrap(one.clone(), format.font_id.clone(), format.color)
                .size()
                .x
        });
        if width <= 0.0 {
            continue;
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let count = ((leader.to - leader.from) / width).floor().max(0.0) as usize;
        if count == 0 {
            continue;
        }
        let filled = one.repeat(count);
        #[allow(clippy::cast_precision_loss)]
        let used = width * count as f32;
        ui.painter().text(
            origin + vec2(leader.to - used, leader.top),
            Align2::LEFT_TOP,
            filled,
            format.font_id.clone(),
            format.color,
        );
    }
}

/// A paragraph laid out to be edited, each of its lines in the order it reads.
pub(crate) fn lay_out_edited(
    ui: &Ui,
    job: ParagraphJob,
    right_to_left: bool,
) -> (Arc<Galley>, OffsetMap) {
    let rises = job.rises().to_vec();
    let (job, map) = job.into_parts();
    let written = bidi::needed(&job.text, right_to_left).then(|| job.clone());
    let galley = egui_richedit::raise(ui.ctx().fonts_mut(|fonts| fonts.layout_job(job)), &rises);
    // A paragraph with text that reads right to left is drawn from a second
    // layout, each of its lines in the order it reads, which egui does not do.
    // Its map then says where each character was drawn.
    match written.and_then(|written| in_order(ui, &written, &rises, right_to_left)) {
        Some((visual, order)) => (visual, map.in_order(order)),
        None => (galley, map),
    }
}

/// A paragraph laid out with each of its lines in the order it reads, as
/// the Unicode bidirectional algorithm puts it, every line a line of its own.
///
/// egui shapes each section on its own and turns one whose script reads right
/// to left round, so a stretch read right to left is given in pieces in the
/// order they are drawn: a word in the order it is written, which the shaper
/// turns, and the spaces and marks between words turned here, a bracket facing
/// the other way. Where the lines break is worked out here too: egui breaks
/// a line by where its glyphs stand, and a word turned round puts them out of
/// order.
pub fn in_visual_order(
    ui: &Ui,
    written: &LayoutJob,
    written_rises: &[f32],
    right_to_left: bool,
) -> Arc<Galley> {
    visual_order(ui, written, written_rises, right_to_left).0
}

/// [`in_visual_order`] to be edited: the galley with a glyph for each
/// character as it is written, and the order its lines are drawn in. `None`
/// where egui drew the lines in a way that cannot be told apart.
fn in_order(
    ui: &Ui,
    written: &LayoutJob,
    written_rises: &[f32],
    right_to_left: bool,
) -> Option<(Arc<Galley>, Order)> {
    let (galley, lines) = visual_order(ui, written, written_rises, right_to_left);
    egui_richedit::reorder(galley, written.clone(), &lines, right_to_left)
}

/// The galley of a paragraph in reading order, and what each of its rows was
/// made of.
fn visual_order(
    ui: &Ui,
    written: &LayoutJob,
    written_rises: &[f32],
    right_to_left: bool,
) -> (Arc<Galley>, Vec<DrawnLine>) {
    let text = written.text.as_str();
    let paragraph = bidi::Paragraph::new(text, right_to_left);
    let mut job = LayoutJob {
        wrap: eframe::egui::text::TextWrapping {
            max_width: f32::INFINITY,
            ..written.wrap.clone()
        },
        halign: written.halign,
        first_row_min_height: written.first_row_min_height,
        ..LayoutJob::default()
    };
    let format_at = |at: usize| {
        written
            .sections
            .iter()
            .find(|section| section.byte_range.as_usize().contains(&at))
            .or(written.sections.last())
            .map(|section| section.format.clone())
            .unwrap_or_default()
    };
    let chars = |range: &std::ops::Range<usize>| {
        let start = text[..range.start].chars().count();
        start..start + text[range.clone()].chars().count()
    };
    let mut rises = Vec::new();
    let mut drawn = Vec::new();
    for (index, line) in lines(ui, written).into_iter().enumerate() {
        if index > 0 {
            section(&mut job, "\n", format_at(line.start));
            rises.push(0.0);
        }
        let start = chars(&line).start;
        let mut runs = Vec::new();
        for run in paragraph.line(line) {
            let cut = if run.right_to_left {
                pieces(text, run.range).into_iter().rev().collect()
            } else {
                vec![run.range]
            };
            for piece in cut {
                let turned = run.right_to_left;
                let first = job.sections.len();
                let parts = append(&mut job, &mut rises, written, written_rises, piece, turned);
                for (section, part) in job.sections[first..].iter().zip(parts) {
                    let shown = &job.text[section.byte_range.as_usize()];
                    let direction = match turned {
                        false => Direction::LeftToRight,
                        true if shown.chars().any(bidi::is_right_to_left) => Direction::Shaped,
                        true => Direction::Reversed,
                    };
                    let mut own = LayoutJob::default();
                    self::section(&mut own, shown, section.format.clone());
                    let alone = ui.ctx().fonts_mut(|fonts| fonts.layout_job(own));
                    runs.push(DrawnRun {
                        chars: chars(&part),
                        glyphs: alone.rows.iter().map(|row| row.glyphs.len()).sum(),
                        direction,
                    });
                }
            }
        }
        drawn.push(DrawnLine { start, runs });
    }
    if let (Some(lead), Some(first)) = (written.sections.first(), job.sections.first_mut()) {
        first.leading_space = lead.leading_space;
    }
    let galley = egui_richedit::raise(ui.ctx().fonts_mut(|fonts| fonts.layout_job(job)), &rises);
    (galley, drawn)
}

/// The rectangle around what a range of a galley's characters is drawn as, or
/// its place where there is nothing in it.
fn bounds(galley: &Galley, map: &OffsetMap, range: std::ops::Range<usize>) -> Rect {
    let start = map.caret(galley, CCursor::new(range.start));
    map.spans(galley, range)
        .into_iter()
        .reduce(Rect::union)
        .unwrap_or(start)
}

/// Where a paragraph's lines break, as the bytes of each: after a space,
/// where the next word no longer fits the width the paragraph wraps to, and at
/// each line break written in it, the last of which leaves an empty line where
/// it ends the paragraph. A word wider than the line has one to itself.
fn lines(ui: &Ui, written: &LayoutJob) -> Vec<std::ops::Range<usize>> {
    let text = written.text.as_str();
    let width = |range: std::ops::Range<usize>| {
        if range.is_empty() {
            return 0.0;
        }
        let mut job = LayoutJob::default();
        for piece in pieces(text, range) {
            append(&mut job, &mut Vec::new(), written, &[], piece, false);
        }
        ui.ctx()
            .fonts_mut(|fonts| fonts.layout_job(job))
            .rect
            .width()
    };
    let most = written.wrap.max_width;
    let lead = written.sections.first().map_or(0.0, |s| s.leading_space);
    let mut lines = Vec::new();
    let mut start = 0;
    for hard in text.split_inclusive('\n') {
        let end = start + hard.len();
        let body = start..end - usize::from(hard.ends_with('\n'));
        let mut line = body.start;
        let mut used = if lines.is_empty() { lead } else { 0.0 };
        let mut at = body.start;
        while at < body.end {
            let word_end = text[at..body.end]
                .find(char::is_whitespace)
                .map_or(body.end, |offset| at + offset);
            let space_end = text[word_end..body.end]
                .find(|c: char| !c.is_whitespace())
                .map_or(body.end, |offset| word_end + offset);
            let word = width(at..word_end);
            if at > line && used + word > most {
                lines.push(line..line + text[line..at].trim_end().len());
                line = at;
                used = 0.0;
            }
            used += word + width(word_end..space_end);
            at = space_end;
        }
        lines.push(line..body.end);
        start = end;
    }
    if text.ends_with('\n') {
        lines.push(text.len()..text.len());
    }
    lines
}

/// A stretch that reads right to left, cut into its words and what lies
/// between them, in the order they are written. Hebrew and Arabic written
/// together are two words: egui shapes the two scripts apart and would draw
/// the first of them on the left.
fn pieces(text: &str, range: std::ops::Range<usize>) -> Vec<std::ops::Range<usize>> {
    #[derive(Clone, Copy, PartialEq)]
    enum Kind {
        Between,
        Hebrew,
        Other,
    }
    let mut pieces: Vec<(std::ops::Range<usize>, Kind)> = Vec::new();
    for (offset, character) in text[range.clone()].char_indices() {
        let at = range.start + offset;
        let end = at + character.len_utf8();
        let last = pieces.last().map(|(_, kind)| *kind);
        let kind = if bidi::is_mark(character) {
            last.filter(|&kind| kind != Kind::Between)
                .unwrap_or(Kind::Other)
        } else if !bidi::is_right_to_left(character) {
            Kind::Between
        } else if matches!(character, '\u{590}'..='\u{5ff}' | '\u{fb1d}'..='\u{fb4f}') {
            Kind::Hebrew
        } else {
            Kind::Other
        };
        match pieces.last_mut() {
            Some((piece, last)) if *last == kind => piece.end = end,
            _ => pieces.push((at..end, kind)),
        }
    }
    pieces.into_iter().map(|(piece, _)| piece).collect()
}

/// Append a stretch of a paragraph's written text to a job, in the formats
/// its sections give it and at the rises they were given: in the order it is
/// written, or turned round and its brackets mirrored where it reads right to
/// left and is not a word the shaper turns itself. Answers what each section
/// it added was written as, in the order they are drawn.
fn append(
    job: &mut LayoutJob,
    rises: &mut Vec<f32>,
    written: &LayoutJob,
    written_rises: &[f32],
    range: std::ops::Range<usize>,
    turned: bool,
) -> Vec<std::ops::Range<usize>> {
    let text = written.text.as_str();
    let mut parts: Vec<(std::ops::Range<usize>, &TextFormat, f32)> = written
        .sections
        .iter()
        .enumerate()
        .filter_map(|(index, section)| {
            let own = section.byte_range.as_usize();
            let start = own.start.max(range.start);
            let end = own.end.min(range.end);
            let rise = written_rises.get(index).copied().unwrap_or(0.0);
            (start < end).then_some((start..end, &section.format, rise))
        })
        .collect();
    let word = text[range.clone()].chars().any(bidi::is_right_to_left);
    if turned {
        parts.reverse();
    }
    let mut added = Vec::new();
    for (part, format, rise) in parts {
        rises.push(rise);
        let piece = &text[part.clone()];
        added.push(part);
        if turned && !word {
            let mirrored: String = piece.chars().rev().map(bidi::mirrored).collect();
            section(job, &mirrored, format.clone());
        } else {
            section(job, piece, format.clone());
        }
    }
    added
}

/// Add text to a job as a section of its own, which egui shapes on its own:
/// `LayoutJob::append` runs it into the section before when the format is the
/// same, and the two would be turned round as one.
fn section(job: &mut LayoutJob, text: &str, format: TextFormat) {
    let start = job.text.len();
    job.text.push_str(text);
    job.sections.push(eframe::egui::text::LayoutSection {
        leading_space: 0.0,
        byte_range: eframe::egui::epaint::text::ByteIndex(start)
            ..eframe::egui::epaint::text::ByteIndex(job.text.len()),
        format,
    });
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use eframe::egui::text::{CCursor, LayoutJob};
    use eframe::egui::{Color32, ColorImage, Context, RawInput, TextFormat, Ui};
    use egui_richedit::ParagraphJob;
    use odox_core::{
        Document, Element, Family, Length, Offset, ParagraphProperties, TabKind, TabStop, Tiling,
        edit, media_type,
    };

    use super::{
        Flow, Pictures, append, decode, holds_place, in_order, in_visual_order, laid, lines,
        pieces, place_tabs,
    };
    use crate::format::{self, DEFAULT_SIZE};

    const ANY: &[&str] = &[
        media_type::TEXT,
        media_type::TEXT_WEB,
        media_type::SPREADSHEET,
        media_type::PRESENTATION,
    ];

    fn documents(directory: &Path, into: &mut Vec<Document>) {
        let Ok(entries) = std::fs::read_dir(directory) else {
            return;
        };
        for path in entries.filter_map(Result::ok).map(|entry| entry.path()) {
            if path.is_dir() {
                documents(&path, into);
            } else if matches!(
                path.extension().and_then(|e| e.to_str()),
                Some("odt" | "ods" | "odp")
            ) {
                let bytes = std::fs::read(&path).expect("a corpus document reads");
                into.push(Document::read(&bytes, ANY).expect("a corpus document parses"));
            }
        }
    }

    fn paragraphs<'a>(element: &'a Element, into: &mut Vec<&'a Element>) {
        for child in element.elements() {
            if edit::is_paragraph(child) {
                into.push(child);
            }
            paragraphs(child, into);
        }
    }

    /// The caret is placed in what is drawn and an edit changes what the tree
    /// holds, so for every paragraph in the corpus the two have to agree on
    /// how many characters there are.
    #[test]
    fn what_is_drawn_maps_onto_the_text_an_edit_changes() {
        let mut corpus = Vec::new();
        documents(
            &Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus"),
            &mut corpus,
        );
        assert!(!corpus.is_empty(), "the corpus is where it was");
        let mut checked = 0;
        for document in &corpus {
            let mut pictures = Pictures::default();
            let flow = Flow::new(document, &mut pictures, 1.0);
            let mut found = Vec::new();
            paragraphs(&document.content, &mut found);
            for paragraph in found {
                let properties = flow.style_of(paragraph, &Family::Paragraph);
                let base = format::text_format(&properties.text, DEFAULT_SIZE, 1.0, flow.palette);
                let size = format::size_of(&properties.text, DEFAULT_SIZE);
                let (job, _) = flow.layout_job(paragraph, &properties, &base, size, 400.0);
                let (_, map) = job.into_parts();
                let text = edit::text(paragraph);
                assert_eq!(map.model_len(), text.chars().count(), "{text:?}");
                checked += 1;
            }
        }
        assert!(checked > 0);
    }

    /// What a closure answers, given a `Ui` in a frame with no window.
    fn in_frame<R>(body: impl FnOnce(&mut Ui) -> R) -> R {
        let ctx = Context::default();
        let mut body = Some(body);
        let mut answer = None;
        let mut output = ctx.run_ui(RawInput::default(), |ui| {
            answer = body.take().map(|body| body(ui));
        });
        output.textures_delta.clear();
        answer.expect("the frame ran")
    }

    /// A build that hides the paragraph after a table with a repeated cell
    /// and a covered one hides that paragraph and nothing else.
    #[test]
    fn a_veiled_paragraph_is_found_past_repeated_and_covered_cells() {
        let bytes = odox_core::blank::text("en-US");
        let document = Document::read(&bytes, ANY).expect("a blank document");
        let source = r#"<w xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0"><table:table><table:table-column table:number-columns-repeated="4"/><table:table-row><table:table-cell table:number-columns-repeated="2"><text:p>twice</text:p></table:table-cell><table:table-cell table:number-columns-spanned="2"><text:p>wide</text:p></table:table-cell><table:covered-table-cell><text:p>under</text:p></table:covered-table-cell></table:table-row></table:table><text:p>hidden</text:p><text:p>after</text:p></w>"#;
        let blocks = odox_core::xml::parse(source.as_bytes(), "test").expect("well formed");
        let ctx = Context::default();
        let mut pictures = Pictures::default();
        let mut output = ctx.run_ui(RawInput::default(), |ui| {
            let mut flow = Flow::new(&document, &mut pictures, 1.0);
            let all = odox_core::doc::paragraphs(&blocks);
            flow.veil(all.into_iter().filter(|p| edit::text(p) == "hidden"));
            flow.blocks(ui, &blocks, 600.0);
        });
        output.textures_delta.clear();
        let mut seen = Vec::new();
        for clipped in &output.shapes {
            clipped.shape.visit_text(&mut seen);
        }
        assert_eq!(seen, ["twice", "twice", "wide", "after"]);
    }

    trait VisitText {
        fn visit_text(&self, into: &mut Vec<String>);
    }

    impl VisitText for eframe::egui::Shape {
        fn visit_text(&self, into: &mut Vec<String>) {
            match self {
                Self::Vec(shapes) => shapes.iter().for_each(|shape| shape.visit_text(into)),
                Self::Text(text) if text.opacity_factor > 0.0 => {
                    into.push(text.galley.text().to_owned());
                }
                _ => {}
            }
        }
    }

    /// A paragraph's text in one format, wrapped at `width`.
    fn written(text: &str, width: f32) -> LayoutJob {
        let mut job = LayoutJob::default();
        job.wrap.max_width = width;
        job.append(text, 0.0, TextFormat::default());
        job
    }

    /// Each row of a galley as it reads on screen, from left to right, without
    /// the empty glyphs egui adds to a cluster it shaped.
    fn rows_on_screen(galley: &eframe::egui::Galley) -> Vec<String> {
        galley
            .rows
            .iter()
            .map(|placed| {
                let mut glyphs: Vec<_> = placed
                    .row
                    .glyphs
                    .iter()
                    .filter(|glyph| glyph.advance_width > 0.0 || !glyph.uv_rect.is_nothing())
                    .collect();
                glyphs.sort_by(|a, b| a.pos.x.total_cmp(&b.pos.x));
                glyphs.iter().map(|glyph| glyph.chr).collect()
            })
            .collect()
    }

    #[test]
    fn a_stretch_read_right_to_left_is_cut_into_its_words_and_what_is_between_them() {
        let text = "שלום, עולם!";
        let cut: Vec<&str> = pieces(text, 0..text.len())
            .into_iter()
            .map(|piece| &text[piece])
            .collect();
        assert_eq!(cut, ["שלום", ", ", "עולם", "!"]);
        let pointed = "שָׁלוֹם עוֹלָם";
        assert_eq!(pieces(pointed, 0..pointed.len()).len(), 3);
        let joined = "سلامשלום";
        assert_eq!(pieces(joined, 0..joined.len()).len(), 2);
    }

    #[test]
    fn what_is_turned_round_is_written_backwards_with_its_brackets_facing_the_other_way() {
        let mut source = LayoutJob::default();
        source.append("(ab", 0.0, TextFormat::default());
        source.append(
            "c)",
            0.0,
            TextFormat {
                italics: true,
                ..TextFormat::default()
            },
        );
        let (mut job, mut rises) = (LayoutJob::default(), Vec::new());
        append(&mut job, &mut rises, &source, &[0.0, 3.0], 0..5, true);
        assert_eq!(job.text, "(cba)");
        assert_eq!(rises, [3.0, 0.0]);
        assert!(job.sections[0].format.italics);

        let hebrew = written("שלום", f32::INFINITY);
        let (mut job, mut rises) = (LayoutJob::default(), Vec::new());
        append(
            &mut job,
            &mut rises,
            &hebrew,
            &[],
            0..hebrew.text.len(),
            true,
        );
        assert_eq!(job.text, "שלום", "a word is left for the shaper to turn");
        assert_eq!(rises, [0.0]);
    }

    #[test]
    fn a_line_break_starts_a_line_and_one_that_ends_the_paragraph_leaves_an_empty_one() {
        let lines_of = |text: &str| in_frame(|ui| lines(ui, &written(text, f32::INFINITY)));
        assert_eq!(lines_of("one\ntwo"), [0..3, 4..7]);
        assert_eq!(lines_of("one\n"), [0..3, 4..4]);
        assert_eq!(lines_of("one"), vec![0..3]);
    }

    #[test]
    fn a_line_breaks_after_the_last_word_that_fits_without_its_trailing_space() {
        let text = "aaaa bbbb cccc dddd";
        let width = in_frame(|ui| {
            ui.ctx()
                .fonts_mut(|fonts| fonts.layout_job(written("aaaa bbbb", f32::INFINITY)))
                .rect
                .width()
        });
        let broken = in_frame(|ui| lines(ui, &written(text, width + 1.0)));
        assert_eq!(broken, [0..9, 10..19]);
        let word = in_frame(|ui| lines(ui, &written("aaaaaaaa b", 1.0)));
        assert_eq!(word, [0..8, 9..10], "a word wider than the line keeps one");
    }

    #[test]
    fn a_mixed_line_is_drawn_in_the_order_it_reads() {
        let galley = in_frame(|ui| in_visual_order(ui, &written("ab שלום cd", 600.0), &[], false));
        assert_eq!(rows_on_screen(&galley), ["ab םולש cd"]);
        let galley = in_frame(|ui| in_visual_order(ui, &written("שלום abc def", 600.0), &[], true));
        assert_eq!(rows_on_screen(&galley), ["abc def םולש"]);
    }

    #[test]
    fn a_bracket_in_a_right_to_left_line_still_faces_what_it_holds() {
        let galley = in_frame(|ui| in_visual_order(ui, &written("א (ב)", 600.0), &[], true));
        assert_eq!(rows_on_screen(&galley), ["(ב) א"]);
    }

    /// Where the caret stands at each offset of a text, and the offset a click
    /// there puts it at.
    fn carets(text: &str, right_to_left: bool) -> Vec<(f32, usize)> {
        in_frame(|ui| {
            let job = written(text, 600.0);
            let (galley, order) =
                in_order(ui, &job, &[], right_to_left).expect("it is put in order");
            assert_eq!(galley.text(), text);
            let map = egui_richedit::OffsetMap::default().in_order(order);
            (0..=text.chars().count())
                .map(|offset| {
                    let caret = map.caret(&galley, CCursor::new(offset));
                    let back = map.cursor_at(&galley, caret.center().to_vec2());
                    (caret.left(), back.index.0)
                })
                .collect()
        })
    }

    #[test]
    fn the_caret_stands_where_each_written_character_is_drawn() {
        let stops = carets("ab שלום cd", false);
        for (offset, &(_, back)) in stops.iter().enumerate() {
            assert_eq!(back, offset, "a click on the caret keeps it");
        }
        let mut from_left: Vec<usize> = (0..stops.len()).collect();
        from_left.sort_by(|&a, &b| stops[a].0.total_cmp(&stops[b].0));
        assert_eq!(from_left, [0, 1, 2, 3, 6, 5, 4, 7, 8, 9, 10]);

        let stops = carets("שלום 12", true);
        let mut from_right: Vec<usize> = (0..stops.len()).collect();
        from_right.sort_by(|&a, &b| stops[b].0.total_cmp(&stops[a].0));
        assert_eq!(from_right, [0, 1, 2, 3, 4, 5, 6, 7]);
    }

    #[test]
    fn a_letter_and_its_points_share_a_place() {
        let stops = carets("שָׁלוֹם", true);
        let places: Vec<f32> = stops.iter().map(|stop| stop.0).collect();
        assert!(places[0] > places[1], "{places:?}");
        assert!((places[1] - places[2]).abs() < 0.01, "{places:?}");
        assert!((places[2] - places[3]).abs() < 0.01, "{places:?}");
        assert!(places[3] > places[4] && places[4] > places[5], "{places:?}");
        assert!((places[5] - places[6]).abs() < 0.01, "{places:?}");
        assert!(places[6] > places[7], "{places:?}");
        let arabic = carets("سلام", true);
        assert!(
            arabic.windows(2).all(|pair| pair[0].0 >= pair[1].0),
            "{arabic:?}"
        );
    }

    #[test]
    fn every_kind_of_line_is_put_in_order() {
        let texts = [
            "שלום עולם מה שלומך היום שלום עולם (אבג) abc 123, שלום!",
            "שלום\n",
            "\nשלום\n\nab",
            "   ",
            "plain English",
            "سَلَامٌ لا إله abc",
            "\u{200f}",
            "a\u{200f} ",
            "𐤀𐤁 é👍🏽 ש",
        ];
        in_frame(|ui| {
            for text in texts {
                for width in [1.0, 60.0, 600.0] {
                    for right_to_left in [false, true] {
                        let job = written(text, width);
                        let Some((galley, order)) = in_order(ui, &job, &[], right_to_left) else {
                            panic!("{text:?} at {width}");
                        };
                        assert_eq!(galley.end().index.0, text.chars().count(), "{text:?}");
                        let map = egui_richedit::OffsetMap::default().in_order(order);
                        let whole = 0..text.chars().count();
                        map.highlight(&mut galley.clone(), ui.visuals(), whole);
                    }
                }
            }
        });
    }

    #[test]
    fn a_right_to_left_paragraph_wraps_within_its_width_and_keeps_its_line_breaks() {
        let text = "שלום עולם מה שלומך היום שלום עולם מה שלומך";
        let galley = in_frame(|ui| in_visual_order(ui, &written(text, 120.0), &[], true));
        assert!(galley.rows.len() > 2, "{} rows", galley.rows.len());
        for placed in &galley.rows {
            assert!(placed.rect().width() <= 121.0, "{:?}", placed.rect());
        }
        let galley = in_frame(|ui| in_visual_order(ui, &written("שלום\n", 600.0), &[], true));
        assert_eq!(rows_on_screen(&galley), ["םולש", ""]);
    }

    #[test]
    fn an_internal_link_finds_a_bookmark_inside_a_paragraph_or_a_heading_by_its_text() {
        let content = odox_core::xml::parse(
            br#"<office:document-content xmlns:office="urn:oasis:names:tc:opendocument:xmlns:office:1.0" xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0"><office:body><office:text>
            <text:h text:outline-level="1"> Results </text:h>
            <text:p>Results</text:p>
            <text:p>See <text:span><text:bookmark-start text:name="here"/>this</text:span><text:bookmark-end text:name="here"/></text:p>
            <text:p><text:bookmark text:name="there"/>That</text:p>
            </office:text></office:body></office:document-content>"#,
            "content.xml",
        )
        .expect("it parses");
        let blocks: Vec<&Element> = content.at(&[0, 0]).expect("the text").elements().collect();
        let holds = |place: &str| -> Vec<bool> {
            blocks
                .iter()
                .map(|block| holds_place(block, place))
                .collect()
        };
        assert_eq!(holds("Results|outline"), [true, false, false, false]);
        assert_eq!(holds("here"), [false, false, true, false]);
        assert_eq!(holds("there"), [false, false, false, true]);
        assert_eq!(holds("nowhere"), [false; 4]);
    }

    /// A paragraph of `before`, a tab and `after`, its tab placed by the
    /// stops given: where each character after the tab starts, and the
    /// leaders the tab leaves.
    fn tabbed(before: &str, after: &str, stops: Vec<TabStop>) -> (Vec<f32>, Vec<super::Leader>) {
        in_frame(|ui| {
            let mut job = ParagraphJob::new(LayoutJob::default());
            job.text(before, TextFormat::default());
            job.tab(TextFormat::default());
            job.text(after, TextFormat::default());
            let paragraph = ParagraphProperties {
                tab_stops: (!stops.is_empty()).then_some(stops),
                ..ParagraphProperties::default()
            };
            let leaders = place_tabs(ui, &mut job, &paragraph, 0.0, 1.0);
            let galley = ui
                .ctx()
                .fonts_mut(|fonts| fonts.layout_job(job.layout_job().clone()));
            let first = before.chars().count() + 1;
            let edges = (first..=first + after.chars().count())
                .map(|index| galley.pos_from_cursor(CCursor::new(index)).min.x)
                .collect();
            (edges, leaders)
        })
    }

    fn stop(at: f32, kind: TabKind, leader: Option<char>) -> TabStop {
        TabStop {
            position: Length(at),
            kind,
            leader,
        }
    }

    fn near(a: f32, b: f32) -> bool {
        (a - b).abs() < 0.5
    }

    #[test]
    fn a_tab_with_no_stops_reaches_the_next_default_one() {
        let (edges, leaders) = tabbed("a", "b", Vec::new());
        assert!(near(edges[0], super::TAB_DISTANCE), "{edges:?}");
        assert!(leaders.is_empty());
        let (edges, _) = tabbed("a long run of words", "b", Vec::new());
        let reached = edges[0] / super::TAB_DISTANCE;
        assert!(near(reached, reached.round()) && reached > 1.5, "{edges:?}");
    }

    #[test]
    fn the_text_after_a_tab_starts_ends_or_centres_on_its_stop() {
        let (left, _) = tabbed("a", "bc", vec![stop(100.0, TabKind::Left, None)]);
        assert!(near(left[0], 100.0), "{left:?}");
        let (right, _) = tabbed("a", "bc", vec![stop(100.0, TabKind::Right, None)]);
        assert!(near(right[2], 100.0), "{right:?}");
        let (centre, _) = tabbed("a", "bc", vec![stop(100.0, TabKind::Center, None)]);
        assert!(near(centre[0].midpoint(centre[2]), 100.0), "{centre:?}");
    }

    #[test]
    fn a_decimal_tab_puts_the_decimal_mark_on_its_stop() {
        let (edges, _) = tabbed("a", "123.45", vec![stop(100.0, TabKind::Char('.'), None)]);
        assert!(near(edges[3], 100.0), "{edges:?}");
        let (whole, _) = tabbed("a", "12", vec![stop(100.0, TabKind::Char('.'), None)]);
        assert!(
            near(whole[2], 100.0),
            "a number with no mark ends there: {whole:?}"
        );
    }

    #[test]
    fn a_tab_reaches_the_first_stop_past_where_it_stands_and_fills_the_gap_with_its_leader() {
        let stops = vec![
            stop(2.0, TabKind::Left, None),
            stop(120.0, TabKind::Left, Some('.')),
        ];
        let (edges, leaders) = tabbed("words", "b", stops);
        assert!(near(edges[0], 120.0), "{edges:?}");
        assert_eq!(leaders.len(), 1);
        assert_eq!(leaders[0].fill, '.');
        assert!(near(leaders[0].to, 120.0) && leaders[0].from < leaders[0].to);
    }

    fn picture(width: usize, height: usize) -> ColorImage {
        let mut image = ColorImage::filled([width, height], Color32::BLACK);
        for (index, pixel) in image.pixels.iter_mut().enumerate() {
            #[allow(clippy::cast_possible_truncation)]
            let shade = (index + 1) as u8;
            *pixel = Color32::from_rgb(shade, 0, 0);
        }
        image
    }

    fn tiling(repeat: bool, offset: Option<Offset>) -> Tiling {
        Tiling {
            repeat,
            width: None,
            height: None,
            anchor: (0.5, 0.5),
            shift: (0.0, 0.0),
            offset,
        }
    }

    #[test]
    fn a_picture_placed_once_is_held_inside_a_clear_border() {
        let (framed, _) = laid(&picture(2, 1), &tiling(false, None));
        assert_eq!(framed.size, [4, 3]);
        let clear = framed
            .pixels
            .iter()
            .filter(|&&p| p == Color32::TRANSPARENT)
            .count();
        assert_eq!(clear, 10);
        assert_eq!(framed.pixels[5..7], picture(2, 1).pixels[..]);
    }

    #[test]
    fn a_tile_with_moved_rows_or_columns_carries_a_second_one_moved() {
        let image = picture(4, 1);
        let (tile, _) = laid(&image, &tiling(true, Some(Offset::Rows(0.25))));
        assert_eq!(tile.size, [4, 2]);
        assert_eq!(tile.pixels[..4], image.pixels[..]);
        let moved: Vec<Color32> = [3, 0, 1, 2].iter().map(|&i| image.pixels[i]).collect();
        assert_eq!(tile.pixels[4..], moved[..]);

        let image = picture(1, 4);
        let (tile, _) = laid(&image, &tiling(true, Some(Offset::Columns(-0.25))));
        assert_eq!(tile.size, [2, 4]);
        let second: Vec<Color32> = (0..4).map(|y| tile.pixels[y * 2 + 1]).collect();
        let moved: Vec<Color32> = [1, 2, 3, 0].iter().map(|&i| image.pixels[i]).collect();
        assert_eq!(second, moved);

        let (plain, _) = laid(&image, &tiling(true, None));
        assert_eq!(plain, image);
    }

    #[test]
    fn a_picture_decodes_from_its_bytes_and_anything_else_does_not() {
        let mut png = Vec::new();
        image::RgbaImage::from_pixel(3, 2, image::Rgba([10, 20, 30, 255]))
            .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
            .expect("it encodes");
        let decoded = decode(&png).expect("it decodes");
        assert_eq!(decoded.size, [3, 2]);
        assert_eq!(decoded.pixels[0], Color32::from_rgb(10, 20, 30));
        assert!(decode(b"not a picture").is_none());
    }
}
