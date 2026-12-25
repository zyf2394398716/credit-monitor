//! 时间只用 Unix 秒；和 ISO 8601（UTC）互转，显示时换成本地时间。
use std::time::{SystemTime, UNIX_EPOCH};
use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};

pub fn now() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    era * 146097 + yoe * 365 + yoe / 4 - yoe / 100 + doy - 719468
}

/// 只认各家实际在用的写法：`2026-12-25T10:20:00Z`，秒后可带小数。
pub fn parse(text: &str) -> Option<i64> {
    let body = text.strip_suffix('Z')?;
    let (date, time) = body.split_once('T')?;
    let mut d = date.split('-').map(|p| p.parse::<i64>().ok());
    let mut t = time.split('.').next()?.split(':').map(|p| p.parse::<i64>().ok());
    let days = days_from_civil(d.next()??, d.next()??, d.next()??);
    Some(days * 86400 + t.next()?? * 3600 + t.next()?? * 60 + t.next()??)
}

pub fn format(secs: i64) -> String {
    let t = utc(secs);
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}Z", t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond)
}

fn utc(secs: i64) -> SYSTEMTIME {
    let ticks = ((secs + 11_644_473_600) * 10_000_000) as u64;
    let file = FILETIME { dwLowDateTime: ticks as u32, dwHighDateTime: (ticks >> 32) as u32 };
    let mut out = SYSTEMTIME::default();
    let _ = unsafe { FileTimeToSystemTime(&file, &mut out) };
    out
}

fn local(secs: i64) -> SYSTEMTIME {
    let mut out = SYSTEMTIME::default();
    let _ = unsafe { SystemTimeToTzSpecificLocalTime(None, &utc(secs), &mut out) };
    out
}

/// “今天 18:20”“周一 06:00”，一周以外写日期。
pub fn moment(secs: i64, now: i64) -> String {
    let (t, n) = (local(secs), local(now));
    let day = |s: &SYSTEMTIME| days_from_civil(s.wYear as i64, s.wMonth as i64, s.wDay as i64);
    let label = match day(&t) - day(&n) {
        0 => "今天".to_string(),
        1 => "明天".to_string(),
        -1 => "昨天".to_string(),
        2..=6 => format!("周{}", ["日", "一", "二", "三", "四", "五", "六"][t.wDayOfWeek as usize]),
        _ => format!("{}月{}日", t.wMonth, t.wDay),
    };
    format!("{label} {:02}:{:02}", t.wHour, t.wMinute)
}

pub fn span(secs: i64) -> String {
    let minutes = (secs / 60).max(1);
    let (days, hours, rest) = (minutes / 1440, minutes / 60 % 24, minutes % 60);
    match (days, hours, rest) {
        (0, 0, m) => format!("{m} 分钟"),
        (0, h, 0) => format!("{h} 小时"),
        (0, h, m) => format!("{h} 小时 {m} 分"),
        (d, 0, _) => format!("{d} 天"),
        (d, h, _) => format!("{d} 天 {h} 小时"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_span() {
        assert_eq!(parse("1970-01-02T00:00:01Z"), Some(86401));
        assert_eq!(parse("2026-12-25T10:20:00.123Z").map(format).as_deref(), Some("2026-12-25T10:20:00Z"));
        assert_eq!(parse("2024-02-29T00:00:00Z").map(format).as_deref(), Some("2024-02-29T00:00:00Z"));
        assert_eq!(parse("坏数据"), None);
        assert_eq!(span(30), "1 分钟");
        assert_eq!(span(4 * 3600 + 31 * 60), "4 小时 31 分");
        assert_eq!(span(3 * 86400 + 7 * 3600), "3 天 7 小时");
    }
}
