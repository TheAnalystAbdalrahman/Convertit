//! Pure preview engine for bulk renames: applies rules and classifies every row.
//!
//! The module never touches the filesystem; callers pass each source folder's current
//! names. Names are `String`s, so callers convert `OsStr` names with `to_string_lossy`.
//!
//! Case-insensitive comparisons use [`fold_key`], full Unicode `to_uppercase`. That
//! over-folds compared with the NTFS upcase table (for example `ß` folds to `SS`), which
//! is the safe direction: it may report an extra collision but never misses one.
//! Unicode normalization is deliberately not applied: NTFS treats NFC and NFD spellings
//! as different names, so an NFC/NFD pair is a known limitation reported as distinct.

use std::collections::{HashMap, HashSet};
use std::fmt;

/// Explorer's `MAX_PATH` is 260 UTF-16 units including the terminating NUL, leaving 259
/// for the full path. Long-path-aware APIs accept more, but Explorer and many apps fail.
pub const MAX_PATH_UTF16: usize = 259;
/// Longest single NTFS name component, in UTF-16 code units.
pub const MAX_NAME_UTF16: usize = 255;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceFile {
    pub folder: String,
    pub name: String,
}

/// Names currently present in one folder, as listed by the caller.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FolderListing {
    pub folder: String,
    pub names: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CaseChange {
    Lower,
    Upper,
    /// Capitalizes the first letter of each word split by whitespace, `_` or `-`,
    /// and lowercases the rest.
    Title,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NumberPosition {
    Prefix,
    Suffix,
}

/// Number for row `i` is `start + i * step`, zero-padded to `pad_width` digits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Numbering {
    pub start: u64,
    pub step: u64,
    pub pad_width: usize,
    pub position: NumberPosition,
    pub separator: String,
}

/// One rename rule. Rules run in order on the stem; the extension is never changed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Rule {
    /// Literal (not regex) find/replace; an empty `find` does nothing.
    Replace {
        find: String,
        replace: String,
        case_sensitive: bool,
    },
    Prefix(String),
    Suffix(String),
    Number(Numbering),
    Case(CaseChange),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConflictReason {
    /// The same source file appears earlier in the batch.
    DuplicateSource,
    /// Another row in the batch targets the same name in the same folder.
    DuplicateTarget,
    /// The target is held by a file that is not being renamed away.
    ExistingFile,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InvalidReason {
    Empty,
    ForbiddenCharacter(char),
    ReservedName,
    TrailingDotOrSpace,
    NameTooLong,
    PathTooLong,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RowStatus {
    Unchanged,
    Ready,
    /// Needs a temporary name first: the target is freed by another batch rename
    /// (swaps, cycles, chains) or the change is case-only, which Windows cannot do in one step.
    NeedsStagedRename,
    Conflict {
        reason: ConflictReason,
    },
    Invalid {
        reason: InvalidReason,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RowPreview {
    pub original: String,
    pub proposed: String,
    pub status: RowStatus,
}

impl fmt::Display for ConflictReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::DuplicateSource => "This file is already listed in the batch",
            Self::DuplicateTarget => "Another file in the batch gets the same name",
            Self::ExistingFile => "A file with this name already exists in the folder",
        })
    }
}

impl fmt::Display for InvalidReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("The name is empty"),
            Self::ForbiddenCharacter(c) => write!(f, "The name contains the character {c:?}"),
            Self::ReservedName => f.write_str("Windows reserves this name for a device"),
            Self::TrailingDotOrSpace => f.write_str("The name ends with a dot or space"),
            Self::NameTooLong => write!(f, "The name exceeds {MAX_NAME_UTF16} characters"),
            Self::PathTooLong => write!(f, "The full path exceeds {MAX_PATH_UTF16} characters"),
        }
    }
}

/// Case-insensitive comparison key for names (see the module docs for its trade-offs).
pub fn fold_key(s: &str) -> String {
    s.to_uppercase()
}

fn folder_key(folder: &str) -> String {
    fold_key(folder.trim_end_matches(['\\', '/']))
}

/// Splits off the last `.ext`; a leading dot (`.gitignore`) is not an extension.
fn split_extension(name: &str) -> (&str, &str) {
    match name.rfind('.') {
        Some(i) if i > 0 => name.split_at(i),
        _ => (name, ""),
    }
}

/// Byte length of the case-insensitive match of `needle` (already folded) at the start of `hay`.
fn folded_prefix_len(hay: &str, needle: &[char]) -> Option<usize> {
    let mut matched = 0;
    for (idx, c) in hay.char_indices() {
        if matched == needle.len() {
            return Some(idx);
        }
        for u in c.to_uppercase() {
            if needle.get(matched) != Some(&u) {
                return None;
            }
            matched += 1;
        }
    }
    (matched == needle.len()).then_some(hay.len())
}

fn replace_folded(stem: &str, find: &str, replace: &str) -> String {
    let needle: Vec<char> = find.chars().flat_map(char::to_uppercase).collect();
    let mut out = String::with_capacity(stem.len());
    let mut i = 0;
    while let Some(c) = stem[i..].chars().next() {
        if let Some(len) = folded_prefix_len(&stem[i..], &needle) {
            out.push_str(replace);
            i += len;
        } else {
            out.push(c);
            i += c.len_utf8();
        }
    }
    out
}

fn title_case(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut word_start = true;
    for c in s.chars() {
        if c.is_whitespace() || c == '_' || c == '-' {
            out.push(c);
            word_start = true;
        } else if word_start {
            out.extend(c.to_uppercase());
            word_start = false;
        } else {
            out.extend(c.to_lowercase());
        }
    }
    out
}

impl Rule {
    fn apply(&self, stem: &str, index: usize) -> String {
        match self {
            Self::Replace { find, .. } if find.is_empty() => stem.to_owned(),
            Self::Replace {
                find,
                replace,
                case_sensitive: true,
            } => stem.replace(find.as_str(), replace),
            Self::Replace { find, replace, .. } => replace_folded(stem, find, replace),
            Self::Prefix(prefix) => format!("{prefix}{stem}"),
            Self::Suffix(suffix) => format!("{stem}{suffix}"),
            Self::Number(n) => {
                let offset = n
                    .step
                    .saturating_mul(u64::try_from(index).unwrap_or(u64::MAX));
                let value = n.start.saturating_add(offset);
                let number = format!("{value:0width$}", width = n.pad_width.min(MAX_NAME_UTF16));
                match n.position {
                    NumberPosition::Prefix => format!("{number}{}{stem}", n.separator),
                    NumberPosition::Suffix => format!("{stem}{}{number}", n.separator),
                }
            }
            Self::Case(CaseChange::Lower) => stem.to_lowercase(),
            Self::Case(CaseChange::Upper) => stem.to_uppercase(),
            Self::Case(CaseChange::Title) => title_case(stem),
        }
    }
}

/// Applies `rules` in order to the stem of `name`; `index` is the row's position in the batch.
pub fn apply_rules(rules: &[Rule], name: &str, index: usize) -> String {
    let (stem, extension) = split_extension(name);
    let stem = rules
        .iter()
        .fold(stem.to_owned(), |stem, rule| rule.apply(&stem, index));
    stem + extension
}

fn is_reserved(name: &str) -> bool {
    let base = name.find('.').map_or(name, |i| &name[..i]);
    let base = base.trim_end_matches(' ').to_uppercase();
    if matches!(
        base.as_str(),
        "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
    ) {
        return true;
    }
    ["COM", "LPT"].iter().any(|device| {
        base.strip_prefix(device).is_some_and(|rest| {
            let mut chars = rest.chars();
            matches!(
                (chars.next(), chars.next()),
                (Some('0'..='9' | '¹' | '²' | '³'), None)
            )
        })
    })
}

/// Checks a proposed name against Windows naming rules and Explorer's path limit.
pub fn validate_name(folder: &str, name: &str) -> Result<(), InvalidReason> {
    if name.is_empty() {
        return Err(InvalidReason::Empty);
    }
    if let Some(c) = name
        .chars()
        .find(|&c| u32::from(c) < 0x20 || "<>:\"/\\|?*".contains(c))
    {
        return Err(InvalidReason::ForbiddenCharacter(c));
    }
    if is_reserved(name) {
        return Err(InvalidReason::ReservedName);
    }
    if name.ends_with(['.', ' ']) {
        return Err(InvalidReason::TrailingDotOrSpace);
    }
    let name_len = name.encode_utf16().count();
    if name_len > MAX_NAME_UTF16 {
        return Err(InvalidReason::NameTooLong);
    }
    let separator = usize::from(!folder.ends_with(['\\', '/']));
    if folder.encode_utf16().count() + separator + name_len > MAX_PATH_UTF16 {
        return Err(InvalidReason::PathTooLong);
    }
    Ok(())
}

/// Previews `rules` over the ordered batch. Rows keep input order; targets stay in the
/// source's folder. `existing` lists names already present in each folder (it may or may
/// not include the batch sources themselves).
pub fn preview(
    rules: &[Rule],
    sources: &[SourceFile],
    existing: &[FolderListing],
) -> Vec<RowPreview> {
    type Key = (String, String);
    let mut batch_sources: HashSet<Key> = HashSet::new();
    let mut drafts = Vec::with_capacity(sources.len());
    for (index, source) in sources.iter().enumerate() {
        let proposed = apply_rules(rules, &source.name, index);
        let folder = folder_key(&source.folder);
        let from = fold_key(&source.name);
        let to = fold_key(&proposed);
        let status = if !batch_sources.insert((folder.clone(), from.clone())) {
            Some(RowStatus::Conflict {
                reason: ConflictReason::DuplicateSource,
            })
        } else if proposed == source.name {
            Some(RowStatus::Unchanged)
        } else {
            validate_name(&source.folder, &proposed)
                .err()
                .map(|reason| RowStatus::Invalid { reason })
        };
        drafts.push((source, proposed, folder, from, to, status));
    }

    // Rows still pending are real renames; only they vacate a name or claim a target.
    let mut vacated: HashSet<Key> = HashSet::new();
    let mut claims: HashMap<Key, usize> = HashMap::new();
    for (_, _, folder, from, to, _) in drafts.iter().filter(|d| d.5.is_none()) {
        if from != to {
            vacated.insert((folder.clone(), from.clone()));
        }
        *claims.entry((folder.clone(), to.clone())).or_default() += 1;
    }
    let outsiders: HashSet<Key> = existing
        .iter()
        .flat_map(|listing| {
            let folder = folder_key(&listing.folder);
            listing
                .names
                .iter()
                .map(move |n| (folder.clone(), fold_key(n)))
        })
        .filter(|key| !batch_sources.contains(key))
        .collect();

    drafts
        .into_iter()
        .map(|(source, proposed, folder, from, to, status)| {
            let status = status.unwrap_or_else(|| {
                let target = (folder, to);
                let conflict = |reason| RowStatus::Conflict { reason };
                if claims.get(&target).copied().unwrap_or(0) > 1 {
                    conflict(ConflictReason::DuplicateTarget)
                } else if target.1 == from || vacated.contains(&target) {
                    RowStatus::NeedsStagedRename
                } else if outsiders.contains(&target) || batch_sources.contains(&target) {
                    conflict(ConflictReason::ExistingFile)
                } else {
                    RowStatus::Ready
                }
            });
            RowPreview {
                original: source.name.clone(),
                proposed,
                status,
            }
        })
        .collect()
}

/// True when no row blocks Apply (no conflicts and no invalid names).
pub fn can_apply(rows: &[RowPreview]) -> bool {
    !rows.iter().any(|row| {
        matches!(
            row.status,
            RowStatus::Conflict { .. } | RowStatus::Invalid { .. }
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    const DIR: &str = r"C:\Media";

    fn batch(names: &[&str]) -> Vec<SourceFile> {
        names
            .iter()
            .map(|n| SourceFile {
                folder: DIR.into(),
                name: (*n).into(),
            })
            .collect()
    }

    fn listing(names: &[&str]) -> Vec<FolderListing> {
        vec![FolderListing {
            folder: DIR.into(),
            names: names.iter().map(|n| (*n).into()).collect(),
        }]
    }

    fn replace(find: &str, replace: &str, case_sensitive: bool) -> Rule {
        Rule::Replace {
            find: find.into(),
            replace: replace.into(),
            case_sensitive,
        }
    }

    fn number(start: u64, step: u64, pad: usize, at: NumberPosition, sep: &str) -> Rule {
        let (pad_width, position, separator) = (pad, at, sep.into());
        Rule::Number(Numbering {
            start,
            step,
            pad_width,
            position,
            separator,
        })
    }

    /// Strips the digit stems and renumbers from 1, so input order decides each target.
    fn renumber(names: &[&str], existing: &[&str]) -> Vec<RowPreview> {
        let mut rules: Vec<Rule> = (0..10).map(|d| replace(&d.to_string(), "", true)).collect();
        rules.push(number(1, 1, 0, NumberPosition::Prefix, ""));
        preview(&rules, &batch(names), &listing(existing))
    }

    fn statuses(rows: &[RowPreview]) -> Vec<RowStatus> {
        rows.iter().map(|r| r.status.clone()).collect()
    }

    const STAGED: RowStatus = RowStatus::NeedsStagedRename;
    const fn conflict(reason: ConflictReason) -> RowStatus {
        RowStatus::Conflict { reason }
    }

    #[test]
    fn find_replace_is_literal_and_honours_case_flag() {
        let run = |find, to, cs, name| apply_rules(&[replace(find, to, cs)], name, 0);
        assert_eq!(run("a", "x", true, "Aaa.a.mp4"), "Axx.x.mp4");
        assert_eq!(run("a", "x", false, "Aaa.mp4"), "xxx.mp4");
        assert_eq!(run(".*", "!", true, "a.*b.txt"), "a!b.txt");
        assert_eq!(run("", "x", false, "ab.txt"), "ab.txt");
        assert_eq!(run("Ü", "ue", false, "über Ü.txt"), "ueber ue.txt");
        assert_eq!(run("Ü", "ue", true, "über.txt"), "über.txt");
        assert_eq!(run("ss", "s", false, "Straße.txt"), "Strase.txt");
    }

    #[test]
    fn prefix_and_suffix_preserve_the_extension() {
        let rules = [Rule::Prefix("new_".into()), Rule::Suffix("_v2".into())];
        assert_eq!(apply_rules(&rules, "clip.mp4", 0), "new_clip_v2.mp4");
        assert_eq!(apply_rules(&rules, "a.tar.gz", 0), "new_a.tar_v2.gz");
        assert_eq!(apply_rules(&rules, ".gitignore", 0), "new_.gitignore_v2");
        assert_eq!(apply_rules(&rules, "archive", 0), "new_archive_v2");
    }

    #[test]
    fn numbering_follows_input_order_with_padding() {
        let rows = preview(
            &[number(7, 3, 3, NumberPosition::Suffix, "-")],
            &batch(&["b.mp4", "a.mp4", "c"]),
            &[],
        );
        let names: Vec<_> = rows.iter().map(|r| r.proposed.as_str()).collect();
        assert_eq!(names, ["b-007.mp4", "a-010.mp4", "c-013"]);
        let prefixed = [number(9, 1, 2, NumberPosition::Prefix, " ")];
        assert_eq!(apply_rules(&prefixed, "x.mp3", 1), "10 x.mp3");
        assert_eq!(apply_rules(&prefixed, "x.mp3", 0), "09 x.mp3");
    }

    #[test]
    fn case_changes_leave_the_extension_alone() {
        let name = "my_HOLIDAY-clip two.MP4";
        let case = |c| apply_rules(&[Rule::Case(c)], name, 0);
        assert_eq!(case(CaseChange::Lower), "my_holiday-clip two.MP4");
        assert_eq!(case(CaseChange::Upper), "MY_HOLIDAY-CLIP TWO.MP4");
        assert_eq!(case(CaseChange::Title), "My_Holiday-Clip Two.MP4");
    }

    #[test]
    fn unicode_names_are_renamed() {
        let rows = preview(
            &[Rule::Case(CaseChange::Upper)],
            &batch(&["two aac tracks ü 音.mp4"]),
            &listing(&["two aac tracks ü 音.mp4"]),
        );
        assert_eq!(rows[0].proposed, "TWO AAC TRACKS Ü 音.mp4");
        assert_eq!(rows[0].status, STAGED, "case-only change must be staged");
    }

    #[test]
    fn invalid_names_report_their_reason() {
        use InvalidReason::*;
        let check = |name: &str| validate_name(DIR, name).err();
        assert_eq!(check(""), Some(Empty));
        assert_eq!(check("a<b"), Some(ForbiddenCharacter('<')));
        assert_eq!(check("m:7.mp3"), Some(ForbiddenCharacter(':')));
        assert_eq!(check("a\u{1}b"), Some(ForbiddenCharacter('\u{1}')));
        for reserved in [
            "CON",
            "con .txt",
            "Nul.tar.gz",
            "COM¹.mp3",
            "lpt0",
            "CONIN$.log",
        ] {
            assert_eq!(check(reserved), Some(ReservedName), "{reserved}");
        }
        for allowed in ["CONSOLE.txt", "COM10", "xCON", "LPT", "COM\u{2074}"] {
            assert_eq!(check(allowed), None, "{allowed}");
        }
        assert_eq!(check("a."), Some(TrailingDotOrSpace));
        assert_eq!(check("a "), Some(TrailingDotOrSpace));
        assert_eq!(validate_name("C:", &"音".repeat(255)), Ok(()));
        assert_eq!(check(&"a".repeat(256)), Some(NameTooLong));
        assert_eq!(check(&"😀".repeat(128)), Some(NameTooLong), "UTF-16 units");
        let fits = MAX_PATH_UTF16 - DIR.len() - 1;
        assert_eq!(check(&"a".repeat(fits)), None);
        assert_eq!(check(&"a".repeat(fits + 1)), Some(PathTooLong));
        assert_eq!(validate_name(r"C:\", &"a".repeat(255)), Ok(()));
        assert_eq!(validate_name(r"C:\x", &"a".repeat(255)), Err(PathTooLong));
        assert!(PathTooLong.to_string().contains("259"));
        assert!(ForbiddenCharacter('\u{1}').to_string().contains(r"'\u{1}'"));

        let rows = preview(&[replace("abc", "", true)], &batch(&["abc"]), &[]);
        assert_eq!(rows[0].status, RowStatus::Invalid { reason: Empty });
        assert!(!can_apply(&rows));
    }

    #[test]
    fn batch_duplicates_flag_every_row_involved() {
        let rows = preview(
            &[replace("x", "", false), replace("y", "", false)],
            &batch(&["Ax.mp4", "bx.mp4", "keep.mp4", "aY.MP4"]),
            &[],
        );
        let dup = conflict(ConflictReason::DuplicateTarget);
        assert_eq!(
            statuses(&rows),
            [dup.clone(), RowStatus::Ready, RowStatus::Unchanged, dup]
        );
        assert!(!can_apply(&rows));
    }

    #[test]
    fn existing_outsider_names_conflict() {
        let rows = preview(
            &[replace("a", "b", true)],
            &batch(&["a.mp4"]),
            &listing(&["B.MP4"]),
        );
        assert_eq!(statuses(&rows), [conflict(ConflictReason::ExistingFile)]);
        // The same name in another folder is fine; folder keys ignore case and a trailing slash.
        let other = [FolderListing {
            folder: r"d:\media\".into(),
            names: vec!["b.mp4".into()],
        }];
        let rows = preview(&[replace("a", "b", true)], &batch(&["a.mp4"]), &other);
        assert_eq!(statuses(&rows), [RowStatus::Ready]);
        assert!(can_apply(&rows));
    }

    #[test]
    fn staying_batch_files_still_hold_their_names() {
        let rows = preview(&[replace("a", "b", true)], &batch(&["a.mp4", "b.mp4"]), &[]);
        let expected = [conflict(ConflictReason::ExistingFile), RowStatus::Unchanged];
        assert_eq!(statuses(&rows), expected);
    }

    #[test]
    fn swaps_and_cycles_need_staging() {
        let swap = renumber(&["2.mp4", "1.mp4"], &["1.mp4", "2.mp4"]);
        assert_eq!(swap[0].proposed, "1.mp4");
        assert_eq!(statuses(&swap), [STAGED, STAGED]);
        let cycle = renumber(&["2.mp4", "3.mp4", "1.mp4"], &["1.mp4", "2.mp4", "3.mp4"]);
        assert_eq!(statuses(&cycle), [STAGED, STAGED, STAGED]);
        assert!(can_apply(&cycle));
    }

    #[test]
    fn name_freed_by_another_batch_file_is_staged_not_conflict() {
        let rows = renumber(&["5.mp4", "1.mp4"], &["1.mp4", "5.mp4", "7.mp4"]);
        let names: Vec<_> = rows.iter().map(|r| r.proposed.as_str()).collect();
        assert_eq!(names, ["1.mp4", "2.mp4"]);
        assert_eq!(statuses(&rows), [STAGED, RowStatus::Ready]);
    }

    #[test]
    fn case_only_change_is_staged() {
        let rows = preview(
            &[Rule::Case(CaseChange::Lower)],
            &batch(&["Photo.JPG"]),
            &listing(&["Photo.JPG"]),
        );
        assert_eq!(rows[0].proposed, "photo.JPG");
        assert_eq!(statuses(&rows), [STAGED]);
    }

    #[test]
    fn duplicate_source_is_a_conflict() {
        let rows = preview(
            &[Rule::Suffix("_1".into())],
            &batch(&["a.mp4", "A.MP4"]),
            &[],
        );
        assert_eq!(
            statuses(&rows),
            [RowStatus::Ready, conflict(ConflictReason::DuplicateSource)]
        );
        assert_eq!(
            ConflictReason::DuplicateSource.to_string(),
            "This file is already listed in the batch"
        );
    }

    fn rule_strategy() -> impl Strategy<Value = Rule> {
        let at = prop_oneof![Just(NumberPosition::Prefix), Just(NumberPosition::Suffix)];
        let case = prop_oneof![
            Just(CaseChange::Lower),
            Just(CaseChange::Upper),
            Just(CaseChange::Title)
        ];
        prop_oneof![
            ("[aAüÜb.]{0,2}", "[aAbÜ ]{0,2}", any::<bool>())
                .prop_map(|(f, r, c)| replace(&f, &r, c)),
            "[aB]{0,1}".prop_map(Rule::Prefix),
            "[Üb]{0,1}".prop_map(Rule::Suffix),
            (0u64..3, 0u64..2, 0usize..3, at).prop_map(|(s, st, p, at)| number(s, st, p, at, "")),
            case.prop_map(Rule::Case),
        ]
    }

    type Files = Vec<(usize, String)>;

    fn files(max: usize) -> impl Strategy<Value = Files> {
        prop::collection::vec((0usize..3, r"[aAbüÜ1 ]{1,3}(\.(mp4|MP4))?"), 0..=max)
    }

    const FOLDERS: [&str; 3] = [r"C:\Media", r"c:\MEDIA\", r"D:\Other"];

    /// Ready and staged rows never share a target, nor take a name held outside the batch.
    fn check_safe_rows(rules: &[Rule], files: &Files, others: &Files) -> Result<(), TestCaseError> {
        let entry = |(f, n): &(usize, String)| (FOLDERS[*f].to_owned(), n.clone());
        let sources: Vec<_> = files
            .iter()
            .map(entry)
            .map(|(folder, name)| SourceFile { folder, name })
            .collect();
        let existing: Vec<_> = files
            .iter()
            .chain(others)
            .map(entry)
            .map(|(folder, name)| FolderListing {
                folder,
                names: vec![name],
            })
            .collect();
        let rows = preview(rules, &sources, &existing);
        prop_assert_eq!(rows.len(), sources.len());

        // Independent oracle: does not reuse the engine's fold helpers.
        let folder_fold = |f: &str| f.trim_end_matches('\\').to_uppercase();
        let key = |folder: &str, name: &str| (folder_fold(folder), name.to_uppercase());
        let batch_keys: HashSet<_> = sources.iter().map(|s| key(&s.folder, &s.name)).collect();
        let outsiders: HashSet<_> = existing
            .iter()
            .map(|l| key(&l.folder, &l.names[0]))
            .filter(|k| !batch_keys.contains(k))
            .collect();
        let mut claimed = HashSet::new();
        for (row, source) in rows.iter().zip(&sources) {
            prop_assert_eq!(&row.original, &source.name);
            if matches!(row.status, RowStatus::Ready | RowStatus::NeedsStagedRename) {
                prop_assert!(validate_name(&source.folder, &row.proposed).is_ok());
                let target = key(&source.folder, &row.proposed);
                prop_assert!(!outsiders.contains(&target), "takes existing {:?}", target);
                prop_assert!(claimed.insert(target.clone()), "shared target {:?}", target);
            }
        }
        Ok(())
    }

    proptest! {
        #[test]
        fn safe_rows_never_collide(
            rules in prop::collection::vec(rule_strategy(), 0..4),
            files in files(12),
            others in files(6),
        ) {
            check_safe_rows(&rules, &files, &others)?;
        }

        #[test]
        fn large_batches_preview(
            rules in prop::collection::vec(rule_strategy(), 0..4),
            files in prop::collection::vec((0usize..3, r"[a-zü音 ]{1,12}\.mp4"), 500),
        ) {
            check_safe_rows(&rules, &files, &Vec::new())?;
        }
    }
}
