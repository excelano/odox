//! A paragraph's characters as glyphs, and where its lines break.
//!
//! Each run is shaped in the face its style resolves to, and a character
//! that face lacks is shaped in the first face that has it. A stretch that
//! reads right to left, by the Unicode bidirectional algorithm, is shaped
//! right to left and its glyphs kept in the order its characters are written;
//! a line puts them in the order they are drawn (DESIGN.md §6).
//! Lines break where the Unicode line breaking algorithm allows, at the
//! width the page gives; a word wider than the line is cut where it must be.
//
// Author: David M. Anderson
// Built with AI assistance (Claude, Anthropic)

use std::collections::HashMap;
use std::ops::Range;

use odox_core::{TabKind, bidi};

use unicode_linebreak::{BreakOpportunity, linebreaks};

use crate::Refusal;
use crate::fonts::Faces;
use crate::model::Paragraph;

/// One glyph of a paragraph, in reading order.
pub(crate) struct Glyph {
    pub id: u16,
    /// The byte in the paragraph's text the glyph's cluster begins at.
    pub cluster: usize,
    /// Measured in points at the run's size.
    pub advance: f32,
    pub dx: f32,
    pub dy: f32,
    /// The run it belongs to and the face it is drawn in.
    pub run: usize,
    pub face: usize,
}

/// Shape a paragraph's text.
///
/// # Errors
///
/// A face cannot be had for a run, or a character is in no face on the
/// machine.
pub(crate) fn shape(paragraph: &Paragraph, faces: &mut Faces) -> Result<Vec<Glyph>, Refusal> {
    let directions = bidi::needed(&paragraph.text, paragraph.right_to_left)
        .then(|| bidi::Paragraph::new(&paragraph.text, paragraph.right_to_left));
    let reversed = |at: usize| {
        directions
            .as_ref()
            .is_some_and(|directions| directions.reads_right_to_left(at))
    };
    let mut glyphs = Vec::new();
    for (index, run) in paragraph.runs.iter().enumerate() {
        let primary = faces.request(&run.style.family, run.style.variant)?;
        // Split the run where the face that has its characters changes. A
        // character the previous one's face also has stays with it, so that a
        // combining mark is shaped with the letter it sits on.
        let mut segments: Vec<(Range<usize>, usize, bool)> = Vec::new();
        let mut boxed = false;
        let text = &paragraph.text[run.range.clone()];
        for (offset, character) in text.char_indices() {
            let at = run.range.start + offset;
            let end = at + character.len_utf8();
            if character == '\n' {
                continue;
            }
            let character = if character == '\t' { ' ' } else { character };
            let after_box = std::mem::take(&mut boxed);
            let face = match segments.last() {
                Some((range, face, _))
                    if !after_box && range.end == at && faces.covers(*face, character) =>
                {
                    *face
                }
                _ if faces.covers(primary, character) => primary,
                _ => match faces.fallback(character, run.style.variant) {
                    Some(face) => face,
                    None => {
                        faces.miss(character)?;
                        boxed = true;
                        faces.with_box(primary, run.style.variant)
                    }
                },
            };
            let backward = reversed(at);
            match segments.last_mut() {
                Some((range, last, way))
                    if *last == face && *way == backward && range.end == at =>
                {
                    range.end = end;
                }
                _ => segments.push((at..end, face, backward)),
            }
        }
        for (range, face, backward) in segments {
            let first = glyphs.len();
            shape_segment(
                paragraph,
                (range, backward),
                face,
                index,
                faces,
                &mut glyphs,
            )?;
            if backward {
                glyphs[first..].reverse();
            }
        }
    }
    Ok(glyphs)
}

fn shape_segment(
    paragraph: &Paragraph,
    (range, backward): (Range<usize>, bool),
    face: usize,
    run: usize,
    faces: &mut Faces,
    into: &mut Vec<Glyph>,
) -> Result<(), Refusal> {
    let loaded = faces.get(face);
    let shaper = rustybuzz::Face::from_slice(&loaded.data, loaded.index)
        .ok_or_else(|| Refusal::Writer("a face could not be read for shaping".to_owned()))?;
    let mut buffer = rustybuzz::UnicodeBuffer::new();
    buffer.push_str(&paragraph.text[range.clone()].replace('\t', " "));
    buffer.guess_segment_properties();
    buffer.set_direction(if backward {
        rustybuzz::Direction::RightToLeft
    } else {
        rustybuzz::Direction::LeftToRight
    });
    let output = rustybuzz::shape(&shaper, &[], buffer);
    let size = paragraph.runs[run].style.size;
    let scale = size / loaded.units_per_em;
    for (info, position) in output.glyph_infos().iter().zip(output.glyph_positions()) {
        let cluster = range.start + info.cluster as usize;
        let id = u16::try_from(info.glyph_id).unwrap_or(0);
        if id == 0 {
            let character = paragraph.text[cluster..]
                .chars()
                .next()
                .unwrap_or('\u{FFFD}');
            faces.miss(character)?;
        }
        #[allow(clippy::cast_precision_loss)]
        into.push(Glyph {
            id,
            cluster,
            advance: position.x_advance as f32 * scale,
            dx: position.x_offset as f32 * scale,
            dy: position.y_offset as f32 * scale,
            run,
            face,
        });
    }
    Ok(())
}

/// Where a paragraph's lines break, as byte ranges of its text: the first
/// line `first` points wide and the rest `rest`.
pub(crate) fn lines(text: &str, glyphs: &[Glyph], first: f32, rest: f32) -> Vec<Range<usize>> {
    let breaks = opportunities(text);
    let mut lines = Vec::new();
    let mut start = 0;
    loop {
        let available = if lines.is_empty() { first } else { rest };
        let end = line_end(text, glyphs, &breaks, start, available);
        lines.push(start..end);
        start = end;
        if start >= text.len() {
            break;
        }
    }
    lines
}

pub(crate) fn tabbed_lines(
    paragraph: &Paragraph,
    glyphs: &mut [Glyph],
    first: f32,
    rest: f32,
) -> (Vec<Range<usize>>, HashMap<usize, char>) {
    let text = &paragraph.text;
    let breaks = opportunities(text);
    let mut leaders = HashMap::new();
    let mut lines = Vec::new();
    let mut start = 0;
    loop {
        let (available, offset) = if lines.is_empty() {
            (first, paragraph.indent)
        } else {
            (rest, 0.0)
        };
        leaders.extend(place_tabs(paragraph, glyphs, start, offset));
        let end = line_end(text, glyphs, &breaks, start, available);
        lines.push(start..end);
        start = end;
        if start >= text.len() {
            break;
        }
    }
    (lines, leaders)
}

fn place_tabs(
    paragraph: &Paragraph,
    glyphs: &mut [Glyph],
    start: usize,
    offset: f32,
) -> Vec<(usize, char)> {
    let text = &paragraph.text;
    let stop_at = text[start..].find('\n').map_or(text.len(), |at| start + at);
    let on_line: Vec<usize> = (0..glyphs.len())
        .filter(|&i| (start..stop_at).contains(&glyphs[i].cluster))
        .collect();
    let is_tab = |glyph: &Glyph| text[glyph.cluster..].starts_with('\t');
    let mut leaders = Vec::new();
    let mut x = 0.0;
    for (at, &index) in on_line.iter().enumerate() {
        if !is_tab(&glyphs[index]) {
            x += glyphs[index].advance;
            continue;
        }
        let segment: Vec<usize> = on_line[at + 1..]
            .iter()
            .copied()
            .take_while(|&i| !is_tab(&glyphs[i]))
            .collect();
        let width: f32 = segment.iter().map(|&i| glyphs[i].advance).sum();
        let from_margin = x + offset;
        let stop = paragraph
            .tabs
            .iter()
            .find(|stop| stop.position.points() > from_margin + 0.5);
        let (target, kind, leader) = match stop {
            Some(stop) => (stop.position.points() - offset, stop.kind, stop.leader),
            None => {
                let next =
                    ((from_margin / paragraph.tab_distance).floor() + 1.0) * paragraph.tab_distance;
                (next - offset, TabKind::Left, None)
            }
        };
        let reach = match kind {
            TabKind::Left => 0.0,
            TabKind::Right => width,
            TabKind::Center => width / 2.0,
            TabKind::Char(mark) => segment
                .iter()
                .position(|&i| text[glyphs[i].cluster..].starts_with(mark))
                .map_or(width, |before| {
                    segment[..before].iter().map(|&i| glyphs[i].advance).sum()
                }),
        };
        let least = paragraph.runs[glyphs[index].run].style.size * 0.25;
        let advance = (target - reach - x).max(least);
        glyphs[index].advance = advance;
        if let Some(fill) = leader.filter(|_| advance > least) {
            leaders.push((glyphs[index].cluster, fill));
        }
        x += advance;
    }
    leaders
}

fn opportunities(text: &str) -> Vec<(usize, bool)> {
    linebreaks(text)
        .map(|(at, kind)| (at, kind == BreakOpportunity::Mandatory))
        .collect()
}

fn line_end(
    text: &str,
    glyphs: &[Glyph],
    breaks: &[(usize, bool)],
    start: usize,
    available: f32,
) -> usize {
    let mut chosen = None;
    for &(at, mandatory) in breaks.iter().filter(|(at, _)| *at > start) {
        if width(text, glyphs, start..at) <= available {
            chosen = Some(at);
            if mandatory {
                break;
            }
        } else {
            break;
        }
    }
    chosen.unwrap_or_else(|| cut(text, glyphs, start, breaks, available))
}

/// Where a line with no break that fits is cut: after as many whole clusters
/// as fit, and at least one.
fn cut(
    text: &str,
    glyphs: &[Glyph],
    start: usize,
    breaks: &[(usize, bool)],
    available: f32,
) -> usize {
    let next = breaks
        .iter()
        .map(|(at, _)| *at)
        .find(|at| *at > start)
        .unwrap_or(text.len());
    let mut total = 0.0;
    for glyph in glyphs
        .iter()
        .filter(|g| g.cluster >= start && g.cluster < next)
    {
        if glyph.cluster > start && total + glyph.advance > available {
            return glyph.cluster;
        }
        total += glyph.advance;
    }
    next
}

/// The width of a range of the text, leaving out the spaces and the line
/// break it ends with.
pub(crate) fn width(text: &str, glyphs: &[Glyph], range: Range<usize>) -> f32 {
    let end = trimmed(text, range.clone());
    glyphs
        .iter()
        .filter(|g| g.cluster >= range.start && g.cluster < end)
        .map(|g| g.advance)
        .sum()
}

/// Where a range of the text ends once the whitespace at its end is left
/// out.
pub(crate) fn trimmed(text: &str, range: Range<usize>) -> usize {
    range.start + text[range].trim_end().len()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every character a glyph ten points wide.
    fn glyphs(text: &str) -> Vec<Glyph> {
        text.char_indices()
            .filter(|(_, c)| *c != '\n')
            .map(|(cluster, _)| Glyph {
                id: 1,
                cluster,
                advance: 10.0,
                dx: 0.0,
                dy: 0.0,
                run: 0,
                face: 0,
            })
            .collect()
    }

    fn broken(text: &str, first: f32, rest: f32) -> Vec<&str> {
        lines(text, &glyphs(text), first, rest)
            .into_iter()
            .map(|range| &text[range])
            .collect()
    }

    #[test]
    fn lines_break_between_words_and_the_trailing_space_does_not_count() {
        assert_eq!(broken("aaa bbb ccc", 70.0, 70.0), ["aaa bbb ", "ccc"]);
    }

    #[test]
    fn the_first_line_has_its_own_width() {
        assert_eq!(broken("aaa bbb ccc", 30.0, 70.0), ["aaa ", "bbb ccc"]);
    }

    #[test]
    fn a_line_break_in_the_text_ends_the_line() {
        assert_eq!(broken("aa\nbb", 100.0, 100.0), ["aa\n", "bb"]);
    }

    #[test]
    fn a_word_wider_than_the_line_is_cut_where_it_has_to_be() {
        assert_eq!(broken("abcdefgh", 30.0, 30.0), ["abc", "def", "gh"]);
    }

    #[test]
    fn an_empty_paragraph_is_one_empty_line() {
        assert_eq!(broken("", 30.0, 30.0), [""]);
    }

    fn style() -> crate::model::Style {
        crate::model::Style {
            family: String::new(),
            variant: odox_fonts::Variant::default(),
            size: 12.0,
            base_size: 12.0,
            color: None,
            background: None,
            underline: false,
            strike: false,
            rise: 0.0,
            link: None,
        }
    }

    fn tabbed(text: &str, tabs: Vec<odox_core::TabStop>) -> (Vec<f32>, HashMap<usize, char>) {
        let mut paragraph = Paragraph::plain(text, &style());
        paragraph.tabs = tabs;
        paragraph.tab_distance = 50.0;
        let mut shaped = glyphs(text);
        let (_, leaders) = tabbed_lines(&paragraph, &mut shaped, 1000.0, 1000.0);
        let advances = shaped
            .iter()
            .filter(|g| text[g.cluster..].starts_with('\t'))
            .map(|g| g.advance)
            .collect();
        (advances, leaders)
    }

    #[test]
    fn a_character_no_face_has_is_drawn_as_a_box_in_a_font_without_one() {
        let style = crate::model::Style {
            family: "Liberation Serif".to_owned(),
            ..style()
        };
        let mut faces = Faces::accepting_missing(true);
        let own = faces.request(&style.family, style.variant).expect("a face");
        let text = "a\u{FDD8}\u{FDD8} b";
        let shaped = shape(&Paragraph::plain(text, &style), &mut faces).expect("shaped");
        let drawn = |glyph: &Glyph| {
            let face = faces.get(glyph.face);
            let face = rustybuzz::ttf_parser::Face::parse(&face.data, face.index).expect("a face");
            let mut outline = Points(0);
            face.outline_glyph(rustybuzz::ttf_parser::GlyphId(glyph.id), &mut outline);
            outline.0 > 0
        };
        let missing: Vec<_> = shaped.iter().filter(|g| g.id == 0).collect();
        assert_eq!(missing.len(), 2);
        assert!(missing.iter().all(|glyph| drawn(glyph)), "a box, not a gap");
        assert!(
            shaped.iter().filter(|g| g.id != 0).all(|g| g.face == own),
            "the rest stays in its own font"
        );
    }

    /// Counts the points of an outline.
    struct Points(usize);

    impl rustybuzz::ttf_parser::OutlineBuilder for Points {
        fn move_to(&mut self, _: f32, _: f32) {
            self.0 += 1;
        }
        fn line_to(&mut self, _: f32, _: f32) {
            self.0 += 1;
        }
        fn quad_to(&mut self, _: f32, _: f32, _: f32, _: f32) {
            self.0 += 1;
        }
        fn curve_to(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {
            self.0 += 1;
        }
        fn close(&mut self) {}
    }

    fn stop(at: f32, kind: TabKind, leader: Option<char>) -> odox_core::TabStop {
        odox_core::TabStop {
            position: odox_core::Length(at),
            kind,
            leader,
        }
    }

    #[test]
    fn a_tab_goes_to_its_stop_as_the_stop_says() {
        let right = stop(200.0, TabKind::Right, Some('.'));
        let (advances, leaders) = tabbed("ab\tcd", vec![right]);
        assert_eq!(advances, [200.0 - 20.0 - 20.0]);
        assert_eq!(leaders.get(&2), Some(&'.'));
        let centre = stop(200.0, TabKind::Center, None);
        assert_eq!(tabbed("ab\tcd", vec![centre]).0, [200.0 - 10.0 - 20.0]);
        let decimal = stop(200.0, TabKind::Char('.'), None);
        assert_eq!(tabbed("a\t12.5", vec![decimal]).0, [200.0 - 20.0 - 10.0]);
    }

    #[test]
    fn past_the_stops_a_tab_goes_to_the_next_default_one() {
        let left = stop(30.0, TabKind::Left, None);
        assert_eq!(tabbed("a\tb\tc", vec![left]).0, [20.0, 10.0]);
    }
}
