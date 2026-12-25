# 额度

常驻托盘的 AI 订阅额度看板。只在你正常使用各个工具时顺带记录，不碰 OAuth 凭证。

| 订阅 | 数据来源 |
|---|---|
| GPT | Codex 会话日志（`~/.codex/sessions`） |
| Claude | `claude-plugin/credit-recorder`，由 `~/.claude/settings.json` 的 `CLAUDE_CODE_PLUGIN_DIRS` 加载 |
| Google | `~/.gemini/config/hooks.json` 的 Stop hook 运行 `credit-monitor.exe --hook`，再调用 `tools/agy.exe usage --json` |

记录和设置都在 `data/`。记录不依赖看板是否打开。

## 编译

先从托盘退出看板，再运行：

```powershell
cargo build --release; Copy-Item target\release\credit-monitor.exe .
```

## 注意

- `credit-monitor.exe`、`data`、`tools` 要放在一起；插件和 hook 里写的是绝对路径，移动文件夹后要一起改。
- `data`、`tools` 和 exe 不在仓库里。换电脑时要重新编译，并把官方 Antigravity CLI 放到 `tools/agy.exe`。
- Antigravity 查询失败时，原因写在 `data/antigravity-error.txt`。
