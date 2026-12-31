//! How many words and characters the paragraphs under a root hold, summed one
//! paragraph at a time so that no word runs across a paragraph's end.
//
// Author: David M. Anderson
// Built with AI assistance (Claude, Anthropic)

use std::collections::HashMap;

use odox_core::words::{Count, count};
use odox_core::{Element, edit};

use crate::flow_model::paragraph_paths;

/// The paragraphs under a root and how much text each holds. Read again after
/// an edit, it counts only the paragraphs whose text it has not counted.
#[derive(Default)]
pub struct Counts {
    paths: Vec<Vec<usize>>,
    each: Vec<Count>,
    known: HashMap<String, Count>,
    whole: Count,
}

impl Counts {
    /// Count the paragraphs under a root as they are now.
    pub fn read(&mut self, root: &Element) {
        let before = std::mem::take(&mut self.known);
        self.paths = paragraph_paths(root);
        self.each.clear();
        for path in &self.paths {
            let text = root.at(path).map(edit::text).unwrap_or_default();
            let known = self.known.get(&text).or_else(|| before.get(&text)).copied();
            let one = known.unwrap_or_else(|| count(&text));
            self.each.push(one);
            self.known.entry(text).or_insert(one);
        }
        self.whole = self.each.iter().copied().fold(Count::default(), add);
    }

    /// The words and characters of every paragraph.
    pub fn whole(&self) -> Count {
        self.whole
    }

    /// The words and characters between two places in the paragraphs last
    /// read from a root, each a paragraph's path and a character offset in its
    /// flat text, in either order.
    pub fn between(
        &self,
        root: &Element,
        one: (&[usize], usize),
        other: (&[usize], usize),
    ) -> Count {
        let place = |(path, offset): (&[usize], usize)| {
            self.paths
                .iter()
                .position(|p| p == path)
                .map(|index| (index, offset))
        };
        let (Some(one), Some(other)) = (place(one), place(other)) else {
            return Count::default();
        };
        let (start, end) = if one <= other {
            (one, other)
        } else {
            (other, one)
        };
        let piece = |index: usize, from: usize, to: usize| {
            let text = root.at(&self.paths[index]).map(edit::text);
            let text = text.unwrap_or_default();
            count(&text.chars().take(to).skip(from).collect::<String>())
        };
        if start.0 == end.0 {
            return piece(start.0, start.1, end.1);
        }
        self.each[start.0 + 1..end.0]
            .iter()
            .copied()
            .chain([piece(start.0, start.1, usize::MAX), piece(end.0, 0, end.1)])
            .fold(Count::default(), add)
    }
}

fn add(total: Count, one: Count) -> Count {
    Count {
        words: total.words + one.words,
        characters: total.characters + one.characters,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use odox_core::{Ns, Package};

    fn read(name: &str) -> Vec<u8> {
        std::fs::read(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../corpus/libreoffice")
                .join(name),
        )
        .expect("the corpus document")
    }

    fn counts(root: &Element) -> Counts {
        let mut counts = Counts::default();
        counts.read(root);
        counts
    }

    #[test]
    fn corpus_counts_match_libreoffice_where_it_counts_by_the_same_rule() {
        for name in ["tabs.odt", "directions.odt"] {
            let bytes = read(name);
            let meta = Package::read(&bytes)
                .and_then(|p| p.xml("meta.xml"))
                .expect("its metadata");
            let statistic = meta
                .child(&Ns::Office, "meta")
                .and_then(|m| m.child(&Ns::Meta, "document-statistic"))
                .expect("LibreOffice's statistics");
            let document = odox_core::doc::TextDocument::read(&bytes).expect("it reads");
            let libreoffice = Count {
                words: statistic
                    .attr_usize(&Ns::Meta, "word-count")
                    .expect("words"),
                characters: statistic
                    .attr_usize(&Ns::Meta, "character-count")
                    .expect("characters"),
            };
            assert_eq!(
                counts(document.body().expect("a body")).whole(),
                libreoffice,
                "{name}"
            );
        }
    }

    #[test]
    fn text_odt_counts_by_word_boundaries_not_by_libreoffice_rule() {
        let document = odox_core::doc::TextDocument::read(&read("text.odt")).expect("it reads");
        assert_eq!(
            counts(document.body().expect("a body")).whole(),
            Count {
                words: 79,
                characters: 465
            }
        );
    }

    #[test]
    fn a_selection_counts_from_its_start_to_its_end_in_either_order() {
        let document = odox_core::doc::TextDocument::read(&read("text.odt")).expect("it reads");
        let body = document.body().expect("a body");
        let counts = counts(body);
        let paths = &counts.paths;
        let within = Count {
            words: 1,
            characters: 10,
        };
        assert_eq!(
            counts.between(body, (&paths[1], 2), (&paths[1], 12)),
            within
        );
        let across = Count {
            words: 3,
            characters: 14,
        };
        assert_eq!(
            counts.between(body, (&paths[3], 7), (&paths[2], 15)),
            across
        );
    }

    #[test]
    fn a_selection_over_whole_paragraphs_counts_those_between_its_ends() {
        let document = odox_core::doc::TextDocument::read(&read("text.odt")).expect("it reads");
        let body = document.body().expect("a body");
        let counts = counts(body);
        let last = counts.paths.len() - 1;
        assert!(last > 2);
        assert_eq!(
            counts.between(
                body,
                (&counts.paths[0], 0),
                (&counts.paths[last], usize::MAX)
            ),
            counts.whole()
        );
    }

    #[test]
    fn counts_read_again_after_an_edit_are_the_counts_read_afresh() {
        let bytes = read("text.odt");
        let mut document = odox_core::doc::TextDocument::read(&bytes).expect("it reads");
        let path = document.body_path().expect("a body");
        let mut kept = counts(document.body().expect("a body"));
        let before = kept.whole();
        let root = document.document.content.at_mut(&path).expect("the body");
        let first = kept.paths[1].clone();
        let paragraph = root.at_mut(&first).expect("a paragraph");
        paragraph
            .children
            .push(odox_core::Node::Text(" and four words more".to_owned()));
        let body = document.body().expect("a body");
        kept.read(body);
        assert_eq!(kept.whole().words, before.words + 4);
        let fresh = counts(body);
        assert_eq!(kept.whole(), fresh.whole());
        assert_eq!(kept.each, fresh.each);
    }
}
