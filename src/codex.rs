//! 从 Codex 会话日志里读出最近一次随回复返回的额度。只读文件，不联网。
use crate::clock;
use crate::model::{Snapshot, Window};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

const CHUNK: u64 = 256 * 1024;
const MAX_FILES: usize = 20;

type Stamp = (SystemTime, u64);

pub struct Reader {
    root: PathBuf,
    /// 没变过的日志不重读
    seen: HashMap<PathBuf, (Stamp, Option<Snapshot>)>,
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
    (!windows.is_empty()).then_some(Snapshot { account: None, observed_at, windows })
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
        Reader { root, seen: HashMap::new() }
    }

    pub fn latest(&mut self) -> Option<Snapshot> {
        let mut files = Vec::new();
        for dir in ["sessions", "archived_sessions"] {
            collect(&self.root.join(dir), &mut files);
        }
        files.sort_by(|a, b| b.0.cmp(&a.0));
        files.truncate(MAX_FILES);
        let mut old = std::mem::take(&mut self.seen);
        for (stamp, path) in files {
            let hit = match old.remove(&path) {
                Some((before, hit)) if before == stamp => hit,
                _ => last_in(&path),
            };
            self.seen.insert(path, (stamp, hit));
        }
        self.seen.values().filter_map(|(_, hit)| hit.as_ref()).max_by(|a, b| a.observed_at.cmp(&b.observed_at)).cloned()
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
        let a = [&row("2026-12-24T10:00:00Z", "codex", 20), &row("2026-12-24T11:00:00Z", "codex", 42), &filler, &row("2026-12-24T11:30:00Z", "other", 99), empty, r#"{"rate_limits" 写到一半"#].join("\n");
        fs::write(day.join("a.jsonl"), a).unwrap();
        fs::write(day.join("b.jsonl"), row("2026-12-24T09:00:00Z", "codex", 5)).unwrap();
        let mut reader = Reader::new(root.clone());
        let got = reader.latest().unwrap();
        assert_eq!((got.observed_at.as_str(), got.windows[0].used_percent, got.windows[1].used_percent), ("2026-12-24T11:00:00Z", 42.0, 11.0));
        fs::write(day.join("b.jsonl"), row("2026-12-24T12:00:00Z", "codex", 50)).unwrap();
        assert_eq!(reader.latest().unwrap().windows[0].used_percent, 50.0);
        fs::remove_dir_all(&root).unwrap();
        assert!(reader.latest().is_none());
    }
}
