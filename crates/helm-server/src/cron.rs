use chrono::{DateTime, Datelike, Duration, Local, Timelike};

/// Lightweight 5-field standard cron expression (`minute hour dom month dow`)
/// with support for `*`, `*/step`, `a-b`, `a-b/step`, comma lists, and macros
/// (`@hourly`, `@daily`, `@weekly`, `@monthly`).
#[derive(Debug, Clone)]
pub struct CronSchedule {
    minutes: [bool; 60],
    hours: [bool; 24],
    dom: [bool; 32],   // 1..=31
    months: [bool; 13], // 1..=12
    dow: [bool; 7],    // 0 = Sunday .. 6 = Saturday
    dom_wildcard: bool,
    dow_wildcard: bool,
}

impl CronSchedule {
    pub fn parse(expr: &str) -> Result<Self, String> {
        let trimmed = expr.trim();
        if trimmed.is_empty() {
            return Err("Cron expression cannot be empty".to_string());
        }
        let expanded = match trimmed.to_ascii_lowercase().as_str() {
            "@hourly" => "0 * * * *",
            "@daily" | "@midnight" => "0 0 * * *",
            "@weekly" => "0 0 * * 0",
            "@monthly" => "0 0 1 * *",
            _ => trimmed,
        };
        let parts: Vec<&str> = expanded.split_whitespace().collect();
        if parts.len() != 5 {
            return Err(format!(
                "Cron expression must have 5 fields (minute hour day-of-month month day-of-week), found {}",
                parts.len()
            ));
        }

        let mut minutes = [false; 60];
        parse_field(parts[0], 0, 59, false, &mut minutes)?;
        let mut hours = [false; 24];
        parse_field(parts[1], 0, 23, false, &mut hours)?;
        let mut dom = [false; 32];
        let dom_wildcard = parts[2] == "*";
        parse_field(parts[2], 1, 31, false, &mut dom)?;
        let mut months = [false; 13];
        parse_field(parts[3], 1, 12, false, &mut months)?;
        let mut dow = [false; 7];
        let dow_wildcard = parts[4] == "*";
        parse_field(parts[4], 0, 6, true, &mut dow)?;

        Ok(Self {
            minutes,
            hours,
            dom,
            months,
            dow,
            dom_wildcard,
            dow_wildcard,
        })
    }

    pub fn matches_local(&self, dt: DateTime<Local>) -> bool {
        let min = dt.minute() as usize;
        let hour = dt.hour() as usize;
        let day = dt.day() as usize;
        let month = dt.month() as usize;
        let weekday = dt.weekday().num_days_from_sunday() as usize;

        if !self.minutes[min] || !self.hours[hour] || !self.months[month] {
            return false;
        }
        let dom_ok = self.dom[day];
        let dow_ok = self.dow[weekday];
        // Standard Vixie cron semantics: if both DOM and DOW are restricted, either matches;
        // otherwise both must match.
        if !self.dom_wildcard && !self.dow_wildcard {
            dom_ok || dow_ok
        } else {
            dom_ok && dow_ok
        }
    }

    /// Find the next matching local minute strictly after `from` (searches up to 366 days).
    pub fn next_after(&self, from: DateTime<Local>) -> Option<DateTime<Local>> {
        // Truncate to start of next minute
        let base = from
            .with_second(0)
            .and_then(|t| t.with_nanosecond(0))
            .unwrap_or(from)
            + Duration::minutes(1);
        let max_minutes = 366 * 24 * 60;
        let mut cur = base;
        for _ in 0..max_minutes {
            if self.matches_local(cur) {
                return Some(cur);
            }
            cur += Duration::minutes(1);
        }
        None
    }
}

fn parse_field(
    raw: &str,
    min: usize,
    max: usize,
    is_dow: bool,
    out: &mut [bool],
) -> Result<(), String> {
    if raw.is_empty() {
        return Err("Empty cron field".to_string());
    }
    let mut any = false;
    for part in raw.split(',') {
        let part = part.trim();
        if part.is_empty() {
            return Err(format!("Empty segment in cron field '{raw}'"));
        }
        let (range_str, step) = if let Some((l, r)) = part.split_once('/') {
            let s: usize = r
                .parse()
                .map_err(|_| format!("Invalid cron step '{r}' in '{part}'"))?;
            if s == 0 {
                return Err(format!("Cron step must be >= 1 in '{part}'"));
            }
            (l, s)
        } else {
            (part, 1)
        };

        let (start, end) = if range_str == "*" {
            (min, max)
        } else if let Some((a, b)) = range_str.split_once('-') {
            let sa = parse_atom(a, min, max, is_dow)?;
            let sb = parse_atom(b, min, max, is_dow)?;
            if sa > sb {
                return Err(format!("Cron range start > end in '{part}'"));
            }
            (sa, sb)
        } else {
            let val = parse_atom(range_str, min, max, is_dow)?;
            if part.contains('/') {
                (val, max)
            } else {
                (val, val)
            }
        };

        let mut v = start;
        while v <= end {
            let idx = if is_dow && v == 7 { 0 } else { v };
            if idx < out.len() {
                out[idx] = true;
                any = true;
            }
            v += step;
        }
    }
    if !any {
        return Err(format!("Cron field '{raw}' matches no values"));
    }
    Ok(())
}

fn parse_atom(s: &str, min: usize, max: usize, is_dow: bool) -> Result<usize, String> {
    let val: usize = s
        .trim()
        .parse()
        .map_err(|_| format!("Invalid cron number '{s}'"))?;
    let upper = if is_dow { 7 } else { max };
    if val < min || val > upper {
        return Err(format!(
            "Cron value '{val}' out of range ({min}..={upper})"
        ));
    }
    Ok(val)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;

    #[test]
    fn parses_and_matches_standard_cron_expressions() {
        let sched = CronSchedule::parse("*/15 2-4 * * 1-5").unwrap();
        // Monday 03:30
        let mon = Local.with_ymd_and_hms(2026, 12, 14, 3, 30, 0).unwrap();
        assert!(sched.matches_local(mon));
        // Monday 03:31
        let mon_no = Local.with_ymd_and_hms(2026, 12, 14, 3, 31, 0).unwrap();
        assert!(!sched.matches_local(mon_no));
        // Sunday 03:30
        let sun = Local.with_ymd_and_hms(2026, 12, 13, 3, 30, 0).unwrap();
        assert!(!sched.matches_local(sun));

        let daily = CronSchedule::parse("@daily").unwrap();
        let next = daily.next_after(mon).unwrap();
        assert_eq!(next.hour(), 0);
        assert_eq!(next.minute(), 0);
        assert_eq!(next.day(), 15);
    }

    #[test]
    fn rejects_invalid_cron_expressions() {
        assert!(CronSchedule::parse("").is_err());
        assert!(CronSchedule::parse("* * *").is_err());
        assert!(CronSchedule::parse("60 * * * *").is_err());
        assert!(CronSchedule::parse("*/0 * * * *").is_err());
        assert!(CronSchedule::parse("5-2 * * * *").is_err());
    }
}
