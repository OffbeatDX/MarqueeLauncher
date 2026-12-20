/// The clock as the UI shows it: "3:05 PM" or "15:05".
fn format_clock(hour: u32, minute: u32, twelve_hour: bool) -> String {
    if twelve_hour {
        let ampm = if hour < 12 { "AM" } else { "PM" };
        let h12 = match hour % 12 {
            0 => 12,
            h => h,
        };
        format!("{h12}:{minute:02} {ampm}")
    } else {
        format!("{hour:02}:{minute:02}")
    }
}

/// A calendar date as the UI shows it: "Oct 16, 2026".
fn format_civil_date(year: i64, month: u32, day: u32) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let m = MONTHS
        .get((month as usize).wrapping_sub(1))
        .copied()
        .unwrap_or("");
    format!("{m} {day}, {year}")
}

pub fn now_string(twelve_hour: bool) -> String {
    let now = unix_secs();
    let local = (now as i64 + local_offset(now)).rem_euclid(86400) as u32;
    format_clock(local / 3600, local / 60 % 60, twelve_hour)
}

/// Seconds since the Unix epoch (0 if the clock is before 1970). The single source
/// for wall-clock seconds — stats, UI, and log timestamps all derive from this.
pub fn unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn now_unix() -> i32 {
    unix_secs().min(i32::MAX as u64) as i32
}

/// (hours, minutes, seconds, millis) of the current UTC day — log-line timestamps.
pub fn now_hms_milli() -> (u64, u64, u64, u64) {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let t = now.as_secs() % 86_400;
    (
        t / 3600,
        (t % 3600) / 60,
        t % 60,
        now.subsec_millis() as u64,
    )
}

/// `unix` as local wall-clock time, through the system's time zone rules.
#[cfg(windows)]
fn local_systemtime(unix: u64) -> Option<windows_sys::Win32::Foundation::SYSTEMTIME> {
    use windows_sys::Win32::Foundation::FILETIME;
    use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    let ticks = (unix + 11_644_473_600) * 10_000_000;
    let ft = FILETIME {
        dwLowDateTime: (ticks & 0xFFFF_FFFF) as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    // SAFETY: Both calls get pointers to locals that outlive them. FILETIME and
    // SYSTEMTIME are plain integers (all-zero is valid), a null time-zone
    // pointer means the current zone, and each output is read only after its
    // call reports success.
    unsafe {
        let mut utc = std::mem::zeroed();
        if FileTimeToSystemTime(&ft, &mut utc) == 0 {
            return None;
        }
        let mut st = std::mem::zeroed();
        if SystemTimeToTzSpecificLocalTime(std::ptr::null(), &utc, &mut st) == 0 {
            return None;
        }
        Some(st)
    }
}

pub fn format_date(unix: u64) -> String {
    if unix == 0 {
        return String::new();
    }
    let (year, month, day) = civil_from_days(local_day(unix));
    format_civil_date(year, month, day)
}

#[cfg(target_os = "linux")]
pub fn local_offset(unix: u64) -> i64 {
    let Ok(t) = libc::time_t::try_from(unix) else {
        return 0;
    };
    let mut tm = std::mem::MaybeUninit::uninit();
    // SAFETY: localtime_r writes to caller-owned storage, initialized on success.
    unsafe {
        if libc::localtime_r(&t, tm.as_mut_ptr()).is_null() {
            return 0;
        }
        #[allow(clippy::unnecessary_cast)] // c_long is 32 bits on 32-bit Linux.
        let seconds = tm.assume_init().tm_gmtoff as i64;
        seconds
    }
}

#[cfg(windows)]
/// Seconds the local clock is ahead of UTC at `unix`, daylight saving
/// included (0 if the conversion fails).
pub fn local_offset(unix: u64) -> i64 {
    let Some(st) = local_systemtime(unix) else {
        return 0;
    };
    let local = days_from_civil(st.wYear as i64, st.wMonth as u32, st.wDay as u32) * 86_400
        + st.wHour as i64 * 3600
        + st.wMinute as i64 * 60
        + st.wSecond as i64;
    local - unix as i64
}

/// The local calendar day `unix` falls on, as days since 1970-01-01.
pub fn local_day(unix: u64) -> i64 {
    (unix as i64 + local_offset(unix)).div_euclid(86_400)
}

/// Days since 1970-01-01 for a proleptic Gregorian date (Howard Hinnant's
/// `days_from_civil`).
pub fn days_from_civil(y: i64, m: u32, d: u32) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let (m, d) = (m as i64, d as i64);
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// The inverse of [`days_from_civil`]: (year, month, day).
pub fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    (y, m, d)
}

/// "YYYY-MM-DD" for a day number: the key of a day in the stats history.
pub fn day_key(day: i64) -> String {
    let (y, m, d) = civil_from_days(day);
    format!("{y:04}-{m:02}-{d:02}")
}

/// The day number for a "YYYY-MM-DD" key, or None if it isn't one.
pub fn parse_day_key(key: &str) -> Option<i64> {
    let mut it = key.splitn(3, '-');
    let y = it.next()?.parse::<i64>().ok()?;
    let m = it.next()?.parse::<u32>().ok()?;
    let d = it.next()?.parse::<u32>().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    Some(days_from_civil(y, m, d))
}

/// Day of the week for a day number, Monday = 0 … Sunday = 6.
pub fn weekday_mon0(day: i64) -> i64 {
    // 1970-01-01 was a Thursday (3 with Monday = 0).
    (day + 3).rem_euclid(7)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clock_formats_both_ways() {
        assert_eq!(format_clock(15, 5, true), "3:05 PM");
        assert_eq!(format_clock(15, 5, false), "15:05");
        assert_eq!(format_clock(0, 0, true), "12:00 AM");
        assert_eq!(format_clock(0, 7, false), "00:07");
        assert_eq!(format_clock(12, 30, true), "12:30 PM");
        assert_eq!(format_clock(11, 59, true), "11:59 AM");
        assert_eq!(format_clock(9, 41, false), "09:41");
    }

    #[test]
    fn dates_read_month_day_year() {
        assert_eq!(format_civil_date(2026, 10, 16), "Oct 16, 2026");
        assert_eq!(format_civil_date(2024, 1, 1), "Jan 1, 2024");
        assert_eq!(format_civil_date(1999, 12, 31), "Dec 31, 1999");
        // Out of range never panics.
        assert_eq!(format_civil_date(2026, 0, 1), " 1, 2026");
        assert_eq!(format_civil_date(2026, 13, 1), " 1, 2026");
    }

    #[test]
    fn local_time_agrees_with_its_offset() {
        // Whatever the machine's zone: the local date shown for an instant is
        // the civil day of instant + offset, and the offset is within a day.
        let t = 1_792_152_000; // 2026-10-16T12:00:00Z
        let off = local_offset(t);
        assert!(off.abs() <= 14 * 3600, "offset {off}");
        let (y, m, d) = civil_from_days((t as i64 + off).div_euclid(86_400));
        let shown = format_date(t);
        if !shown.is_empty() {
            assert_eq!(shown, format_civil_date(y, m, d));
        }
        assert_eq!(format_date(0), "");
        assert!(!now_string(true).is_empty());
    }

    #[test]
    fn civil_round_trips() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        assert_eq!(days_from_civil(2000, 3, 1), 11_017);
        for z in [-1, 0, 59, 365, 11_016, 11_017, 20_000, 20_742] {
            let (y, m, d) = civil_from_days(z);
            assert_eq!(days_from_civil(y, m, d), z);
        }
        assert_eq!(civil_from_days(days_from_civil(2024, 2, 29)), (2024, 2, 29));
    }

    #[test]
    fn day_keys_round_trip() {
        let z = days_from_civil(2026, 10, 16);
        assert_eq!(day_key(z), "2026-10-16");
        assert_eq!(parse_day_key("2026-10-16"), Some(z));
        assert_eq!(parse_day_key("2026-13-01"), None);
        assert_eq!(parse_day_key("nonsense"), None);
    }

    #[test]
    fn weekday_counts_from_monday() {
        assert_eq!(weekday_mon0(days_from_civil(1970, 1, 1)), 3); // Thursday
        assert_eq!(weekday_mon0(days_from_civil(2026, 10, 12)), 0); // Monday
        assert_eq!(weekday_mon0(days_from_civil(2026, 10, 18)), 6); // Sunday
    }
}
