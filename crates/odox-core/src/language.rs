//! The languages a text is in. A format states up to three, for Western,
//! Asian and complex-script text, and which one a word is in follows from its
//! letters.

// Author: David M. Anderson
// Built with AI assistance (Claude, Anthropic)

use crate::xml::{Element, Ns};

/// The three kinds of letters a format states a language for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Letters {
    /// Latin, Greek, Cyrillic and every other script not named below.
    Western,
    /// Chinese, Japanese and Korean.
    Asian,
    /// Scripts that read right to left or join and reorder their letters:
    /// Hebrew, Arabic, the Indic scripts, Thai and their neighbours.
    Complex,
}

impl Letters {
    /// Each kind.
    pub const ALL: [Self; 3] = [Self::Western, Self::Asian, Self::Complex];

    /// The kind of a letter.
    #[must_use]
    pub fn of(letter: char) -> Self {
        match u32::from(letter) {
            0x0590..=0x08FF
            | 0x0900..=0x109F
            | 0x1780..=0x18AF
            | 0xA8E0..=0xA8FF
            | 0xFB1D..=0xFDFF
            | 0xFE70..=0xFEFE => Self::Complex,
            0x1100..=0x11FF
            | 0x2E80..=0xA4CF
            | 0xA960..=0xA97F
            | 0xAC00..=0xD7FF
            | 0xF900..=0xFAFF
            | 0xFF00..=0xFFEF
            | 0x1B000..=0x1B16F
            | 0x20000..=0x3FFFF => Self::Asian,
            _ => Self::Western,
        }
    }

    /// The kind of a word, by its first letter.
    #[must_use]
    pub fn of_word(word: &str) -> Self {
        word.chars()
            .find(|c| c.is_alphabetic())
            .map_or(Self::Western, Self::of)
    }
}

/// The language of each kind of letters, as a tag such as `en-US`, `de` or
/// `sr-Latn-RS`. `zxx` is text in no language.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Languages {
    /// From `fo:language`, `fo:script` and `fo:country`.
    pub western: Option<String>,
    /// From `style:language-asian` and its script and country.
    pub asian: Option<String>,
    /// From `style:language-complex` and its script and country.
    pub complex: Option<String>,
}

impl Languages {
    /// The languages a `style:text-properties` states.
    #[must_use]
    pub fn read(properties: &Element) -> Self {
        let tag = |ns: &Ns, [language, script, country]: [&str; 3]| {
            let stated = |ns: &Ns, name| properties.attr(ns, name).filter(|v| *v != "none");
            let mut tag = properties.attr(ns, language)?.to_owned();
            for part in [stated(ns, script), stated(ns, country)]
                .into_iter()
                .flatten()
            {
                tag.push('-');
                tag.push_str(part);
            }
            Some(tag)
        };
        Self {
            western: tag(&Ns::Fo, ["language", "script", "country"]),
            asian: tag(
                &Ns::Style,
                ["language-asian", "script-asian", "country-asian"],
            ),
            complex: tag(
                &Ns::Style,
                ["language-complex", "script-complex", "country-complex"],
            ),
        }
    }

    /// These over a parent's: a language not stated is the parent's.
    #[must_use]
    pub fn over(&self, parent: &Self) -> Self {
        let over =
            |own: &Option<String>, parent: &Option<String>| own.clone().or_else(|| parent.clone());
        Self {
            western: over(&self.western, &parent.western),
            asian: over(&self.asian, &parent.asian),
            complex: over(&self.complex, &parent.complex),
        }
    }

    /// The language text in these letters is in.
    #[must_use]
    pub fn of(&self, letters: Letters) -> Option<&str> {
        match letters {
            Letters::Western => self.western.as_deref(),
            Letters::Asian => self.asian.as_deref(),
            Letters::Complex => self.complex.as_deref(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Languages, Letters};

    #[test]
    fn a_word_is_of_the_kind_of_its_first_letter() {
        for (word, letters) in [
            ("Straße", Letters::Western),
            ("реч", Letters::Western),
            ("한국어", Letters::Asian),
            ("漢字", Letters::Asian),
            ("שלום", Letters::Complex),
            ("سلام", Letters::Complex),
            ("नमस्ते", Letters::Complex),
            ("ภาษา", Letters::Complex),
            ("42", Letters::Western),
        ] {
            assert_eq!(Letters::of_word(word), letters, "{word}");
        }
    }

    fn languages(attributes: &str) -> Languages {
        let xml = format!(
            "<style:text-properties \
             xmlns:style=\"urn:oasis:names:tc:opendocument:xmlns:style:1.0\" \
             xmlns:fo=\"urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0\" {attributes}/>"
        );
        Languages::read(&crate::xml::parse(xml.as_bytes(), "styles.xml").expect("it parses"))
    }

    #[test]
    fn each_kind_of_letters_has_its_language_script_and_country() {
        let read = languages(
            "fo:language=\"sr\" fo:script=\"Latn\" fo:country=\"RS\" \
             style:language-asian=\"ko\" style:country-asian=\"KR\" \
             style:language-complex=\"he\" style:country-complex=\"none\"",
        );
        assert_eq!(read.western.as_deref(), Some("sr-Latn-RS"));
        assert_eq!(read.asian.as_deref(), Some("ko-KR"));
        assert_eq!(read.complex.as_deref(), Some("he"));
    }

    #[test]
    fn a_language_not_stated_is_the_parents() {
        let parent =
            languages("fo:language=\"en\" fo:country=\"US\" style:language-complex=\"ar\"");
        let read = languages("fo:language=\"de\"").over(&parent);
        assert_eq!(read.western.as_deref(), Some("de"));
        assert_eq!(read.asian, None);
        assert_eq!(read.complex.as_deref(), Some("ar"));
    }
}
