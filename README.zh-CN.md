<picture>
  <source media="(prefers-color-scheme: dark)" srcset="assets/hero-dark.svg">
  <source media="(prefers-color-scheme: light)" srcset="assets/hero-light.svg">
  <img alt="anything" src="assets/hero-dark.svg" width="100%">
</picture>

# anything

[English](README.md) / [简体中文](README.zh-CN.md)

Rust Windows NTFS MFT 索引器、USN 日志常驻进程、CLI 与 stdio JSON-RPC 2.0 MCP Server。

* [`daemon.rs`](crates/cli/src/daemon.rs)：启动经 [`ntfs-parse`](crates/ntfs-parse/) 与 [`ntfs-io`](crates/ntfs-io/) 扫描 MFT 并持续跟踪 USN 日志（仅文件名与元数据）
* [`anything`](crates/cli/src/main.rs)：`find`（元数据过滤）、`rg --files`（glob 匹配）、`await`（路径等待）
* `checkpoint`：`journal_id` 与 `usn` 水位；`since`：卷增量查询，返回 `health`、`skipped`、`truncated`
* [`anything-mcp`](crates/mcp/src/main.rs)：经 stdio JSON-RPC 2.0 暴露上述 5 个工具；[`install.rs`](crates/cli/src/install.rs) 注册提权登录任务

## 快速开始

Windows，Rust 1.85+（读取真实 NTFS 卷需管理员权限）：

```powershell
cargo build --workspace --release --locked
.\target\release\anything.exe bench-index --files 2000 --fanout 20 --iterations 5
```

管理员终端启动 `anything daemon --vol C` 后：

```powershell
$cp = anything checkpoint --vol C | ConvertFrom-Json
anything find . -iname "*.rs" -type f -maxdepth 3
anything rg --files . -g "*.toml" --json
anything await -g "target/release/*.exe" --timeout 30
anything since $cp.watermark.usn --vol C
```

`cargo test --locked -p anything-core -p anything-ntfs-parse -p anything-mcp --lib` · [`crates/core/tests/`](crates/core/tests/) · [`live_volume.rs`](crates/ntfs-io/tests/live_volume.rs) · [`oracle-diff.rs`](crates/oracle/src/bin/oracle-diff.rs) · [`benchmark.py`](scripts/benchmark.py) · [`bench.py`](bench/bench.py) · [MIT](LICENSE)
