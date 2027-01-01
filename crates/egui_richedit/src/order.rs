//! Text drawn in another order than it is written, as a line that holds
//! Hebrew or Arabic is: where its caret stands, what a click on it means and
//! which stretches of the line a selection covers.
//!
//! egui lays text out from left to right and reads a galley the same way. An
//! application that puts a paragraph's lines in reading order lays them out
//! with the runs where they are drawn, and [`reorder`] turns that galley into
//! one whose glyphs are in the order the text is written, each where it was
//! drawn, with the [`Order`] to read it by.
// Author: David M. Anderson
// Built with AI assistance (Claude, Anthropic)

use std::ops::Range;
use std::sync::Arc;

use egui::epaint::text::Glyph;
use egui::text::{CCursor, CharIndex, LayoutJob};
use egui::text_selection::visuals::paint_text_selection;
use egui::{Color32, Galley, Rect, Vec2, Visuals, pos2};

use crate::OffsetMap;

/// A stretch of a line, as it was given to egui to be drawn.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrawnRun {
    /// Its characters in the text as it is written.
    pub chars: Range<usize>,
    /// How many glyphs egui laid it out as.
    pub glyphs: usize,
    /// Which way it was put into reading order.
    pub direction: Direction,
}

/// Which way a [`DrawnRun`] reads, and who turned it round.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    /// Left to right.
    LeftToRight,
    /// Right to left, given to egui as it is written for its shaper to turn.
    Shaped,
    /// Right to left, given to egui with its characters already reversed.
    Reversed,
}

/// A line of a paragraph in reading order: a row of the galley.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DrawnLine {
    /// The character of the written text the line starts at. What lies
    /// between the line's runs and the start of the next is not drawn: the
    /// space a line wrapped at, or a line break.
    pub start: usize,
    /// The line's runs, from left to right.
    pub runs: Vec<DrawnRun>,
}

/// Where each character of a paragraph comes on its line.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Order {
    right_to_left: bool,
    /// One for each character of the galley's text.
    places: Vec<Place>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Place {
    /// How many characters of its line are drawn to the left of it.
    rank: usize,
    right_to_left: bool,
}

/// Turn a galley laid out in reading order into one with a glyph for each
/// character of `written`, in the order they are written and where they were
/// drawn. `lines` says what was given to egui, a line for each row, and
/// `right_to_left` which way the paragraph as a whole reads. `None` where the
/// lines do not describe the galley.
pub fn reorder(
    drawn: Arc<Galley>,
    written: LayoutJob,
    lines: &[DrawnLine],
    right_to_left: bool,
) -> Option<(Arc<Galley>, Order)> {
    let chars: Vec<char> = written.text.chars().collect();
    let spare = drawn
        .rows
        .iter()
        .find_map(|row| row.glyphs.first().copied());
    if drawn.rows.len() != lines.len() {
        return None;
    }
    let mut galley = Arc::unwrap_or_clone(drawn);
    let mut places = vec![Place::default(); chars.len()];
    for (index, line) in lines.iter().enumerate() {
        let next = lines.get(index + 1).map(|line| line.start);
        let newline =
            next.is_some_and(|next| next > line.start && chars.get(next - 1) == Some(&'\n'));
        let end = next.unwrap_or(chars.len()) - usize::from(newline);
        let drawn_row = galley.rows.get_mut(index)?;
        drawn_row.ends_with_newline = newline;
        let row = Arc::make_mut(&mut drawn_row.row);

        let left = row.glyphs.first().map_or(0.0, |glyph| glyph.pos.x);
        let right = row.glyphs.iter().map(Glyph::max_x).fold(left, f32::max);
        let shown: usize = line.runs.iter().map(|run| run.chars.len()).sum();
        let hidden = end.checked_sub(line.start + shown)?;
        let (mut rank, edge) = if right_to_left {
            (hidden, left)
        } else {
            (0, right)
        };

        let mut glyphs: Vec<Option<Glyph>> = vec![None; end - line.start];
        let mut rest = row.glyphs.as_slice();
        for run in &line.runs {
            let (own, after) = rest.split_at_checked(run.glyphs)?;
            rest = after;
            let text = chars.get(run.chars.clone())?;
            let turned = run.direction != Direction::LeftToRight;
            for (step, glyph) in one_each(text, own, run.direction)?.into_iter().enumerate() {
                let at = run.chars.start + step;
                *glyphs.get_mut(at.checked_sub(line.start)?)? = Some(glyph);
                places[at] = Place {
                    rank: rank + if turned { text.len() - 1 - step } else { step },
                    right_to_left: turned,
                };
            }
            rank += text.len();
        }
        if !rest.is_empty() {
            return None;
        }
        let mut beyond = if right_to_left { hidden } else { shown };
        for (step, glyph) in glyphs.iter_mut().enumerate() {
            if glyph.is_some() {
                continue;
            }
            let at = line.start + step;
            *glyph = Some(standing_at(spare?, chars[at], edge));
            places[at] = Place {
                rank: if right_to_left {
                    beyond -= 1;
                    beyond
                } else {
                    beyond += 1;
                    beyond - 1
                },
                right_to_left,
            };
        }
        row.glyphs = glyphs.into_iter().collect::<Option<_>>()?;
    }
    galley.job = Arc::new(written);
    Some((
        Arc::new(galley),
        Order {
            right_to_left,
            places,
        },
    ))
}

/// A glyph for a character that takes no room and draws nothing.
fn standing_at(like: Glyph, chr: char, x: f32) -> Glyph {
    let mut glyph = drawn_at(like, chr, x);
    // Its type is not exported by epaint.
    #[allow(clippy::default_trait_access)]
    {
        glyph.uv_rect = Default::default();
    }
    glyph
}

/// A glyph already drawn, standing for a character that takes no room.
fn drawn_at(like: Glyph, chr: char, x: f32) -> Glyph {
    let mut glyph = like;
    glyph.chr = chr;
    glyph.pos.x = x;
    glyph.advance_width = 0.0;
    glyph
}

/// A glyph for each character of a run, in the order they are written. What
/// the shaper drew as one, a letter with its points or a ligature, has its
/// width with its first character, and the others stand where it ends. egui
/// adds glyphs that draw nothing after a word it turned, which are dropped.
fn one_each(chars: &[char], drawn: &[Glyph], direction: Direction) -> Option<Vec<Glyph>> {
    if direction != Direction::Shaped && chars.len() == drawn.len() {
        let mut glyphs = drawn.to_vec();
        if direction == Direction::Reversed {
            glyphs.reverse();
        }
        for (glyph, &chr) in glyphs.iter_mut().zip(chars) {
            glyph.chr = chr;
        }
        return Some(glyphs);
    }
    let turned = direction != Direction::LeftToRight;
    let mut standing: Vec<Glyph> = drawn
        .iter()
        .filter(|glyph| glyph.advance_width > 0.0 || !glyph.uv_rect.is_nothing())
        .copied()
        .collect();
    if turned {
        standing.reverse();
    }
    let mut clusters: Vec<(usize, Vec<Glyph>)> = Vec::new();
    for glyph in standing {
        let start = match clusters.last() {
            None => Some(0),
            Some(_) if glyph.advance_width <= 0.0 => None,
            Some(&(last, _)) => (last + 1..chars.len()).find(|&at| chars[at] == glyph.chr),
        };
        match (start, clusters.last_mut()) {
            (None, Some((_, cluster))) => cluster.push(glyph),
            (start, _) => clusters.push((start.unwrap_or(0), vec![glyph])),
        }
    }
    if clusters.is_empty() {
        let first = *drawn.first()?;
        clusters.push((0, vec![standing_at(first, first.chr, first.pos.x)]));
    }
    let mut out = Vec::with_capacity(chars.len());
    for (index, (start, cluster)) in clusters.iter().enumerate() {
        let end = clusters.get(index + 1).map_or(chars.len(), |next| next.0);
        let base = cluster[0];
        let far = base.pos.x + if turned { 0.0 } else { base.advance_width };
        for (step, &chr) in chars[*start..end].iter().enumerate() {
            out.push(match cluster.get(step) {
                Some(mark) if step > 0 => drawn_at(*mark, chr, far),
                Some(_) => {
                    let mut glyph = base;
                    glyph.chr = chr;
                    glyph
                }
                None => standing_at(base, chr, far),
            });
        }
    }
    Some(out)
}

/// A row of a galley, and the places a caret can stand on it from left to
/// right.
struct Line {
    /// Its characters in the galley's text, a line break at its end left out.
    chars: Range<usize>,
    /// The offset the caret has at each of its stops, from left to right.
    offsets: Vec<usize>,
    /// Where each stop is, in the galley.
    edges: Vec<f32>,
}

impl Line {
    fn nearest(&self, x: f32) -> usize {
        let distance = |stop: &usize| (self.edges[*stop] - x).abs();
        let stop = (0..self.edges.len())
            .min_by(|a, b| distance(a).total_cmp(&distance(b)))
            .unwrap_or(0);
        self.offsets[stop]
    }

    /// The caret at an offset of this line, drawn on this line.
    fn cursor(&self, offset: usize) -> CCursor {
        CCursor {
            index: CharIndex(offset),
            prefer_next_row: offset < self.chars.end,
        }
    }
}

impl Order {
    /// Whether the paragraph as a whole reads right to left.
    pub(crate) fn right_to_left(&self) -> bool {
        self.right_to_left
    }

    /// The stop the caret has at an offset of a line, counted from its left.
    ///
    /// Where text of two directions meets, an offset is beside two characters
    /// that are drawn apart, and the caret keeps to the one that reads the way
    /// the paragraph does, as do the line's two ends. Every stop of the line
    /// then belongs to one offset.
    fn stop(&self, line: &Range<usize>, offset: usize) -> usize {
        let (before, after) = (
            (offset > line.start).then(|| self.places[offset - 1]),
            (offset < line.end).then(|| self.places[offset]),
        );
        let base = self.right_to_left;
        match (before, after) {
            (None, None) => 0,
            (None, Some(_)) => {
                if base {
                    line.len()
                } else {
                    0
                }
            }
            (Some(_), None) => {
                if base {
                    0
                } else {
                    line.len()
                }
            }
            (Some(before), Some(after)) => {
                if after.right_to_left == base || before.right_to_left == after.right_to_left {
                    after.rank + usize::from(after.right_to_left)
                } else {
                    before.rank + usize::from(!before.right_to_left)
                }
            }
        }
    }

    /// A row read by this order.
    fn line(&self, galley: &Galley, row: usize) -> Line {
        let start: usize = galley.rows[..row]
            .iter()
            .map(|row| row.char_count_including_newline().0)
            .sum();
        let placed = &galley.rows[row];
        let count = placed.glyphs.len();
        let chars = start..start + count;
        let mut left = vec![0.0; count];
        let mut right = placed.pos.x;
        for (step, glyph) in placed.glyphs.iter().enumerate() {
            let rank = self.places[start + step].rank;
            left[rank] = placed.pos.x + glyph.pos.x;
            if rank + 1 == count {
                right = placed.pos.x + glyph.max_x();
            }
        }
        left.push(right);
        let mut offsets = vec![start; count + 1];
        for offset in chars.start..=chars.end {
            offsets[self.stop(&chars, offset)] = offset;
        }
        Line {
            chars,
            offsets,
            edges: left,
        }
    }

    /// The caret one stop to the right of another on its row, or to the left:
    /// the next that is drawn somewhere else, as the points of a letter are
    /// not. Past the end of the row it goes on to the next, or back to the
    /// one before. `None` past the paragraph's own start or end.
    pub(crate) fn beside(&self, galley: &Galley, at: CCursor, right: bool) -> Option<CCursor> {
        let row = galley.layout_from_cursor(at).row;
        let line = self.line(galley, row);
        let stop = self.stop(&line.chars, at.index.0);
        let here = line.edges[stop];
        let next = if right {
            (stop + 1..line.edges.len()).find(|&next| line.edges[next] > here)
        } else {
            (0..stop).rev().find(|&next| line.edges[next] < here)
        };
        if let Some(next) = next {
            return Some(line.cursor(line.offsets[next]));
        }
        if right == self.right_to_left {
            let before = self.line(galley, row.checked_sub(1)?);
            Some(before.cursor(before.chars.end))
        } else {
            let next = self.line(galley, galley.rows.get(row + 1).map(|_| row + 1)?);
            Some(next.cursor(next.chars.start))
        }
    }

    /// The stretches of the rows a range of characters covers, as the row each
    /// is on and its left and right edges.
    fn spans(&self, galley: &Galley, range: &Range<usize>) -> Vec<(usize, f32, f32)> {
        let mut spans: Vec<(usize, f32, f32)> = Vec::new();
        for row in 0..galley.rows.len() {
            let line = self.line(galley, row);
            let mut covered = vec![false; line.chars.len()];
            for at in range.start.max(line.chars.start)..range.end.min(line.chars.end) {
                covered[self.places[at].rank] = true;
            }
            let mut last = None;
            for stop in (0..covered.len()).filter(|&stop| covered[stop]) {
                let (left, right) = (line.edges[stop], line.edges[stop + 1]);
                match spans.last_mut() {
                    Some(span) if last == Some(stop) => span.2 = right,
                    _ => spans.push((row, left, right)),
                }
                last = Some(stop + 1);
            }
        }
        spans
    }
}

/// Where a paragraph's text is on its galley, whichever order it is drawn in.
/// Cursors and ranges count the galley's characters, as
/// [`OffsetMap::to_galley`] answers.
impl OffsetMap {
    /// Read the galley this map goes with by an order from [`reorder`].
    #[must_use]
    pub fn in_order(mut self, order: Order) -> Self {
        self.order = Some(order);
        self
    }

    /// Whether the paragraph is drawn in another order than it is written.
    pub fn is_reordered(&self) -> bool {
        self.order.is_some()
    }

    /// Whether the paragraph as a whole reads right to left.
    pub fn reads_right_to_left(&self) -> bool {
        self.order.as_ref().is_some_and(Order::right_to_left)
    }

    /// The order the paragraph is drawn in, where it is not the one it is
    /// written in.
    pub(crate) fn order(&self) -> Option<&Order> {
        self.order.as_ref()
    }

    /// Where the caret stands, as [`Galley::pos_from_cursor`] answers.
    pub fn caret(&self, galley: &Galley, cursor: CCursor) -> Rect {
        let Some(order) = self.order.as_ref().filter(|_| !galley.rows.is_empty()) else {
            return galley.pos_from_cursor(cursor);
        };
        let row = galley.layout_from_cursor(cursor).row;
        let line = order.line(galley, row);
        let offset = cursor.index.0.clamp(line.chars.start, line.chars.end);
        let x = line.edges[order.stop(&line.chars, offset)];
        let rect = galley.rows[row].rect();
        Rect::from_min_max(pos2(x, rect.top()), pos2(x, rect.bottom()))
    }

    /// The caret a point in the galley puts down, as
    /// [`Galley::cursor_from_pos`] answers.
    pub fn cursor_at(&self, galley: &Galley, point: Vec2) -> CCursor {
        let cursor = galley.cursor_from_pos(point);
        // Above the galley and below it are its start and its end, which are
        // the same in any order.
        let outside = cursor == galley.end() || cursor == galley.begin();
        let row = galley
            .rows
            .iter()
            .position(|row| row.min_y() <= point.y && point.y <= row.max_y());
        match row {
            None if outside => cursor,
            _ if self.order.is_none() => cursor,
            _ => {
                let row = row.unwrap_or_else(|| galley.layout_from_cursor(cursor).row);
                self.cursor_on_row(galley, row, point.x)
            }
        }
    }

    /// The caret nearest a place across a row.
    pub(crate) fn cursor_on_row(&self, galley: &Galley, row: usize, x: f32) -> CCursor {
        match &self.order {
            Some(order) => {
                let line = order.line(galley, row);
                line.cursor(line.nearest(x))
            }
            None => galley.cursor_from_pos(egui::vec2(x, galley.rows[row].rect().center().y)),
        }
    }

    /// The rectangles a range of characters is drawn in: one for each row it
    /// is on, or more where a row draws it in parts.
    pub fn spans(&self, galley: &Galley, range: Range<usize>) -> Vec<Rect> {
        let written;
        let order = if let Some(order) = &self.order {
            order
        } else {
            written = Order::as_written(galley);
            &written
        };
        order
            .spans(galley, &range)
            .into_iter()
            .map(|(row, left, right)| {
                let rect = galley.rows[row].rect();
                Rect::from_min_max(pos2(left, rect.top()), pos2(right, rect.bottom()))
            })
            .collect()
    }

    /// The character drawn at a point in the galley, if the point is on one.
    pub fn character_at(&self, galley: &Galley, point: Vec2) -> Option<usize> {
        let mut start = 0;
        for placed in &galley.rows {
            if placed.rect().y_range().contains(point.y) {
                return placed
                    .glyphs
                    .iter()
                    .position(|glyph| {
                        let left = placed.pos.x + glyph.pos.x;
                        left <= point.x && point.x < left + glyph.advance_width
                    })
                    .map(|step| start + step);
            }
            start += placed.char_count_including_newline().0;
        }
        None
    }

    /// Paint a range of characters as selected, in the colours the visuals
    /// give a selection, as egui's `paint_text_selection` does.
    pub fn highlight(&self, galley: &mut Arc<Galley>, visuals: &Visuals, range: Range<usize>) {
        let Some(order) = &self.order else {
            let cursors =
                egui::text::CCursorRange::two(CCursor::new(range.start), CCursor::new(range.end));
            paint_text_selection(galley, visuals, &cursors, None);
            return;
        };
        let mut spans = order.spans(galley, &range);
        let galley = Arc::make_mut(galley);
        let mut start = 0;
        for (index, placed) in galley.rows.iter_mut().enumerate() {
            let end = start + placed.glyphs.len();
            let origin = placed.pos.x;
            if placed.ends_with_newline && range.start <= end && end < range.end {
                // The line break is selected too, and shown after the line.
                let (left, room) = (origin, placed.size.y * 0.5);
                let glyphs = placed.glyphs.iter();
                spans.push(if order.right_to_left {
                    let edge = glyphs.map(|g| g.pos.x).fold(f32::INFINITY, f32::min);
                    let edge = left + if edge.is_finite() { edge } else { 0.0 };
                    (index, edge - room, edge)
                } else {
                    let edge = left + glyphs.map(Glyph::max_x).fold(0.0, f32::max);
                    (index, edge, edge + room)
                });
            }
            let row = Arc::make_mut(&mut placed.row);
            let covered = range.start.max(start)..range.end.min(end);
            for at in covered {
                let glyph = &row.glyphs[at - start];
                if !glyph.uv_rect.is_nothing() {
                    let first = glyph.first_vertex as usize;
                    for vertex in row.visuals.mesh.vertices.iter_mut().skip(first).take(4) {
                        vertex.color = visuals.selection.stroke.color;
                    }
                }
            }
            for &(_, left, right) in spans.iter().filter(|span| span.0 == index) {
                let rect =
                    Rect::from_min_max(pos2(left - origin, 0.0), pos2(right - origin, row.size.y));
                behind_glyphs(row, rect, visuals.selection.bg_fill);
            }
            start = end + usize::from(placed.ends_with_newline);
        }
    }
}

impl Order {
    /// The order of a galley drawn as it is written.
    fn as_written(galley: &Galley) -> Self {
        let mut places = Vec::new();
        for row in &galley.rows {
            places.extend((0..row.char_count_including_newline().0).map(|rank| Place {
                rank,
                right_to_left: false,
            }));
        }
        Self {
            right_to_left: false,
            places,
        }
    }
}

/// Add a filled rectangle to a row over its backgrounds and under its glyphs.
fn behind_glyphs(row: &mut egui::epaint::text::Row, rect: Rect, fill: Color32) {
    let mesh = &mut row.visuals.mesh;
    let before = mesh.indices.len();
    mesh.add_colored_rect(rect, fill);
    let added = mesh.indices.len() - before;
    mesh.indices[row.visuals.glyph_index_start..].rotate_right(added);
    row.visuals.mesh_bounds = mesh.calc_bounds();
}
