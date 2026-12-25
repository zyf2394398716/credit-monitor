//! 从 Codex 会话日志里读出最近一次随回复返回的额度。只读文件，不联网。
use crate::clock;
use crate::model::{Snapshot, Window};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const CHUNK: u64 = 256 * 1024;
/// 日志开头那行带着整段系统提示词，有几万字节
const MAX_FIRST_LINE: u64 = 4 * 1024 * 1024;
const MAX_FILES: usize = 500;
const MAX_FILES_PER_ACCOUNT: usize = 10;

type Stamp = (SystemTime, u64);

pub struct Reader {
    root: PathBuf,
    /// 没变过的日志不重读
    seen: HashMap<PathBuf, (Stamp, Option<Snapshot>)>,
    accounts: HashMap<PathBuf, Option<String>>,
}

fn collect(dir: &Path, out: &mut Vec<(Stamp, PathBuf)>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_dir() {
            collect(&path, out);
        } else if path.extension().is_some_and(|e| e == "jsonl") {
            // 目录项里的大小可能是旧的，以文件本身为准
            if let Ok(meta) = fs::metadata(&path) {
                out.push(((meta.modified().unwrap_or(SystemTime::UNIX_EPOCH), meta.len()), path));
            }
        }
    }
}

fn parse(line: &[u8]) -> Option<Snapshot> {
    const KEY: &[u8] = b"\"rate_limits\"";
    if !line.windows(KEY.len()).any(|w| w == KEY) {
        return None;
    }
    let row: serde_json::Value = serde_json::from_slice(line).ok()?;
    let limits = row.get("payload")?.get("rate_limits")?;
    // limit_id 不是 codex 的是个别模型的独立额度，不代表套餐总额度
    if limits.get("limit_id").and_then(|v| v.as_str()).is_some_and(|id| id != "codex") {
        return None;
    }
    let observed_at = row.get("timestamp")?.as_str()?.to_string();
    let windows: Vec<Window> = ["primary", "secondary"]
        .iter()
        .filter_map(|key| {
            let raw = limits.get(key)?;
            let id = match raw.get("window_minutes")?.as_i64()? {
                300 => "five_hour",
                10080 => "weekly",
                _ => return None,
            };
            Some(Window {
                id: id.into(),
                group: None,
                used_percent: raw.get("used_percent")?.as_f64()?,
                resets_at: raw.get("resets_at").and_then(|v| v.as_i64()).map(clock::format),
                observed_at: observed_at.clone(),
            })
        })
        .collect();
    let plan = limits.get("plan_type").and_then(|v| v.as_str()).map(Into::into);
    (!windows.is_empty()).then_some(Snapshot { account: None, plan, observed_at, windows })
}

/// 日志第一行写着创建这个会话的账号编号。第一行还没写完时返回外层的 None。
fn account_in(path: &Path) -> Option<Option<String>> {
    let mut line = Vec::new();
    BufReader::new(File::open(path).ok()?.take(MAX_FIRST_LINE)).read_until(b'\n', &mut line).ok()?;
    if line.last() != Some(&b'\n') && (line.len() as u64) < MAX_FIRST_LINE {
        return None;
    }
    let row: serde_json::Value = serde_json::from_slice(&line).unwrap_or_default();
    let id = |key: &str| row["payload"][key].as_str().filter(|id| !id.is_empty()).map(String::from);
    // 团队套餐里多人共用一个账号编号，要加上用户编号才分得开
    Some(id("creator_account_id").map(|account| match id("creator_user_id") {
        Some(user) => format!("{account}/{user}"),
        None => account,
    }))
}

/// 日志可能很大，从末尾往前找最后一条额度记录。
fn last_in(path: &Path) -> Option<Snapshot> {
    let mut file = File::open(path).ok()?;
    let mut end = file.metadata().ok()?.len();
    let mut tail: Vec<u8> = Vec::new();
    while end > 0 {
        let start = end.saturating_sub(CHUNK);
        let mut data = vec![0; (end - start) as usize];
        file.seek(SeekFrom::Start(start)).ok()?;
        file.read_exact(&mut data).ok()?;
        data.append(&mut tail);
        end = start;
        // 第一行可能不完整，留给下一块
        let from = if end == 0 {
            0
        } else {
            match data.iter().position(|&b| b == b'\n') {
                Some(at) => at + 1,
                None => {
                    tail = data;
                    continue;
                }
            }
        };
        if let Some(hit) = data[from..].rsplit(|&b| b == b'\n').find_map(parse) {
            return Some(hit);
        }
        data.truncate(from);
        tail = data;
    }
    None
}

impl Reader {
    pub fn new(root: PathBuf) -> Reader {
        Reader { root, seen: HashMap::new(), accounts: HashMap::new() }
    }

    /// 每个账号最近的一条记录
    pub fn latest(&mut self) -> Vec<Snapshot> {
        let mut files = Vec::new();
        for dir in ["sessions", "archived_sessions"] {
            collect(&self.root.join(dir), &mut files);
        }
        files.sort_by(|a, b| b.0.cmp(&a.0));
        files.truncate(MAX_FILES);
        let mut old = std::mem::take(&mut self.seen);
        let mut old_accounts = std::mem::take(&mut self.accounts);
        let mut scanned: HashMap<Option<String>, usize> = HashMap::new();
        let mut newest: HashMap<Option<String>, Snapshot> = HashMap::new();
        for (stamp, path) in files {
            let Some(account) = old_accounts.remove(&path).or_else(|| account_in(&path)) else { continue };
            self.accounts.insert(path.clone(), account.clone());
            let count = scanned.entry(account.clone()).or_default();
            *count += 1;
            if *count > MAX_FILES_PER_ACCOUNT {
                continue;
            }
            let hit = match old.remove(&path) {
                Some((before, hit)) if before == stamp => hit,
                _ => last_in(&path).map(|s| Snapshot { account: account.clone(), ..s }),
            };
            if let Some(hit) = &hit {
                if newest.get(&account).is_none_or(|s| s.observed_at < hit.observed_at) {
                    newest.insert(account, hit.clone());
                }
            }
            self.seen.insert(path, (stamp, hit));
        }
        newest.into_values().collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(at: &str, id: &str, used: i32) -> String {
        format!(r#"{{"timestamp":"{at}","payload":{{"rate_limits":{{"limit_id":"{id}","primary":{{"used_percent":{used},"window_minutes":300,"resets_at":1798113600}},"secondary":{{"used_percent":11,"window_minutes":10080,"resets_at":1798541577}}}}}}}}"#)
    }

    #[test]
    fn newest_record_wins_across_chunks() {
        let root = std::env::temp_dir().join(format!("credit-codex-{}", std::process::id()));
        let day = root.join("sessions/2026/12/24");
        fs::create_dir_all(&day).unwrap();
        let filler = format!(r#"{{"text":"{}"}}"#, "额".repeat(300_000));
        let empty = r#"{"timestamp":"2026-12-24T11:40:00Z","payload":{"rate_limits":{"primary":null,"secondary":null}}}"#;
        let meta = |id: &str| format!(r#"{{"type":"session_meta","payload":{{"creator_account_id":"{id}","creator_user_id":"u"}}}}"#);
        let a = [&meta("one"), &row("2026-12-24T10:00:00Z", "codex", 20), &row("2026-12-24T11:00:00Z", "codex", 42), &filler, &row("2026-12-24T11:30:00Z", "other", 99), empty, r#"{"rate_limits" 写到一半"#].join("\n");
        fs::write(day.join("a.jsonl"), a).unwrap();
        fs::write(day.join("b.jsonl"), format!("{}\n{}", meta("one"), row("2026-12-24T09:00:00Z", "codex", 5))).unwrap();
        let mut reader = Reader::new(root.clone());
        let all = reader.latest();
        assert_eq!(all.len(), 1);
        let got = &all[0];
        assert_eq!(got.account.as_deref(), Some("one/u"));
        assert_eq!((got.observed_at.as_str(), got.windows[0].used_percent, got.windows[1].used_percent), ("2026-12-24T11:00:00Z", 42.0, 11.0));
        fs::write(day.join("b.jsonl"), format!("{}\n{}", meta("one"), row("2026-12-24T12:00:00Z", "codex", 50))).unwrap();
        // 另一个账号的旧记录不会被盖掉
        fs::write(day.join("c.jsonl"), format!("{}\n{}", meta("two"), row("2026-12-23T12:00:00Z", "codex", 7))).unwrap();
        // 第一行还没写完的日志先跳过
        fs::write(day.join("d.jsonl"), r#"{"type":"session_meta","payl"#).unwrap();
        let mut used: Vec<_> = reader.latest().iter().map(|s| (s.account.clone().unwrap(), s.windows[0].used_percent)).collect();
        used.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(used, [("one/u".to_string(), 50.0), ("two/u".to_string(), 7.0)]);
        fs::remove_dir_all(&root).unwrap();
        assert!(reader.latest().is_empty());
    }
}
