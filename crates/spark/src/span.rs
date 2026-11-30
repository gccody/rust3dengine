//! Source locations.
//!
//! Every token, AST node, typed IR node and bytecode instruction carries a
//! [`Span`] so that compile-time diagnostics and runtime errors can point at
//! the exact piece of source text responsible.

use std::fmt;

/// A region of source text.
///
/// `start` and `end` are byte offsets into the source (`end` is exclusive).
/// `line` and `col` are the **1-based** line and column of `start`; the column
/// counts Unicode scalar values, not bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Span {
    /// Byte offset of the first byte of the region.
    pub start: u32,
    /// Byte offset one past the last byte of the region.
    pub end: u32,
    /// 1-based line number of `start`.
    pub line: u32,
    /// 1-based column (in characters) of `start`.
    pub col: u32,
}

impl Span {
    /// Creates a new span.
    #[must_use]
    pub const fn new(start: u32, end: u32, line: u32, col: u32) -> Self {
        Self {
            start,
            end,
            line,
            col,
        }
    }

    /// Returns a span covering `self` through `other`.
    ///
    /// The line/column of the result are those of `self`.
    #[must_use]
    pub fn to(self, other: Span) -> Span {
        Span {
            start: self.start.min(other.start),
            end: self.end.max(other.end),
            line: self.line,
            col: self.col,
        }
    }

    /// Length of the span in bytes.
    #[must_use]
    pub const fn len(&self) -> u32 {
        self.end.saturating_sub(self.start)
    }

    /// Returns `true` if the span covers no bytes.
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.end <= self.start
    }
}

impl fmt::Display for Span {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.line, self.col)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn to_merges_ranges_and_keeps_start_position() {
        let a = Span::new(4, 6, 2, 3);
        let b = Span::new(10, 14, 2, 9);
        let m = a.to(b);
        assert_eq!(m, Span::new(4, 14, 2, 3));
        assert_eq!(m.len(), 10);
        assert!(!m.is_empty());
    }

    #[test]
    fn display_is_line_colon_col() {
        assert_eq!(Span::new(0, 1, 7, 12).to_string(), "7:12");
        assert!(Span::new(3, 3, 1, 1).is_empty());
    }
}
