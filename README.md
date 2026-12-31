# harness-gc

Windows 11 上的 Agent 工作区和开发缓存清理工具。先查看哪些目录占空间、哪些文件仍被硬链接共享，再按目标预览和执行。v0.1.0 提供 PowerShell 7 可用的命令行和 Agent Skill。

## 在 Harness Desk 安装

在 Windows x64 上将 Harness Desk 更新至 2.3.1 或更高版本并重启。打开「插件 → 发现」，搜索「工作区清理」或 `harness-gc`，安装并启用，在侧栏打开「工作区清理」。插件自带原生扫描器，使用 Git for Windows 和下方的 CLI 配置。

选择范围，点击「开始扫描」。首次使用可选「项目产物」并输入项目根目录。检查共享空间和风险原因，勾选目标并预览目录，核对后确认。默认移入回收站。完整注销工作树、清理失效注册和永久删除需单独选择并确认。扫描与预览可切换页面，执行期间请保持 HD 运行。

## 快速安装 CLI

准备 Rust 1.88 或更高版本、匹配的 Windows 链接器和 Git for Windows。已验证环境为 x86_64 GNU 工具链、NTFS、Git 2.56。进入仓库根目录执行：

```powershell
cargo install --path crates/gc-cli --locked
harness-gc --version
harness-gc --help
```

将 Cargo 的 `bin` 目录加入 `PATH` 后即可从任意目录调用。需要直接运行仓库内的版本时，执行 `cargo build --release --locked`，入口为 `.\target\release\harness-gc.exe`。

## 日常巡检

```powershell
# 只读表格，按目标独占空间降序排列
harness-gc scan

# 单个开发根目录的普通构建产物
harness-gc scan --category artifacts --root 'C:\code' --older 30d

# Agent 工作树、临时缓存、历史数据
harness-gc scan --category worktrees --worktree-older 7d
harness-gc scan --category temp --min-age 24h
harness-gc scan --category history
```

`--root` 可重复传入，替换配置中的开发根目录。全局 Codex 工作树、用户历史和临时目录各有独立来源。要把范围限定在普通项目，配合 `--category artifacts` 使用。`--rule` 可限定到单条规则，如 `artifact.cargo`、`runtime.pyinstaller` 或 `claude.sessions`。

### 解读 JSON

```powershell
$scan = harness-gc scan --json | ConvertFrom-Json
if ($LASTEXITCODE -ne 0 -or !$scan.complete) { throw "扫描未完成，请检查 issues 和 stderr" }
$scan.summary
[math]::Round($scan.summary.reclaimable_default.exclusive_bytes / 1GB, 2)
$scan.targets | Sort-Object { $_.size.exclusive_bytes + $_.size.shared_bytes } -Descending |
    Select-Object -First 10 id, path, size, actions
```

- `logical_bytes` 按目录项累计文件长度。`exclusive_bytes` 统计所选范围能覆盖全部硬链接的文件分配空间。`shared_bytes` 对应范围外还有引用的文件，`unknown_files` 表示无法核实体积的文件数。
- `summary.total_size` 对全部目标联合统计，`summary.reclaimable_default` 只计算默认且符合条件的动作。多个目标可能持有同一文件的不同硬链接，直接相加会误算。空间收益均为估算。
- `actions[]` 分别评估 `artifact_only`、`remove_worktree` 等动作。`eligible` 可预览，`blocked` 已触发阻断，`unknown` 缺少证据，`report_only` 仅供审计。用 `reasons`、`findings[].relative_path` 和 `git` 定位原因。`broken_git_pointer` 会阻止对应目标，其他目标继续评估。

## 清理工作流

`scan` 始终只读。`clean` 和 `prune-worktrees` 默认预览。先从 `$scan.targets` 复制精确的 `id`，不要根据显示路径自行拼接。下例只预览一个目标的获准构建目录：

```powershell
$id = Read-Host '粘贴扫描报告中的目标 ID'
$planArgs = @('clean', '--target', $id, '--artifacts-only', '--trash', '--json')
$plan = harness-gc @planArgs | ConvertFrom-Json
$plan.items | Select-Object id, action, strategy, status, reasons, approved
$plan.estimated_bytes
```

核对 `complete`、`planned` 项、`approved[].path` 和策略。若巡检用过 `--config`、`--root` 或时间参数，在预览和执行时沿用。确认后手动执行 `harness-gc @planArgs --apply`。每次调用都会重新生成计划，执行前再复核目标。多个目标可重复传 `--target`。

| 目的 | 预览命令 | 执行影响 |
| --- | --- | --- |
| 批量审阅构建产物 | `harness-gc clean --artifacts-only --json` | 仅包含通过检查的构建目录，`safe_subset` 表示跳过了部分子项 |
| 回收指定临时缓存 | `harness-gc clean --category temp --target $id --trash --json` | 默认移入回收站，通常需永久清除对应回收项后才释放空间 |
| 永久清理产物 | `harness-gc clean --target $id --artifacts-only --permanent --json` | 直接移除，无法从回收站恢复，外部硬链接仍占空间 |
| 完整注销次级工作树 | `harness-gc clean --target $id --remove-worktree --json` | 由 Git 移除工作树，保留分支，绕过回收站。锁定工作树默认跳过，解锁需额外指定 `--allow-unlock` |
| 审阅失效注册 | `harness-gc prune-worktrees --target $id --json` | Git 按仓库执行 prune，预演影响集合与批准集合不一致时阻止该组 |

每条示例中的 `$id` 都应取自对应类型。省略 `--target` 的普通 `clean` 会按所选范围评估产物和默认缓存。`--trash` 与 `--permanent` 互斥，Git 原生动作不接受这两项。遇到 `shared_links`，可在清理后按需手动运行 `pnpm store prune`。工具不会自动维护全局 store。

仅 `--apply` 执行时向 `%LOCALAPPDATA%\hmck\harness-gc\audit.jsonl` 追加逐目标审计记录。可查看最近五条：

```powershell
Get-Content "$env:LOCALAPPDATA\hmck\harness-gc\audit.jsonl" -Tail 5 |
    ForEach-Object { ($_ | ConvertFrom-Json).items }
```

## 配置

`harness-gc init-config` 在 `~/.config/hmck/harness-gc/config.toml` 创建默认配置，已有文件时停止。也可用 `--config <文件>` 指定另一份配置。参数优先于 TOML，缺省项使用内置值。内置 Windows 开发根为 `C:\1-work\hmck` 和 `C:\2-code`，请按本机实际目录调整。以下示例同时排除参考仓库：

```toml
version = 1

[scan]
code_roots = ['C:\1-work\hmck', 'C:\2-code']
older = "30d"
worktree_older = "7d"
min_age = "24h"
max_threads = 8

[exclude]
paths = ['C:\2-code\_refs']
```

- `older` 用于普通项目，`worktree_older` 用于 Agent 工作树，`min_age` 用于 `_MEI*` 和 Playwright 临时缓存。最近写入时间越近，越可能被 `too_recent` 阻止。`max_threads` 支持 1–64。
- `[worktrees]` 可按 Codex、Claude、Cursor 开关发现规则。`[runtime]` 控制 PyInstaller 和 Playwright。`--include-playwright-browsers` 可额外审计共享浏览器安装目录。
- `[claude]` 的调试日志默认保留 14 天，Shell 快照和文件历史各 30 天。文件历史需显式选择。大型会话 JSONL、OpenCode 快照、Context Mode 数据库及 WAL/SHM 仅统计和提示。完整选项见 [TOML 示例](examples/config.toml)。

## 架构与五道安全防线

Cargo Workspace 中，[gc-core](crates/gc-core/src/lib.rs) 负责规则发现、并发扫描、Git 审计、空间统计、计划复核和执行。[gc-cli](crates/gc-cli/src/main.rs) 解析参数并输出表格或 JSON。集成方可使用 [扫描契约](schemas/scan-report.v1.schema.json) 和 [执行及预览契约](schemas/execution-report.v1.schema.json)。

1. **默认预览**。变更需显式 `--apply`。核心库从已发现的目标生成计划，执行前比对目标和获准子目录的文件身份。
2. **Git 完整性**。核对注册、HEAD、脏文件、上游及提交可达性。干净且提交可达的 Detached HEAD 可继续评估。完整注销使用 `git worktree remove`，不强制删除。远端证据来自本地跟踪引用。
3. **记忆和配置保护**。拦截用户级记忆、配置及其父目录整体删除。工作树内的受保护项目配置须已跟踪、干净且提交可达。除示例模板外的 `.env*` 会阻止完整移除。构建子目录独立评估。
4. **活动与占用**。结合冷却期、进程快照及关键哨兵文件检查。执行前复核，发现新冲突就跳过。哨兵探测只覆盖部分占用场景。
5. **NTFS 边界与硬链接**。扫描跳过重解析点，永久删除按句柄处理目录项。硬链接按卷与文件 ID 联合计量。回收站失败即报告，禁止自动改为永久删除。

## 退出码

| 码 | 含义 |
| --- | --- |
| `0` | 命令完成。预览可含受阻项，检查 `items[].status` |
| `1` | 执行、审计或输出失败 |
| `2` | 参数、配置或调用错误 |
| `3` | 扫描未完成，检查 `issues` |
| `4` | 执行全部受阻 |
| `5` | 部分成功，逐项检查 `removed`、`recycled`、`blocked`、`failed`、`partial` 后再决定下一步 |

## Agent Skill 与分发

只在本仓库的 [SKILL.md](.agents/skills/harness-gc/SKILL.md) 维护源文件。Agent 须先展示范围、动作、预计收益和风险，取得用户当轮明确授权才可执行。

[同步工作流](.github/workflows/sync-skills.yml) 在 `main` 上的 Skill 目录变更后，用 `SKILLS_SYNC_TOKEN` 向 `hongmengchen/skills` 发送 `skill-updated`。未配置令牌时，分发仓库仍可按每日 UTC 04:00 的计划拉取并发起同步 PR。先确保上游 `hongmengchen/harness-gc@main` 可供同步脚本克隆，再合入分发仓库的来源配置。

两个仓库并列检出时，先提交源文件，再从 `skills` 仓库根目录执行下列命令。脚本读取本地源仓库的 `HEAD` 写入 `sync-manifest.json`，请确保源目录与对应提交一致。

```powershell
node scripts/sync-skills.mjs --local-root .. --source harness-gc --dry-run
node scripts/sync-skills.mjs --local-root .. --source harness-gc
npm run build
```

## 验证与路线图

运行 `cargo test --workspace --locked`。清理测试使用临时仓库和沙箱夹具，Windows 回收站测试会回收夹具目录。

Backlog：

- Ratatui 交互筛选、按子产物选择与二次确认。
- Windows Restart Manager 精确占用诊断。
- macOS / Linux 文件身份、占用检查和清理后端验收。

[MIT License](LICENSE)
