//! Reading an `OpenFormula` expression into a tree.
//!
//! What is read is the expression as ODF stores it, `of:=SUM([.A1:.B2])`:
//! references in brackets, `;` between a function's arguments, and strings in
//! double quotes with a quote doubled inside. Anything outside the core this
//! reads, a named range, a whole column, an array, is [`Unsupported`], and the
//! cell keeps the result its producer wrote.

// Author: David M. Anderson
// Built with AI assistance (Claude, Anthropic)

use super::{Address, Expr, Op, Reference, Unsupported};
use crate::doc::{MAX_COLUMNS, MAX_ROWS};
use crate::formula::Error;

/// Read a formula as ODF writes it, with or without the `of:` namespace.
///
/// # Errors
///
/// The formula is in another namespace, or uses something this does not read.
pub fn parse(formula: &str) -> Result<Expr, Unsupported> {
    Movable::read(formula)?.at(0, 0)
}

/// A formula read once, to be worked out at many cells: its relative
/// references go with it, and its absolute ones stay, as
/// [`shifted`](super::shifted) moves its text.
#[derive(Debug)]
pub(crate) struct Movable {
    tokens: Vec<Token>,
}

impl Movable {
    pub(crate) fn read(formula: &str) -> Result<Self, Unsupported> {
        let body = formula
            .strip_prefix("of:")
            .unwrap_or(formula)
            .trim_start()
            .strip_prefix('=')
            .ok_or(Unsupported)?;
        Ok(Self {
            tokens: tokens(body)?,
        })
    }

    /// Whether it reads the same at every cell.
    pub(crate) fn is_fixed(&self) -> bool {
        !self.tokens.iter().any(|token| match token {
            Token::Bracket(bracket) => std::iter::once(&bracket.first)
                .chain(&bracket.last)
                .any(|end| !end.fixed_row || !end.fixed_column),
            _ => false,
        })
    }

    /// The formula as it reads from a cell `rows` down and `columns` across
    /// from where it was written.
    pub(crate) fn at(&self, rows: isize, columns: isize) -> Result<Expr, Unsupported> {
        let tokens = self
            .tokens
            .iter()
            .map(|token| match token {
                Token::Bracket(bracket) => bracket.at(rows, columns),
                token => token.clone(),
            })
            .collect();
        let mut parser = Parser { tokens, at: 0 };
        let expr = parser.comparison()?;
        if parser.at == parser.tokens.len() {
            Ok(expr)
        } else {
            Err(Unsupported)
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
enum Token {
    Number(f64),
    Text(String),
    /// A reference as it is written, which [`Movable::at`] makes a
    /// `Reference` or an `Error`.
    Bracket(Bracket),
    Reference(Reference),
    Name(String),
    Error(Error),
    Op(&'static str),
    Open,
    Close,
    Separator,
}

fn tokens(source: &str) -> Result<Vec<Token>, Unsupported> {
    let chars: Vec<char> = source.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        match c {
            ' ' | '\t' | '\n' | '\r' => i += 1,
            '(' => {
                out.push(Token::Open);
                i += 1;
            }
            ')' => {
                out.push(Token::Close);
                i += 1;
            }
            ';' => {
                out.push(Token::Separator);
                i += 1;
            }
            '"' => out.push(Token::Text(quoted(&chars, &mut i)?)),
            '[' => out.push(Token::Bracket(bracket(&bracketed(&chars, &mut i)?)?)),
            '#' => {
                let rest: String = chars[i..].iter().collect();
                let (error, length) = Error::ALL
                    .iter()
                    .find_map(|error| {
                        rest.starts_with(error.code())
                            .then(|| (*error, error.code().chars().count()))
                    })
                    .ok_or(Unsupported)?;
                out.push(Token::Error(error));
                i += length;
            }
            '0'..='9' | '.' => out.push(Token::Number(number(&chars, &mut i)?)),
            c if c.is_alphabetic() || c == '_' => {
                let start = i;
                while i < chars.len()
                    && (chars[i].is_alphanumeric()
                        || chars[i] == '_'
                        || chars[i] == '.'
                        || (chars[i] == ':' && chars.get(i + 1).is_some_and(|c| c.is_alphabetic())))
                {
                    i += 1;
                }
                out.push(Token::Name(
                    chars[start..i].iter().collect::<String>().to_uppercase(),
                ));
            }
            _ => {
                let two: String = chars[i..chars.len().min(i + 2)].iter().collect();
                let op = ["<>", "<=", ">="]
                    .into_iter()
                    .find(|op| two == *op)
                    .or_else(|| {
                        ["+", "-", "*", "/", "^", "&", "=", "<", ">", "%"]
                            .into_iter()
                            .find(|op| op.starts_with(c))
                    })
                    .ok_or(Unsupported)?;
                out.push(Token::Op(op));
                i += op.len();
            }
        }
    }
    Ok(out)
}

/// A string from its opening quote, with a doubled quote standing for one.
fn quoted(chars: &[char], i: &mut usize) -> Result<String, Unsupported> {
    let mut text = String::new();
    *i += 1;
    loop {
        match chars.get(*i) {
            Some('"') if chars.get(*i + 1) == Some(&'"') => {
                text.push('"');
                *i += 2;
            }
            Some('"') => {
                *i += 1;
                return Ok(text);
            }
            Some(c) => {
                text.push(*c);
                *i += 1;
            }
            None => return Err(Unsupported),
        }
    }
}

/// What is between a reference's brackets, a quoted sheet name's `]` included.
fn bracketed(chars: &[char], i: &mut usize) -> Result<String, Unsupported> {
    let mut inside = String::new();
    let mut in_quotes = false;
    *i += 1;
    loop {
        match chars.get(*i) {
            Some('\'') => {
                in_quotes = !in_quotes;
                inside.push('\'');
            }
            Some(']') if !in_quotes => {
                *i += 1;
                return Ok(inside);
            }
            Some(c) => inside.push(*c),
            None => return Err(Unsupported),
        }
        *i += 1;
    }
}

/// A number, with a decimal point and an exponent where it has them.
fn number(chars: &[char], i: &mut usize) -> Result<f64, Unsupported> {
    let start = *i;
    while *i < chars.len() && (chars[*i].is_ascii_digit() || chars[*i] == '.') {
        *i += 1;
    }
    if *i < chars.len() && (chars[*i] == 'E' || chars[*i] == 'e') {
        let mut j = *i + 1;
        if j < chars.len() && (chars[j] == '+' || chars[j] == '-') {
            j += 1;
        }
        if j < chars.len() && chars[j].is_ascii_digit() {
            *i = j;
            while *i < chars.len() && chars[*i].is_ascii_digit() {
                *i += 1;
            }
        }
    }
    chars[start..*i]
        .iter()
        .collect::<String>()
        .parse()
        .map_err(|_| Unsupported)
}

/// One end of a reference as it is written: the sheet it names, if any, and
/// the cell, counting from zero, which may be off the sheet.
#[derive(Debug, Clone, PartialEq)]
struct End {
    sheet: Option<String>,
    row: isize,
    column: isize,
    fixed_row: bool,
    fixed_column: bool,
}

impl End {
    /// The cell from a cell `rows` down and `columns` across from where the
    /// end was written, or `None` where it is off the sheet.
    fn at(&self, rows: isize, columns: isize) -> Option<Address> {
        let (row, column) = self.moved(rows, columns);
        Some(Address {
            row: usize::try_from(row).ok().filter(|row| *row < MAX_ROWS)?,
            column: usize::try_from(column)
                .ok()
                .filter(|column| *column < MAX_COLUMNS)?,
        })
    }

    fn moved(&self, rows: isize, columns: isize) -> (isize, isize) {
        let along = |at: isize, fixed: bool, by: isize| {
            if fixed { at } else { at.saturating_add(by) }
        };
        (
            along(self.row, self.fixed_row, rows),
            along(self.column, self.fixed_column, columns),
        )
    }
}

/// A reference as it is written, to one cell or to a range.
#[derive(Debug, Clone, PartialEq)]
struct Bracket {
    first: End,
    last: Option<End>,
}

impl Bracket {
    /// The reference from a cell `rows` down and `columns` across. One moved
    /// off the sheet's top or left edge is `#REF!`, and one past its last row
    /// or column is a name `LibreOffice` does not know.
    fn at(&self, rows: isize, columns: isize) -> Token {
        let last = self.last.as_ref().unwrap_or(&self.first);
        let (Some(from), Some(to)) = (self.first.at(rows, columns), last.at(rows, columns)) else {
            let before = [&self.first, last].into_iter().any(|end| {
                let (row, column) = end.moved(rows, columns);
                row < 0 || column < 0
            });
            return Token::Error(if before && (rows, columns) != (0, 0) {
                Error::Reference
            } else {
                Error::Name
            });
        };
        Token::Reference(Reference {
            sheet: self.first.sheet.clone(),
            from: Address {
                row: from.row.min(to.row),
                column: from.column.min(to.column),
            },
            to: Address {
                row: from.row.max(to.row),
                column: from.column.max(to.column),
            },
        })
    }
}

/// Read what is inside a reference's brackets: `.A1`, `$Sheet.$A$1`,
/// `'A sheet'.A1:.B2`.
fn bracket(inside: &str) -> Result<Bracket, Unsupported> {
    let mut parts = Vec::new();
    let mut quoted = false;
    let mut start = 0;
    for (at, c) in inside.char_indices() {
        match c {
            '\'' => quoted = !quoted,
            ':' if !quoted => {
                parts.push(&inside[start..at]);
                start = at + 1;
            }
            _ => {}
        }
    }
    parts.push(&inside[start..]);
    match parts.as_slice() {
        [one] => Ok(Bracket {
            first: end(one)?,
            last: None,
        }),
        [first, last] => Ok(Bracket {
            first: end(first)?,
            last: Some(end(last)?),
        }),
        _ => Err(Unsupported),
    }
}

/// Read one end of a reference.
fn end(text: &str) -> Result<End, Unsupported> {
    let mut quoted = false;
    let mut dot = None;
    for (at, c) in text.char_indices() {
        match c {
            '\'' => quoted = !quoted,
            '.' if !quoted => dot = Some(at),
            _ => {}
        }
    }
    let dot = dot.ok_or(Unsupported)?;
    let sheet = text[..dot].trim_start_matches('$');
    let sheet = if sheet.is_empty() {
        None
    } else if let Some(inner) = sheet.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')) {
        Some(inner.replace("''", "'"))
    } else {
        Some(sheet.to_owned())
    };
    let cell = &text[dot + 1..];
    let written = cell.trim_start_matches('$');
    let letters = written
        .find(|c: char| !c.is_ascii_alphabetic())
        .unwrap_or(written.len());
    let (letters, rest) = written.split_at(letters);
    let digits = rest.trim_start_matches('$');
    if letters.is_empty() || digits.is_empty() || !digits.chars().all(|c| c.is_ascii_digit()) {
        return Err(Unsupported);
    }
    let column = letters.to_ascii_uppercase().bytes().fold(0isize, |n, b| {
        n.saturating_mul(26)
            .saturating_add(isize::from(b - b'A') + 1)
    });
    // Too many digits to count is past the last row, like any other row there.
    let row = digits.parse::<isize>().unwrap_or(isize::MAX);
    Ok(End {
        sheet,
        row: row - 1,
        column: column - 1,
        fixed_row: rest.starts_with('$'),
        fixed_column: cell.starts_with('$'),
    })
}

/// Whether a name is a cell, or a range of them, with an end past the sheet's
/// last row or column, which `LibreOffice` writes without the brackets of a
/// reference, `XFE1` or `A1:XFE1`, and reads as a name it does not know.
fn past_the_grid(name: &str) -> bool {
    let ends: Option<Vec<Option<Address>>> = name
        .split(':')
        .map(|name| match end(&format!(".{name}")) {
            Ok(end) if end.sheet.is_none() => Some(end.at(0, 0)),
            _ => None,
        })
        .collect();
    ends.is_some_and(|ends| ends.len() <= 2 && ends.contains(&None))
}

struct Parser {
    tokens: Vec<Token>,
    at: usize,
}

impl Parser {
    fn peek(&self) -> Option<&Token> {
        self.tokens.get(self.at)
    }

    fn next(&mut self) -> Option<Token> {
        let token = self.tokens.get(self.at).cloned();
        self.at += 1;
        token
    }

    fn op(&mut self, ops: &[&'static str]) -> Option<&'static str> {
        match self.peek() {
            Some(Token::Op(op)) if ops.contains(op) => {
                let op = *op;
                self.at += 1;
                Some(op)
            }
            _ => None,
        }
    }

    fn binary(
        &mut self,
        ops: &[&'static str],
        next: fn(&mut Self) -> Result<Expr, Unsupported>,
    ) -> Result<Expr, Unsupported> {
        let mut left = next(self)?;
        while let Some(op) = self.op(ops) {
            let right = next(self)?;
            left = Expr::Binary(Op::of(op), Box::new(left), Box::new(right));
        }
        Ok(left)
    }

    fn comparison(&mut self) -> Result<Expr, Unsupported> {
        self.binary(&["=", "<>", "<", "<=", ">", ">="], Self::join)
    }

    fn join(&mut self) -> Result<Expr, Unsupported> {
        self.binary(&["&"], Self::sum)
    }

    fn sum(&mut self) -> Result<Expr, Unsupported> {
        self.binary(&["+", "-"], Self::product)
    }

    fn product(&mut self) -> Result<Expr, Unsupported> {
        self.binary(&["*", "/"], Self::power)
    }

    fn power(&mut self) -> Result<Expr, Unsupported> {
        self.binary(&["^"], Self::unary)
    }

    fn unary(&mut self) -> Result<Expr, Unsupported> {
        match self.op(&["-", "+"]) {
            Some("-") => Ok(Expr::Negate(Box::new(self.unary()?))),
            Some(_) => self.unary(),
            None => self.percent(),
        }
    }

    fn percent(&mut self) -> Result<Expr, Unsupported> {
        let mut expr = self.primary()?;
        while self.op(&["%"]).is_some() {
            expr = Expr::Percent(Box::new(expr));
        }
        Ok(expr)
    }

    fn primary(&mut self) -> Result<Expr, Unsupported> {
        match self.next().ok_or(Unsupported)? {
            Token::Number(n) => Ok(Expr::Number(n)),
            Token::Text(text) => Ok(Expr::Text(text)),
            Token::Reference(reference) => Ok(Expr::Reference(reference)),
            Token::Error(error) => Ok(Expr::Error(error)),
            Token::Open => {
                let inner = self.comparison()?;
                match self.next() {
                    Some(Token::Close) => Ok(inner),
                    _ => Err(Unsupported),
                }
            }
            Token::Name(name) => {
                if self.peek() != Some(&Token::Open) {
                    return past_the_grid(&name)
                        .then_some(Expr::Error(Error::Name))
                        .ok_or(Unsupported);
                }
                self.at += 1;
                let mut arguments = Vec::new();
                if self.peek() == Some(&Token::Close) {
                    self.at += 1;
                    return Ok(Expr::Call(name, arguments));
                }
                loop {
                    if matches!(self.peek(), Some(Token::Separator | Token::Close)) {
                        arguments.push(Expr::Missing);
                    } else {
                        arguments.push(self.comparison()?);
                    }
                    match self.next() {
                        Some(Token::Separator) => {}
                        Some(Token::Close) => break,
                        _ => return Err(Unsupported),
                    }
                }
                Ok(Expr::Call(name, arguments))
            }
            _ => Err(Unsupported),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{Error, Expr, Movable, Unsupported, parse};
    use crate::formula::shifted;

    /// A formula read once and moved is the formula its moved text reads as.
    #[test]
    fn a_formula_moved_reads_as_its_moved_text_does() {
        for formula in [
            "of:=[.A1]>[.$B$1]",
            "of:=SUM([.A1:.B2])+[.$C3]*[.D$4]",
            "of:=SUM([.B5:.$A$2])",
            "of:=[$Data.$A2]&\"[.A1]\"&['A sheet'.Z1:.AA9]",
            "of:=IF([.C3];;[.XFD1048576])",
            "of:=[.XFE1]+[.A1048577]",
            "of:=1+2",
        ] {
            for (rows, columns) in [(0, 0), (1, 0), (0, 1), (7, 30), (-1, 0), (0, -2), (-3, -3)] {
                assert_eq!(
                    Movable::read(formula).and_then(|f| f.at(rows, columns)),
                    parse(&shifted(formula, rows, columns)),
                    "{formula} moved {rows}, {columns}"
                );
            }
        }
    }

    #[test]
    fn a_row_with_too_many_digits_to_count_is_past_the_grid_wherever_it_moves() {
        let formula = Movable::read("of:=[.A99999999999999999999]").expect("read");
        for (rows, columns) in [(0, 0), (1, 0), (-1, 0)] {
            assert_eq!(formula.at(rows, columns), Ok(Expr::Error(Error::Name)));
        }
    }

    #[test]
    fn a_formula_that_cannot_be_read_cannot_be_read_wherever_it_moves() {
        for formula in ["of:=SUM([.B:.B])", "of:=[.A1"] {
            for (rows, columns) in [(0, 0), (1, 1), (-1, -2)] {
                let moved = Movable::read(formula).and_then(|f| f.at(rows, columns));
                assert_eq!(moved, Err(Unsupported), "{formula}");
            }
        }
    }

    #[test]
    fn only_a_formula_with_no_relative_reference_is_fixed() {
        let fixed = |formula: &str| Movable::read(formula).expect("read").is_fixed();
        assert!(fixed("of:=10"));
        assert!(fixed("of:=[.$A$1]+SUM([$Data.$B$2:.$C$3])"));
        assert!(!fixed("of:=[.$A1]"));
        assert!(!fixed("of:=SUM([.$A$1:.B$2])"));
    }
}
