//! Page selections typed by the user, such as `1-3, 5, 9-7`, checked against a PDF's page
//! count (#21, #26).
//!
//! A selection is a comma-separated list of pages and ranges, 1-based. A range may run
//! backwards (`9-7` is pages 9, 8 and 7), and a page may be listed more than once. Spaces
//! are ignored. An empty selection means every page. Only digits, `-` and `,` are accepted,
//! so a selection handed to qpdf is always in its plain numeric form: qpdf's own extras, such
//! as `z` for the last page, `r` for counting from the end and `:even`, are not.

use std::fmt;
use std::ops::RangeInclusive;

/// Longer selections are refused before they are read.
pub const MAX_SELECTION_LEN: usize = 1000;

/// A checked page selection: 1-based ranges in the order they were typed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageSelection(Vec<RangeInclusive<u32>>);

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SelectionError {
    /// Something other than page numbers, `-`, `,` and spaces, or a part such as `1-2-3`.
    Invalid,
    /// Page 0, which does not exist: pages count from 1.
    Zero,
    /// A page after the last one.
    PastEnd { page: u32, pages: u32 },
    /// More than [`MAX_SELECTION_LEN`] characters.
    TooLong,
}

impl fmt::Display for SelectionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid => {
                f.write_str("Type pages as numbers and ranges separated by commas, such as 1-3, 5.")
            }
            Self::Zero => f.write_str("Pages are counted from 1."),
            Self::PastEnd { page, pages: 1 } => {
                write!(f, "There is no page {page}: this PDF has 1 page.")
            }
            Self::PastEnd { page, pages } => {
                write!(f, "There is no page {page}: this PDF has {pages} pages.")
            }
            Self::TooLong => f.write_str("This page list is too long."),
        }
    }
}

impl std::error::Error for SelectionError {}

impl PageSelection {
    /// Every page of a PDF with `pages` pages.
    pub fn all(pages: u32) -> Self {
        Self(std::iter::once(1..=pages.max(1)).collect())
    }

    /// Reads `text` for a PDF with `pages` pages. Blank text is every page.
    pub fn parse(text: &str, pages: u32) -> Result<Self, SelectionError> {
        if text.len() > MAX_SELECTION_LEN {
            return Err(SelectionError::TooLong);
        }
        if text.trim().is_empty() {
            return Ok(Self::all(pages));
        }
        let page = |part: &str| -> Result<u32, SelectionError> {
            let part = part.trim();
            if part.is_empty() || !part.bytes().all(|b| b.is_ascii_digit()) {
                return Err(SelectionError::Invalid);
            }
            // Too many digits for a u32 is past the end of any PDF.
            let number = part.parse::<u32>().unwrap_or(u32::MAX);
            match number {
                0 => Err(SelectionError::Zero),
                n if n > pages => Err(SelectionError::PastEnd { page: n, pages }),
                n => Ok(n),
            }
        };
        let mut ranges = Vec::new();
        for part in text.split(',') {
            let range = match part.split_once('-') {
                Some((first, last)) => page(first)?..=page(last)?,
                None => {
                    let single = page(part)?;
                    single..=single
                }
            };
            ranges.push(range);
        }
        Ok(Self(ranges))
    }

    /// How many pages the selection picks, counting repeats.
    pub fn count(&self) -> u64 {
        self.0
            .iter()
            .map(|range| u64::from(range.start().abs_diff(*range.end())) + 1)
            .sum()
    }

    /// Every page the selection picks, each once, as ascending ranges: `5,3-1,2` gives
    /// `1-3,5`. For changes such as rotation, where picking a page twice must not change it
    /// twice.
    pub fn distinct(&self) -> Self {
        let mut spans: Vec<(u32, u32)> = self
            .0
            .iter()
            .map(|range| {
                let (a, b) = (*range.start(), *range.end());
                (a.min(b), a.max(b))
            })
            .collect();
        spans.sort_unstable();
        let mut merged: Vec<RangeInclusive<u32>> = Vec::new();
        for (first, last) in spans {
            match merged.last_mut() {
                Some(previous) if first <= previous.end().saturating_add(1) => {
                    if last > *previous.end() {
                        *previous = *previous.start()..=last;
                    }
                }
                _ => merged.push(first..=last),
            }
        }
        Self(merged)
    }

    /// Every page of a PDF with `pages` pages that the selection does not pick, as ascending
    /// ranges: `2,4-3` of 6 pages gives `1,5-6`. Empty when it picks every page.
    pub fn without(&self, pages: u32) -> Self {
        // The first page not yet accounted for, wide enough to step past page u32::MAX.
        let mut next: u64 = 1;
        let mut left = Vec::new();
        let page = |number: u64| u32::try_from(number).expect("a page before a picked one");
        for range in self.distinct().0 {
            let (first, last) = (u64::from(*range.start()), u64::from(*range.end()));
            if first > next {
                left.push(page(next)..=page(first - 1));
            }
            next = last + 1;
        }
        if next <= u64::from(pages) {
            left.push(page(next)..=pages);
        }
        Self(left)
    }

    /// The selection in qpdf's page-range syntax, such as `1-3,5,9-7`.
    pub fn to_qpdf(&self) -> String {
        self.0
            .iter()
            .map(|range| {
                if range.start() == range.end() {
                    range.start().to_string()
                } else {
                    format!("{}-{}", range.start(), range.end())
                }
            })
            .collect::<Vec<_>>()
            .join(",")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selections_keep_their_order_and_count_repeats() {
        let selection = PageSelection::parse(" 1-3, 5 ,9-7,5", 9).unwrap();
        assert_eq!(selection.to_qpdf(), "1-3,5,9-7,5");
        assert_eq!(selection.count(), 8);
        assert_eq!(PageSelection::parse("", 4).unwrap().to_qpdf(), "1-4");
        assert_eq!(PageSelection::parse("  ", 1).unwrap().to_qpdf(), "1");
        assert_eq!(PageSelection::all(20_000).count(), 20_000);
        assert_eq!(PageSelection::parse("2-2", 3).unwrap().to_qpdf(), "2");
    }

    #[test]
    fn distinct_pages_are_each_picked_once_in_order() {
        let distinct = |text: &str| PageSelection::parse(text, 20).unwrap().distinct();
        assert_eq!(distinct("5,3-1,2").to_qpdf(), "1-3,5");
        assert_eq!(distinct("9-7,4,4,6,1-2,3").to_qpdf(), "1-4,6-9");
        assert_eq!(distinct("2-2,2").to_qpdf(), "2");
        assert_eq!(distinct("").to_qpdf(), "1-20");
        assert_eq!(distinct("20-1,1-20").count(), 20);
    }

    #[test]
    fn the_pages_left_are_every_page_not_picked() {
        let without = |text: &str, pages| {
            let selection = PageSelection::parse(text, pages).unwrap().without(pages);
            (selection.to_qpdf(), selection.count())
        };
        assert_eq!(without("2,4-3", 6), ("1,5-6".into(), 3));
        assert_eq!(without("1", 3), ("2-3".into(), 2));
        assert_eq!(without("3", 3), ("1-2".into(), 2));
        assert_eq!(without("2,2", 3), ("1,3".into(), 2));
        assert_eq!(without("3-1", 3), (String::new(), 0));
        assert_eq!(without("", 4), (String::new(), 0));
        assert_eq!(without("1", 1), (String::new(), 0));
        // The last page a u32 can number is left out like any other.
        let max = u32::MAX;
        assert_eq!(without("1-4294967295", max), (String::new(), 0));
        assert_eq!(
            without("4294967295", max),
            ("1-4294967294".into(), u64::from(max) - 1)
        );
        assert_eq!(
            without("2", max),
            (format!("1,3-{max}"), u64::from(max) - 1)
        );
    }

    #[test]
    fn anything_but_numbers_and_ranges_is_refused() {
        for bad in [
            "z", "1-z", "r1", "1:even", "1-2-3", "1,,2", ",", "-", "1-", "-3", "1.5", "+1", "１",
            "1 2", "--file=x",
        ] {
            assert_eq!(
                PageSelection::parse(bad, 9),
                Err(SelectionError::Invalid),
                "{bad}"
            );
        }
        assert_eq!(PageSelection::parse("0", 9), Err(SelectionError::Zero));
        assert_eq!(PageSelection::parse("3-0", 9), Err(SelectionError::Zero));
        assert_eq!(
            PageSelection::parse("2,10", 9),
            Err(SelectionError::PastEnd { page: 10, pages: 9 })
        );
        assert_eq!(
            PageSelection::parse("99999999999", 9),
            Err(SelectionError::PastEnd {
                page: u32::MAX,
                pages: 9
            })
        );
        assert_eq!(
            PageSelection::parse(&"1,".repeat(600), 9),
            Err(SelectionError::TooLong)
        );
    }

    #[test]
    fn messages_say_what_to_type() {
        assert_eq!(
            SelectionError::PastEnd { page: 4, pages: 1 }.to_string(),
            "There is no page 4: this PDF has 1 page."
        );
        assert_eq!(
            SelectionError::PastEnd { page: 12, pages: 9 }.to_string(),
            "There is no page 12: this PDF has 9 pages."
        );
    }
}
