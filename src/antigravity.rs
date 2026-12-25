//! 用官方命令 `agy usage` 记录当前登录的 Google 账号的额度。
//! `--hook` 由 Antigravity 的 Stop hook 调用：立刻放行，真正的查询放到后台。
use crate::clock;
use crate::model::{Snapshot, Window};
use serde_json::Value;
use std::fs::{self, File};
use std::io::Write;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant, SystemTime};
use windows::Win32::Foundation::{SetHandleInformation, HANDLE_FLAGS, HANDLE_FLAG_INHERIT};
use windows::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
use windows::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, CREATE_NO_WINDOW};

const MAX_ACCOUNTS: usize = 99;
const GUARD: &str = "CREDIT_MONITOR_COLLECTING";
const QUERY_TIMEOUT: Duration = Duration::from_secs(60);
const LOCK_TIMEOUT: Duration = Duration::from_secs(90);

pub fn hook() {
    let mut out = std::io::stdout();
    let _ = out.write_all(br#"{"decision":"allow"}"#);
    let _ = out.flush();
    // 查询本身不该再触发一次查询
    if std::env::var_os(GUARD).is_some() {
        return;
    }
    // 后台进程若继承了输出管道，Antigravity 会一直等到查询结束
    for id in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
        unsafe {
            if let Ok(handle) = GetStdHandle(id) {
                let _ = SetHandleInformation(handle, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0));
            }
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        let _ = Command::new(exe)
            .arg("--collect")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags((CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP).0)
            .spawn();
    }
}

fn parse_usage(output: &str, observed_at: &str) -> Result<Vec<Window>, String> {
    let root: Value = serde_json::from_str(output).map_err(|_| "agy usage 没有返回 JSON")?;
    let groups = root.pointer("/command/data/groups").and_then(Value::as_array).ok_or("agy usage 的输出格式变了")?;
    let mut out = Vec::new();
    for group in groups {
        for bucket in group["buckets"].as_array().into_iter().flatten() {
            let Some(left) = bucket["remaining_fraction"].as_f64() else { continue };
            let id = match bucket["window"].as_str() {
                Some("5h") => "five_hour",
                Some("weekly") => "weekly",
                _ => continue,
            };
            let used_percent = ((1.0 - left) * 1000.0).round() / 10.0;
            // 5 小时窗口没用过时，返回的重置时间只是“现在 + 5 小时”，没有意义
            let idle = id == "five_hour" && used_percent == 0.0;
            out.push(Window {
                id: id.into(),
                group: group["name"].as_str().map(Into::into),
                used_percent,
                resets_at: bucket["reset_time"].as_str().filter(|_| !idle).map(Into::into),
                observed_at: observed_at.into(),
            });
        }
    }
    Ok(out)
}

fn parse_account(log: &str) -> Option<String> {
    let rest = log.split_once("applyAuthResult: email=")?.1;
    let email = rest.split(|c: char| c.is_whitespace() || c == ',').next()?;
    email.contains('@').then(|| email.to_string())
}

/// 每个账号固定用一个文件，新账号用第一个空号。
fn pick_slot(data: &Path, account: &str) -> Result<String, String> {
    let mut empty = None;
    for slot in (1..=MAX_ACCOUNTS).map(|n| format!("google-{n}")) {
        match fs::read_to_string(data.join(format!("{slot}.json"))) {
            Ok(text) => {
                let saved: Snapshot = serde_json::from_str(&text).map_err(|_| format!("{slot}.json 读不懂"))?;
                if saved.account.as_deref() == Some(account) {
                    return Ok(slot);
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                empty.get_or_insert(slot);
            }
            Err(e) => return Err(e.to_string()),
        }
    }
    empty.ok_or_else(|| format!("Google 账号超过了 {MAX_ACCOUNTS} 个"))
}

fn query(root: &Path) -> Result<Snapshot, String> {
    let temp = std::env::temp_dir().join(format!("credit-monitor-{}", std::process::id()));
    fs::create_dir_all(&temp).map_err(|e| e.to_string())?;
    let result = run(root, &temp);
    let _ = fs::remove_dir_all(&temp);
    result
}

fn run(root: &Path, temp: &Path) -> Result<Snapshot, String> {
    let (log, out) = (temp.join("agy.log"), temp.join("usage.json"));
    let mut child = Command::new(root.join("tools/agy.exe"))
        .args(["--no-server", "--log-file"])
        .arg(&log)
        .args(["usage", "--json"])
        .current_dir(temp)
        .env(GUARD, "1")
        .stdin(Stdio::null())
        .stdout(File::create(&out).map_err(|e| e.to_string())?)
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .map_err(|e| format!("启动不了 agy：{e}"))?;
    let started = Instant::now();
    let status = loop {
        match child.try_wait().map_err(|e| e.to_string())? {
            Some(status) => break status,
            None if started.elapsed() > QUERY_TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("agy usage 超时".into());
            }
            None => std::thread::sleep(Duration::from_millis(100)),
        }
    };
    if !status.success() {
        return Err(format!("agy usage 失败（{status}）"));
    }
    let log = String::from_utf8_lossy(&fs::read(&log).map_err(|e| e.to_string())?).into_owned();
    // 认不出账号就不写，免得把一个账号的额度记到另一个头上
    let account = parse_account(&log).ok_or("日志里没有找到当前账号")?;
    let observed_at = clock::format(clock::now());
    let windows = parse_usage(&fs::read_to_string(&out).map_err(|e| e.to_string())?, &observed_at)?;
    Ok(Snapshot { account: Some(account), plan: None, observed_at, windows })
}

fn record(root: &Path, data: &Path) -> Result<(), String> {
    let snapshot = query(root)?;
    let slot = pick_slot(data, snapshot.account.as_deref().unwrap_or_default())?;
    let (file, temp) = (data.join(format!("{slot}.json")), data.join(format!("{slot}.json.tmp")));
    let text = serde_json::to_string_pretty(&snapshot).map_err(|e| e.to_string())?;
    fs::write(&temp, text).and_then(|_| fs::rename(&temp, &file)).map_err(|e| e.to_string())
}

pub fn collect(root: &Path) -> Result<(), String> {
    let data = root.join("data");
    let lock = data.join("antigravity.lock");
    fs::create_dir_all(&data).map_err(|e| e.to_string())?;
    if let Err(e) = fs::create_dir(&lock) {
        let age = fs::metadata(&lock).and_then(|m| m.modified()).ok().and_then(|t| SystemTime::now().duration_since(t).ok());
        match age {
            // 已有一次查询在进行
            Some(age) if age < LOCK_TIMEOUT => return Ok(()),
            // 上次异常退出留下的锁，沿用它
            Some(_) => {}
            None => return Err(e.to_string()),
        }
    }
    let result = record(root, &data);
    let _ = fs::remove_dir(&lock);
    let note = data.join("antigravity-error.txt");
    match &result {
        Ok(()) => drop(fs::remove_file(note)),
        Err(message) => drop(fs::write(note, format!("{} {message}\n", clock::format(clock::now())))),
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usage_and_account() {
        let text = r#"{"command":{"data":{"groups":[{"name":"Gemini Models","buckets":[
            {"window":"weekly","remaining_fraction":0.9378,"reset_time":"2026-12-28T06:31:57Z"},
            {"window":"5h","remaining_fraction":1,"reset_time":"2026-12-25T10:46:38Z"},
            {"window":"5h","remaining_amount":3}]}]}}}"#;
        let got = parse_usage(text, "now").unwrap();
        assert_eq!(got.iter().map(|w| (w.id.as_str(), w.used_percent, w.resets_at.is_some())).collect::<Vec<_>>(), [("weekly", 6.2, true), ("five_hour", 0.0, false)]);
        assert!(parse_usage("{}", "now").is_err());
        assert_eq!(parse_account("x] applyAuthResult: email=a.b@example.com, tier=x\n").as_deref(), Some("a.b@example.com"));
        assert_eq!(parse_account("nothing"), None);
    }

    #[test]
    fn each_account_keeps_its_slot() {
        let dir = std::env::temp_dir().join(format!("credit-slots-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let save = |slot: &str, account: &str| fs::write(dir.join(format!("{slot}.json")), format!(r#"{{"account":"{account}","observedAt":"","windows":[]}}"#)).unwrap();
        assert_eq!(pick_slot(&dir, "a").unwrap(), "google-1");
        save("google-1", "a");
        assert_eq!(pick_slot(&dir, "b").unwrap(), "google-2");
        save("google-2", "b");
        assert_eq!(pick_slot(&dir, "a").unwrap(), "google-1");
        assert_eq!(pick_slot(&dir, "c").unwrap(), "google-3");
        fs::remove_dir_all(&dir).unwrap();
    }
}
