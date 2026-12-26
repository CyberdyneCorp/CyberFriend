//! Tool arguments, read and refused as the Python release does.
//!
//! A model writes these arguments and reads the refusals, so both are part of the interface: which
//! spellings of a number or a date are accepted, and in what words the others are turned down.
use chrono::{DateTime, Datelike, NaiveDate, NaiveDateTime, NaiveTime, TimeDelta, Utc, Weekday};
use cyberfriend_core::{pynumber, pyregex::ascii_digits, pytext::strip};
use rmcp::model::JsonObject;
use serde_json::Value;

use super::tools::ToolFailure;

/// Where the refusals point. The part before the kind names the version of the validator.
const EXPLANATIONS: &str = "https://errors.pydantic.dev/2.14/v";

/// Longer numbers are not read at all.
const MAX_DIGITS: usize = 4300;

/// What is wrong with one argument: its kind, and the sentence for it.
type Problem = (&'static str, &'static str);

const MISSING: Problem = ("missing", "Field required");
const NOT_TEXT: Problem = ("string_type", "Input should be a valid string");
const NOT_WHOLE: Problem = ("int_type", "Input should be a valid integer");
const HAS_FRACTION: Problem = (
    "int_from_float",
    "Input should be a valid integer, got a number with a fractional part",
);
const NOT_A_NUMBER: Problem = (
    "int_parsing",
    "Input should be a valid integer, unable to parse string as an integer",
);
const TOO_LONG: Problem = (
    "int_parsing_size",
    "Unable to parse input string as an integer, exceeded maximum size",
);

/// Reads the arguments of one call and collects everything that is wrong with them.
pub struct Arguments<'a> {
    tool: &'static str,
    given: &'a JsonObject,
    problems: Vec<(&'static str, Problem)>,
}

impl<'a> Arguments<'a> {
    pub fn new(tool: &'static str, given: &'a JsonObject) -> Self {
        Self {
            tool,
            given,
            problems: Vec::new(),
        }
    }

    pub fn text(&mut self, name: &'static str) -> String {
        match self.given.get(name) {
            Some(Value::String(text)) => return text.clone(),
            Some(_) => self.problems.push((name, NOT_TEXT)),
            None => self.problems.push((name, MISSING)),
        }
        String::new()
    }

    pub fn optional_text(&mut self, name: &'static str) -> Option<String> {
        match self.given.get(name) {
            Some(Value::Null) | None => None,
            Some(_) => Some(self.text(name)),
        }
    }

    pub fn whole(&mut self, name: &'static str, default: i64) -> i64 {
        let read = self.given.get(name).map_or(Ok(default), whole);
        read.unwrap_or_else(|problem| {
            self.problems.push((name, problem));
            default
        })
    }

    /// Refuses the call if any argument was wrong. The refusal never repeats a value.
    pub fn check(self) -> Result<(), ToolFailure> {
        let count = self.problems.len();
        if count == 0 {
            return Ok(());
        }
        let plural = if count == 1 { "" } else { "s" };
        let mut text = format!(
            "{count} validation error{plural} for {}Arguments",
            self.tool
        );
        for (name, (kind, sentence)) in self.problems {
            text += &format!(
                "\n{name}\n  {sentence} [type={kind}]\n    \
                 For further information visit {EXPLANATIONS}/{kind}"
            );
        }
        Err(ToolFailure::Refused(text))
    }
}

/// A whole number, from any JSON value one is accepted in. The nearest `i64` if it does not fit.
pub fn whole(value: &Value) -> Result<i64, Problem> {
    match value {
        Value::Bool(flag) => Ok(i64::from(*flag)),
        Value::Number(number) => match (number.as_i64(), number.as_f64()) {
            (Some(whole), _) => Ok(whole),
            (None, Some(real)) if real.fract() != 0.0 => Err(HAS_FRACTION),
            // Saturates.
            (None, Some(real)) => Ok(real as i64),
            (None, None) => Err(NOT_WHOLE),
        },
        Value::String(text) => match serde_json::from_str(text) {
            // Some clients send a list or an object inside a string, so that is looked at.
            Ok(Value::Null | Value::Array(_) | Value::Object(_)) => Err(NOT_WHOLE),
            _ => whole_in_text(text),
        },
        Value::Null | Value::Array(_) | Value::Object(_) => Err(NOT_WHOLE),
    }
}

fn whole_in_text(text: &str) -> Result<i64, Problem> {
    let text = text.trim();
    if text.len() > MAX_DIGITS {
        return Err(TOO_LONG);
    }
    let text = match text.split_once('.') {
        Some((whole, zeros)) if !zeros.is_empty() && zeros.bytes().all(|b| b == b'0') => whole,
        _ => text,
    };
    let digits = text.strip_prefix(['+', '-']).unwrap_or(text);
    let is_number = digits
        .split('_')
        .all(|group| !group.is_empty() && group.bytes().all(|byte| byte.is_ascii_digit()));
    if !is_number {
        return Err(NOT_A_NUMBER);
    }
    let beyond = if text.starts_with('-') {
        i64::MIN
    } else {
        i64::MAX
    };
    Ok(text.replace('_', "").parse().unwrap_or(beyond))
}

/// The id of something on the platform, or `None` if it is a number no platform uses.
pub fn platform_id(value: &str, field: &str) -> Result<Option<i64>, ToolFailure> {
    let refused = || ToolFailure::Refused(format!("{field} must be a numeric platform id"));
    if let Some(id) = pynumber::int(value) {
        return Ok(Some(id));
    }
    // Not a number, or one beyond 64 bits.
    let digits = ascii_digits(strip(value));
    let digits = digits.strip_prefix(['+', '-']).unwrap_or(&digits);
    let is_number = digits
        .split('_')
        .all(|group| !group.is_empty() && group.bytes().all(|byte| byte.is_ascii_digit()));
    let count = digits.bytes().filter(u8::is_ascii_digit).count();
    if is_number && count <= MAX_DIGITS {
        Ok(None)
    } else {
        Err(refused())
    }
}

/// A moment written in ISO 8601. One without an offset is in UTC, which is how Discord stamps
/// messages.
pub fn instant(value: Option<&str>, field: &str) -> Result<Option<DateTime<Utc>>, ToolFailure> {
    let Some(value) = value else {
        return Ok(None);
    };
    let Some((local, offset)) = from_iso_format(value) else {
        let text = format!("{field} must be an ISO-8601 timestamp");
        return Err(ToolFailure::Refused(text));
    };
    let moment = local
        .checked_sub_signed(offset)
        .filter(|moment| (1..=9999).contains(&moment.year()));
    match moment {
        Some(moment) => Ok(Some(moment.and_utc())),
        None => Err(ToolFailure::Crashed(anyhow::anyhow!(
            "{field} is outside the years 1 to 9999 in UTC"
        ))),
    }
}

/// `datetime.fromisoformat` of Python 3.11, oddities included: the local time and its offset from
/// UTC.
fn from_iso_format(text: &str) -> Option<(NaiveDateTime, TimeDelta)> {
    let date_length = date_length(text.as_bytes())?;
    let date = date(text.as_bytes().get(..date_length)?)?;
    // Any one character may stand between the date and the time.
    let mut rest = text.get(date_length..)?.chars();
    if rest.next().is_none() {
        return Some((date.and_time(NaiveTime::MIN), TimeDelta::zero()));
    }
    let (time, offset) = time_and_offset(rest.as_str().as_bytes())?;
    Some((date.and_time(time), offset))
}

/// `YYYY-Www-dd` may go on with a day of the week or with an hour; it is read as an hour.
fn date_length(text: &[u8]) -> Option<usize> {
    let is_digit = |index: usize| text.get(index).is_some_and(u8::is_ascii_digit);
    match text {
        text if text.len() < 7 => None,
        text if text.len() == 7 => Some(7),
        [_, _, _, _, b'-', b'W', ..] => match text.get(8) {
            Some(b'-') if text.len() == 9 => None,
            Some(b'-') if !is_digit(10) => Some(10),
            _ => Some(8),
        },
        [_, _, _, _, b'-', ..] => Some(10),
        [_, _, _, _, b'W', ..] => {
            let digits = text[7..].iter().take_while(|byte| byte.is_ascii_digit());
            match 7 + digits.count() {
                end @ ..9 => Some(end),
                end if end % 2 == 0 => Some(7),
                _ => Some(8),
            }
        }
        _ => Some(8),
    }
}

fn date(text: &[u8]) -> Option<NaiveDate> {
    let (year, rest) = digits(text, 4)?;
    let year = i32::try_from(year).ok().filter(|&year| year > 0)?;
    let is_dashed = rest.first() == Some(&b'-');
    let rest = separated(rest, is_dashed)?;
    if let [b'W', rest @ ..] = rest {
        let (week, rest) = digits(rest, 2)?;
        let day = match rest {
            [] => 1,
            rest => digits(separated(rest, is_dashed)?, 1)?.0,
        };
        let day = Weekday::try_from(u8::try_from(day.checked_sub(1)?).ok()?).ok()?;
        return NaiveDate::from_isoywd_opt(year, week, day).filter(|date| date.year() > 0);
    }
    let (month, rest) = digits(rest, 2)?;
    let day = digits(separated(rest, is_dashed)?, 2)?.0;
    NaiveDate::from_ymd_opt(year, month, day)
}

/// The next part of a date, after a dash if the date has them.
fn separated(text: &[u8], is_dashed: bool) -> Option<&[u8]> {
    match text {
        [b'-', rest @ ..] if is_dashed => Some(rest),
        [b'-', ..] => None,
        rest => (!is_dashed).then_some(rest),
    }
}

fn time_and_offset(text: &[u8]) -> Option<(NaiveTime, TimeDelta)> {
    let zone = text.iter().position(|c| matches!(c, b'+' | b'-' | b'Z'));
    let (time, has_more) = clock(&text[..zone.unwrap_or(text.len())])?;
    let time = NaiveTime::from_hms_micro_opt(time[0], time[1], time[2], time[3])?;
    let Some(zone) = zone else {
        return (!has_more).then_some((time, TimeDelta::zero()));
    };
    // What is left between the time and the zone is ignored.
    let written = &text[zone + 1..];
    if text[zone] == b'Z' {
        return written.is_empty().then_some((time, TimeDelta::zero()));
    }
    let (offset, has_more) = clock(written)?;
    let [hours, minutes, seconds, micros] = offset.map(i64::from);
    let offset =
        TimeDelta::seconds(hours * 3600 + minutes * 60 + seconds) + TimeDelta::microseconds(micros);
    let offset = if text[zone] == b'-' { -offset } else { offset };
    (!has_more && offset.abs() < TimeDelta::days(1)).then_some((time, offset))
}

/// `HH[:MM[:SS[.ffffff]]]`, with all colons or none, and whether something follows that is no part
/// of it. Digits after the sixth are dropped.
fn clock(text: &[u8]) -> Option<([u32; 4], bool)> {
    let mut read = [0; 4];
    let mut rest = text;
    let has_colons = text.get(2) == Some(&b':');
    for part in &mut read[..3] {
        (*part, rest) = digits(rest, 2)?;
        rest = match rest {
            [] => return Some((read, false)),
            [_] => return Some((read, true)),
            [b':', rest @ ..] if has_colons => rest,
            [b'.' | b',', fraction @ ..] => {
                rest = fraction;
                break;
            }
            _ if has_colons => return None,
            _ => rest,
        };
    }
    let shown = rest.len().min(6);
    let (fraction, rest) = digits(rest, shown)?;
    read[3] = fraction * [100_000, 10_000, 1000, 100, 10, 1][shown - 1];
    let has_more = rest.iter().any(|byte| !byte.is_ascii_digit());
    Some((read, has_more))
}

fn digits(text: &[u8], count: usize) -> Option<(u32, &[u8])> {
    let (written, rest) = text.split_at_checked(count)?;
    let number = std::str::from_utf8(written).ok()?;
    let is_number = written.iter().all(u8::is_ascii_digit);
    Some((number.parse().ok().filter(|_| is_number)?, rest))
}
