//! Usage and cost per person and feature, read live, with exclusions applied every time.
//!
//! The console's usage view is built here from two ports: the trace store ([`UsageSource`]) and our
//! database ([`UsageDirectory`]). Three rules carry the weight:
//!
//! - **Exclusion is never cached.** The trace store's rows are cached for five minutes, keyed by
//!   window and by the traces whose deletion was requested. Who has opted out, is being erased or has
//!   erased is read from our database on every request and applied to the cached rows, so an opt-out
//!   takes effect on the next request rather than when the cache expires.
//! - **Question text is never cached**, and only questions traced after the person was told their
//!   questions are recorded are returned as text. Earlier ones are counted, not shown.
//! - **A store that cannot be read is said to be unreadable.** `UsageUnavailable` is passed on;
//!   nothing stale is shown as current.
//!
//! Totals are "traced question runs": background work and opted-out askers are never traced, so this
//! is an undercount by design, and labelled as one.
use std::{
    cmp::Ordering,
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError},
    time::Duration,
};

use chrono::{DateTime, Datelike, NaiveDate, NaiveTime, TimeDelta, Utc, Weekday};
use indexmap::IndexMap;
use regex::Regex;
use tokio::time::Instant;

use crate::{
    ports::usage::{
        ModelCall, ToolCall, TraceCount, TracedQuestion, UsageDirectory, UsageExclusions,
        UsageRows, UsageSource, UsageWindow, ViewedPerson, VoiceUsage,
    },
    pytext,
};

pub const MAX_WINDOW_DAYS: i64 = 90;
pub const DEFAULT_WINDOW_DAYS: i64 = 30;
pub const CACHE_FOR: Duration = Duration::from_secs(300);
pub const CACHE_ENTRIES: usize = 32;
pub const TOTALS_LABEL: &str = "traced question runs";
/// 50 questions a page: far beyond a 90-day window of anybody's questions.
pub const MAX_PAGE: i64 = 1000;
/// Voice minutes are shown as a feature of their own; they are not traced runs.
pub const VOICE_FEATURE: &str = "voice";

const INSTANT: TimeDelta = TimeDelta::microseconds(1);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Grouping {
    Person,
    Feature,
    Model,
    Tool,
}

impl Grouping {
    pub const ALL: [Self; 4] = [Self::Person, Self::Feature, Self::Model, Self::Tool];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Person => "person",
            Self::Feature => "feature",
            Self::Model => "model",
            Self::Tool => "tool",
        }
    }

    pub fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|by| by.as_str() == text)
    }
}

/// A window the console will not read: malformed, reversed or too long.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
pub struct BadWindow(pub String);

/// A page number the console will not read: not 1 to [`MAX_PAGE`] in ASCII digits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("page must be a whole number from 1 to {MAX_PAGE}")]
pub struct BadPage;

/// `from` and `to` as inclusive ISO dates; the last 30 days by default.
pub fn window_of(
    start: Option<&str>,
    end: Option<&str>,
    today: NaiveDate,
) -> Result<UsageWindow, BadWindow> {
    let day = |raw: Option<&str>, name| match raw.filter(|raw| !raw.is_empty()) {
        Some(raw) => day(raw, name).map(Some),
        None => Ok(None),
    };
    let last = day(end, "to")?.unwrap_or(today);
    let first = day(start, "from")?.unwrap_or(last - TimeDelta::days(DEFAULT_WINDOW_DAYS - 1));
    if first > last {
        return Err(BadWindow("from must not be after to".into()));
    }
    if (last - first).num_days() + 1 > MAX_WINDOW_DAYS {
        let message = format!("the window is at most {MAX_WINDOW_DAYS} days");
        return Err(BadWindow(message));
    }
    Ok(UsageWindow {
        start: midnight(first),
        end: midnight(last + TimeDelta::days(1)),
    })
}

fn day(raw: &str, name: &str) -> Result<NaiveDate, BadWindow> {
    // A whole timestamp is read as its date.
    let date = iso_date(pytext::head(pytext::strip(raw), 10));
    date.ok_or_else(|| BadWindow(format!("{name} must be a date (YYYY-MM-DD)")))
}

/// Every spelling Python's `date.fromisoformat` reads: a calendar date or a week date, with or
/// without its dashes.
fn iso_date(text: &str) -> Option<NaiveDate> {
    static CALENDAR: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A([0-9]{4})(?:-([0-9]{2})-([0-9]{2})|([0-9]{2})([0-9]{2}))\z")
            .expect("valid pattern")
    });
    static WEEK: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A([0-9]{4})(?:-W([0-9]{2})(?:-([0-9]))?|W([0-9]{2})([0-9])?)\z")
            .expect("valid pattern")
    });
    let numbers = |pattern: &Regex| {
        let found = pattern.captures(text)?;
        let parts = found.iter().skip(1).flatten();
        let numbers = parts.map(|part| part.as_str().parse::<u32>().ok());
        numbers.collect::<Option<Vec<_>>>()
    };
    let date = if let Some(parts) = numbers(&CALENDAR) {
        NaiveDate::from_ymd_opt(parts[0] as i32, parts[1], parts[2])
    } else {
        let parts = numbers(&WEEK)?;
        let weekday = parts.get(2).copied().unwrap_or(1).checked_sub(1)?;
        let weekday = Weekday::try_from(u8::try_from(weekday).ok()?).ok()?;
        NaiveDate::from_isoywd_opt(parts[0] as i32, parts[1], weekday)
    };
    date.filter(|date| date.year() >= 1)
}

fn midnight(day: NaiveDate) -> DateTime<Utc> {
    day.and_time(NaiveTime::MIN).and_utc()
}

// --- the summary ------------------------------------------------------------

/// One row of the summary. A figure that does not apply to the grouping is `None`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UsageLine {
    pub key: String,
    pub name: Option<String>,
    pub questions: Option<i64>,
    pub input_tokens: Option<i64>,
    pub output_tokens: Option<i64>,
    pub cost: Option<f64>,
    pub tool_calls: Option<i64>,
    pub tools: BTreeSet<String>,
    pub voice_seconds: Option<i64>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct UsageTotals {
    pub questions: i64,
    pub input_tokens: i64,
    pub output_tokens: i64,
    pub cost: f64,
    pub tool_calls: i64,
    pub voice_seconds: i64,
}

/// A summary of [`TOTALS_LABEL`].
#[derive(Clone, Debug, PartialEq)]
pub struct UsageSummary {
    pub window: UsageWindow,
    pub grouping: Grouping,
    /// The dearest first.
    pub lines: Vec<UsageLine>,
    pub totals: UsageTotals,
    /// How long a trace is kept, for the screen to state; `None` when this process could not read
    /// it.
    pub retention_days: Option<i64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct QuestionsView {
    pub user_id: String,
    pub person: Option<ViewedPerson>,
    pub questions: Vec<TracedQuestion>,
    pub page: i64,
    pub total_pages: i64,
    /// Runs traced before the person was told, in the window: counted, never shown.
    pub hidden_before_notice: i64,
}

type CacheKey = (UsageWindow, BTreeSet<String>);

/// Rows before exclusion, for a limited time.
struct Cache {
    keep_for: Duration,
    entries: IndexMap<CacheKey, (Instant, Arc<UsageRows>)>,
}

impl Cache {
    fn get(&self, key: &CacheKey) -> Option<Arc<UsageRows>> {
        let (read_at, rows) = self.entries.get(key)?;
        (read_at.elapsed() < self.keep_for).then(|| rows.clone())
    }

    fn put(&mut self, key: CacheKey, rows: Arc<UsageRows>) {
        let keep_for = self.keep_for;
        self.entries
            .retain(|_, (read_at, _)| read_at.elapsed() < keep_for);
        while self.entries.len() >= CACHE_ENTRIES {
            self.entries.shift_remove_index(0);
        }
        self.entries.insert(key, (Instant::now(), rows));
    }
}

/// Fails with `UsageUnavailable` when the trace store cannot be read.
pub struct UsageService {
    source: Arc<dyn UsageSource>,
    directory: Arc<dyn UsageDirectory>,
    retention_days: Option<i64>,
    cache: Mutex<Cache>,
}

impl UsageService {
    pub fn new(
        source: Arc<dyn UsageSource>,
        directory: Arc<dyn UsageDirectory>,
        retention_days: Option<i64>,
    ) -> Self {
        Self {
            source,
            directory,
            retention_days,
            cache: Mutex::new(Cache {
                keep_for: CACHE_FOR,
                entries: IndexMap::new(),
            }),
        }
    }

    pub async fn summary(
        &self,
        window: &UsageWindow,
        grouping: Grouping,
    ) -> anyhow::Result<UsageSummary> {
        let exclusions = self.directory.exclusions(window).await?;
        let rows = self.rows(window, &exclusions.trace_ids).await?;
        let rows = kept(&rows, &exclusions);
        let voice = kept_voice(self.directory.voice(window).await?, &exclusions);
        let mut lines = group(&rows, &voice, grouping);
        if grouping == Grouping::Person {
            self.name(&mut lines).await?;
        }
        Ok(UsageSummary {
            window: *window,
            grouping,
            lines,
            totals: totals(&rows, &voice),
            retention_days: self.retention_days,
        })
    }

    pub async fn person(&self, user_id: &str) -> anyhow::Result<Option<ViewedPerson>> {
        self.directory.person(user_id).await
    }

    /// `user_id`'s questions after their notice; earlier ones only counted.
    pub async fn questions(
        &self,
        user_id: &str,
        person: Option<ViewedPerson>,
        window: &UsageWindow,
        page: i64,
    ) -> anyhow::Result<QuestionsView> {
        let notice = person.as_ref().and_then(|person| person.notice_at);
        let mut view = QuestionsView {
            user_id: user_id.to_owned(),
            person,
            questions: Vec::new(),
            page,
            total_pages: 0,
            hidden_before_notice: 0,
        };
        let exclusions = self.directory.exclusions(window).await?;
        if exclusions.excludes_person(user_id) {
            return Ok(view);
        }
        // The moment of the erasure is itself erased.
        let erased = exclusions.erased_before.get(user_id);
        let floor = erased.map_or(window.start, |cut| window.start.max(*cut + INSTANT));
        let shown_from = notice.map_or(window.end, |notice| notice.max(floor).min(window.end));
        let source = &self.source;
        if floor < shown_from {
            view.hidden_before_notice = source
                .count(user_id, floor, shown_from, &exclusions.trace_ids)
                .await?;
        }
        if shown_from >= window.end {
            return Ok(view);
        }
        let found = source
            .questions(user_id, shown_from, window.end, page)
            .await?;
        let is_shown = |question: &TracedQuestion| {
            !exclusions.trace_ids.contains(&question.trace_id)
                && !exclusions.excludes_moment(user_id, question.timestamp)
                && notice.is_some_and(|notice| question.timestamp >= notice)
        };
        view.questions = found.questions.into_iter().filter(is_shown).collect();
        view.page = found.page;
        view.total_pages = found.total_pages;
        Ok(view)
    }

    async fn rows(
        &self,
        window: &UsageWindow,
        trace_ids: &BTreeSet<String>,
    ) -> anyhow::Result<Arc<UsageRows>> {
        let key = (*window, trace_ids.clone());
        if let Some(rows) = self.cache().get(&key) {
            return Ok(rows);
        }
        let rows = Arc::new(self.source.aggregate(window, trace_ids).await?);
        self.cache().put(key, rows.clone());
        Ok(rows)
    }

    async fn name(&self, lines: &mut [UsageLine]) -> anyhow::Result<()> {
        let ids: Vec<_> = lines.iter().map(|line| line.key.clone()).collect();
        let mut names = self.directory.names(&ids).await?;
        for line in lines {
            line.name = names.remove(&line.key).filter(|name| !name.is_empty());
        }
        Ok(())
    }

    fn cache(&self) -> MutexGuard<'_, Cache> {
        self.cache.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn kept(rows: &UsageRows, exclusions: &UsageExclusions) -> UsageRows {
    fn those<T: Clone>(rows: &[T], is_kept: impl Fn(&T) -> bool) -> Vec<T> {
        rows.iter().filter(|row| is_kept(row)).cloned().collect()
    }
    UsageRows {
        traces: those(&rows.traces, |r| {
            !exclusions.excludes_day(&r.user_id, r.day)
        }),
        models: those(&rows.models, |r| {
            !exclusions.excludes_day(&r.user_id, r.day)
        }),
        tools: those(&rows.tools, |r| !exclusions.excludes_day(&r.user_id, r.day)),
    }
}

/// The directory already leaves excluded people out; checked again here.
fn kept_voice(mut voice: VoiceUsage, exclusions: &UsageExclusions) -> VoiceUsage {
    voice
        .by_user
        .retain(|user, _| !exclusions.excludes_person(user));
    voice
}

fn group(rows: &UsageRows, voice: &VoiceUsage, grouping: Grouping) -> Vec<UsageLine> {
    let mut lines = Lines::default();
    match grouping {
        Grouping::Person => {
            lines.add_runs(&rows.traces, |row| &row.user_id);
            lines.add_models(&rows.models, |row| &row.user_id);
            lines.add_tools(&rows.tools, |row| &row.user_id);
            for (user, seconds) in &voice.by_user {
                lines.of(user).voice_seconds = Some(*seconds);
            }
        }
        Grouping::Feature => {
            lines.add_runs(&rows.traces, |row| &row.feature);
            lines.add_models(&rows.models, |row| &row.feature);
            lines.add_tools(&rows.tools, |row| &row.feature);
            let seconds = voice_total(voice);
            if seconds != 0 {
                lines.of(VOICE_FEATURE).voice_seconds = Some(seconds);
            }
        }
        Grouping::Model => lines.add_models(&rows.models, |row| &row.model),
        Grouping::Tool => lines.add_tools(&rows.tools, |row| &row.tool),
    }
    lines.dearest_first()
}

/// The summary's lines by key, while they are added up.
#[derive(Default)]
struct Lines(BTreeMap<String, UsageLine>);

impl Lines {
    fn of(&mut self, key: &str) -> &mut UsageLine {
        let line = || UsageLine {
            key: key.to_owned(),
            ..UsageLine::default()
        };
        self.0.entry(key.to_owned()).or_insert_with(line)
    }

    fn add_runs(&mut self, rows: &[TraceCount], key: impl Fn(&TraceCount) -> &String) {
        for row in rows {
            *self.of(key(row)).questions.get_or_insert(0) += row.count;
        }
    }

    fn add_models(&mut self, rows: &[ModelCall], key: impl Fn(&ModelCall) -> &String) {
        for row in rows {
            let line = self.of(key(row));
            *line.input_tokens.get_or_insert(0) += row.input_tokens;
            *line.output_tokens.get_or_insert(0) += row.output_tokens;
            *line.cost.get_or_insert(0.0) += row.cost;
        }
    }

    fn add_tools(&mut self, rows: &[ToolCall], key: impl Fn(&ToolCall) -> &String) {
        for row in rows {
            let line = self.of(key(row));
            *line.tool_calls.get_or_insert(0) += row.calls;
            line.tools.insert(row.tool.clone());
        }
    }

    /// Lines that cost the same stay in the order of their keys.
    fn dearest_first(self) -> Vec<UsageLine> {
        let mut lines: Vec<_> = self.0.into_values().collect();
        let cost = |line: &UsageLine| line.cost.unwrap_or(0.0);
        lines.sort_by(|a, b| cost(b).partial_cmp(&cost(a)).unwrap_or(Ordering::Equal));
        lines
    }
}

fn voice_total(voice: &VoiceUsage) -> i64 {
    voice.by_user.values().sum::<i64>() + voice.anonymous
}

fn totals(rows: &UsageRows, voice: &VoiceUsage) -> UsageTotals {
    let mut totals = UsageTotals {
        questions: rows.traces.iter().map(|row| row.count).sum(),
        tool_calls: rows.tools.iter().map(|row| row.calls).sum(),
        voice_seconds: voice_total(voice),
        ..UsageTotals::default()
    };
    for row in &rows.models {
        totals.input_tokens += row.input_tokens;
        totals.output_tokens += row.output_tokens;
        totals.cost += row.cost;
    }
    totals
}

/// The number `raw` writes in at most 19 ASCII digits, if it fits a bigint.
fn digits(raw: &str) -> Option<i64> {
    let is_digits = raw.len() <= 19 && raw.bytes().all(|byte| byte.is_ascii_digit());
    is_digits.then(|| raw.parse().ok()).flatten()
}

/// `raw` if it is a platform account id (ASCII digits that fit a bigint), else `None`.
pub fn platform_id(raw: &str) -> Option<&str> {
    digits(raw).map(|_| raw)
}

/// A 1-based page number, page 1 when absent.
pub fn page_of(raw: Option<&str>) -> Result<i64, BadPage> {
    match raw {
        None | Some("") => Ok(1),
        Some(raw) => digits(raw)
            .filter(|page| (1..=MAX_PAGE).contains(page))
            .ok_or(BadPage),
    }
}
