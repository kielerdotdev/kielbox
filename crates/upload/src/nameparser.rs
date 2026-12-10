//! ShareX "name parser": the `%`-code mini language (`%y-%mo-%d`, `%rn{8}`, `%guid`...).
//!
//! ShareX applies it to the *values* of `Parameters`, `Headers` and `Arguments` and to
//! `Data` (never to `RequestURL` or response templates). The codes are evaluated by the
//! shared [`name_pattern`] engine (the same one that names saved screenshots), configured the
//! way ShareX custom uploaders behave:
//!
//! * `%%` is **not** an escape (`%%y` is `%` followed by the year), as upstream;
//! * `%t` / `%pn` stay literal unless the caller supplies a window title / process name;
//! * `%rf{path}` yields nothing when the file cannot be read (at most 1 MiB is read);
//! * `%n` is a newline only in [`NameParserKind::Text`];
//! * `%un`, `%uln`, `%cn` come from the environment and are empty when unknown.
//!
//! Month/day names are always English (upstream uses the OS culture).
//!
//! # Changes from the former upload-only parser
//!
//! The two parsers were merged; for valid codes the output is unchanged. Malformed or
//! out-of-range *parameters* now follow the shared engine, which keeps them literally so they
//! are visible instead of silently producing something else:
//!
//! * `%rn{x}` (unparsable count) stays `%rn{x}` (was: nothing);
//! * counts above 256 (`%ra{1000}`) and `%i{n}` widths above 64 stay literal (were capped at
//!   4096);
//! * `%ib` / `%iB` need both parameters (`%ib{base,width}`); a bare `%ib` stays literal (was:
//!   base 10);
//! * `%width` / `%height` of a 0-pixel image are empty (were `0`);
//! * every whitespace character in `%t` / `%pn` becomes `_` (was: only spaces);
//! * `%unix` follows [`NameParser::now`] when it is pinned (was: always the real clock).

use std::io::{self, Read as _};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use chrono::{DateTime, FixedOffset, Local};
use name_pattern::{
    CounterStore, Env, FixedClock, MissingInputs, NameInputs, Pattern, PatternContext,
    PatternKind, RandomFileErrors, RenderOptions, SystemRng, UnknownTokens,
};

/// Largest file `%rf{path}` reads; a hostile `.sxcu` must not make us slurp a huge file.
const RANDOM_FILE_LIMIT: u64 = 1024 * 1024;

/// Text handling mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum NameParserKind {
    /// Plain text; `%n` is left alone.
    #[default]
    Default,
    /// Multi-line text: `%n` becomes a newline.
    Text,
}

/// Configuration for one parse. Cheap to build per call.
#[derive(Debug, Clone, Default)]
pub struct NameParser {
    /// Mode.
    pub kind: NameParserKind,
    /// Time used for date codes; `None` means "now, local time zone". Tests pin it.
    pub now: Option<DateTime<FixedOffset>>,
    /// Value for `%t` (window title); `None` leaves `%t` untouched.
    pub window_title: Option<String>,
    /// Value for `%pn` (process name); `None` leaves `%pn` untouched.
    pub process_name: Option<String>,
    /// Value for `%width` / `%height`; `None` yields empty strings.
    pub image_size: Option<(u32, u32)>,
    /// Value used by the `%i` family (already incremented by the caller).
    pub auto_increment: u64,
}

/// `%i` always yields the caller's value (the caller owns the counter).
#[derive(Debug)]
struct Fixed(u64);

impl CounterStore for Fixed {
    fn next(&self) -> io::Result<u64> {
        Ok(self.0)
    }
}

/// Upload-side identity: empty when unknown (file names use friendlier fallbacks).
#[derive(Debug)]
struct UploadEnv;

fn env_first(names: &[&str]) -> Option<String> {
    names.iter().find_map(|n| std::env::var(n).ok().filter(|v| !v.is_empty()))
}

impl Env for UploadEnv {
    fn user_name(&self) -> String {
        env_first(&["USERNAME", "USER", "LOGNAME"]).unwrap_or_default()
    }

    fn user_domain(&self) -> String {
        env_first(&["USERDOMAIN", "USERDNSDOMAIN"]).unwrap_or_else(|| self.machine_name())
    }

    fn machine_name(&self) -> String {
        env_first(&["COMPUTERNAME", "HOSTNAME"])
            .or_else(|| std::fs::read_to_string("/etc/hostname").ok().map(|s| s.trim().to_owned()))
            .unwrap_or_default()
    }

    fn read_lines(&self, path: &Path) -> io::Result<Vec<String>> {
        let mut text = String::new();
        std::fs::File::open(path)?.take(RANDOM_FILE_LIMIT).read_to_string(&mut text)?;
        Ok(text.lines().map(str::to_owned).collect())
    }
}

impl NameParser {
    /// A parser in [`NameParserKind::Text`] mode (what custom uploaders use).
    pub fn text() -> Self {
        Self { kind: NameParserKind::Text, ..Self::default() }
    }

    /// Use the next value of `counter` for the `%i` family.
    #[must_use]
    pub fn with_counter(mut self, counter: &AtomicU64) -> Self {
        self.auto_increment = counter.fetch_add(1, Ordering::Relaxed) + 1;
        self
    }

    /// Expand every `%` code in `pattern`.
    pub fn parse(&self, pattern: &str) -> String {
        let clock = FixedClock(self.now.unwrap_or_else(|| Local::now().fixed_offset()));
        let inputs = NameInputs {
            window_title: self.window_title.clone(),
            process_name: self.process_name.clone(),
            width: self.image_size.map(|(w, _)| w),
            height: self.image_size.map(|(_, h)| h),
        };
        let ctx = PatternContext {
            clock: &clock,
            rng: &SystemRng::new(),
            env: &UploadEnv,
            counter: &Fixed(self.auto_increment),
            inputs: &inputs,
            options: RenderOptions {
                unknown: UnknownTokens::Keep,
                max_name_len: None,
                max_title_len: None,
                missing_inputs: MissingInputs::Keep,
                random_file_errors: RandomFileErrors::Empty,
            },
        };
        let kind = match self.kind {
            NameParserKind::Default => PatternKind::PlainText,
            NameParserKind::Text => PatternKind::Text,
        };
        // With these options rendering cannot fail (unknown codes are kept, the counter is
        // fixed, `%rf` errors are empty); fall back to the input rather than panic.
        Pattern::parse_sharex(pattern).render(&ctx, kind).unwrap_or_else(|_| pattern.to_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;

    fn fixed() -> NameParser {
        let now = FixedOffset::east_opt(2 * 3600)
            .unwrap()
            .with_ymd_and_hms(2024, 3, 9, 15, 4, 5)
            .unwrap();
        NameParser { now: Some(now), auto_increment: 7, ..NameParser::text() }
    }

    #[test]
    fn date_time_codes() {
        let p = fixed();
        assert_eq!(p.parse("%y-%mo-%d_%h-%mi-%s"), "2024-03-09_15-04-05");
        assert_eq!(p.parse("%yy"), "24");
        assert_eq!(p.parse("%mon %mon2"), "March March");
        assert_eq!(p.parse("%w/%w2"), "Saturday/Saturday");
        assert_eq!(p.parse("%h %pm"), "03 PM");
        assert_eq!(p.parse("%ms"), "000");
        assert_eq!(p.parse("%wy"), "10");
        assert_eq!(p.parse("%unix"), "1709989445", "follows the pinned time");
    }

    #[test]
    fn longest_code_wins() {
        let p = fixed();
        // %mo must not eat the start of %mon; %height must not become %h + "eight".
        assert_eq!(p.parse("%mon"), "March");
        assert_eq!(p.parse("%mo"), "03");
        assert_eq!(p.parse("%width x %height"), " x ");
        let p = NameParser { image_size: Some((640, 480)), ..fixed() };
        assert_eq!(p.parse("%width x %height"), "640 x 480");
    }

    #[test]
    fn unknown_or_unavailable_codes_stay_literal() {
        let p = fixed();
        assert_eq!(p.parse("100%"), "100%");
        assert_eq!(p.parse("%q %20 %"), "%q %20 %");
        assert_eq!(p.parse("%t|%pn"), "%t|%pn");
        let p = NameParser { window_title: Some(" My Win ".into()), ..fixed() };
        assert_eq!(p.parse("%t"), "My_Win");
    }

    #[test]
    fn double_percent_is_not_an_escape() {
        // ShareX runs plain string replacements, so `%%y` is a percent sign and the year.
        assert_eq!(fixed().parse("%%y"), "%2024");
        assert_eq!(fixed().parse("50%%"), "50%%");
    }

    #[test]
    fn newline_only_in_text_mode() {
        assert_eq!(fixed().parse("a%nb"), "a\nb");
        let p = NameParser { kind: NameParserKind::Default, ..fixed() };
        assert_eq!(p.parse("a%nb"), "a%nb");
    }

    #[test]
    fn values_are_not_sanitised_in_either_mode() {
        let p = NameParser { window_title: Some("a/b:c".into()), ..fixed() };
        assert_eq!(p.parse("%t"), "a/b:c");
        let p = NameParser { kind: NameParserKind::Default, ..p };
        assert_eq!(p.parse("x/%t?"), "x/a/b:c?");
    }

    #[test]
    fn auto_increment_family() {
        let p = fixed();
        assert_eq!(p.parse("%i"), "7");
        assert_eq!(p.parse("%i{3}"), "007");
        assert_eq!(p.parse("%ix %iX{4}"), "7 0007");
        assert_eq!(p.parse("%ia"), "7");
        let p = NameParser { auto_increment: 35, ..fixed() };
        assert_eq!(p.parse("%ia %iA"), "z Z");
        let p = NameParser { auto_increment: 62, ..fixed() };
        assert_eq!(p.parse("%iAa"), "10");
        assert_eq!(p.parse("%ib{2,8}"), "00111110");
        let p = NameParser { auto_increment: 0, ..fixed() };
        assert_eq!(p.parse("%i"), "0", "the caller's value is used as is");
    }

    #[test]
    fn random_codes_have_expected_shape() {
        let p = fixed();
        let r = p.parse("%rn{6}");
        assert_eq!(r.len(), 6);
        assert!(r.chars().all(|c| c.is_ascii_digit()));
        let r = p.parse("%ra{40}");
        assert_eq!(r.len(), 40);
        assert!(r.chars().all(|c| c.is_ascii_alphanumeric()));
        let r = p.parse("%rx{8}/%rX{8}");
        assert!(r[..8].chars().all(|c| matches!(c, '0'..='9' | 'a'..='f')));
        assert!(r[9..].chars().all(|c| matches!(c, '0'..='9' | 'A'..='F')));
        let g = p.parse("%guid");
        assert_eq!(g.len(), 36);
        assert_eq!(g.as_bytes()[14], b'4');
        assert_eq!(p.parse("%rna").chars().count(), 1);
        assert!(!p.parse("%radjective").is_empty());
        assert_eq!(p.parse("%remoji{3}").chars().count(), 3);
    }

    #[test]
    fn random_file_codes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("words.txt");
        std::fs::write(&path, "\nonly\n\n").unwrap();
        let p = fixed();
        assert_eq!(p.parse(&format!("[%rf{{{}}}]", path.display())), "[only]");
        assert_eq!(p.parse("[%rf{/does/not/exist}]"), "[]", "unreadable files insert nothing");
    }

    #[test]
    fn malformed_parameters_stay_literal() {
        // Documented change from the former upload-only parser (see the module docs).
        let p = fixed();
        assert_eq!(p.parse("%rn{x}"), "%rn{x}");
        assert_eq!(p.parse("%rn{999999999}"), "%rn{999999999}");
        assert_eq!(p.parse("%i{65}"), "%i{65}");
        assert_eq!(p.parse("%ib"), "%ib");
    }

    #[test]
    fn counter_increments() {
        let c = AtomicU64::new(0);
        assert_eq!(NameParser::text().with_counter(&c).auto_increment, 1);
        assert_eq!(NameParser::text().with_counter(&c).auto_increment, 2);
    }

    #[test]
    fn braces_without_a_code_are_untouched() {
        assert_eq!(fixed().parse("{json:a}"), "{json:a}");
        let r = fixed().parse("%rn{oops");
        assert!(r.ends_with("{oops") && r.len() == 6, "{r}");
    }
}
