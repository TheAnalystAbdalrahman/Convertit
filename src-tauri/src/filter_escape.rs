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

/// The characters FFmpeg trims from both ends of an unescaped token (`av_get_token`).
const TRIMMED: [char; 4] = [' ', '\n', '\t', '\r'];

/// Escapes `value` with a backslash before each character in `special`, and before a
/// character FFmpeg would trim at either end, so that the token keeps it.
fn escape(value: &str, special: &[char]) -> String {
    let mut escaped = String::with_capacity(value.len() + 8);
    let last = value.chars().count().saturating_sub(1);
    for (position, c) in value.chars().enumerate() {
        let at_end = position == 0 || position == last;
        if special.contains(&c) || (at_end && TRIMMED.contains(&c)) {
            escaped.push('\\');
        }
        escaped.push(c);
    }
    escaped
}

/// A filter option value, escaped for both levels, so that `name=` followed by it is one
/// option inside a filter graph, whether or not another option follows it.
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

    /// FFmpeg's `av_get_token` (libavutil/avstring.c), step for step: it skips the trimmed
    /// characters, then reads up to an unescaped character in `term`. It drops a backslash
    /// before any character but keeps one at the very end, drops the quotes of a closed
    /// quote, and trims the trimmed characters from the end, but not escaped or closed-quoted
    /// ones.
    fn get_token<'a>(input: &'a str, term: &[char]) -> (String, &'a str) {
        let input = input.trim_start_matches(TRIMMED);
        let mut out = String::new();
        let mut end = 0;
        let mut rest = "";
        let mut chars = input.char_indices().peekable();
        while let Some(&(i, c)) = chars.peek() {
            if term.contains(&c) {
                rest = &input[i..];
                break;
            }
            chars.next();
            if c == '\\' {
                match chars.next() {
                    Some((_, next)) => {
                        out.push(next);
                        end = out.len();
                    }
                    None => out.push(c),
                }
            } else if c == '\'' {
                let mut closed = false;
                for (_, quoted) in chars.by_ref() {
                    if quoted == '\'' {
                        closed = true;
                        break;
                    }
                    out.push(quoted);
                }
                if closed {
                    end = out.len();
                }
            } else {
                out.push(c);
            }
        }
        while out.len() > end && out.ends_with(TRIMMED) {
            out.pop();
        }
        (out, rest)
    }

    #[test]
    fn the_model_reads_tokens_as_ffmpeg_does() {
        let term = [':'];
        assert_eq!(get_token(" \t a b \r\n:x", &term), ("a b".into(), ":x"));
        // A backslash at the very end is kept; an unclosed quote protects nothing.
        assert_eq!(get_token(r"a\", &term), (r"a\".into(), ""));
        assert_eq!(get_token("a'b  ", &term), ("ab".into(), ""));
        assert_eq!(get_token("'a  '", &term), ("a  ".into(), ""));
        assert_eq!(get_token(r"a\  ", &term), ("a ".into(), ""));
        // A form feed is not one of the trimmed characters.
        assert_eq!(get_token("a\u{c}", &term), ("a\u{c}".into(), ""));
    }

    /// What FFmpeg makes of `subtitles=filename=<value>` and `others`, followed by
    /// `,scale=2:2`: the filename option's value, and what is left of the graph after the
    /// filter.
    fn parse(value: &str, others: &str) -> (String, String) {
        let graph = format!("subtitles=filename={value}{others},scale=2:2");
        // The graph parser takes the filter name, then its options up to `[],;`.
        let options = graph.strip_prefix("subtitles=").unwrap();
        let (options, after) = get_token(options, &['[', ']', ',', ';']);
        // The filter splits its options at `:`; `filename` is the first.
        let first = options.strip_prefix("filename=").unwrap();
        let (filename, rest) = get_token(first, &[':']);
        assert_eq!(rest, others, "the next option survives");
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
            r"C:\Films\ends in a backslash\",
            r"C:\Films\ends in spaces  ",
            "  starts with spaces",
            "\tC:\\Films\\tabs and line ends\r\n",
            "  ",
            " ",
            "",
        ];
        for path in paths {
            let escaped = filter_path(Path::new(path)).unwrap();
            // The value reads the same whether another option follows it or not.
            for others in [":si=1", ""] {
                let (filename, after) = parse(&escaped, others);
                assert_eq!(filename, path, "escaped as {escaped}");
                assert_eq!(after, ",scale=2:2", "the graph continues after {escaped}");
            }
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
        // One escaped character at each end keeps a whole run of spaces, at both levels.
        assert_eq!(filter_value("  a  "), r"\\  a \\\ ");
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
