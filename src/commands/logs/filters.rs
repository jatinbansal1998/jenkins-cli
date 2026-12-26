//! Line-level log filters for `logs`: `--tail`, `--since`, `--plain`,
//! `--no-timestamps` and console-note stripping.
//!
//! Line breaks are `\r\n`, `\n` or a lone `\r`, as 1.x split them. Byte
//! counts are UTF-8 bytes, matching Jenkins' log offsets.

use std::borrow::Cow;
use std::sync::LazyLock;

use chrono::{DateTime, Local, NaiveDate, NaiveDateTime, TimeZone};
use regex::Regex;

use crate::error::{CliError, ErrorCode};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilteredLog {
    pub text: String,
    pub skipped_bytes: u64,
}

static ANSI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[@-Z\\-_]")
        .expect("valid static ANSI regex")
});

const CONCEALED_PREFIX: &str = "\x1b[8mha:////";
const CONCEALED_SUFFIX: &str = "\x1b[0m";

/// Strips Jenkins concealed console-note metadata (`\x1b[8mha:////...\x1b[0m`
/// within a single line) in O(N) time and returns `(stripped, removed_spans)`
/// where each `(filtered_pos, raw_len)` records `raw_len` raw bytes removed at
/// byte index `filtered_pos` in the stripped string.
pub fn strip_concealed_metadata_with_spans<'a>(
    input: &'a str,
) -> (Cow<'a, str>, Vec<(usize, usize)>) {
    let Some(first) = input.find(CONCEALED_PREFIX) else {
        return (Cow::Borrowed(input), Vec::new());
    };
    let mut out = String::with_capacity(input.len());
    let mut spans = Vec::new();
    let mut pos = 0usize;
    let mut search_from = first;
    let mut line_end = 0usize;
    while let Some(rel) = input
        .get(search_from..)
        .and_then(|rest| rest.find(CONCEALED_PREFIX))
    {
        let start = search_from + rel;
        let payload_start = start + CONCEALED_PREFIX.len();
        if payload_start >= line_end {
            let rest = input.get(payload_start..).unwrap_or("");
            line_end = payload_start
                + rest
                    .as_bytes()
                    .iter()
                    .position(|&b| b == b'\n' || b == b'\r')
                    .unwrap_or(rest.len());
        }
        if let Some(end_rel) = input
            .get(payload_start..line_end)
            .and_then(|slice| slice.find(CONCEALED_SUFFIX))
        {
            if let Some(prefix) = input.get(pos..start) {
                out.push_str(prefix);
            }
            let end = payload_start + end_rel + CONCEALED_SUFFIX.len();
            spans.push((out.len(), end - start));
            pos = end;
            search_from = pos;
        } else {
            // No closing suffix exists anywhere before `line_end`, so no later
            // prefix on this same line can close either.
            search_from = line_end;
        }
    }
    if pos == 0 {
        return (Cow::Borrowed(input), Vec::new());
    }
    if let Some(tail) = input.get(pos..) {
        out.push_str(tail);
    }
    (Cow::Owned(out), spans)
}

/// Strips Jenkins concealed console-note metadata (`\x1b[8mha:////...\x1b[0m`
/// within a single line) in O(N) time without invoking the regex engine.
pub fn strip_concealed_metadata<'a>(input: &'a str) -> Cow<'a, str> {
    strip_concealed_metadata_with_spans(input).0
}

fn parse_since_duration_ms(input: &str) -> Option<i64> {
    let split = input.bytes().position(|b| !b.is_ascii_digit())?;
    if split == 0 {
        return None;
    }
    let (digits, unit) = input.split_at_checked(split)?;
    let mult: i64 = match unit.to_ascii_lowercase().as_str() {
        "ms" => 1,
        "s" => 1_000,
        "m" => 60_000,
        "h" => 3_600_000,
        "d" => 86_400_000,
        _ => return None,
    };
    let amount: i64 = digits.parse().unwrap_or(i64::MAX);
    Some(amount.saturating_mul(mult))
}

pub fn is_since_duration(value: &str) -> bool {
    parse_since_duration_ms(value).is_some()
}

pub fn parse_since_cutoff(value: &str, now_ms: i64) -> Result<i64, CliError> {
    let input = value.trim();
    if let Some(delta) = parse_since_duration_ms(input) {
        return Ok(now_ms.saturating_sub(delta));
    }
    parse_js_date(input).ok_or_else(|| {
        CliError::usage(
            format!("Invalid --since value \"{input}\"."),
            "Use a duration like 30m or an ISO-8601 timestamp like 2026-08-01T12:00:00Z.",
        )
    })
}

pub fn parse_js_date(input: &str) -> Option<i64> {
    if let Ok(time) = DateTime::parse_from_rfc3339(input) {
        return Some(time.timestamp_millis());
    }
    let zoned = match input.strip_suffix(['Z', 'z']) {
        Some(rest) => Cow::Owned(format!("{rest}+00:00")),
        None => Cow::Borrowed(input),
    };
    if let Ok(time) = DateTime::parse_from_str(&zoned, "%Y-%m-%dT%H:%M%:z") {
        return Some(time.timestamp_millis());
    }
    for format in ["%Y-%m-%dT%H:%M:%S%.f", "%Y-%m-%dT%H:%M"] {
        if let Ok(naive) = NaiveDateTime::parse_from_str(input, format) {
            return Local
                .from_local_datetime(&naive)
                .earliest()
                .map(|t| t.timestamp_millis());
        }
    }
    NaiveDate::parse_from_str(input, "%Y-%m-%d")
        .ok()
        .and_then(|d| d.and_hms_opt(0, 0, 0))
        .map(|t| t.and_utc().timestamp_millis())
}

fn parse_2_digits(b: &[u8], i: usize) -> Option<i64> {
    let d0 = b[i].wrapping_sub(b'0');
    let d1 = b[i + 1].wrapping_sub(b'0');
    (d0 <= 9 && d1 <= 9).then_some((d0 as i64) * 10 + (d1 as i64))
}

fn parse_3_digits(b: &[u8], i: usize) -> Option<i64> {
    let d0 = b[i].wrapping_sub(b'0');
    let d1 = b[i + 1].wrapping_sub(b'0');
    let d2 = b[i + 2].wrapping_sub(b'0');
    (d0 <= 9 && d1 <= 9 && d2 <= 9).then_some((d0 as i64) * 100 + (d1 as i64) * 10 + (d2 as i64))
}

fn parse_4_digits(b: &[u8], i: usize) -> Option<i64> {
    Some(parse_2_digits(b, i)? * 100 + parse_2_digits(b, i + 2)?)
}

fn days_in_month(year: i64, month: i64) -> i64 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 0,
    }
}

/// Days since 1970-01-01 using Howard Hinnant's civil-from-days formula.
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let m = if month > 2 { month - 3 } else { month + 9 };
    let doy = (153 * m + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// Matches Jenkins Timestamper lines:
/// `YYYY-MM-DDTHH:MM:SS.mmm(Z|[+-]HH:MM)  <body>`
/// Returns `Some((timestamp_str, rest))` when the line has the expected syntax.
fn split_timestamped_line(body: &str) -> Option<(&str, &str)> {
    let b = body.as_bytes();
    if b.len() < 26 {
        return None;
    }
    if b[4] != b'-'
        || b[7] != b'-'
        || b[10] != b'T'
        || b[13] != b':'
        || b[16] != b':'
        || b[19] != b'.'
    {
        return None;
    }
    if !b[0..4].iter().all(u8::is_ascii_digit)
        || !b[5..7].iter().all(u8::is_ascii_digit)
        || !b[8..10].iter().all(u8::is_ascii_digit)
        || !b[11..13].iter().all(u8::is_ascii_digit)
        || !b[14..16].iter().all(u8::is_ascii_digit)
        || !b[17..19].iter().all(u8::is_ascii_digit)
        || !b[20..23].iter().all(u8::is_ascii_digit)
    {
        return None;
    }
    let tz_end = match b[23] {
        b'Z' => 24,
        b'+' | b'-'
            if b.len() >= 31
                && b[26] == b':'
                && b[24..26].iter().all(u8::is_ascii_digit)
                && b[27..29].iter().all(u8::is_ascii_digit) =>
        {
            29
        }
        _ => return None,
    };
    let (ts, rest) = body.split_at_checked(tz_end)?;
    Some((ts, rest.strip_prefix("  ")?))
}

/// Fast-path epoch milliseconds for a validated `YYYY-MM-DDTHH:MM:SS.mmm(Z|[+-]HH:MM)`.
fn parse_fixed_rfc3339_ms(ts: &str) -> Option<i64> {
    let b = ts.as_bytes();
    let year = parse_4_digits(b, 0)?;
    let month = parse_2_digits(b, 5)?;
    let day = parse_2_digits(b, 8)?;
    let hour = parse_2_digits(b, 11)?;
    let min = parse_2_digits(b, 14)?;
    let sec = parse_2_digits(b, 17)?;
    let ms = parse_3_digits(b, 20)?;
    if !(1..=12).contains(&month)
        || day < 1
        || day > days_in_month(year, month)
        || hour > 23
        || min > 59
        || sec > 59
    {
        return parse_js_date(ts);
    }
    let offset_secs = if b[23] == b'Z' {
        0
    } else {
        let tz_h = parse_2_digits(b, 24)?;
        let tz_m = parse_2_digits(b, 27)?;
        if tz_h > 23 || tz_m > 59 {
            return parse_js_date(ts);
        }
        let secs = tz_h * 3600 + tz_m * 60;
        if b[23] == b'-' { -secs } else { secs }
    };
    let days = days_from_civil(year, month, day);
    let total_secs = days * 86_400 + hour * 3_600 + min * 60 + sec - offset_secs;
    Some(total_secs * 1_000 + ms)
}

/// Byte length of a leading Jenkins log timestamp bracket prefix matching
/// `^\[(?:\d{4}-\d{2}-\d{2}T)?\d{2}:\d{2}:\d{2}(?:\.\d+)?(?:Z|[+-]\d{2}:\d{2})?\] {0,2}`.
fn log_timestamp_prefix_len(s: &str) -> usize {
    let b = s.as_bytes();
    if b.first() != Some(&b'[') {
        return 0;
    }
    let mut i = 1;
    // Optional YYYY-MM-DDT
    if b.len() >= i + 11
        && b[i + 4] == b'-'
        && b[i + 7] == b'-'
        && b[i + 10] == b'T'
        && b[i..i + 4].iter().all(u8::is_ascii_digit)
        && b[i + 5..i + 7].iter().all(u8::is_ascii_digit)
        && b[i + 8..i + 10].iter().all(u8::is_ascii_digit)
    {
        i += 11;
    }
    // Required HH:MM:SS
    if b.len() < i + 8
        || b[i + 2] != b':'
        || b[i + 5] != b':'
        || !b[i..i + 2].iter().all(u8::is_ascii_digit)
        || !b[i + 3..i + 5].iter().all(u8::is_ascii_digit)
        || !b[i + 6..i + 8].iter().all(u8::is_ascii_digit)
    {
        return 0;
    }
    i += 8;
    // Optional .\d+
    if b.get(i) == Some(&b'.') {
        let start = i + 1;
        let mut end = start;
        while end < b.len() && b[end].is_ascii_digit() {
            end += 1;
        }
        if end == start {
            return 0;
        }
        i = end;
    }
    // Optional Z or [+-]HH:MM
    if b.get(i) == Some(&b'Z') {
        i += 1;
    } else if matches!(b.get(i), Some(b'+' | b'-')) {
        if b.len() < i + 6
            || b[i + 3] != b':'
            || !b[i + 1..i + 3].iter().all(u8::is_ascii_digit)
            || !b[i + 4..i + 6].iter().all(u8::is_ascii_digit)
        {
            return 0;
        }
        i += 6;
    }
    if b.get(i) != Some(&b']') {
        return 0;
    }
    i += 1;
    // Up to 2 trailing spaces
    for _ in 0..2 {
        if b.get(i) == Some(&b' ') {
            i += 1;
        } else {
            break;
        }
    }
    i
}

pub fn filter_timestamped_log(text: &str, cutoff_ms: i64) -> Result<FilteredLog, CliError> {
    let mut output = String::with_capacity(text.len());
    let mut timestamp_count = 0usize;
    let bytes = text.as_bytes();
    let (mut start, mut i) = (0, 0);
    while start < bytes.len() {
        while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
            i += 1;
        }
        let body = text.get(start..i).unwrap_or("");
        let end = if i < bytes.len() {
            if bytes[i] == b'\r' && bytes.get(i + 1) == Some(&b'\n') {
                i + 2
            } else {
                i + 1
            }
        } else {
            i
        };
        let ending = text.get(i..end).unwrap_or("");
        start = end;
        i = end;

        let Some((ts_str, content)) = split_timestamped_line(body) else {
            continue;
        };
        timestamp_count += 1;
        let timestamp = parse_fixed_rfc3339_ms(ts_str).ok_or_else(|| {
            timestamp_capability_error(
                "Jenkins returned timestamp metadata in an unsupported format.",
            )
        })?;
        if timestamp >= cutoff_ms {
            output.push_str(content);
            output.push_str(if ending.is_empty() { "\n" } else { ending });
        }
    }
    if timestamp_count == 0 {
        return Err(timestamp_capability_error(
            "Jenkins did not expose timestamps for any log lines in this build.",
        ));
    }
    Ok(FilteredLog {
        text: output,
        skipped_bytes: 0,
    })
}

pub fn parse_tail(value: f64) -> Result<usize, CliError> {
    if value.fract() != 0.0 || value <= 0.0 || value > 9_007_199_254_740_991.0 {
        return Err(CliError::usage(
            "Invalid --tail value.",
            "Provide a positive integer number of lines, for example --tail 100.",
        ));
    }
    Ok(value as usize)
}

pub fn tail_log_lines(text: &str, count: usize) -> FilteredLog {
    let bytes = text.as_bytes();
    let mut found = 0;
    let mut start = 0;
    for i in (0..bytes.len().saturating_sub(1)).rev() {
        if bytes[i] == b'\n' || (bytes[i] == b'\r' && bytes[i + 1] != b'\n') {
            found += 1;
            if found == count {
                start = i + 1;
                break;
            }
        }
    }
    FilteredLog {
        text: text.get(start..).unwrap_or("").to_string(),
        skipped_bytes: start as u64,
    }
}

/// Zero-allocation iterator over lines, keeping each line's ending (`\r\n`, `\n`, `\r`).
pub struct LogLines<'a> {
    text: &'a str,
    pos: usize,
}

impl<'a> Iterator for LogLines<'a> {
    type Item = &'a str;

    fn next(&mut self) -> Option<&'a str> {
        let bytes = self.text.as_bytes();
        if self.pos >= bytes.len() {
            return None;
        }
        let start = self.pos;
        let mut i = start;
        while i < bytes.len() {
            match bytes[i] {
                b'\n' => {
                    self.pos = i + 1;
                    return self.text.get(start..=i);
                }
                b'\r' => {
                    let end = if bytes.get(i + 1) == Some(&b'\n') {
                        i + 1
                    } else {
                        i
                    };
                    self.pos = end + 1;
                    return self.text.get(start..=end);
                }
                _ => i += 1,
            }
        }
        self.pos = bytes.len();
        self.text.get(start..)
    }
}

pub fn iter_log_lines(text: &str) -> LogLines<'_> {
    LogLines { text, pos: 0 }
}

/// Zero-allocation line splitting keeping each line's ending (`\r\n`, `\n`, `\r`).
pub fn split_log_slices(text: &str) -> Vec<&str> {
    iter_log_lines(text).collect()
}

#[cfg(test)]
pub fn split_log_lines(text: &str) -> Vec<String> {
    split_log_slices(text)
        .into_iter()
        .map(str::to_string)
        .collect()
}

pub fn strip_line_ending(line: &str) -> &str {
    line.strip_suffix("\r\n")
        .or_else(|| line.strip_suffix('\n'))
        .or_else(|| line.strip_suffix('\r'))
        .unwrap_or(line)
}

pub fn transform_log_body<'a>(
    body: &'a str,
    plain: bool,
    strip_notes: bool,
    no_timestamps: bool,
) -> Option<Cow<'a, str>> {
    // Concealed metadata must be stripped before ANSI, while ESC[8m...ESC[0m is intact.
    let mut out: Cow<'a, str> = if plain || strip_notes {
        strip_concealed_metadata(body)
    } else {
        Cow::Borrowed(body)
    };
    if plain {
        if out.as_bytes().contains(&0x1b)
            && let Cow::Owned(s) = ANSI.replace_all(&out, "")
        {
            out = Cow::Owned(s);
        }
        let prefix_len = log_timestamp_prefix_len(&out);
        if out
            .get(prefix_len..)
            .and_then(|rest| rest.strip_prefix("[Pipeline]"))
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
        {
            return None;
        }
        if no_timestamps && prefix_len > 0 {
            out = match out {
                Cow::Borrowed(s) => Cow::Borrowed(s.get(prefix_len..).unwrap_or(s)),
                Cow::Owned(mut s) => {
                    s.drain(..prefix_len);
                    Cow::Owned(s)
                }
            };
        }
    } else if no_timestamps {
        let prefix_len = log_timestamp_prefix_len(&out);
        if prefix_len > 0 {
            out = match out {
                Cow::Borrowed(s) => Cow::Borrowed(s.get(prefix_len..).unwrap_or(s)),
                Cow::Owned(mut s) => {
                    s.drain(..prefix_len);
                    Cow::Owned(s)
                }
            };
        }
    }
    Some(out)
}

pub fn transform_log_line(
    line: &str,
    plain: bool,
    strip_notes: bool,
    no_timestamps: bool,
) -> Option<String> {
    let body = strip_line_ending(line);
    let ending = line.get(body.len()..).unwrap_or("");
    let out = transform_log_body(body, plain, strip_notes, no_timestamps)?;
    let mut result = String::with_capacity(out.len() + ending.len());
    result.push_str(&out);
    result.push_str(ending);
    Some(result)
}

pub fn parse_timestamp_response(value: Option<&str>) -> Option<i64> {
    parse_js_date(value?.split('\n').map(str::trim).find(|l| !l.is_empty())?)
}

pub fn timestamp_capability_error(message: &str) -> CliError {
    CliError::new(
        ErrorCode::TimestampMetadataUnavailable,
        message,
        "Enable Jenkins Timestamper metadata for this build, or omit --since.",
    )
}

pub fn count_complete_lines(lines: &[&str]) -> usize {
    lines.iter().filter(|l| l.ends_with(['\n', '\r'])).count()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_split_on_every_break_kind() {
        assert_eq!(
            split_log_lines("a\r\nb\nc\rd"),
            vec!["a\r\n", "b\n", "c\r", "d"]
        );
        assert_eq!(split_log_lines(""), Vec::<String>::new());
    }

    #[test]
    fn tail_keeps_whole_lines_and_counts_skipped_bytes() {
        let tailed = tail_log_lines("é1\nl2\nl3\n", 2);
        assert_eq!(tailed.text, "l2\nl3\n");
        assert_eq!(tailed.skipped_bytes, 4);
        assert_eq!(tail_log_lines("one\n", 5).text, "one\n");
        assert!(parse_tail(0.0).is_err());
        assert!(parse_tail(1.5).is_err());
    }

    #[test]
    fn plain_drops_metadata_ansi_and_pipeline_framing() {
        let line = "\u{1b}[8mha:////abc\u{1b}[0m\u{1b}[32mok\u{1b}[0m\n";
        assert_eq!(
            transform_log_line(line, true, false, false).unwrap(),
            "ok\n"
        );
        assert_eq!(
            transform_log_line(line, false, true, false).unwrap(),
            "\u{1b}[32mok\u{1b}[0m\n"
        );
        assert_eq!(
            transform_log_line("[12:00:01] [Pipeline] sh\n", true, false, false),
            None
        );
        assert_eq!(
            transform_log_line("[2026-01-01T00:00:00.000Z]  hi\r\n", false, false, true).unwrap(),
            "hi\r\n"
        );
    }

    #[test]
    fn since_keeps_lines_at_or_after_the_cutoff() {
        let text = "2026-01-01T00:00:00.000Z  old\n2026-01-01T00:00:10.000Z  new";
        let cutoff = parse_since_cutoff("2026-01-01T00:00:05Z", 0).unwrap();
        assert_eq!(filter_timestamped_log(text, cutoff).unwrap().text, "new\n");
        assert_eq!(parse_since_cutoff("2s", 10_000).unwrap(), 8_000);
        assert!(parse_since_cutoff("soon", 0).is_err());
        assert_eq!(
            filter_timestamped_log("no stamps\n", 0).unwrap_err().code,
            ErrorCode::TimestampMetadataUnavailable
        );
    }

    #[test]
    fn dates_parse_as_javascript_date_parse_does() {
        // Expected values from `Date.parse` in Bun 1.4.5.
        for (input, expected) in [
            ("2026-08-01T12:00:00Z", 1_785_585_600_000),
            ("2026-08-01T12:00Z", 1_785_585_600_000),
            ("2026-08-01T12:00z", 1_785_585_600_000),
            ("2026-08-01T12:00+05:30", 1_785_565_800_000),
            ("2026-08-01", 1_785_542_400_000),
        ] {
            assert_eq!(parse_js_date(input), Some(expected), "{input}");
        }
    }

    #[test]
    fn fast_rfc3339_and_prefix_parsers_match_chrono_and_edge_cases() {
        for ts in [
            "1970-01-01T00:00:00.000Z",
            "1999-12-31T23:59:59.999Z",
            "2000-02-29T12:34:56.789Z",
            "2024-02-29T00:00:00.001+05:30",
            "2026-08-01T12:00:00.500-07:00",
            "2100-03-01T01:02:03.004Z",
        ] {
            let expected = DateTime::parse_from_rfc3339(ts).unwrap().timestamp_millis();
            assert_eq!(parse_fixed_rfc3339_ms(ts), Some(expected), "{ts}");
        }
        // Invalid calendar dates must be rejected rather than silently wrapped.
        assert_eq!(parse_fixed_rfc3339_ms("2025-02-29T00:00:00.000Z"), None);
        assert_eq!(parse_fixed_rfc3339_ms("2100-02-29T00:00:00.000Z"), None);
        assert_eq!(
            filter_timestamped_log("2025-02-29T00:00:00.000Z  bad\n", 0)
                .unwrap_err()
                .code,
            ErrorCode::TimestampMetadataUnavailable
        );

        assert_eq!(log_timestamp_prefix_len("[12:34:56] hi"), 11);
        assert_eq!(
            log_timestamp_prefix_len("[2026-08-01T12:34:56.123Z]  hi"),
            28
        );
        assert_eq!(
            log_timestamp_prefix_len("[2026-08-01T12:34:56+05:30] hi"),
            28
        );
        assert_eq!(log_timestamp_prefix_len("[Pipeline] sh"), 0);
        assert_eq!(log_timestamp_prefix_len("[12:34:56.] bad"), 0);

        assert!(matches!(
            strip_concealed_metadata("plain line\n"),
            Cow::Borrowed(_)
        ));
        assert_eq!(
            strip_concealed_metadata(
                "\u{1b}[8mha:////AAA\u{1b}[0mhello\n\u{1b}[8mha:////unclosed\n\u{1b}[0mnext\n"
            ),
            "hello\n\u{1b}[8mha:////unclosed\n\u{1b}[0mnext\n"
        );
    }
}
