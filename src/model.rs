//! 各家快照，以及看板要显示的样子。
use crate::{clock, codex};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const STALE_AFTER: i64 = 3600;

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Window {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group: Option<String>,
    pub used_percent: f64,
    pub resets_at: Option<String>,
    pub observed_at: String,
}

#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    #[serde(default)]
    pub account: Option<String>,
    pub observed_at: String,
    pub windows: Vec<Window>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum State {
    Fresh,
    /// 记录较旧，期间可能在别处用过
    Stale,
    /// 已过重置时间，推算为恢复
    Reset,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Limit {
    pub left: f64,
    pub recorded_left: f64,
    pub resets_at: Option<i64>,
    pub observed_at: i64,
    pub state: State,
    /// 这个周期还剩几成时间
    pub time_left: Option<f64>,
}

impl Limit {
    fn new(w: &Window, now: i64) -> Option<Limit> {
        let observed_at = clock::parse(&w.observed_at)?;
        let resets_at = w.resets_at.as_deref().and_then(clock::parse);
        let recorded_left = (100.0 - w.used_percent).clamp(0.0, 100.0);
        if resets_at.is_some_and(|t| t <= now) {
            return Some(Limit { left: 100.0, recorded_left, resets_at: None, observed_at, state: State::Reset, time_left: None });
        }
        let period = if w.id == "weekly" { 7 * 86400 } else { 5 * 3600 };
        Some(Limit {
            left: recorded_left,
            recorded_left,
            resets_at,
            observed_at,
            state: if now - observed_at > STALE_AFTER { State::Stale } else { State::Fresh },
            time_left: resets_at.map(|t| ((t - now) as f64 / period as f64).clamp(0.0, 1.0)),
        })
    }

    /// 剩余额度明显少于剩余时间
    pub fn is_ahead(&self) -> bool {
        self.time_left.is_some_and(|t| self.left / 100.0 < t - 0.1)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Provider {
    Gpt,
    Claude,
    Google1,
    Google2,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Row {
    pub provider: Provider,
    pub title: String,
    pub detail: String,
    /// 5 小时、每周
    pub limits: [Option<Limit>; 2],
    pub hint: &'static str,
}

fn group_name(raw: &str) -> &str {
    match raw {
        "Gemini Models" => "Gemini",
        "Claude and GPT models" => "Claude / GPT",
        other => other,
    }
}

fn read(path: PathBuf) -> Result<Option<Snapshot>, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => serde_json::from_str(&text).map(Some).map_err(|_| "记录文件读不懂".into()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.to_string()),
    }
}

fn rows(provider: Provider, title: &str, hint: &'static str, snapshot: Result<Option<Snapshot>, String>, now: i64) -> Vec<Row> {
    let blank = |detail: String| Row { provider, title: title.into(), detail, limits: [None, None], hint };
    let snapshot = match snapshot {
        Ok(Some(s)) if !s.windows.is_empty() => s,
        Ok(_) => return vec![blank(String::new())],
        Err(message) => return vec![blank(message)],
    };
    let mut groups: Vec<Option<String>> = Vec::new();
    for w in &snapshot.windows {
        if !groups.contains(&w.group) {
            groups.push(w.group.clone());
        }
    }
    groups
        .iter()
        .map(|group| {
            let pick = |id: &str| snapshot.windows.iter().find(|w| w.id == id && w.group == *group).and_then(|w| Limit::new(w, now));
            let detail = match group {
                Some(name) => group_name(name).to_string(),
                None => snapshot.account.clone().unwrap_or_default(),
            };
            let title = match (&snapshot.account, group) {
                (Some(account), Some(_)) => account.split('@').next().unwrap_or(title).to_string(),
                _ => title.to_string(),
            };
            Row { provider, title, detail, limits: [pick("five_hour"), pick("weekly")], hint }
        })
        .collect()
}

pub fn load(data: &Path, codex: &mut codex::Reader, now: i64) -> Vec<Row> {
    let mut out = rows(Provider::Gpt, "GPT", "用一次 Codex 就会出现", Ok(codex.latest()), now);
    out.extend(rows(Provider::Claude, "Claude", "在 Code 里完成一轮对话后出现", read(data.join("claude.json")), now));
    out.extend(rows(Provider::Google1, "Google 1", "在 Antigravity 完成一次对话后出现", read(data.join("google-1.json")), now));
    out.extend(rows(Provider::Google2, "Google 2", "换这个账号在 Antigravity 对话一次后出现", read(data.join("google-2.json")), now));
    out
}

/// 剩得最少的一项：(行号, 0 为 5 小时 / 1 为每周, 剩余)
pub fn tightest(rows: &[Row]) -> Option<(usize, usize, f64)> {
    rows.iter()
        .enumerate()
        .flat_map(|(r, row)| row.limits.iter().enumerate().filter_map(move |(c, l)| l.as_ref().map(|l| (r, c, l.left))))
        .min_by(|a, b| a.2.total_cmp(&b.2))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn window(id: &str, group: Option<&str>, used: f64, resets: i64, observed: i64) -> Window {
        Window { id: id.into(), group: group.map(Into::into), used_percent: used, resets_at: Some(clock::format(resets)), observed_at: clock::format(observed) }
    }

    #[test]
    fn states_and_pace() {
        let now = 1_798_000_000;
        let limit = |used, resets, observed| Limit::new(&window("five_hour", None, used, now + resets, now + observed), now).unwrap();
        assert_eq!(limit(70.0, 3600, -300).state, State::Fresh);
        assert_eq!(limit(70.0, 3600, -7200).state, State::Stale);
        let reset = limit(70.0, -1, -20000);
        assert_eq!((reset.state, reset.left, reset.recorded_left), (State::Reset, 100.0, 30.0));
        assert!(limit(70.0, 4 * 3600, 0).is_ahead());
        assert!(!limit(70.0, 3600, 0).is_ahead());
    }

    #[test]
    fn groups_become_rows_and_tightest_is_found() {
        let now = 1_798_000_000;
        let snapshot = Snapshot {
            account: Some("someone@example.com".into()),
            observed_at: clock::format(now),
            windows: vec![
                window("weekly", Some("Gemini Models"), 10.0, now + 9000, now),
                window("five_hour", Some("Gemini Models"), 0.0, now + 9000, now),
                window("weekly", Some("Claude and GPT models"), 80.0, now + 9000, now),
            ],
        };
        let got = rows(Provider::Google1, "Google 1", "", Ok(Some(snapshot)), now);
        assert_eq!(got.iter().map(|r| (r.title.as_str(), r.detail.as_str())).collect::<Vec<_>>(), [("someone", "Gemini"), ("someone", "Claude / GPT")]);
        assert!(got[1].limits[0].is_none());
        assert_eq!(tightest(&got), Some((1, 1, 20.0)));
        assert_eq!(rows(Provider::Gpt, "GPT", "", Err("坏了".into()), now)[0].detail, "坏了");
    }
}
