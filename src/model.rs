//! 各家快照，以及看板要显示的样子。
use crate::{clock, codex};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

const STALE_AFTER: i64 = 3600;
/// 这么久没用过的账号不再显示，除非它是这家唯一的账号
const FORGET_AFTER: i64 = 30 * 86400;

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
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

/// 顺序就是看板上的先后
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    Claude,
    Gpt,
    Google,
}

pub const PROVIDERS: [Provider; 3] = [Provider::Claude, Provider::Gpt, Provider::Google];

impl Provider {
    fn key(self) -> &'static str {
        ["claude", "gpt", "google"][self as usize]
    }

    pub fn name(self) -> &'static str {
        ["Claude", "OpenAI", "Google"][self as usize]
    }

    /// 额度是在哪个工具里记到的
    pub fn tool(self) -> &'static str {
        ["Claude Code", "Codex", "Antigravity"][self as usize]
    }

    fn hint(self) -> &'static str {
        ["在 Code 里完成一轮对话后出现", "用一次 Codex 就会出现", "在 Antigravity 完成一次对话后出现"][self as usize]
    }
}

/// 账号的显示名，保存在 data/names.json，顺序就是显示顺序，可以手动改名和调序。
#[derive(Serialize, Deserialize, Clone, PartialEq, Debug)]
struct Name {
    id: String,
    name: String,
}

#[derive(Clone, PartialEq, Debug)]
pub struct Row {
    pub provider: Provider,
    /// 账号
    pub title: String,
    pub detail: String,
    /// 同一账号里分开计算的模型组，只有 Google 有
    pub group: String,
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

type Record = Result<Snapshot, String>;

/// 读出某一家的所有账号记录：`claude-*.json`、`google-1.json` 等。
fn read_all(data: &Path, provider: Provider) -> Vec<Record> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(data)
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().is_some_and(|e| e == "json"))
        .filter(|path| path.file_stem().and_then(|s| s.to_str()).is_some_and(|s| s.split('-').next() == Some(provider.key())))
        .collect();
    files.sort();
    let read = |path: &PathBuf| -> Record {
        let text = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
        serde_json::from_str(&text).map_err(|_| "记录文件读不懂".into())
    };
    files.iter().map(read).collect()
}

/// 去掉认不出账号的旧记录和很久没用的账号，但每家至少留一条。
fn relevant(mut all: Vec<Snapshot>, now: i64) -> Vec<Snapshot> {
    all.retain(|s| !s.windows.is_empty());
    if all.iter().any(|s| s.account.is_some()) {
        all.retain(|s| s.account.is_some());
    }
    let seen = |s: &Snapshot| clock::parse(&s.observed_at).unwrap_or(0);
    let newest = all.iter().map(seen).max().unwrap_or(0);
    all.retain(|s| seen(s) == newest || now - seen(s) < FORGET_AFTER);
    all
}

/// 找到账号在名单里的位置；第一次见到就排到最后，并起一个不重复的名字。
fn place_in(names: &mut Vec<Name>, provider: Provider, account: &str, plan: Option<&str>) -> usize {
    let id = format!("{}:{account}", provider.key());
    let at = names.iter().position(|n| n.id == id);
    // GPT 账号可能先被主动读到，那时还没有用户编号；有了以后沿用原来的名字
    let bare = id.split('/').next().and_then(|bare| names.iter().position(|n| n.id == bare));
    let at = at.or(bare);
    if let Some(at) = at {
        names[at].id = id.clone();
    }
    // 0.3 版自动起的“GPT 2”“Claude”和列名重复，换成新的默认名
    let is_old = |name: &str| ["GPT", "Claude"].iter().any(|old| name.strip_prefix(old).is_some_and(|n| n.trim_start().chars().all(|c| c.is_ascii_digit())));
    if let Some(at) = at.filter(|&at| !is_old(&names[at].name)) {
        return at;
    }
    let base = match (account.split_once('@'), plan) {
        (Some((local, _)), _) => local.to_string(),
        (None, Some(plan)) => capitalized(plan),
        (None, None) => "账号".into(),
    };
    let is_free = |name: &str| names.iter().all(|n| n.name != name || n.id.split(':').next() != Some(provider.key()));
    let name = std::iter::once(base.clone()).chain((2..).map(|n| format!("{base} {n}"))).find(|name| is_free(name)).unwrap_or_default();
    match at {
        Some(at) => {
            names[at].name = name;
            at
        }
        None => {
            names.push(Name { id, name });
            names.len() - 1
        }
    }
}

fn capitalized(text: &str) -> String {
    let mut chars = text.chars();
    chars.next().map(|c| c.to_uppercase().chain(chars).collect()).unwrap_or_default()
}

fn rows(provider: Provider, title: &str, snapshot: &Snapshot, now: i64) -> Vec<Row> {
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
            let detail = match (&snapshot.plan, &snapshot.account) {
                (Some(plan), _) => capitalized(plan),
                (None, Some(account)) => account.split('@').next().unwrap_or_default().to_string(),
                _ => String::new(),
            };
            Row {
                provider,
                title: title.into(),
                // 没改过名时两者相同，不必写两遍
                detail: if detail == title { String::new() } else { detail },
                group: group.as_deref().map(group_name).unwrap_or_default().into(),
                limits: [pick("five_hour"), pick("weekly")],
                hint: "",
            }
        })
        .collect()
}

pub fn load(data: &Path, codex: &mut codex::Reader, now: i64) -> Vec<Row> {
    let file = data.join("names.json");
    let saved = std::fs::read_to_string(&file).ok();
    let known: Option<Vec<Name>> = saved.as_ref().and_then(|text| serde_json::from_str(text).ok());
    // 正在手动编辑、暂时读不懂时，不要覆盖它
    let is_writable = saved.is_none() || known.is_some();
    let known = known.unwrap_or_default();
    let mut names = known.clone();
    let mut out = Vec::new();
    for provider in PROVIDERS {
        let records = match provider {
            Provider::Gpt => codex::merge(codex.latest(), read_all(data, provider).into_iter().flatten().collect()).into_iter().map(Ok).collect(),
            _ => read_all(data, provider),
        };
        let broken: Vec<String> = records.iter().filter_map(|r| r.as_ref().err().cloned()).collect();
        let mut accounts: Vec<(usize, Snapshot)> = relevant(records.into_iter().flatten().collect(), now)
            .into_iter()
            .map(|s| (s.account.as_deref().map_or(usize::MAX, |a| place_in(&mut names, provider, a, s.plan.as_deref())), s))
            .collect();
        accounts.sort_by_key(|(at, _)| *at);
        let is_empty = accounts.is_empty() && broken.is_empty();
        for (at, snapshot) in &accounts {
            out.extend(rows(provider, names.get(*at).map_or("当前账号", |n| &n.name), snapshot, now));
        }
        let blank = |detail: String, hint| Row { provider, title: String::new(), detail, group: String::new(), limits: [None, None], hint };
        out.extend(broken.into_iter().map(|message| blank(message, "")));
        if is_empty {
            out.push(blank(String::new(), provider.hint()));
        }
    }
    if is_writable && names != known {
        if let Ok(text) = serde_json::to_string_pretty(&names) {
            let _ = std::fs::write(file, text);
        }
    }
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
            plan: None,
            observed_at: clock::format(now),
            windows: vec![
                window("weekly", Some("Gemini Models"), 10.0, now + 9000, now),
                window("five_hour", Some("Gemini Models"), 0.0, now + 9000, now),
                window("weekly", Some("Claude and GPT models"), 80.0, now + 9000, now),
            ],
        };
        let got = rows(Provider::Google, "someone", &snapshot, now);
        assert_eq!(got.iter().map(|r| (r.title.as_str(), r.group.as_str())).collect::<Vec<_>>(), [("someone", "Gemini"), ("someone", "Claude / GPT")]);
        assert!(got[1].limits[0].is_none());
        assert_eq!(tightest(&got), Some((1, 1, 20.0)));
    }

    #[test]
    fn many_accounts_keep_order_and_names() {
        let now = 1_798_000_000;
        let data = std::env::temp_dir().join(format!("credit-accounts-{}", std::process::id()));
        std::fs::create_dir_all(&data).unwrap();
        let save = |file: &str, account: Option<&str>, age: i64| {
            let snapshot = Snapshot { account: account.map(Into::into), plan: None, observed_at: clock::format(now - age), windows: vec![window("weekly", None, 10.0, now + 9000, now - age)] };
            std::fs::write(data.join(file), serde_json::to_string(&snapshot).unwrap()).unwrap();
        };
        let mut codex = codex::Reader::new(data.join("none"));
        let mut shown = || load(&data, &mut codex, now).iter().map(|r| format!("{} {}/{}", r.provider.name(), r.title, r.detail)).collect::<Vec<_>>();
        save("claude.json", None, 0);
        assert_eq!(shown(), ["Claude 当前账号/", "OpenAI /", "Google /"]);
        // 认出账号后，旧的无名记录让位
        save("claude-z.json", Some("z@example.com"), 0);
        assert_eq!(shown(), ["Claude z/", "OpenAI /", "Google /"]);
        save("claude-a.json", Some("a@example.com"), 0);
        save("google-1.json", Some("me@example.com"), 0);
        save("google-2.json", Some("me@example.org"), 0);
        assert_eq!(shown(), ["Claude z/", "Claude a/", "OpenAI /", "Google me/", "Google me 2/me"]);
        let names = std::fs::read_to_string(data.join("names.json")).unwrap();
        std::fs::write(data.join("names.json"), names.replace("\"a\"", "\"工作\"").replace("\"z\"", "\"Claude 2\"")).unwrap();
        // 改过的名字保留，旧版自动起的名字换掉
        assert_eq!(shown()[..2], ["Claude z/", "Claude 工作/a"]);
        save("claude-z.json", Some("z@example.com"), 40 * 86400);
        std::fs::write(data.join("google-2.json"), "坏了").unwrap();
        assert_eq!(shown(), ["Claude 工作/a", "OpenAI /", "Google me/", "Google /记录文件读不懂"]);
        std::fs::write(data.join("names.json"), "[写到一半").unwrap();
        shown();
        assert_eq!(std::fs::read_to_string(data.join("names.json")).unwrap(), "[写到一半");
        std::fs::remove_dir_all(&data).unwrap();
    }
}
