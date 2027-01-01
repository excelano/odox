//! A paragraph's layout job, and the map between what it draws and what the
//! model holds.
//
// Author: David M. Anderson
// Built with AI assistance (Claude, Anthropic)

use std::ops::Range;

use egui::TextFormat;
use egui::epaint::text::ByteIndex;
use egui::text::{LayoutJob, LayoutSection};

use crate::order::Order;

/// A paragraph's text as it is drawn, built piece by piece so that every
/// drawn character is known to stand for some part of the model's text.
///
/// Start from a [`LayoutJob`] with its wrapping and alignment set and no text,
/// append the paragraph's runs in order, then take the job and its
/// [`OffsetMap`] apart with [`Self::into_parts`].
#[derive(Clone, Debug, Default)]
pub struct ParagraphJob {
    job: LayoutJob,
    map: OffsetMap,
    /// Each tab: its section in the job and its character in what is drawn.
    tabs: Vec<(usize, usize)>,
    /// How far each section of the job is raised, in points.
    rises: Vec<f32>,
    /// How far what is appended next is raised.
    rise: f32,
}

impl ParagraphJob {
    /// A paragraph drawn with a job's wrapping and alignment. Any text the job
    /// already holds is kept and counted as the model's own text.
    pub fn new(job: LayoutJob) -> Self {
        let mut map = OffsetMap::default();
        let len = job.text.chars().count();
        if len > 0 {
            map.push(len, len, false);
        }
        Self {
            rises: vec![0.0; job.sections.len()],
            job,
            map,
            tabs: Vec::new(),
            rise: 0.0,
        }
    }

    /// Draw what is appended from here on `rise` points above the baseline of
    /// the text beside it, or below it where `rise` is negative. Every job
    /// starts on the baseline. egui places a run only against the top or the
    /// bottom of its row, so [`crate::raise`] moves the glyphs of a galley
    /// laid out from this job to where this says.
    pub fn set_rise(&mut self, rise: f32) {
        self.rise = rise;
    }

    /// How far each section of the job is raised, in the order of its
    /// sections, for [`crate::raise`].
    pub fn rises(&self) -> &[f32] {
        &self.rises
    }

    /// Append to the job as [`LayoutJob::append`] does, except that text
    /// raised differently from the section before it starts a section of its
    /// own even where the two share a format.
    #[allow(clippy::float_cmp)]
    fn append(&mut self, text: &str, leading_space: f32, format: TextFormat) {
        if self.rises.last().is_some_and(|&last| last != self.rise) {
            let start = ByteIndex(self.job.text.len());
            self.job.text += text;
            self.job.sections.push(LayoutSection {
                leading_space,
                byte_range: start..ByteIndex(self.job.text.len()),
                format,
            });
        } else {
            self.job.append(text, leading_space, format);
        }
        self.rises.resize(self.job.sections.len(), self.rise);
    }

    /// Text drawn as the model holds it: one drawn character for each of the
    /// model's.
    pub fn text(&mut self, text: &str, format: TextFormat) {
        let len = text.chars().count();
        if len == 0 {
            return;
        }
        self.append(text, 0.0, format);
        self.map.push(len, len, false);
    }

    /// Something drawn differently from what the model holds: a run of spaces
    /// the model counts as one element drawn as three is `atom("   ", 1, ..)`,
    /// and a citation the model does not count is `atom("1", 0, ..)`. The
    /// caret stands on either side of an atom and never inside it.
    pub fn atom(&mut self, shown: &str, model_len: usize, format: TextFormat) {
        let shown_len = shown.chars().count();
        if shown_len == 0 && model_len == 0 {
            return;
        }
        if shown_len > 0 {
            self.append(shown, 0.0, format);
        }
        self.map.push(shown_len, model_len, true);
    }

    /// A tab the model counts as one character, drawn as one space with room
    /// after it: about four spaces' worth until [`Self::set_tab_advance`]
    /// sets how far it reaches.
    pub fn tab(&mut self, format: TextFormat) {
        let start = self.job.text.chars().count();
        let room = format.font_id.size * 0.75;
        self.append(" ", 0.0, format.clone());
        self.append("", room, format);
        self.tabs.push((self.job.sections.len() - 1, start));
        self.map.push(1, 1, true);
    }

    /// Show text an input method is composing at one of the model's offsets,
    /// as [`crate::RichEdit::composing`] gives it, in the format of the text
    /// before it. The model does not count it. Call this once the paragraph's
    /// own text is all appended, and before anything is measured. Answers the
    /// drawn character it starts at.
    pub fn compose(&mut self, offset: usize, text: &str) -> usize {
        let len = text.chars().count();
        let at = self.map.to_galley(offset);
        if len == 0 || self.job.sections.is_empty() {
            return at;
        }
        let byte = self
            .job
            .text
            .char_indices()
            .nth(at)
            .map_or(self.job.text.len(), |(byte, _)| byte);

        // The first section that reaches past the place. A tab's room is an
        // empty section, which stays with the space before it.
        let index = self
            .job
            .sections
            .iter()
            .position(|section| section.byte_range.end.0 > byte)
            .unwrap_or(self.job.sections.len());
        let split = self
            .job
            .sections
            .get(index)
            .is_some_and(|section| section.byte_range.start.0 < byte);
        let from = if split {
            index
        } else {
            index.saturating_sub(1)
        };
        let (format, rise) = (self.job.sections[from].format.clone(), self.rises[from]);

        self.job.text.insert_str(byte, text);
        for section in &mut self.job.sections[index..] {
            section.byte_range.start.0 += text.len();
            section.byte_range.end.0 += text.len();
        }
        let mut added = vec![LayoutSection {
            leading_space: 0.0,
            byte_range: ByteIndex(byte)..ByteIndex(byte + text.len()),
            format,
        }];
        if split {
            let whole = &mut self.job.sections[index];
            let mut before = whole.clone();
            before.byte_range = ByteIndex(whole.byte_range.start.0 - text.len())..ByteIndex(byte);
            whole.byte_range.start = ByteIndex(byte + text.len());
            whole.leading_space = 0.0;
            added.insert(0, before);
        }
        let more = added.len();
        self.rises
            .splice(index..index, std::iter::repeat_n(rise, more));
        self.job.sections.splice(index..index, added);
        for (section, drawn) in &mut self.tabs {
            if *section >= index {
                *section += more;
            }
            if *drawn >= at {
                *drawn += len;
            }
        }
        self.map.compose(at, len);
        at
    }

    /// How many tabs the paragraph holds.
    pub fn tab_count(&self) -> usize {
        self.tabs.len()
    }

    /// The character a tab is drawn as, counting what is drawn.
    pub fn tab_char(&self, tab: usize) -> Option<usize> {
        self.tabs.get(tab).map(|(_, at)| *at)
    }

    /// Set the room after a tab's space, which is how far it reaches.
    pub fn set_tab_advance(&mut self, tab: usize, room: f32) {
        if let Some(&(section, _)) = self.tabs.get(tab)
            && let Some(section) = self.job.sections.get_mut(section)
        {
            section.leading_space = room.max(0.0);
        }
    }

    /// The layout job as it stands, to measure.
    pub fn layout_job(&self) -> &LayoutJob {
        &self.job
    }

    /// How many characters have been drawn so far.
    pub fn drawn_len(&self) -> usize {
        self.job.text.chars().count()
    }

    /// Whether nothing has been drawn yet.
    pub fn is_empty(&self) -> bool {
        self.job.text.is_empty()
    }

    /// The formats of the runs appended so far, to adjust once they are all
    /// known, as a line height set per paragraph is. The text is not
    /// reachable from here, so the map stays true.
    pub fn formats_mut(&mut self) -> impl Iterator<Item = &mut TextFormat> {
        self.job
            .sections
            .iter_mut()
            .map(|section| &mut section.format)
    }

    /// The layout job to hand to egui, and the map to hand to the editor with
    /// the galley egui makes of it.
    pub fn into_parts(self) -> (LayoutJob, OffsetMap) {
        (self.job, self.map)
    }
}

/// Which drawn characters of a paragraph stand for which of the model's.
///
/// Built by [`ParagraphJob`]; the editor reads it to turn a point in a galley
/// into a model offset and back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OffsetMap {
    pieces: Vec<Piece>,
    /// The drawn characters an input method is composing.
    composed: Option<Range<usize>>,
    pub(crate) order: Option<Order>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Piece {
    /// Character range in the galley.
    shown: Range<usize>,
    /// Character range in the model's text.
    model: Range<usize>,
    /// Whether the caret steps over the piece whole.
    atom: bool,
}

impl OffsetMap {
    fn push(&mut self, shown_len: usize, model_len: usize, atom: bool) {
        let (shown, model) = self
            .pieces
            .last()
            .map_or((0, 0), |last| (last.shown.end, last.model.end));
        // Consecutive plain text is one piece, so a paragraph of many runs and
        // no atoms maps as one.
        if !atom
            && let Some(last) = self.pieces.last_mut()
            && !last.atom
        {
            last.shown.end += shown_len;
            last.model.end += model_len;
            return;
        }
        self.pieces.push(Piece {
            shown: shown..shown + shown_len,
            model: model..model + model_len,
            atom,
        });
    }

    /// Make room at a drawn character for text the model does not hold.
    fn compose(&mut self, at: usize, len: usize) {
        let mut pieces = Vec::with_capacity(self.pieces.len() + 2);
        let mut placed = false;
        for piece in self.pieces.drain(..) {
            if placed || piece.shown.end <= at && piece.shown.start < at {
                let by = if placed { len } else { 0 };
                pieces.push(Piece {
                    shown: piece.shown.start + by..piece.shown.end + by,
                    ..piece
                });
                continue;
            }
            placed = true;
            let model = piece.model.start + (at - piece.shown.start);
            if piece.shown.start < at {
                pieces.push(Piece {
                    shown: piece.shown.start..at,
                    model: piece.model.start..model,
                    atom: false,
                });
            }
            pieces.push(Piece {
                shown: at..at + len,
                model: model..model,
                atom: true,
            });
            pieces.push(Piece {
                shown: at + len..piece.shown.end + len,
                model: model..piece.model.end,
                atom: piece.atom,
            });
        }
        if !placed {
            let model = pieces.last().map_or(0, |last| last.model.end);
            pieces.push(Piece {
                shown: at..at + len,
                model: model..model,
                atom: true,
            });
        }
        self.pieces = pieces;
        self.composed = Some(at..at + len);
    }

    /// The drawn characters an input method is composing, from
    /// [`ParagraphJob::compose`].
    pub fn composed(&self) -> Option<Range<usize>> {
        self.composed.clone()
    }

    /// The drawn characters that stand for no characters of the model's
    /// one for one: a field, a note's citation, a tab.
    pub fn atoms(&self) -> Vec<Range<usize>> {
        self.pieces
            .iter()
            .filter(|piece| piece.atom)
            .map(|piece| piece.shown.clone())
            .collect()
    }

    /// How many characters the model holds for the paragraph.
    pub fn model_len(&self) -> usize {
        self.pieces.last().map_or(0, |last| last.model.end)
    }

    /// The galley character a model offset is drawn at. At an atom the model
    /// does not count, the offset is drawn before it.
    pub fn to_galley(&self, offset: usize) -> usize {
        for piece in &self.pieces {
            if piece.atom {
                if offset == piece.model.start {
                    return piece.shown.start;
                }
                if offset < piece.model.end {
                    // Inside an atom, which the editor never stands in; the
                    // nearest place it can is after it.
                    return piece.shown.end;
                }
            } else if offset <= piece.model.end {
                return piece.shown.start + offset.saturating_sub(piece.model.start);
            }
        }
        self.pieces.last().map_or(0, |last| last.shown.end)
    }

    /// The model offset a galley character stands at. Inside an atom, the
    /// nearer of its two ends.
    pub fn to_model(&self, index: usize) -> usize {
        for piece in &self.pieces {
            if index < piece.shown.end {
                let into = index.saturating_sub(piece.shown.start);
                return if !piece.atom {
                    piece.model.start + into
                } else if into * 2 <= piece.shown.len() {
                    piece.model.start
                } else {
                    piece.model.end
                };
            }
        }
        self.model_len()
    }
}

#[cfg(test)]
mod tests {
    use super::{OffsetMap, ParagraphJob};
    use egui::TextFormat;

    fn map(build: impl FnOnce(&mut ParagraphJob)) -> OffsetMap {
        let mut job = ParagraphJob::default();
        build(&mut job);
        job.into_parts().1
    }

    #[test]
    fn plain_text_maps_one_to_one() {
        let map = map(|job| {
            job.text("Hello, ", TextFormat::default());
            job.text("world", TextFormat::default());
        });
        assert_eq!(map.model_len(), 12);
        for i in 0..=12 {
            assert_eq!(map.to_galley(i), i);
            assert_eq!(map.to_model(i), i);
        }
    }

    #[test]
    fn a_tab_drawn_as_spaces_is_one_character_stepped_over_whole() {
        // "a\tb" drawn "a    b".
        let map = map(|job| {
            job.text("a", TextFormat::default());
            job.atom("    ", 1, TextFormat::default());
            job.text("b", TextFormat::default());
        });
        assert_eq!(map.model_len(), 3);
        assert_eq!(map.to_galley(0), 0);
        assert_eq!(map.to_galley(1), 1, "before the tab");
        assert_eq!(map.to_galley(2), 5, "after the tab");
        assert_eq!(map.to_galley(3), 6);
        assert_eq!(map.to_model(2), 1, "a click early in the tab is before it");
        assert_eq!(map.to_model(4), 2, "a click late in the tab is after it");
        assert_eq!(map.to_model(5), 2);
        assert_eq!(map.to_model(6), 3);
    }

    #[test]
    fn an_uncounted_citation_takes_no_offsets() {
        // "ab" with a citation "12" drawn between the two.
        let map = map(|job| {
            job.text("a", TextFormat::default());
            job.atom("12", 0, TextFormat::default());
            job.text("b", TextFormat::default());
        });
        assert_eq!(map.model_len(), 2);
        assert_eq!(map.to_galley(1), 1, "the offset between is drawn before it");
        assert_eq!(map.to_galley(2), 4);
        assert_eq!(map.to_model(1), 1);
        assert_eq!(map.to_model(2), 1);
        assert_eq!(map.to_model(3), 1);
        assert_eq!(map.to_model(4), 2);
    }

    #[test]
    fn an_empty_paragraph_drawn_as_a_space_holds_nothing() {
        let map = map(|job| job.atom(" ", 0, TextFormat::default()));
        assert_eq!(map.model_len(), 0);
        assert_eq!(map.to_galley(0), 0);
        assert_eq!(map.to_model(0), 0);
        assert_eq!(map.to_model(1), 0);
    }

    /// "ab", a tab, "cd" in two formats, with text composed at each offset:
    /// what is drawn, and that the model's offsets still land either side.
    #[test]
    fn composed_text_is_drawn_and_not_counted() {
        for offset in 0..=5 {
            let big = TextFormat {
                font_id: egui::FontId::proportional(30.0),
                ..TextFormat::default()
            };
            let mut job = ParagraphJob::default();
            job.text("ab", TextFormat::default());
            job.tab(TextFormat::default());
            job.set_rise(4.0);
            job.text("cd", big.clone());
            job.compose(offset, "にほ");

            let drawn: String = "ab cd"
                .chars()
                .take(offset)
                .chain("にほ".chars())
                .chain("ab cd".chars().skip(offset))
                .collect();
            assert_eq!(job.layout_job().text, drawn);
            assert_eq!(job.rises().len(), job.layout_job().sections.len());
            let mut end = 0;
            for section in &job.layout_job().sections {
                assert_eq!(section.byte_range.start.0, end, "offset {offset}");
                end = section.byte_range.end.0;
            }
            assert_eq!(end, drawn.len());
            let tab = job.tab_char(0).expect("the tab");
            assert_eq!(drawn.chars().nth(tab), Some(' '), "offset {offset}");

            let format = job
                .layout_job()
                .sections
                .iter()
                .zip(job.rises())
                .find(|(s, _)| &drawn[s.byte_range.start.0..s.byte_range.end.0] == "にほ")
                .expect("a section of its own");
            let after_big = offset > 3;
            assert_eq!(format.0.format == big, after_big, "offset {offset}");
            assert_eq!(*format.1 > 0.0, after_big, "offset {offset}");

            let (_, map) = job.into_parts();
            assert_eq!(map.composed(), Some(offset..offset + 2));
            assert_eq!(map.model_len(), 5);
            for at in 0..=5 {
                let after = if at > offset { 2 } else { 0 };
                assert_eq!(map.to_galley(at), at + after, "{at} of {offset}");
                assert_eq!(map.to_model(at + after), at, "{at} of {offset}");
            }
        }
    }

    #[test]
    fn text_is_composed_in_an_empty_paragraph() {
        let mut job = ParagraphJob::default();
        job.atom(" ", 0, TextFormat::default());
        job.compose(0, "に");
        assert_eq!(job.layout_job().text, "に ");
        let (_, map) = job.into_parts();
        assert_eq!(map.composed(), Some(0..1));
        assert_eq!(map.to_galley(0), 0);
        assert_eq!(map.to_model(2), 0);
    }

    #[test]
    fn text_already_in_the_job_is_the_model_s() {
        let mut layout = egui::text::LayoutJob::default();
        layout.append("abc", 0.0, TextFormat::default());
        let mut job = ParagraphJob::new(layout);
        job.text("de", TextFormat::default());
        let (_, map) = job.into_parts();
        assert_eq!(map.model_len(), 5);
        assert_eq!(map.to_galley(4), 4);
    }
}
