//! What an application is started with: a document to open, or an option that
//! is answered on the terminal without opening a window.
//
// Author: David M. Anderson
// Built with AI assistance (Claude, Anthropic)

use std::ffi::OsString;
use std::path::PathBuf;

/// The argument a window is started with to begin a new document, which is
/// how File > New opens one beside a document already open.
pub const NEW: &str = "--new";

/// What a window opens with.
#[derive(Debug, PartialEq, Eq)]
pub enum Start {
    /// Nothing, or the document named.
    Document(Option<PathBuf>),
    /// A new document.
    New,
}

/// What is said instead of opening a window.
#[derive(Debug, PartialEq, Eq)]
pub struct Answer {
    text: String,
    /// Whether what was asked for is not understood.
    refused: bool,
}

/// Read what follows an application's name on the command line. A path that
/// begins with a hyphen is a document where there is one by that name, or
/// after `--`.
pub fn read(
    application: &str,
    format: &str,
    mut arguments: impl Iterator<Item = OsString>,
) -> Result<Start, Answer> {
    let Some(first) = arguments.next() else {
        return Ok(Start::Document(None));
    };
    let answer = |text| {
        Err(Answer {
            text,
            refused: false,
        })
    };
    match first.to_str() {
        Some(NEW) => Ok(Start::New),
        Some("--") => Ok(Start::Document(arguments.next().map(PathBuf::from))),
        Some("-h" | "--help") => answer(help(application, format)),
        Some("-V" | "--version") => answer(version(application)),
        Some(option) if option.starts_with('-') && !PathBuf::from(option).exists() => Err(Answer {
            text: format!("{application}: unknown option {option}\nTry {application} --help."),
            refused: true,
        }),
        _ => Ok(Start::Document(Some(PathBuf::from(first)))),
    }
}

impl Answer {
    /// Say it, and end the process: with 0, or with 2 for what is not
    /// understood.
    pub fn give(&self, application: &str) -> ! {
        if heard() {
            if self.refused {
                eprintln!("{}", self.text);
            } else {
                println!("{}", self.text);
            }
        } else {
            rfd::MessageDialog::new()
                .set_title(application)
                .set_description(&self.text)
                .show();
        }
        std::process::exit(if self.refused { 2 } else { 0 })
    }
}

/// Whether what is printed goes anywhere. A Windows application is given no
/// console, and has somewhere to print only where its output is redirected.
fn heard() -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle as _;
        !std::io::stdout().as_raw_handle().is_null()
    }
    #[cfg(not(windows))]
    true
}

fn version(application: &str) -> String {
    format!("{application} {}", env!("CARGO_PKG_VERSION"))
}

fn help(application: &str, format: &str) -> String {
    format!(
        "\
{version}: open, edit and save {format} documents

Usage: {application} [FILE]

Options:
      --new        Start a new document
  -h, --help       Print help
  -V, --version    Print version",
        version = version(application)
    )
}

#[cfg(test)]
mod tests {
    use super::{Answer, Start, read};
    use std::path::PathBuf;

    fn started(arguments: &[&str]) -> Result<Start, Answer> {
        let arguments = arguments.iter().map(std::ffi::OsString::from);
        read("xodt", "OpenDocument Text", arguments)
    }

    #[test]
    fn a_path_is_a_document_and_nothing_is_an_empty_window() {
        let document = |path: &str| Ok(Start::Document(Some(PathBuf::from(path))));
        assert_eq!(started(&[]), Ok(Start::Document(None)));
        assert_eq!(started(&["a.odt"]), document("a.odt"));
        assert_eq!(started(&["--", "--help"]), document("--help"));
        assert_eq!(started(&["--new"]), Ok(Start::New));
    }

    #[test]
    fn help_and_version_are_answered() {
        for option in ["-h", "--help"] {
            let answer = started(&[option]).expect_err("no window opens");
            assert!(!answer.refused);
            assert!(answer.text.contains("Usage: xodt [FILE]"));
        }
        for option in ["-V", "--version"] {
            let answer = started(&[option]).expect_err("no window opens");
            assert!(!answer.refused);
            assert_eq!(answer.text, format!("xodt {}", env!("CARGO_PKG_VERSION")));
        }
    }

    #[test]
    fn an_option_it_does_not_have_is_refused_by_name() {
        let answer = started(&["--no-such-option"]).expect_err("no window opens");
        assert!(answer.refused);
        assert!(answer.text.contains("--no-such-option"));
    }
}
