<div align="center">

# 额度

**一眼看清 GPT、Claude 和 Antigravity 还剩多少额度**

Rust 写的 Windows 原生小窗口，平时待在托盘里，按 `Ctrl+Alt+Q` 就出现。

<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/board-dark.png">
  <img src="docs/board-light.png" width="640" alt="额度看板的总览：每个账号一行，分别用刻度尺显示 5 小时和每周的剩余额度">
</picture>

<sub>图中是样例数据</sub>

</div>

## 怎么看

每个账号一行，左边是 5 小时额度，右边是每周额度。看板有两种视图，点右上角的按钮切换，下次打开还是上次选的那种：

- **总览**：所有账号排在一起，适合账号不多的时候。
- **分家查看**：一次只看一家，点上面的标签或按 `←` `→` 换到另一家。标签右边写着那一家最少还剩多少，不切过去也能看到。

<div align="center">
<picture>
  <source media="(prefers-color-scheme: dark)" srcset="docs/split-dark.png">
  <img src="docs/split-light.png" width="640" alt="分家查看：上面是 Claude、OpenAI、Google 三个标签，下面只列出 Google 的两个账号">
</picture>
</div>

| 看到的 | 意思 |
|---|---|
| 亮的刻度 | 剩余额度，一根代表 2.5% |
| 小三角 ▾ | 这个周期还剩多少时间 |
| **刻度比三角短** | 用得比时间快；差得多时会标出“偏快” |
| 红色和“告急” | 只剩 10% 以下 |
| 变灰的数字 | 可能不是最新的，比如周期已过，或者很久没有新记录 |

最上面那句话会直接说出现在最紧的一项。鼠标移到某一项上，底部会显示它是什么时候记录的。

## 它怎么知道额度

它不登录你的账号，也不读取任何凭证。你正常使用这些工具时，额度会顺带记到本机，看板只负责读。

```mermaid
flowchart LR
    A["Codex 回复"] -->|自带的会话日志| D["本机记录"]
    B["Claude Code 每轮结束"] -->|插件写入| D
    C["Antigravity 对话结束"] -->|hook 调用官方 CLI| D
    D --> E["额度看板"]
```

所以看板关着也照样记录。反过来，在别的设备或网页上用掉的额度，要等你下次在本机使用时才会更新。

## 占用

| 实测 | |
|---|---|
| 程序大小 | 0.7 MB |
| 私有内存 | 约 12 MB |
| 窗口打开时的物理内存 | 约 33 MB |
| 收进托盘后的物理内存 | 约 2 MB |

界面用系统自带的 Direct2D 绘制，没有浏览器内核。

## 安装

需要 Windows 11 和 [Rust](https://rustup.rs)。下面假设仓库放在 `E:\AI\credit-monitor`，放在别处就把路径一起换掉。只用其中一两家的话，跳过其他家的步骤就行。

**1. 编译**

```powershell
cargo build --release; Copy-Item target\release\credit-monitor.exe .
```

双击 `credit-monitor.exe` 打开。GPT 不用另外设置，会直接读取 `~/.codex/sessions`。

**2. 接入 Claude**

先把 [`register.ts`](claude-plugin/credit-recorder/hooks/register.ts) 里的 `DATA` 改成你的路径，再在 `~/.claude/settings.json` 里加上：

```json
{
  "env": {
    "CLAUDE_CODE_PLUGIN_DIRS": "E:/AI/credit-monitor/claude-plugin/credit-recorder"
  }
}
```

**3. 接入 Antigravity**

把官方 Antigravity CLI 放到 `tools/agy.exe`。它只在每次对话结束后运行几秒，查完额度就退出，不会常驻。再新建 `~/.gemini/config/hooks.json`：

```json
{
  "credit-monitor": {
    "Stop": [
      {
        "type": "command",
        "command": "E:/AI/credit-monitor/credit-monitor.exe --hook",
        "timeout": 30
      }
    ]
  }
}
```

## 多个账号

三家都支持多个账号。切换账号后照常用一次，它就会多出一行，各记各的。

- **改名和排序**：编辑 `data/names.json`。`name` 是显示的名字，条目的先后就是同一家里的显示顺序。GPT 账号默认用套餐名，比如 Team。
- **怎么分辨**：GPT 用会话日志里的账号编号，Claude 和 Antigravity 用当前登录的邮箱。这些只存在本机。
- **一个已知的限制**：GPT 的日志只写了会话是哪个账号创建的。换账号后请新建会话；接着聊旧会话的话，额度会记到原来的账号上。
- 超过 30 天没用的账号会自动隐藏，再用一次就回来。

## 快捷键和设置

- 默认 `Ctrl+Alt+Q` 呼出，再按一次收回托盘，可以在设置里点一下重新录制。
- `Esc` 收起，拖动窗口会记住位置。
- 设置里还有外观、窗口置顶和开机启动。

## 注意

- `credit-monitor.exe`、`data` 和 `tools` 要放在一起。移动文件夹后，插件和 hook 里的路径也要改。
- 记录都在 `data/` 里，可能包含账号邮箱，已经排除在仓库之外。
- Antigravity 查询失败时，原因写在 `data/antigravity-error.txt`。
- 重新编译前，先从托盘菜单退出看板。
- 这是个人项目，与 OpenAI、Anthropic 和 Google 无关。

## 构建者

由 [@zyf2394398716](https://github.com/zyf2394398716) 和 [Claude](https://claude.com/claude-code) 一起设计和编写。

## 许可证

[MIT](LICENSE)
