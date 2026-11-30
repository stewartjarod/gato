//! Time zones for the `clock` behavior's `tz` param: an IANA name (`Europe/Paris`) read from
//! the system's `/usr/share/zoneinfo` (TZif, versions 1 to 4).
//!
//! The name is checked before any file is opened: `[A-Za-z0-9_+-]` segments joined by `/`, no
//! empty, `.` or `..` segment, not absolute, at most 128 bytes. The file must resolve (after
//! symlinks) to a regular file inside the zoneinfo folder, be at most 256 KiB and start with
//! `TZif`. Times past the last transition follow the file's POSIX TZ footer.

use std::io::Read;
use std::path::{Path, PathBuf};

/// The system zone database.
pub const ZONEINFO: &str = "/usr/share/zoneinfo";
/// Longest accepted zone name, in bytes.
const MAX_NAME: usize = 128;
/// Largest zone file read.
const MAX_FILE: u64 = 256 * 1024;

/// A loaded zone: transitions (UTC seconds) with the UTC offset (seconds east) from each one on,
/// the offset before the first, and the footer rule for later times.
#[derive(Debug, Clone, PartialEq)]
pub struct Zone {
    transitions: Vec<(i64, i32)>,
    initial: i32,
    rule: Option<Rule>,
}

/// Check a zone name's shape (no file access).
pub fn check_name(name: &str) -> Result<(), String> {
    let bad = || format!("'{name}' is not a time zone name (like Europe/Paris)");
    if name.is_empty() || name.len() > MAX_NAME || name.starts_with('/') {
        return Err(bad());
    }
    for seg in name.split('/') {
        let ok_chars = seg
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'+' | b'-'));
        if seg.is_empty() || seg == "." || seg == ".." || !ok_chars {
            return Err(bad());
        }
    }
    Ok(())
}

/// The zone file for `name` under `root`: a regular file that stays inside `root`.
pub fn zone_path(root: &Path, name: &str) -> Result<PathBuf, String> {
    check_name(name)?;
    let unknown = || format!("unknown time zone '{name}'");
    let root = std::fs::canonicalize(root).map_err(|_| unknown())?;
    let path = std::fs::canonicalize(root.join(name)).map_err(|_| unknown())?;
    let meta = std::fs::metadata(&path).map_err(|_| unknown())?;
    if !path.starts_with(&root) || !meta.is_file() {
        return Err(unknown());
    }
    Ok(path)
}

/// Load `name` from `root` (production: [`ZONEINFO`]).
pub fn load(root: &Path, name: &str) -> Result<Zone, String> {
    let path = zone_path(root, name)?;
    let mut bytes = Vec::new();
    std::fs::File::open(&path)
        .and_then(|f| f.take(MAX_FILE + 1).read_to_end(&mut bytes))
        .map_err(|_| format!("unknown time zone '{name}'"))?;
    if bytes.len() as u64 > MAX_FILE {
        return Err(format!("time zone '{name}': file too large"));
    }
    Zone::parse(&bytes).map_err(|e| format!("time zone '{name}': {e}"))
}

struct Header {
    version: u8,
    isutcnt: usize,
    isstdcnt: usize,
    leapcnt: usize,
    timecnt: usize,
    typecnt: usize,
    charcnt: usize,
}

fn be32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn header(b: &[u8], at: usize) -> Result<Header, String> {
    if b.get(at..at + 4) != Some(b"TZif") {
        return Err("not a TZif file".into());
    }
    let n = |i: usize| {
        be32(b, at + 20 + 4 * i)
            .map(|v| v as usize)
            .ok_or_else(|| "truncated header".to_string())
    };
    Ok(Header {
        version: *b.get(at + 4).ok_or("truncated header")?,
        isutcnt: n(0)?,
        isstdcnt: n(1)?,
        leapcnt: n(2)?,
        timecnt: n(3)?,
        typecnt: n(4)?,
        charcnt: n(5)?,
    })
}

impl Header {
    fn data_len(&self, time_size: usize) -> usize {
        self.timecnt * time_size
            + self.timecnt
            + self.typecnt * 6
            + self.charcnt
            + self.leapcnt * (time_size + 4)
            + self.isstdcnt
            + self.isutcnt
    }
}

impl Zone {
    /// Parse a TZif file (the 64-bit block and footer when the version has them).
    pub fn parse(b: &[u8]) -> Result<Zone, String> {
        let h1 = header(b, 0)?;
        if h1.typecnt == 0 || h1.typecnt > 256 || h1.timecnt > 100_000 {
            return Err("bad counts".into());
        }
        let v1_end = 44 + h1.data_len(4);
        let (h, at, size) = if h1.version >= b'2' {
            let h2 = header(b, v1_end)?;
            if h2.typecnt == 0 || h2.typecnt > 256 || h2.timecnt > 100_000 {
                return Err("bad counts".into());
            }
            (h2, v1_end + 44, 8)
        } else {
            (h1, 44, 4)
        };
        let end = at + h.data_len(size);
        if b.len() < end {
            return Err("truncated data".into());
        }
        let times = at;
        let idx = times + h.timecnt * size;
        let types = idx + h.timecnt;
        let offset_of = |t: usize| -> Result<i32, String> {
            if t >= h.typecnt {
                return Err("bad type index".into());
            }
            let p = types + 6 * t;
            Ok(i32::from_be_bytes(b[p..p + 4].try_into().unwrap()))
        };
        let mut transitions = Vec::with_capacity(h.timecnt);
        for i in 0..h.timecnt {
            let p = times + i * size;
            let t = if size == 8 {
                i64::from_be_bytes(b[p..p + 8].try_into().unwrap())
            } else {
                i64::from(i32::from_be_bytes(b[p..p + 4].try_into().unwrap()))
            };
            transitions.push((t, offset_of(usize::from(b[idx + i]))?));
        }
        // Before the first transition: the first non-DST type (RFC 8536 suggests type 0).
        let initial = offset_of(0)?;
        let rule = if size == 8 {
            let rest = &b[end..];
            match (
                rest.first(),
                rest[1.min(rest.len())..].iter().position(|&c| c == b'\n'),
            ) {
                (Some(b'\n'), Some(n)) => std::str::from_utf8(&rest[1..1 + n])
                    .ok()
                    .filter(|s| !s.is_empty())
                    .and_then(Rule::parse),
                _ => None,
            }
        } else {
            None
        };
        Ok(Zone {
            transitions,
            initial,
            rule,
        })
    }

    /// UTC offset (seconds east) at a UTC time.
    pub fn offset_at(&self, t: i64) -> i32 {
        match self.transitions.partition_point(|(at, _)| *at <= t) {
            0 => self.transitions.first().map_or_else(
                || self.rule.as_ref().map_or(self.initial, |r| r.offset_at(t)),
                |_| self.initial,
            ),
            n if n == self.transitions.len() => match &self.rule {
                Some(r) => r.offset_at(t),
                None => self.transitions[n - 1].1,
            },
            n => self.transitions[n - 1].1,
        }
    }
}

/// When a DST period starts or ends in a year.
#[derive(Debug, Clone, Copy, PartialEq)]
enum Date {
    /// `Jn`: day 1-365, February 29 never counted.
    Julian(u32),
    /// `n`: day 0-365, February 29 counted.
    Zero(u32),
    /// `Mm.w.d`: day `d` (0 = Sunday) of week `w` (5 = last) of month `m`.
    Month(u32, u32, u32),
}

/// A POSIX TZ string (`EST5EDT,M3.2.0,M11.1.0`). Offsets are seconds east of UTC.
#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    std: i32,
    dst: Option<(i32, (Date, i32), (Date, i32))>,
}

struct Cur<'a> {
    s: &'a [u8],
    i: usize,
}

impl Cur<'_> {
    fn peek(&self) -> Option<u8> {
        self.s.get(self.i).copied()
    }

    fn eat(&mut self, c: u8) -> bool {
        if self.peek() == Some(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn num(&mut self) -> Option<u32> {
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) && self.i - start < 6 {
            self.i += 1;
        }
        std::str::from_utf8(&self.s[start..self.i])
            .ok()?
            .parse()
            .ok()
    }

    fn name(&mut self) -> Option<()> {
        if self.eat(b'<') {
            while self.peek().is_some_and(|c| c != b'>') {
                self.i += 1;
            }
            return self.eat(b'>').then_some(());
        }
        let start = self.i;
        while self.peek().is_some_and(|c| c.is_ascii_alphabetic()) {
            self.i += 1;
        }
        (self.i - start >= 3).then_some(())
    }

    /// `[+-]hh[:mm[:ss]]` in seconds.
    fn hms(&mut self) -> Option<i32> {
        let neg = if self.eat(b'-') {
            true
        } else {
            self.eat(b'+');
            false
        };
        let mut secs = i64::from(self.num()?) * 3600;
        if self.eat(b':') {
            secs += i64::from(self.num()?) * 60;
            if self.eat(b':') {
                secs += i64::from(self.num()?);
            }
        }
        if secs > 167 * 3600 {
            return None;
        }
        let secs = secs as i32;
        Some(if neg { -secs } else { secs })
    }

    fn date(&mut self) -> Option<(Date, i32)> {
        let d = if self.eat(b'J') {
            Date::Julian(self.num().filter(|n| (1..=365).contains(n))?)
        } else if self.eat(b'M') {
            let m = self.num().filter(|n| (1..=12).contains(n))?;
            self.eat(b'.').then_some(())?;
            let w = self.num().filter(|n| (1..=5).contains(n))?;
            self.eat(b'.').then_some(())?;
            let d = self.num().filter(|n| *n <= 6)?;
            Date::Month(m, w, d)
        } else {
            Date::Zero(self.num().filter(|n| *n <= 365)?)
        };
        let time = if self.eat(b'/') { self.hms()? } else { 7200 };
        Some((d, time))
    }
}

impl Rule {
    pub fn parse(s: &str) -> Option<Rule> {
        let mut c = Cur {
            s: s.as_bytes(),
            i: 0,
        };
        c.name()?;
        let std = -c.hms()?;
        if c.peek().is_none() {
            return Some(Rule { std, dst: None });
        }
        c.name()?;
        let dst_off = match c.peek() {
            Some(b',') | None => std + 3600,
            _ => -c.hms()?,
        };
        // A DST name without rules: US rules by POSIX tradition; zic always writes them.
        if !c.eat(b',') {
            return None;
        }
        let start = c.date()?;
        c.eat(b',').then_some(())?;
        let end = c.date()?;
        if c.peek().is_some() {
            return None;
        }
        Some(Rule {
            std,
            dst: Some((dst_off, start, end)),
        })
    }

    pub fn offset_at(&self, t: i64) -> i32 {
        let Some((dst, start, end)) = self.dst else {
            return self.std;
        };
        let (year, _, _) = civil(days(t + i64::from(self.std)));
        // Start is given in standard local time, end in daylight local time.
        let at = |(d, time): (Date, i32), off: i32| {
            day_of(year, d) * 86_400 + i64::from(time) - i64::from(off)
        };
        let (s, e) = (at(start, self.std), at(end, dst));
        let in_dst = if s < e {
            s <= t && t < e
        } else {
            !(e <= t && t < s)
        };
        if in_dst {
            dst
        } else {
            self.std
        }
    }
}

fn leap(y: i64) -> bool {
    (y % 4 == 0 && y % 100 != 0) || y % 400 == 0
}

fn month_len(y: i64, m: u32) -> i64 {
    match m {
        2 if leap(y) => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        _ => 31,
    }
}

/// Days since 1970-01-01 of a civil date (Howard Hinnant's algorithm).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (i64::from(m) + 9) % 12;
    let doy = (153 * mp + 2) / 5 + i64::from(d) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The civil date of a day count since 1970-01-01.
pub fn civil(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + i64::from(m <= 2);
    (y, m, d)
}

/// Whole days since the epoch for a time (floored).
pub fn days(t: i64) -> i64 {
    t.div_euclid(86_400)
}

/// The day (since 1970-01-01) a rule date falls on in `year`.
fn day_of(year: i64, d: Date) -> i64 {
    let jan1 = days_from_civil(year, 1, 1);
    match d {
        Date::Julian(n) => jan1 + i64::from(n) - 1 + i64::from(leap(year) && n >= 60),
        Date::Zero(n) => jan1 + i64::from(n),
        Date::Month(m, w, wd) => {
            let first = days_from_civil(year, m, 1);
            let first_wd = (first + 4).rem_euclid(7); // 1970-01-01 was a Thursday
            let mut day = 1 + (i64::from(wd) - first_wd).rem_euclid(7) + (i64::from(w) - 1) * 7;
            while day > month_len(year, m) {
                day -= 7;
            }
            first + day - 1
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// A TZif v2 file: no v1 data, `transitions` as (time, type), `types` as UTC offsets, then
    /// `footer`.
    pub(crate) fn tzif(transitions: &[(i64, u8)], types: &[i32], footer: &str) -> Vec<u8> {
        let head = |timecnt: usize, typecnt: usize, charcnt: usize| {
            let mut h = b"TZif2".to_vec();
            h.extend([0u8; 15]);
            for n in [0, 0, 0, timecnt, typecnt, charcnt] {
                h.extend((n as u32).to_be_bytes());
            }
            h
        };
        let mut out = head(0, 1, 1);
        out.extend([0, 0, 0, 0, 0, 0, 0]); // one ttinfo + one NUL char
        out.extend(head(transitions.len(), types.len(), 1));
        for (t, _) in transitions {
            out.extend(t.to_be_bytes());
        }
        out.extend(transitions.iter().map(|(_, i)| *i));
        for off in types {
            out.extend(off.to_be_bytes());
            out.extend([0, 0]);
        }
        out.push(0);
        out.push(b'\n');
        out.extend(footer.as_bytes());
        out.push(b'\n');
        out
    }

    fn utc(y: i64, m: u32, d: u32, h: i64, min: i64) -> i64 {
        days_from_civil(y, m, d) * 86_400 + h * 3600 + min * 60
    }

    #[test]
    fn names_are_checked_before_any_file() {
        for ok in [
            "UTC",
            "Europe/Paris",
            "America/Argentina/Buenos_Aires",
            "Etc/GMT+5",
        ] {
            assert!(check_name(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "/etc/passwd",
            "../etc/passwd",
            "Europe/../../etc",
            "Europe//Paris",
            "./UTC",
            "Europe/Paris ",
            "a\0b",
            "Europe\\Paris",
            "~/x",
        ] {
            assert!(check_name(bad).is_err(), "{bad:?}");
        }
        assert!(check_name(&"A".repeat(129)).is_err());
    }

    #[test]
    fn zone_files_must_be_regular_files_inside_the_root() {
        let d = crate::testutil::unit_tmp("tz-root");
        let root = d.join("zoneinfo");
        std::fs::create_dir_all(root.join("Area")).unwrap();
        std::fs::write(root.join("Area/Town"), tzif(&[], &[3600], "CET-1")).unwrap();
        std::fs::write(d.join("outside"), tzif(&[], &[0], "UTC0")).unwrap();
        std::os::unix::fs::symlink(d.join("outside"), root.join("Escape")).unwrap();
        std::os::unix::fs::symlink(root.join("Area/Town"), root.join("Alias")).unwrap();
        std::fs::write(root.join("Junk"), b"not a zone").unwrap();
        assert_eq!(load(&root, "Area/Town").unwrap().offset_at(0), 3600);
        assert_eq!(load(&root, "Alias").unwrap().offset_at(0), 3600);
        assert!(load(&root, "Escape")
            .unwrap_err()
            .contains("unknown time zone"));
        assert!(load(&root, "Area")
            .unwrap_err()
            .contains("unknown time zone"));
        assert!(load(&root, "Nope/Where")
            .unwrap_err()
            .contains("unknown time zone"));
        assert!(load(&root, "Junk").unwrap_err().contains("not a TZif"));
        assert!(load(&root, "../outside").is_err());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn transitions_then_the_footer_rule() {
        // Fixed +1 before 2000, +2 from 2000, then New York rules from 2010.
        let z = Zone::parse(&tzif(
            &[(utc(2000, 1, 1, 0, 0), 1), (utc(2010, 1, 1, 0, 0), 2)],
            &[3600, 7200, -18000],
            "EST5EDT,M3.2.0,M11.1.0",
        ))
        .unwrap();
        assert_eq!(z.offset_at(utc(1990, 6, 1, 0, 0)), 3600);
        assert_eq!(z.offset_at(utc(2005, 6, 1, 0, 0)), 7200);
        // 2030: DST from Sunday 10 March 02:00 EST to Sunday 3 November 02:00 EDT.
        assert_eq!(z.offset_at(utc(2030, 1, 15, 12, 0)), -18000);
        assert_eq!(z.offset_at(utc(2030, 3, 10, 6, 59)), -18000);
        assert_eq!(z.offset_at(utc(2030, 3, 10, 7, 0)), -14400);
        assert_eq!(z.offset_at(utc(2030, 11, 3, 5, 59)), -14400);
        assert_eq!(z.offset_at(utc(2030, 11, 3, 6, 0)), -18000);
    }

    #[test]
    fn posix_rules_cover_the_southern_hemisphere_and_other_forms() {
        // Sydney: +10, DST +11 from first Sunday of October to first Sunday of April, 03:00.
        let syd = Rule::parse("AEST-10AEDT,M10.1.0,M4.1.0/3").unwrap();
        assert_eq!(syd.offset_at(utc(2031, 1, 10, 0, 0)), 39600);
        assert_eq!(syd.offset_at(utc(2031, 7, 10, 0, 0)), 36000);
        // Quoted names and minutes: India +05:30, no DST.
        assert_eq!(Rule::parse("<+0530>-5:30").unwrap().offset_at(0), 19800);
        // Julian and zero-based days, explicit DST offset.
        let j = Rule::parse("AAA3BBB2,J60/0,300/0").unwrap();
        assert_eq!(j.offset_at(utc(2031, 2, 28, 12, 0)), -10800);
        assert_eq!(j.offset_at(utc(2031, 6, 1, 12, 0)), -7200);
        for bad in [
            "",
            "X5",
            "EST",
            "EST5EDT",
            "EST5EDT,M13.1.0,M11.1.0",
            "EST5EDT,M3.2.0",
        ] {
            assert!(Rule::parse(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn civil_dates_round_trip() {
        for (y, m, d) in [(1970, 1, 1), (2000, 2, 29), (2026, 11, 30), (1969, 12, 31)] {
            assert_eq!(civil(days_from_civil(y, m, d)), (y, m, d));
        }
        assert_eq!(days_from_civil(1970, 1, 2), 1);
    }

    #[test]
    fn system_zones_load_when_present() {
        let root = Path::new(ZONEINFO);
        if !root.join("Etc/UTC").is_file() {
            return;
        }
        assert_eq!(load(root, "Etc/UTC").unwrap().offset_at(1_800_000_000), 0);
        if root.join("Asia/Kolkata").is_file() {
            assert_eq!(
                load(root, "Asia/Kolkata").unwrap().offset_at(1_800_000_000),
                19800
            );
        }
    }
}
