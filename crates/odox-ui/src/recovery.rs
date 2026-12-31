//! What a window has not saved, kept on disk while it runs so that a window
//! that stops without closing leaves it behind to be offered again. DESIGN.md
//! §7.

// Author: David M. Anderson
// Built with AI assistance (Claude, Anthropic)

use std::fmt::Write as _;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Sender, channel};
use std::thread::JoinHandle;
use std::time::{SystemTime, UNIX_EPOCH};

use eframe::egui;

/// The files one window keeps: the lock it holds while it runs, the
/// document's bytes, and the note of where they came from and when.
struct Files {
    lock: PathBuf,
    bytes: PathBuf,
    note: PathBuf,
}

impl Files {
    fn of(lock: PathBuf) -> Self {
        Self {
            bytes: lock.with_extension("bytes"),
            note: lock.with_extension("note"),
            lock,
        }
    }

    /// Take the document's bytes and its note away, and whatever half of
    /// either a stop left behind, leaving the lock.
    fn clear(&self) {
        for path in [&self.bytes, &self.note] {
            let _ = std::fs::remove_file(path);
            let _ = std::fs::remove_file(part_of(path));
        }
    }
}

/// What makes the bytes to keep, or says why it could not.
type Make = Box<dyn FnOnce() -> Result<Vec<u8>, String> + Send>;

/// What the worker is asked to do.
enum Job {
    Save(Make, Option<PathBuf>),
    Clear,
    Done(Sender<()>),
}

/// This window's recovery files, which it holds a lock on for as long as it
/// runs; the bytes are made and written by a thread of their own.
pub struct Recovery {
    _lock: File,
    files: std::sync::Arc<Files>,
    failed: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    waker: std::sync::Arc<std::sync::OnceLock<egui::Context>>,
    jobs: Option<Sender<Job>>,
    worker: Option<JoinHandle<()>>,
}

impl Recovery {
    /// Begin keeping an application's unsaved changes, in the platform's data
    /// directory.
    ///
    /// # Errors
    ///
    /// The directory cannot be made, or the lock cannot be taken.
    pub fn start(app: &str) -> std::io::Result<Self> {
        Self::start_in(&directory().ok_or(std::io::ErrorKind::NotFound)?, app)
    }

    /// Begin keeping an application's unsaved changes in a directory.
    ///
    /// # Errors
    ///
    /// The directory cannot be made, or the lock cannot be taken.
    pub fn start_in(directory: &Path, app: &str) -> std::io::Result<Self> {
        std::fs::create_dir_all(directory)?;
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| since.as_nanos());
        let stem = format!("{app}-{}-{stamp}", std::process::id());
        let lock = directory.join(format!("{stem}.lock"));
        let new = directory.join(format!("{stem}.new"));
        let file = File::create(&new)?;
        file.try_lock().map_err(std::io::Error::other)?;
        std::fs::rename(&new, &lock)?;
        let files = std::sync::Arc::new(Files::of(lock));
        let (jobs, received) = channel::<Job>();
        let written = std::sync::Arc::clone(&files);
        let failed = std::sync::Arc::new(std::sync::Mutex::new(None));
        let failing = std::sync::Arc::clone(&failed);
        let waker = std::sync::Arc::new(std::sync::OnceLock::<egui::Context>::new());
        let waking = std::sync::Arc::clone(&waker);
        let worker = std::thread::spawn(move || {
            for job in received {
                match job {
                    Job::Save(make, original) => {
                        let kept = make().and_then(|bytes| {
                            write(&written, &bytes, original.as_deref())
                                .map_err(|error| error.to_string())
                        });
                        if let Err(error) = kept
                            && let Ok(mut failed) = failing.lock()
                        {
                            *failed = Some(error);
                            if let Some(ctx) = waking.get() {
                                ctx.request_repaint();
                            }
                        }
                    }
                    Job::Clear => written.clear(),
                    Job::Done(answer) => {
                        let _ = answer.send(());
                    }
                }
            }
        });
        Ok(Self {
            _lock: file,
            files,
            failed,
            waker,
            jobs: Some(jobs),
            worker: Some(worker),
        })
    }

    /// Keep the document's bytes, and the file they were read from. The
    /// worker makes the bytes and writes them while the window goes on.
    pub fn save(
        &self,
        make: impl FnOnce() -> Result<Vec<u8>, String> + Send + 'static,
        original: Option<&Path>,
    ) {
        self.send(Job::Save(Box::new(make), original.map(Path::to_path_buf)));
    }

    /// The window to wake when a copy could not be kept.
    pub fn wakes(&self, ctx: &egui::Context) {
        let _ = self.waker.set(ctx.clone());
    }

    /// Why the last copy could not be kept, said once.
    pub fn failure(&self) -> Option<String> {
        self.failed.lock().ok()?.take()
    }

    /// Forget what was kept: the document was saved, or closed.
    pub fn clear(&self) {
        self.send(Job::Clear);
    }

    /// Wait until the worker has done what it was asked so far.
    pub fn settle(&self) {
        let (answer, done) = channel();
        self.send(Job::Done(answer));
        let _ = done.recv();
    }

    fn send(&self, job: Job) {
        if let Some(jobs) = &self.jobs {
            let _ = jobs.send(job);
        }
    }

    /// The window is closing as it should: wait for the worker, and take the
    /// files away.
    pub fn finish(mut self) {
        self.wait();
        self.files.clear();
        let _ = std::fs::remove_file(&self.files.lock);
    }

    /// The window is ending with its changes unsaved and unasked about, as a
    /// logout ends it: wait for the worker and leave the copy, to be offered
    /// when the application next starts.
    pub fn leave(mut self) {
        self.wait();
    }

    fn wait(&mut self) {
        self.jobs = None;
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

/// Where a file is written before it is moved into place.
fn part_of(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(".part");
    PathBuf::from(name)
}

/// Write a file beside where it goes, onto the disk, and move it there, so
/// that a stop at any point leaves the last whole copy.
fn put(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let part = part_of(path);
    let mut file = File::create(&part)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    std::fs::rename(&part, path)
}

/// Write the bytes, then the note.
fn write(files: &Files, bytes: &[u8], original: Option<&Path>) -> std::io::Result<()> {
    put(&files.bytes, bytes)?;
    let saved = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let mut note = format!("saved = {saved}\n");
    if let Some(original) = original {
        let _ = writeln!(note, "path = {}", encoded(original));
    }
    put(&files.note, note.as_bytes())
}

/// A path as hexadecimal, a byte at a time where the system names files in
/// bytes and a 16-bit unit at a time where it names them in those, so that
/// any path reads back as it was.
fn encoded(path: &Path) -> String {
    let mut text = String::new();
    #[cfg(unix)]
    for byte in std::os::unix::ffi::OsStrExt::as_bytes(path.as_os_str()) {
        let _ = write!(text, "{byte:02x}");
    }
    #[cfg(windows)]
    for unit in std::os::windows::ffi::OsStrExt::encode_wide(path.as_os_str()) {
        let _ = write!(text, "{unit:04x}");
    }
    text
}

/// The path `encoded` wrote.
#[cfg(unix)]
fn decoded(text: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt as _;
    let bytes = units(text, 2, |digits| u8::from_str_radix(digits, 16).ok())?;
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(&bytes)))
}

/// The path `encoded` wrote.
#[cfg(windows)]
fn decoded(text: &str) -> Option<PathBuf> {
    use std::os::windows::ffi::OsStringExt as _;
    let wide = units(text, 4, |digits| u16::from_str_radix(digits, 16).ok())?;
    Some(PathBuf::from(std::ffi::OsString::from_wide(&wide)))
}

/// Text cut into runs of hexadecimal digits of one width, each read as a
/// unit.
fn units<T>(text: &str, width: usize, unit: impl Fn(&str) -> Option<T>) -> Option<Vec<T>> {
    if text.is_empty() || !text.len().is_multiple_of(width) {
        return None;
    }
    (0..text.len())
        .step_by(width)
        .map(|at| unit(text.get(at..at + width)?))
        .collect()
}

/// Changes a window that stopped without closing left behind, locked by
/// this window while it offers them, so that no other offers them too.
pub struct Orphan {
    _lock: File,
    files: Files,
    /// The file the changes were made to, where it had one.
    pub original: Option<PathBuf>,
    /// When they were kept, in seconds since 1970.
    pub saved: u64,
}

impl Orphan {
    /// The document's bytes as they were kept.
    ///
    /// # Errors
    ///
    /// The file cannot be read.
    pub fn bytes(&self) -> std::io::Result<Vec<u8>> {
        std::fs::read(&self.files.bytes)
    }

    /// Take the changes away.
    pub fn discard(self) {
        self.files.clear();
        let _ = std::fs::remove_file(&self.files.lock);
    }
}

/// The changes an application's windows left behind, in the platform's data
/// directory.
pub fn orphans(app: &str) -> Vec<Orphan> {
    directory().map_or_else(Vec::new, |directory| orphans_in(&directory, app))
}

/// The changes an application's windows left behind in a directory: the
/// files whose lock no running window holds. One that left no bytes is
/// tidied away.
pub fn orphans_in(directory: &Path, app: &str) -> Vec<Orphan> {
    let Ok(entries) = std::fs::read_dir(directory) else {
        return Vec::new();
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let lock = entry.path();
        let ours = lock
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(&format!("{app}-")))
            && lock
                .extension()
                .is_some_and(|extension| extension == "lock");
        if !ours {
            continue;
        }
        let Ok(file) = File::options().write(true).open(&lock) else {
            continue;
        };
        if file.try_lock().is_err() {
            continue;
        }
        let files = Files::of(lock);
        let note = std::fs::read_to_string(&files.note).unwrap_or_default();
        if !files.bytes.exists() {
            files.clear();
            let _ = std::fs::remove_file(&files.lock);
            continue;
        }
        let value = |key: &str| {
            note.lines()
                .find_map(|line| line.strip_prefix(key)?.trim_start().strip_prefix('='))
                .map(str::trim)
        };
        found.push(Orphan {
            _lock: file,
            original: value("path")
                .and_then(decoded)
                .or_else(|| value("original").map(PathBuf::from)),
            saved: value("saved").and_then(|s| s.parse().ok()).unwrap_or(0),
            files,
        });
    }
    found.sort_by_key(|orphan| orphan.saved);
    found
}

/// Where the files are: the platform's data directory, then `odox/recovery`.
fn directory() -> Option<PathBuf> {
    let base = if cfg!(target_os = "windows") {
        std::env::var_os("LOCALAPPDATA").map(PathBuf::from)?
    } else if cfg!(target_os = "macos") {
        std::env::home_dir()?.join("Library/Application Support")
    } else {
        match std::env::var_os("XDG_DATA_HOME") {
            Some(data) if !data.is_empty() => PathBuf::from(data),
            _ => std::env::home_dir()?.join(".local/share"),
        }
    };
    Some(base.join("odox").join("recovery"))
}

#[cfg(test)]
mod tests {
    use super::{Recovery, orphans_in};
    use std::path::Path;

    fn scratch(name: &str) -> std::path::PathBuf {
        let directory =
            std::env::temp_dir().join(format!("odox-recovery-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&directory);
        directory
    }

    #[test]
    fn orphan_found_when_unlocked() {
        let directory = scratch("orphan");
        let recovery = Recovery::start_in(&directory, "xodt").expect("started");
        recovery.save(
            || Ok(b"kept".to_vec()),
            Some(Path::new("/home/someone/letter.odt")),
        );
        recovery.settle();
        drop(recovery);
        let found = orphans_in(&directory, "xodt");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].bytes().expect("read"), b"kept");
        assert!(orphans_in(&directory, "xods").is_empty());
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn held_file_not_offered() {
        let directory = scratch("held");
        let recovery = Recovery::start_in(&directory, "xodt").expect("started");
        recovery.save(|| Ok(b"kept".to_vec()), None);
        recovery.settle();
        assert!(orphans_in(&directory, "xodt").is_empty());
        recovery.finish();
        let _ = std::fs::remove_dir_all(&directory);
    }

    /// A window at rest draws nothing, so it is woken to say that a copy
    /// could not be kept.
    #[test]
    fn a_failure_wakes_the_window() {
        let directory = scratch("wakes");
        let recovery = Recovery::start_in(&directory, "xodt").expect("started");
        let ctx = eframe::egui::Context::default();
        let (woken, asked) = std::sync::mpsc::channel();
        ctx.set_request_repaint_callback(move |_| {
            let _ = woken.send(());
        });
        recovery.wakes(&ctx);
        recovery.save(|| Err("no room".to_owned()), None);
        recovery.settle();
        assert!(asked.try_recv().is_ok());
        assert_eq!(recovery.failure().as_deref(), Some("no room"));
        recovery.finish();
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn finish_removes_file() {
        let directory = scratch("finish");
        let recovery = Recovery::start_in(&directory, "xodt").expect("started");
        recovery.save(|| Ok(b"kept".to_vec()), None);
        recovery.finish();
        let left = std::fs::read_dir(&directory).expect("listed").count();
        assert_eq!(left, 0);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn sidecar_names_original_and_time() {
        let directory = scratch("sidecar");
        let recovery = Recovery::start_in(&directory, "xodt").expect("started");
        let before = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("after 1970")
            .as_secs();
        recovery.save(
            || Ok(b"kept".to_vec()),
            Some(Path::new("/home/someone/letter.odt")),
        );
        recovery.settle();
        drop(recovery);
        let found = orphans_in(&directory, "xodt");
        assert_eq!(found.len(), 1);
        assert_eq!(
            found[0].original.as_deref(),
            Some(Path::new("/home/someone/letter.odt"))
        );
        assert!(found[0].saved >= before);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn an_orphan_offered_is_held_from_other_windows() {
        let directory = scratch("offered");
        let recovery = Recovery::start_in(&directory, "xodt").expect("started");
        recovery.save(|| Ok(b"kept".to_vec()), None);
        recovery.settle();
        drop(recovery);
        let offered = orphans_in(&directory, "xodt");
        assert_eq!(offered.len(), 1);
        assert!(orphans_in(&directory, "xodt").is_empty());
        drop(offered);
        assert_eq!(orphans_in(&directory, "xodt").len(), 1);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn leave_keeps_the_copy() {
        let directory = scratch("leave");
        let recovery = Recovery::start_in(&directory, "xodt").expect("started");
        recovery.save(|| Ok(b"kept".to_vec()), None);
        recovery.leave();
        let found = orphans_in(&directory, "xodt");
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].bytes().expect("read"), b"kept");
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn clear_takes_a_part_left_behind() {
        let directory = scratch("part");
        let recovery = Recovery::start_in(&directory, "xodt").expect("started");
        std::fs::write(super::part_of(&recovery.files.bytes), b"half").expect("written");
        recovery.finish();
        assert_eq!(std::fs::read_dir(&directory).expect("listed").count(), 0);
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[cfg(unix)]
    #[test]
    fn any_original_path_reads_back_as_it_was() {
        use std::os::unix::ffi::OsStrExt as _;
        let directory = scratch("lossless");
        let original = Path::new(std::ffi::OsStr::from_bytes(b"/home/someone/a\nb\xff.odt"));
        let recovery = Recovery::start_in(&directory, "xodt").expect("started");
        recovery.save(|| Ok(b"kept".to_vec()), Some(original));
        recovery.settle();
        drop(recovery);
        let found = orphans_in(&directory, "xodt");
        assert_eq!(found[0].original.as_deref(), Some(original));
        let _ = std::fs::remove_dir_all(&directory);
    }

    #[test]
    fn a_copy_that_cannot_be_written_is_reported_once() {
        let directory = scratch("unwritable");
        let recovery = Recovery::start_in(&directory, "xodt").expect("started");
        std::fs::create_dir_all(super::part_of(&recovery.files.bytes)).expect("in the way");
        assert_eq!(recovery.failure(), None);
        recovery.save(|| Ok(b"kept".to_vec()), None);
        recovery.settle();
        assert!(recovery.failure().is_some());
        assert_eq!(recovery.failure(), None, "said once");
        recovery.save(|| Err("not made".to_owned()), None);
        recovery.settle();
        assert_eq!(recovery.failure().as_deref(), Some("not made"));
        recovery.finish();
        let _ = std::fs::remove_dir_all(&directory);
    }
}
