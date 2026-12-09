//! File paths inside FFmpeg filter arguments (#132, docs/architecture/subtitles.md
//! section 6). Every path that goes into a filter graph is built here, never formatted at
//! the call site.
//!
//! FFmpeg reads a filter graph at two levels, as its "Notes on filtergraph escaping"
//! describe. The filter's option string is split at `:`, and `\` and `'` escape; the whole
//! graph is split at `[`, `]`, `,` and `;`, and `\` and `'` escape there too. A value is
//! escaped for the first level, then the result for the second. FFmpeg is started without
//! a shell, so there is no third level.

// The burn-in job uses this module in a later PR.
#![cfg_attr(not(test), allow(dead_code))]

use std::path::Path;

/// Escapes `value` with a backslash before each character in `special`.
fn escape(value: &str, special: &[char]) -> String {
    let mut escaped = String::with_capacity(value.len() + 8);
    for c in value.chars() {
        if special.contains(&c) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// A filter option value, escaped for both levels, so that `name=` followed by it is one
/// option inside a filter graph.
pub fn filter_value(value: &str) -> String {
    let option = escape(value, &['\\', '\'', ':']);
    escape(&option, &['\\', '\'', '[', ']', ',', ';'])
}

/// A file path as a filter option value, such as `subtitles=filename=` followed by it.
///
/// Returns `None` for a path that is not valid Unicode, which FFmpeg's argument list cannot
/// carry exactly either.
pub fn filter_path(path: &Path) -> Option<String> {
    path.to_str().map(filter_value)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// FFmpeg's `av_get_token`: reads up to an unescaped character in `term`, dropping one
    /// level of `\` escapes and `'` quotes, and trimming unquoted whitespace at the ends.
    fn get_token<'a>(input: &'a str, term: &[char]) -> (String, &'a str) {
        let mut out = String::new();
        let mut end = 0;
        let mut chars = input.char_indices().peekable();
        while let Some(&(_, c)) = chars.peek() {
            if c.is_ascii_whitespace() {
                chars.next();
            } else {
                break;
            }
        }
        let mut rest = "";
        while let Some((i, c)) = chars.next() {
            if term.contains(&c) {
                rest = &input[i..];
                break;
            }
            if c == '\\' {
                if let Some((_, next)) = chars.next() {
                    out.push(next);
                    end = out.len();
                }
            } else if c == '\'' {
                for (_, quoted) in chars.by_ref() {
                    if quoted == '\'' {
                        break;
                    }
                    out.push(quoted);
                }
                end = out.len();
            } else {
                out.push(c);
                if !c.is_ascii_whitespace() {
                    end = out.len();
                }
            }
        }
        out.truncate(end);
        (out, rest)
    }

    /// What FFmpeg makes of `subtitles=filename=<value>:si=1` followed by `,scale=2:2`:
    /// the filename option's value, and what is left of the graph after the filter.
    fn parse(value: &str) -> (String, String) {
        let graph = format!("subtitles=filename={value}:si=1,scale=2:2");
        // The graph parser takes the filter name, then its options up to `[],;`.
        let options = graph.strip_prefix("subtitles=").unwrap();
        let (options, after) = get_token(options, &['[', ']', ',', ';']);
        // The filter splits its options at `:`; `filename` is the first.
        let first = options.strip_prefix("filename=").unwrap();
        let (filename, others) = get_token(first, &[':']);
        assert_eq!(others, ":si=1", "the next option survives");
        (filename, after.to_string())
    }

    #[test]
    fn every_special_character_reaches_the_filter_unchanged() {
        let paths = [
            r"C:\Users\me\Videos\film.srt",
            r"C:\Films\Director's cut\film.srt",
            r"C:\Films\[2024] film, part 1; final\film.srt",
            r"C:\Films\a\'b\\c\film.srt",
            r"\\server\share\Films\film.srt",
            r"C:\Films\فيلم\字幕 trailing space .srt",
            r"C:\Films\=equals=\film.srt",
            r"C:\Films\:colon:\film.srt",
            "C:\\Films\\'''\\film.srt",
        ];
        for path in paths {
            let escaped = filter_path(Path::new(path)).unwrap();
            let (filename, after) = parse(&escaped);
            assert_eq!(filename, path, "escaped as {escaped}");
            assert_eq!(after, ",scale=2:2", "the graph continues after {escaped}");
        }
    }

    #[test]
    fn escapes_each_level_as_ffmpeg_documents() {
        // The example in FFmpeg's "Notes on filtergraph escaping".
        assert_eq!(
            filter_value("this is a 'string': may contain one, or more, special characters"),
            r"this is a \\\'string\\\'\\: may contain one\, or more\, special characters"
        );
        assert_eq!(filter_value(r"C:\a"), r"C\\:\\\\a");
        assert_eq!(filter_value("[x];y"), r"\[x\]\;y");
        assert_eq!(filter_value("plain name.srt"), "plain name.srt");
    }

    #[cfg(windows)]
    #[test]
    fn a_path_that_is_not_unicode_is_refused() {
        use std::ffi::OsString;
        use std::os::windows::ffi::OsStringExt;
        // An unpaired surrogate is a valid Windows file name but not Unicode.
        let name = OsString::from_wide(&[0x0043, 0x003A, 0x005C, 0xD800, 0x002E]);
        assert_eq!(filter_path(Path::new(&name)), None);
    }
}
