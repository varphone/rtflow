//! RTSP Normal Play Time range parsing and rendering.
use rtflow_core::error::{Error, Result};
use std::time::Duration;

/// How a live RTSP presentation maps media time to Normal Play Time.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
#[non_exhaustive]
pub enum TimelineMode {
    /// Per-session live range (`npt=now-`/`npt=0-`); VLC starts at zero.
    #[default]
    Relative,
    /// NPT starts at seconds since the server process started; reconnects
    /// continue on the same clock.
    ServerUptime,
    /// NPT starts at Unix epoch seconds.
    Unix,
    /// NPT starts at `offset + seconds since server start`.
    Absolute { offset: Duration },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum NptPosition {
    Now,
    Time(Duration),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct NptRange {
    pub start: NptPosition,
    pub end: Option<Duration>,
}

impl NptRange {
    pub fn parse(value: &str) -> Result<Self> {
        let value = value
            .trim()
            .strip_prefix("npt=")
            .ok_or_else(|| Error::Rtsp("unsupported RTSP Range unit".into()))?;
        let (start, end) = value
            .split_once('-')
            .ok_or_else(|| Error::Rtsp("invalid NPT range".into()))?;
        let start = if start.eq_ignore_ascii_case("now") {
            NptPosition::Now
        } else {
            NptPosition::Time(parse_seconds(start)?)
        };
        let end = (!end.trim().is_empty())
            .then(|| parse_seconds(end))
            .transpose()?;
        if let (NptPosition::Time(start), Some(end)) = (start, end)
            && end < start
        {
            return Err(Error::Rtsp("NPT range end precedes start".into()));
        }
        Ok(Self { start, end })
    }

    pub fn render(self) -> String {
        let start = match self.start {
            NptPosition::Now => "now".into(),
            NptPosition::Time(value) => render_seconds(value),
        };
        let end = self.end.map(render_seconds).unwrap_or_default();
        format!("npt={start}-{end}")
    }
}

/// Absolute-time `clock=` range (RFC 2326 §12.24).
///
/// Endpoints are Unix seconds; `None` means the endpoint was omitted. The
/// server maps them onto its own Normal Play Time when the presentation has an
/// absolute timeline (see [`TimelineMode`]); a relative live timeline has no
/// anchor and must reject the request with 457.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ClockRange {
    pub start: Option<u64>,
    pub end: Option<u64>,
}

impl ClockRange {
    pub fn parse(value: &str) -> Result<Self> {
        let value = value
            .trim()
            .strip_prefix("clock=")
            .ok_or_else(|| Error::Rtsp("unsupported RTSP Range unit".into()))?;
        let (start, end) = value
            .split_once('-')
            .ok_or_else(|| Error::Rtsp("invalid clock range".into()))?;
        let start = (!start.trim().is_empty())
            .then(|| parse_clock(start))
            .transpose()?;
        let end = (!end.trim().is_empty())
            .then(|| parse_clock(end))
            .transpose()?;
        if let (Some(start), Some(end)) = (start, end)
            && end < start
        {
            return Err(Error::Rtsp("clock range end precedes start".into()));
        }
        Ok(Self { start, end })
    }
}

/// Parse `YYYYMMDDTHHMMSSZ` (ISO 8601 basic form, UTC) into Unix seconds.
fn parse_clock(value: &str) -> Result<u64> {
    let value = value.trim();
    let bytes = value.as_bytes();
    let invalid = || Error::Rtsp("invalid clock timestamp".into());
    if bytes.len() != 16 || bytes.get(8) != Some(&b'T') || bytes.get(15) != Some(&b'Z') {
        return Err(invalid());
    }
    let number = |range: std::ops::Range<usize>| -> Result<i64> {
        let digits = value.get(range).ok_or_else(invalid)?;
        if !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return Err(invalid());
        }
        digits.parse::<i64>().map_err(|_| invalid())
    };
    let year = number(0..4)?;
    let month = number(4..6)?;
    let day = number(6..8)?;
    let hour = number(9..11)?;
    let minute = number(11..13)?;
    let second = number(13..15)?;
    if !(1..=12).contains(&month)
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
    {
        return Err(invalid());
    }
    let days = days_from_civil(year, month, day);
    let seconds = days
        .saturating_mul(86_400)
        .saturating_add(hour.saturating_mul(3_600))
        .saturating_add(minute.saturating_mul(60))
        .saturating_add(second.min(59));
    u64::try_from(seconds).map_err(|_| invalid())
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 {
        year.saturating_sub(1)
    } else {
        year
    };
    let era = (if year >= 0 {
        year
    } else {
        year.saturating_sub(399)
    })
    .checked_div(400)
    .unwrap_or(0);
    let year_of_era = year.saturating_sub(era.saturating_mul(400));
    let day_of_year = (if month > 2 {
        month.saturating_sub(3)
    } else {
        month.saturating_add(9)
    })
    .saturating_mul(153)
    .saturating_add(2)
    .checked_div(5)
    .unwrap_or(0)
    .saturating_add(day)
    .saturating_sub(1);
    let day_of_era = year_of_era
        .saturating_mul(365)
        .saturating_add(year_of_era.checked_div(4).unwrap_or(0))
        .saturating_sub(year_of_era.checked_div(100).unwrap_or(0))
        .saturating_add(day_of_year);
    era.saturating_mul(146_097)
        .saturating_add(day_of_era)
        .saturating_sub(719_468)
}
fn parse_seconds(value: &str) -> Result<Duration> {
    let value = value
        .trim()
        .parse::<f64>()
        .map_err(|_| Error::Rtsp("invalid NPT timestamp".into()))?;
    if !value.is_finite() || value < 0.0 {
        return Err(Error::Rtsp("invalid NPT timestamp".into()));
    }
    Duration::try_from_secs_f64(value).map_err(|_| Error::Limit("NPT timestamp"))
}

fn render_seconds(value: Duration) -> String {
    let mut rendered = format!("{:.6}", value.as_secs_f64());
    while rendered.ends_with('0') {
        rendered.pop();
    }
    if rendered.ends_with('.') {
        rendered.push('0');
    }
    rendered
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_range_parses_iso8601_basic_utc() {
        let range = ClockRange::parse("clock=20261205T120000Z-20261205T130000Z").unwrap();
        assert_eq!(range.start, Some(1_796_472_000));
        assert_eq!(range.end, Some(1_796_475_600));
        assert_eq!(
            ClockRange::parse("clock=-20261205T130000Z").unwrap().start,
            None
        );
        assert_eq!(
            ClockRange::parse("clock=20261205T120000Z-").unwrap().end,
            None
        );
        // Reverse and malformed values are rejected.
        assert!(ClockRange::parse("clock=20261205T130000Z-20261205T120000Z").is_err());
        assert!(ClockRange::parse("clock=2026-12-05T12:00:00Z-").is_err());
        assert!(ClockRange::parse("npt=0-").is_err());
    }
    #[test]
    fn npt_range_round_trips_and_rejects_reverse_ranges() {
        let range = NptRange::parse("npt=12.5-20").unwrap();
        assert_eq!(
            range.start,
            NptPosition::Time(Duration::from_millis(12_500))
        );
        assert_eq!(range.render(), "npt=12.5-20.0");
        assert!(NptRange::parse("npt=20-10").is_err());
        assert_eq!(NptRange::parse("npt=now-").unwrap().start, NptPosition::Now);
    }
}
