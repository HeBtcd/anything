# anything

[English](README.md) / [简体中文](README.zh-CN.md)

在 Windows NTFS 卷上按文件名或元数据检索文件，从检查点查询变更，或等待构建产物出现。[常驻进程](crates/cli/src/daemon.rs)启动时读取 NTFS 主文件表，之后跟踪 USN 变更日志。[命令行工具](crates/cli/src/main.rs)和 [MCP 服务](crates/mcp/src/main.rs)共用内存索引。索引不包含文件正文。

## 先用模拟数据验证

使用 Windows 和 Rust 1.85 或更高版本。在仓库根目录构建工作区，再运行小规模的内存基准测试。此步骤无需打开真实卷，也无需启动常驻进程。

```powershell
cargo build --workspace --release --locked
.\target\release\anything.exe bench-index --files 2000 --fanout 20 --iterations 5
```

检查 JSON 中的 `differential_total_match` 和 `differential_first_hit_match` 是否均为 `true`。两项分别比对两种查询方式的命中总数和首条结果。这里的耗时只反映模拟数据上的表现。

## 查询真实卷

把 `target\release` 加入当前终端的 `PATH`，或使用可执行文件的完整路径。扫描真实卷需管理员权限，且 NTFS 卷需有 USN 日志。在管理员终端运行 `anything daemon --vol C` 并保持运行。另开终端，进入该卷上的项目目录。

```powershell
$before = anything checkpoint --vol C | ConvertFrom-Json
$before.health
anything find . -iname "*.rs" -type f -maxdepth 3
anything rg --files . -g "*.toml" --json
```

等 `health` 变为 `ready`。在项目中启动构建后，从同一目录执行下面的命令，将匹配模式换成预期产物路径。

```powershell
anything await -g "target/release/*.exe" --timeout 30
anything since $before.watermark.usn --vol C
```

`await` 在匹配文件存在时返回，旧的构建产物也会命中。构建是否成功仍须检查构建进程。`since` 返回**整个卷**上合并后的创建、修改、删除和重命名事件。分享前请先筛选项目范围。

保存检查点时一并记录卷、`journal_id` 和 `usn`。判断变更是否完整前，检查 `health`、`skipped` 和 `truncated`。结果截断时从返回的水位继续读取。如果日志 ID 变化或返回 `journal_wrapped`，需重建基线并重新取检查点。

用 `find` 按元数据过滤，用 `rg --files` 按通配模式匹配。带斜杠的模式以工作目录为基准，文件名模式匹配任意深度。

## MCP

在可信客户端中配置 `anything-mcp.exe`，通过标准输入输出传递每行一条的 JSON-RPC 2.0 消息。提供 `find`、`rg`、`await`、`checkpoint` 和 `since` 五个工具。若常驻进程未运行，服务可能调用计划任务或启动同目录的 `anythingd.exe`。

以下为 `rg` 工具的参数示例。`cwd` 应填写已存在的绝对目录。省略时，相对路径从所选卷的根目录开始解析。`hits` 返回 Windows 绝对路径，`volume_hits` 返回卷内路径。

```json
{"cwd":"C:\\work\\project","roots":["."],"glob":["*.rs"],"limit":20}
```

## 运行维护和测试

- [安装](crates/cli/src/install.rs)为可选步骤。`anything install` 请求提权，为固定 NTFS 卷创建登录时以最高权限运行的计划任务。需将 `anythingd.exe` 和 `anything.exe` 放在同一目录。手动运行只需前台常驻进程。
- 使用 `cargo test --locked -p anything-core -p anything-ntfs-parse -p anything-mcp --lib` 运行库测试。另见[查询测试](crates/core/tests/)、需要管理员权限的[真实卷测试](crates/ntfs-io/tests/live_volume.rs)和[快照差异比对](crates/oracle/src/bin/oracle-diff.rs)。
- 性能比较见[模拟数据测试](scripts/benchmark.py)和[交错运行的命令行基准测试](bench/bench.py)。

[MIT](LICENSE)
