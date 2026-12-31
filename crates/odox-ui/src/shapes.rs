//! Drawing ODF's shapes: what a slide is made of, and what a text document or a
//! spreadsheet can carry in a frame.
//!
//! A shape gives its own position and size in the coordinate space of the page
//! it is on, so nothing here lays anything out. What it does is map that space
//! onto a rectangle on screen, resolve the style the shape names, and paint the
//! fill, the outline and the text in that order.
//!
//! **What is drawn is what a fixture proves.** ODF's shape vocabulary is far
//! larger than this: `draw:custom-shape` alone carries a small vector language
//! in `draw:enhanced-geometry`, with formulas and named equations. A shape this
//! cannot draw is left undrawn rather than approximated into something the
//! document does not say, and [`Canvas::shape`] names the ones that are.
//
// Author: David M. Anderson
// Built with AI assistance (Claude, Anthropic)

use eframe::egui::{
    Color32, Mesh, Pos2, Rect, Sense, Shape, Stroke, Ui, UiBuilder, Vec2,
    epaint::{ClippedShape, Primitive, Vertex},
    layers::ShapeIdx,
    pos2, vec2,
};
use odox_core::dimension::{Dimension, MARKER_WIDTH};
use odox_core::draw::Geometry;

use odox_core::{
    Anchor, Document, Element, Family, Fill, Gradient, GradientStyle, Length, Ns, Offset,
    Properties, Tiling, Transform,
};

use crate::find::Highlights;
use crate::flow::{Flow, Pictures, Turned};
use crate::flow_model::PageEditor;
use crate::format::{self, DEFAULT_SIZE, Palette};
use crate::i18n::t;

/// A page, and where on screen it is being drawn.
pub struct Canvas<'a> {
    /// The document, for its styles and its pictures.
    pub document: &'a Document,
    /// Pictures decoded so far.
    pub pictures: &'a mut Pictures,
    /// The rectangle the page occupies on screen.
    pub page: Rect,
    /// Screen points per ODF point.
    pub scale: f32,
    /// The colours to draw in where the document names none.
    pub palette: Palette,
    /// The page editor, in edit mode: the slide's own labels are typed into
    /// through it, each paragraph named by its path from the page, which is
    /// the shape's index among the page's children and then the way down.
    pub page_editor: Option<&'a mut PageEditor>,
    /// The matches of a search, drawn in the slide's own labels.
    pub find: Option<Highlights<'a>>,
    /// A place in the document that a link in a label just followed, for the
    /// view to go to.
    pub followed: Option<String>,
    /// The index among the page's children of the shape being drawn, where it
    /// is one of the slide's own; a master page's decoration has none and
    /// nothing in it is edited.
    at: Option<usize>,
    /// The shadow being drawn, while a shape's is: how far it lies from the
    /// shape on screen, and the properties it is drawn with.
    casting: Option<(Vec2, std::rc::Rc<Properties>)>,
    /// Whether formatting marks are drawn over the shapes' text.
    pub marks: bool,
    /// In a slideshow, the slide's builds and how many clicks of them have
    /// been taken: what they have not shown is not drawn.
    pub build: Option<(&'a odox_core::doc::Steps, usize)>,
    /// The paragraphs of the shape being drawn that its build has not shown.
    veiled: Vec<usize>,
    /// A misspelled word in a label and what the spell check's menu puts in
    /// its place, for the view to do.
    pub corrected: Option<(Vec<usize>, std::ops::Range<usize>, String)>,
}

/// What is drawn inside a shape: its text, or the frame of a picture, and the
/// shape's style, which its paragraphs are laid over.
struct Label {
    content: Element,
    style: std::rc::Rc<Properties>,
    picture: bool,
}

/// Where a shape's own box lands on the screen.
///
/// A shape is drawn in a box of its own, and this is the map from that box onto
/// the window. Ordinarily it is a corner and a size and the box's edges stay
/// along the page's, but a shape placed by `draw:transform` is turned or leaned
/// as well, so the map is the general one: a corner and the two vectors along
/// the edges that meet there.
#[derive(Clone, Copy)]
struct Placement {
    /// Where the box's top left corner lands.
    origin: Pos2,
    /// From that corner to the top right one.
    x: Vec2,
    /// From that corner to the bottom left one.
    y: Vec2,
}

impl Placement {
    /// A point of the box, in the fractions of it across and down.
    fn across(self, u: f32, v: f32) -> Pos2 {
        self.origin + self.x * u + self.y * v
    }

    /// The fractions across and down the box that a point on screen is at,
    /// which [`Self::across`] turns back into the point; none for a box with
    /// no area.
    fn fractions(self, point: Pos2) -> Option<(f32, f32)> {
        let det = self.x.x.mul_add(self.y.y, -(self.x.y * self.y.x));
        if det.abs() < f32::EPSILON {
            return None;
        }
        let d = point - self.origin;
        let u = d.x.mul_add(self.y.y, -(d.y * self.y.x)) / det;
        let v = self.x.x.mul_add(d.y, -(self.x.y * d.x)) / det;
        Some((u, v))
    }

    /// The four corners, going round.
    fn corners(self) -> [Pos2; 4] {
        [
            self.across(0.0, 0.0),
            self.across(1.0, 0.0),
            self.across(1.0, 1.0),
            self.across(0.0, 1.0),
        ]
    }

    /// The smallest upright rectangle the shape fits inside, which is what a
    /// gradient runs across and where a label is laid out.
    fn bounds(self) -> Rect {
        Rect::from_points(&self.corners())
    }

    /// Whether the box is still square to the page, which is the case a
    /// rectangle can stand in for.
    fn is_upright(self) -> bool {
        self.x.y.abs() < 0.01 && self.y.x.abs() < 0.01 && self.x.x >= 0.0 && self.y.y >= 0.0
    }
}

/// Whether a shape has an area, which is a property of the kind of shape it is
/// rather than of the style it names.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Filled {
    Yes,
    No,
}

impl<'a> Canvas<'a> {
    /// A canvas over a page, drawing nothing editable until told otherwise.
    pub fn new(
        document: &'a Document,
        pictures: &'a mut Pictures,
        page: Rect,
        scale: f32,
        palette: Palette,
    ) -> Self {
        Self {
            document,
            pictures,
            page,
            scale,
            palette,
            page_editor: None,
            find: None,
            followed: None,
            at: None,
            casting: None,
            marks: false,
            build: None,
            veiled: Vec::new(),
            corrected: None,
        }
    }

    /// One of the slide's own shapes, by its index among the page's children,
    /// which is what a label inside it is edited under.
    pub fn slide_shape(&mut self, ui: &mut Ui, index: usize, shape: &Element) {
        if let Some((steps, step)) = self.build {
            if !steps.visible(step, odox_core::doc::Target::Shape(index)) {
                return;
            }
            self.veiled = steps.veiled(step, index);
        }
        self.at = Some(index);
        self.shape(ui, shape);
        self.at = None;
        self.veiled.clear();
    }
}

impl Canvas<'_> {
    /// Fill the page, and take the ink for the text on it from what it is
    /// filled with.
    pub fn background(&mut self, ui: &Ui, fill: &Fill) {
        if let Some(ground) = self.flat(fill, None) {
            self.palette = self.palette.on(ground);
        }
        let page = self.page;
        self.fill(
            ui,
            page,
            fill,
            None,
            &[
                page.left_top(),
                page.right_top(),
                page.right_bottom(),
                page.left_bottom(),
            ],
        );
    }

    /// One shape, at the place on the page the document puts it.
    ///
    /// Drawn: `draw:rect`, `draw:ellipse`, `draw:circle`, `draw:polygon`,
    /// `draw:polyline`, `draw:line`, `draw:custom-shape` and `draw:path` — the
    /// last two have their outlines worked out by [`Geometry`], from ODF's own
    /// command language and from SVG's respectively — a `draw:frame` holding a
    /// picture or a text box, `draw:connector`, whose route between the two
    /// shapes it joins the producer has already worked out, `draw:measure`, a
    /// dimension line, and `draw:g`, which is a group and is descended into.
    pub fn shape(&mut self, ui: &mut Ui, shape: &Element) {
        if shape.is(&Ns::Draw, "g") {
            for child in shape.elements() {
                self.shape(ui, child);
            }
            return;
        }

        let properties = self.after_shadow(ui, shape);
        let outline = self.stroke(&properties);

        // A line is the one shape positioned by its two ends rather than by a
        // corner and a size.
        if shape.is(&Ns::Draw, "line") {
            let ends = [self.point(shape, "x1", "y1"), self.point(shape, "x2", "y2")];
            if let ([Some(from), Some(to)], Some(stroke)) = ([ends[0], ends[1]], outline) {
                self.painter(ui)
                    .add(Shape::line_segment([from, to], stroke));
            }
            return;
        }

        if shape.is(&Ns::Draw, "connector") {
            self.connector(ui, shape, &properties, outline);
            return;
        }

        if shape.is(&Ns::Draw, "measure") {
            if self.casting.is_some() {
                return;
            }
            self.measure(ui, shape, &properties, outline);
            return;
        }

        let Some(place) = self.placement(shape) else {
            return;
        };
        let rect = place.bounds();

        if shape.is(&Ns::Draw, "polygon") || shape.is(&Ns::Draw, "polyline") {
            let points = points(shape, place);
            if points.len() >= 2 {
                if shape.is(&Ns::Draw, "polygon") {
                    self.fill(
                        ui,
                        rect,
                        &properties.graphic.fill(),
                        properties.graphic.opacity,
                        &points,
                    );
                    if let Some(stroke) = outline {
                        let filled = properties.graphic.fill() != Fill::None;
                        self.closed_outline(ui, points, stroke, filled);
                    }
                } else if let Some(stroke) = outline {
                    self.painter(ui).add(Shape::line(points, stroke));
                }
            }
            return;
        }

        if shape.is(&Ns::Draw, "ellipse") || shape.is(&Ns::Draw, "circle") {
            self.ellipse(ui, place, &properties, outline);
            self.text(ui, shape, place);
            return;
        }

        if shape.is(&Ns::Draw, "path") {
            // A different notation for the same thing: SVG path data rather than
            // ODF's own commands, and the same polylines out of it.
            if let Some(geometry) = Geometry::read_path(shape) {
                self.geometry(ui, &geometry, place, &properties, outline, Filled::Yes);
            }
            self.text(ui, shape, place);
            return;
        }

        if shape.is(&Ns::Draw, "custom-shape") {
            // The outline is a path in a space of the shape's own, and the
            // formulas in it have to be evaluated before there are any points.
            if let Some(geometry) = shape
                .child(&Ns::Draw, "enhanced-geometry")
                .and_then(Geometry::read)
            {
                self.geometry(ui, &geometry, place, &properties, outline, Filled::Yes);
            }
            self.text(ui, shape, place);
            return;
        }

        if !shape.is(&Ns::Draw, "rect") && !shape.is(&Ns::Draw, "frame") {
            return;
        }

        let corners = place.corners();
        self.fill(
            ui,
            rect,
            &properties.graphic.fill(),
            properties.graphic.opacity,
            &corners,
        );
        if let Some(stroke) = outline {
            let filled = properties.graphic.fill() != Fill::None;
            self.closed_outline(ui, corners.to_vec(), stroke, filled);
        }
        self.text(ui, shape, place);
    }

    /// The properties a shape is drawn with, once its shadow, where its style
    /// casts one, has been drawn under it; or the shadow's own, while it is.
    fn after_shadow(&mut self, ui: &mut Ui, shape: &Element) -> std::rc::Rc<Properties> {
        if let Some((_, shadowed)) = &self.casting {
            return shadowed.clone();
        }
        let properties = self.style_of(shape);
        if let Some((cast, shadow)) = properties
            .graphic
            .cast_shadow(odox_core::edit::is_figure(shape))
        {
            let offset = vec2(shadow.offset.0.points(), shadow.offset.1.points()) * self.scale;
            let mut shadowed = (*properties).clone();
            shadowed.graphic = cast;
            self.casting = Some((offset, std::rc::Rc::new(shadowed)));
            self.shape(ui, shape);
            self.casting = None;
        }
        properties
    }

    /// An ellipse, however its box is placed.
    fn ellipse(
        &mut self,
        ui: &Ui,
        place: Placement,
        properties: &Properties,
        outline: Option<Stroke>,
    ) {
        let rect = place.bounds();
        let fill = properties.graphic.fill();
        let meshed = matches!(fill, Fill::Image(_) | Fill::Tiled(..) | Fill::Gradient(_));
        let filled_shadow = self.casting.is_some() && fill != Fill::None;
        if place.is_upright() && !meshed && !filled_shadow {
            let (centre, radius) = (rect.center(), rect.size() / 2.0);
            if let Some(colour) = self.flat(&fill, properties.graphic.opacity) {
                self.painter(ui)
                    .add(Shape::ellipse_filled(centre, radius, colour));
            }
            if let Some(stroke) = outline {
                self.painter(ui)
                    .add(Shape::ellipse_stroke(centre, radius, stroke));
            }
        } else {
            // A turned ellipse is no longer an ellipse of the window's, and a
            // picture or a gradient has no room in one, so it is drawn as the
            // polygon it is: the same curve, in the shape's own box, mapped
            // through the placement like any other.
            let points = ellipse(place);
            self.fill(ui, rect, &fill, properties.graphic.opacity, &points);
            if let Some(stroke) = outline {
                self.closed_outline(ui, points, stroke, fill != Fill::None);
            }
        }
    }

    /// Turn what has been painted since shape `first`, laid out upright in
    /// `upright`, onto the shape: each is cut into triangles as the window
    /// would cut it, and every corner of every triangle is carried to the
    /// point of the shape that is the same share across and down.
    fn turn(&self, ui: &Ui, first: usize, upright: Rect, place: Placement) {
        let ctx = ui.ctx();
        let painted: Vec<ClippedShape> = ctx.graphics_mut(|layers| {
            let list = layers.entry(ui.layer_id());
            let end = list.next_idx().0;
            let mut painted = Vec::new();
            for index in first..end {
                list.mutate_shape(ShapeIdx(index), |clipped| {
                    painted.push(clipped.clone());
                    clipped.shape = Shape::Noop;
                });
            }
            painted
        });
        let size = upright.size().max(vec2(f32::EPSILON, f32::EPSILON));
        for primitive in ctx.tessellate(painted, ctx.pixels_per_point()) {
            let Primitive::Mesh(mut mesh) = primitive.primitive else {
                continue;
            };
            for vertex in &mut mesh.vertices {
                let along = (vertex.pos - upright.min) / size;
                vertex.pos = place.across(along.x, along.y);
            }
            self.painter(ui).add(Shape::mesh(mesh));
        }
    }

    /// The shape a turned label is drawn on, taking the pointer for it.
    ///
    /// egui finds what is under the pointer by upright rectangles, so the
    /// shape senses clicks over the rectangle around it while the pointer is
    /// inside the shape itself, and the pointer is turned back into `upright`,
    /// where the label is laid out, for the page editor.
    fn turned_pointer(&self, ui: &Ui, upright: Rect, place: Placement) -> Turned {
        let inside = ui
            .input(|input| input.pointer.interact_pos())
            .and_then(|at| place.fractions(at))
            .filter(|&(u, v)| (0.0..=1.0).contains(&u) && (0.0..=1.0).contains(&v));
        let sense = if self.page_editor.is_some() && inside.is_some() {
            Sense::click()
        } else {
            Sense::hover()
        };
        let id = ui.scope_id().with(("turned label", self.at));
        Turned {
            response: ui.interact(place.bounds(), id, sense),
            pointer: inside.map(|(u, v)| upright.min + vec2(u, v) * upright.size()),
        }
    }

    /// A dimension line: its guides, the line and the markers at its ends in
    /// the outline's colour, and its label along it.
    fn measure(&self, ui: &Ui, shape: &Element, properties: &Properties, outline: Option<Stroke>) {
        let at = |local: &str| {
            shape
                .attr(&Ns::Svg, local)
                .and_then(Length::parse)
                .map(Length::points)
        };
        let (Some(x1), Some(y1), Some(x2), Some(y2)) = (at("x1"), at("y1"), at("x2"), at("y2"))
        else {
            return;
        };
        let Some(dimension) = Dimension::new((x1, y1), (x2, y2), &properties.graphic) else {
            return;
        };
        let (page, scale) = (self.page, self.scale);
        let screen = |(x, y): (f32, f32)| pos2(page.left() + x * scale, page.top() + y * scale);
        let painter = self.painter(ui);
        if let Some(stroke) = outline {
            for [from, to] in dimension.guides {
                painter.line_segment([screen(from), screen(to)], stroke);
            }
            painter.line_segment(
                [screen(dimension.line[0]), screen(dimension.line[1])],
                stroke,
            );
            for (end, at_start) in [
                (&properties.graphic.marker_start, true),
                (&properties.graphic.marker_end, false),
            ] {
                let Some((name, width)) = end else { continue };
                let Some(marker) = self.document.styles.marker(name) else {
                    continue;
                };
                let width = width.map_or(MARKER_WIDTH, Length::points);
                for outline in dimension.marker(marker, at_start, width) {
                    let points: Vec<Pos2> = outline.into_iter().map(screen).collect();
                    let mut mesh = Mesh::default();
                    for point in &points {
                        mesh.colored_vertex(*point, stroke.color);
                    }
                    for [a, b, c] in triangulate(&points) {
                        mesh.add_triangle(a, b, c);
                    }
                    painter.add(Shape::mesh(mesh));
                }
            }
        }

        let label = shape.plain_text().trim().to_owned();
        if label.is_empty() {
            return;
        }
        let format = format::text_format(&properties.text, DEFAULT_SIZE, scale, self.palette);
        let color = format.color;
        let galley = ui.fonts_mut(|fonts| {
            fonts.layout_job(eframe::egui::text::LayoutJob::single_section(label, format))
        });
        let (corner, along, _) = dimension.label(galley.size().y / scale);
        let length = along.0.hypot(along.1) * scale;
        let direction = vec2(along.0, along.1) / along.0.hypot(along.1).max(f32::EPSILON);
        let start = screen(corner) + direction * ((length - galley.size().x) / 2.0);
        painter.add(
            eframe::egui::epaint::TextShape::new(start, galley, color)
                .with_angle(direction.y.atan2(direction.x)),
        );
    }

    /// A connector, and the label it may carry.
    ///
    /// It is positioned by the two ends it joins and has no corner and no size
    /// of its own. The route between them is the producer's to work out, and it
    /// writes the result as SVG path data; where it wrote none, the straight
    /// line between the ends is the whole shape.
    fn connector(
        &mut self,
        ui: &mut Ui,
        shape: &Element,
        properties: &Properties,
        outline: Option<Stroke>,
    ) {
        let (Some(from), Some(to)) = (self.point(shape, "x1", "y1"), self.point(shape, "x2", "y2"))
        else {
            return;
        };
        let rect = Rect::from_two_pos(from, to);
        match Geometry::read_path(shape) {
            // The route's coordinates are the page's and the view box beside
            // them says nothing useful, so the outline states its own space.
            Some(mut geometry) => {
                geometry.refit();
                let place = Placement {
                    origin: rect.left_top(),
                    x: vec2(rect.width(), 0.0),
                    y: vec2(0.0, rect.height()),
                };
                self.geometry(ui, &geometry, place, properties, outline, Filled::No);
            }
            None => {
                if let Some(stroke) = outline {
                    self.painter(ui)
                        .add(Shape::line_segment([from, to], stroke));
                }
            }
        }
        self.text(
            ui,
            shape,
            Placement {
                origin: rect.left_top(),
                x: vec2(rect.width(), 0.0),
                y: vec2(0.0, rect.height()),
            },
        );
    }

    /// A custom shape's outline, mapped from its own coordinate space onto the
    /// rectangle it occupies.
    ///
    /// `filled` is the shape kind's answer and not the style's. A connector's
    /// style routinely says `draw:fill="solid"` — `LibreOffice` writes it on
    /// every one — and a connector has no area for a fill to go in, so the
    /// route would be painted as a ribbon of whatever colour the style named.
    fn geometry(
        &mut self,
        ui: &Ui,
        geometry: &Geometry,
        placement: Placement,
        properties: &Properties,
        outline: Option<Stroke>,
        filled: Filled,
    ) {
        let view = geometry.view;
        let rect = placement.bounds();
        let place = |(x, y): (f32, f32)| {
            placement.across((x - view.x) / view.width, (y - view.y) / view.height)
        };
        for stroke in &geometry.paths {
            let points: Vec<Pos2> = stroke.points.iter().copied().map(place).collect();
            if points.len() < 2 {
                continue;
            }
            if stroke.fill && filled == Filled::Yes {
                self.fill(
                    ui,
                    rect,
                    &properties.graphic.fill(),
                    properties.graphic.opacity,
                    &points,
                );
            }
            if stroke.stroke
                && let Some(pen) = outline
            {
                if stroke.closed {
                    let filled = stroke.fill && filled == Filled::Yes;
                    self.closed_outline(ui, points, pen, filled);
                } else {
                    self.painter(ui).add(Shape::line(points, pen));
                }
            }
        }
    }

    /// The paragraphs a shape holds, or the picture it frames.
    fn text(&mut self, ui: &mut Ui, shape: &Element, place: Placement) {
        if self.casting.is_some() {
            return;
        }
        // A frame around a picture is handed over whole, because the renderer
        // finds a frame among a parent's children and here the shape is the
        // frame itself.
        let picture = odox_core::edit::is_figure(shape);
        if picture && !place.is_upright() {
            self.turned_picture(ui, shape, place);
            return;
        }
        let text_box = shape
            .elements_indexed()
            .find(|(_, e)| e.is(&Ns::Draw, "text-box"));
        let (content, below) = if picture {
            (shape.clone(), None)
        } else if let Some((index, box_)) = text_box {
            (box_.clone(), Some(index))
        } else if shape.child(&Ns::Text, "p").is_some()
            || shape.child(&Ns::Text, "list").is_some()
            || shape.child(&Ns::Table, "table").is_some()
        {
            // A drawing shape keeps its label as paragraphs of its own. The box
            // is a frame's way of saying the same thing, and across the
            // presentation templates it is the shapes that use it, not the
            // frames.
            (shape.clone(), None)
        } else {
            return;
        };
        let turned = !place.is_upright();
        // The way from the page to the content, for a label that is edited.
        let prefix = self.at.map(|at| match below {
            Some(index) => vec![at, index],
            None => vec![at],
        });
        let rect = if turned {
            Rect::from_min_size(place.origin, vec2(place.x.length(), place.y.length()))
        } else {
            place.bounds()
        };

        let properties = self.style_of(shape);
        let anchor = if picture {
            Anchor::Top
        } else {
            properties.graphic.text_anchor.unwrap_or(Anchor::Top)
        };
        // A label on a filled shape is read against the fill.
        let palette = self.palette;
        if let Some(ground) = self.flat(&properties.graphic.fill(), properties.graphic.opacity) {
            self.palette = palette.on(ground);
        }
        let label = Label {
            content,
            style: properties,
            picture,
        };
        let mut top = rect.top();
        if anchor != Anchor::Top {
            // Where the label goes depends on how tall it turns out to be, and
            // how tall it turns out to be depends on the fonts and the wrapping,
            // so it is laid out twice: once into a ui that draws nothing, to
            // measure, and then once for real at the offset that measurement
            // gives.
            let sized = self.lay_out(ui, &label, rect, true, prefix.as_ref(), None);
            top += (rect.height() - sized.min(rect.height())) * anchor.share();
        }
        let placed = Rect::from_min_max(pos2(rect.left(), top), rect.max);
        let first = ui
            .ctx()
            .graphics_mut(|layers| layers.entry(ui.layer_id()).next_idx());
        let pointer = turned.then(|| self.turned_pointer(ui, rect, place));
        self.lay_out(ui, &label, placed, false, prefix.as_ref(), pointer);
        if turned {
            self.turn(ui, first.0, rect, place);
            self.palette = palette;
            return;
        }
        self.hint(
            ui,
            shape,
            &label.content,
            rect,
            prefix.is_some() && !picture,
        );
        self.palette = palette;
    }

    /// What an empty placeholder on a slide being edited is for, said faintly
    /// across it, so that a new slide shows where to type.
    fn hint(&self, ui: &Ui, shape: &Element, content: &Element, rect: Rect, own: bool) {
        if !own || self.page_editor.is_none() || !content.plain_text().trim().is_empty() {
            return;
        }
        let hint = match shape.attr(&Ns::Presentation, "class") {
            Some("title") => t("Click to add a title"),
            Some("subtitle" | "outline" | "text") => t("Click to add text"),
            _ => return,
        };
        self.painter(ui).text(
            rect.center(),
            eframe::egui::Align2::CENTER_CENTER,
            hint,
            eframe::egui::FontId::proportional(18.0 * self.scale),
            self.palette.ink.gamma_multiply(0.4),
        );
    }

    /// A picture in a frame that is turned, drawn as its own four corners.
    ///
    /// The window's own image widget draws into an upright rectangle, so this
    /// builds the quadrilateral instead: the same texture, its corners at the
    /// frame's. The alternatives are tried in the order the producer wrote them,
    /// as they are for an upright frame.
    fn turned_picture(&mut self, ui: &Ui, shape: &Element, place: Placement) {
        let document = self.document;
        let Some(texture) = shape
            .elements()
            .filter(|child| child.is(&Ns::Draw, "image"))
            .find_map(|image| {
                let href = image.attr(&Ns::Xlink, "href")?;
                self.pictures
                    .get(ui.ctx(), document, href)
                    .map(eframe::egui::TextureHandle::id)
            })
        else {
            return;
        };
        let mut mesh = Mesh::with_texture(texture);
        for (corner, (u, v)) in
            place
                .corners()
                .into_iter()
                .zip([(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)])
        {
            mesh.vertices.push(Vertex {
                pos: corner,
                uv: pos2(u, v),
                color: Color32::WHITE,
            });
        }
        mesh.add_triangle(0, 1, 2);
        mesh.add_triangle(0, 2, 3);
        self.painter(ui).add(Shape::mesh(mesh));
    }

    /// Draw a shape's content into a rectangle, or measure how tall it is
    /// without drawing it, its paragraphs over the shape's own style. Returns
    /// the height it took. A label that is drawn turned says so with the
    /// pointer turned back into `rect`.
    fn lay_out(
        &mut self,
        ui: &mut Ui,
        label: &Label,
        rect: Rect,
        measuring: bool,
        prefix: Option<&Vec<usize>>,
        turned: Option<Turned>,
    ) -> f32 {
        let (page, scale, palette) = (self.page, self.scale, self.palette);
        let document = self.document;
        let pictures = &mut *self.pictures;
        // Editable where the label belongs to one of the slide's own shapes,
        // which is what a prefix says, and in the pass that draws it: the
        // measuring pass draws nothing, and the editor would take its clicks.
        let edit_mode = self.page_editor.is_some() && prefix.is_some();
        let page_editor = self
            .page_editor
            .as_deref_mut()
            .filter(|_| edit_mode && !measuring);
        let mut builder = UiBuilder::new().max_rect(rect);
        if measuring {
            builder = builder.sizing_pass().invisible();
        }
        ui.scope_builder(builder, |ui| {
            if turned.is_some() {
                // Upright, where nothing of it will be seen, so it is cut to
                // its own box and not the page's, and it answers no clicks:
                // the shapes under where it is laid out take them.
                ui.set_clip_rect(rect);
                let opacity = ui.opacity();
                ui.disable();
                ui.set_opacity(opacity);
            } else {
                ui.set_clip_rect(rect.intersect(page));
            }
            let mut flow = Flow::new(document, pictures, scale);
            flow.palette = palette;
            flow.under = Some(std::rc::Rc::clone(&label.style));
            flow.selectable = !edit_mode;
            flow.page = page_editor;
            flow.turned = turned;
            flow.marks = self.marks && !measuring;
            if !self.veiled.is_empty() {
                flow.veil(
                    odox_core::doc::paragraphs(&label.content)
                        .into_iter()
                        .enumerate()
                        .filter(|(index, _)| self.veiled.contains(index))
                        .map(|(_, paragraph)| paragraph),
                );
            }
            flow.find = self.find.clone().filter(|_| prefix.is_some() && !measuring);
            if let Some(prefix) = prefix {
                flow.start_at(prefix.clone());
            }
            if label.picture {
                flow.frame(ui, &label.content, rect.width());
            } else {
                flow.blocks(ui, &label.content, rect.width());
            }
            if flow.followed.is_some() {
                self.followed = flow.followed.take();
            }
            if flow.corrected.is_some() {
                self.corrected = flow.corrected.take();
            }
        })
        .response
        .rect
        .height()
    }

    /// The style a shape names, resolved.
    ///
    /// A shape on a slide names a `presentation` style where it is one of the
    /// slide's own frames and a `graphic` style where it is a drawing; a master
    /// page's decorations are the second kind. Both chains end in the same
    /// properties.
    fn style_of(&self, shape: &Element) -> std::rc::Rc<Properties> {
        if let Some(name) = shape.attr(&Ns::Presentation, "style-name") {
            return self.document.styles.resolve(&Family::Presentation, name);
        }
        let name = shape.attr(&Ns::Draw, "style-name").unwrap_or_default();
        self.document.styles.resolve(&Family::Graphic, name)
    }

    /// Everything is clipped to the page: a master page's decorations are
    /// routinely wider than the slide they decorate.
    fn painter(&self, ui: &Ui) -> eframe::egui::Painter {
        ui.painter()
            .with_clip_rect(self.page.intersect(ui.clip_rect()))
    }

    /// Where a shape's own box sits on screen.
    ///
    /// Ordinarily its corner and its size, which is a rectangle square to the
    /// page. A shape that is turned or leaned states `draw:transform` instead
    /// and routinely gives no corner at all, and a reader that insists on one
    /// drops the shape: it is the templates' own decoration that is placed this
    /// way. `odox_core::Transform` says how the list is read.
    fn placement(&self, shape: &Element) -> Option<Placement> {
        let at = |local: &str| shape.attr(&Ns::Svg, local).and_then(Length::parse);
        let width = at("width").map_or(0.0, Length::points);
        let height = at("height").map_or(0.0, Length::points);
        let shift = self
            .casting
            .as_ref()
            .map_or(Vec2::ZERO, |(offset, _)| *offset);
        let on_page = |x: f32, y: f32| {
            pos2(
                self.page.left() + x * self.scale,
                self.page.top() + y * self.scale,
            ) + shift
        };

        if let Some(transform) = shape
            .attr(&Ns::Draw, "transform")
            .and_then(Transform::parse)
        {
            // The box begins at the shape's corner where it has one, and at the
            // page's origin where the transform is the whole of its placement.
            let left = at("x").map_or(0.0, Length::points);
            let top = at("y").map_or(0.0, Length::points);
            let corner = |u: f32, v: f32| {
                let (x, y) = transform.apply((width.mul_add(u, left), height.mul_add(v, top)));
                on_page(x, y)
            };
            let origin = corner(0.0, 0.0);
            return Some(Placement {
                origin,
                x: corner(1.0, 0.0) - origin,
                y: corner(0.0, 1.0) - origin,
            });
        }

        Some(Placement {
            origin: on_page(at("x")?.points(), at("y")?.points()),
            x: vec2(width * self.scale, 0.0),
            y: vec2(0.0, height * self.scale),
        })
    }

    fn point(&self, shape: &Element, x: &str, y: &str) -> Option<Pos2> {
        let at = |local: &str| shape.attr(&Ns::Svg, local).and_then(Length::parse);
        let shift = self
            .casting
            .as_ref()
            .map_or(Vec2::ZERO, |(offset, _)| *offset);
        Some(
            pos2(
                self.page.left() + at(x)?.points() * self.scale,
                self.page.top() + at(y)?.points() * self.scale,
            ) + shift,
        )
    }

    fn stroke(&self, properties: &Properties) -> Option<Stroke> {
        let colour = properties.graphic.stroke?;
        let width = properties
            .graphic
            .stroke_width
            .map_or(1.0, |w| w.points() * self.scale)
            .max(1.0);
        let colour = match self.casting {
            Some(_) => alpha(format::color32(colour), properties.graphic.opacity),
            None => format::color32(colour),
        };
        Some(Stroke::new(width, colour))
    }

    /// An outline that comes back to where it began. A shadow's around a fill
    /// is laid outside the edge at half the width, which covers what the
    /// shape's own outline covers without its translucent colour lying a
    /// second time over the fill.
    fn closed_outline(&self, ui: &Ui, mut points: Vec<Pos2>, stroke: Stroke, filled: bool) {
        let shape = if self.casting.is_some() && filled {
            if turning(&points) < 0.0 {
                points.reverse();
            }
            Shape::closed_line(
                points,
                eframe::egui::epaint::PathStroke::new(stroke.width / 2.0, stroke.color).outside(),
            )
        } else {
            Shape::closed_line(points, stroke)
        };
        self.painter(ui).add(shape);
    }

    /// Paint a fill inside an outline.
    ///
    /// Always a mesh, and always triangulated. A graphics toolkit fills a closed
    /// path by cutting it into triangles, and the obvious way — a fan from the
    /// first point, which is what `Shape::convex_polygon` does — is right only
    /// for a convex outline. An arrow, a callout and a puzzle piece are none of
    /// them convex, and a fan across one paints outside it. Colour varies over a
    /// mesh by varying at its corners, so a gradient costs nothing more than
    /// asking for the colour at each.
    fn fill(&mut self, ui: &Ui, rect: Rect, fill: &Fill, opacity: Option<f32>, points: &[Pos2]) {
        // The reference is copied out so that the picture cache can be filled
        // while the document is being read from.
        let document = self.document;

        if let Fill::Tiled(name, tiling) = fill {
            self.tiled(ui, rect, (name, tiling), opacity, points);
            return;
        }
        if let Fill::Image(name) = fill {
            let Some(href) = document.styles.fill_image(name) else {
                return;
            };
            if let Some(texture) = self.pictures.get(ui.ctx(), document, href) {
                let texture = texture.id();
                self.stretched(ui, rect, texture, opacity, points);
            }
            return;
        }

        let gradient = match fill {
            Fill::None | Fill::Image(_) | Fill::Tiled(..) => return,
            Fill::Solid(_) => None,
            Fill::Gradient(name) => match document.styles.gradient(name) {
                Some(gradient) => Some(gradient),
                None => return,
            },
        };
        if let (Fill::Gradient(name), Some(gradient)) = (fill, gradient)
            && !matches!(gradient.style, GradientStyle::Linear | GradientStyle::Axial)
        {
            let texture = self
                .pictures
                .gradient(ui.ctx(), name, gradient, rect.size())
                .id();
            self.stretched(ui, rect, texture, opacity, points);
            return;
        }
        let flat = match fill {
            Fill::Solid(colour) => Some(alpha(format::color32(*colour), opacity)),
            _ => None,
        };

        let mut mesh = Mesh::default();
        for point in points {
            let colour = flat.unwrap_or_else(|| {
                gradient.map_or(Color32::TRANSPARENT, |gradient| {
                    alpha(gradient_colour(*point, rect, gradient), opacity)
                })
            });
            mesh.colored_vertex(*point, colour);
        }
        for [a, b, c] in triangulate(points) {
            mesh.add_triangle(a, b, c);
        }
        self.painter(ui).add(Shape::mesh(mesh));
    }

    /// Paint a texture stretched over the rectangle inside an outline: each
    /// corner of the rectangle takes the texture's corner it is at.
    fn stretched(
        &self,
        ui: &Ui,
        rect: Rect,
        texture: eframe::egui::TextureId,
        opacity: Option<f32>,
        points: &[Pos2],
    ) {
        let tint = alpha(Color32::WHITE, opacity);
        let mut mesh = Mesh::with_texture(texture);
        for point in points {
            mesh.vertices.push(Vertex {
                pos: *point,
                uv: pos2(
                    (point.x - rect.left()) / rect.width().max(f32::EPSILON),
                    (point.y - rect.top()) / rect.height().max(f32::EPSILON),
                ),
                color: tint,
            });
        }
        for [a, b, c] in triangulate(points) {
            mesh.add_triangle(a, b, c);
        }
        self.painter(ui).add(Shape::mesh(mesh));
    }

    /// Paint a picture tile by tile inside an outline, or once where it does
    /// not repeat. The mesh is the outline's own and the texture repeats, so a
    /// fill of a thousand tiles costs what a fill of one does.
    fn tiled(
        &mut self,
        ui: &Ui,
        rect: Rect,
        (name, tiling): (&str, &Tiling),
        opacity: Option<f32>,
        points: &[Pos2],
    ) {
        let document = self.document;
        let scale = self.scale;
        let Some(href) = document.styles.fill_image(name) else {
            return;
        };
        let (across, down) = document
            .picture(href)
            .and_then(odox_core::picture::dots_per_inch)
            .unwrap_or((96.0, 96.0));
        let Some(tile) = self.pictures.tile(ui.ctx(), document, href, tiling) else {
            return;
        };
        #[allow(clippy::cast_precision_loss)]
        let picture = (
            tile.pixels[0] as f32 * 72.0 / across,
            tile.pixels[1] as f32 * 72.0 / down,
        );
        let Some((left, top, width, height)) =
            tiling.tile((rect.width() / scale, rect.height() / scale), picture)
        else {
            return;
        };
        let origin = rect.left_top() + vec2(left, top) * scale;
        let size = vec2(width, height) * scale;
        #[allow(clippy::cast_precision_loss)]
        let uv = |point: Pos2| {
            let along = (point - origin) / size;
            match (tiling.repeat, tiling.offset) {
                (false, _) => {
                    let pixels = vec2(tile.pixels[0] as f32, tile.pixels[1] as f32);
                    let framed = (vec2(1.0, 1.0) + along * pixels) / (pixels + vec2(2.0, 2.0));
                    framed.to_pos2()
                }
                (true, Some(Offset::Rows(_))) => pos2(along.x, along.y / 2.0),
                (true, Some(Offset::Columns(_))) => pos2(along.x / 2.0, along.y),
                (true, None) => along.to_pos2(),
            }
        };
        let tint = alpha(Color32::WHITE, opacity);
        let mut mesh = Mesh::with_texture(tile.texture.id());
        for point in points {
            mesh.vertices.push(Vertex {
                pos: *point,
                uv: uv(*point),
                color: tint,
            });
        }
        for [a, b, c] in triangulate(points) {
            mesh.add_triangle(a, b, c);
        }
        self.painter(ui).add(Shape::mesh(mesh));
    }

    /// One colour for a fill, where the shape being drawn cannot carry a mesh.
    fn flat(&self, fill: &Fill, opacity: Option<f32>) -> Option<Color32> {
        match fill {
            // Nothing to draw, and a picture, which a shape that cannot carry
            // a mesh has no room for.
            Fill::None | Fill::Image(_) | Fill::Tiled(..) => None,
            Fill::Solid(colour) => Some(alpha(format::color32(*colour), opacity)),
            Fill::Gradient(name) => {
                let gradient = self.document.styles.gradient(name)?;
                Some(alpha(
                    format::blend(gradient.start, gradient.end, 0.5),
                    opacity,
                ))
            }
        }
    }
}

/// A polygon's points, mapped from the coordinate space it declares onto the
/// rectangle it occupies.
///
/// `draw:points` is in the space `svg:viewBox` sets up, which is a shape's
/// own and has nothing to do with the page's: a polygon 13.5cm wide states
/// its points out of 13501. Without the mapping every polygon collapses into
/// the top left corner.
fn points(shape: &Element, placement: Placement) -> Vec<Pos2> {
    let view: Vec<f32> = shape
        .attr(&Ns::Svg, "viewBox")
        .unwrap_or_default()
        .split_whitespace()
        .filter_map(|n| n.parse().ok())
        .collect();
    let [left, top, width, height] = view[..] else {
        return Vec::new();
    };
    if width <= 0.0 || height <= 0.0 {
        return Vec::new();
    }
    shape
        .attr(&Ns::Draw, "points")
        .unwrap_or_default()
        .split_whitespace()
        .filter_map(|pair| {
            let (x, y) = pair.split_once(',')?;
            let x: f32 = x.trim().parse().ok()?;
            let y: f32 = y.trim().parse().ok()?;
            Some(placement.across((x - left) / width, (y - top) / height))
        })
        .collect()
}

/// An ellipse inscribed in a shape's box, as points.
///
/// For the shape whose box is turned: the window draws an ellipse from a centre
/// and two radii, which can only be square to the screen.
fn ellipse(placement: Placement) -> Vec<Pos2> {
    const SIDES: usize = 64;
    (0..SIDES)
        .map(|i| {
            #[allow(clippy::cast_precision_loss)]
            let angle = std::f32::consts::TAU * i as f32 / SIDES as f32;
            placement.across(
                0.5f32.mul_add(angle.cos(), 0.5),
                0.5f32.mul_add(angle.sin(), 0.5),
            )
        })
        .collect()
}

fn alpha(colour: Color32, opacity: Option<f32>) -> Color32 {
    match opacity {
        Some(opacity) if opacity < 1.0 => colour.gamma_multiply(opacity),
        _ => colour,
    }
}

/// The colour a linear or axial gradient has at one point of the rectangle it
/// fills, which the mesh carries at its corners: the colour of those two runs
/// straight across, so it is the same between corners as at them.
fn gradient_colour(point: Pos2, rect: Rect, gradient: &Gradient) -> Color32 {
    let at = point - rect.left_top();
    format::blend(
        gradient.start,
        gradient.end,
        gradient.level((at.x, at.y), (rect.width(), rect.height())),
    )
}

/// Cut a closed outline into triangles, by clipping ears.
///
/// The standard method, and the reason for it is above [`Canvas::fill`]: the
/// cheap alternative is right only for convex outlines and ODF's shapes are
/// routinely not. An outline it cannot cut — one that crosses itself, which a
/// hand-edited document can hold — falls back to the fan, which is wrong in the
/// way the fan is always wrong rather than in a new way.
fn triangulate(points: &[Pos2]) -> Vec<[u32; 3]> {
    let count = points.len();
    if count < 3 {
        return Vec::new();
    }
    let fan = || -> Vec<[u32; 3]> {
        (1..count - 1)
            .map(|i| {
                [
                    0,
                    u32::try_from(i).unwrap_or(0),
                    u32::try_from(i + 1).unwrap_or(0),
                ]
            })
            .collect()
    };

    // Twice the signed area, whose sign is which way round the outline goes.
    let area: f32 = (0..count)
        .map(|i| {
            let (a, b) = (points[i], points[(i + 1) % count]);
            a.x * b.y - b.x * a.y
        })
        .sum();
    let winding = if area >= 0.0 { 1.0 } else { -1.0 };

    let cross = |a: Pos2, b: Pos2, c: Pos2| (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
    let inside = |a: Pos2, b: Pos2, c: Pos2, p: Pos2| {
        cross(a, b, p) * winding >= 0.0
            && cross(b, c, p) * winding >= 0.0
            && cross(c, a, p) * winding >= 0.0
    };

    let mut remaining: Vec<usize> = (0..count).collect();
    let mut triangles = Vec::with_capacity(count);
    let mut stuck = 0;
    while remaining.len() > 3 {
        if stuck > remaining.len() {
            return fan();
        }
        let mut clipped = false;
        for position in 0..remaining.len() {
            let corner = [
                remaining[(position + remaining.len() - 1) % remaining.len()],
                remaining[position],
                remaining[(position + 1) % remaining.len()],
            ];
            let ear = corner.map(|index| points[index]);
            // A reflex corner is not an ear, and neither is one whose triangle
            // has another corner of the outline inside it.
            if cross(ear[0], ear[1], ear[2]) * winding <= 0.0 {
                continue;
            }
            if remaining
                .iter()
                .filter(|other| !corner.contains(other))
                .any(|other| inside(ear[0], ear[1], ear[2], points[*other]))
            {
                continue;
            }
            triangles.push(corner.map(|index| u32::try_from(index).unwrap_or(0)));
            remaining.remove(position);
            clipped = true;
            stuck = 0;
            break;
        }
        if !clipped {
            stuck += 1;
        }
    }
    if remaining.len() == 3 {
        triangles.push([
            u32::try_from(remaining[0]).unwrap_or(0),
            u32::try_from(remaining[1]).unwrap_or(0),
            u32::try_from(remaining[2]).unwrap_or(0),
        ]);
    }
    triangles
}

/// Twice the area an outline encloses, positive where it runs clockwise on
/// the screen.
fn turning(points: &[Pos2]) -> f32 {
    points
        .iter()
        .zip(points.iter().cycle().skip(1))
        .map(|(a, b)| a.x * b.y - b.x * a.y)
        .sum()
}

#[cfg(test)]
mod tests {
    use super::{Placement, triangulate};
    use eframe::egui::{Pos2, pos2, vec2};

    /// Twice the area a run of triangles covers, and twice the area the outline
    /// encloses. Equal means the triangles cover the shape and nothing else.
    fn areas(points: &[Pos2]) -> (f32, f32) {
        let cross =
            |a: Pos2, b: Pos2, c: Pos2| (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x);
        let triangles: f32 = triangulate(points)
            .iter()
            .map(|[a, b, c]| {
                cross(
                    points[*a as usize],
                    points[*b as usize],
                    points[*c as usize],
                )
                .abs()
            })
            .sum();
        let outline: f32 = (0..points.len())
            .map(|i| {
                let (a, b) = (points[i], points[(i + 1) % points.len()]);
                a.x * b.y - b.x * a.y
            })
            .sum::<f32>()
            .abs();
        (triangles, outline)
    }

    /// Would catch the fan: an L covers three quarters of its bounding box, and
    /// a fan from the first corner covers the whole of it.
    #[test]
    fn a_concave_outline_is_cut_into_the_shape_and_not_its_hull() {
        let l = [
            pos2(0.0, 0.0),
            pos2(2.0, 0.0),
            pos2(2.0, 1.0),
            pos2(1.0, 1.0),
            pos2(1.0, 2.0),
            pos2(0.0, 2.0),
        ];
        let (triangles, outline) = areas(&l);
        assert!(
            (triangles - outline).abs() < 1e-3,
            "{triangles} against {outline}"
        );
        // Three of the four unit squares, twice over.
        assert!((outline - 6.0).abs() < 1e-3, "{outline}");
    }

    /// A cross has four reflex corners and is where a careless ear test fails.
    #[test]
    fn a_cross_is_cut_correctly_too() {
        let cross = [
            pos2(1.0, 0.0),
            pos2(2.0, 0.0),
            pos2(2.0, 1.0),
            pos2(3.0, 1.0),
            pos2(3.0, 2.0),
            pos2(2.0, 2.0),
            pos2(2.0, 3.0),
            pos2(1.0, 3.0),
            pos2(1.0, 2.0),
            pos2(0.0, 2.0),
            pos2(0.0, 1.0),
            pos2(1.0, 1.0),
        ];
        let (triangles, outline) = areas(&cross);
        assert!(
            (triangles - outline).abs() < 1e-3,
            "{triangles} against {outline}"
        );
    }

    /// The same outline the other way round: the winding must not decide whether
    /// it works, because a mirrored shape arrives reversed.
    #[test]
    fn winding_does_not_matter() {
        let mut l = vec![
            pos2(0.0, 0.0),
            pos2(2.0, 0.0),
            pos2(2.0, 1.0),
            pos2(1.0, 1.0),
            pos2(1.0, 2.0),
            pos2(0.0, 2.0),
        ];
        l.reverse();
        let (triangles, outline) = areas(&l);
        assert!(
            (triangles - outline).abs() < 1e-3,
            "{triangles} against {outline}"
        );
    }

    /// A convex outline is the ordinary case and must still come out whole.
    #[test]
    fn a_square_is_two_triangles() {
        let square = [
            pos2(0.0, 0.0),
            pos2(1.0, 0.0),
            pos2(1.0, 1.0),
            pos2(0.0, 1.0),
        ];
        assert_eq!(triangulate(&square).len(), 2);
        let (triangles, outline) = areas(&square);
        assert!((triangles - outline).abs() < 1e-4);
    }

    #[test]
    fn a_point_on_a_turned_and_leaned_box_comes_back_to_its_fractions() {
        let place = Placement {
            origin: pos2(100.0, 50.0),
            x: vec2(60.0, 80.0),
            y: vec2(-30.0, 40.0),
        };
        for (u, v) in [(0.0, 0.0), (1.0, 0.0), (0.25, 0.75), (1.5, -0.5)] {
            let (back_u, back_v) = place.fractions(place.across(u, v)).unwrap();
            assert!((back_u - u).abs() < 1e-4 && (back_v - v).abs() < 1e-4);
        }
    }

    #[test]
    fn a_box_with_no_area_has_no_fractions() {
        let flat = Placement {
            origin: pos2(0.0, 0.0),
            x: vec2(10.0, 10.0),
            y: vec2(20.0, 20.0),
        };
        assert!(flat.fractions(pos2(5.0, 5.0)).is_none());
    }
}
