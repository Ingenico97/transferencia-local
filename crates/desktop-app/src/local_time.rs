//! Unix timestamps shown in the time zone configured on this PC.

/// Calendar fields of a moment. `is_utc` is set only if the local conversion was not possible.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CivilTime {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
    pub is_utc: bool,
}

/// Howard Hinnant's civil-from-days algorithm.
fn utc_from_unix_ms(unix_ms: u64) -> CivilTime {
    let total_secs = unix_ms / 1_000;
    let secs_of_day = (total_secs % 86_400) as u32;
    let z = (total_secs / 86_400) as i64 + 719_468;
    let era = z / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    CivilTime {
        year: yoe + era * 400 + i64::from(month <= 2),
        month: month as u32,
        day: (doy - (153 * mp + 2) / 5 + 1) as u32,
        hour: secs_of_day / 3_600,
        minute: (secs_of_day % 3_600) / 60,
        second: secs_of_day % 60,
        is_utc: true,
    }
}

#[cfg(windows)]
fn to_local(utc: CivilTime) -> Option<CivilTime> {
    #[repr(C)]
    #[derive(Default)]
    struct SystemTime {
        year: u16,
        month: u16,
        day_of_week: u16,
        day: u16,
        hour: u16,
        minute: u16,
        second: u16,
        milliseconds: u16,
    }

    #[link(name = "kernel32")]
    extern "system" {
        fn SystemTimeToTzSpecificLocalTime(
            time_zone: *const std::ffi::c_void,
            universal: *const SystemTime,
            local: *mut SystemTime,
        ) -> i32;
    }

    let universal = SystemTime {
        year: u16::try_from(utc.year).ok()?,
        month: utc.month as u16,
        day: utc.day as u16,
        hour: utc.hour as u16,
        minute: utc.minute as u16,
        second: utc.second as u16,
        ..Default::default()
    };
    let mut local = SystemTime::default();
    // SAFETY: both pointers reference valid SYSTEMTIME-compatible structs for the whole call, and
    // a null time zone selects the one configured in Windows.
    let ok = unsafe { SystemTimeToTzSpecificLocalTime(std::ptr::null(), &universal, &mut local) };
    (ok != 0).then(|| CivilTime {
        year: i64::from(local.year),
        month: u32::from(local.month),
        day: u32::from(local.day),
        hour: u32::from(local.hour),
        minute: u32::from(local.minute),
        second: u32::from(local.second),
        is_utc: false,
    })
}

#[cfg(not(windows))]
fn to_local(_utc: CivilTime) -> Option<CivilTime> {
    None
}

pub fn local_time(unix_ms: u64) -> CivilTime {
    let utc = utc_from_unix_ms(unix_ms);
    to_local(utc).unwrap_or(utc)
}

const WEEKDAYS: [&str; 7] = [
    "lunes", "martes", "miércoles", "jueves", "viernes", "sábado", "domingo",
];
const MONTHS: [&str; 12] = [
    "enero",
    "febrero",
    "marzo",
    "abril",
    "mayo",
    "junio",
    "julio",
    "agosto",
    "septiembre",
    "octubre",
    "noviembre",
    "diciembre",
];

impl CivilTime {
    /// Days since 1970-01-01 (inverse of the algorithm above).
    pub fn day_number(&self) -> i64 {
        let y = if self.month <= 2 { self.year - 1 } else { self.year };
        let era = y.div_euclid(400);
        let yoe = y - era * 400;
        let mp = (i64::from(self.month) + 9) % 12;
        let doy = (153 * mp + 2) / 5 + i64::from(self.day) - 1;
        era * 146_097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719_468
    }
}

/// `HH:MM` in local time.
pub fn format_time(unix_ms: u64) -> String {
    let t = local_time(unix_ms);
    let suffix = if t.is_utc { " UTC" } else { "" };
    format!("{:02}:{:02}{suffix}", t.hour, t.minute)
}

/// Header of a day in the chat: "Hoy", "Ayer" or "Lunes 21 de diciembre" (plus the year if it
/// is another one).
pub fn format_day(t: &CivilTime, today: &CivilTime) -> String {
    match today.day_number() - t.day_number() {
        0 => return "Hoy".into(),
        1 => return "Ayer".into(),
        _ => {}
    }
    // 1970-01-01 was a Thursday.
    let weekday = WEEKDAYS[(t.day_number() + 3).rem_euclid(7) as usize];
    let month = MONTHS[(t.month.clamp(1, 12) - 1) as usize];
    let mut out = format!("{weekday} {} de {month}", t.day);
    if t.year != today.year {
        out.push_str(&format!(" de {}", t.year));
    }
    out[..1].make_ascii_uppercase();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utc_conversion_matches_known_dates() {
        let t = utc_from_unix_ms(1_709_210_096_000); // 2024-02-29T12:34:56Z
        assert_eq!((t.year, t.month, t.day), (2024, 2, 29));
        assert_eq!((t.hour, t.minute, t.second), (12, 34, 56));
        let epoch = utc_from_unix_ms(0);
        assert_eq!((epoch.year, epoch.month, epoch.day), (1970, 1, 1));
    }

    #[test]
    #[cfg(windows)]
    fn local_time_is_within_a_valid_offset_of_utc() {
        let ms = 1_709_210_096_000;
        let (utc, local) = (utc_from_unix_ms(ms), local_time(ms));
        assert!(!local.is_utc);
        let minutes = |t: CivilTime| {
            i64::from(t.day) * 1_440 + i64::from(t.hour) * 60 + i64::from(t.minute)
        };
        // Feb 29 -> Mar 1 only happens east of UTC+11.
        if local.month == utc.month {
            assert!((minutes(local) - minutes(utc)).abs() <= 14 * 60);
        }
    }

    #[test]
    fn absurd_dates_do_not_panic() {
        assert!(!format_time(u64::MAX).is_empty());
    }

    #[test]
    fn day_headers() {
        let day = |ms: u64| utc_from_unix_ms(ms);
        const DAY: u64 = 86_400_000;
        let today = day(1_798_002_000_000); // 2026-12-23
        assert_eq!((today.year, today.month, today.day), (2026, 12, 23));
        assert_eq!(today.day_number(), (1_798_002_000_000 / DAY) as i64);
        assert_eq!(format_day(&today, &today), "Hoy");
        assert_eq!(format_day(&day(1_798_002_000_000 - DAY), &today), "Ayer");
        assert_eq!(
            format_day(&day(1_798_002_000_000 - 2 * DAY), &today),
            "Lunes 21 de diciembre"
        );
        assert_eq!(
            format_day(&day(1_709_210_096_000), &today),
            "Jueves 29 de febrero de 2024"
        );
    }
}
