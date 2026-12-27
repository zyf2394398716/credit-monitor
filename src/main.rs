#![cfg_attr(not(test), windows_subsystem = "windows")]

mod antigravity;
mod app;
mod clock;
mod codex;
mod icon;
mod model;
mod refresh;
mod settings;
mod view;

use std::path::PathBuf;

/// 数据和工具都放在 exe 旁边；开发时可用环境变量指到别处。
fn root() -> PathBuf {
    if let Some(dir) = std::env::var_os("CREDIT_MONITOR_ROOT") {
        return dir.into();
    }
    std::env::current_exe().ok().and_then(|exe| exe.parent().map(Into::into)).unwrap_or_default()
}

fn main() {
    let code = match std::env::args().nth(1).as_deref() {
        Some("--hook") => {
            antigravity::hook();
            0
        }
        Some("--collect") => antigravity::collect(&root()).is_err() as i32,
        flag => app::run(root(), flag != Some("--tray")).is_err() as i32,
    };
    std::process::exit(code);
}
