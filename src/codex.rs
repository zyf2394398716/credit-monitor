//! Codex 的额度：平时从会话日志里读最近一次随回复返回的数字，
//! 要最新的就让官方的 `codex app-server` 查一次。
use crate::clock;
use crate::model::{Snapshot, Window};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant, SystemTime};
use windows::Win32::System::Threading::CREATE_NO_WINDOW;

const CHUNK: u64 = 256 * 1024;
/// 日志开头那行带着整段系统提示词，有几万字节
const MAX_FIRST_LINE: u64 = 4 * 1024 * 1024;
const MAX_FILES: usize = 500;
const MAX_FILES_PER_ACCOUNT: usize = 10;
const QUERY_TIMEOUT: Duration = Duration::from_secs(20);
const EXIT_TIMEOUT: Duration = Duration::from_secs(3);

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

/// 桌面版自带的官方程序，更新后会换文件夹，取最新的；没有就用 PATH 里的。
pub fn program() -> Option<PathBuf> {
    let bin = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join("OpenAI/Codex/bin");
    let bundled = fs::read_dir(bin).into_iter().flatten().flatten().map(|dir| dir.path().join("codex.exe"));
    let newest = bundled.filter_map(|exe| Some((fs::metadata(&exe).ok()?.modified().ok()?, exe))).max();
    let in_path = || std::env::split_paths(&std::env::var_os("PATH")?).map(|dir| dir.join("codex.exe")).find(|exe| exe.exists());
    newest.map(|(_, exe)| exe).or_else(in_path)
}

/// 问一次当前登录账号的额度，记到 `gpt-账号编号.json`。不发起对话，不消耗额度。
pub fn query(data: &Path) -> Result<(), String> {
    let mut child = Command::new(program().ok_or("没有找到 Codex")?)
        .arg("app-server")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .map_err(|e| format!("启动不了 Codex：{e}"))?;
    let (input, output) = (child.stdin.take(), child.stdout.take());
    let result = match (input, output) {
        (Some(input), Some(output)) => talk(input, output),
        _ => Err("连不上 Codex".into()),
    };
    // 输入关闭后它会自己退出，等不到再结束它
    let closed = Instant::now();
    while matches!(child.try_wait(), Ok(None)) {
        if closed.elapsed() > EXIT_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let snapshot = parse_answer(&result?, clock::format(clock::now()))?;
    let name = snapshot.account.as_deref().unwrap_or_default().replace(|c: char| !c.is_ascii_alphanumeric() && c != '-', "_");
    let (file, temp) = (data.join(format!("gpt-{name}.json")), data.join(format!("gpt-{name}.json.tmp")));
    let text = serde_json::to_string_pretty(&snapshot).map_err(|e| e.to_string())?;
    fs::write(&temp, text).and_then(|_| fs::rename(&temp, &file)).map_err(|e| e.to_string())
}

fn talk(mut input: impl Write, output: impl Read + Send + 'static) -> Result<serde_json::Value, String> {
    let (sender, lines) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    let mut send = |text: &str| writeln!(input, "{text}").and_then(|_| input.flush()).map_err(|e| e.to_string());
    send(concat!(r#"{"id":1,"method":"initialize","params":{"clientInfo":{"name":"credit-monitor","title":"Credit Monitor","version":""#, env!("CARGO_PKG_VERSION"), r#""}}}"#))?;
    let started = Instant::now();
    loop {
        let left = QUERY_TIMEOUT.checked_sub(started.elapsed()).ok_or("Codex 没有回应")?;
        let line = lines.recv_timeout(left).map_err(|_| "Codex 没有回应")?;
        let Ok(mut answer) = serde_json::from_str::<serde_json::Value>(&line) else { continue };
        if answer.get("id").is_some() {
            if let Some(message) = answer.pointer("/error/message").and_then(|m| m.as_str()) {
                return Err(message.lines().next().unwrap_or_default().into());
            }
        }
        match answer["id"].as_i64() {
            Some(1) => {
                send(r#"{"method":"initialized"}"#)?;
                send(r#"{"id":2,"method":"account/rateLimits/read"}"#)?;
            }
            Some(2) => return Ok(answer["result"].take()),
            _ => {}
        }
    }
}

fn parse_answer(answer: &serde_json::Value, observed_at: String) -> Result<Snapshot, String> {
    let limits = &answer["rateLimits"];
    let windows: Vec<Window> = ["primary", "secondary"]
        .iter()
        .filter_map(|key| {
            let raw = &limits[key];
            let id = match raw["windowDurationMins"].as_i64()? {
                300 => "five_hour",
                10080 => "weekly",
                _ => return None,
            };
            let used_percent = raw["usedPercent"].as_f64()?;
            // 没用过时返回的重置时间只是“现在 + 5 小时”，没有意义
            let is_idle = id == "five_hour" && used_percent == 0.0;
            let resets_at = raw["resetsAt"].as_i64().filter(|_| !is_idle).map(clock::format);
            Some(Window { id: id.into(), group: None, used_percent, resets_at, observed_at: observed_at.clone() })
        })
        .collect();
    let text = |value: &serde_json::Value| value.as_str().filter(|s| !s.is_empty()).map(String::from);
    let account = text(&answer["accountId"]).ok_or("Codex 没有说是哪个账号")?;
    if windows.is_empty() {
        return Err("Codex 没有返回额度".into());
    }
    Ok(Snapshot { account: Some(account), plan: text(&limits["planType"]), observed_at, windows })
}

/// 把主动读到的并进日志里的记录，每个账号留较新的一条。
/// 主动读到的只有账号编号，日志里的还带着用户编号，按前半段对上。
pub fn merge(mut logs: Vec<Snapshot>, live: Vec<Snapshot>) -> Vec<Snapshot> {
    for snapshot in live {
        let Some(account) = snapshot.account.clone() else { continue };
        let same: Vec<usize> = (0..logs.len()).filter(|&i| logs[i].account.as_deref().and_then(|a| a.split('/').next()) == Some(&account)).collect();
        match same[..] {
            [] => logs.push(snapshot),
            [i] if logs[i].observed_at < snapshot.observed_at => logs[i] = Snapshot { account: logs[i].account.take(), ..snapshot },
            // 同一个团队里有好几个人时分不清是谁的，不记
            _ => {}
        }
    }
    logs
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn live_answers_join_the_logs() {
        let answer = |used: i32| serde_json::json!({"accountId": "one", "rateLimits": {"planType": "team",
            "primary": {"usedPercent": 0, "windowDurationMins": 300, "resetsAt": 1798389482},
            "secondary": {"usedPercent": used, "windowDurationMins": 10080, "resetsAt": 1798951519}}});
        let live = |at: &str| parse_answer(&answer(13), at.into()).unwrap();
        let got = live("2026-12-27T04:00:00Z");
        assert_eq!(got.windows.iter().map(|w| (w.id.as_str(), w.used_percent, w.resets_at.is_some())).collect::<Vec<_>>(), [("five_hour", 0.0, false), ("weekly", 13.0, true)]);
        assert!(parse_answer(&serde_json::json!({"rateLimits": {}}), String::new()).is_err());

        let log = |account: &str| Snapshot { account: Some(account.into()), plan: None, observed_at: "2026-12-27T03:00:00.5Z".into(), windows: vec![] };
        let show = |all: Vec<Snapshot>| all.iter().map(|s| (s.account.clone().unwrap(), s.windows.len())).collect::<Vec<_>>();
        let one = |account: &str, count| vec![(account.to_string(), count)];
        assert_eq!(show(merge(vec![log("one/u")], vec![got.clone()])), one("one/u", 2));
        assert_eq!(show(merge(vec![log("one/u")], vec![live("2026-12-27T02:00:00Z")])), one("one/u", 0));
        assert_eq!(show(merge(vec![], vec![got.clone()])), one("one", 2));
        assert_eq!(show(merge(vec![log("one/u"), log("one/w")], vec![got])), [("one/u".to_string(), 0), ("one/w".to_string(), 0)]);
    }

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
