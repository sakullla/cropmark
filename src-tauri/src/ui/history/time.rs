//! 历史时间的本地化显示。
//!
//! 历史索引只保存 Unix 毫秒。窗口需要「今天 13:05」「昨天 13:05」以及
//! 本地日历分组，而项目没有日期库：这里用公开的 civil-from-days 算法
//! 做 UTC → 年月日转换，Unix 平台再用 `localtime_r` 取本地时间（含夏令时）。
//! Windows 没有等价的目标平台依赖 feature，按当前本地时区偏移换算；历史
//! 记录通常只在最近几周内，跨夏令时的一小时偏差不影响按日分组。

use crate::i18n::{self, Language};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// 已展开的本地日历时间。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Civil {
    pub year: i64,
    pub month: u32,
    pub day: u32,
    pub hour: u32,
    pub minute: u32,
    pub second: u32,
}

/// 时间标签与完整日期（悬停提示）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct TimeLabel {
    pub label: String,
    pub title: String,
}

/// Unix 毫秒 → 当前本地时间。
pub(crate) fn local_from_millis(millis: u64) -> Civil {
    let millis = i64::try_from(millis).unwrap_or(i64::MAX);
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        if let Some(civil) = localtime_civil(millis) {
            return civil;
        }
    }
    civil_from_seconds(millis.div_euclid(1000) + local_offset_seconds())
}

#[cfg(not(windows))]
fn local_offset_seconds() -> i64 {
    0
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn localtime_civil(millis: i64) -> Option<Civil> {
    let seconds = millis.div_euclid(1000);
    let time: libc::time_t = seconds.try_into().ok()?;
    // SAFETY: `tm` 全零是合法初值，`localtime_r` 写入调用方提供的结构体，
    // 失败时返回空指针；这里不保留任何指向线程局部状态的引用。
    let local = unsafe {
        let mut broken: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&time, &mut broken).is_null() {
            return None;
        }
        broken
    };
    Some(Civil {
        year: i64::from(local.tm_year) + 1900,
        month: (local.tm_mon + 1).clamp(1, 12) as u32,
        day: local.tm_mday.clamp(1, 31) as u32,
        hour: local.tm_hour.clamp(0, 23) as u32,
        minute: local.tm_min.clamp(0, 59) as u32,
        second: local.tm_sec.clamp(0, 60) as u32,
    })
}

#[cfg(windows)]
fn local_offset_seconds() -> i64 {
    use std::sync::OnceLock;
    static OFFSET: OnceLock<i64> = OnceLock::new();
    *OFFSET.get_or_init(|| {
        use windows::Win32::System::SystemInformation::GetLocalTime;
        let local = unsafe { GetLocalTime() };
        let local_seconds = days_from_civil(
            i64::from(local.wYear),
            u32::from(local.wMonth),
            u32::from(local.wDay),
        ) * 86_400
            + i64::from(local.wHour) * 3_600
            + i64::from(local.wMinute) * 60
            + i64::from(local.wSecond);
        let utc_seconds = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|elapsed| elapsed.as_secs() as i64)
            .unwrap_or(0);
        local_seconds - utc_seconds
    })
}

fn civil_from_seconds(seconds: i64) -> Civil {
    let days = seconds.div_euclid(86_400);
    let rest = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    Civil {
        year,
        month,
        day,
        hour: (rest / 3_600) as u32,
        minute: ((rest % 3_600) / 60) as u32,
        second: (rest % 60) as u32,
    }
}

/// Howard Hinnant 的 civil-from-days：days 为 1970-01-01 起的整数天。
fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let year = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = year + i64::from(month <= 2);
    (year, month as u32, day as u32)
}

pub(crate) fn days_from_civil(year: i64, month: u32, day: u32) -> i64 {
    let year = year - i64::from(month <= 2);
    let era = if year >= 0 { year } else { year - 399 } / 400;
    let yoe = year - era * 400;
    let month = i64::from(month);
    let doy = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

/// 本地日历日序号，用于「今天/昨天/本周」分组。
pub(crate) fn local_day(civil: &Civil) -> i64 {
    days_from_civil(civil.year, civil.month, civil.day)
}

/// 以 `now` 的本地时间格式化为历史行标签。
pub(crate) fn format_millis(created_at: u64, now: u64, language: Language) -> TimeLabel {
    format_civil(
        &local_from_millis(created_at),
        &local_from_millis(now),
        language,
    )
}

pub(crate) fn format_civil(created: &Civil, now: &Civil, language: Language) -> TimeLabel {
    let clock = clock_text(created, language);
    let created_day = local_day(created);
    let now_day = local_day(now);
    let label = if created_day == now_day {
        text(language, "history.today", &[("time", &clock)])
    } else if created_day + 1 == now_day {
        text(language, "history.yesterday", &[("time", &clock)])
    } else {
        let same_year = created.year == now.year;
        date_text(created, language, !same_year, true)
    };
    TimeLabel {
        label,
        title: date_text(created, language, true, false),
    }
}

/// 指定语言的历史文案。生产路径使用当前语言；单测需要显式语言时走
/// catalog 的静态查表，避免并行测试互相改全局语言。
fn text(language: Language, key: &str, params: &[(&str, &str)]) -> String {
    #[cfg(test)]
    {
        i18n::catalog::substitute(&i18n::tr(language, key), params)
    }
    #[cfg(not(test))]
    {
        let _ = language;
        i18n::tp(key, params)
    }
}

fn clock_text(civil: &Civil, language: Language) -> String {
    match language {
        Language::ZhCn => format!("{:02}:{:02}", civil.hour, civil.minute),
        Language::En => {
            let (hour, suffix) = hour12(civil.hour);
            format!("{hour}:{:02} {suffix}", civil.minute)
        }
    }
}

fn hour12(hour: u32) -> (u32, &'static str) {
    let suffix = if hour < 12 { "AM" } else { "PM" };
    let hour = hour % 12;
    (if hour == 0 { 12 } else { hour }, suffix)
}

fn date_text(civil: &Civil, language: Language, with_year: bool, with_clock: bool) -> String {
    match language {
        Language::ZhCn => {
            let date = if with_year {
                format!("{:04}/{:02}/{:02}", civil.year, civil.month, civil.day)
            } else {
                format!("{:02}/{:02}", civil.month, civil.day)
            };
            if with_clock {
                format!("{date} {}", clock_text(civil, language))
            } else {
                date
            }
        }
        Language::En => {
            let date = if with_year {
                format!("{:02}/{:02}/{:04}", civil.month, civil.day, civil.year)
            } else {
                format!("{:02}/{:02}", civil.month, civil.day)
            };
            if with_clock {
                format!("{date}, {}", clock_text(civil, language))
            } else {
                date
            }
        }
    }
}

/// 列表分组键；收藏开启时单独置顶。
pub(crate) fn group_key(
    created_at: u64,
    now: u64,
    favorite: bool,
    tools_enabled: bool,
) -> &'static str {
    if tools_enabled && favorite {
        return "history.group.favorites";
    }
    let created = local_from_millis(created_at);
    let now = local_from_millis(now);
    let age = local_day(&now) - local_day(&created);
    if age <= 0 {
        "history.group.today"
    } else if age == 1 {
        "history.group.yesterday"
    } else if age < 7 {
        "history.group.week"
    } else if age <= 30 {
        "history.group.month"
    } else {
        "history.group.earlier"
    }
}

/// 时间范围筛选：今天按本地日历日，7/30 天按滚动窗口（含当前时刻）。
pub(crate) fn within_range(created_at: u64, range: super::TimeRange, now: u64) -> bool {
    if range == super::TimeRange::All {
        return true;
    }
    let created = local_from_millis(created_at);
    let now_local = local_from_millis(now);
    if range == super::TimeRange::Today {
        return local_day(&created) == local_day(&now_local);
    }
    let days = if range == super::TimeRange::SevenDays {
        7
    } else {
        30
    };
    let created = i64::try_from(created_at).unwrap_or(i64::MAX);
    let now = i64::try_from(now).unwrap_or(i64::MAX);
    created >= now - days * DAY_MS
}

#[cfg(test)]
mod tests {
    use super::*;

    fn civil(year: i64, month: u32, day: u32, hour: u32, minute: u32) -> Civil {
        Civil {
            year,
            month,
            day,
            hour,
            minute,
            second: 0,
        }
    }

    #[test]
    fn civil_conversion_roundtrips_known_dates() {
        let epoch = civil_from_seconds(0);
        assert_eq!(
            epoch,
            civil(1970, 1, 1, 0, 0),
            "unix epoch must map to 1970-01-01"
        );
        let leap = civil_from_seconds(1_709_164_800); // 2024-02-29T00:00:00Z
        assert_eq!(leap, civil(2024, 2, 29, 0, 0));
        for item in [epoch, leap, civil(2026, 12, 10, 13, 5)] {
            let days = days_from_civil(item.year, item.month, item.day);
            assert_eq!(civil_from_days(days), (item.year, item.month, item.day));
        }
    }

    #[test]
    fn today_and_yesterday_use_localized_clock() {
        let now = civil(2026, 12, 10, 13, 5);
        let today = format_civil(&civil(2026, 12, 10, 9, 7), &now, Language::ZhCn);
        assert_eq!(today.label, "今天 09:07");
        assert_eq!(today.title, "2026/12/10");

        let yesterday = format_civil(&civil(2026, 12, 9, 21, 45), &now, Language::En);
        assert_eq!(yesterday.label, "Yesterday 9:45 PM");

        let older = format_civil(&civil(2026, 12, 1, 8, 0), &now, Language::En);
        assert_eq!(older.label, "12/01, 8:00 AM");
        assert_eq!(older.title, "12/01/2026");
    }

    #[test]
    fn other_years_keep_the_year_in_the_label() {
        let now = civil(2026, 1, 2, 0, 0);
        let old = format_civil(&civil(2025, 12, 31, 23, 59), &now, Language::ZhCn);
        assert_eq!(old.label, "2025/12/31 23:59");
        let old_en = format_civil(&civil(2025, 12, 31, 13, 0), &now, Language::En);
        assert_eq!(old_en.label, "12/31/2025, 1:00 PM");
    }

    #[test]
    fn groups_follow_local_calendar_days() {
        let now = 1_800_000_000_000;
        let day = 86_400_000;
        assert_eq!(group_key(now, now, false, true), "history.group.today");
        assert_eq!(
            group_key(now - day, now, false, true),
            "history.group.yesterday"
        );
        assert_eq!(
            group_key(now - 3 * day, now, false, true),
            "history.group.week"
        );
        assert_eq!(
            group_key(now - 10 * day, now, false, true),
            "history.group.month"
        );
        assert_eq!(
            group_key(now - 40 * day, now, false, true),
            "history.group.earlier"
        );
        assert_eq!(
            group_key(now - 40 * day, now, true, true),
            "history.group.favorites"
        );
        assert_eq!(
            group_key(now - 40 * day, now, true, false),
            "history.group.earlier"
        );
    }
}
