//! Styles: the property sets a document names, the chain each one inherits
//! through, and the resolution of a name into the properties a renderer wants.
//!
//! ODF keeps formatting in two places that work identically. A *named* style in
//! `styles.xml` is the one a person chose and can see in an application's style
//! list; an *automatic* style in `content.xml` is the one an application
//! generated for a direct formatting change, named `P1`, `T3`, `ce2`. Both are
//! `style:style` elements, both inherit through `style:parent-style-name`, and
//! nothing downstream needs to know which kind it is holding. They are collected
//! into one table here, keyed by family and name, because ODF scopes a style
//! name within its family and a paragraph style and a cell style may share one.
//!
//! Resolution walks the chain from its root down, so that the nearest style
//! wins, beginning at the family's `style:default-style`. The answer is cached,
//! because a spreadsheet asks for the same handful of cell styles once per
//! visible cell per frame.
//
// Author: David M. Anderson
// Built with AI assistance (Claude, Anthropic)

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use crate::data_style::DataStyles;
use crate::draw::Geometry;
use crate::value::{Color, Length, Measure, Percent};
use crate::xml::{Element, Ns};

/// How a list marks its items.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ListKind {
    /// A bullet, or a picture standing for one.
    Bullet,
    /// A number or a letter.
    Number,
}

/// Which kind of thing a style applies to.
///
/// ODF calls this the style family, and it is what makes a style name
/// meaningful: `Standard` names a paragraph style and a table style and they are
/// unrelated.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum Family {
    /// `paragraph`
    Paragraph,
    /// `text`, which is a character style.
    Text,
    /// `section`
    Section,
    /// `table`
    Table,
    /// `table-column`
    TableColumn,
    /// `table-row`
    TableRow,
    /// `table-cell`
    TableCell,
    /// `graphic`
    Graphic,
    /// `presentation`, the family a placeholder on a slide takes.
    Presentation,
    /// `drawing-page`, which is a slide's own background and transition.
    DrawingPage,
    /// `chart`
    Chart,
    /// `ruby`
    Ruby,
    /// A family this crate has no name for, kept so that its styles are still
    /// collected and still resolve.
    Other(Box<str>),
}

impl Family {
    /// The family an attribute value names.
    pub fn parse(text: &str) -> Self {
        match text {
            "paragraph" => Self::Paragraph,
            "text" => Self::Text,
            "section" => Self::Section,
            "table" => Self::Table,
            "table-column" => Self::TableColumn,
            "table-row" => Self::TableRow,
            "table-cell" => Self::TableCell,
            "graphic" => Self::Graphic,
            "presentation" => Self::Presentation,
            "drawing-page" => Self::DrawingPage,
            "chart" => Self::Chart,
            "ruby" => Self::Ruby,
            other => Self::Other(other.into()),
        }
    }
}

/// How a paragraph's lines sit against its edges.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAlign {
    /// Against the start edge, which for a left-to-right document is the left.
    Start,
    /// Against the end edge.
    End,
    /// Centred.
    Center,
    /// Both edges, by stretching the spaces.
    Justify,
}

/// Where a run sits relative to the text it is in, from `style:text-position`:
/// an offset and optionally a size, as in `super`, `33% 80%` or `-8% 80%`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Position {
    /// How far its baseline stands above the text's, as a proportion of the
    /// text's size: negative below it, zero on it.
    pub rise: f32,
    /// Its size, as a proportion of the text's.
    pub scale: f32,
}

impl Position {
    /// The size of a raised or lowered run that states none, as every office
    /// application draws one.
    const SCRIPT_SCALE: f32 = 0.58;

    /// `super`, which leaves the offset and the size to the application.
    pub const SUPER: Self = Self {
        rise: 0.33,
        scale: Self::SCRIPT_SCALE,
    };

    /// `sub`.
    pub const SUB: Self = Self {
        rise: -0.08,
        scale: Self::SCRIPT_SCALE,
    };

    /// Read the attribute's value. An offset that is not understood is the
    /// baseline.
    pub fn parse(value: &str) -> Self {
        let mut parts = value.split_whitespace();
        let stated = match parts.next().unwrap_or_default() {
            "super" => Self::SUPER,
            "sub" => Self::SUB,
            other => match Percent::parse(other) {
                Some(Percent(offset)) if offset != 0.0 => Self {
                    rise: offset / 100.0,
                    scale: Self::SCRIPT_SCALE,
                },
                _ => Self {
                    rise: 0.0,
                    scale: 1.0,
                },
            },
        };
        Self {
            scale: parts
                .next()
                .and_then(Percent::parse)
                .map_or(stated.scale, Percent::fraction),
            ..stated
        }
    }
}

/// Vertical placement inside a cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VerticalAlign {
    /// Against the top.
    Top,
    /// Centred.
    Middle,
    /// Against the bottom.
    Bottom,
}

/// A page or column break asked for before or after a paragraph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Break {
    /// No break.
    Auto,
    /// A new page.
    Page,
    /// A new column.
    Column,
}

/// One edge of a border, as ODF writes all three of its parts in one attribute.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Border {
    /// How thick.
    pub width: Length,
    /// What colour.
    pub color: Color,
}

impl Border {
    /// Parse `0.5pt solid #000000`, in any order of the three parts.
    ///
    /// `None` for `none` and for `hidden`, which are how ODF says there is no
    /// border on this edge — a distinction from the attribute being absent,
    /// which means inherit.
    fn parse(text: &str) -> Option<Self> {
        let mut width = None;
        let mut color = None;
        for word in text.split_whitespace() {
            match word {
                "none" | "hidden" => return None,
                _ => {
                    if let Some(length) = Length::parse(word) {
                        width = Some(length);
                    } else if let Some(parsed) = Color::parse(word) {
                        color = Some(parsed);
                    }
                }
            }
        }
        Some(Self {
            // A border with a style and a colour but no width is the hairline
            // every application draws for one.
            width: width.unwrap_or(Length(0.5)),
            color: color.unwrap_or(Color { r: 0, g: 0, b: 0 }),
        })
    }
}

/// The four edges of a box, in the order ODF's shorthand implies.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Edges<T> {
    /// Left.
    pub left: Option<T>,
    /// Right.
    pub right: Option<T>,
    /// Top.
    pub top: Option<T>,
    /// Bottom.
    pub bottom: Option<T>,
}

/// Four edges, none of them set. Written out rather than derived because
/// deriving it would require the edge's own type to have a default, and neither
/// a length nor a border has one that means anything: the absence of a border is
/// `None`, not a border of zero width.
impl<T> Default for Edges<T> {
    fn default() -> Self {
        Self {
            left: None,
            right: None,
            top: None,
            bottom: None,
        }
    }
}

/// Character formatting.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct TextProperties {
    /// The family asked for, after a `style:font-name` has been resolved through
    /// the document's font face declarations.
    pub font_family: Option<String>,
    /// Size, absolute or a proportion of the parent's.
    pub size: Option<Measure>,
    /// Bold.
    pub bold: Option<bool>,
    /// Italic or oblique, which are not distinguished here because a renderer
    /// picking a face cannot honour the difference.
    pub italic: Option<bool>,
    /// Underlined, of any line style.
    pub underline: Option<bool>,
    /// Struck through, of any line style.
    pub strike: Option<bool>,
    /// Ink colour.
    pub color: Option<Color>,
    /// Whether the ink is stated to be the automatic one,
    /// `style:use-window-font-color="true"`, which a parent's colour does
    /// not show through.
    pub automatic_color: Option<bool>,
    /// Highlight behind the characters.
    pub background: Option<Color>,
    /// Whether the highlight is stated to be none,
    /// `fo:background-color="transparent"`, which a parent's does not show
    /// through.
    pub transparent: Option<bool>,
    /// Superscript or subscript.
    pub position: Option<Position>,
    /// Drawn in capitals whatever the text says.
    pub uppercase: Option<bool>,
    /// Small capitals, `fo:font-variant="small-caps"`: each lowercase letter
    /// drawn as a capital at [`SMALL_CAPS`] of the size.
    pub small_caps: Option<bool>,
    /// Hidden, `text:display="none"`: text the author keeps in the document
    /// and out of print.
    pub hidden: Option<bool>,
    /// The language the text is in, as a tag such as `en-US` or `de`, from
    /// `fo:language` and `fo:country`; `zxx` is text in no language.
    pub language: Option<String>,
}

/// A colour over a parent's: the one stated, none where none is stated, and
/// otherwise the parent's.
fn stated(own: Option<Color>, none: Option<bool>, parent: Option<Color>) -> Option<Color> {
    match (own, none) {
        (Some(color), _) => Some(color),
        (None, Some(true)) => None,
        (None, _) => parent,
    }
}

/// The size a small capital is drawn at, as a share of the text's.
pub const SMALL_CAPS: f32 = 0.8;

impl TextProperties {
    /// These over a parent's: a property this does not state is the parent's.
    #[must_use]
    pub fn over(&self, parent: &Self) -> Self {
        Self {
            font_family: self
                .font_family
                .clone()
                .or_else(|| parent.font_family.clone()),
            size: self.size.or(parent.size),
            bold: self.bold.or(parent.bold),
            italic: self.italic.or(parent.italic),
            underline: self.underline.or(parent.underline),
            strike: self.strike.or(parent.strike),
            color: stated(self.color, self.automatic_color, parent.color),
            automatic_color: self
                .color
                .map(|_| false)
                .or(self.automatic_color)
                .or(parent.automatic_color),
            background: stated(self.background, self.transparent, parent.background),
            transparent: self
                .background
                .map(|_| false)
                .or(self.transparent)
                .or(parent.transparent),
            position: self.position.or(parent.position),
            uppercase: self.uppercase.or(parent.uppercase),
            small_caps: self.small_caps.or(parent.small_caps),
            hidden: self.hidden.or(parent.hidden),
            language: self.language.clone().or_else(|| parent.language.clone()),
        }
    }

    /// Text as these properties draw it, in pieces, each with whether it is
    /// drawn small: in capitals where they say uppercase, and in small
    /// capitals where they say small caps. `ß` is `ẞ`, as `LibreOffice` writes
    /// it, and a letter whose capital is more than one character keeps its own
    /// form, so that what is drawn is as long as the text and a caret's place
    /// in one is its place in the other.
    pub fn cased(&self, text: &str) -> Vec<(String, bool)> {
        let upper = self.uppercase == Some(true);
        let small = !upper && self.small_caps == Some(true);
        let mut pieces: Vec<(String, bool)> = Vec::new();
        for c in text.chars() {
            let mut capital = c.to_uppercase();
            let one = match (c, capital.next(), capital.next()) {
                ('ß', ..) => 'ẞ',
                (_, Some(only), None) => only,
                _ => c,
            };
            let drawn_small = small && c.is_lowercase() && one != c;
            let drawn = if upper || drawn_small { one } else { c };
            match pieces.last_mut() {
                Some((piece, was_small)) if *was_small == drawn_small => piece.push(drawn),
                _ => pieces.push((drawn.to_string(), drawn_small)),
            }
        }
        pieces
    }
}

/// Paragraph formatting.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ParagraphProperties {
    /// Horizontal alignment.
    pub align: Option<TextAlign>,
    /// Space outside the paragraph on each edge.
    pub margin: Edges<Length>,
    /// The first line's extra indent, which is negative for a hanging indent.
    pub text_indent: Option<Length>,
    /// Line spacing, absolute or a proportion of the font size.
    pub line_height: Option<Measure>,
    /// Whether the line spacing is stated some other way than a line height:
    /// `style:line-height-at-least` or `style:line-spacing`, which are not
    /// drawn.
    pub other_line_height: Option<bool>,
    /// Fill behind the paragraph.
    pub background: Option<Color>,
    /// A break asked for before the paragraph.
    pub break_before: Option<Break>,
    /// A break asked for after it.
    pub break_after: Option<Break>,
    /// Borders, per edge.
    pub border: Edges<Border>,
    /// Space between the border and the text, per edge.
    pub padding: Edges<Length>,
    /// The tab stops the paragraph sets, in the order of their positions.
    pub tab_stops: Option<Vec<TabStop>>,
    /// How far apart the stops are that nothing sets, from the default style.
    pub tab_distance: Option<Length>,
    /// Whether the paragraph reads right to left, as `style:writing-mode`
    /// says: which end of a line its first words go at. Where it is set,
    /// `start` and `left` are still the left margin, as `LibreOffice` aligns
    /// them.
    pub right_to_left: Option<bool>,
}

/// A tab stop: where a tab takes the text after it, and how.
#[derive(Debug, Clone, PartialEq)]
pub struct TabStop {
    /// From the paragraph's left margin.
    pub position: Length,
    /// How the text after the tab stands at the stop.
    pub kind: TabKind,
    /// The character the gap is filled with, as the dots of a contents line.
    pub leader: Option<char>,
}

/// How the text after a tab stands at its stop.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TabKind {
    /// Starting at it.
    Left,
    /// Ending at it.
    Right,
    /// Centred on it.
    Center,
    /// With this character, a decimal point, at it.
    Char(char),
}

/// Cell formatting, which a spreadsheet reads for every visible cell.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CellProperties {
    /// Fill.
    pub background: Option<Color>,
    /// Vertical placement of the text in the cell.
    pub vertical_align: Option<VerticalAlign>,
    /// Borders, per edge.
    pub border: Edges<Border>,
    /// Space between the border and the text, per edge.
    pub padding: Edges<Length>,
    /// Whether a line too long for the cell wraps rather than overflowing.
    pub wrap: Option<bool>,
}

/// What fills a shape or the ground behind a slide.
///
/// A named gradient rather than the gradient itself, because ODF defines each
/// one once in `office:styles` and refers to it by name from every style that
/// uses it — resolving it here would copy it per style. [`Styles::gradient`]
/// looks it up.
#[derive(Debug, Clone, Default, PartialEq)]
pub enum Fill {
    /// Nothing is drawn: whatever is behind shows through.
    #[default]
    None,
    /// One colour.
    Solid(Color),
    /// The gradient of this name.
    Gradient(String),
    /// The picture of this name, stretched over the shape.
    Image(String),
    /// The picture of this name, laid at a size of its own, repeated across
    /// the shape or placed once.
    Tiled(String, Tiling),
}

/// How a picture that is not stretched is laid over a shape, measured against
/// `LibreOffice` on a deck of tiled fills.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tiling {
    /// Whether the picture repeats across the shape or is placed once.
    pub repeat: bool,
    /// The tile's width, where the style gives one; otherwise the picture's own.
    pub width: Option<Extent>,
    /// The tile's height, where the style gives one; otherwise the picture's own.
    pub height: Option<Extent>,
    /// The point of the shape a tile is placed against, as fractions of its
    /// width and height: `(0.5, 0.5)`, the centre, unless the style names a
    /// corner or an edge.
    pub anchor: (f32, f32),
    /// How far the tiles are moved from there, right and down, as fractions of
    /// a tile.
    pub shift: (f32, f32),
    /// Every other row moved across, or every other column moved down, by a
    /// fraction of a tile.
    pub offset: Option<Offset>,
}

/// A tile's width or height.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Extent {
    /// A length.
    Length(Length),
    /// A fraction of the shape's own width or height.
    Share(f32),
}

/// How alternate rows or columns of tiles are moved.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Offset {
    /// Every other row, across by this fraction of a tile.
    Rows(f32),
    /// Every other column, down by this fraction of a tile.
    Columns(f32),
}

impl Tiling {
    /// One tile, `(x, y, width, height)`, from the shape's top left corner, for
    /// a shape and a picture of these sizes. The others, where it repeats, lie
    /// a tile's width and height apart from it. `None` where the tile has no
    /// size.
    pub fn tile(&self, shape: (f32, f32), picture: (f32, f32)) -> Option<(f32, f32, f32, f32)> {
        let resolve = |extent: Option<Extent>, whole: f32, own: f32| match extent {
            Some(Extent::Length(length)) => length.points(),
            Some(Extent::Share(fraction)) => fraction * whole,
            None => own,
        };
        let width = resolve(self.width, shape.0, picture.0);
        let height = resolve(self.height, shape.1, picture.1);
        if width <= 0.0 || height <= 0.0 || !width.is_finite() || !height.is_finite() {
            return None;
        }
        Some((
            self.anchor.0 * (shape.0 - width) + self.shift.0 * width,
            self.anchor.1 * (shape.1 - height) + self.shift.1 * height,
            width,
            height,
        ))
    }
}

/// How a gradient runs, which is the part of it a renderer has to understand.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GradientStyle {
    /// Along an axis, from one edge to the other.
    Linear,
    /// Along an axis, from the middle outwards to both edges.
    Axial,
    /// Out from a point, in circles.
    Radial,
    /// Out from a point, in ellipses.
    Ellipsoidal,
    /// Out from a point, in squares.
    Square,
    /// Out from a point, in rectangles.
    Rectangular,
}

/// One of a document's named gradients.
///
/// ODF 1.3 also permits a list of `loext:gradient-stop` children, which
/// `LibreOffice` writes alongside the two colour attributes and which say the same
/// thing for a two-stop gradient. The attributes are read and the stops are not:
/// every gradient in the corpus has exactly two stops that repeat what
/// `draw:start-color` and `draw:end-color` already say, and a renderer that
/// interpolated more of them would be drawing something no fixture can check.
#[derive(Debug, Clone, PartialEq)]
pub struct Gradient {
    /// How it runs.
    pub style: GradientStyle,
    /// The colour it begins at.
    pub start: Color,
    /// The colour it ends at.
    pub end: Color,
    /// The direction, in degrees. ODF measures it counter-clockwise from the
    /// direction that runs bottom to top, so 0 is upward and 90 points left.
    pub angle: f32,
    /// How much of each end is the flat colour before the blend begins, as a
    /// proportion of the whole.
    pub border: f32,
    /// Where the centre is, for the styles that have one, as a proportion of the
    /// shape's width and height.
    pub center: (f32, f32),
}

impl Gradient {
    /// How far a point is from the start colour towards the end one, from
    /// nought to one, in a shape of `size` whose top left corner is the
    /// origin, as `LibreOffice` draws it, measured on a deck of each style.
    ///
    /// Linear and axial run along the direction the gradient gives, across the
    /// shape's extent in that direction. The other four run in from the
    /// outside, at the start colour, to the centre `draw:cx` and `draw:cy`
    /// name, turned by the angle: radial in circles through the shape's
    /// corners; ellipsoidal in ellipses through them, `size / √2` across;
    /// rectangular in the rectangles that are the shape's box turned; square in
    /// squares as wide as the longer side turned. An ellipse or a rectangle
    /// moves in the same distance on both axes, so it ends as a line rather
    /// than a point. The border is the share of the run that stays the start
    /// colour.
    pub fn level(&self, point: (f32, f32), size: (f32, f32)) -> f32 {
        let (width, height) = size;
        let radians = self.angle.to_radians();
        let (sin, cos) = radians.sin_cos();
        let border = self.border.clamp(0.0, 0.99);
        let blend = |t: f32| t.clamp(0.0, 1.0);
        if matches!(self.style, GradientStyle::Linear | GradientStyle::Axial) {
            let axis = (sin, -cos);
            let along = |x: f32, y: f32| (x - width / 2.0) * axis.0 + (y - height / 2.0) * axis.1;
            let corners = [(0.0, 0.0), (width, 0.0), (width, height), (0.0, height)]
                .map(|(x, y)| along(x, y));
            let low = corners.iter().copied().fold(f32::MAX, f32::min);
            let high = corners.iter().copied().fold(f32::MIN, f32::max);
            let t = (along(point.0, point.1) - low) / (high - low).max(f32::EPSILON);
            let t = blend((t - border) / (1.0 - border));
            return if self.style == GradientStyle::Axial {
                (t - 0.5).abs() * 2.0
            } else {
                t
            };
        }
        let scale = 1.0 - border;
        let (dx, dy) = (
            point.0 - self.center.0 * width,
            point.1 - self.center.1 * height,
        );
        let (x, y) = (dx * cos - dy * sin, dx * sin + dy * cos);
        let (turned_width, turned_height) = (
            width * cos.abs() + height * sin.abs(),
            width * sin.abs() + height * cos.abs(),
        );
        match self.style {
            GradientStyle::Radial => {
                blend(1.0 - x.hypot(y) / (width.hypot(height) / 2.0 * scale).max(f32::EPSILON))
            }
            GradientStyle::Ellipsoidal => {
                let radii = (
                    width / std::f32::consts::SQRT_2 * scale,
                    height / std::f32::consts::SQRT_2 * scale,
                );
                ellipse_level(x.abs(), y.abs(), radii)
            }
            GradientStyle::Rectangular => box_level(
                x.abs(),
                y.abs(),
                (turned_width / 2.0 * scale, turned_height / 2.0 * scale),
            ),
            _ => {
                let half_side = width.max(height) * (cos.abs() + sin.abs()) / 2.0 * scale;
                box_level(x.abs(), y.abs(), (half_side, half_side))
            }
        }
    }
}

/// How far in a point is among rectangles that shrink by the same distance
/// on both sides from half-sizes `outer`.
fn box_level(x: f32, y: f32, outer: (f32, f32)) -> f32 {
    let step = outer.0.min(outer.1).max(f32::EPSILON);
    ((outer.0 - x) / step)
        .min((outer.1 - y) / step)
        .clamp(0.0, 1.0)
}

/// How far in a point is among ellipses that shrink by the same distance on
/// both axes from radii `outer`: the level whose ellipse passes through it,
/// found by halving, since no formula gives it.
fn ellipse_level(x: f32, y: f32, outer: (f32, f32)) -> f32 {
    let step = outer.0.min(outer.1);
    let inside = |t: f32| {
        let (a, b) = (outer.0 - t * step, outer.1 - t * step);
        if a <= 0.0 || b <= 0.0 {
            return x <= a.max(0.0) && y <= b.max(0.0);
        }
        (x / a).powi(2) + (y / b).powi(2) <= 1.0
    };
    if !inside(0.0) {
        return 0.0;
    }
    let (mut low, mut high) = (0.0f32, 1.0f32);
    for _ in 0..24 {
        let middle = f32::midpoint(low, high);
        if inside(middle) {
            low = middle;
        } else {
            high = middle;
        }
    }
    low
}

/// Which of ODF's fill styles a shape uses, before the value it needs is found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FillKind {
    None,
    Solid,
    Gradient,
    /// A tiled or stretched picture.
    Bitmap,
    /// A pattern of lines, which nothing here draws.
    Hatch,
}

/// What a style says about how its fill picture is laid, each part of which
/// inherits on its own.
#[derive(Debug, Clone, Default, PartialEq)]
struct PictureFill {
    repeat: Option<String>,
    width: Option<Extent>,
    height: Option<Extent>,
    anchor: Option<(f32, f32)>,
    shift_x: Option<f32>,
    shift_y: Option<f32>,
    offset: Option<Offset>,
}

impl PictureFill {
    fn fill(&self, name: String) -> Fill {
        match self.repeat.as_deref() {
            Some("stretch") => Fill::Image(name),
            repeat => Fill::Tiled(
                name,
                Tiling {
                    repeat: repeat != Some("no-repeat"),
                    width: self.width,
                    height: self.height,
                    anchor: self.anchor.unwrap_or((0.5, 0.5)),
                    shift: (self.shift_x.unwrap_or(0.0), self.shift_y.unwrap_or(0.0)),
                    offset: self.offset,
                },
            ),
        }
    }

    fn apply(&mut self, p: &Element) {
        if let Some(repeat) = p.attr(&Ns::Style, "repeat") {
            self.repeat = Some(repeat.to_owned());
        }
        let extent = |local: &str| {
            let text = p.attr(&Ns::Draw, local)?;
            match Percent::parse(text) {
                Some(percent) => Some(Extent::Share(percent.fraction())),
                None => Length::parse(text).map(Extent::Length),
            }
        };
        if let Some(width) = extent("fill-image-width") {
            self.width = Some(width);
        }
        if let Some(height) = extent("fill-image-height") {
            self.height = Some(height);
        }
        if let Some(point) = p.attr(&Ns::Draw, "fill-image-ref-point") {
            let across = if point.ends_with("left") {
                0.0
            } else if point.ends_with("right") {
                1.0
            } else {
                0.5
            };
            let down = if point.starts_with("top") {
                0.0
            } else if point.starts_with("bottom") {
                1.0
            } else {
                0.5
            };
            self.anchor = Some((across, down));
        }
        let share = |local: &str| p.attr(&Ns::Draw, local).and_then(Percent::parse);
        if let Some(x) = share("fill-image-ref-point-x") {
            self.shift_x = Some(x.fraction());
        }
        if let Some(y) = share("fill-image-ref-point-y") {
            self.shift_y = Some(y.fraction());
        }
        if let Some(offset) = p.attr(&Ns::Draw, "tile-repeat-offset") {
            let mut words = offset.split_whitespace();
            if let Some(amount) = words.next().and_then(Percent::parse) {
                self.offset = Some(match words.next() {
                    Some("vertical") => Offset::Columns(amount.fraction()),
                    _ => Offset::Rows(amount.fraction()),
                });
            }
        }
    }
}

/// How a shape is filled and outlined.
///
/// **The kind of fill and the value it uses are separate properties and inherit
/// separately**, which is the whole reason they are separate fields here. A
/// style may set `draw:fill-color` and say nothing about `draw:fill`: that names
/// the colour a solid fill would use and does *not* turn the fill on, so a shape
/// whose parent style says `draw:fill="none"` stays empty. Reading the colour as
/// though it were the fill puts a white box over the slide, which is what a
/// template's subtitle placeholder did until this was split.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GraphicProperties {
    kind: Option<FillKind>,
    color: Option<Color>,
    gradient: Option<String>,
    image: Option<String>,
    picture: PictureFill,
    shadow: ShadowParts,
    /// Outline colour, absent when the stroke is `none`.
    pub stroke: Option<Color>,
    /// Outline width.
    pub stroke_width: Option<Length>,
    /// How opaque the fill is, from zero to one.
    pub opacity: Option<f32>,
    /// Where the shape's own label sits between its top and bottom edges.
    pub text_anchor: Option<Anchor>,
    /// Whether the shape is decoration that says nothing, which an accessible
    /// reading skips: `LibreOffice`'s `loext:decorative`, the one way ODF
    /// producers write it.
    pub decorative: Option<bool>,
    /// A dimension line's distance from the points it measures, which may be
    /// negative to put it on the other side: `draw:line-distance`.
    pub line_distance: Option<Length>,
    /// How far a dimension line's guides run past it: `draw:guide-overhang`.
    pub guide_overhang: Option<Length>,
    /// The gap between a point a dimension line measures and the start of its
    /// guide: `draw:guide-distance`.
    pub guide_distance: Option<Length>,
    /// Whether a dimension line and its label go on the other side of the
    /// points, the label under the line: `draw:placing="below"`.
    pub placed_below: Option<bool>,
    /// The marker at a line's first end, by name, and how wide it is drawn.
    pub marker_start: Option<(String, Option<Length>)>,
    /// The marker at a line's last end, by name, and how wide it is drawn.
    pub marker_end: Option<(String, Option<Length>)>,
}

/// Where a shape's label sits between its top and bottom edges.
///
/// `draw:textarea-vertical-align`. A drawing shape is a box a label is centred
/// in far more often than it is a box a label starts at the top of, so the two
/// look nothing alike and the attribute cannot be ignored: the numeral in a
/// circle is the ordinary case.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    /// Against the top edge.
    Top,
    /// Centred between the two.
    Middle,
    /// Against the bottom edge.
    Bottom,
}

impl Anchor {
    /// How much of the room left over above and below the label goes above it.
    #[must_use]
    pub fn share(self) -> f32 {
        match self {
            Self::Top => 0.0,
            Self::Middle => 0.5,
            Self::Bottom => 1.0,
        }
    }
}

/// A shadow's properties, each inheriting on its own as a fill's do.
#[derive(Debug, Clone, Default, PartialEq)]
struct ShadowParts {
    visible: Option<bool>,
    x: Option<Length>,
    y: Option<Length>,
    color: Option<Color>,
    opacity: Option<f32>,
}

impl ShadowParts {
    fn apply(&mut self, p: &Element) {
        if let Some(shadow) = p.attr(&Ns::Draw, "shadow") {
            self.visible = Some(shadow == "visible");
        }
        let length = |local: &str| p.attr(&Ns::Draw, local).and_then(Length::parse);
        if let Some(x) = length("shadow-offset-x") {
            self.x = Some(x);
        }
        if let Some(y) = length("shadow-offset-y") {
            self.y = Some(y);
        }
        if let Some(color) = p.attr(&Ns::Draw, "shadow-color").and_then(Color::parse) {
            self.color = Some(color);
        }
        if let Some(opacity) = p.attr(&Ns::Draw, "shadow-opacity").and_then(Percent::parse) {
            self.opacity = Some(opacity.fraction().clamp(0.0, 1.0));
        }
    }
}

/// The shadow a shape casts: its outline again, moved by the offset and
/// filled in the colour at the opacity, under the shape. A blur is not drawn.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Shadow {
    /// How far the shadow lies to the right of and below the shape, on the page.
    pub offset: (Length, Length),
    /// Its colour.
    pub color: Color,
    /// How opaque it is, from zero to one.
    pub opacity: f32,
}

impl GraphicProperties {
    /// The shadow, where the style turns it on. What the styles leave unsaid
    /// is what `LibreOffice`'s default graphic style says: 0.2 cm down and to
    /// the right, in grey, opaque.
    pub fn shadow(&self) -> Option<Shadow> {
        let parts = &self.shadow;
        if parts.visible != Some(true) {
            return None;
        }
        let usual = Length(0.2 / 2.54 * 72.0);
        Some(Shadow {
            offset: (parts.x.unwrap_or(usual), parts.y.unwrap_or(usual)),
            color: parts.color.unwrap_or(Color {
                r: 0x80,
                g: 0x80,
                b: 0x80,
            }),
            opacity: parts.opacity.unwrap_or(1.0),
        })
    }

    /// What the shape's shadow is drawn with, beside the shadow itself: the
    /// same outline at the same width, filled in the shadow's colour where the
    /// shape is filled or `pictured` says it frames a picture, at the shadow's
    /// opacity times the shape's own.
    pub fn cast_shadow(&self, pictured: bool) -> Option<(Self, Shadow)> {
        let shadow = self.shadow()?;
        let filled = pictured || self.fill() != Fill::None;
        let cast = Self {
            kind: Some(if filled {
                FillKind::Solid
            } else {
                FillKind::None
            }),
            color: Some(shadow.color),
            gradient: None,
            image: None,
            picture: PictureFill::default(),
            shadow: ShadowParts::default(),
            stroke: self.stroke.map(|_| shadow.color),
            opacity: Some(shadow.opacity * self.opacity.unwrap_or(1.0)),
            ..self.clone()
        };
        Some((cast, shadow))
    }

    /// What actually fills the shape, once the kind and its value are put
    /// together.
    ///
    /// A kind whose value the style never gave — `draw:fill="gradient"` with no
    /// gradient named — fills nothing, which is the honest answer and not a
    /// guess at which gradient was meant.
    pub fn fill(&self) -> Fill {
        match self.kind {
            None | Some(FillKind::None | FillKind::Hatch) => Fill::None,
            Some(FillKind::Solid) => self.color.map_or(Fill::None, Fill::Solid),
            Some(FillKind::Gradient) => self.gradient.clone().map_or(Fill::None, Fill::Gradient),
            Some(FillKind::Bitmap) => self
                .image
                .clone()
                .map_or(Fill::None, |name| self.picture.fill(name)),
        }
    }
}

/// Everything a resolved style says, across every family.
///
/// One type rather than one per family, because a paragraph carries character
/// properties, a cell carries paragraph properties, and a renderer asking for a
/// cell's font would otherwise have to resolve three styles and merge them
/// itself.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Properties {
    /// Character formatting.
    pub text: TextProperties,
    /// Paragraph formatting.
    pub paragraph: ParagraphProperties,
    /// Cell formatting.
    pub cell: CellProperties,
    /// Shape formatting.
    pub graphic: GraphicProperties,
    /// Whether the master page's own background shows through, from a
    /// `drawing-page` style. A presentation's, and `None` where nothing said.
    pub background_visible: Option<bool>,
    /// Whether the master page's decorations are drawn.
    pub background_objects_visible: Option<bool>,
    /// Whether the master's footer is shown, `presentation:display-footer`.
    pub display_footer: Option<bool>,
    /// Whether the master's date is shown, `presentation:display-date-time`.
    pub display_date_time: Option<bool>,
    /// Whether the master's slide number is shown,
    /// `presentation:display-page-number`.
    pub display_page_number: Option<bool>,
    /// Whether a slide is left out of a show, from `presentation:visibility`.
    pub hidden: Option<bool>,
    /// A column's width, from a `table-column` style.
    pub column_width: Option<Length>,
    /// A row's height, from a `table-row` style.
    pub row_height: Option<Length>,
}

/// A page's dimensions and margins, from a `style:page-layout`.
#[derive(Debug, Clone, PartialEq)]
pub struct PageLayout {
    /// The page's width.
    pub width: Length,
    /// Its height.
    pub height: Length,
    /// The margins inside it.
    pub margin: Edges<Length>,
    /// How a spreadsheet printed on it is fitted to its pages.
    pub fit: Fit,
    /// Whether a spreadsheet's pages run down its columns first and then
    /// across, which is ODF's default, or across its rows first.
    pub down_first: bool,
    /// The space a page header takes, where the layout gives it one.
    pub header: Option<Band>,
    /// The space a page footer takes.
    pub footer: Option<Band>,
}

/// The space a page header or footer takes inside the page's margins: at
/// least `min_height` for its text, and `spacing` between it and the body.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Band {
    /// The least height of its text.
    pub min_height: Length,
    /// The gap between it and the body.
    pub spacing: Length,
}

/// How a spreadsheet is fitted to its pages, from `style:scale-to`,
/// `style:scale-to-pages` and `scale-to-X` with `scale-to-Y`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Fit {
    /// Drawn at a share of its size: 1 is as it is.
    Scale(f32),
    /// Drawn as large as it can be on no more than this many pages.
    Pages(u32),
    /// Drawn as large as it can be no more than this many pages across and
    /// this many down, where each is said.
    Within {
        /// Pages across.
        across: Option<u32>,
        /// Pages down.
        down: Option<u32>,
    },
}

impl Default for PageLayout {
    /// US Letter portrait with one-inch margins.
    ///
    /// Reached only by a document that declares no page layout at all, which no
    /// office application produces: the answer normally comes from the document's
    /// own master page and this is never consulted. The size still has to be
    /// something, and it is the paper the producer on this machine writes —
    /// `LibreOffice` 25.2 puts `8.5in` by `11in` in every document it creates here.
    /// A4 would be the other choice and neither is more right.
    fn default() -> Self {
        Self {
            width: Length(612.0),
            height: Length(792.0),
            margin: Edges {
                left: Some(Length(72.0)),
                right: Some(Length(72.0)),
                top: Some(Length(72.0)),
                bottom: Some(Length(72.0)),
            },
            fit: Fit::Scale(1.0),
            down_first: true,
            header: None,
            footer: None,
        }
    }
}

/// One style as the document declares it.
pub struct Style {
    /// Its name, as everything else refers to it.
    pub name: String,
    /// The name a person sees in an application's style list, where it differs
    /// from the name in the file. ODF encodes a space as `_20_` in a style name
    /// and carries the readable spelling in this attribute.
    pub display_name: Option<String>,
    /// Its family.
    pub family: Family,
    /// The style it inherits from.
    pub parent: Option<String>,
    /// The `style:style` element itself, so that a property this crate does not
    /// model is still reachable.
    pub element: Element,
}

/// Every style in a document, from both of the places they live.
pub struct Styles {
    by_name: HashMap<(Family, String), Style>,
    defaults: HashMap<Family, Element>,
    page_layouts: HashMap<String, PageLayout>,
    master_pages: HashMap<String, Element>,
    lists: HashMap<String, Element>,
    gradients: HashMap<String, Gradient>,
    markers: HashMap<String, Geometry>,
    fill_images: HashMap<String, String>,
    font_faces: HashMap<String, String>,
    formats: DataStyles,
    cache: RefCell<HashMap<(Family, String), Rc<Properties>>>,
}

impl Styles {
    /// Collect the styles of a document from its two parts.
    ///
    /// Both are optional because both are optional in the format: a package may
    /// carry all its formatting in automatic styles in `content.xml` and no
    /// `styles.xml` at all.
    pub fn collect(content: Option<&Element>, styles: Option<&Element>) -> Self {
        let mut this = Self {
            by_name: HashMap::new(),
            defaults: HashMap::new(),
            page_layouts: HashMap::new(),
            master_pages: HashMap::new(),
            lists: HashMap::new(),
            gradients: HashMap::new(),
            markers: HashMap::new(),
            fill_images: HashMap::new(),
            font_faces: HashMap::new(),
            formats: DataStyles::default(),
            cache: RefCell::new(HashMap::new()),
        };
        // styles.xml first, so that an automatic style in content.xml with the
        // same family and name as a named one wins. They do not collide in
        // practice, and the order is what decides if they ever do.
        for root in [styles, content].into_iter().flatten() {
            this.collect_from(root);
        }
        this
    }

    fn collect_from(&mut self, root: &Element) {
        for container in root.elements() {
            match () {
                () if container.is(&Ns::Office, "font-face-decls") => {
                    for face in container.elements() {
                        let Some(name) = face.attr(&Ns::Style, "name") else {
                            continue;
                        };
                        // `svg:font-family` is the family a renderer asks the
                        // system for; the declaration's own name is only a
                        // handle that the styles refer to it by, and the two
                        // usually but not always agree.
                        let family = face
                            .attr(&Ns::Svg, "font-family")
                            .unwrap_or(name)
                            .trim_matches('\'')
                            .to_owned();
                        self.font_faces.insert(name.to_owned(), family);
                    }
                }
                () if container.is(&Ns::Office, "styles")
                    || container.is(&Ns::Office, "automatic-styles") =>
                {
                    for element in container.elements() {
                        self.collect_style(element);
                    }
                }
                () if container.is(&Ns::Office, "master-styles") => {
                    for master in container.elements() {
                        if let Some(name) = master.attr(&Ns::Style, "name") {
                            self.master_pages.insert(name.to_owned(), master.clone());
                        }
                    }
                }
                () => {}
            }
        }
    }

    fn collect_style(&mut self, element: &Element) {
        if element.name.ns == Ns::Number {
            self.formats.collect(element);
        } else if element.is(&Ns::Style, "style") {
            let Some(name) = element.attr(&Ns::Style, "name") else {
                return;
            };
            let family = Family::parse(element.attr(&Ns::Style, "family").unwrap_or_default());
            let style = Style {
                name: name.to_owned(),
                display_name: element
                    .attr(&Ns::Style, "display-name")
                    .map(ToOwned::to_owned),
                family: family.clone(),
                parent: element
                    .attr(&Ns::Style, "parent-style-name")
                    .map(ToOwned::to_owned),
                element: element.clone(),
            };
            self.by_name.insert((family, name.to_owned()), style);
        } else if element.is(&Ns::Style, "default-style") {
            let family = Family::parse(element.attr(&Ns::Style, "family").unwrap_or_default());
            self.defaults.insert(family, element.clone());
        } else if element.is(&Ns::Style, "page-layout") {
            if let Some(name) = element.attr(&Ns::Style, "name") {
                self.page_layouts
                    .insert(name.to_owned(), page_layout(element));
            }
        } else if element.is(&Ns::Draw, "fill-image") {
            if let (Some(name), Some(href)) = (
                element.attr(&Ns::Draw, "name"),
                element.attr(&Ns::Xlink, "href"),
            ) {
                self.fill_images.insert(name.to_owned(), href.to_owned());
            }
        } else if element.is(&Ns::Draw, "marker") {
            if let (Some(name), Some(outline)) = (
                element.attr(&Ns::Draw, "name"),
                Geometry::read_path(element),
            ) {
                self.markers.insert(name.to_owned(), outline);
            }
        } else if element.is(&Ns::Draw, "gradient") {
            if let Some(name) = element.attr(&Ns::Draw, "name") {
                self.gradients.insert(name.to_owned(), gradient(element));
            }
        } else if element.is(&Ns::Text, "list-style")
            && let Some(name) = element.attr(&Ns::Style, "name")
        {
            self.lists.insert(name.to_owned(), element.clone());
        }
    }

    /// Take in a style an edit has written into the document, so that it
    /// resolves from now on.
    ///
    /// Nothing is ever taken out: a style an undo removed from the tree stays
    /// here, which keeps its name from being given to a different style while
    /// a resolution of it may still be cached.
    pub fn add(&mut self, element: &Element) {
        if let (Some(name), Some(family)) = (
            element.attr(&Ns::Style, "name"),
            element.attr(&Ns::Style, "family"),
        ) {
            let key = (Family::parse(family), name.to_owned());
            self.cache.borrow_mut().remove(&key);
        }
        self.collect_style(element);
    }

    /// Read a part again after it has changed: what it declares replaces what
    /// was known of the same names, and nothing else is forgotten.
    pub fn reread(&mut self, root: &Element) {
        self.collect_from(root);
        self.cache.borrow_mut().clear();
    }

    /// The families the document's font face declarations ask for, sorted.
    pub fn font_families(&self) -> Vec<String> {
        let mut families: Vec<String> = self.font_faces.values().cloned().collect();
        families.sort_by_key(|family| family.to_lowercase());
        families.dedup();
        families
    }

    /// Learn of a font face declaration written into a document after it was
    /// read: `name` is what a style names it by, `family` the family it asks
    /// for.
    pub fn add_font_face(&mut self, name: &str, family: &str) {
        self.font_faces.insert(name.to_owned(), family.to_owned());
        self.cache.borrow_mut().clear();
    }

    /// The data styles, by name.
    pub fn data_styles(&self) -> &DataStyles {
        &self.formats
    }

    /// The data style a cell style names, from itself or the nearest style it
    /// inherits from that names one.
    pub fn data_style_of(&self, cell_style: &str) -> Option<&str> {
        let mut name = cell_style;
        for _ in 0..32 {
            let style = self.style(&Family::TableCell, name)?;
            if let Some(data) = style.element.attr(&Ns::Style, "data-style-name") {
                return Some(data);
            }
            name = style.parent.as_deref()?;
        }
        None
    }

    /// A style by family and name.
    pub fn style(&self, family: &Family, name: &str) -> Option<&Style> {
        self.by_name.get(&(family.clone(), name.to_owned()))
    }

    /// A gradient by name, as a fill refers to one.
    pub fn gradient(&self, name: &str) -> Option<&Gradient> {
        self.gradients.get(name)
    }

    /// A named line-end marker's outline, in the space its `svg:viewBox`
    /// declares.
    pub fn marker(&self, name: &str) -> Option<&Geometry> {
        self.markers.get(name)
    }

    /// Where the picture of a named fill image lives inside the package.
    pub fn fill_image(&self, name: &str) -> Option<&str> {
        self.fill_images.get(name).map(String::as_str)
    }

    /// The paragraph style a document gives headings of a level: the one that
    /// declares `style:default-outline-level` as that level, and failing that
    /// the one `LibreOffice` names `Heading_20_{level}`.
    pub fn heading_style(&self, level: u8) -> Option<&str> {
        let wanted = level.to_string();
        let declared = self
            .by_name
            .iter()
            .filter(|((family, _), style)| {
                *family == Family::Paragraph
                    && style.element.attr(&Ns::Style, "default-outline-level")
                        == Some(wanted.as_str())
            })
            .map(|((_, name), _)| name.as_str())
            .min();
        declared.or_else(|| {
            let conventional = format!("Heading_20_{level}");
            self.by_name
                .get_key_value(&(Family::Paragraph, conventional))
                .map(|((_, name), _)| name.as_str())
        })
    }

    /// Whether a style of a family and name is in the document.
    pub fn has_style(&self, family: &Family, name: &str) -> bool {
        self.by_name
            .contains_key(&(family.clone(), name.to_owned()))
    }

    /// Whether a list style numbers its items or marks them, by the first of
    /// its levels that says.
    pub fn list_kind(&self, name: &str) -> Option<ListKind> {
        self.lists.get(name)?.elements().find_map(|level| {
            if level.name.ns != Ns::Text {
                return None;
            }
            match &*level.name.local {
                "list-level-style-number" => Some(ListKind::Number),
                "list-level-style-bullet" | "list-level-style-image" => Some(ListKind::Bullet),
                _ => None,
            }
        })
    }

    /// A list style of a kind the document already has, the first by name.
    pub fn list_style_for(&self, kind: ListKind) -> Option<&str> {
        self.lists
            .keys()
            .filter(|name| self.list_kind(name) == Some(kind))
            .map(String::as_str)
            .min()
    }

    /// A list style by name, as the `text:list-style-name` of a list refers to
    /// one.
    pub fn list_style(&self, name: &str) -> Option<&Element> {
        self.lists.get(name)
    }

    /// A master page by name.
    pub fn master_page(&self, name: &str) -> Option<&Element> {
        self.master_pages.get(name)
    }

    /// The page layout a master page points at.
    pub fn page_layout_of(&self, master_page: &str) -> Option<&PageLayout> {
        let master = self.master_pages.get(master_page)?;
        let layout = master.attr(&Ns::Style, "page-layout-name")?;
        self.page_layouts.get(layout)
    }

    /// The resolved properties of a style, with its whole inheritance chain and
    /// its family's default applied.
    ///
    /// A name that is not in the document resolves to the family's default,
    /// which is what an application does with a dangling style reference: the
    /// paragraph is shown rather than refused.
    pub fn resolve(&self, family: &Family, name: &str) -> Rc<Properties> {
        let key = (family.clone(), name.to_owned());
        if let Some(cached) = self.cache.borrow().get(&key) {
            return Rc::clone(cached);
        }

        let mut properties = Properties::default();
        if let Some(default) = self.defaults.get(family) {
            properties.apply(default, &self.font_faces);
        }
        // Root first, so that the style asked for is applied last and wins.
        for style in self.chain(family, name).into_iter().rev() {
            properties.apply(&style.element, &self.font_faces);
        }

        let properties = Rc::new(properties);
        self.cache.borrow_mut().insert(key, Rc::clone(&properties));
        properties
    }

    /// A style's properties with another's laid over them, as a conditional
    /// format applies a style to a cell: what the applied style and those of
    /// its ancestors the first does not share say, over the first.
    pub fn resolve_over(&self, family: &Family, name: &str, over: &str) -> Rc<Properties> {
        let key = (family.clone(), format!("{name}\u{0}{over}"));
        if let Some(cached) = self.cache.borrow().get(&key) {
            return Rc::clone(cached);
        }
        let mut properties = (*self.resolve(family, name)).clone();
        let shared: Vec<String> = self
            .chain(family, name)
            .iter()
            .map(|style| style.name.clone())
            .collect();
        for style in self.chain(family, over).into_iter().rev() {
            if !shared.contains(&style.name) {
                properties.apply(&style.element, &self.font_faces);
            }
        }
        let properties = Rc::new(properties);
        self.cache.borrow_mut().insert(key, Rc::clone(&properties));
        properties
    }

    /// The style and its ancestors, nearest first.
    ///
    /// A cycle in the chain — which no writer produces and a hand-edited file
    /// can — stops at the style it returns to rather than hanging.
    fn chain(&self, family: &Family, name: &str) -> Vec<&Style> {
        let mut chain: Vec<&Style> = Vec::new();
        let mut next: Option<&str> = Some(name);
        while let Some(current) = next {
            if chain.iter().any(|s| s.name == current) {
                break;
            }
            let Some(style) = self.style(family, current) else {
                break;
            };
            next = style.parent.as_deref();
            chain.push(style);
        }
        chain
    }

    /// Whether a style is another, or is based on it.
    pub fn is_based_on(&self, family: &Family, name: &str, ancestor: &str) -> bool {
        self.chain(family, name)
            .iter()
            .any(|style| style.name == ancestor)
    }

    /// The family the properties of a cell's text come from: a cell style's
    /// `style:parent-style-name` chain carries the paragraph and text
    /// properties, so a cell resolves in one call.
    pub fn font_family(&self, declared: &str) -> String {
        self.font_faces
            .get(declared)
            .cloned()
            .unwrap_or_else(|| declared.to_owned())
    }
}

fn gradient(element: &Element) -> Gradient {
    let color = |local: &str, fallback: Color| {
        let color = element
            .attr(&Ns::Draw, local)
            .and_then(Color::parse)
            .unwrap_or(fallback);
        let intensity = element
            .attr(&Ns::Draw, &local.replace("color", "intensity"))
            .and_then(Percent::parse)
            .map_or(1.0, Percent::fraction)
            .clamp(0.0, 1.0);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let dim = |channel: u8| (f32::from(channel) * intensity).round() as u8;
        Color {
            r: dim(color.r),
            g: dim(color.g),
            b: dim(color.b),
        }
    };
    let proportion = |local: &str| {
        element
            .attr(&Ns::Draw, local)
            .and_then(Percent::parse)
            .map_or(0.0, Percent::fraction)
    };
    Gradient {
        style: match element.attr(&Ns::Draw, "style") {
            Some("axial") => GradientStyle::Axial,
            Some("radial") => GradientStyle::Radial,
            Some("ellipsoid") => GradientStyle::Ellipsoidal,
            Some("square") => GradientStyle::Square,
            Some("rectangular") => GradientStyle::Rectangular,
            _ => GradientStyle::Linear,
        },
        start: color("start-color", Color { r: 0, g: 0, b: 0 }),
        end: color(
            "end-color",
            Color {
                r: 0xff,
                g: 0xff,
                b: 0xff,
            },
        ),
        // Written as `270deg`, and occasionally as a bare tenth of a degree by
        // producers older than the unit.
        angle: element.attr(&Ns::Draw, "angle").map_or(0.0, parse_angle),
        border: proportion("border"),
        center: (proportion("cx"), proportion("cy")),
    }
}

/// An ODF angle in degrees.
///
/// `270deg` is the spelling ODF 1.2 introduced. Before it the attribute was a
/// plain number in tenths of a degree, which some producers still write, so a
/// value with no unit is read that way.
fn parse_angle(text: &str) -> f32 {
    let text = text.trim();
    match text.strip_suffix("deg") {
        Some(degrees) => degrees.trim().parse().unwrap_or(0.0),
        None => text.parse::<f32>().unwrap_or(0.0) / 10.0,
    }
}

fn page_layout(element: &Element) -> PageLayout {
    let mut layout = PageLayout::default();
    if let Some(properties) = element.child(&Ns::Style, "page-layout-properties") {
        if let Some(width) = properties
            .attr(&Ns::Fo, "page-width")
            .and_then(Length::parse)
        {
            layout.width = width;
        }
        if let Some(height) = properties
            .attr(&Ns::Fo, "page-height")
            .and_then(Length::parse)
        {
            layout.height = height;
        }
        let mut margin = Edges::default();
        read_edges(properties, "margin", &mut margin, Length::parse);
        // An edge the layout does not name keeps the default rather than
        // becoming nothing, because a page layout that sets only its top margin
        // is not asking for the other three to be zero.
        layout.margin.left = margin.left.or(layout.margin.left);
        layout.margin.right = margin.right.or(layout.margin.right);
        layout.margin.top = margin.top.or(layout.margin.top);
        layout.margin.bottom = margin.bottom.or(layout.margin.bottom);

        let count = |local: &str| {
            properties
                .attr(&Ns::Style, local)
                .or_else(|| properties.attr(&Ns::Loext, local))
                .and_then(|n| n.trim().parse::<u32>().ok())
                .filter(|n| *n > 0)
        };
        let (across, down) = (count("scale-to-X"), count("scale-to-Y"));
        if across.is_some() || down.is_some() {
            layout.fit = Fit::Within { across, down };
        } else if let Some(pages) = count("scale-to-pages") {
            layout.fit = Fit::Pages(pages);
        } else if let Some(share) = properties
            .attr(&Ns::Style, "scale-to")
            .and_then(|percent| percent.trim().strip_suffix('%')?.trim().parse::<f32>().ok())
            .filter(|percent| *percent > 0.0)
        {
            layout.fit = Fit::Scale(share / 100.0);
        }
        layout.down_first = properties.attr(&Ns::Style, "print-page-order") != Some("ltr");
    }
    let band = |style: &str, spacing: &str| {
        let properties = element
            .child(&Ns::Style, style)?
            .child(&Ns::Style, "header-footer-properties")?;
        let length = |local: &str| {
            properties
                .attr(&Ns::Fo, local)
                .and_then(Length::parse)
                .map_or(0.0, Length::points)
        };
        Some(Band {
            min_height: Length(length("min-height").max(length("height"))),
            spacing: Length(length(spacing)),
        })
    };
    layout.header = band("header-style", "margin-bottom");
    layout.footer = band("footer-style", "margin-top");
    layout
}

/// Read ODF's edge shorthand: `fo:margin` sets all four, and
/// `fo:margin-left` and its siblings override one each.
fn read_edges<T: Copy>(
    properties: &Element,
    base: &str,
    into: &mut Edges<T>,
    parse: impl Fn(&str) -> Option<T>,
) {
    if let Some(all) = properties.attr(&Ns::Fo, base).and_then(&parse) {
        *into = Edges {
            left: Some(all),
            right: Some(all),
            top: Some(all),
            bottom: Some(all),
        };
    }
    if let Some(v) = properties
        .attr(&Ns::Fo, &format!("{base}-left"))
        .and_then(&parse)
    {
        into.left = Some(v);
    }
    if let Some(v) = properties
        .attr(&Ns::Fo, &format!("{base}-right"))
        .and_then(&parse)
    {
        into.right = Some(v);
    }
    if let Some(v) = properties
        .attr(&Ns::Fo, &format!("{base}-top"))
        .and_then(&parse)
    {
        into.top = Some(v);
    }
    if let Some(v) = properties
        .attr(&Ns::Fo, &format!("{base}-bottom"))
        .and_then(&parse)
    {
        into.bottom = Some(v);
    }
}

impl Properties {
    /// A paragraph's properties over those of the shape it is drawn in: a
    /// slide's text takes its face, its size and its alignment from its
    /// frame's style where the paragraph does not say.
    #[must_use]
    pub fn in_shape(&self, shape: &Self) -> Self {
        Self {
            text: self.text.over(&shape.text),
            paragraph: ParagraphProperties {
                align: self.paragraph.align.or(shape.paragraph.align),
                ..self.paragraph.clone()
            },
            ..self.clone()
        }
    }

    /// Apply one style's property elements over what is already here.
    ///
    /// Only a property the element states is changed; everything else keeps the
    /// value it inherited, which is what makes walking a chain root first give
    /// the right answer.
    fn apply(&mut self, style: &Element, font_faces: &HashMap<String, String>) {
        for properties in style.elements() {
            if properties.is(&Ns::Style, "text-properties") {
                self.text.apply(properties, font_faces);
            } else if properties.is(&Ns::Style, "paragraph-properties") {
                self.paragraph.apply(properties);
            } else if properties.is(&Ns::Style, "table-cell-properties") {
                self.cell.apply(properties);
            } else if properties.is(&Ns::Style, "graphic-properties")
                || properties.is(&Ns::Style, "drawing-page-properties")
            {
                self.graphic.apply(properties);
                // Two of a slide's own switches over what its master gives it.
                // They live on the same element as the fill and are read here so
                // that they inherit through the style chain like everything else.
                if let Some(visible) = properties
                    .attr(&Ns::Presentation, "background-visible")
                    .and_then(crate::value::boolean)
                {
                    self.background_visible = Some(visible);
                }
                if let Some(visible) = properties
                    .attr(&Ns::Presentation, "background-objects-visible")
                    .and_then(crate::value::boolean)
                {
                    self.background_objects_visible = Some(visible);
                }
                for (local, switch) in [
                    ("display-footer", &mut self.display_footer),
                    ("display-date-time", &mut self.display_date_time),
                    ("display-page-number", &mut self.display_page_number),
                ] {
                    if let Some(shown) = properties
                        .attr(&Ns::Presentation, local)
                        .and_then(crate::value::boolean)
                    {
                        *switch = Some(shown);
                    }
                }
                if let Some(visibility) = properties.attr(&Ns::Presentation, "visibility") {
                    self.hidden = Some(visibility == "hidden");
                }
            } else if properties.is(&Ns::Style, "table-column-properties") {
                if let Some(width) = properties
                    .attr(&Ns::Style, "column-width")
                    .and_then(Length::parse)
                {
                    self.column_width = Some(width);
                }
            } else if properties.is(&Ns::Style, "table-row-properties")
                && let Some(height) = properties
                    .attr(&Ns::Style, "row-height")
                    .and_then(Length::parse)
            {
                self.row_height = Some(height);
            }
        }
    }
}

impl TextProperties {
    fn apply(&mut self, p: &Element, font_faces: &HashMap<String, String>) {
        // `style:font-name` points at a font face declaration and `fo:font-family`
        // names a family directly. A style may carry both, and the declaration is
        // the more specific of the two.
        if let Some(name) = p.attr(&Ns::Fo, "font-family") {
            self.font_family = Some(name.trim_matches('\'').to_owned());
        }
        if let Some(name) = p.attr(&Ns::Style, "font-name") {
            self.font_family = Some(
                font_faces
                    .get(name)
                    .cloned()
                    .unwrap_or_else(|| name.to_owned()),
            );
        }
        if let Some(size) = p.attr(&Ns::Fo, "font-size").and_then(Measure::parse) {
            self.size = Some(size);
        }
        if let Some(weight) = p.attr(&Ns::Fo, "font-weight") {
            // A numeric weight is the CSS scale, where 600 and above reads as
            // bold to anything that has two faces to choose between.
            self.bold = Some(match weight {
                "normal" => false,
                "bold" => true,
                other => other.parse::<u32>().is_ok_and(|n| n >= 600),
            });
        }
        if let Some(style) = p.attr(&Ns::Fo, "font-style") {
            self.italic = Some(style != "normal");
        }
        if let Some(line) = p.attr(&Ns::Style, "text-underline-style") {
            self.underline = Some(line != "none");
        }
        if let Some(line) = p.attr(&Ns::Style, "text-line-through-style") {
            self.strike = Some(line != "none");
        }
        if let Some(color) = p.attr(&Ns::Fo, "color") {
            self.color = Color::parse(color);
            self.automatic_color = Some(false);
        }
        if p.attr(&Ns::Style, "use-window-font-color") == Some("true") {
            self.color = None;
            self.automatic_color = Some(true);
        }
        if let Some(color) = p.attr(&Ns::Fo, "background-color") {
            self.background = Color::parse(color);
            self.transparent = Some(color == "transparent");
        }
        if let Some(position) = p.attr(&Ns::Style, "text-position") {
            self.position = Some(Position::parse(position));
        }
        if let Some(transform) = p.attr(&Ns::Fo, "text-transform") {
            self.uppercase = Some(transform == "uppercase");
        }
        if let Some(variant) = p.attr(&Ns::Fo, "font-variant") {
            self.small_caps = Some(variant == "small-caps");
        }
        if let Some(language) = p.attr(&Ns::Fo, "language") {
            self.language = Some(match p.attr(&Ns::Fo, "country") {
                Some(country) if country != "none" => format!("{language}-{country}"),
                _ => language.to_owned(),
            });
        }
        if let Some(display) = p.attr(&Ns::Text, "display") {
            self.hidden = Some(display == "none");
        }
    }
}

impl ParagraphProperties {
    fn apply(&mut self, p: &Element) {
        if let Some(align) = p.attr(&Ns::Fo, "text-align") {
            self.align = match align {
                // `LibreOffice` aligns `start` to the left margin in a
                // paragraph that reads right to left too, and writes `left`
                // back as `start`, so the two are the same thing.
                "start" | "left" => Some(TextAlign::Start),
                "end" | "right" => Some(TextAlign::End),
                "center" => Some(TextAlign::Center),
                "justify" => Some(TextAlign::Justify),
                _ => self.align,
            };
        }
        match p.attr(&Ns::Style, "writing-mode") {
            Some("rl-tb" | "rl" | "tb-rl") => self.right_to_left = Some(true),
            Some("lr-tb" | "lr" | "tb-lr") => self.right_to_left = Some(false),
            _ => {}
        }
        read_edges(p, "margin", &mut self.margin, Length::parse);
        read_edges(p, "padding", &mut self.padding, Length::parse);
        read_edges(p, "border", &mut self.border, Border::parse);
        if let Some(indent) = p.attr(&Ns::Fo, "text-indent").and_then(Length::parse) {
            self.text_indent = Some(indent);
        }
        if p.attr(&Ns::Style, "line-height-at-least").is_some()
            || p.attr(&Ns::Style, "line-spacing").is_some()
        {
            self.line_height = None;
            self.other_line_height = Some(true);
        }
        if let Some(height) = p.attr(&Ns::Fo, "line-height") {
            self.other_line_height = Some(false);
            self.line_height = Measure::parse(height);
        }
        if let Some(color) = p.attr(&Ns::Fo, "background-color") {
            self.background = Color::parse(color);
        }
        if let Some(before) = p.attr(&Ns::Fo, "break-before") {
            self.break_before = Some(parse_break(before));
        }
        if let Some(after) = p.attr(&Ns::Fo, "break-after") {
            self.break_after = Some(parse_break(after));
        }
        if let Some(distance) = p
            .attr(&Ns::Style, "tab-stop-distance")
            .and_then(Length::parse)
        {
            self.tab_distance = Some(distance);
        }
        if let Some(stops) = p.child(&Ns::Style, "tab-stops") {
            let mut read: Vec<TabStop> = stops
                .elements()
                .filter(|stop| stop.is(&Ns::Style, "tab-stop"))
                .filter_map(|stop| {
                    let position = stop.attr(&Ns::Style, "position").and_then(Length::parse)?;
                    let kind = match stop.attr(&Ns::Style, "type") {
                        Some("right") => TabKind::Right,
                        Some("center") => TabKind::Center,
                        Some("char") => TabKind::Char(
                            stop.attr(&Ns::Style, "char")
                                .and_then(|c| c.chars().next())
                                .unwrap_or('.'),
                        ),
                        _ => TabKind::Left,
                    };
                    let leader = stop
                        .attr(&Ns::Style, "leader-text")
                        .and_then(|text| text.chars().next())
                        .or_else(|| match stop.attr(&Ns::Style, "leader-style") {
                            Some("dotted") => Some('.'),
                            Some("solid") => Some('_'),
                            Some("dash" | "long-dash") => Some('-'),
                            _ => None,
                        })
                        .filter(|c| !c.is_whitespace());
                    Some(TabStop {
                        position,
                        kind,
                        leader,
                    })
                })
                .collect();
            read.sort_by(|a, b| a.position.points().total_cmp(&b.position.points()));
            self.tab_stops = Some(read);
        }
    }
}

fn parse_break(text: &str) -> Break {
    match text {
        "page" => Break::Page,
        "column" => Break::Column,
        _ => Break::Auto,
    }
}

impl CellProperties {
    fn apply(&mut self, p: &Element) {
        if let Some(color) = p.attr(&Ns::Fo, "background-color") {
            self.background = Color::parse(color);
        }
        if let Some(align) = p.attr(&Ns::Style, "vertical-align") {
            self.vertical_align = match align {
                "top" => Some(VerticalAlign::Top),
                "middle" => Some(VerticalAlign::Middle),
                // `bottom`, and `automatic`, which is the fourth value ODF
                // defines and means bottom for a cell: it is what a spreadsheet
                // shows for a cell nobody has set.
                _ => Some(VerticalAlign::Bottom),
            };
        }
        read_edges(p, "border", &mut self.border, Border::parse);
        read_edges(p, "padding", &mut self.padding, Length::parse);
        if let Some(wrap) = p.attr(&Ns::Fo, "wrap-option") {
            self.wrap = Some(wrap == "wrap");
        }
    }
}

impl GraphicProperties {
    fn apply(&mut self, p: &Element) {
        // Each of these is its own property and each inherits on its own. A
        // style that changes only the shade of an already-solid shape writes the
        // colour and nothing else; one that turns the fill off writes the kind
        // and nothing else.
        if let Some(kind) = p.attr(&Ns::Draw, "fill") {
            self.kind = Some(match kind {
                "solid" => FillKind::Solid,
                "gradient" => FillKind::Gradient,
                "bitmap" => FillKind::Bitmap,
                "hatch" => FillKind::Hatch,
                _ => FillKind::None,
            });
        }
        if let Some(color) = p.attr(&Ns::Draw, "fill-color").and_then(Color::parse) {
            self.color = Some(color);
        }
        if let Some(name) = p.attr(&Ns::Draw, "fill-gradient-name") {
            self.gradient = Some(name.to_owned());
        }
        if let Some(name) = p.attr(&Ns::Draw, "fill-image-name") {
            self.image = Some(name.to_owned());
        }
        self.picture.apply(p);
        self.shadow.apply(p);

        match p.attr(&Ns::Draw, "stroke") {
            Some("none") => self.stroke = None,
            _ => {
                if let Some(color) = p.attr(&Ns::Svg, "stroke-color").and_then(Color::parse) {
                    self.stroke = Some(color);
                }
            }
        }
        if let Some(width) = p.attr(&Ns::Svg, "stroke-width").and_then(Length::parse) {
            self.stroke_width = Some(width);
        }
        if let Some(opacity) = p.attr(&Ns::Draw, "opacity").and_then(Percent::parse) {
            self.opacity = Some(opacity.fraction().clamp(0.0, 1.0));
        }
        let length = |local: &str| p.attr(&Ns::Draw, local).and_then(Length::parse);
        if let Some(distance) = length("line-distance") {
            self.line_distance = Some(distance);
        }
        if let Some(overhang) = length("guide-overhang") {
            self.guide_overhang = Some(overhang);
        }
        if let Some(distance) = length("guide-distance") {
            self.guide_distance = Some(distance);
        }
        if let Some(placing) = p.attr(&Ns::Draw, "placing") {
            self.placed_below = Some(placing == "below");
        }
        for (end, slot) in [
            ("marker-start", &mut self.marker_start),
            ("marker-end", &mut self.marker_end),
        ] {
            if let Some(name) = p.attr(&Ns::Draw, end) {
                let width = length(&format!("{end}-width"));
                *slot = (!name.is_empty()).then(|| (name.to_owned(), width));
            }
        }
        // `justify` spreads the lines to fill the height, which needs a line
        // box this renderer does not build; it reads as the top, which is where
        // the first line goes either way.
        if let Some(anchor) = p.attr(&Ns::Draw, "textarea-vertical-align") {
            self.text_anchor = Some(match anchor {
                "middle" => Anchor::Middle,
                "bottom" => Anchor::Bottom,
                _ => Anchor::Top,
            });
        }
        if let Some(decorative) = p
            .attr(&Ns::Loext, "decorative")
            .and_then(crate::value::boolean)
        {
            self.decorative = Some(decorative);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_text_position_states_its_offset_and_size_or_takes_the_usual_ones() {
        let read = |value| {
            let Position { rise, scale } = Position::parse(value);
            (rise, scale)
        };
        assert_eq!(read("33% 80%"), (0.33, 0.8));
        assert_eq!(read("-8% 80%"), (-0.08, 0.8));
        assert_eq!(read("super"), (0.33, 0.58));
        assert_eq!(read("sub 70%"), (-0.08, 0.7));
        assert_eq!(read("20%"), (0.2, 0.58));
        assert_eq!(read("0% 100%"), (0.0, 1.0));
        assert_eq!(read("sideways"), (0.0, 1.0));
    }

    #[test]
    fn small_caps_draw_lowercase_letters_as_smaller_capitals_and_keep_the_length() {
        let small = TextProperties {
            small_caps: Some(true),
            ..TextProperties::default()
        };
        assert_eq!(
            small.cased("Hello, Straße 9"),
            [
                ("H".to_owned(), false),
                ("ELLO".to_owned(), true),
                (", S".to_owned(), false),
                ("TRAẞE".to_owned(), true),
                (" 9".to_owned(), false),
            ]
        );
        let upper = TextProperties {
            uppercase: Some(true),
            small_caps: Some(true),
            ..TextProperties::default()
        };
        assert_eq!(upper.cased("Straße"), [("STRAẞE".to_owned(), false)]);
        assert_eq!(
            TextProperties::default().cased("Plain"),
            [("Plain".to_owned(), false)]
        );
    }
}
