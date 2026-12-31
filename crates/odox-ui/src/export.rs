//! File > Export as PDF/UA…: what the export asks before it writes, and what
//! it says after, the same in all three windows.
//!
//! A PDF/UA file says what every picture shows, or that it shows nothing
//! worth saying, so a document with a picture that says neither is asked
//! about first: each such picture is shown with a place for its alternative
//! text and a box to mark it decorative. What is answered goes into the
//! document, as one step to undo, so the next export does not ask again and
//! the document says it too. The PDF is made and written on a thread of its
//! own, from a copy of the document, so the window stays live while it is.
//! DESIGN.md §12.
//
// Author: David M. Anderson
// Built with AI assistance (Claude, Anthropic)

use std::path::{Path, PathBuf};
use std::thread::{self, JoinHandle};

use eframe::egui::{self, Key, Ui};
use odox_core::{Document, Element, Ns, edit};
use odox_pdf::{Exportable, Refusal, Substitution};

use crate::i18n::{fill, reading_language, t};
use crate::print::{HandOver, Printed, temporary_pdf};
use crate::{Editing, Notice, Pictures, replace_file};

/// The export, from the menu to the notice.
#[derive(Default)]
pub struct Export {
    /// Asked for from the menu.
    requested: Option<Request>,
    /// The pictures being asked about, while the question is up.
    asking: Option<Question>,
    /// The pictures shown beside the question.
    pictures: Pictures,
    /// The export being made, once a file has been chosen for it.
    running: Option<Running>,
    notice: Option<Notice>,
    /// What hands a PDF made to print over, where it is not the platform's
    /// own.
    hand_over: Option<HandOver>,
    /// How many prints the window has made, which names each one's folder.
    prints: u32,
}

/// An export on its own thread, and the file it is writing.
struct Running {
    file: String,
    printing: bool,
    worker: JoinHandle<Result<Done, Failure>>,
}

/// What a finished export did: the families it drew in other faces, and,
/// for one made to print, how it was handed over.
struct Done {
    substituted: Vec<Substitution>,
    printed: Option<Printed>,
}

/// Why an export that was started did not end in a file.
enum Failure {
    Refused(Refusal),
    Unwritten(std::io::Error),
    Unprinted(std::io::Error),
}

/// An export asked for, with the file the document was read from, which is
/// where the PDF is offered to go, and whether it is to be printed instead.
struct Request {
    source: Option<PathBuf>,
    printing: bool,
}

/// The pictures an export cannot describe by itself.
struct Question {
    source: Option<PathBuf>,
    answers: Vec<Answer>,
}

/// One picture and what the person has said about it so far.
struct Answer {
    /// Where its frame is, from `office:body`, which an edit to the styles
    /// does not move.
    path: Vec<usize>,
    /// The picture, for showing which one is meant.
    href: Option<String>,
    text: String,
    decorative: bool,
}

impl Answer {
    fn answered(&self) -> bool {
        self.decorative || !self.text.trim().is_empty()
    }
}

impl Export {
    /// The File menu's item.
    pub fn menu(&mut self, ui: &mut Ui, source: Option<&Path>) {
        if crate::mnemonic::button(ui, self.running.is_none(), t("&Export as PDF/UA…")).clicked()
        {
            ui.close();
            self.requested = Some(Request {
                source: source.map(Path::to_path_buf),
                printing: false,
            });
        }
        if crate::mnemonic::button(ui, self.running.is_none(), t("&Print…")).clicked() {
            ui.close();
            self.print(source);
        }
    }

    /// Ask for the document to be printed, from the file it was read from,
    /// whose name the PDF takes; it is printed on the next frame.
    pub fn print(&mut self, source: Option<&Path>) {
        if self.running.is_none() && self.asking.is_none() {
            self.requested = Some(Request {
                source: source.map(Path::to_path_buf),
                printing: true,
            });
        }
    }

    /// Whether the question is up, which the document waits on.
    pub fn asking(&self) -> bool {
        self.asking.is_some()
    }

    /// What the export has to say, once.
    pub fn take_notice(&mut self) -> Option<Notice> {
        self.notice.take()
    }

    /// Carry the export on, on each frame: start it once it has been asked
    /// for, draw the question while it is up, and say how it ended.
    pub fn show<D: Exportable + From<Document> + 'static>(
        &mut self,
        ctx: &egui::Context,
        document: &mut D,
        editing: &mut Editing,
    ) {
        self.follow(ctx);
        let requested = self.requested.take();
        if let Some(Request {
            source,
            printing: true,
        }) = requested
        {
            let stem = stem(source.as_deref());
            let hand_over = self.hand_over.unwrap_or(crate::print::hand_over);
            self.prints += 1;
            let pdf = temporary_pdf(&stem, self.prints);
            self.start(document, pdf, stem, Some(hand_over));
            if let Some(running) = &mut self.running {
                running.file = source.as_deref().and_then(Path::file_name).map_or_else(
                    || t("Untitled").to_owned(),
                    |name| name.to_string_lossy().into_owned(),
                );
            }
        } else if let Some(Request { source, .. }) = requested {
            let content = &document.document().content;
            let body = body_index(content);
            let answers: Vec<Answer> = document
                .undescribed()
                .into_iter()
                .filter_map(|path| {
                    let href = content
                        .at(&path)
                        .and_then(|frame| frame.child(&Ns::Draw, "image"))
                        .and_then(|image| image.attr(&Ns::Xlink, "href"))
                        .map(ToOwned::to_owned);
                    let (first, rest) = path.split_first()?;
                    (Some(*first) == body).then(|| Answer {
                        path: rest.to_vec(),
                        href,
                        text: String::new(),
                        decorative: false,
                    })
                })
                .collect();
            if answers.is_empty() {
                self.write(document, source.as_deref());
            } else {
                self.asking = Some(Question { source, answers });
            }
        }
        let Some(question) = &mut self.asking else {
            return;
        };
        match ask(ctx, question, document.document(), &mut self.pictures) {
            Some(true) => {
                if let Some(question) = self.asking.take() {
                    self.pictures = Pictures::default();
                    match describe(document, &question.answers, editing) {
                        Ok(()) => self.write(document, question.source.as_deref()),
                        Err(reason) => {
                            self.notice = Some(Notice::Problem(fill(
                                t("The pictures could not be described: {reason}"),
                                &[("reason", &reason.to_string())],
                            )));
                        }
                    }
                }
            }
            Some(false) => {
                self.asking = None;
                self.pictures = Pictures::default();
            }
            None => {}
        }
    }

    /// While the export is being made, say so in a corner of the window; once
    /// it is done, what came of it.
    fn follow(&mut self, ctx: &egui::Context) {
        let Some(running) = &self.running else {
            return;
        };
        if !running.worker.is_finished() {
            egui::Area::new(egui::Id::unique("exporting"))
                .anchor(egui::Align2::RIGHT_BOTTOM, egui::vec2(-12.0, -12.0))
                .show(ctx, |ui| {
                    egui::Frame::popup(ui.style()).show(ui, |ui| {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            let doing = if running.printing {
                                t("Printing {file}…")
                            } else {
                                t("Exporting {file}…")
                            };
                            ui.label(fill(doing, &[("file", &running.file)]));
                        });
                    });
                });
            return;
        }
        let Some(Running {
            file,
            worker,
            printing,
        }) = self.running.take()
        else {
            return;
        };
        self.notice = match worker.join() {
            Ok(Ok(Done {
                printed: Some(Printed::Cancelled),
                ..
            })) => None,
            Ok(Ok(Done {
                printed: Some(Printed::Sent),
                ..
            })) => Some(Notice::Done(fill(
                t("Sent {file} to be printed."),
                &[("file", &file)],
            ))),
            Ok(Ok(Done {
                printed: Some(Printed::Opened),
                ..
            })) => Some(Notice::Done(fill(
                t("Opened {file} in the viewer, to print from there."),
                &[("file", &file)],
            ))),
            Ok(Ok(Done { substituted, .. })) => Some({
                let mut said = fill(t("Exported {file} as PDF/UA."), &[("file", &file)]);
                for substitution in &substituted {
                    said.push(' ');
                    said.push_str(&fill(
                        t("{family} may not be embedded, so {used} was used instead."),
                        &[
                            ("family", &substitution.family),
                            ("used", &substitution.used),
                        ],
                    ));
                }
                Notice::Done(said)
            }),
            Ok(Err(Failure::Unwritten(e))) => Some(Notice::Problem(fill(
                t("{file} could not be saved: {reason}"),
                &[("file", &file), ("reason", &e.to_string())],
            ))),
            Ok(Err(Failure::Unprinted(e))) => Some(Notice::Problem(fill(
                t("{file} could not be printed: {reason}"),
                &[("file", &file), ("reason", &e.to_string())],
            ))),
            Ok(Err(Failure::Refused(refusal))) => {
                Some(Notice::Problem(refused(&refusal, printing)))
            }
            Err(_) => Some(Notice::Problem(fill(
                t("The export of {file} stopped before it was finished."),
                &[("file", &file)],
            ))),
        };
    }

    /// Ask where to write the PDF, and start writing it there.
    fn write<D: Exportable + From<Document> + 'static>(
        &mut self,
        document: &D,
        source: Option<&Path>,
    ) {
        let stem = stem(source);
        let mut dialog = rfd::FileDialog::new()
            .add_filter(t("PDF/UA document"), &["pdf"])
            .set_file_name(format!("{stem}.pdf"));
        if let Some(directory) = source.and_then(Path::parent) {
            dialog = dialog.set_directory(directory);
        }
        let Some(target) = dialog.save_file() else {
            return;
        };
        self.start(document, as_pdf(target), stem, None);
    }

    /// Make the PDF from a copy of the document and write it, on a thread of
    /// its own, and answer at once; one made to print is handed over there
    /// too, and draws a picture that says nothing rather than refusing it.
    fn start<D: Exportable + From<Document> + 'static>(
        &mut self,
        document: &D,
        target: PathBuf,
        stem: String,
        print: Option<HandOver>,
    ) {
        let options = odox_pdf::Options {
            title: stem,
            language: reading_language(),
            untitled_slide: t("Slide {number}").to_owned(),
            today: crate::today(),
            creator: None,
            accept_shortfalls: print.is_some(),
        };
        let file = target.file_name().map_or_else(
            || target.display().to_string(),
            |name| name.to_string_lossy().into_owned(),
        );
        let snapshot = document.document().snapshot();
        let worker = thread::spawn(move || {
            let title = options.title.clone();
            let document = D::from(snapshot.into_document());
            let exported = document.export(&options).map_err(Failure::Refused)?;
            if let Some(folder) = target.parent().filter(|_| print.is_some()) {
                std::fs::create_dir_all(folder).map_err(Failure::Unwritten)?;
            }
            replace_file(&target, &exported.pdf).map_err(Failure::Unwritten)?;
            let printed = print
                .map(|hand_over| hand_over(&target, &title))
                .transpose()
                .map_err(Failure::Unprinted)?;
            Ok(Done {
                substituted: exported.substituted,
                printed,
            })
        });
        self.running = Some(Running {
            file,
            printing: print.is_some(),
            worker,
        });
    }
}

/// What the PDF is called and titled: the name of the file the document was
/// read from, without its extension, or Untitled.
fn stem(source: Option<&Path>) -> String {
    source.and_then(Path::file_stem).map_or_else(
        || t("Untitled").to_owned(),
        |stem| stem.to_string_lossy().into_owned(),
    )
}

/// The file chosen to write, with `.pdf` added where it was given no
/// extension.
fn as_pdf(mut target: PathBuf) -> PathBuf {
    if target.extension().is_none() {
        target.set_extension("pdf");
    }
    target
}

/// Where `office:body` is among the content root's children.
fn body_index(content: &Element) -> Option<usize> {
    content
        .elements_indexed()
        .find(|(_, e)| e.is(&Ns::Office, "body"))
        .map(|(index, _)| index)
}

/// What the person reads when an export, or the export a print makes, is
/// refused.
fn refused(refusal: &Refusal, printing: bool) -> String {
    match refusal {
        Refusal::Undescribed(paths) => fill(
            t("{count} pictures still say nothing in place of what they show."),
            &[("count", &paths.len().to_string())],
        ),
        Refusal::Font(family) => fill(
            t("No font for {family} on this computer may be embedded in a PDF."),
            &[("family", family)],
        ),
        Refusal::Glyph(character) => fill(
            t("No font on this computer has the character {character}."),
            &[("character", &character.to_string())],
        ),
        Refusal::Empty if printing => {
            t("There is nothing to print: nothing in the document is shown.").to_owned()
        }
        Refusal::Empty => {
            t("There is nothing to export: nothing in the document is shown.").to_owned()
        }
        Refusal::Writer(reason) => fill(
            t("The PDF could not be written: {reason}"),
            &[("reason", reason)],
        ),
    }
}

/// Draw the question. Answers whether to go on, once the person has said.
fn ask(
    ctx: &egui::Context,
    question: &mut Question,
    document: &odox_core::Document,
    pictures: &mut Pictures,
) -> Option<bool> {
    let mut answer = None;
    egui::Modal::new(egui::Id::unique("export-pictures")).show(ctx, |ui| {
        ui.set_max_width(520.0);
        ui.heading(t("Describe the pictures"));
        ui.label(t(
            "A PDF/UA file says what each picture shows to someone who cannot see it, or that it is decoration and shows nothing they need. These pictures say neither yet.",
        ));
        ui.add_space(8.0);
        egui::ScrollArea::vertical().max_height(360.0).show(ui, |ui| {
            for (index, picture) in question.answers.iter_mut().enumerate() {
                ui.push_id(index, |ui| {
                    ui.horizontal(|ui| {
                        let texture = picture
                            .href
                            .as_deref()
                            .and_then(|href| pictures.get(ctx, document, href));
                        // A slot of one size whatever the picture's shape, so
                        // that the fields beside the pictures line up.
                        let slot = egui::vec2(96.0, 72.0);
                        match texture {
                            Some(texture) => {
                                ui.add_sized(
                                    slot,
                                    egui::Image::new(texture)
                                        .max_size(slot)
                                        .maintain_aspect_ratio(true),
                                );
                            }
                            None => {
                                ui.allocate_space(slot);
                            }
                        }
                        ui.vertical(|ui| {
                            ui.add_enabled(
                                !picture.decorative,
                                egui::TextEdit::singleline(&mut picture.text)
                                    .hint_text(t("What the picture shows"))
                                    .desired_width(340.0),
                            );
                            ui.checkbox(&mut picture.decorative, t("Decoration only"));
                        });
                    });
                });
                ui.separator();
            }
        });
        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let ready = question.answers.iter().all(Answer::answered);
            if ui
                .add_enabled(ready, egui::Button::new(t("Export")))
                .clicked()
            {
                answer = Some(true);
            }
            if ui.button(t("Mark the rest as decoration")).clicked() {
                for picture in &mut question.answers {
                    if picture.text.trim().is_empty() {
                        picture.decorative = true;
                    }
                }
            }
            if ui.button(t("Cancel")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                answer = Some(false);
            }
        });
    });
    answer
}

/// Write the answers into the document, as one step to undo.
fn describe(
    document: &mut impl Exportable,
    answers: &[Answer],
    editing: &mut Editing,
) -> Result<(), odox_core::Refused> {
    let document = document.document_mut();
    let before = document.content.clone();
    let described = answers.iter().try_for_each(|answer| {
        let body = body_index(&document.content).ok_or(odox_core::Refused::NotFound)?;
        let path = [vec![body], answer.path.clone()].concat();
        let odox_core::Document {
            content, styles, ..
        } = &mut *document;
        if answer.decorative {
            edit::set_decorative(content, &path, styles)
        } else {
            edit::set_alternative_text(content, &path, answer.text.trim())
        }
    });
    match described {
        Ok(()) => {
            editing.record_snapshot(before, None);
            Ok(())
        }
        Err(refused) => {
            // Nothing is left half described.
            document.content = before;
            Err(refused)
        }
    }
}

#[cfg(test)]
mod tests {
    use odox_core::doc::TextDocument;

    use super::*;

    fn fixture() -> TextDocument {
        let bytes = std::fs::read(
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus/libreoffice/export.odt"),
        )
        .expect("the export fixture");
        TextDocument::read(&bytes).expect("it reads")
    }

    fn answer(document: &TextDocument, index: usize, text: &str, decorative: bool) -> Answer {
        let path = edit::figures(&document.document.content)[index].clone();
        Answer {
            path: path[1..].to_vec(),
            href: None,
            text: text.to_owned(),
            decorative,
        }
    }

    #[test]
    fn an_export_is_made_on_its_own_thread_and_ends_in_a_notice() {
        let mut document = fixture();
        let target = std::env::temp_dir().join(format!("odox-export-{}.pdf", std::process::id()));
        let _ = std::fs::remove_file(&target);
        let mut export = Export::default();
        // Every picture in the fixture is described, or the export would be
        // refused rather than written.
        let mut editing = Editing::default();
        let answers: Vec<Answer> = (0..edit::figures(&document.document.content).len())
            .map(|index| answer(&document, index, "", true))
            .collect();
        describe(&mut document, &answers, &mut editing).expect("described");

        export.start(&document, target.clone(), "export".to_owned(), None);
        assert!(
            export.running.is_some(),
            "start answers before the export is made"
        );

        let ctx = egui::Context::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while export.notice.is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "the export never finished"
            );
            ctx.run_ui(egui::RawInput::default(), |ui| export.follow(ui.ctx()))
                .textures_delta
                .clear();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(matches!(export.take_notice(), Some(Notice::Done(_))));
        let written = std::fs::read(&target).expect("the PDF was written");
        assert!(written.starts_with(b"%PDF-"));
        std::fs::remove_file(&target).expect("removed");
    }

    #[test]
    fn the_answers_go_into_the_document_as_one_step_to_undo() {
        let mut document = fixture();
        let mut editing = Editing::default();
        let answers = [answer(&document, 0, "  Sales by quarter ", false)];
        describe(&mut document, &answers, &mut editing).expect("described");
        assert!(editing.can_undo());
        let content = &document.document.content;
        let body = body_index(content).expect("a body");
        let frame = content
            .at(&[vec![body], answers[0].path.clone()].concat())
            .expect("the frame");
        assert_eq!(
            edit::description(frame, &document.document.styles),
            edit::Description::Text("Sales by quarter".to_owned())
        );
    }

    #[test]
    fn an_answer_that_cannot_be_written_leaves_the_document_as_it_was() {
        let mut document = fixture();
        let before = document.document.content.clone();
        let mut editing = Editing::default();
        let mut answers = vec![answer(&document, 0, "", true)];
        answers.push(Answer {
            path: vec![0, 0],
            href: None,
            text: "a heading is not a picture".to_owned(),
            decorative: false,
        });
        assert!(describe(&mut document, &answers, &mut editing).is_err());
        assert_eq!(document.document.content, before);
        assert!(!editing.can_undo());
    }

    #[test]
    fn the_pdf_is_named_after_the_document_and_given_its_extension() {
        assert_eq!(
            stem(Some(Path::new("/home/me/Report.final.odt"))),
            "Report.final"
        );
        assert_eq!(stem(None), "Untitled");
        assert_eq!(
            as_pdf(PathBuf::from("/tmp/out")),
            PathBuf::from("/tmp/out.pdf")
        );
        assert_eq!(
            as_pdf(PathBuf::from("/tmp/out.PDF")),
            PathBuf::from("/tmp/out.PDF")
        );
    }

    #[test]
    fn a_picture_is_answered_by_words_or_by_marking_it_decoration() {
        assert!(!answer_with("", false).answered());
        assert!(!answer_with("   ", false).answered());
        assert!(answer_with("A chart", false).answered());
        assert!(answer_with("", true).answered());
    }

    fn answer_with(text: &str, decorative: bool) -> Answer {
        Answer {
            path: Vec::new(),
            href: None,
            text: text.to_owned(),
            decorative,
        }
    }

    #[test]
    fn an_empty_document_printed_is_told_as_a_print() {
        let told = refused(&Refusal::Empty, true);
        assert!(told.contains("print"), "{told}");
        assert!(!told.contains("export"), "{told}");
    }

    #[test]
    fn a_refusal_is_told_in_words_that_say_what_stopped_it() {
        let told = [
            refused(&Refusal::Undescribed(vec![vec![0], vec![1]]), false),
            refused(&Refusal::Font("Fancy Sans".to_owned()), false),
            refused(&Refusal::Glyph('\u{1F600}'), false),
            refused(&Refusal::Empty, false),
            refused(&Refusal::Writer("no room".to_owned()), false),
        ];
        assert!(told[0].starts_with('2'), "{}", told[0]);
        assert!(told[1].contains("Fancy Sans"));
        assert!(told[2].contains('\u{1F600}'));
        assert!(told[3].contains("nothing"));
        assert!(told[4].contains("no room"));
    }

    /// One frame of the export, with the keys given pressed in it.
    fn frame(export: &mut Export, document: &mut TextDocument, keys: &[Key]) {
        let ctx = egui::Context::default();
        let events = keys
            .iter()
            .map(|&key| egui::Event::Key {
                key,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: egui::Modifiers::NONE,
            })
            .collect();
        let input = egui::RawInput {
            events,
            ..egui::RawInput::default()
        };
        let mut editing = Editing::default();
        ctx.run_ui(input, |ui| export.show(ui.ctx(), document, &mut editing))
            .textures_delta
            .clear();
    }

    #[test]
    fn an_export_of_undescribed_pictures_asks_about_each_and_escape_puts_the_question_away() {
        let mut document = fixture();
        let chart = edit::figures(&document.document.content)[0].clone();
        document
            .document
            .content
            .at_mut(&chart)
            .expect("the chart")
            .children
            .retain(|n| !matches!(n, odox_core::Node::Element(e) if e.is(&Ns::Svg, "title")));
        let undescribed = document.undescribed().len();
        assert_eq!(undescribed, 1, "the chart says nothing now");
        let mut export = Export {
            requested: Some(Request {
                source: Some(PathBuf::from("/home/me/export.odt")),
                printing: false,
            }),
            ..Export::default()
        };
        frame(&mut export, &mut document, &[]);
        assert!(export.asking());
        let question = export.asking.as_ref().expect("asked");
        assert_eq!(question.answers.len(), undescribed);
        assert!(question.answers.iter().all(|answer| answer.href.is_some()));
        let body = body_index(&document.document.content).expect("a body");
        for (answer, path) in question.answers.iter().zip(document.undescribed()) {
            assert_eq!([vec![body], answer.path.clone()].concat(), path);
        }

        frame(&mut export, &mut document, &[Key::Escape]);
        assert!(!export.asking());
        assert!(export.running.is_none(), "nothing was exported");
        assert_eq!(document.undescribed().len(), undescribed);
    }

    fn handed(pdf: &Path, title: &str) -> std::io::Result<Printed> {
        let written = std::fs::read(pdf)?;
        assert!(written.starts_with(b"%PDF-"), "a PDF was handed over");
        assert_eq!(title, "export");
        Ok(Printed::Sent)
    }

    #[test]
    fn print_export_never_asks_about_pictures() {
        let mut document = fixture();
        let chart = edit::figures(&document.document.content)[0].clone();
        document
            .document
            .content
            .at_mut(&chart)
            .expect("the chart")
            .children
            .retain(|n| !matches!(n, odox_core::Node::Element(e) if e.is(&Ns::Svg, "title")));
        assert_eq!(
            document.undescribed().len(),
            1,
            "the chart says nothing now"
        );
        let mut export = Export {
            hand_over: Some(handed),
            ..Export::default()
        };
        export.print(Some(Path::new("/home/me/export.odt")));
        frame(&mut export, &mut document, &[]);
        assert!(!export.asking(), "printing asks nothing");
        let ctx = egui::Context::default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(120);
        while export.notice.is_none() {
            assert!(
                std::time::Instant::now() < deadline,
                "the print never finished"
            );
            ctx.run_ui(egui::RawInput::default(), |ui| export.follow(ui.ctx()))
                .textures_delta
                .clear();
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(
            matches!(export.take_notice(), Some(Notice::Done(_))),
            "the print was handed over"
        );
        let _ = std::fs::remove_dir_all(
            std::env::temp_dir().join(format!("odox-print-{}", std::process::id())),
        );
    }
}
