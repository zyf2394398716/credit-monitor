//! 主动读取一次额度。三家都交给各自的官方程序去查，这里不接触登录凭证。
use crate::model::{Provider, PROVIDERS};
use crate::{antigravity, codex};
use std::fs;
use std::path::Path;
use std::thread::{sleep, spawn};
use std::time::{Duration, Instant, SystemTime};

const POLL: Duration = Duration::from_millis(200);
/// 插件每 3 秒看一次
const CLAIM_TIMEOUT: Duration = Duration::from_secs(9);
const ANSWER_TIMEOUT: Duration = Duration::from_secs(15);

/// 每家开一个线程，读完就报一次。返回这次读的是哪几家，没接入的不读。
pub fn start(root: &Path, done: impl Fn(Provider, Result<(), String>) + Clone + Send + 'static) -> Vec<Provider> {
    let ready: Vec<Provider> = PROVIDERS.into_iter().filter(|p| is_ready(root, *p)).collect();
    for provider in ready.iter().copied() {
        let (root, done) = (root.to_path_buf(), done.clone());
        spawn(move || {
            let result = match provider {
                Provider::Claude => ask_claude(&root.join("data"), CLAIM_TIMEOUT, ANSWER_TIMEOUT),
                Provider::Gpt => codex::query(&root.join("data")),
                Provider::Google => antigravity::collect(&root),
            };
            done(provider, result);
        });
    }
    ready
}

fn is_ready(root: &Path, provider: Provider) -> bool {
    match provider {
        // 有过记录才说明插件装好了
        Provider::Claude => newest_claude(&root.join("data")).is_some(),
        Provider::Gpt => codex::program().is_some(),
        Provider::Google => root.join("tools/agy.exe").exists(),
    }
}

fn newest_claude(data: &Path) -> Option<SystemTime> {
    let is_record = |name: &str| name.starts_with("claude") && name.ends_with(".json");
    let files = fs::read_dir(data).ok()?.flatten().filter(|f| f.file_name().to_str().is_some_and(is_record));
    files.filter_map(|f| fs::metadata(f.path()).ok()?.modified().ok()).max()
}

/// 只有 Claude 桌面版里的插件查得到，所以留一个 `claude-ask` 文件，
/// 打开着的会话看到后把它删掉，查完写回记录。
fn ask_claude(data: &Path, claim: Duration, answer: Duration) -> Result<(), String> {
    let note = data.join("claude-ask");
    let asked = SystemTime::now();
    fs::write(&note, "").map_err(|e| e.to_string())?;
    let is_answered = || newest_claude(data).is_some_and(|t| t >= asked);
    let wait = |limit: Duration, is_over: &dyn Fn() -> bool| {
        let started = Instant::now();
        while !is_over() {
            if started.elapsed() > limit {
                return false;
            }
            sleep(POLL);
        }
        true
    };
    if !wait(claim, &|| !note.exists()) {
        let _ = fs::remove_file(&note);
        return if is_answered() { Ok(()) } else { Err("要有一个打开着的 Code 会话才能读".into()) };
    }
    if wait(answer, &is_answered) { Ok(()) } else { Err("桌面版没有返回额度".into()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_answers_through_files() {
        let data = std::env::temp_dir().join(format!("credit-ask-{}", std::process::id()));
        fs::create_dir_all(&data).unwrap();
        fs::write(data.join("claude-a.json"), "").unwrap();
        sleep(Duration::from_millis(50));
        let ms = Duration::from_millis;
        assert!(ask_claude(&data, ms(300), ms(300)).unwrap_err().contains("Code 会话"));
        assert!(!data.join("claude-ask").exists());
        let answer = |is_written: bool| {
            let data = data.clone();
            spawn(move || {
                while !data.join("claude-ask").exists() {
                    sleep(ms(5));
                }
                fs::remove_file(data.join("claude-ask")).unwrap();
                sleep(ms(100));
                if is_written {
                    fs::write(data.join("claude-a.json"), "新").unwrap();
                }
            })
        };
        let session = answer(true);
        assert_eq!(ask_claude(&data, ms(2000), ms(2000)), Ok(()));
        session.join().unwrap();
        sleep(ms(50));
        let session = answer(false);
        assert_eq!(ask_claude(&data, ms(2000), ms(400)), Err("桌面版没有返回额度".into()));
        session.join().unwrap();
        fs::remove_dir_all(&data).unwrap();
    }
}
