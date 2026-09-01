//! Formatting utilities - size, time, mode display

/// Format file size compactly (e.g., "1.2K", "3.4M", "5.6G")
pub(super) fn format_size(bytes: u64) -> String {
    const KB: u64 = 1024;
    const MB: u64 = KB * 1024;
    const GB: u64 = MB * 1024;

    if bytes >= GB {
        format!("{:.1}G", bytes as f64 / GB as f64)
    } else if bytes >= MB {
        format!("{:.1}M", bytes as f64 / MB as f64)
    } else if bytes >= KB {
        format!("{:.1}K", bytes as f64 / KB as f64)
    } else {
        format!("{}B", bytes)
    }
}

/// Local calendar time for a Unix timestamp: (year, month, day, hour, min).
/// Month and day are 1-based.
fn local_civil_time(timestamp: i64) -> Option<(i32, i32, i32, i32, i32)> {
    use std::mem::MaybeUninit;

    let mut tm = MaybeUninit::<libc::tm>::uninit();
    let time_t = timestamp as libc::time_t;

    #[cfg(unix)]
    // SAFETY: localtime_r is thread-safe and writes to our buffer
    let ok = !unsafe { libc::localtime_r(&time_t, tm.as_mut_ptr()) }.is_null();
    #[cfg(windows)]
    // SAFETY: localtime_s writes to our buffer and reports failure
    let ok = unsafe { libc::localtime_s(tm.as_mut_ptr(), &time_t) } == 0;

    if !ok {
        return None;
    }
    // SAFETY: the call above succeeded, so tm is initialized
    let tm = unsafe { tm.assume_init() };
    Some((
        tm.tm_year + 1900,
        tm.tm_mon + 1,
        tm.tm_mday,
        tm.tm_hour,
        tm.tm_min,
    ))
}

/// Convert a 24-hour value to 12-hour clock with am/pm suffix.
fn twelve_hour(hour: i32) -> (i32, &'static str) {
    match hour {
        0 => (12, "am"),
        1..=11 => (hour, "am"),
        12 => (12, "pm"),
        _ => (hour - 12, "pm"),
    }
}

/// Format time in local timezone
/// Today: "01:25 pm", Other days: "23-02-25" (YY-MM-DD)
pub(super) fn format_time(time: std::time::SystemTime) -> String {
    use std::time::UNIX_EPOCH;

    let duration = time.duration_since(UNIX_EPOCH).unwrap_or_default();
    let timestamp = duration.as_secs() as i64;

    let Some((year, month, day, hour, min)) = local_civil_time(timestamp) else {
        return "???".to_string();
    };

    let now_timestamp = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    let is_today = local_civil_time(now_timestamp)
        .map(|(now_year, now_month, now_day, _, _)| (now_year, now_month, now_day))
        == Some((year, month, day));

    if is_today {
        // Today - show time like "01:25 pm"
        let (hour12, ampm) = twelve_hour(hour);
        format!("{:02}:{:02} {}", hour12, min, ampm)
    } else {
        // Different day - show date like "23-02-25" (YY-MM-DD)
        format!("{:02}-{:02}-{:02}", year % 100, month, day)
    }
}

/// Format file mode/permissions as octal (e.g., "755", "644")
pub(super) fn format_mode(mode: u32) -> String {
    // On Unix, mode contains full permission bits
    // On Windows, we use a simplified mode
    #[cfg(unix)]
    {
        // Extract last 3 octal digits (user, group, other permissions)
        format!("{:03o}", mode & 0o777)
    }

    #[cfg(windows)]
    {
        // Simple display for Windows - just show if read-only
        if mode == 0o444 {
            "r--".to_string()
        } else {
            "rw-".to_string()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    #[test]
    fn format_size_picks_unit_by_magnitude() {
        assert_eq!(format_size(0), "0B");
        assert_eq!(format_size(1023), "1023B");
        assert_eq!(format_size(1024), "1.0K");
        assert_eq!(format_size(1536), "1.5K");
        assert_eq!(format_size(5 * 1024 * 1024), "5.0M");
        assert_eq!(format_size(3 * 1024 * 1024 * 1024), "3.0G");
    }

    #[test]
    fn twelve_hour_handles_midnight_noon_and_pm() {
        assert_eq!(twelve_hour(0), (12, "am"));
        assert_eq!(twelve_hour(1), (1, "am"));
        assert_eq!(twelve_hour(11), (11, "am"));
        assert_eq!(twelve_hour(12), (12, "pm"));
        assert_eq!(twelve_hour(13), (1, "pm"));
        assert_eq!(twelve_hour(23), (11, "pm"));
    }

    #[test]
    fn format_time_uses_clock_for_today_and_date_otherwise() {
        // The current instant is always "today": hh:mm am/pm.
        let today = format_time(SystemTime::now());
        assert!(
            today.ends_with(" am") || today.ends_with(" pm"),
            "today should format as a clock time, got '{}'",
            today
        );
        assert_eq!(today.as_bytes()[2], b':');

        // 48 hours ago is never "today": yy-mm-dd.
        let past = format_time(SystemTime::now() - Duration::from_secs(48 * 3600));
        assert_eq!(
            past.len(),
            8,
            "date form should be yy-mm-dd, got '{}'",
            past
        );
        assert_eq!(past.as_bytes()[2], b'-');
        assert_eq!(past.as_bytes()[5], b'-');
    }

    #[test]
    fn format_mode_octal_or_readonly_marker() {
        #[cfg(unix)]
        {
            assert_eq!(format_mode(0o100755), "755");
            assert_eq!(format_mode(0o644), "644");
        }
        #[cfg(windows)]
        {
            assert_eq!(format_mode(0o444), "r--");
            assert_eq!(format_mode(0o666), "rw-");
        }
    }
}
