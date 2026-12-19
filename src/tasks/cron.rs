//! Numeric five-field local-time cron, with calendar arithmetic for sparse schedules.
use crate::protocol::validate_text;
use anyhow::{Context, Result, bail, ensure};
use chrono::{Datelike, Local, TimeZone};
use serde_json::{Value, json};

pub const LIFETIME_MS: i64 = 30 * 24 * 60 * 60 * 1000;

pub struct Schedule {
    minutes: u64,
    hours: u64,
    days: u64,
    months: u64,
    weekdays: u64,
}

fn number(value: &str, min: u32, max: u32) -> Result<u32> {
    ensure!(
        value.bytes().all(|b| b.is_ascii_digit()),
        "expected a number"
    );
    let n = value.parse::<u32>().context("invalid cron number")?;
    ensure!((min..=max).contains(&n), "value must be {min}..={max}");
    Ok(n)
}

fn field(input: &str, min: u32, max: u32) -> Result<u64> {
    let mut mask = 0;
    for item in input.split(',') {
        let (range, step) = match item.split_once('/') {
            Some((range, step)) => (range, number(step, 1, max - min + 1)?),
            None => (item, 1),
        };
        let (start, end) = if range == "*" {
            (min, max)
        } else if let Some((lo, hi)) = range.split_once('-') {
            (number(lo, min, max)?, number(hi, min, max)?)
        } else {
            let n = number(range, min, max)?;
            (n, if item.contains('/') { max } else { n })
        };
        ensure!(start <= end, "range end precedes start");
        for n in (start..=end).step_by(step as usize) {
            mask |= 1_u64 << n;
        }
    }
    Ok(mask)
}

impl Schedule {
    pub fn parse(expr: &str) -> Result<Self> {
        validate_text(expr, "cron expression", 256)?;
        let parts = expr.split_ascii_whitespace().collect::<Vec<_>>();
        ensure!(
            parts.len() == 5,
            "expected five cron fields (minute hour day month weekday)"
        );
        let weekdays = field(parts[4], 0, 7).context("invalid cron weekday")?;
        Ok(Self {
            minutes: field(parts[0], 0, 59).context("invalid cron minute")?,
            hours: field(parts[1], 0, 23).context("invalid cron hour")?,
            days: field(parts[2], 1, 31).context("invalid cron day")?,
            months: field(parts[3], 1, 12).context("invalid cron month")?,
            weekdays: (weekdays & 127) | (weekdays >> 7),
        })
    }

    /// Strictly after 'after'. Evaluate local wall times, skipping nonexistent minutes
    /// and considering both valid instants when clocks move back.
    pub fn next(&self, after: i64) -> Result<i64> {
        let mut date = Local
            .timestamp_millis_opt(after)
            .single()
            .context("invalid time")?
            .date_naive();
        // Leap days can be eight years apart across a non-leap century.
        for _ in 0..=8 * 366 {
            let dom = self.days & (1 << date.day()) != 0;
            let dow = self.weekdays & (1 << date.weekday().num_days_from_sunday()) != 0;
            let day_ok = if self.days == 0xffff_fffe || self.weekdays == 127 {
                dom && dow
            } else {
                dom || dow
            };
            if day_ok && self.months & (1 << date.month()) != 0 {
                let mut best = None;
                for hour in (0..24).filter(|h| self.hours & (1 << h) != 0) {
                    for minute in (0..60).filter(|m| self.minutes & (1 << m) != 0) {
                        let time = date.and_hms_opt(hour, minute, 0).unwrap();
                        let local = Local.from_local_datetime(&time);
                        for dt in [local.earliest(), local.latest()].into_iter().flatten() {
                            let at = dt.timestamp_millis();
                            if at > after && best.is_none_or(|prev| at < prev) {
                                best = Some(at);
                            }
                        }
                    }
                }
                if let Some(at) = best {
                    return Ok(at);
                }
            }
            date = date.succ_opt().context("calendar overflow")?;
        }
        bail!("cron expression has no valid calendar date")
    }
}

pub fn display(at: i64) -> Result<String> {
    Ok(Local
        .timestamp_millis_opt(at)
        .single()
        .context("invalid time")?
        .to_rfc3339())
}

pub fn validate(expr: &str, prompt: &str) -> Result<Schedule> {
    validate_text(prompt, "cron prompt", 4096)?;
    Schedule::parse(expr)
}

pub fn plan(expr: &str, prompt: &str, recurring: bool, at: i64) -> Result<Value> {
    let next = validate(expr, prompt)?.next(at)?;
    let expires = recurring.then_some(at + LIFETIME_MS);
    ensure!(
        expires.is_none_or(|end| next <= end),
        "no run in the next 30 days, use --once for a later date"
    );
    Ok(
        json!({"action":"cron_create","cron":expr,"recurring":recurring,
        "next_run_ms":next,"next_run":display(next)?,"expires_at":expires}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn minute(y: i32, m: u32, d: u32, h: u32, min: u32) -> i64 {
        Local
            .with_ymd_and_hms(y, m, d, h, min, 0)
            .earliest()
            .unwrap()
            .timestamp_millis()
    }

    #[test]
    fn calendar_steps_ranges_and_day_semantics() -> Result<()> {
        let sat = minute(2026, 12, 19, 10, 15);
        assert_eq!(
            Schedule::parse("*/15 9-17 * * *")?.next(sat)?,
            minute(2026, 12, 19, 10, 30)
        );
        assert_eq!(
            Schedule::parse("1,23 9 * * 1-5")?.next(sat)?,
            minute(2026, 12, 21, 9, 1)
        );
        for sunday in [0, 7] {
            assert_eq!(
                Schedule::parse(&format!("0 9 1 * {sunday}"))?.next(sat)?,
                minute(2026, 12, 20, 9, 0)
            );
        }
        assert_eq!(
            Schedule::parse("0 9 20 * 1")?.next(sat)?,
            minute(2026, 12, 20, 9, 0)
        );
        assert_eq!(
            Schedule::parse("0 9 29 2 *")?.next(sat)?,
            minute(2028, 2, 29, 9, 0)
        );
        assert_eq!(
            Schedule::parse("0 0 1 1 *")?.next(sat)?,
            minute(2027, 1, 1, 0, 0)
        );
        assert!(Schedule::parse("0 0 31 2 *")?.next(sat).is_err());
        Ok(())
    }

    #[test]
    fn rejects_invalid_expressions() {
        for bad in [
            "",
            "* * * *",
            "* * * * * *",
            "@hourly",
            "*/0 * * * *",
            "2, * * * *",
            "0 0 * * MON",
            "60 0 * * *",
            "0 24 * * *",
            "0 0 0 * *",
            "0 0 * 0 *",
            "0 0 * * 8",
            "0 0 * * 3-1",
            "*/* * * * *",
            "0 0 ? * *",
        ] {
            assert!(Schedule::parse(bad).is_err(), "{bad}");
        }
    }
}
