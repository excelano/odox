//! Blocks laid out at the page's width into pieces: the units a page is
//! filled with.
//!
//! A piece is one line of a paragraph, one row of a table or one picture,
//! with everything drawn in it placed relative to its own top. Pages are
//! filled with whole pieces, so a page breaks between lines and between rows
//! and never through one. The structure tree is built here too, in reading
//! order, because this is where it is known what each thing drawn is.
//
// Author: David M. Anderson
// Built with AI assistance (Claude, Anthropic)

use std::collections::HashMap;
use std::num::{NonZeroU16, NonZeroU32};
use std::ops::Range;
use std::rc::Rc;

use krilla::paint::Paint;
use krilla::tagging::{TableHeaderScope, Tag, TagKind};
use krilla::text::KrillaGlyph;
use odox_core::edit::Description;
use odox_core::{Border, Color, Edges, Measure, TextAlign, bidi};

use crate::Refusal;
use crate::fonts::Faces;
use crate::model::{Block, Cell, Figure, List, Note, Paragraph, Role, Style, Table, TextBox};
use crate::tags::{LeafId, NodeId, Tree};
use crate::text::{self, Glyph};

/// The gap between a list label and the text it belongs to.
const LABEL_GAP: f32 = 5.0;
/// How far a note's text is indented, leaving its citation the margin.
const NOTE_INDENT: f32 = 20.0;
/// The space above the notes, with the rule that sets them off half way.
const NOTES_GAP: f32 = 18.0;
/// The space a table keeps above and below it.
const TABLE_GAP: f32 = 4.0;
/// The space between a text box's edge and its text.
const BOX_PADDING: f32 = 8.0;
/// The edge of a text box, as faint as the window draws it.
const BOX_EDGE: Color = Color {
    r: 0xb0,
    g: 0xb0,
    b: 0xb0,
};
/// Ink, where a document names none: the page is paper.
const INK: Color = Color { r: 0, g: 0, b: 0 };
/// What every link is drawn in, as the window's light palette draws it.
const LINK: Color = Color {
    r: 0x1a,
    g: 0x5f,
    b: 0xb4,
};

/// How an outline is stroked.
#[derive(Clone, Copy)]
pub(crate) struct Pen {
    pub(crate) color: Color,
    /// The width, in points.
    pub(crate) width: f32,
    /// How opaque it is, from zero to one.
    pub(crate) opacity: f32,
}

/// Something drawn, placed relative to the top of its piece.
#[derive(Clone)]
pub(crate) enum Item {
    /// Glyphs on a baseline.
    Text {
        x: f32,
        baseline: f32,
        face: usize,
        size: f32,
        color: Color,
        glyphs: Vec<KrillaGlyph>,
        text: String,
        leaf: Option<LeafId>,
    },
    /// A filled rectangle behind text: decoration.
    Rect {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        color: Color,
    },
    /// A straight line: a border or an underline, decoration too.
    Rule {
        from: (f32, f32),
        to: (f32, f32),
        width: f32,
        color: Color,
    },
    /// A picture, which is decoration where it has no leaf.
    Image {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        image: krilla::image::Image,
        leaf: Option<LeafId>,
    },
    /// Nothing drawn, standing for content that is empty: a table cell with
    /// no text in it, which is still a cell to a reader.
    Empty { x: f32, y: f32, leaf: LeafId },
    /// An outline, filled and stroked: a shape on a slide. It is decoration
    /// where it has no leaf, and a figure's content where it has one.
    Shape {
        outline: Vec<Segment>,
        /// The top and bottom of the outline.
        span: (f32, f32),
        ground: Option<Ground>,
        stroke: Option<Pen>,
        leaf: Option<LeafId>,
    },
    /// A picture stretched over a box that may be turned or leaned: where the
    /// box's top left corner is, and the vectors along its top and left
    /// edges.
    Placed {
        origin: (f32, f32),
        across: (f32, f32),
        down: (f32, f32),
        image: krilla::image::Image,
        leaf: Option<LeafId>,
    },
    /// What a turned shape's label draws, laid out upright in a box of
    /// `size` whose top left corner is the origin, and carried onto the
    /// shape's own box: where its top left corner is, and the vectors along
    /// its top and left edges.
    Turned {
        origin: (f32, f32),
        across: (f32, f32),
        down: (f32, f32),
        size: (f32, f32),
        items: Vec<Item>,
    },
    /// Something drawn only inside the rectangle `(x, y, width, height)`: a
    /// spreadsheet cell's text, cut at the cell's edge as the window cuts it.
    Clipped {
        rect: (f32, f32, f32, f32),
        item: Box<Item>,
    },
    /// The area of a link that a click follows.
    Link {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
        uri: String,
        leaf: LeafId,
    },
}

/// One step of an outline.
#[derive(Clone, Copy)]
pub(crate) enum Segment {
    Move(f32, f32),
    Line(f32, f32),
    Cubic(f32, f32, f32, f32, f32, f32),
    Close,
}

impl Segment {
    fn shifted(self, dx: f32, dy: f32) -> Self {
        match self {
            Self::Move(x, y) => Self::Move(x + dx, y + dy),
            Self::Line(x, y) => Self::Line(x + dx, y + dy),
            Self::Cubic(a, b, c, d, e, f) => {
                Self::Cubic(a + dx, b + dy, c + dx, d + dy, e + dx, f + dy)
            }
            Self::Close => Self::Close,
        }
    }
}

/// What fills a shape's outline.
#[derive(Clone)]
pub(crate) enum Ground {
    /// A colour or a gradient, with how opaque it is.
    Paint(Paint, f32),
    /// A picture stretched over the rectangle `(x, y, width, height)` and
    /// cut to the outline, with how opaque it is.
    Image(krilla::image::Image, (f32, f32, f32, f32), f32),
    /// A picture repeated from the tile `(x, y, width, height)` in every
    /// direction and cut to the outline, with alternate rows or columns moved
    /// where the fill says so, and how opaque it is.
    Tiled(
        krilla::image::Image,
        (f32, f32, f32, f32),
        Option<odox_core::Offset>,
        f32,
    ),
}

impl Item {
    pub(crate) fn shifted(mut self, dx: f32, dy: f32) -> Self {
        match &mut self {
            Self::Text { x, baseline, .. } => {
                *x += dx;
                *baseline += dy;
            }
            Self::Rect { x, y, .. }
            | Self::Image { x, y, .. }
            | Self::Link { x, y, .. }
            | Self::Empty { x, y, .. } => {
                *x += dx;
                *y += dy;
            }
            Self::Rule { from, to, .. } => {
                from.0 += dx;
                from.1 += dy;
                to.0 += dx;
                to.1 += dy;
            }
            Self::Shape {
                outline,
                span,
                ground,
                ..
            } => {
                for segment in outline.iter_mut() {
                    *segment = segment.shifted(dx, dy);
                }
                span.0 += dy;
                span.1 += dy;
                if let Some(
                    Ground::Image(_, (x, y, _, _), _) | Ground::Tiled(_, (x, y, _, _), _, _),
                ) = ground
                {
                    *x += dx;
                    *y += dy;
                }
            }
            Self::Placed { origin, .. } | Self::Turned { origin, .. } => {
                origin.0 += dx;
                origin.1 += dy;
            }
            Self::Clipped { rect, item } => {
                rect.0 += dx;
                rect.1 += dy;
                **item = (**item).clone().shifted(dx, dy);
            }
        }
        self
    }

    /// The same, drawn as decoration: a repeated table header is the header
    /// a reader has already been read, drawn again.
    pub(crate) fn decoration(mut self) -> Self {
        match &mut self {
            Self::Text { leaf, .. }
            | Self::Image { leaf, .. }
            | Self::Shape { leaf, .. }
            | Self::Placed { leaf, .. } => *leaf = None,
            Self::Clipped { item, .. } => **item = (**item).clone().decoration(),
            Self::Turned { items, .. } => {
                *items = std::mem::take(items)
                    .into_iter()
                    .map(Item::decoration)
                    .collect();
            }
            _ => {}
        }
        self
    }

    /// The top and bottom of what it covers, relative to its piece.
    pub(crate) fn extent(&self) -> (f32, f32) {
        match self {
            Self::Text { baseline, size, .. } => (baseline - size, baseline + size * 0.3),
            Self::Rect { y, height, .. }
            | Self::Image { y, height, .. }
            | Self::Link { y, height, .. } => (*y, y + height),
            Self::Rule { from, to, .. } => (from.1.min(to.1), from.1.max(to.1)),
            Self::Empty { y, .. } => (*y, *y),
            Self::Shape { span, .. } => *span,
            Self::Clipped { item, .. } => item.extent(),
            Self::Placed {
                origin,
                across,
                down,
                ..
            }
            | Self::Turned {
                origin,
                across,
                down,
                ..
            } => {
                let ys = [
                    origin.1,
                    origin.1 + across.1,
                    origin.1 + down.1,
                    origin.1 + across.1 + down.1,
                ];
                (
                    ys.iter().copied().fold(f32::MAX, f32::min),
                    ys.iter().copied().fold(f32::MIN, f32::max),
                )
            }
        }
    }
}

/// One unit a page is filled with.
#[derive(Clone, Default)]
pub(crate) struct Piece {
    pub height: f32,
    pub items: Vec<Item>,
    /// Space above it, dropped at the top of a page.
    pub before: f32,
    /// Space below it.
    pub after: f32,
    /// Whether the next piece has to be on the same page.
    pub keep_with_next: bool,
    /// Whether it begins a new page.
    pub page_before: bool,
    /// What is drawn again above it where it begins a page: a table's header
    /// rows.
    pub repeat: Option<Rc<Vec<Piece>>>,
    /// The heading it is the first line of, for the outline.
    pub heading: Option<(u8, String)>,
    /// The footnotes cited in it, laid out for the foot of its page.
    pub footnotes: Vec<Piece>,
    /// The page fields whose text is in it: the paragraph, as the model counts
    /// those with page fields, and the field's place among the paragraph's.
    pub fields: Vec<(usize, usize)>,
}

/// Lays blocks out and builds the structure tree as it goes.
pub(crate) struct Layout<'a> {
    pub faces: &'a mut Faces,
    pub tree: Tree,
    /// The tallest a piece may be, which a picture is scaled to fit.
    pub page_height: f32,
    /// A page break asked for after the last paragraph, for the next piece.
    break_pending: bool,
    /// The levels of the headings the current one sits under, as the
    /// document numbers them.
    headings: Vec<u8>,
    /// Whether the notes at the end have begun, and with them the rule above.
    notes_begun: bool,
}

impl<'a> Layout<'a> {
    pub(crate) fn new(faces: &'a mut Faces, page_height: f32) -> Self {
        Self {
            faces,
            tree: Tree::default(),
            page_height,
            break_pending: false,
            headings: Vec::new(),
            notes_begun: false,
        }
    }

    pub(crate) fn blocks(
        &mut self,
        blocks: &[Block],
        x: f32,
        width: f32,
        parent: Option<NodeId>,
        out: &mut Vec<Piece>,
    ) -> Result<(), Refusal> {
        for block in blocks {
            let first = out.len();
            let pending = std::mem::take(&mut self.break_pending);
            match block {
                Block::Paragraph(paragraph) => {
                    self.paragraph(paragraph, x, width, parent, None, out)?;
                }
                Block::List(list) => self.list(list, x, width, parent, out)?,
                Block::Table(table) => self.table(table, x, width, parent, out)?,
                Block::Figure(figure) => self.figure(figure, x, width, parent, out),
                Block::TextBox(text_box) => self.text_box(text_box, x, width, parent, out)?,
                Block::Note(note) => self.note(note, x, width, parent, out)?,
            }
            // A break asked for after the block before goes before this one,
            // or on past it where it drew nothing.
            if pending {
                match out.get_mut(first) {
                    Some(piece) => piece.page_before = true,
                    None => self.break_pending = true,
                }
            }
            if let Block::Paragraph(paragraph) = block
                && paragraph.page_after
            {
                self.break_pending = true;
            }
        }
        Ok(())
    }

    /// A paragraph's lines, with a list label drawn in the margin of its
    /// first one where it has one.
    #[allow(clippy::too_many_lines)]
    fn paragraph(
        &mut self,
        paragraph: &Paragraph,
        x: f32,
        width: f32,
        parent: Option<NodeId>,
        label: Option<(&str, NodeId)>,
        out: &mut Vec<Piece>,
    ) -> Result<(), Refusal> {
        let first = out.len();
        self.paragraph_lines(paragraph, x, width, parent, label, out)?;
        if !paragraph.footnotes.is_empty() {
            let mut foot = Vec::new();
            for note in &paragraph.footnotes {
                self.note_body(note, x, width, parent, &mut foot)?;
            }
            if let Some(piece) = out.get_mut(first) {
                piece.footnotes.extend(foot);
            }
        }
        Ok(())
    }

    /// A paragraph's lines, without its footnotes.
    fn paragraph_lines(
        &mut self,
        paragraph: &Paragraph,
        x: f32,
        width: f32,
        parent: Option<NodeId>,
        label: Option<(&str, NodeId)>,
        out: &mut Vec<Piece>,
    ) -> Result<(), Refusal> {
        let level = paragraph
            .heading
            .map(|level| reading_level(&mut self.headings, level));
        let kind: TagKind = match level {
            Some(level) => Tag::Hn(
                NonZeroU16::new(u16::from(level)).unwrap_or(NonZeroU16::MIN),
                Some(paragraph.text.trim().to_owned()),
            )
            .into(),
            None if paragraph.role == Role::Caption => Tag::Caption.into(),
            None => Tag::P.into(),
        };
        let mut node = self.tree.group(parent, kind);
        if level.is_none() && paragraph.role == Role::Code {
            node = self.tree.group(Some(node), Tag::Code);
        }
        let mut glyphs = text::shape(paragraph, self.faces)?;

        let body = (width - paragraph.left - paragraph.right).max(1.0);
        let first_width = (body - paragraph.indent).max(1.0);
        let (lines, leaders) = if paragraph.text.contains('\t') {
            text::tabbed_lines(paragraph, &mut glyphs, first_width, body)
        } else {
            (
                text::lines(&paragraph.text, &glyphs, first_width, body),
                HashMap::new(),
            )
        };
        let glyphs = glyphs;
        let directions = bidi::needed(&paragraph.text, paragraph.right_to_left)
            .then(|| bidi::Paragraph::new(&paragraph.text, paragraph.right_to_left));
        let count = lines.len();
        let mut link_nodes: HashMap<usize, NodeId> = HashMap::new();

        for (number, line) in lines.into_iter().enumerate() {
            let first = number == 0;
            let last = number + 1 == count;
            let left = x + paragraph.left + if first { paragraph.indent } else { 0.0 };
            let available = if first { first_width } else { body };
            let in_line: Vec<&Glyph> = glyphs
                .iter()
                .filter(|g| line.contains(&g.cluster))
                .collect();
            let (ascent, descent, natural) = self.metrics(paragraph, &in_line);
            let height = match paragraph.line_height {
                None => natural,
                Some(Measure::Relative(percent)) => natural * percent.fraction(),
                Some(Measure::Absolute(length)) => length.points(),
            };
            let baseline = ascent + (height - ascent - descent) / 2.0;

            let line_width = text::width(&paragraph.text, &glyphs, line.clone());
            let ends_hard = paragraph.text[line.clone()].ends_with('\n');
            let trimmed = text::trimmed(&paragraph.text, line.clone());
            let spaces = in_line
                .iter()
                .filter(|g| g.cluster < trimmed && paragraph.text[g.cluster..].starts_with(' '))
                .count();
            let (start, stretch) = match paragraph.align {
                TextAlign::Center => (left + (available - line_width) / 2.0, 0.0),
                TextAlign::End => (left + available - line_width, 0.0),
                #[allow(clippy::cast_precision_loss)]
                TextAlign::Justify if !last && !ends_hard && spaces > 0 => {
                    (left, (available - line_width).max(0.0) / spaces as f32)
                }
                _ => (left, 0.0),
            };

            let mut piece = Piece {
                height,
                fields: fields_in(paragraph, &line, last),
                ..Piece::default()
            };
            if let Some(fill) = paragraph.background {
                piece.items.push(Item::Rect {
                    x: x + paragraph.left,
                    y: 0.0,
                    width: body,
                    height,
                    color: fill,
                });
            }
            borders(
                &mut piece.items,
                &paragraph.border,
                (x + paragraph.left, 0.0, body, height),
                (first, last),
            );
            if first && let Some((label, label_node)) = label {
                self.label(paragraph, label, label_node, start, baseline, &mut piece)?;
            }

            let mut decorations = Vec::new();
            let mut gaps = Vec::new();
            let mut pen = start;
            // Every glyph of a cluster stands for the whole of it, which ends
            // where the next cluster in the text begins.
            let mut clusters: Vec<usize> = in_line.iter().map(|g| g.cluster).collect();
            clusters.sort_unstable();
            clusters.dedup();
            let end_of = |cluster: usize| {
                clusters
                    .iter()
                    .copied()
                    .find(|&c| c > cluster)
                    .unwrap_or(line.end)
            };
            let drawn = match &directions {
                Some(directions) => visual(directions, &in_line, line.start..trimmed),
                None => in_line.clone(),
            };
            for fragment in fragments(&drawn) {
                let style = &paragraph.runs[fragment[0].run].style;
                let begin = fragment
                    .iter()
                    .map(|g| g.cluster)
                    .min()
                    .unwrap_or(line.start);
                let end = fragment
                    .iter()
                    .map(|g| end_of(g.cluster))
                    .max()
                    .unwrap_or(line.end);
                let shown = paragraph.text[begin..end].trim_end_matches('\n');
                let mut krilla = Vec::new();
                let mut advance = 0.0;
                for glyph in &fragment {
                    let next = end_of(glyph.cluster);
                    let stretched = if stretch > 0.0
                        && glyph.cluster < trimmed
                        && paragraph.text[glyph.cluster..].starts_with(' ')
                    {
                        glyph.advance + stretch
                    } else {
                        glyph.advance
                    };
                    if let Some(&fill) = leaders.get(&glyph.cluster) {
                        gaps.push((
                            pen + advance,
                            pen + advance + stretched,
                            fill,
                            fragment[0].run,
                        ));
                    }
                    advance += stretched;
                    krilla.push(KrillaGlyph::new(
                        krilla::text::GlyphId::new(u32::from(glyph.id)),
                        stretched / style.size,
                        glyph.dx / style.size,
                        glyph.dy / style.size,
                        0.0,
                        (glyph.cluster - begin)..(next.min(begin + shown.len()) - begin),
                        None,
                    ));
                }
                let color = if style.link.is_some() {
                    LINK
                } else {
                    style.color.unwrap_or(INK)
                };
                let link = style
                    .link
                    .and_then(|index| paragraph.links.get(index).map(|uri| (index, uri)))
                    .filter(|(_, uri)| is_external(uri));
                let owner = match link {
                    Some((index, _)) => *link_nodes
                        .entry(index)
                        .or_insert_with(|| self.tree.group(Some(node), Tag::Link)),
                    None => node,
                };
                let line_y = baseline - style.rise;
                if let Some(fill) = style.background {
                    decorations.push(Item::Rect {
                        x: pen,
                        y: line_y - style.base_size,
                        width: advance,
                        height: style.base_size * 1.2,
                        color: fill,
                    });
                }
                if style.underline || link.is_some() {
                    let under = baseline + style.base_size * 0.12;
                    piece.items.push(Item::Rule {
                        from: (pen, under),
                        to: (pen + advance, under),
                        width: (style.base_size * 0.06).max(0.5),
                        color,
                    });
                }
                if style.strike {
                    piece.items.push(Item::Rule {
                        from: (pen, line_y - style.size * 0.3),
                        to: (pen + advance, line_y - style.size * 0.3),
                        width: (style.size * 0.06).max(0.5),
                        color,
                    });
                }
                if !shown.is_empty() {
                    let leaf = self.tree.leaf(owner);
                    piece.items.push(Item::Text {
                        x: pen,
                        baseline: line_y,
                        face: fragment[0].face,
                        size: style.size,
                        color,
                        glyphs: krilla,
                        text: shown.to_owned(),
                        leaf: Some(leaf),
                    });
                }
                if let Some((_, uri)) = link {
                    let leaf = self.tree.leaf(owner);
                    piece.items.push(Item::Link {
                        x: pen,
                        y: 0.0,
                        width: advance.max(1.0),
                        height,
                        uri: uri.clone(),
                        leaf,
                    });
                }
                pen += advance;
            }
            for (from, to, fill, run) in gaps {
                let style = &paragraph.runs[run].style;
                let color = style.color.unwrap_or(INK);
                let line_y = baseline - style.rise;
                if let Some(item) = self.leader(fill, style, (from, to), line_y, color, node)? {
                    piece.items.push(item);
                }
            }
            decorations.append(&mut piece.items);
            piece.items = decorations;

            if first {
                piece.before = paragraph.before;
                piece.keep_with_next = paragraph.heading.is_some();
                piece.page_before = paragraph.page_before;
                piece.heading = level.map(|level| (level, paragraph.text.trim().to_owned()));
            }
            if last {
                piece.after = paragraph.after;
            } else if paragraph.heading.is_some() {
                piece.keep_with_next = true;
            }
            out.push(piece);
        }
        Ok(())
    }

    /// The ascent, descent and natural height of a line: the largest of the
    /// faces and sizes in it, or the paragraph's own where it is empty.
    fn metrics(&mut self, paragraph: &Paragraph, glyphs: &[&Glyph]) -> (f32, f32, f32) {
        let mut ascent: f32 = 0.0;
        let mut descent: f32 = 0.0;
        let mut natural: f32 = 0.0;
        let mut measure = |face: &crate::fonts::Face, style: &Style| {
            ascent = ascent.max(face.ascent * style.size + style.rise.max(0.0));
            descent = descent.max(face.descent * style.size - style.rise.min(0.0));
            natural = natural.max(face.line(style.size));
        };
        if glyphs.is_empty() {
            if let Ok(face) = self
                .faces
                .request(&paragraph.base.family, paragraph.base.variant)
            {
                measure(self.faces.get(face), &paragraph.base);
            }
        } else {
            for glyph in glyphs {
                measure(self.faces.get(glyph.face), &paragraph.runs[glyph.run].style);
            }
        }
        (ascent, descent, natural.max(ascent + descent))
    }

    /// A list label, ending just before the text begins.
    fn label(
        &mut self,
        paragraph: &Paragraph,
        label: &str,
        node: NodeId,
        text_start: f32,
        baseline: f32,
        piece: &mut Piece,
    ) -> Result<(), Refusal> {
        let style = Style {
            link: None,
            ..paragraph.base.clone()
        };
        let shaped = Paragraph::plain(label, &style);
        let glyphs = text::shape(&shaped, self.faces)?;
        let width: f32 = glyphs.iter().map(|g| g.advance).sum();
        let Some(face) = glyphs.first().map(|g| g.face) else {
            return Ok(());
        };
        let leaf = self.tree.leaf(node);
        piece.items.push(Item::Text {
            x: text_start - width - LABEL_GAP,
            baseline,
            face,
            size: style.size,
            color: style.color.unwrap_or(INK),
            glyphs: glyphs
                .iter()
                .enumerate()
                .map(|(index, g)| {
                    let next = glyphs[index..]
                        .iter()
                        .map(|n| n.cluster)
                        .find(|&c| c != g.cluster)
                        .unwrap_or(label.len());
                    KrillaGlyph::new(
                        krilla::text::GlyphId::new(u32::from(g.id)),
                        g.advance / style.size,
                        g.dx / style.size,
                        g.dy / style.size,
                        0.0,
                        g.cluster..next.max(g.cluster),
                        None,
                    )
                })
                .collect(),
            text: label.to_owned(),
            leaf: Some(leaf),
        });
        Ok(())
    }

    fn leader(
        &mut self,
        fill: char,
        style: &Style,
        (from, to): (f32, f32),
        baseline: f32,
        color: Color,
        node: NodeId,
    ) -> Result<Option<Item>, Refusal> {
        let one = fill.to_string();
        let glyphs = text::shape(&Paragraph::plain(&one, style), self.faces)?;
        let [glyph] = &glyphs[..] else {
            return Ok(None);
        };
        if glyph.advance <= 0.0 {
            return Ok(None);
        }
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let count = ((to - from) / glyph.advance).floor().max(0.0) as usize;
        if count == 0 {
            return Ok(None);
        }
        let width = one.len();
        #[allow(clippy::cast_precision_loss)]
        let used = glyph.advance * count as f32;
        Ok(Some(Item::Text {
            x: to - used,
            baseline,
            face: glyph.face,
            size: style.size,
            color,
            glyphs: (0..count)
                .map(|at| {
                    KrillaGlyph::new(
                        krilla::text::GlyphId::new(u32::from(glyph.id)),
                        glyph.advance / style.size,
                        glyph.dx / style.size,
                        glyph.dy / style.size,
                        0.0,
                        at * width..(at + 1) * width,
                        None,
                    )
                })
                .collect(),
            text: one.repeat(count),
            leaf: Some(self.tree.leaf(node)),
        }))
    }

    fn list(
        &mut self,
        list: &List,
        x: f32,
        width: f32,
        parent: Option<NodeId>,
        out: &mut Vec<Piece>,
    ) -> Result<(), Refusal> {
        let node = self.tree.group(parent, Tag::L(list.numbering));
        for item in &list.items {
            let item_node = self.tree.group(Some(node), Tag::LI);
            let label_node = item
                .label
                .as_ref()
                .map(|_| self.tree.group(Some(item_node), Tag::Lbl));
            let body = self.tree.group(Some(item_node), Tag::LBody);
            let inner_x = x + item.indent;
            let inner_width = (width - item.indent).max(1.0);
            let mut first = true;
            for block in &item.blocks {
                match block {
                    Block::Paragraph(paragraph) => {
                        let label = match (&item.label, label_node) {
                            (Some(text), Some(node)) if first => Some((text.as_str(), node)),
                            _ => None,
                        };
                        self.paragraph(paragraph, inner_x, inner_width, Some(body), label, out)?;
                    }
                    // A nested list places itself: its indent is absolute.
                    Block::List(nested) => self.list(nested, x, width, Some(body), out)?,
                    other => self.blocks(
                        std::slice::from_ref(other),
                        inner_x,
                        inner_width,
                        Some(body),
                        out,
                    )?,
                }
                if !matches!(block, Block::List(_)) {
                    first = false;
                }
            }
        }
        Ok(())
    }

    /// A note at the end of the document: its citation in the margin and its
    /// text beside it, the first set off from the body by a short rule.
    fn note(
        &mut self,
        note: &Note,
        x: f32,
        width: f32,
        parent: Option<NodeId>,
        out: &mut Vec<Piece>,
    ) -> Result<(), Refusal> {
        if !self.notes_begun {
            self.notes_begun = true;
            out.push(Piece {
                height: NOTES_GAP,
                items: vec![Item::Rule {
                    from: (x, NOTES_GAP / 2.0),
                    to: (x + width / 3.0, NOTES_GAP / 2.0),
                    width: 0.5,
                    color: INK,
                }],
                ..Piece::default()
            });
        }
        self.note_body(note, x, width, parent, out)
    }

    /// A note's citation in the margin and its text beside it.
    pub(crate) fn note_body(
        &mut self,
        note: &Note,
        x: f32,
        width: f32,
        parent: Option<NodeId>,
        out: &mut Vec<Piece>,
    ) -> Result<(), Refusal> {
        let node = self.tree.group(parent, Tag::Note);
        let label = self.tree.group(Some(node), Tag::Lbl);
        let inner_x = x + NOTE_INDENT;
        let inner_width = (width - NOTE_INDENT).max(1.0);
        let mut first = true;
        for block in &note.blocks {
            match block {
                Block::Paragraph(paragraph) if first => {
                    self.paragraph(
                        paragraph,
                        inner_x,
                        inner_width,
                        Some(node),
                        Some((&note.citation, label)),
                        out,
                    )?;
                }
                other => self.blocks(
                    std::slice::from_ref(other),
                    inner_x,
                    inner_width,
                    Some(node),
                    out,
                )?,
            }
            first = false;
        }
        Ok(())
    }

    fn figure(
        &mut self,
        figure: &Figure,
        x: f32,
        width: f32,
        parent: Option<NodeId>,
        out: &mut Vec<Piece>,
    ) {
        let (pixels_wide, pixels_high) = figure.image.size();
        #[allow(clippy::cast_precision_loss)]
        let aspect = if pixels_wide == 0 {
            1.0
        } else {
            pixels_high as f32 / pixels_wide as f32
        };
        let mut w = figure.width.unwrap_or(width).min(width);
        let mut h = figure.height.unwrap_or(w * aspect);
        if h > self.page_height {
            w *= self.page_height / h;
            h = self.page_height;
        }
        let leaf = match &figure.description {
            Description::Text(alt) => {
                let node = self.tree.group(parent, Tag::Figure(Some(alt.clone())));
                Some(self.tree.leaf(node))
            }
            Description::Missing => {
                let node = self.tree.group(parent, Tag::Figure(None));
                Some(self.tree.leaf(node))
            }
            Description::Decorative => None,
        };
        out.push(Piece {
            height: h,
            items: vec![Item::Image {
                x,
                y: 0.0,
                width: w,
                height: h,
                image: figure.image.clone(),
                leaf,
            }],
            ..Piece::default()
        });
    }

    fn text_box(
        &mut self,
        text_box: &TextBox,
        x: f32,
        width: f32,
        parent: Option<NodeId>,
        out: &mut Vec<Piece>,
    ) -> Result<(), Refusal> {
        let outer = text_box.width.unwrap_or(width).min(width);
        let node = self.tree.group(parent, Tag::Div);
        let first = out.len();
        self.blocks(
            &text_box.blocks,
            x + BOX_PADDING,
            (outer - 2.0 * BOX_PADDING).max(1.0),
            Some(node),
            out,
        )?;
        // The box's edge, drawn piece by piece so that it follows the box
        // across a page: the sides of every piece and the gaps below them,
        // the top above the first and the bottom below the last.
        let last = out.len().saturating_sub(1);
        let half = BOX_PADDING / 2.0;
        for (index, piece) in out.iter_mut().enumerate().skip(first) {
            let top = if index == first { -half } else { 0.0 };
            let bottom = piece.height + if index == last { half } else { piece.after };
            let mut edge = |from: (f32, f32), to: (f32, f32)| {
                piece.items.push(Item::Rule {
                    from,
                    to,
                    width: 0.75,
                    color: BOX_EDGE,
                });
            };
            edge((x, top), (x, bottom));
            edge((x + outer, top), (x + outer, bottom));
            if index == first {
                edge((x, top), (x + outer, top));
            }
            if index == last {
                edge((x, bottom), (x + outer, bottom));
            }
        }
        if let Some(piece) = out.get_mut(first) {
            piece.before += BOX_PADDING;
        }
        if out.len() > first
            && let Some(piece) = out.last_mut()
        {
            piece.after += BOX_PADDING;
        }
        Ok(())
    }

    #[allow(clippy::too_many_lines)]
    fn table(
        &mut self,
        table: &Table,
        x: f32,
        width: f32,
        parent: Option<NodeId>,
        out: &mut Vec<Piece>,
    ) -> Result<(), Refusal> {
        let columns = column_widths(&table.columns, width);
        if columns.is_empty() {
            return Ok(());
        }
        let node = self.tree.group(parent, Tag::Table);
        let mut header: Vec<Piece> = Vec::new();
        let mut repeat: Option<Rc<Vec<Piece>>> = None;
        let first = out.len();
        for (index, row) in table.rows.iter().enumerate() {
            let is_header = index < table.header_rows;
            let row_node = self.tree.group(Some(node), Tag::TR);
            let mut piece = self.row(row, &columns, x, is_header, row_node)?;
            if is_header {
                piece.keep_with_next = true;
                header.push(piece.clone());
            } else {
                if repeat.is_none() && !header.is_empty() {
                    repeat = Some(Rc::new(
                        header
                            .iter()
                            .map(|piece| Piece {
                                items: piece
                                    .items
                                    .iter()
                                    .filter(|item| {
                                        !matches!(item, Item::Link { .. } | Item::Empty { .. })
                                    })
                                    .cloned()
                                    .map(Item::decoration)
                                    .collect(),
                                ..piece.clone()
                            })
                            .collect(),
                    ));
                }
                piece.repeat.clone_from(&repeat);
            }
            out.push(piece);
        }
        if let Some(piece) = out.get_mut(first) {
            piece.before += TABLE_GAP;
        }
        if out.len() > first
            && let Some(piece) = out.last_mut()
        {
            piece.after += TABLE_GAP;
        }
        Ok(())
    }

    /// One row of a table: every cell laid out at its width, the row as tall
    /// as its tallest cell.
    fn row(
        &mut self,
        row: &[Cell],
        columns: &[f32],
        x: f32,
        header: bool,
        node: NodeId,
    ) -> Result<Piece, Refusal> {
        let mut laid: Vec<(f32, f32, &Cell, Vec<Item>, f32)> = Vec::new();
        let mut footnotes = Vec::new();
        let mut fields = Vec::new();
        for cell in row {
            let left = x + columns.iter().take(cell.column).sum::<f32>();
            let width: f32 = columns
                .iter()
                .skip(cell.column)
                .take(cell.span)
                .sum::<f32>()
                .max(8.0);
            let spans = |count: usize| {
                NonZeroU32::new(u32::try_from(count).unwrap_or(1)).filter(|n| n.get() > 1)
            };
            let kind: TagKind = if header {
                Tag::TH(TableHeaderScope::Column)
                    .with_col_span(spans(cell.span))
                    .with_row_span(spans(cell.rows))
                    .into()
            } else {
                Tag::TD
                    .with_col_span(spans(cell.span))
                    .with_row_span(spans(cell.rows))
                    .into()
            };
            let cell_node = self.tree.group(Some(node), kind);
            let mut pieces = Vec::new();
            let inner = (width - 2.0 * cell.padding).max(8.0);
            let pending = std::mem::take(&mut self.break_pending);
            self.blocks(
                &cell.blocks,
                left + cell.padding,
                inner,
                Some(cell_node),
                &mut pieces,
            )?;
            self.break_pending = pending;
            let mut items = Vec::new();
            if !self.tree.holds_content(cell_node) {
                let leaf = self.tree.leaf(cell_node);
                items.push(Item::Empty {
                    x: left + cell.padding,
                    y: cell.padding,
                    leaf,
                });
            }
            let mut y = cell.padding;
            for (index, piece) in pieces.into_iter().enumerate() {
                if index > 0 {
                    y += piece.before;
                }
                items.extend(piece.items.into_iter().map(|item| item.shifted(0.0, y)));
                footnotes.extend(piece.footnotes);
                fields.extend(piece.fields);
                y += piece.height + piece.after;
            }
            laid.push((left, width, cell, items, y + cell.padding));
        }
        let height = laid
            .iter()
            .map(|(.., height)| *height)
            .fold(0.0_f32, f32::max)
            .max(1.0);
        let mut piece = Piece {
            height,
            ..Piece::default()
        };
        piece.footnotes = footnotes;
        piece.fields = fields;
        for (left, width, cell, ..) in &laid {
            if let Some(fill) = cell.background {
                piece.items.push(Item::Rect {
                    x: *left,
                    y: 0.0,
                    width: *width,
                    height,
                    color: fill,
                });
            }
        }
        for (.., items, _) in &mut laid {
            piece.items.append(items);
        }
        for (left, width, cell, ..) in &laid {
            borders(
                &mut piece.items,
                &cell.border,
                (*left, 0.0, *width, height),
                (true, true),
            );
        }
        Ok(piece)
    }
}

/// The level a heading is read at, given the levels of the headings above
/// it: its depth among them, so that the first is a level 1 and none skips a
/// level, which PDF/UA asks of every document. A document that numbers its
/// headings without gaps keeps its own numbers.
fn reading_level(above: &mut Vec<u8>, own: u8) -> u8 {
    while above.last().is_some_and(|&level| level >= own) {
        above.pop();
    }
    above.push(own);
    u8::try_from(above.len()).unwrap_or(u8::MAX)
}

/// A line's glyphs in the order they are drawn: the runs the bidirectional
/// algorithm puts the line in, each run's glyphs turned round where it reads
/// right to left, which is the order its shaper gave them.
fn visual<'g>(
    directions: &bidi::Paragraph<'_>,
    glyphs: &[&'g Glyph],
    line: Range<usize>,
) -> Vec<&'g Glyph> {
    let mut drawn = Vec::with_capacity(glyphs.len());
    for run in directions.line(line) {
        let start = drawn.len();
        drawn.extend(glyphs.iter().filter(|g| run.range.contains(&g.cluster)));
        if run.right_to_left {
            drawn[start..].reverse();
        }
    }
    drawn
}

fn fragments<'g>(glyphs: &[&'g Glyph]) -> Vec<Vec<&'g Glyph>> {
    let mut out: Vec<Vec<&Glyph>> = Vec::new();
    for &glyph in glyphs {
        match out.last_mut() {
            Some(last) if last[0].run == glyph.run && last[0].face == glyph.face => {
                last.push(glyph);
            }
            _ => out.push(vec![glyph]),
        }
    }
    out
}

/// Whether a link leaves the document, which is what a link annotation is
/// written for. A link to a place inside it is read as its text.
fn is_external(uri: &str) -> bool {
    uri.contains("://") || uri.starts_with("mailto:")
}

/// The borders of a box: the sides always, and the top and bottom only where
/// the box begins and ends.
fn borders(
    items: &mut Vec<Item>,
    border: &Edges<Border>,
    (x, y, width, height): (f32, f32, f32, f32),
    (top, bottom): (bool, bool),
) {
    let mut rule = |edge: Option<Border>, from: (f32, f32), to: (f32, f32)| {
        if let Some(edge) = edge {
            items.push(Item::Rule {
                from,
                to,
                width: edge.width.points().max(0.25),
                color: edge.color,
            });
        }
    };
    rule(border.left, (x, y), (x, y + height));
    rule(border.right, (x + width, y), (x + width, y + height));
    if top {
        rule(border.top, (x, y), (x + width, y));
    }
    if bottom {
        rule(border.bottom, (x, y + height), (x + width, y + height));
    }
}

/// Each column's width: the declared ones, scaled down together where they
/// are wider than the page, and the space left shared among the rest, as the
/// window shares it.
fn column_widths(declared: &[Option<f32>], width: f32) -> Vec<f32> {
    if declared.is_empty() {
        return Vec::new();
    }
    let total: f32 = declared.iter().filter_map(|w| *w).sum();
    let unstated = declared.iter().filter(|w| w.is_none()).count();
    let factor = if total > width && total > 0.0 {
        width / total
    } else {
        1.0
    };
    #[allow(clippy::cast_precision_loss)]
    let share = if unstated == 0 {
        0.0
    } else {
        ((width - total * factor) / unstated as f32).max(16.0)
    };
    declared
        .iter()
        .map(|w| w.map_or(share, |points| points * factor))
        .collect()
}

/// The page fields of a paragraph whose text begins in a line of it: those
/// that begin in the line, and on the last line one that shows nothing at its
/// end.
fn fields_in(paragraph: &Paragraph, line: &Range<usize>, last: bool) -> Vec<(usize, usize)> {
    let Some(fielded) = paragraph.fielded else {
        return Vec::new();
    };
    paragraph
        .page_fields
        .iter()
        .enumerate()
        .filter(|(_, (range, _))| line.contains(&range.start) || (last && range.start == line.end))
        .map(|(at, _)| (fielded, at))
        .collect()
}

/// The short rule that sets the footnotes at the foot of a page off from the
/// text above them.
pub(crate) fn foot_rule(x: f32, width: f32) -> Piece {
    Piece {
        height: NOTES_GAP,
        items: vec![Item::Rule {
            from: (x, NOTES_GAP / 2.0),
            to: (x + width / 3.0, NOTES_GAP / 2.0),
            width: 0.5,
            color: INK,
        }],
        ..Piece::default()
    }
}

/// Cut a piece taller than a page at a height: what lies wholly above stays,
/// what does not moves to a second piece, and what crosses the cut — a
/// border, a background — is cut with it.
pub(crate) fn split(piece: Piece, at: f32) -> (Piece, Piece) {
    let mut above = Piece {
        height: at,
        items: Vec::new(),
        before: piece.before,
        heading: piece.heading,
        repeat: piece.repeat.clone(),
        page_before: piece.page_before,
        footnotes: piece.footnotes,
        fields: piece.fields,
        ..Piece::default()
    };
    let mut below = Piece {
        after: piece.after,
        keep_with_next: piece.keep_with_next,
        repeat: piece.repeat,
        ..Piece::default()
    };
    // The cut moves up to the top of the first thing that would be cut
    // through and cannot be: a line of text, a picture.
    let cut = piece
        .items
        .iter()
        .filter(|item| matches!(item, Item::Text { .. } | Item::Image { .. }))
        .map(Item::extent)
        .filter(|(top, bottom)| *top < at && *bottom > at && *top > 0.0)
        .map(|(top, _)| top)
        .fold(at, f32::min);
    for item in piece.items {
        let (top, bottom) = item.extent();
        if bottom <= cut {
            above.items.push(item);
        } else if top >= cut
            || matches!(
                item,
                Item::Text { .. } | Item::Image { .. } | Item::Link { .. }
            )
        {
            below.items.push(item.shifted(0.0, -cut));
        } else {
            let (upper, lower) = cut_item(item, cut);
            above.items.push(upper);
            below.items.push(lower);
        }
    }
    above.height = cut;
    below.height = (piece.height - cut).max(0.0);
    (above, below)
}

/// A rectangle or a rule crossing a cut, as the part above it and the part
/// below, the lower one moved up to begin at the top.
fn cut_item(item: Item, at: f32) -> (Item, Item) {
    match item {
        Item::Rect {
            x,
            y,
            width,
            height,
            color,
        } => (
            Item::Rect {
                x,
                y,
                width,
                height: at - y,
                color,
            },
            Item::Rect {
                x,
                y: 0.0,
                width,
                height: y + height - at,
                color,
            },
        ),
        Item::Rule {
            from,
            to,
            width,
            color,
        } => (
            Item::Rule {
                from,
                to: (to.0, at),
                width,
                color,
            },
            Item::Rule {
                from: (from.0, 0.0),
                to: (to.0, to.1 - at),
                width,
                color,
            },
        ),
        other => (other.clone(), other.shifted(0.0, -at)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read(levels: &[u8]) -> Vec<u8> {
        let mut above = Vec::new();
        levels
            .iter()
            .map(|&level| reading_level(&mut above, level))
            .collect()
    }

    #[test]
    fn a_line_draws_a_stretch_read_right_to_left_from_its_last_glyph() {
        let text = "ab שלום cd";
        let glyphs: Vec<Glyph> = text
            .char_indices()
            .map(|(cluster, _)| Glyph {
                id: 1,
                cluster,
                advance: 1.0,
                dx: 0.0,
                dy: 0.0,
                run: 0,
                face: 0,
            })
            .collect();
        let line: Vec<&Glyph> = glyphs.iter().collect();
        let directions = bidi::Paragraph::new(text, false);
        let drawn: String = visual(&directions, &line, 0..text.len())
            .iter()
            .filter_map(|glyph| text[glyph.cluster..].chars().next())
            .collect();
        assert_eq!(drawn, "ab םולש cd");
    }

    #[test]
    fn headings_numbered_without_gaps_keep_their_numbers() {
        assert_eq!(read(&[1, 2, 3, 2, 1, 2]), [1, 2, 3, 2, 1, 2]);
    }

    #[test]
    fn a_document_that_begins_below_level_one_or_skips_a_level_is_read_without_the_gap() {
        assert_eq!(read(&[2, 3, 2]), [1, 2, 1]);
        assert_eq!(read(&[1, 3, 4, 2]), [1, 2, 3, 2]);
    }

    #[test]
    fn declared_columns_wider_than_the_page_are_scaled_and_the_rest_share_what_is_left() {
        assert_eq!(
            column_widths(&[Some(100.0), Some(300.0)], 200.0),
            [50.0, 150.0]
        );
        assert_eq!(
            column_widths(&[Some(100.0), None, None], 300.0),
            [100.0, 100.0, 100.0]
        );
    }
}
