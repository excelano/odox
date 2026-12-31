//! A text document laid out onto pages: its body read into blocks the way the
//! window reads it, laid out at the width of its first page style and filled
//! into pages of that style's size. DESIGN.md §12.
//
// Author: David M. Anderson
// Built with AI assistance (Claude, Anthropic)

use std::collections::{HashMap, VecDeque};

use odox_core::Length;
use odox_core::doc::TextDocument;

use odox_core::doc::PageFields;

use crate::bands::{Bands, Regions};
use crate::fonts::Faces;
use crate::layout::{self, Layout, Piece};
use crate::model::{self, Block};
use crate::{Exported, Options, Page, Refusal};

impl std::error::Error for Refusal {}

/// The figures an export would draw that say nothing in place of their
/// picture, as paths from the content root: what has to be described, or
/// marked decorative, before the document can be exported.
pub fn undescribed(document: &TextDocument) -> Vec<Vec<usize>> {
    let mut found = Vec::new();
    model::undescribed(&blocks(document, None), &mut found);
    found
}

fn blocks(document: &TextDocument, today: Option<(i64, i64, i64)>) -> Vec<Block> {
    match (document.body(), document.body_path()) {
        (Some(body), Some(path)) => model::read_text(&document.document, body, path, today),
        _ => Vec::new(),
    }
}

/// Export a text document as PDF/UA-1.
///
/// # Errors
///
/// A figure says nothing in place of its picture, a font or a character
/// cannot be embedded, or the writer refused what it was given.
pub fn export(document: &TextDocument, options: &Options) -> Result<Exported, Refusal> {
    let missing = undescribed(document);
    if !missing.is_empty() && !options.accept_shortfalls {
        return Err(Refusal::Undescribed(missing));
    }
    let mut faces = Faces::accepting_missing(options.accept_shortfalls);
    let laid = lay_out(document, options, &mut faces)?;
    crate::write(
        laid,
        faces,
        &crate::About {
            title: crate::title(&document.document, options),
            language: crate::language(&document.document, "paragraph")
                .unwrap_or_else(|| options.language.clone()),
            creator: crate::creator(options, "Odox Text"),
            undescribed: missing.len(),
        },
    )
}

/// The document on pages, each item where it is drawn, and the headings the
/// outline lists.
fn lay_out(
    document: &TextDocument,
    options: &Options,
    faces: &mut Faces,
) -> Result<crate::Laid, Refusal> {
    let mut blocks = blocks(document, Some(options.today));
    for _ in 0..FILLS {
        let (laid, found) = lay_out_blocks(document, options, faces, &blocks)?;
        if !model::fill_page_fields(&mut blocks, &found, laid.pages.len()) {
            return Ok(laid);
        }
    }
    lay_out_blocks(document, options, faces, &blocks).map(|(laid, _)| laid)
}

/// The page each page field is on, by its paragraph and its place there.
type FieldPages = HashMap<(usize, usize), usize>;

/// How many times at most a document's page fields are filled in and its
/// pages laid out again, filling a number in moving the lines after it.
const FILLS: usize = 4;

/// Lay blocks out on pages, answering also the page, from one, that each page
/// field is on.
fn lay_out_blocks(
    document: &TextDocument,
    options: &Options,
    faces: &mut Faces,
    blocks: &[Block],
) -> Result<(crate::Laid, FieldPages), Refusal> {
    let page = document.page_layout();
    let margin = |length: Option<Length>| length.map_or(0.0, Length::points);
    let (left, right) = (margin(page.margin.left), margin(page.margin.right));
    let (page_width, page_height) = (page.width.points(), page.height.points());
    let body_width = (page_width - left - right).max(72.0);
    let title = crate::title(&document.document, options);
    let fields = |page: usize, pages: usize| PageFields {
        page,
        pages,
        sheet: None,
        title: &title,
        today: options.today,
    };

    let mut layout = Layout::new(faces, 0.0);
    let bands = Bands::new(
        &mut layout,
        &document.document,
        document.master_page(),
        &page,
        Regions::Own,
        &fields(1, 1),
    )?;
    let top = margin(page.margin.top) + bands.above();
    let bottom = page_height - margin(page.margin.bottom) - bands.below();
    let body_height = (bottom - top).max(72.0);
    layout.page_height = body_height;
    let mut pieces = Vec::new();
    layout.blocks(blocks, left, body_width, None, &mut pieces)?;

    let mut headings = Vec::new();
    let mut found = HashMap::new();
    let placed = paginate(pieces, body_height, &layout::foot_rule(left, body_width));
    let count = placed.len();
    let mut pages = Vec::with_capacity(count);
    for (index, placed) in placed.into_iter().enumerate() {
        let mut page = Page::new(page_width, page_height);
        for (y, piece) in placed {
            let y = top + y;
            for field in &piece.fields {
                found.entry(*field).or_insert(index + 1);
            }
            if let Some((level, title)) = piece.heading {
                headings.push((level, title, index, y));
            }
            page.items
                .extend(piece.items.into_iter().map(|item| (y, item)));
        }
        page.items
            .extend(bands.draw(&mut layout, &fields(index + 1, count), (top, bottom))?);
        pages.push(page);
    }
    let tree = layout.tree;
    Ok((
        crate::Laid {
            pages,
            tree,
            headings,
        },
        found,
    ))
}

/// Fill pages with pieces, each placed at its top within the page's body.
///
/// A piece goes on the page it fits on. One that asks for a new page, one
/// that does not fit, and one that has to stay with the piece after it where
/// the two do not fit together, begins the next page, below the header rows
/// of the table it is a row of. Only a piece taller than a whole page is cut.
fn paginate(pieces: Vec<Piece>, body: f32, rule: &Piece) -> Vec<Vec<(f32, Piece)>> {
    let mut pages = Vec::new();
    let mut page = Filling::default();
    let mut queue: VecDeque<Piece> = pieces.into();
    while let Some(mut piece) = queue.pop_front() {
        let notes: f32 = piece.footnotes.iter().map(|note| note.height).sum();
        let ruled = if notes > 0.0 && page.foot.is_empty() {
            rule.height
        } else {
            0.0
        };
        if !page.pieces.is_empty() {
            let room = body - page.foot_height() - notes - ruled;
            let fits = page.y + piece.before + piece.height <= room;
            let together = match queue.front().filter(|_| piece.keep_with_next) {
                Some(next) => piece.before + piece.height + piece.after + next.before + next.height,
                None => 0.0,
            };
            // A run that has to stay together and is taller than a page is
            // let go, since no page could hold it.
            let kept = together > body || page.y + together <= room;
            if piece.page_before || !fits || !kept {
                let carried = page.finish(&mut pages, body, rule);
                page.start(carried, piece.repeat.as_deref(), body, rule);
            }
        }
        let gap = if page.pieces.is_empty() {
            0.0
        } else {
            piece.before
        };
        let room = body - page.foot_height();
        if page.y + gap + piece.height > room {
            // Taller than what an empty page has room for: cut it there and
            // carry the rest on.
            let (above, below) = layout::split(piece, (room - page.y - gap).max(1.0));
            queue.push_front(below);
            piece = above;
        }
        page.y += gap;
        let next = page.y + piece.height + piece.after;
        let footnotes = std::mem::take(&mut piece.footnotes);
        page.pieces.push((page.y, piece));
        page.y = next;
        for note in footnotes {
            page.add_note(note, body, rule);
        }
        if page.y > body - page.foot_height() && !queue.is_empty() {
            let carried = page.finish(&mut pages, body, rule);
            page.start(carried, None, body, rule);
        }
    }
    let mut carried = page.finish(&mut pages, body, rule);
    while !carried.is_empty() {
        let mut page = Filling::default();
        page.start(carried, None, body, rule);
        carried = page.finish(&mut pages, body, rule);
    }
    pages
}

/// A page being filled: the pieces placed down it, how far they reach, the
/// footnotes gathered at its foot, and those that did not fit there.
#[derive(Default)]
struct Filling {
    pieces: Vec<(f32, Piece)>,
    y: f32,
    foot: Vec<Piece>,
    carried: VecDeque<Piece>,
    /// The rule's height, once there are footnotes for it to stand over.
    ruled: f32,
}

impl Filling {
    /// How much of the page's foot its footnotes take, the rule above them
    /// included.
    fn foot_height(&self) -> f32 {
        if self.foot.is_empty() {
            return 0.0;
        }
        self.foot.iter().map(|note| note.height).sum::<f32>() + self.ruled
    }

    /// Take a footnote into the foot where there is room for it under what is
    /// on the page, and carry it on otherwise.
    fn add_note(&mut self, note: Piece, body: f32, rule: &Piece) {
        let ruled = if self.foot.is_empty() {
            rule.height
        } else {
            0.0
        };
        let room = body - self.y - self.foot_height() - ruled;
        if self.carried.is_empty() && note.height <= room {
            self.ruled = rule.height;
            self.foot.push(note);
        } else if self.carried.is_empty() && self.foot.is_empty() && self.pieces.is_empty() {
            // Taller than the foot of an empty page: what fits stays and the
            // rest goes on to the next.
            let (above, below) = layout::split(note, room.max(1.0));
            self.ruled = rule.height;
            self.foot.push(above);
            self.carried.push_back(below);
        } else {
            self.carried.push_back(note);
        }
    }

    /// Begin a page: a table's header rows to repeat, and the footnotes
    /// carried on from the page before at its foot, as far as they fit.
    fn start(
        &mut self,
        carried: VecDeque<Piece>,
        repeat: Option<&Vec<Piece>>,
        body: f32,
        rule: &Piece,
    ) {
        *self = Self::default();
        for row in repeat.into_iter().flatten() {
            self.pieces.push((self.y, row.clone()));
            self.y += row.height;
        }
        for note in carried {
            self.add_note(note, body, rule);
        }
    }

    /// Put the page's footnotes at its foot, below the rule, add the page to
    /// the pages, and answer the footnotes still to come.
    fn finish(
        &mut self,
        pages: &mut Vec<Vec<(f32, Piece)>>,
        body: f32,
        rule: &Piece,
    ) -> VecDeque<Piece> {
        let mut page = std::mem::take(self);
        if !page.foot.is_empty() {
            let mut y = body - page.foot_height();
            page.pieces.push((y, rule.clone()));
            y += rule.height;
            for note in page.foot.drain(..) {
                let height = note.height;
                page.pieces.push((y, note));
                y += height;
            }
        }
        pages.push(page.pieces);
        page.carried
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;

    use super::*;

    fn piece(height: f32) -> Piece {
        Piece {
            height,
            ..Piece::default()
        }
    }

    /// Each page's pieces by height, which is how these tests tell them
    /// apart.
    fn heights(pages: &[Vec<(f32, Piece)>]) -> Vec<Vec<f32>> {
        pages
            .iter()
            .map(|page| page.iter().map(|(_, p)| p.height).collect())
            .collect()
    }

    const RULE: f32 = 10.0;

    fn rule() -> Piece {
        piece(RULE)
    }

    fn cited(height: f32, notes: &[f32]) -> Piece {
        Piece {
            height,
            footnotes: notes.iter().map(|&h| piece(h)).collect(),
            ..Piece::default()
        }
    }

    /// Each page's pieces as (top, height).
    fn placed(pages: &[Vec<(f32, Piece)>]) -> Vec<Vec<(f32, f32)>> {
        pages
            .iter()
            .map(|page| page.iter().map(|(y, p)| (*y, p.height)).collect())
            .collect()
    }

    #[test]
    fn pdf_footnote_on_same_page_as_citation() {
        let pages = paginate(vec![cited(40.0, &[15.0]), piece(20.0)], 100.0, &rule());
        assert_eq!(
            placed(&pages),
            [vec![(0.0, 40.0), (40.0, 20.0), (75.0, RULE), (85.0, 15.0)]]
        );
    }

    #[test]
    fn a_footnote_takes_its_room_from_the_page() {
        let pages = paginate(vec![piece(60.0), cited(20.0, &[15.0])], 100.0, &rule());
        assert_eq!(heights(&pages), [vec![60.0], vec![20.0, RULE, 15.0]]);
    }

    #[test]
    fn a_footnote_taller_than_the_foot_is_cut_and_never_carried_for_ever() {
        let pages = paginate(vec![cited(10.0, &[95.0])], 100.0, &rule());
        let notes: f32 = pages
            .iter()
            .flatten()
            .filter(|(_, p)| p.height != RULE && p.height != 10.0)
            .map(|(_, p)| p.height)
            .sum();
        assert!(pages.len() <= 3, "{} pages", pages.len());
        assert!(
            (notes - 95.0).abs() < 0.01,
            "all of the note is placed: {notes}"
        );
    }

    #[test]
    fn pdf_long_footnote_continues_on_next_page() {
        let pages = paginate(vec![cited(40.0, &[30.0, 30.0, 30.0])], 100.0, &rule());
        assert_eq!(
            heights(&pages),
            [vec![40.0, RULE, 30.0], vec![RULE, 30.0, 30.0]]
        );
    }

    #[test]
    fn pieces_fill_a_page_and_the_next_begins_where_one_does_not_fit() {
        let pages = paginate(vec![piece(40.0), piece(40.0), piece(30.0)], 100.0, &rule());
        assert_eq!(heights(&pages), [vec![40.0, 40.0], vec![30.0]]);
    }

    #[test]
    fn space_above_a_piece_is_dropped_at_the_top_of_a_page() {
        let spaced = Piece {
            before: 50.0,
            ..piece(60.0)
        };
        let pages = paginate(vec![piece(60.0), spaced], 100.0, &rule());
        assert_eq!(pages[1][0].0, 0.0);
    }

    #[test]
    fn a_heading_does_not_end_a_page_without_the_line_after_it() {
        let heading = Piece {
            keep_with_next: true,
            ..piece(20.0)
        };
        let pages = paginate(vec![piece(70.0), heading, piece(20.0)], 100.0, &rule());
        assert_eq!(heights(&pages), [vec![70.0], vec![20.0, 20.0]]);
    }

    #[test]
    fn a_page_break_asked_for_is_taken_but_never_makes_a_blank_page() {
        let breaking = Piece {
            page_before: true,
            ..piece(10.0)
        };
        let pages = paginate(
            vec![breaking.clone(), piece(10.0), breaking],
            100.0,
            &rule(),
        );
        assert_eq!(heights(&pages), [vec![10.0, 10.0], vec![10.0]]);
    }

    #[test]
    fn a_table_that_runs_onto_a_new_page_draws_its_header_again() {
        let header = Rc::new(vec![piece(5.0)]);
        let row = Piece {
            repeat: Some(Rc::clone(&header)),
            ..piece(30.0)
        };
        let pages = paginate(
            vec![piece(5.0), row.clone(), row.clone(), row],
            70.0,
            &rule(),
        );
        assert_eq!(heights(&pages), [vec![5.0, 30.0, 30.0], vec![5.0, 30.0]]);
    }

    #[test]
    fn a_piece_taller_than_a_page_is_cut_across_pages() {
        let pages = paginate(vec![piece(250.0)], 100.0, &rule());
        let total: f32 = heights(&pages).iter().flatten().sum();
        assert_eq!(pages.len(), 3);
        assert!((total - 250.0).abs() < 0.01);
    }

    #[test]
    fn pdf_starts_new_page_at_break() {
        let bytes = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../corpus/libreoffice/text.odt"),
        )
        .expect("the text fixture");
        let mut document = TextDocument::read(&bytes).expect("it reads");
        let options = Options {
            title: "Untitled".to_owned(),
            language: "en-US".to_owned(),
            untitled_slide: "Slide {number}".to_owned(),
            today: (2026, 1, 1),
            creator: None,
            accept_shortfalls: false,
        };
        let pages = |document: &TextDocument| {
            lay_out(document, &options, &mut Faces::new())
                .expect("laid out")
                .pages
                .len()
        };
        assert_eq!(pages(&document), 1);
        let body = document.body_path().expect("a body");
        let heading = document
            .body()
            .expect("a body")
            .elements_indexed()
            .filter(|(_, e)| e.is(&odox_core::Ns::Text, "h"))
            .nth(1)
            .map(|(index, _)| index)
            .expect("a second heading");
        let path = [body.as_slice(), &[heading]].concat();
        let odox_core::Document {
            content, styles, ..
        } = &mut document.document;
        odox_core::edit::insert_page_break(content, &path, 0, styles).expect("broken");
        assert_eq!(pages(&document), 2);
    }

    #[test]
    fn pdf_endnotes_after_body_and_footnotes_at_the_foot() {
        let bytes = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../corpus/libreoffice/text.odt"),
        )
        .expect("the text fixture");
        let mut document = TextDocument::read(&bytes).expect("it reads");
        let body = document.body_path().expect("a body");
        let first = document
            .body()
            .expect("a body")
            .elements_indexed()
            .find(|(_, e)| e.is(&odox_core::Ns::Text, "p"))
            .map(|(index, _)| index)
            .expect("a paragraph");
        let path = [body.as_slice(), &[first]].concat();
        let odox_core::Document {
            content, styles, ..
        } = &mut document.document;
        for (class, said) in [
            (odox_core::edit::NoteClass::Footnote, "At the foot"),
            (odox_core::edit::NoteClass::Endnote, "At the end"),
        ] {
            let at = odox_core::edit::insert_note(content, &path, 1, class, styles).expect("in");
            let note = at[..at.len() - 2].to_vec();
            odox_core::edit::set_note_text(content, &note, said).expect("written");
        }
        let options = Options {
            title: "Untitled".to_owned(),
            language: "en-US".to_owned(),
            untitled_slide: "Slide {number}".to_owned(),
            today: (2026, 1, 1),
            creator: None,
            accept_shortfalls: false,
        };
        let laid = lay_out(&document, &options, &mut Faces::new()).expect("laid out");
        let found = |said: &str| {
            laid.pages.iter().enumerate().find_map(|(page, items)| {
                items.items.iter().find_map(|(y, item)| match item {
                    layout::Item::Text { text, .. } if text.contains(said) => Some((page, *y)),
                    _ => None,
                })
            })
        };
        let (foot_page, foot_y) = found("At the foot").expect("the footnote");
        let (end_page, end_y) = found("At the end").expect("the endnote");
        let (body_page, body_y) = found("Whitespace").expect("the body's last heading");
        assert_eq!(foot_page, 0);
        assert!(
            foot_y > body_y,
            "the footnote is below the body on its page"
        );
        assert!(
            (end_page, end_y) > (body_page, body_y),
            "the endnote is after the body"
        );
    }

    fn with_note_in(holder: &str) -> TextDocument {
        let note = r#"<text:note text:id="ftn1" text:note-class="footnote"><text:note-citation>1</text:note-citation><text:note-body><text:p>Said in the note</text:p></text:note-body></text:note>"#;
        let body = holder.replace("NOTE", note);
        let wrapped = format!(
            r#"<w xmlns:text="urn:oasis:names:tc:opendocument:xmlns:text:1.0" xmlns:table="urn:oasis:names:tc:opendocument:xmlns:table:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0">{body}</w>"#
        );
        let parsed = odox_core::xml::parse(wrapped.as_bytes(), "test").expect("well formed");
        let mut document =
            TextDocument::read(&odox_core::blank::text("en-US")).expect("a blank document");
        let path = document.body_path().expect("a body");
        let body = document.document.content.at_mut(&path).expect("the body");
        body.children = parsed.children;
        document
    }

    fn laid_text(document: &TextDocument) -> String {
        let options = Options {
            title: "Untitled".to_owned(),
            language: "en-US".to_owned(),
            untitled_slide: "Slide {number}".to_owned(),
            today: (2026, 1, 1),
            creator: None,
            accept_shortfalls: false,
        };
        let laid = lay_out(document, &options, &mut Faces::new()).expect("laid out");
        fn texts(item: &layout::Item, into: &mut String) {
            match item {
                layout::Item::Text { text, .. } => into.push_str(text),
                layout::Item::Clipped { item, .. } => texts(item, into),
                _ => {}
            }
        }
        let mut into = String::new();
        for page in &laid.pages {
            for (_, item) in &page.items {
                texts(item, &mut into);
            }
        }
        into
    }

    #[test]
    fn footnotes_in_a_list_item_and_a_table_cell_are_printed() {
        for holder in [
            "<text:list><text:list-item><text:p>Item NOTE</text:p></text:list-item></text:list>",
            "<table:table><table:table-column/><table:table-row><table:table-cell><text:p>Cell NOTE</text:p></table:table-cell></table:table-row></table:table>",
        ] {
            let text = laid_text(&with_note_in(holder));
            assert!(text.contains("note"), "{holder}: {text}");
        }
    }

    #[test]
    fn a_figure_in_a_footnote_is_asked_about() {
        let holder = r#"<text:p>Text<text:note text:id="ftn1" text:note-class="footnote"><text:note-citation>1</text:note-citation><text:note-body><text:p><draw:frame xmlns:draw="urn:oasis:names:tc:opendocument:xmlns:drawing:1.0" xmlns:svg="urn:oasis:names:tc:opendocument:xmlns:svg-compatible:1.0" xmlns:xlink="http://www.w3.org/1999/xlink" svg:width="2cm" svg:height="2cm"><draw:image xlink:href="Pictures/none.png"/></draw:frame></text:p></text:note-body></text:note></text:p>"#;
        let mut document = with_note_in(holder);
        let png = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../packaging/icons/xodt-rounded-512.png"),
        )
        .expect("a picture");
        document.document.package.set_part("Pictures/none.png", png);
        assert_eq!(undescribed(&document).len(), 1);
    }

    #[test]
    fn tracked_changes_are_printed_accepted() {
        let bytes = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../corpus/libreoffice/tracked.odt"),
        )
        .expect("the fixture");
        let text = laid_text(&TextDocument::read(&bytes).expect("it reads"));
        assert!(text.contains("newly added"), "{text}");
        assert!(!text.contains("very"), "{text}");
        assert!(!text.contains("once stood"), "{text}");
    }

    /// What each page of a document lays out as text.
    fn page_texts(document: &TextDocument) -> Vec<String> {
        let options = Options {
            title: "Untitled".to_owned(),
            language: "en-US".to_owned(),
            untitled_slide: "Slide {number}".to_owned(),
            today: (2026, 1, 1),
            creator: None,
            accept_shortfalls: false,
        };
        let laid = lay_out(document, &options, &mut Faces::new()).expect("laid out");
        fn texts(item: &layout::Item, into: &mut String) {
            match item {
                layout::Item::Text { text, .. } => into.push_str(text),
                layout::Item::Clipped { item, .. } => texts(item, into),
                _ => {}
            }
        }
        laid.pages
            .iter()
            .map(|page| {
                let mut into = String::new();
                for (_, item) in &page.items {
                    texts(item, &mut into);
                }
                into
            })
            .collect()
    }

    fn with_page_fields() -> TextDocument {
        let field = r#"<text:p>Here is page <text:page-number text:select-page="current">1</text:page-number> of <text:page-count>1</text:page-count></text:p>"#;
        let filler = "<text:p>Filler line</text:p>".repeat(120);
        with_note_in(&format!("{field}{filler}{field}"))
    }

    #[test]
    fn page_number_in_body_filled_per_page_in_pdf() {
        let pages = page_texts(&with_page_fields());
        assert!(pages.len() >= 3, "{} pages", pages.len());
        let count = pages.len();
        assert!(
            pages[0].contains(&format!("Here is page 1 of {count}")),
            "{}",
            pages[0]
        );
        let last = pages.last().expect("a last page");
        assert!(
            last.contains(&format!("Here is page {count} of {count}")),
            "{last}"
        );
    }

    #[test]
    fn page_count_in_pdf() {
        let pages = page_texts(&with_page_fields());
        let count = pages.len();
        assert!(!pages[0].contains("of 1"), "{}", pages[0]);
        assert!(pages[0].contains(&format!("of {count}")));
    }

    #[test]
    fn what_a_page_field_showed_before_leaves_nothing_in_the_pdf() {
        let pdf = |shown: &str| {
            let field = format!(
                r#"<text:p>Page <text:page-number text:select-page="current">{shown}</text:page-number></text:p>"#
            );
            let options = Options {
                title: "Untitled".to_owned(),
                language: "en-US".to_owned(),
                untitled_slide: "Slide {number}".to_owned(),
                today: (2026, 1, 1),
                creator: None,
                accept_shortfalls: false,
            };
            super::export(&with_note_in(&format!("{field}{}", filler(70))), &options)
                .expect("exported")
                .pdf
        };
        assert!(pdf("1") == pdf("QXZ@%"), "the same file");
    }

    #[test]
    fn page_fields_that_show_their_pages_already_are_not_changed() {
        let document = with_page_fields();
        let mut blocks = super::blocks(&document, None);
        let found = std::collections::HashMap::new();
        assert!(super::model::fill_page_fields(&mut blocks, &found, 3));
        assert!(!super::model::fill_page_fields(&mut blocks, &found, 3));
    }

    fn filler(lines: usize) -> String {
        "<text:p>Filler line</text:p>".repeat(lines)
    }

    #[test]
    fn a_page_field_in_a_table_cell_shows_its_page() {
        let cell = r#"<table:table><table:table-column/><table:table-row><table:table-cell><text:p>Cell page <text:page-number text:select-page="current">1</text:page-number></text:p></table:table-cell></table:table-row></table:table>"#;
        let pages = page_texts(&with_note_in(&format!("{}{cell}", filler(120))));
        let last = pages.len();
        assert!(last >= 3);
        assert!(
            pages[last - 1].contains(&format!("Cell page {last}")),
            "{}",
            pages[last - 1]
        );
    }

    #[test]
    fn a_field_shows_the_page_it_is_on_not_where_its_paragraph_began() {
        let long = format!(
            "<text:p>{} END <text:page-number text:select-page=\"current\">1</text:page-number></text:p>",
            "word ".repeat(900)
        );
        let pages = page_texts(&with_note_in(&format!("{}{long}", filler(40))));
        let last = pages.len();
        assert!(
            pages[last - 1].contains(&format!("END {last}")),
            "{}",
            pages[last - 1]
        );
    }

    #[test]
    fn previous_page_and_roman_numerals_as_libreoffice_writes_them() {
        let fields = r#"<text:p>Was <text:page-number text:select-page="previous">2</text:page-number> now <text:page-number style:num-format="I" text:select-page="current">2</text:page-number> after <text:page-number text:select-page="current" text:page-adjust="5">7</text:page-number>.</text:p>"#;
        let pages = page_texts(&with_note_in(&format!("{}{fields}", filler(70))));
        assert_eq!(pages.len(), 2, "two pages");
        assert!(pages[1].contains("Was 1 now II after ."), "{}", pages[1]);
    }

    #[test]
    fn an_empty_page_field_at_the_start_is_filled() {
        let field = r#"<text:p><text:page-number text:select-page="current"/> leads</text:p>"#;
        let pages = page_texts(&with_note_in(&format!("{}{field}", filler(70))));
        assert!(pages[1].contains("2 leads"), "{}", pages[1]);
    }

    #[test]
    fn a_following_date_in_the_body_shows_today() {
        let date = r#"<text:p>On <text:date text:date-value="2020-01-02">2020-01-02</text:date> and <text:date text:date-value="2020-01-02" text:fixed="true">2020-01-02</text:date></text:p>"#;
        let pages = page_texts(&with_note_in(date));
        assert!(
            pages[0].contains("On 2026-01-01 and 2020-01-02"),
            "{}",
            pages[0]
        );
    }

    #[test]
    fn a_header_row_drawn_again_may_hold_an_empty_cell_or_a_link() {
        let options = Options {
            title: "Untitled".to_owned(),
            language: "en-US".to_owned(),
            untitled_slide: "Slide {number}".to_owned(),
            today: (2026, 1, 1),
            creator: None,
            accept_shortfalls: false,
        };
        let link = r#"<text:a xmlns:xlink="http://www.w3.org/1999/xlink" xlink:href="https://example.com/">Name</text:a>"#;
        let rows = "<table:table-row><table:table-cell><text:p>Row</text:p></table:table-cell></table:table-row>".repeat(100);
        for header in ["", link] {
            let document = with_note_in(&format!(
                "<table:table><table:table-column/><table:table-header-rows><table:table-row><table:table-cell><text:p>{header}</text:p></table:table-cell></table:table-row></table:table-header-rows>{rows}</table:table>"
            ));
            assert!(page_texts(&document).len() > 1, "the table runs on");
            assert!(export(&document, &options).is_ok(), "header {header:?}");
        }
    }

    /// The mark of PDF/UA in a PDF's metadata.
    fn says_pdf_ua(pdf: &[u8]) -> bool {
        pdf.windows(7).any(|bytes| bytes == b"pdfuaid")
    }

    #[test]
    fn what_keeps_a_pdf_from_being_pdf_ua_is_refused_or_reported() {
        let options = |accept_shortfalls| Options {
            title: "Untitled".to_owned(),
            language: "en-US".to_owned(),
            untitled_slide: "Slide {number}".to_owned(),
            today: (2026, 1, 1),
            creator: None,
            accept_shortfalls,
        };
        let plain = with_note_in("<text:p>Body text</text:p>");
        let done = export(&plain, &options(true)).expect("exported");
        assert_eq!(done.shortfalls, []);
        assert!(says_pdf_ua(&done.pdf));

        let glyph = with_note_in("<text:p>Body \u{FDD8} text \u{FDD8}</text:p>");
        assert_eq!(
            export(&glyph, &options(false)).err(),
            Some(Refusal::Glyph('\u{FDD8}'))
        );
        let done = export(&glyph, &options(true)).expect("exported");
        assert_eq!(done.shortfalls, [crate::Shortfall::Glyph('\u{FDD8}')]);
        assert!(!says_pdf_ua(&done.pdf));

        let bytes = std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../corpus/libreoffice/export.odt"),
        )
        .expect("the export fixture");
        let mut picture = TextDocument::read(&bytes).expect("it reads");
        let body = picture.body_path().expect("a body");
        for figure in odox_core::edit::figures(picture.body().expect("a body")) {
            let path = [body.clone(), figure].concat();
            let frame = picture.document.content.at_mut(&path).expect("a frame");
            frame.children.retain(|n| {
                !matches!(n, odox_core::Node::Element(e) if e.is(&odox_core::Ns::Svg, "title") || e.is(&odox_core::Ns::Svg, "desc"))
            });
        }
        let count = undescribed(&picture).len();
        assert!(count > 0);
        assert!(export(&picture, &options(false)).is_err());
        let done = export(&picture, &options(true)).expect("exported");
        assert_eq!(done.shortfalls, [crate::Shortfall::Undescribed(count)]);
        assert!(!says_pdf_ua(&done.pdf));
    }

    #[test]
    fn a_caption_and_code_are_tagged_as_what_they_are() {
        use krilla::tagging::TagKind;
        let options = Options {
            title: "Untitled".to_owned(),
            language: "en-US".to_owned(),
            untitled_slide: "Slide {number}".to_owned(),
            today: (2026, 1, 1),
            creator: None,
            accept_shortfalls: false,
        };
        let tree = |document: &TextDocument| {
            lay_out(document, &options, &mut Faces::new())
                .expect("laid out")
                .tree
        };
        let plain = tree(&with_note_in("<text:p>Body text</text:p>"));
        assert!(!plain.has(|k| matches!(k, TagKind::Caption(_)), None));
        assert!(!plain.has(|k| matches!(k, TagKind::Code(_)), None));

        let mut document = with_note_in(
            r#"<text:p text:style-name="Mine">Table 1</text:p><text:p text:style-name="Preformatted_20_Text">let x = 1;</text:p>"#,
        );
        for (name, parent) in [
            ("Caption", ""),
            ("Mine", "Caption"),
            ("Preformatted_20_Text", ""),
        ] {
            let style = format!(
                r#"<style:style xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0" style:name="{name}" style:family="paragraph" style:parent-style-name="{parent}"/>"#
            );
            let style = odox_core::xml::parse(style.as_bytes(), "test").expect("well formed");
            document.document.styles.add(&style);
        }
        let tagged = tree(&document);
        assert!(tagged.has(|k| matches!(k, TagKind::Caption(_)), None));
        assert!(tagged.has(
            |k| matches!(k, TagKind::Code(_)),
            Some(|k| matches!(k, TagKind::P(_)))
        ));
    }

    #[test]
    fn a_pdf_names_the_program_that_made_it() {
        let document = with_note_in("<text:p>Body text</text:p>");
        for (creator, said) in [(None, "Odox Text"), (Some("waddle".to_owned()), "waddle")] {
            let options = Options {
                title: "Untitled".to_owned(),
                language: "en-US".to_owned(),
                untitled_slide: "Slide {number}".to_owned(),
                today: (2026, 1, 1),
                creator,
                accept_shortfalls: false,
            };
            let pdf = export(&document, &options).expect("exported").pdf;
            assert!(
                pdf.windows(said.len())
                    .any(|bytes| bytes == said.as_bytes()),
                "{said}"
            );
        }
    }

    #[test]
    fn a_header_turned_on_here_is_printed() {
        let mut document = with_note_in("<text:p>Body text</text:p>");
        document.set_header(true).expect("on");
        let path = document.band_path(false).expect("a header");
        let header = document
            .document
            .styles_part
            .as_mut()
            .and_then(|part| part.at_mut(&path))
            .and_then(|header| header.child_mut(&odox_core::Ns::Text, "p"))
            .expect("its paragraph");
        header
            .children
            .push(odox_core::Node::Text("Header words".to_owned()));
        header.self_closing = false;
        let pages = page_texts(&document);
        assert!(pages[0].contains("Header words"), "{}", pages[0]);
    }
}
