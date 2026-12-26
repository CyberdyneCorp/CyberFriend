//! Settings as the types the rest of the program takes.
//!
//! A value that does not fit stops the process. The message names the setting and never the value.
use std::time::Duration;

use chrono::TimeDelta;
use cyberfriend_core::app::reasoning::errors::ConfigurationError;

fn out_of_range(setting: &str) -> ConfigurationError {
    ConfigurationError(format!("{setting} is out of range"))
}

pub fn count(setting: &str, value: i64) -> Result<usize, ConfigurationError> {
    usize::try_from(value).map_err(|_| out_of_range(setting))
}

/// More than a century. A limit is multiplied and added to a point in time, neither of which may
/// overflow.
const LONGEST: Duration = Duration::from_secs(u32::MAX as u64);

/// Every setting in seconds becomes a `Duration` here. `nan` and `inf` are numbers to the settings,
/// and pass a check like "positive", but are no length of time.
pub fn seconds(setting: &str, value: f64) -> Result<Duration, ConfigurationError> {
    let length = Duration::try_from_secs_f64(value).ok();
    let length = length.filter(|length| *length <= LONGEST);
    length.ok_or_else(|| out_of_range(setting))
}

pub fn days(setting: &str, value: i64) -> Result<TimeDelta, ConfigurationError> {
    TimeDelta::try_days(value).ok_or_else(|| out_of_range(setting))
}

pub fn hours(setting: &str, value: i64) -> Result<TimeDelta, ConfigurationError> {
    TimeDelta::try_hours(value).ok_or_else(|| out_of_range(setting))
}

pub fn whole_seconds(setting: &str, value: i64) -> Result<TimeDelta, ConfigurationError> {
    TimeDelta::try_seconds(value).ok_or_else(|| out_of_range(setting))
}
