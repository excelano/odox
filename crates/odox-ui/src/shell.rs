//! The window around a document: opening one, saving it, saying what went
//! wrong, and the menu and keys that are the same in all three applications.
//!
//! The shell owns every read from and write to the disk. A view is handed
//! bytes and hands bytes back, so the one place that knows a path is here, and
//! so is the one place that asks before throwing changes away.
//
// Author: David M. Anderson
// Built with AI assistance (Claude, Anthropic)

use std::path::{Path, PathBuf};

use eframe::egui::{self, Key, KeyboardShortcut, Modifiers, Ui};
use odox_core::Document;

use crate::arguments::{self, Start};
use crate::edit::{Caret, Editing};
use crate::find::{Options, Replaced};
use crate::find_bar::{FindBar, Replace, Step};
use crate::i18n::{fill, t};
use crate::mnemonic;
use crate::recent::Recent;
use crate::recovery::{Orphan, Recovery};
use crate::settings::Settings;

/// What an application tells the shell about itself.
///
/// The identifiers are not translated: a desktop entry, a window class and a file
/// extension are the same in every language.
pub struct Product {
    /// The binary's name, which is also the `.desktop` entry's basename and the
    /// Wayland application id. The compositor matches the three to find the
    /// window's icon, so they have to agree.
    pub id: &'static str,
    /// The file extension the application opens.
    pub extension: &'static str,
    /// What the file dialog and the empty window call that kind of file.
    ///
    /// The English, which is the message id: it is looked up through [`t`] where
    /// it is shown, because a `Product` is built before `run` puts a catalogue in
    /// force and a translation looked up here would be the English every time.
    pub format: &'static str,
    /// The application's icon directory, for the one platform with no other way
    /// to give a window its icon.
    ///
    /// Windows takes a window's icon from a resource compiled into the
    /// executable, and there is no resource compiler in this build, so the file
    /// travels in the binary instead. Empty everywhere else, and empty in a
    /// build made from a published crate, where the file is not there to stage:
    /// see each application's `build.rs`.
    pub icon: &'static [u8],
}

/// What the shell needs from the view that draws a particular format.
pub trait View {
    /// Take a document's bytes. The path is for the window's title and for
    /// reloading, and is never read from here: this is given the bytes.
    ///
    /// The context is for the work a new document makes necessary before it can
    /// be drawn — loading the font faces its styles name, which rebuilds egui's
    /// glyph atlas and so belongs to opening rather than to drawing.
    ///
    /// # Errors
    ///
    /// A message to show the person, already translated.
    fn open(&mut self, ctx: &egui::Context, bytes: &[u8], path: &Path) -> Result<(), String>;

    /// A new document of the view's kind, with nothing in it, for a person
    /// who reads `language`: what File > New opens.
    fn blank(&self, language: &str) -> Vec<u8>;

    /// A blank document was just opened, for a person to begin writing in:
    /// the caret goes where they begin, for a view that has one.
    fn begin(&mut self) {}

    /// Forget the document.
    fn close(&mut self);

    /// Whether a document is open.
    fn is_open(&self) -> bool;

    /// What the document calls itself, for the window's title.
    fn title(&self) -> Option<String>;

    /// The document, for saving and for undo. `None` while nothing is open.
    fn document_mut(&mut self) -> Option<&mut Document>;

    /// The content tree was replaced under the document, by undo or redo.
    /// A view that derives anything from the tree rebuilds it here.
    fn reindex(&mut self) {}

    /// Where the caret is, for a view that has one, so that an undo can
    /// bring it back there.
    fn caret(&self) -> Option<Caret> {
        None
    }

    /// Put the caret where an undo or a redo says it was, after
    /// [`Self::reindex`].
    fn restore_caret(&mut self, _caret: Caret) {}

    /// Draw the view's own menus, after Edit: each a `menu_button` of its
    /// own. A command chosen is kept by the view and applied when it next
    /// draws its page, where the document and the editing state are.
    fn menus(&mut self, _ui: &mut Ui, _editing: &Editing) {}

    /// Whether the view is showing the document full screen and nothing else,
    /// as a slideshow does: the shell takes its menu, its panels and its keys
    /// away until it is not.
    fn presenting(&self) -> bool {
        false
    }

    /// Look for text in the document and keep what is found, to draw
    /// highlighted; an empty query forgets the search. Answers how many
    /// matches there are. Asked again whenever the query or the text changes,
    /// and the current match is kept if there are still that many.
    fn find(&mut self, _query: &str, _options: Options) -> usize {
        0
    }

    /// Whether the search bar offers to replace: where the document can be
    /// changed now.
    fn can_replace(&self, _editing: &Editing) -> bool {
        false
    }

    /// Replace the current match, or every match, with a text, as one step to
    /// undo, and answer how many were replaced and how many left alone.
    fn replace(&mut self, _with: &str, _all: bool, _editing: &mut Editing) -> Replaced {
        Replaced::default()
    }

    /// Make one of the matches the current one, and bring it into view.
    fn show_match(&mut self, _index: usize) {}

    /// Draw the document. The shell has already put a scroll area or a panel
    /// around whatever this needs. The editing state says whether edit mode is
    /// on and takes the snapshot an edit records before it changes the tree.
    fn central(&mut self, ui: &mut Ui, zoom: &mut Zoom, editing: &mut Editing);

    /// Whether the document has anything to put beside it: an outline, a
    /// slide list. Only then does the View menu offer the side panel.
    fn has_side(&self) -> bool {
        false
    }

    /// Whether the document has text to draw formatting marks over. Only
    /// then does the View menu offer them and Ctrl+F10 turn them on.
    fn has_formatting_marks(&self) -> bool {
        false
    }

    /// Draw the panel beside the document, when `has_side` says there is one.
    fn side(&mut self, _ui: &mut Ui) {}

    /// Whether a window opens with the side panel showing.
    fn side_at_start(&self) -> bool {
        true
    }

    /// Whether the view fits the document to the window until zoomed by hand.
    fn fits(&self) -> bool {
        false
    }

    /// Add the application's own items to the View menu.
    fn view_menu(&mut self, _ui: &mut Ui) {}

    /// Add the application's own items to the File menu, after saving: what
    /// the document can be written out as. Given the file the document was
    /// read from, which is where such a file is offered to go.
    fn file_menu(&mut self, _ui: &mut Ui, _path: Option<&Path>) {}

    /// Print the document, read from the file given, as File > Print does.
    fn print(&mut self, _path: Option<&Path>) {}

    /// Something the view has to tell the person, for the bar at the foot of
    /// the window, once.
    fn take_notice(&mut self) -> Option<Notice> {
        None
    }
}

/// A message a view hands the window to show at its foot.
pub enum Notice {
    /// Something finished, and what came of it.
    Done(String),
    /// Something could not be done, and why.
    Problem(String),
}

/// The window: chrome, keys, errors, and one view inside it.
pub struct Shell<V: View> {
    view: V,
    product: Product,
    path: Option<PathBuf>,
    error: Option<String>,
    /// What the view last said had finished, until it is dismissed.
    notice: Option<String>,
    /// Set when a document was opened during a frame, cleared at the end of it.
    ///
    /// See the comment where it is read in [`eframe::App::ui`].
    settling: bool,
    zoom: Zoom,
    show_side: bool,
    editing: Editing,
    settings: Settings,
    recent: Recent,
    find: FindBar,
    /// The title the window was last given.
    titled: String,
    /// Where the last frame told an input method the caret is.
    ime: Option<egui::output::IMEOutput>,
    /// Whether the window has been made to fill the screen for a slideshow.
    screen: Screen,
    /// What was asked for while the document had unsaved changes, waiting on
    /// the person's answer.
    pending: Option<Pending>,
    /// The person has answered that the window may close, so the next request
    /// to close it is not asked about again.
    closing: bool,
    /// Where the unsaved changes are kept while the window runs, where the
    /// platform's data directory could be had.
    recovery: Option<Recovery>,
    /// Why recovery could not start, until it is said.
    unkept: Option<String>,
    /// The revision last kept there, and when.
    kept: (Option<u64>, std::time::Instant),
    /// Changes windows that stopped left behind, offered one at a time.
    orphans: Vec<Orphan>,
}

/// How often unsaved changes are kept.
const KEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(60);

/// How a write to a file went.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Written {
    Done,
    Failed,
    /// The system did not let it be written there.
    NotPermitted,
}

/// Whether a write was refused for want of permission, or by a file system
/// mounted read-only, which another place chosen in the save dialog may be
/// given.
fn asks_another_place(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::PermissionDenied | std::io::ErrorKind::ReadOnlyFilesystem
    )
}

/// How much of the screen the window has.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Screen {
    Window,
    Full,
}

/// Something that would throw away unsaved changes, held until the person
/// says whether to save them, discard them, or not do it after all.
#[derive(Clone)]
enum Pending {
    AskForAFile,
    Open(PathBuf),
    Reload,
    Close,
    Quit,
}

/// How far a zoom step moves, and the limits.
const ZOOM_STEP: f32 = 1.1;
const ZOOM_MIN: f32 = 0.4;
const ZOOM_MAX: f32 = 4.0;

const PIXELS_PER_POINT: f32 = 96.0 / 72.0;

/// How large the document is drawn: set by a person, or fitted to the window.
pub struct Zoom {
    factor: f32,
    fit: bool,
}

impl Zoom {
    fn new(fit: bool) -> Self {
        Self { factor: 1.0, fit }
    }

    /// Screen pixels per point of the document.
    #[must_use]
    pub fn scale(&self) -> f32 {
        self.factor * PIXELS_PER_POINT
    }

    /// Offer the scale at which the document fills the window, taken while the zoom follows it.
    pub fn fit(&mut self, scale: f32) {
        if self.fit {
            self.factor = (scale / PIXELS_PER_POINT).clamp(ZOOM_MIN, ZOOM_MAX);
        }
    }

    fn set(&mut self, factor: f32) {
        self.factor = factor.clamp(ZOOM_MIN, ZOOM_MAX);
        self.fit = false;
    }

    fn zoom_in(&mut self) {
        self.set(self.factor * ZOOM_STEP);
    }

    fn zoom_out(&mut self) {
        self.set(self.factor / ZOOM_STEP);
    }
}

impl<V: View> Shell<V> {
    /// A window with nothing open.
    pub fn new(product: Product, view: V) -> Self {
        let show_side = view.side_at_start();
        let recent = Recent::load(product.id);
        let zoom = Zoom::new(view.fits());
        let (recovery, unkept) = match Recovery::start(product.id) {
            Ok(recovery) => (Some(recovery), None),
            Err(error) => (None, Some(not_kept(&error.to_string()))),
        };
        let orphans = crate::recovery::orphans(product.id);
        let titled = product.id.to_owned();
        Self {
            view,
            product,
            path: None,
            error: None,
            notice: None,
            settling: false,
            zoom,
            show_side,
            editing: Editing::default(),
            settings: Settings::load(),
            recent,
            find: FindBar::default(),
            titled,
            ime: None,
            screen: Screen::Window,
            pending: None,
            closing: false,
            recovery,
            unkept,
            kept: (None, std::time::Instant::now()),
            orphans,
        }
    }

    /// Whether a document is open with changes no file holds.
    fn unsaved(&self) -> bool {
        self.view.is_open() && self.editing.modified()
    }

    /// Whether a question is up that everything else waits on.
    fn asking(&self) -> bool {
        self.pending.is_some() || !self.orphans.is_empty()
    }

    /// Keep the document's unsaved changes, a minute at most after they
    /// were made, and forget them once there are none.
    fn keep_changes(&mut self, ctx: &egui::Context) {
        let Some(recovery) = &self.recovery else {
            return;
        };
        if !self.unsaved() {
            if self.kept.0.is_some() {
                recovery.clear();
                self.kept.0 = None;
            }
            return;
        }
        let revision = self.editing.revision();
        if self.kept.0 == Some(revision) {
            return;
        }
        let waited = self.kept.1.elapsed();
        if waited < KEEP_EVERY {
            ctx.request_repaint_after(KEEP_EVERY.saturating_sub(waited));
            return;
        }
        let Some(document) = self.view.document_mut() else {
            return;
        };
        recovery.wakes(ctx);
        recovery.save(copy_of(document), self.path.as_deref());
        self.kept = (Some(revision), std::time::Instant::now());
    }

    /// Offer the changes a window that stopped left behind: opened, they are
    /// the file they were made to, unsaved. A window that has a file of its
    /// own lets them go, for the next window that starts with none.
    fn offer_orphan(&mut self, ctx: &egui::Context) {
        if self.path.is_some() || self.unsaved() {
            self.orphans.clear();
        }
        let Some(orphan) = self.orphans.first() else {
            return;
        };
        let file = orphan
            .original
            .as_deref()
            .map_or_else(|| t("Untitled").to_owned(), name_of);
        let mut answer = None;
        egui::Modal::new(egui::Id::unique("recovered")).show(ctx, |ui| {
            ui.label(fill(
                t("{app} stopped before {file} was saved. Open the changes it had?"),
                &[("app", self.product.id), ("file", &file)],
            ));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button(t("Open")).clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
                    answer = Some(true);
                }
                if ui.button(t("Discard")).clicked() {
                    answer = Some(false);
                }
            });
        });
        let Some(open) = answer else {
            return;
        };
        let orphan = self.orphans.remove(0);
        if !open {
            orphan.discard();
            return;
        }
        let opened = match orphan.bytes() {
            Ok(bytes) => self.open_recovered(ctx, &bytes, orphan.original.clone()),
            Err(e) => {
                self.error = Some(fill(
                    t("The changes to {file} could not be read: {reason}"),
                    &[("file", &file), ("reason", &e.to_string())],
                ));
                false
            }
        };
        if opened {
            orphan.discard();
        }
    }

    /// Open recovered bytes; answers whether they opened, as the copy is
    /// kept for another time if not.
    fn open_recovered(
        &mut self,
        ctx: &egui::Context,
        bytes: &[u8],
        original: Option<PathBuf>,
    ) -> bool {
        let shown = original
            .clone()
            .unwrap_or_else(|| PathBuf::from(t("Untitled")));
        match self.view.open(ctx, bytes, &shown) {
            Ok(()) => {
                self.path = original;
                self.error = None;
                self.settling = true;
                self.editing.reset();
                self.editing.mark_unsaved();
                self.editing.on = self.settings.open_in_edit_mode;
                if let Some(recovery) = &self.recovery {
                    let bytes = bytes.to_vec();
                    recovery.save(|| Ok(bytes), self.path.as_deref());
                    recovery.settle();
                    self.kept = (Some(self.editing.revision()), std::time::Instant::now());
                }
                true
            }
            Err(message) => {
                self.error = Some(message);
                false
            }
        }
    }

    /// Open a path, reading it here so that the view never touches the file
    /// system.
    ///
    /// Unconditional: the document that was open is gone. [`Self::request`]
    /// is the way in for anything a person asked for, and it asks first.
    pub fn open(&mut self, ctx: &egui::Context, path: &Path) {
        match std::fs::read(path) {
            Ok(bytes) => match self.view.open(ctx, &bytes, path) {
                Ok(()) => {
                    self.path = Some(path.to_path_buf());
                    self.recent.opened(path);
                    self.error = None;
                    self.settling = true;
                    self.editing.reset();
                    self.editing.on = self.settings.open_in_edit_mode;
                }
                Err(message) => {
                    self.view.close();
                    self.path = None;
                    self.error = Some(message);
                    self.editing.reset();
                }
            },
            Err(e) => {
                self.error = Some(fill(
                    t("{file} could not be read: {reason}"),
                    &[("file", &name_of(path)), ("reason", &e.to_string())],
                ));
            }
        }
    }

    /// Start a new document: in this window when it has none, and otherwise
    /// in a window of its own, which is another of this application.
    fn new_document(&mut self, ctx: &egui::Context) {
        if self.view.is_open() {
            if let Err(e) = crate::instance::start(ctx, arguments::NEW) {
                self.error = Some(fill(
                    t("A new window could not be opened: {reason}"),
                    &[("reason", &e.to_string())],
                ));
            }
            return;
        }
        let bytes = self.view.blank(&crate::i18n::reading_language());
        match self.view.open(ctx, &bytes, Path::new(t("Untitled"))) {
            Ok(()) => {
                self.path = None;
                self.error = None;
                self.settling = true;
                self.editing.reset();
                // A blank document is there to be written in.
                self.editing.on = true;
                self.view.begin();
            }
            Err(message) => self.error = Some(message),
        }
    }

    /// Do something that would lose unsaved changes, or ask first.
    ///
    /// With nothing to lose it is done now. Otherwise it waits on the answer
    /// to the question [`Self::ask_about_changes`] draws, and is done, or not,
    /// from there.
    fn request(&mut self, ctx: &egui::Context, action: Pending) {
        if self.editing.modified() {
            self.pending = Some(action);
        } else {
            self.perform(ctx, action);
        }
    }

    fn perform(&mut self, ctx: &egui::Context, action: Pending) {
        match action {
            Pending::AskForAFile => self.ask_for_a_file(ctx),
            Pending::Open(path) => {
                if self.recent.still_there(&path) {
                    self.open(ctx, &path);
                } else {
                    self.error = Some(fill(
                        t("{file} is no longer there."),
                        &[("file", &name_of(&path))],
                    ));
                }
            }
            Pending::Reload => {
                if let Some(path) = self.path.clone() {
                    self.open(ctx, &path);
                }
            }
            Pending::Close => self.close(),
            Pending::Quit => {
                self.closing = true;
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
        }
    }

    /// File > Open recent: the documents by name, each with its folder on
    /// hover.
    fn open_recent(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        if cfg!(target_os = "macos") {
            return;
        }
        self.recent.refresh();
        let mut picked = None;
        let mut clear = false;
        let any = !self.recent.paths().is_empty();
        mnemonic::menu(ui, any, t("Open &recent"), |ui| {
            for path in self.recent.paths() {
                let folder = path
                    .parent()
                    .map(|folder| folder.display().to_string())
                    .unwrap_or_default();
                if ui.button(name_of(path)).on_hover_text(folder).clicked() {
                    picked = Some(path.clone());
                }
            }
            ui.separator();
            if mnemonic::button(ui, true, t("&Clear the list")).clicked() {
                clear = true;
            }
        });
        if clear {
            ui.close();
            self.recent.clear();
        }
        if let Some(path) = picked {
            ui.close();
            self.request(ctx, Pending::Open(path));
        }
    }

    fn ask_for_a_file(&mut self, ctx: &egui::Context) {
        let file = rfd::FileDialog::new()
            .add_filter(t(self.product.format), &[self.product.extension])
            .pick_file();
        if let Some(path) = file {
            self.open(ctx, &path);
        }
    }

    fn close(&mut self) {
        self.view.close();
        self.path = None;
        self.error = None;
        self.notice = None;
        self.editing.reset();
    }

    /// Write the document over the file it was read from.
    ///
    /// Answers whether it was written, which is what a pending action waits
    /// on: a save that failed is not a reason to go on and close the window.
    ///
    /// A file the system does not let this write, in a folder it may not
    /// write to, on a file system mounted read-only or, on macOS, one the
    /// sandbox no longer has the person's choice of, as after changes are
    /// recovered, is asked about in the save dialog: choosing it there is
    /// that choice.
    fn save(&mut self) -> bool {
        match self.path.clone() {
            Some(path) => match self.write_to(&path) {
                Written::Done => true,
                Written::Failed => false,
                Written::NotPermitted => self.save_as(),
            },
            None => self.save_as(),
        }
    }

    /// Ask where to write the document, and write it there.
    fn save_as(&mut self) -> bool {
        let mut dialog =
            rfd::FileDialog::new().add_filter(t(self.product.format), &[self.product.extension]);
        if let Some(path) = &self.path {
            dialog = dialog.set_file_name(name_of(path));
            if let Some(directory) = path.parent() {
                dialog = dialog.set_directory(directory);
            }
        } else {
            dialog = dialog.set_file_name(format!("{}.{}", t("Untitled"), self.product.extension));
        }
        let Some(mut path) = dialog.save_file() else {
            return false;
        };
        // A name typed without an extension gets the format's, because the
        // desktop finds the application by the extension and a file without
        // one opens nowhere.
        if path.extension().is_none() {
            path.set_extension(self.product.extension);
        }
        if self.write_to(&path) == Written::Done {
            self.recent.opened(&path);
            self.path = Some(path);
            true
        } else {
            false
        }
    }

    /// Serialize the document, prove it reads back, and put it on disk.
    /// DESIGN.md §11.
    fn write_to(&mut self, path: &Path) -> Written {
        let Some(document) = self.view.document_mut() else {
            return Written::Failed;
        };
        odox_core::edit::follow_dates(
            &mut document.content,
            document.styles_part.as_mut(),
            crate::today(),
            &document.styles,
        );
        let written = document
            .write_verified()
            .map_err(|e| (e.to_string(), false))
            .and_then(|bytes| {
                replace_file(path, &bytes).map_err(|e| (e.to_string(), asks_another_place(&e)))
            });
        match written {
            Ok(()) => {
                self.editing.mark_saved();
                self.error = None;
                Written::Done
            }
            Err((reason, not_permitted)) => {
                self.error = Some(fill(
                    t("{file} could not be saved: {reason}"),
                    &[("file", &name_of(path)), ("reason", &reason)],
                ));
                if not_permitted {
                    Written::NotPermitted
                } else {
                    Written::Failed
                }
            }
        }
    }

    fn undo(&mut self) {
        let caret = self.view.caret();
        if let Some(document) = self.view.document_mut()
            && let Some(caret) = self.editing.undo(document, caret)
        {
            self.after_history(caret);
        }
    }

    fn redo(&mut self) {
        let caret = self.view.caret();
        if let Some(document) = self.view.document_mut()
            && let Some(caret) = self.editing.redo(document, caret)
        {
            self.after_history(caret);
        }
    }

    /// The tree was replaced by undo or redo: the view rebuilds from it, and
    /// the caret goes where the state it returned to had it.
    fn after_history(&mut self, caret: Option<Caret>) {
        self.view.reindex();
        if let Some(caret) = caret {
            self.view.restore_caret(caret);
        }
    }

    /// The window's title: the document's own title, or its file name, marked
    /// when it has changes the file does not.
    fn window_title(&self) -> String {
        let document = self
            .view
            .title()
            .filter(|title| !title.trim().is_empty())
            .or_else(|| self.path.as_deref().map(name_of))
            .or_else(|| self.view.is_open().then(|| t("Untitled").to_owned()));
        let mark = if self.editing.modified() { "*" } else { "" };
        match document {
            Some(name) => format!("{mark}{name} — {}", self.product.id),
            None => self.product.id.to_owned(),
        }
    }

    /// The question a pending action waits on, drawn over the window.
    fn ask_about_changes(&mut self, ctx: &egui::Context) {
        if self.pending.is_none() {
            return;
        }
        let file = self
            .path
            .as_deref()
            .map_or_else(|| t("Untitled").to_owned(), name_of);
        // Save, discard, or neither. `None` until the person answers.
        let mut answer = None;
        egui::Modal::new(egui::Id::unique("unsaved")).show(ctx, |ui| {
            ui.heading(fill(t("Save changes to {file}?"), &[("file", &file)]));
            ui.label(t("The document has changes that are not saved."));
            ui.add_space(8.0);
            ui.horizontal(|ui| {
                if ui.button(t("Save")).clicked() || ui.input(|i| i.key_pressed(Key::Enter)) {
                    answer = Some(Some(true));
                }
                if ui.button(t("Discard")).clicked() {
                    answer = Some(Some(false));
                }
                if ui.button(t("Cancel")).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
                    answer = Some(None);
                }
            });
        });
        let Some(answer) = answer else {
            return;
        };
        let Some(action) = self.pending.take() else {
            return;
        };
        match answer {
            Some(true) => {
                if self.save() {
                    self.perform(ctx, action);
                }
            }
            Some(false) => self.perform(ctx, action),
            None => {}
        }
    }
}

impl<V: View> eframe::App for Shell<V> {
    /// Also run without [`Self::ui`], when the desktop has not asked for a
    /// picture in a while. Nothing says then where the caret is, which would
    /// tell an input method to give up what it is composing.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        ctx.output_mut(|output| output.ime = self.ime);
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        ctx.output_mut(|output| output.ime = None);
        self.draw(ui, &ctx);
        let ime = ctx.output(|output| output.ime);
        #[cfg(target_os = "macos")]
        if ime.map_or(self.ime.is_some(), |ime| ime.should_interrupt_composition) {
            discard_composition();
        }
        self.ime = ime.map(|ime| egui::output::IMEOutput {
            should_interrupt_composition: false,
            ..ime
        });
    }

    /// A window that ends with changes nobody was asked about, as a logout
    /// or Quit from the macOS menu ends it, leaves them to be offered again.
    fn on_exit(&mut self) {
        let Some(recovery) = self.recovery.take() else {
            return;
        };
        if self.unsaved() && !self.closing {
            if let Some(document) = self.view.document_mut() {
                recovery.save(copy_of(document), self.path.as_deref());
            }
            recovery.leave();
        } else {
            recovery.finish();
        }
    }
}

impl<V: View> Shell<V> {
    /// One frame of the window.
    fn draw(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        crate::mnemonic::deliver(ctx);

        // The window's own close button, which asks like Quit does. The close
        // is cancelled and asked for again when the person has answered.
        if ctx.input(|i| i.viewport().close_requested()) && !self.closing && self.editing.modified()
        {
            ctx.send_viewport_cmd(egui::ViewportCommand::CancelClose);
            self.pending = Some(Pending::Quit);
        }

        // Nothing is taken while the question is up, so an answer typed at it
        // reaches it and nothing else; and nothing is taken while a text field
        // has the focus, so Ctrl+Z inside a cell undoes the typing and not the
        // document. The page editor is not such a field: its typing is the
        // document's, and so is its Ctrl+Z.
        let presenting = self.view.presenting();
        let screen = if presenting {
            Screen::Full
        } else {
            Screen::Window
        };
        if screen != self.screen {
            self.screen = screen;
            ctx.send_viewport_cmd(egui::ViewportCommand::Fullscreen(presenting));
        }
        self.editing.asking = self.asking();
        let field_focused = ctx
            .memory(egui::Memory::focused)
            .is_some_and(|id| id != crate::flow_model::page_editor_id());
        if !self.asking() && !presenting {
            self.find_keys(ctx);
        }
        if !self.asking() && !field_focused && !presenting {
            self.keys(ctx);
            if self.view.has_formatting_marks() {
                crate::marks::keys(ctx);
            }
        }

        // A document macOS asked for, which reaches here rather than through
        // the command line. Taken rather than read, so one event opens one
        // document instead of reopening it on every frame after.
        #[cfg(target_os = "macos")]
        if let Some(path) = crate::opened_document::taken() {
            self.request(ctx, Pending::Open(path));
        }

        // Only when it changes: a viewport command asks for another frame.
        let title = self.window_title();
        if title != self.titled {
            ctx.send_viewport_cmd(egui::ViewportCommand::Title(title.clone()));
            self.titled = title;
        }

        if !presenting {
            self.chrome(ui, ctx);
        }

        // **A document opened during this frame is not drawn until the next
        // one.** Opening one registers the font families it names, and
        // `Context::set_fonts` takes effect at the start of the following pass,
        // so laying the document out now would ask for a family the definitions
        // still in force do not carry. egui does not fall back for that: it
        // panics, and a panic inside the macOS event callback cannot unwind, so
        // the process aborts.
        //
        // Every way of opening a document but one goes through a frame:
        // Ctrl+O, Reload, and the Apple Event. The exception is the path on the
        // command line, which is opened in eframe's creation closure before any
        // pass has begun, and is why this went unnoticed until a runner opened a
        // document through Launch Services. `tests/fonts_midframe.rs` pins the
        // hazard.
        //
        // One frame, and the repaint is asked for rather than waited for, so
        // the document appears immediately rather than when the pointer next
        // moves.
        let settling = self.settling;
        if settling {
            self.settling = false;
            ctx.request_repaint();
        }

        let central = if presenting {
            egui::CentralPanel::default().frame(egui::Frame::NONE.fill(egui::Color32::BLACK))
        } else {
            egui::CentralPanel::default_margins()
        };
        central.show(ui, |ui| {
            if settling {
                // Deliberately blank, and for one frame. Drawing the
                // nothing-open message here instead would flash it between a
                // double-click and the document.
            } else if self.view.is_open() {
                self.view.central(ui, &mut self.zoom, &mut self.editing);
            } else {
                self.nothing_open(ui);
            }
        });

        self.ask_about_changes(ctx);
        self.offer_orphan(ctx);
        self.keep_changes(ctx);
    }
}

impl<V: View> Shell<V> {
    /// What is around the document: the menu, the search bar, an error and
    /// the view's side panel.
    fn chrome(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        egui::Panel::top("menu").show(ui, |ui| self.menu_bar(ui, ctx));
        crate::mnemonic::keys(ctx);
        self.search(ui);

        if let Some(reason) = crate::instance::failure() {
            self.error = Some(fill(
                t("A new window could not be opened: {reason}"),
                &[("reason", &reason)],
            ));
        }
        if let Some(message) = self.unkept.take() {
            self.error = Some(message);
        }
        if let Some(reason) = self.recovery.as_ref().and_then(Recovery::failure) {
            self.error = Some(not_kept(&reason));
        }
        let speller = crate::spell::Speller::shared();
        if let Some(message) = speller.failure() {
            self.error = Some(message);
        }
        if ctx.input(|input| {
            input
                .events
                .iter()
                .any(|event| matches!(event, egui::Event::WindowFocused(true)))
        }) {
            speller.refresh();
        }
        match self.view.take_notice() {
            Some(Notice::Done(message)) => {
                self.notice = Some(message);
                self.error = None;
            }
            Some(Notice::Problem(message)) => {
                self.error = Some(message);
                self.notice = None;
            }
            None => {}
        }
        if let Some(message) = self.notice.clone() {
            egui::Panel::bottom("notice").show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label(message);
                    if ui.button(t("Dismiss")).clicked() {
                        self.notice = None;
                    }
                });
            });
        }
        if let Some(message) = self.error.clone() {
            egui::Panel::bottom("error").show(ui, |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.colored_label(ui.visuals().error_fg_color, message);
                    if ui.button(t("Dismiss")).clicked() {
                        self.error = None;
                    }
                });
            });
        }

        if self.show_side && self.view.has_side() {
            egui::Panel::left("side")
                .resizable(true)
                .default_size(220.0)
                .min_size(120.0)
                .show(ui, |ui| {
                    egui::ScrollArea::both().show(ui, |ui| self.view.side(ui));
                });
        }
    }

    /// The menu bar: the File and Edit menus that are the same in every
    /// application, the View menu with the application's own items after the
    /// shell's, and on the right what mode the window is in and how far it is
    /// zoomed.
    fn menu_bar(&mut self, ui: &mut Ui, ctx: &egui::Context) {
        egui::MenuBar::new().ui(ui, |ui| {
            mnemonic::menu(ui, true, t("&File"), |ui| {
                if mnemonic::button(ui, true, t("&New")).clicked() {
                    ui.close();
                    self.new_document(ctx);
                }
                if mnemonic::button(ui, true, t("&Open…")).clicked() {
                    ui.close();
                    self.request(ctx, Pending::AskForAFile);
                }
                self.open_recent(ui, ctx);
                let open = self.view.is_open();
                if mnemonic::button(ui, self.path.is_some(), t("Reloa&d")).clicked() {
                    ui.close();
                    self.request(ctx, Pending::Reload);
                }
                if mnemonic::button(ui, open, t("&Close")).clicked() {
                    ui.close();
                    self.request(ctx, Pending::Close);
                }
                ui.separator();
                let modified = open && self.editing.modified();
                if mnemonic::button(ui, modified, t("&Save")).clicked() {
                    ui.close();
                    self.save();
                }
                if mnemonic::button(ui, open, t("Save &as…")).clicked() {
                    ui.close();
                    self.save_as();
                }
                if self.view.is_open() {
                    self.view.file_menu(ui, self.path.as_deref());
                }
                ui.separator();
                if mnemonic::button(ui, true, t("&Quit")).clicked() {
                    ui.close();
                    self.request(ctx, Pending::Quit);
                }
            });
            mnemonic::menu(ui, true, t("&Edit"), |ui| self.edit_menu(ui));
            if self.view.is_open() {
                self.view.menus(ui, &self.editing);
            }
            mnemonic::menu(ui, true, t("&View"), |ui| {
                if mnemonic::button(ui, true, t("Zoom &in")).clicked() {
                    self.zoom.zoom_in();
                }
                if mnemonic::button(ui, true, t("Zoom &out")).clicked() {
                    self.zoom.zoom_out();
                }
                if mnemonic::button(ui, true, t("&Actual size")).clicked() {
                    self.zoom.set(1.0);
                }
                if self.view.fits() {
                    mnemonic::checkbox(ui, &mut self.zoom.fit, t("&Fit to the window"));
                }
                if self.view.has_side() {
                    ui.separator();
                    mnemonic::checkbox(ui, &mut self.show_side, t("&Show the side panel"));
                }
                if self.view.has_formatting_marks() {
                    ui.separator();
                    crate::marks::menu_item(ui);
                }
                self.view.view_menu(ui);
            });
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                let percent = (self.zoom.factor * 100.0).round() as u32;
                ui.label(fill(t("{percent}%"), &[("percent", &percent.to_string())]));
                if self.editing.on && self.view.is_open() {
                    ui.separator();
                    ui.strong(t("Editing"));
                }
            });
        });
    }

    /// The Edit menu: undo and redo, search, and the two preferences about
    /// editing.
    fn edit_menu(&mut self, ui: &mut Ui) {
        if mnemonic::button(ui, self.editing.can_undo(), t("&Undo")).clicked() {
            ui.close();
            self.undo();
        }
        if mnemonic::button(ui, self.editing.can_redo(), t("&Redo")).clicked() {
            ui.close();
            self.redo();
        }
        ui.separator();
        if mnemonic::button(ui, self.view.is_open(), t("&Find…")).clicked() {
            ui.close();
            self.find.open();
        }
        if mnemonic::button(
            ui,
            self.view.is_open() && self.view.can_replace(&self.editing),
            t("R&eplace…"),
        )
        .clicked()
        {
            ui.close();
            self.find.open_replacing();
        }
        ui.separator();
        mnemonic::checkbox(ui, &mut self.editing.on, t("Edit &mode"));
        if mnemonic::checkbox(
            ui,
            &mut self.settings.open_in_edit_mode,
            t("&Open documents in edit mode"),
        )
        .changed()
            && let Err(e) = self.settings.save()
        {
            self.error = Some(fill(
                t("The setting could not be saved: {reason}"),
                &[("reason", &e.to_string())],
            ));
        }
    }

    /// The search bar, when it is open, and the view's matches kept in step
    /// with what it says and with the document.
    fn search(&mut self, ui: &mut Ui) {
        if !self.find.is_open() || !self.view.is_open() {
            if self.find.searching {
                self.find.searching = false;
                self.find.count = 0;
                self.view.find("", Options::default());
            }
            return;
        }
        let can_replace = self.view.can_replace(&self.editing);
        let mut pressed = crate::find_bar::Pressed::default();
        egui::Panel::top("find").show(ui, |ui| pressed = self.find.ui(ui, can_replace));
        if !self.find.is_open() {
            return;
        }
        if let Some(query_changed) = self.find.due(self.editing.revision()) {
            self.find.searching = true;
            self.find.count = self.view.find(self.find.query(), self.find.options);
            if query_changed {
                self.find.current = 0;
                if self.find.count > 0 {
                    self.view.show_match(0);
                }
            } else {
                if self.find.moved && self.find.current >= self.find.count {
                    self.find.current = 0;
                }
                self.find.current = self.find.current.min(self.find.count.saturating_sub(1));
                if std::mem::take(&mut self.find.moved) && self.find.count > 0 {
                    self.view.show_match(self.find.current);
                }
            }
        }
        if let Some(step) = pressed.step {
            self.step_match(step);
        }
        if let Some(which) = pressed.replace {
            self.replace(which);
        }
    }

    fn replace(&mut self, which: Replace) {
        let with = self.find.replacement().to_owned();
        let done = self
            .view
            .replace(&with, which == Replace::All, &mut self.editing);
        if which == Replace::One && done.replaced > 0 {
            self.find.current +=
                crate::find::ranges(&with, self.find.query(), self.find.options).len();
            self.find.moved = true;
        }
        let replaced = done.replaced.to_string();
        self.find.say(if done.skipped == 0 {
            fill(t("{replaced} replaced"), &[("replaced", &replaced)])
        } else {
            fill(
                t("{replaced} replaced, {skipped} left"),
                &[
                    ("replaced", &replaced),
                    ("skipped", &done.skipped.to_string()),
                ],
            )
        });
    }

    fn step_match(&mut self, step: Step) {
        let count = self.find.count;
        if count == 0 {
            return;
        }
        self.find.current = match step {
            Step::Next => (self.find.current + 1) % count,
            Step::Previous => (self.find.current + count - 1) % count,
        };
        self.view.show_match(self.find.current);
    }

    /// What the window says before a document is opened.
    fn nothing_open(&mut self, ui: &mut Ui) {
        ui.vertical_centered(|ui| {
            ui.add_space(ui.available_height() * 0.3);
            // The application's own name, which is not translated, and the name
            // of the format, which is: Comma's German has said
            // `OpenDocument-Tabellendokument` since it shipped.
            ui.heading(self.product.id);
            ui.label(t(self.product.format));
            ui.add_space(12.0);
            if ui.button(t("Open a document…")).clicked() {
                let ctx = ui.ctx().clone();
                self.ask_for_a_file(&ctx);
            }
            if ui.button(t("Start a new one")).clicked() {
                let ctx = ui.ctx().clone();
                self.new_document(&ctx);
            }
        });
    }

    /// Ctrl+F and F3, which a text field has no use for and so are taken
    /// whether or not one has the keyboard.
    fn find_keys(&mut self, ctx: &egui::Context) {
        if !self.view.is_open() {
            return;
        }
        // Ctrl+Alt+F is a footnote's and not Find's, and a shortcut would
        // take it as Ctrl+F.
        let alt = ctx.input(|input| input.modifiers.alt);
        let pressed = |modifiers, key| {
            !alt && ctx
                .input_mut(|input| input.consume_shortcut(&KeyboardShortcut::new(modifiers, key)))
        };
        if self.find.is_engaged() && pressed(Modifiers::NONE, Key::Escape) {
            self.find.close();
        }
        if pressed(Modifiers::COMMAND, Key::F) {
            self.find.open();
        }
        if pressed(Modifiers::COMMAND, Key::H) {
            self.find.open_replacing();
        }
        if pressed(Modifiers::SHIFT, Key::F3) {
            self.step_match(Step::Previous);
        }
        if pressed(Modifiers::NONE, Key::F3) {
            if self.find.is_open() {
                self.step_match(Step::Next);
            } else {
                self.find.open();
            }
        }
    }

    fn keys(&mut self, ctx: &egui::Context) {
        let pressed = |key| {
            ctx.input_mut(|input| {
                input.consume_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, key))
            })
        };
        let shifted = |key| {
            ctx.input_mut(|input| {
                input.consume_shortcut(&KeyboardShortcut::new(
                    Modifiers::COMMAND | Modifiers::SHIFT,
                    key,
                ))
            })
        };
        // The shifted pair first, because Ctrl+Shift+S is not Ctrl+S.
        if shifted(Key::S) {
            self.save_as();
        }
        if shifted(Key::Z) || pressed(Key::Y) {
            self.redo();
        }
        if pressed(Key::S) && self.editing.modified() {
            self.save();
        }
        if pressed(Key::Z) {
            self.undo();
        }
        if pressed(Key::E) && self.view.is_open() {
            self.editing.on = !self.editing.on;
        }
        if pressed(Key::N) {
            self.new_document(ctx);
        }
        if pressed(Key::O) {
            self.request(ctx, Pending::AskForAFile);
        }
        if pressed(Key::R) {
            self.request(ctx, Pending::Reload);
        }
        if self.view.is_open() && !ctx.input(|input| input.modifiers.shift) && pressed(Key::P) {
            self.view.print(self.path.as_deref());
        }
        if pressed(Key::W) {
            self.request(ctx, Pending::Close);
        }
        // `Plus` is what the key sends with shift held and `Equals` without, and
        // a person pressing the same physical key means the same thing either way.
        if pressed(Key::Plus) || pressed(Key::Equals) {
            self.zoom.zoom_in();
        }
        if pressed(Key::Minus) {
            self.zoom.zoom_out();
        }
        if pressed(Key::Num0) {
            self.zoom.set(1.0);
        }
        let pinched = ctx.input(egui::InputState::zoom_delta);
        if (pinched - 1.0).abs() > f32::EPSILON {
            self.zoom.set(self.zoom.factor * pinched);
        }
    }
}

/// A file's name without its directory, for a title or a message.
fn name_of(path: &Path) -> String {
    path.file_name().map_or_else(
        || path.display().to_string(),
        |name| name.to_string_lossy().into_owned(),
    )
}

/// Put bytes where a file is, so that the file is either what it was or what
/// was written and never half of each.
///
/// The bytes go into a temporary file beside the target, which is then renamed
/// over it: a rename within one filesystem is atomic, and a crash before it
/// leaves the original untouched and a stray `.part` file to delete. The
/// target's permissions are carried over, because the rename replaces the
/// inode and would otherwise leave a document writable by whoever the
/// temporary file's default said.
///
/// **macOS writes in place.** The sandbox grant a person gives by choosing a
/// file covers the file and not its directory, so a temporary file beside it
/// is refused with *Operation not permitted*. The safe rewrite there goes
/// through `NSItemReplacementDirectory` and `replaceItemAtURL:`, which is a
/// platform arm this build cannot verify and does not carry yet.
///
/// # Errors
///
/// The file could not be written, or not renamed into place.
pub fn replace_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    #[cfg(target_os = "macos")]
    {
        std::fs::write(path, bytes)
    }
    #[cfg(not(target_os = "macos"))]
    {
        use std::io::Write as _;
        let temporary = path.with_file_name(format!("{}.part", name_of(path)));
        let mut file = std::fs::File::create(&temporary)?;
        let written = file
            .write_all(bytes)
            .and_then(|()| file.sync_all())
            .and_then(|()| match std::fs::metadata(path) {
                Ok(existing) => std::fs::set_permissions(&temporary, existing.permissions()),
                Err(_) => Ok(()),
            })
            .and_then(|()| std::fs::rename(&temporary, path));
        if written.is_err() {
            // Best effort: the error the person sees is the one that stopped
            // the write, not the one about tidying up after it.
            let _ = std::fs::remove_file(&temporary);
        }
        written
    }
}

#[cfg(target_os = "windows")]
fn wgpu_options() -> eframe::egui_wgpu::WgpuConfiguration {
    use eframe::wgpu::Backends;
    let mut config = eframe::egui_wgpu::WgpuConfiguration::default();
    if let eframe::egui_wgpu::WgpuSetup::CreateNew(create_new) = &mut config.wgpu_setup {
        create_new.instance_descriptor.backends = Backends::from_env().unwrap_or(Backends::DX12);
    }
    config
}

#[cfg(not(target_os = "windows"))]
fn wgpu_options() -> eframe::egui_wgpu::WgpuConfiguration {
    eframe::egui_wgpu::WgpuConfiguration::default()
}

/// Open a window for a product, with the path given on the command line, or
/// answer an option there and open none.
///
/// # Errors
///
/// The window could not be created, which is eframe's answer and not this
/// application's.
pub fn run<V: View + 'static>(
    product: Product,
    build: impl FnOnce(&egui::Context) -> V + 'static,
) -> eframe::Result {
    let id = product.id;
    let start = match arguments::read(id, product.format, std::env::args_os().skip(1)) {
        Ok(start) => start,
        Err(answer) => answer.give(id),
    };
    crate::i18n::start();

    let viewport = egui::ViewportBuilder::default()
        // How a Wayland compositor finds the window's icon and its name: it
        // matches this against the basename of the `.desktop` entry.
        .with_app_id(id)
        .with_title(id)
        .with_inner_size([1000.0, 760.0])
        .with_min_inner_size([420.0, 320.0]);

    // **Naming no icon is not neutral on macOS, and it costs the Dock.** The
    // bundle carries the `.icns` and `CFBundleIconFile` points at it, which is
    // where a macOS application's icon comes from, so this looks like an arm
    // with nothing to do. It has something to do: eframe substitutes its own
    // logo for a viewport that names no icon and hands that to
    // `setApplicationIconImage:`, which outranks the bundle. Finder, Launch
    // Services and every API still resolve the right drawing, so nothing short
    // of a person looking at the Dock finds it, and it caught two of the
    // sibling applications before it was written down.
    //
    // An empty `IconData` declines the icon rather than replacing it:
    // eframe turns one into `None` and the macOS arm only calls the selector
    // where there is an image. Handing the drawing over again would also work
    // and would carry a second copy of it in the binary to overwrite the
    // bundle's with a worse-scaled equal.
    //
    // One line for three windows, because all three come through here.
    // **Unverified from Linux**: it compiles for the target and nothing else
    // about it can be checked without looking at a Dock.
    #[cfg(target_os = "macos")]
    let viewport = viewport.with_icon(egui::IconData::default());

    // Windows, which is the other half of the same question. Here an icon has
    // to be given, because the shell reads one out of a resource and this build
    // compiles no resource.
    #[cfg(target_os = "windows")]
    let viewport = match window_icon(product.icon) {
        Some(icon) => viewport.with_icon(icon),
        None => viewport,
    };

    let options = eframe::NativeOptions {
        viewport,
        system_font_fallback: false,
        wgpu_options: wgpu_options(),
        ..eframe::NativeOptions::default()
    };

    // Before `eframe`, because macOS dispatches the document that launched this
    // process before the creation closure is reached and AppKit's own handler
    // refuses it there. `opened_document` has the measurement.
    #[cfg(target_os = "macos")]
    crate::opened_document::watch();

    let asked_for_new = match &start {
        Start::New => true,
        Start::Document(document) => document.is_none() && crate::instance::asked_for(),
    };
    eframe::run_native(
        id,
        options,
        Box::new(move |cc| {
            crate::system_theme::follow(&cc.egui_ctx);
            crate::fonts::fall_back(&cc.egui_ctx);
            cc.egui_ctx
                .options_mut(|o| o.input_options.scroll_zoom_speed = 1.0 / 400.0);
            // Now that there is a context, a document that arrives has
            // somewhere to wake.
            #[cfg(target_os = "macos")]
            crate::opened_document::wake_with(&cc.egui_ctx);
            #[cfg(target_os = "linux")]
            crate::print::attach(cc);
            let mut shell = Shell::new(product, build(&cc.egui_ctx));
            if asked_for_new {
                shell.new_document(&cc.egui_ctx);
            } else if let Start::Document(Some(path)) = start {
                shell.open(&cc.egui_ctx, &path);
            }
            Ok(Box::new(shell))
        }),
    )
}

/// The 64-pixel entry of an icon directory, as a window icon.
///
/// 64 because it is the largest size no scaling has to enlarge, and every
/// smaller one the shell wants is a reduction of it. `None` where the directory
/// is empty, which is what a build from a published crate has, or where it does
/// not decode, which is a broken artefact rather than a reason to refuse to
/// open a window.
#[cfg(target_os = "windows")]
fn window_icon(bytes: &'static [u8]) -> Option<egui::IconData> {
    if bytes.is_empty() {
        return None;
    }
    let directory = ico::IconDir::read(std::io::Cursor::new(bytes)).ok()?;
    let entry = directory
        .entries()
        .iter()
        .find(|entry| entry.width() == 64)
        .or_else(|| directory.entries().last())?;
    let image = entry.decode().ok()?;
    Some(egui::IconData {
        width: image.width(),
        height: image.height(),
        rgba: image.rgba_data().to_vec(),
    })
}

/// What a window says when its unsaved changes cannot be kept against its
/// stopping.
/// What makes the copy of a document to keep, from its parts as they are now.
fn copy_of(document: &Document) -> impl FnOnce() -> Result<Vec<u8>, String> + Send + use<> {
    let snapshot = document.snapshot();
    move || snapshot.write_verified().map_err(|error| error.to_string())
}

fn not_kept(reason: &str) -> String {
    fill(
        t("Unsaved changes cannot be kept in case the window stops: {reason}"),
        &[("reason", reason)],
    )
}

/// Have macOS forget what its input method is composing. winit switches the
/// input method off without saying so to macOS, which would go on with the old
/// text at the next key.
#[cfg(target_os = "macos")]
fn discard_composition() {
    let context = objc2::MainThreadMarker::new()
        .and_then(objc2_app_kit::NSTextInputContext::currentInputContext);
    if let Some(context) = context {
        context.discardMarkedText();
    }
}

#[cfg(test)]
mod tests {
    use super::{Product, Shell, View, replace_file};
    use eframe::egui;

    /// A view with one empty document open.
    struct Still;

    impl View for Still {
        fn open(
            &mut self,
            _ctx: &egui::Context,
            _bytes: &[u8],
            _path: &std::path::Path,
        ) -> Result<(), String> {
            Ok(())
        }
        fn blank(&self, _language: &str) -> Vec<u8> {
            Vec::new()
        }
        fn close(&mut self) {}
        fn is_open(&self) -> bool {
            true
        }
        fn title(&self) -> Option<String> {
            Some("Minutes".to_owned())
        }
        fn document_mut(&mut self) -> Option<&mut odox_core::Document> {
            None
        }
        fn central(
            &mut self,
            _ui: &mut egui::Ui,
            _zoom: &mut super::Zoom,
            _editing: &mut crate::Editing,
        ) {
        }
    }

    /// A window nobody touches is titled once and then stops drawing. Any
    /// viewport command asks for another frame, so one sent on every frame
    /// keeps the processor drawing for as long as the window is open.
    #[test]
    fn a_window_at_rest_stops_drawing() {
        let mut shell = Shell::new(
            Product {
                id: "odox-rest-test",
                extension: "odt",
                format: "OpenDocument Text",
                icon: &[],
            },
            Still,
        );
        let ctx = egui::Context::default();
        let mut frame = eframe::Frame::_new_kittest();
        let mut titles = Vec::new();
        let mut delay = std::time::Duration::ZERO;
        for step in 0..30 {
            let input = egui::RawInput {
                time: Some(f64::from(step) / 10.0),
                ..Default::default()
            };
            let mut output = ctx.run_ui(input, |ui| eframe::App::ui(&mut shell, ui, &mut frame));
            output.textures_delta.clear();
            let viewport = &output.viewport_output[&egui::ViewportId::ROOT];
            delay = viewport.repaint_delay;
            titles.extend(
                viewport
                    .commands
                    .iter()
                    .filter_map(|command| match command {
                        egui::ViewportCommand::Title(title) => Some(title.clone()),
                        _ => None,
                    }),
            );
        }
        assert_eq!(titles, ["Minutes — odox-rest-test"]);
        assert_eq!(
            delay,
            std::time::Duration::MAX,
            "{:?}",
            ctx.repaint_causes()
        );
    }

    /// A view with a text field that has the keyboard.
    struct Typing;

    impl View for Typing {
        fn open(
            &mut self,
            _ctx: &egui::Context,
            _bytes: &[u8],
            _path: &std::path::Path,
        ) -> Result<(), String> {
            Ok(())
        }
        fn blank(&self, _language: &str) -> Vec<u8> {
            Vec::new()
        }
        fn close(&mut self) {}
        fn is_open(&self) -> bool {
            true
        }
        fn title(&self) -> Option<String> {
            None
        }
        fn document_mut(&mut self) -> Option<&mut odox_core::Document> {
            None
        }
        fn central(
            &mut self,
            ui: &mut egui::Ui,
            _zoom: &mut super::Zoom,
            _editing: &mut crate::Editing,
        ) {
            let field = ui.text_edit_singleline(&mut String::new());
            if !field.has_focus() {
                field.request_focus();
            }
        }
    }

    /// eframe runs the logic alone when the desktop has not asked for a
    /// picture in a while, and an input method that hears of no caret then
    /// gives up what it is composing.
    #[test]
    fn a_pass_that_draws_nothing_keeps_the_input_method() {
        let mut shell = Shell::new(
            Product {
                id: "odox-ime-test",
                extension: "odt",
                format: "OpenDocument Text",
                icon: &[],
            },
            Typing,
        );
        let ctx = egui::Context::default();
        let mut frame = eframe::Frame::_new_kittest();
        let mut drawn = None;
        for _ in 0..3 {
            let mut output = ctx.run_ui(egui::RawInput::default(), |ui| {
                eframe::App::logic(&mut shell, ui.ctx(), &mut frame);
                eframe::App::ui(&mut shell, ui, &mut frame);
            });
            output.textures_delta.clear();
            drawn = output.platform_output.ime;
        }
        assert!(drawn.is_some(), "the field has the keyboard");
        let alone = ctx.run_logic(&egui::RawInput::default(), |ctx| {
            eframe::App::logic(&mut shell, ctx, &mut frame);
        });
        assert_eq!(alone.platform_output.ime, drawn);
    }

    /// The document on disk is what was written, with the permissions it had,
    /// and nothing is left beside it.
    #[test]
    fn a_file_is_replaced_whole() {
        let directory = std::env::temp_dir().join(format!("odox-replace-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("a scratch directory");
        let path = directory.join("document.odt");
        std::fs::write(&path, b"before").expect("the original");
        let mode = std::fs::metadata(&path)
            .expect("its metadata")
            .permissions();

        replace_file(&path, b"after").expect("the replacement");

        assert_eq!(std::fs::read(&path).expect("the file"), b"after");
        assert_eq!(
            std::fs::metadata(&path)
                .expect("its metadata")
                .permissions(),
            mode
        );
        let left: Vec<_> = std::fs::read_dir(&directory)
            .expect("the directory")
            .filter_map(Result::ok)
            .map(|entry| entry.file_name())
            .collect();
        assert_eq!(left, vec![std::ffi::OsString::from("document.odt")]);
        std::fs::remove_dir_all(directory).expect("tidy");
    }

    /// A write the system refuses for want of permission, as a read-only
    /// folder refuses it here and the macOS sandbox refuses a file it no
    /// longer has the person's say-so for, is one to ask another place for.
    #[cfg(unix)]
    #[test]
    fn a_write_refused_for_permission_asks_for_another_place() {
        use std::os::unix::fs::PermissionsExt;
        let directory = std::env::temp_dir().join(format!("odox-locked-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("a scratch directory");
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o555))
            .expect("made read-only");
        let refused = replace_file(&directory.join("document.odt"), b"x").expect_err("refused");
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o755))
            .expect("made writable again");
        std::fs::remove_dir_all(&directory).expect("tidy");
        assert!(super::asks_another_place(&refused));
        let read_only = std::io::Error::from(std::io::ErrorKind::ReadOnlyFilesystem);
        assert!(super::asks_another_place(&read_only));
        let missing = std::io::Error::from(std::io::ErrorKind::NotFound);
        assert!(!super::asks_another_place(&missing));
    }

    /// A target that cannot be written leaves nothing behind and says so.
    #[test]
    fn a_failed_write_leaves_no_part_file() {
        let directory = std::env::temp_dir().join(format!("odox-refuse-{}", std::process::id()));
        std::fs::create_dir_all(&directory).expect("a scratch directory");
        let missing = directory.join("nowhere").join("document.odt");
        assert!(replace_file(&missing, b"x").is_err());
        assert_eq!(
            std::fs::read_dir(&directory)
                .expect("the directory")
                .count(),
            0
        );
        std::fs::remove_dir_all(directory).expect("tidy");
    }
}
