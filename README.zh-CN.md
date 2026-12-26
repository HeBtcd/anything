# anything

[English](README.md) / [简体中文](README.zh-CN.md)

Windows NTFS 内存文件索引与 USN 日志常驻服务（Rust），附带命令行与 stdio MCP 工具，用于按名检索、通配匹配和等待构建产物。

* [`daemon.rs`](crates/cli/src/daemon.rs) 启动时经 [`ntfs-parse`](crates/ntfs-parse/) 与 [`ntfs-io`](crates/ntfs-io/) 扫一次 MFT，随后持续跟踪 USN 日志，不索引正文
* [`anything`](crates/cli/src/main.rs) 共用同一内存索引，支持 `find` 元数据过滤、`rg --files` 通配检索与 `await` 等待产物
* `checkpoint` 记录 `journal_id` 与 `usn` 水位，`since` 查全卷变更并报告 `health`、`skipped`、`truncated`
* [`anything-mcp`](crates/mcp/src/main.rs) 以 JSON-RPC 2.0 暴露上述 5 个工具；[`install.rs`](crates/cli/src/install.rs) 可选注册提权登录任务

## 快速开始

需要 Windows 与 Rust 1.85+（扫真实 NTFS 卷需管理员权限）。无需真实卷即可先跑合成基准：

```powershell
cargo build --workspace --release --locked
.\target\release\anything.exe bench-index --files 2000 --fanout 20 --iterations 5
```

在管理员终端运行 `anything daemon --vol C` 后，在任意终端检索：

```powershell
$cp = anything checkpoint --vol C | ConvertFrom-Json
anything find . -iname "*.rs" -type f -maxdepth 3
anything rg --files . -g "*.toml" --json
anything await -g "target/release/*.exe" --timeout 30
anything since $cp.watermark.usn --vol C
```

测试与基准：`cargo test --locked -p anything-core -p anything-ntfs-parse -p anything-mcp --lib`、[`crates/core/tests/`](crates/core/tests/)、[`live_volume.rs`](crates/ntfs-io/tests/live_volume.rs)、[`oracle-diff.rs`](crates/oracle/src/bin/oracle-diff.rs)、[`benchmark.py`](scripts/benchmark.py)、[`bench.py`](bench/bench.py)。[MIT](LICENSE)。
