---
name: rustpin-coding
description: >-
  Guides writing, refactoring, and verifying Rust code in the RustPin workspace.
  Use when adding features, fixing bugs, refactoring modules, or editing Rust
  source files under crates/.
---

# RustPin 代码编写规范

在 RustPin 仓库中编写、重构或审查 Rust 代码时，必须遵循以下架构约束、编码约定与验证流程。

## 1. Workspace 分层与依赖红线

严格维护 7 个 crate 的单向依赖边界，不跨层耦合：

- `crates/rustpin-core`：纯几何、颜色、像素缓冲与基础类型；**禁止引入 Win32 依赖**。
- `crates/rustpin-platform`：Win32 系统集成（托盘、全局热键、剪贴板、单实例锁、内存修剪）。
- `crates/rustpin-capture`：DXGI / GDI 截屏与 DWM / UIA 窗口探测。
- `crates/rustpin-ocr`：多引擎 OCR（本地直连 / Windows 原生 / PaddleOCR / 多协议 AI 视觉）与翻译抽象。
- `crates/rustpin-stitch`：长截图拼接算法。
- `crates/rustpin-recorder`：原生 MP4 / GIF 录屏编码。
- `crates/rustpin-app`：主事件循环、UI 渲染、标注画布、配置持久化与在线更新。

### 轻量单文件约束

- Release 构建开启 `opt-level = "z"`、`lto = "fat"`、`strip = "symbols"`、`panic = "abort"`，目标是保持极小体积便携单文件（~1 MB 级）。
- **禁止随意引入重型第三方 crate**（如 `serde`、`reqwest`、`tokio`、`clap` 等）。优先复用标准库、`windows` crate 及项目已有轻量模块（例如 `config.rs` 手写 TOML、`updater.rs` 手写顶层 JSON 解析、`sha256.rs` 零依赖哈希）。确需新增依赖时，先评估对二进制体积与编译时间的影响。

## 2. 格式、模块化与注释规范

- 严格遵守根目录 `rustfmt.toml`（Edition 2021、`max_width = 100`、4 空格缩进、Unix LF、自动重排 imports 与 modules）。
- **模块化拆分**：单文件职责膨胀时按关注点拆分为子目录（参考 `settings_ui/`、`session/`、`canvas/`、`record_ui/`、`render/`），将只读渲染视图与 Win32 消息/可变状态解耦。
- **中文注释**：
  - 模块顶层使用 `//!` 说明职责定位，公开函数/结构体及非显而易见的内部算法使用 `///` 编写简洁中文文档注释。
  - 行内注释重点解释 **“为什么这样做”**（如 Win32 坑点、防重入、并发/生命周期顺序、性能权衡），不写复述语法的废话注释。

## 3. Windows 原生与性能安全规范

- **`unsafe` 最小化与 RAII**：所有 Win32 `unsafe` 作用域尽量收窄；系统句柄、GDI/D2D 对象、WinHTTP 会话等资源用带 `Drop` 的包装类型管理（参考 `WinHttpHandle`、`SingleInstance`），注意结构体字段声明顺序即释放顺序。
- **防重入与线程通信**：
  - 持有 `thread_local! RefCell` 状态借用时，禁止触发可能引发嵌套消息循环的 Win32 API（如模态文件对话框、弹窗）；需先释放借用再执行。
  - 耗时操作（网络请求、OCR、大文件下载）放在后台线程，通过 `PostMessageW` 回传主窗口线程更新 UI。
- **静默子进程**：调用外部命令行（如 `reg`、`cmd` 等）必须附加 `.creation_flags(0x0800_0000)`（`CREATE_NO_WINDOW`），避免弹出控制台黑框。
- **网络与代理**：使用 WinHTTP 时优先 `WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY`（失败再回退 `WINHTTP_ACCESS_TYPE_DEFAULT_PROXY`），并设置合理超时与响应体上限。
- **性能与内存**：
  - 高频绘制/交互路径避免每帧重复大块堆分配，沿用脏区增量渲染思路。
  - 瞬态窗口关闭后调用 `crate::memory::reclaim_after_transient_close()` 控制常驻内存基线。
  - `tracing` 在 Release 构建启用 `release_max_level_warn`，关键错误使用 `warn!` / `error!`。
- **可测试性**：将解析、计算、状态机等纯逻辑从 Win32 调用中剥离出来，并补充对应 `#[cfg(test)]` 单元测试。

## 4. 变更后强制验证

每次代码修改完成后，按与 `.github/workflows/ci.yml` 一致的标准执行全量校验：

1. 格式检查：`cargo fmt --all -- --check`（如需自动格式化先运行 `cargo fmt --all`）
2. 静态检查：`cargo clippy --workspace --all-targets -- -D warnings`
3. 单元测试：`cargo test --workspace`

> 若终端提示 `linker 'link.exe' not found`，先通过 VS 2022 `vcvars64.bat` 初始化 MSVC 环境后再执行上述命令。
