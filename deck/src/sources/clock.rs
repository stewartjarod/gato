//! The `clock` state behavior: `{time, date}` in local time, or in the IANA zone `tz` names
//! (read from `/usr/share/zoneinfo`, see [`super::tz`]; a bad name is an error face).
//!
//! `format` (default `%H:%M`) gives `time` and `date` (default `%a %d %b`) gives `date`, both
//! in a strftime subset: `%H %M %S %I %p %a %b %d %Y` and `%%`; anything else stays as written.
//! The source wakes on the second when either format shows seconds, else on the minute.

use super::shared::{self, Emit, OnDrop};
use super::tz::{self, Zone};
use super::SourceSpec;
use serde_json::{json, Value};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

pub const DEFAULT_FORMAT: &str = "%H:%M";
pub const DEFAULT_DATE: &str = "%a %d %b";
/// Wake this long after a boundary, so the new second or minute has surely begun.
const SLACK: Duration = Duration::from_millis(5);

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// The broken-down local time fields the formats use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tm {
    pub year: i32,
    /// 0-11.
    pub month: usize,
    pub day: u32,
    /// 0 = Sunday.
    pub weekday: usize,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

extern "C" {
    /// POSIX; the libc crate does not bind it.
    fn tzset();
}

/// Local time for a Unix timestamp (`localtime_r`, after `tzset` so a zone change is seen).
pub fn local(secs: i64) -> Tm {
    let t = secs as libc::time_t;
    // SAFETY: tzset has no arguments; localtime_r writes only into the zeroed `tm` we own.
    let tm = unsafe {
        tzset();
        let mut tm: libc::tm = std::mem::zeroed();
        libc::localtime_r(&t, &mut tm);
        tm
    };
    Tm {
        year: tm.tm_year + 1900,
        month: tm.tm_mon.clamp(0, 11) as usize,
        day: tm.tm_mday as u32,
        weekday: tm.tm_wday.clamp(0, 6) as usize,
        hour: tm.tm_hour as u32,
        minute: tm.tm_min as u32,
        second: tm.tm_sec as u32,
    }
}

/// Format `tm` with the supported strftime subset.
pub fn format(fmt: &str, tm: &Tm) -> String {
    let mut out = String::new();
    let mut chars = fmt.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('H') => out.push_str(&format!("{:02}", tm.hour)),
            Some('M') => out.push_str(&format!("{:02}", tm.minute)),
            Some('S') => out.push_str(&format!("{:02}", tm.second)),
            Some('I') => out.push_str(&format!("{:02}", (tm.hour + 11) % 12 + 1)),
            Some('p') => out.push_str(if tm.hour < 12 { "AM" } else { "PM" }),
            Some('a') => out.push_str(DAYS[tm.weekday]),
            Some('b') => out.push_str(MONTHS[tm.month]),
            Some('d') => out.push_str(&format!("{:02}", tm.day)),
            Some('Y') => out.push_str(&tm.year.to_string()),
            Some('%') => out.push('%'),
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

/// True when the format shows seconds.
fn has_seconds(fmt: &str) -> bool {
    let mut chars = fmt.chars();
    while let Some(c) = chars.next() {
        if c == '%' && chars.next() == Some('S') {
            return true;
        }
    }
    false
}

/// How long from `now` (time since the Unix epoch) to the next tick: the next whole second if
/// `format` shows seconds, else the next whole minute. Zone offsets are whole minutes, so UTC
/// boundaries are local ones.
pub fn next_tick(now: Duration, format: &str) -> Duration {
    let period = if has_seconds(format) { 1 } else { 60 };
    let into = Duration::new(now.as_secs() % period, now.subsec_nanos());
    Duration::from_secs(period) - into
}

/// The state for one moment.
pub fn state_at(secs: i64, time_fmt: &str, date_fmt: &str) -> Value {
    state_in(secs, None, time_fmt, date_fmt)
}

/// Time fields for a Unix timestamp in a zone.
pub fn zoned(secs: i64, zone: &Zone) -> Tm {
    let t = secs + i64::from(zone.offset_at(secs));
    let day = tz::days(t);
    let (year, month, d) = tz::civil(day);
    let into = t.rem_euclid(86_400);
    Tm {
        year: year as i32,
        month: (month - 1) as usize,
        day: d,
        weekday: (day + 4).rem_euclid(7) as usize,
        hour: (into / 3600) as u32,
        minute: (into / 60 % 60) as u32,
        second: (into % 60) as u32,
    }
}

/// The state for one moment, in `zone` or else local time.
pub fn state_in(secs: i64, zone: Option<&Zone>, time_fmt: &str, date_fmt: &str) -> Value {
    let tm = match zone {
        Some(z) => zoned(secs, z),
        None => local(secs),
    };
    json!({"time": format(time_fmt, &tm), "date": format(date_fmt, &tm)})
}

/// Start a clock source: a thread that reports now and on every tick until the handle drops.
pub fn start(spec: &SourceSpec, emit: Emit) -> Result<OnDrop, String> {
    let time_fmt = spec
        .param_text("format")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_FORMAT.into());
    let date_fmt = spec
        .param_text("date")
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| DEFAULT_DATE.into());
    let zone = match spec.param_text("tz").filter(|s| !s.trim().is_empty()) {
        Some(name) => Some(tz::load(std::path::Path::new(tz::ZONEINFO), name.trim())?),
        None => None,
    };
    // Checked per format: joining them could turn a trailing `%` and a leading `S` into `%S`.
    let tick_fmt = if has_seconds(&time_fmt) || has_seconds(&date_fmt) {
        "%S"
    } else {
        ""
    };
    let stop = Arc::new((Mutex::new(false), Condvar::new()));
    let flag = stop.clone();
    thread::spawn(move || loop {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        emit(shared::state(state_in(
            now.as_secs() as i64,
            zone.as_ref(),
            &time_fmt,
            &date_fmt,
        )));
        let wait = next_tick(now, tick_fmt) + SLACK;
        let (lock, cv) = &*flag;
        let stopped = lock.lock().unwrap();
        let (stopped, _) = cv.wait_timeout_while(stopped, wait, |s| !*s).unwrap();
        if *stopped {
            return;
        }
    });
    Ok(OnDrop::new(move || {
        let (lock, cv) = &*stop;
        *lock.lock().unwrap() = true;
        cv.notify_all();
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_ticks_on_minute_without_seconds() {
        // 12:34:30.25 UTC.
        let now = Duration::new(1_795_000_000 - 1_795_000_000 % 60 + 30, 250_000_000);
        assert_eq!(next_tick(now, "%H:%M"), Duration::from_millis(29_750));
        assert_eq!(next_tick(now, "%H:%M:%S"), Duration::from_millis(750));
        assert_eq!(next_tick(now, "%a %d %b"), Duration::from_millis(29_750));
        // `%%S` is a literal "%S", not seconds.
        assert_eq!(next_tick(now, "%%S"), Duration::from_millis(29_750));
        // Exactly on a boundary: a whole period.
        let edge = Duration::from_secs(1_795_000_000 - 1_795_000_000 % 60);
        assert_eq!(next_tick(edge, "%H:%M"), Duration::from_secs(60));
    }

    fn spec(params: Value) -> SourceSpec {
        SourceSpec {
            behavior: "clock".into(),
            params: params.as_object().unwrap().clone(),
            dir: None,
            env: Vec::new(),
            hosts: Vec::new(),
            inputs: Default::default(),
        }
    }

    #[test]
    fn a_zone_gives_that_zones_time_and_date() {
        let zone = Zone::parse(&crate::sources::tz::tests::tzif(
            &[],
            &[19800],
            "<+0530>-5:30",
        ))
        .unwrap();
        // 2026-11-30 20:00:00 UTC is Tuesday 01:30 on 1 December at +05:30.
        let t = crate::sources::tz::days_from_civil(2026, 11, 30) * 86_400 + 20 * 3600;
        assert_eq!(
            state_in(t, Some(&zone), "%H:%M:%S", "%a %d %b %Y"),
            json!({"time": "01:30:00", "date": "Tue 01 Dec 2026"})
        );
    }

    #[test]
    fn a_bad_zone_is_an_error_face_not_local_time() {
        let emit: Emit = Arc::new(|_| {});
        for tz in ["Nowhere/Atlantis", "../../etc/passwd", "/etc/localtime"] {
            let err = start(&spec(json!({"tz": tz})), emit.clone()).err().unwrap();
            assert!(err.contains("time zone"), "{tz}: {err}");
        }
    }

    #[test]
    fn formats_the_supported_subset() {
        let tm = Tm {
            year: 2026,
            month: 10,
            day: 4,
            weekday: 3,
            hour: 13,
            minute: 5,
            second: 9,
        };
        assert_eq!(format("%H:%M:%S", &tm), "13:05:09");
        assert_eq!(format("%I:%M %p", &tm), "01:05 PM");
        assert_eq!(format("%a %d %b %Y", &tm), "Wed 04 Nov 2026");
        assert_eq!(format("100%% %q %", &tm), "100% %q %");
        let midnight = Tm { hour: 0, ..tm };
        assert_eq!(format("%I %p", &midnight), "12 AM");
    }
}
