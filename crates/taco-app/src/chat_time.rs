//! Local date/time formatting and injectable wall-clock for agent chat message timestamps.
//!
//! Uses OS local time conversion on desktop targets (`localtime_r` on 64-bit Unix, Win32
//! `SystemTimeToTzSpecificLocalTime` on Windows) without pulling in external date/time crates,
//! and supports an explicit fixed clock + UTC offset for deterministic tests and screenshots.

use std::sync::Arc;

/// Broken-down local civil date and time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LocalDateTime {
    pub year: i32,
    pub month: u8,
    pub day: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

impl LocalDateTime {
    /// Converts `unix_secs + offset_secs` into a civil date/time (Howard Hinnant's algorithm).
    pub fn from_unix_with_offset(unix_secs: u64, offset_secs: i32) -> Self {
        let shifted = unix_secs as i64 + i64::from(offset_secs);
        let days = shifted.div_euclid(86_400);
        let rem = shifted.rem_euclid(86_400) as u64;
        let z = days + 719_468;
        let era = z.div_euclid(146_097);
        let doe = z.rem_euclid(146_097);
        let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
        let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
        let mp = (5 * doy + 2) / 153;
        let day = (doy - (153 * mp + 2) / 5 + 1) as u8;
        let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u8;
        let year = (yoe + era * 400 + i64::from(month <= 2)) as i32;
        let hour = (rem / 3600) as u8;
        let minute = (rem % 3600 / 60) as u8;
        let second = (rem % 60) as u8;
        Self { year, month, day, hour, minute, second }
    }

    /// Converts `unix_secs` into the machine's local civil date/time (falling back to UTC where
    /// the platform does not expose a C/Win32 localtime API).
    pub fn from_unix_local(unix_secs: u64) -> Self {
        os_local_datetime(unix_secs).unwrap_or_else(|| Self::from_unix_with_offset(unix_secs, 0))
    }

    /// Short display label: `HH:MM` when on the same calendar day as `today`, otherwise
    /// `YYYY-MM-DD HH:MM`.
    pub fn format_short(&self, today: &Self) -> String {
        if self.year == today.year && self.month == today.month && self.day == today.day {
            format!("{:02}:{:02}", self.hour, self.minute)
        } else {
            format!("{:04}-{:02}-{:02} {:02}:{:02}", self.year, self.month, self.day, self.hour, self.minute)
        }
    }

    /// Full date and time for hover, focus, and accessibility labels (`YYYY-MM-DD HH:MM:SS`).
    pub fn format_full(&self) -> String {
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            self.year, self.month, self.day, self.hour, self.minute, self.second
        )
    }
}

#[cfg(all(unix, target_pointer_width = "64"))]
fn os_local_datetime(unix_secs: u64) -> Option<LocalDateTime> {
    use std::ffi::c_int;

    // POSIX.1 guarantees the first nine `c_int` fields in this exact order on Linux, macOS,
    // Android, and BSD; the trailing buffer covers `tm_gmtoff` and `tm_zone` on glibc/BSD/macOS.
    #[repr(C)]
    struct PosixTm {
        tm_sec: c_int,
        tm_min: c_int,
        tm_hour: c_int,
        tm_mday: c_int,
        tm_mon: c_int,
        tm_year: c_int,
        tm_wday: c_int,
        tm_yday: c_int,
        tm_isdst: c_int,
        _extra: [u64; 4],
    }

    unsafe extern "C" {
        fn localtime_r(timep: *const i64, result: *mut PosixTm) -> *mut PosixTm;
    }

    let t = i64::try_from(unix_secs).ok()?;
    let mut out = PosixTm {
        tm_sec: 0,
        tm_min: 0,
        tm_hour: 0,
        tm_mday: 0,
        tm_mon: 0,
        tm_year: 0,
        tm_wday: 0,
        tm_yday: 0,
        tm_isdst: 0,
        _extra: [0; 4],
    };
    // SAFETY: `t` and `out` are valid stack locals; `localtime_r` is thread-safe and writes only into `out`.
    let ptr = unsafe { localtime_r(&t, &mut out) };
    if ptr.is_null() {
        return None;
    }
    Some(LocalDateTime {
        year: out.tm_year + 1900,
        month: u8::try_from(out.tm_mon + 1).ok()?,
        day: u8::try_from(out.tm_mday).ok()?,
        hour: u8::try_from(out.tm_hour).ok()?,
        minute: u8::try_from(out.tm_min).ok()?,
        second: u8::try_from(out.tm_sec.clamp(0, 59)).ok()?,
    })
}

#[cfg(windows)]
fn os_local_datetime(unix_secs: u64) -> Option<LocalDateTime> {
    #[repr(C)]
    struct FileTime {
        low: u32,
        high: u32,
    }
    #[repr(C)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        millis: u16,
    }
    unsafe extern "system" {
        fn FileTimeToSystemTime(ft: *const FileTime, st: *mut SystemTime) -> i32;
        fn SystemTimeToTzSpecificLocalTime(
            tz: *const core::ffi::c_void,
            utc: *const SystemTime,
            local: *mut SystemTime,
        ) -> i32;
    }
    // 100-ns intervals between 1601-01-01 and 1970-01-01.
    const EPOCH_DIFF: u64 = 11_644_473_600;
    let ticks = unix_secs.checked_add(EPOCH_DIFF)?.checked_mul(10_000_000)?;
    let ft = FileTime { low: ticks as u32, high: (ticks >> 32) as u32 };
    let mut utc = SystemTime { year: 0, month: 0, day_of_week: 0, day: 0, hour: 0, minute: 0, second: 0, millis: 0 };
    let mut local = SystemTime { year: 0, month: 0, day_of_week: 0, day: 0, hour: 0, minute: 0, second: 0, millis: 0 };
    // SAFETY: `ft`, `utc`, and `local` are valid stack structs; null `tz` selects the current local timezone.
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc) == 0 {
            return None;
        }
        if SystemTimeToTzSpecificLocalTime(core::ptr::null(), &utc, &mut local) == 0 {
            return None;
        }
    }
    Some(LocalDateTime {
        year: i32::from(local.year),
        month: u8::try_from(local.month).ok()?,
        day: u8::try_from(local.day).ok()?,
        hour: u8::try_from(local.hour).ok()?,
        minute: u8::try_from(local.minute).ok()?,
        second: u8::try_from(local.second).ok()?,
    })
}

#[cfg(not(any(all(unix, target_pointer_width = "64"), windows)))]
fn os_local_datetime(_unix_secs: u64) -> Option<LocalDateTime> {
    None
}

/// Wall-clock source for stamping arriving messages and formatting local timestamps.
#[derive(Clone)]
pub struct ChatClock {
    now_fn: Arc<dyn Fn() -> u64 + Send + Sync>,
    tz_offset_secs: Option<i32>,
}

impl Default for ChatClock {
    fn default() -> Self {
        Self {
            now_fn: Arc::new(|| {
                web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
            }),
            tz_offset_secs: None,
        }
    }
}

impl ChatClock {
    pub fn fixed(now_fn: Arc<dyn Fn() -> u64 + Send + Sync>, tz_offset_secs: Option<i32>) -> Self {
        Self { now_fn, tz_offset_secs }
    }

    pub fn now_unix(&self) -> u64 {
        (self.now_fn)()
    }

    pub fn local(&self, unix_secs: u64) -> LocalDateTime {
        match self.tz_offset_secs {
            Some(offset) => LocalDateTime::from_unix_with_offset(unix_secs, offset),
            None => LocalDateTime::from_unix_local(unix_secs),
        }
    }

    /// Formats `(short_display, full_display)` for `unix_secs` relative to the clock's current day.
    pub fn format_pair(&self, unix_secs: u64) -> (String, String) {
        let today = self.local(self.now_unix());
        let dt = self.local(unix_secs);
        (dt.format_short(&today), dt.format_full())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_today_as_hh_mm_and_earlier_days_with_date() {
        // 2026-12-09 14:30:45 UTC -> +01:00 = 2026-12-09 15:30:45
        let now_utc = 1_796_826_645_u64;
        let clock = ChatClock::fixed(Arc::new(move || now_utc), Some(3600));
        let (short_now, full_now) = clock.format_pair(now_utc);
        assert_eq!(short_now, "15:30");
        assert_eq!(full_now, "2026-12-09 15:30:45");

        // Same day earlier: 2026-12-09 08:05:09 +01:00
        let earlier_today = now_utc - (7 * 3600 + 25 * 60 + 36);
        let (short_same, full_same) = clock.format_pair(earlier_today);
        assert_eq!(short_same, "08:05");
        assert_eq!(full_same, "2026-12-09 08:05:09");

        // Previous day: 2026-12-08 23:15:45 +01:00
        let yesterday = now_utc - (16 * 3600 + 15 * 60);
        let (short_prev, full_prev) = clock.format_pair(yesterday);
        assert_eq!(short_prev, "2026-12-08 23:15");
        assert_eq!(full_prev, "2026-12-08 23:15:45");
    }
}
