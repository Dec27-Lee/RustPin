//! 自动更新的墙上时钟调度、退避与版本忽略判定。

use std::time::{SystemTime, UNIX_EPOCH};

pub const HOUR: u64 = 60 * 60;

pub fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

pub fn interval_seconds(interval: &str) -> Option<u64> {
    match interval {
        "daily" => Some(24 * HOUR),
        "weekly" => Some(7 * 24 * HOUR),
        _ => None,
    }
}

/// 为同一检查周期产生稳定的 0–60 分钟抖动，重启不会反复改变到期时间。
pub fn jitter_seconds(last_check: u64) -> u64 {
    let mut value = last_check ^ 0x9E37_79B9_7F4A_7C15;
    value ^= value >> 30;
    value = value.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    value ^= value >> 27;
    value = value.wrapping_mul(0x94D0_49BB_1331_11EB);
    value ^= value >> 31;
    value % (60 * 60 + 1)
}

pub fn is_due(now: u64, last_check: u64, retry_at: u64, interval: &str) -> bool {
    if interval == "manual" {
        return false;
    }
    if retry_at > 0 {
        return now >= retry_at;
    }
    if last_check == 0 {
        return true;
    }
    interval_seconds(interval).is_some_and(|period| {
        now.saturating_sub(last_check) >= period.saturating_add(jitter_seconds(last_check))
    })
}

/// 退避顺序为 1 小时、4 小时，后续失败则返回正常检查周期。
pub fn retry_delay(failures: u8, interval: &str, last_check: u64) -> u64 {
    match failures {
        0 | 1 => HOUR,
        2 => 4 * HOUR,
        _ => interval_seconds(interval).unwrap_or(24 * HOUR) + jitter_seconds(last_check),
    }
}

pub fn should_suppress_version(skipped: &str, latest: &str) -> bool {
    if skipped.is_empty() {
        return false;
    }
    match (
        crate::updater::parse_semver(skipped),
        crate::updater::parse_semver(latest),
    ) {
        (Some(old), Some(new)) => new <= old,
        _ => skipped == latest,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn due_check_uses_persisted_wall_clock_and_stable_jitter() {
        let last = 1_700_000_000;
        let due = 24 * HOUR + jitter_seconds(last);
        assert_eq!(jitter_seconds(last), jitter_seconds(last));
        assert!((0..=3600).contains(&jitter_seconds(last)));
        assert!(!is_due(last + due - 1, last, 0, "daily"));
        assert!(is_due(last + due, last, 0, "daily"));
        assert!(!is_due(last + 8 * 24 * HOUR, last, 0, "manual"));
        assert!(is_due(50, 0, 0, "daily"));
        assert!(!is_due(99, last, 100, "daily"));
        assert!(is_due(100, last, 100, "daily"));
    }

    #[test]
    fn retries_back_off_without_exceeding_four_hours_until_normal_cycle() {
        assert_eq!(retry_delay(1, "daily", 10), HOUR);
        assert_eq!(retry_delay(2, "weekly", 10), 4 * HOUR);
        assert_eq!(retry_delay(3, "daily", 10), 24 * HOUR + jitter_seconds(10));
    }

    #[test]
    fn skipping_a_version_does_not_hide_a_newer_release() {
        assert!(should_suppress_version("v1.2.3", "1.2.3"));
        assert!(should_suppress_version("1.2.3", "1.2.2"));
        assert!(!should_suppress_version("v1.2.3", "v1.2.4"));
        assert!(!should_suppress_version("", "v1.2.3"));
    }
}
