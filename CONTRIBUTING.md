# RustPin 贡献指南

感谢你关注并参与 **RustPin** 的开源协作！

RustPin 是一款面向 Windows 10/11 的 **极致轻量单文件（~1 MB 级）、零外部重型运行时、原生 Win32/DXGI/DirectWrite** 桌面截图、矢量标注、贴图、多引擎 OCR、双向长截图与区域录屏工具。

本项目采用 **`dev` 作为默认集成分支、`main` 作为稳定发布分支、`release/*` 负责发版准备** 的双分支协作模型。为降低沟通与评审成本，请在提交 Issue 或 Pull Request 前阅读本指南。

---

## 一、分支模型与发布流转

- `dev`：默认分支，也是日常开发与外部 PR 的统一集成分支
- `main`：稳定发布分支，仅接受发版准备分支（`release/*`）、紧急修复（`hotfix/*`）或维护者从 `dev` 发起的发布同步
- `release/*`：发版准备分支（如 `release/v0.4.0`），供维护者使用
- 外部贡献者推荐工作分支命名：
  - `fix/<主题>`：Bug 修复（例如 `fix/stitch-scroll-ghosting`）
  - `feat/<主题>`：新功能或体验增强（例如 `feat/canvas-callout-tool`）
  - `perf/<主题>`：性能、内存或体积优化
  - `refactor/<主题>`：模块拆分与重构
  - `docs/<主题>`：文档、说明或模板更新

完整分支流转如下：

```text
feat/* / fix/* -> dev -> release/vX.Y.Z -> main -> tag(vX.Y.Z) -> 回流 dev
```

---

## 二、如何提交高质量 Issue

本仓库已关闭空白 Issue（`blank_issues_enabled: false`），请按实际诉求选择对应结构化表单：

| 表单类型 | 适用场景 | 自动标签 |
| :--- | :--- | :--- |
| **🐛 问题反馈（Bug Report）** | 崩溃闪退、渲染错位、DPI/HDR 异常、OCR/录屏/贴图缺陷等 | `bug` + 自动识别 `area:*` |
| **✨ 功能建议（Feature Request）** | 新功能、交互改进、性能优化或 OCR 协议扩展 | `enhancement` + 自动识别 `area:*` |
| **💬 使用咨询与其他反馈** | 配置答疑、使用讨论或非 Bug/非功能类反馈 | `question` |

### 提交 Issue 必备要求

1. **先查文档与历史 Issue**：提交前请先查阅 [README 常见问题（FAQ）](README.md#常见问题faq) 并搜索现有 Issues（含已关闭），避免重复提交。
2. **Bug 反馈提供可定位上下文**：
   - 必须写明 **RustPin 版本号**（或源码 commit）、**Windows 系统版本（`winver`）** 以及 **显示器数量 / 分辨率 / DPI 缩放 / HDR 状态**。
   - 尽量给出**最小可复现步骤**，并明确区分**期望行为**与**实际行为**（粘贴完整错误文案，不要只写“报错了”）。
   - 如发生异常，请附 `%APPDATA%\RustPin\error.log` 中相关日志片段（可在 **设置中心 → 系统 / 关于 → 打开配置目录** 一键直达）。
3. **功能建议聚焦场景与验收**：
   - 重点写清**使用场景、当前痛点、期望交互与可验证的验收标准**，而非直接限定内部实现。
   - 请兼顾 RustPin 的**单文件 ~1 MB 级轻量定位**，如需求可能引入较大体积或外部依赖，请在表单中说明权衡。
4. **严格脱敏（隐私与安全红线）**：
   - **严禁提交** AI OCR API Key、代理密码、个人隐私截图或未经脱敏的 `%APPDATA%\RustPin\config.toml` 与日志。
5. **自动分类与信息缺失标记**：
   - 仓库的 `Issue Triage` 工作流会根据所选功能模块自动添加 `area:*` 标签；若缺少版本、环境或复现步骤，将自动标记 `status: needs-info` 或 `status: needs-reproduction`，请按提示补充以便维护者跟进。

### 社区认领 Issue（防重复开发）

如果你希望动手修复某个开放中的 Issue：

- 直接在该 Issue 下评论 **`我想做`**、**`认领`** 或 **`/claim`**，自动化工作流会为你标记 `claimed`（仓库协作者同步加入 Assignee），并在正文写入认领锚点防止他人撞车。
- 如中途暂无法继续，请及时评论 **`取消认领`** 或 **`/unclaim`** 释放给其他贡献者。
- 若改动较大或涉及架构调整，建议先在 Issue 评论区与维护者对齐方案再开工。

---

## 三、如何提交 Pull Request

### 1. 标准提交流程

无论是 Bug 修复还是功能新增，**外部贡献者请统一向 `dev` 分支发起 Pull Request**：

1. Fork 本仓库。
2. 同步上游最新 `dev` 分支，并基于 `dev` 创建独立工作分支（如 `fix/xxx`、`feat/xxx`）：
   ```bash
   git fetch upstream dev
   git checkout -b fix/your-topic upstream/dev
   ```
3. 完成代码修改、补充单元测试，并运行本地全量校验（见下文）。
4. 推送到你的 Fork 仓库，向本仓库的 **`dev`** 分支发起 Pull Request。
5. 完整填写 PR 模板（`.github/pull_request_template.md`），并在描述中关联对应 Issue（例如 `Fixes #123`）。

> 仓库内置 `PR Check` 门禁：若误将外部 PR 指向 `main`，校验将自动阻断并提示切换目标分支为 `dev`。

### 2. Pull Request 核心要求

- **单一职责、小步清晰**：一个 PR 只解决一类问题，禁止夹带无关重构、批量格式化或跨主题改动；大型改造建议先提 Issue 或 Draft PR 对齐方案。
- **必填验证证据**：
  - 必须完整运行与 CI 一致的三道本地门禁：
    ```powershell
    cargo fmt --all -- --check
    cargo clippy --workspace --all-targets -- -D warnings
    cargo test --workspace
    ```
  - **Bug 修复建议提供“旧代码失败 / 复现 → 新代码通过 / 修复”的对照证据**（优先通过新增回归单元测试证明，纯 Win32/UI 交互问题可附前后截图或录屏）。
  - 涉及新增依赖、编译选项或较大改动时，请执行 `cargo build --release` 并在 PR 中记录单文件体积变化。
  - 涉及界面、多屏、DPI、HDR、录屏或热键时，请附上 Windows 真机实测说明及对比截图/GIF。
  - **未运行的检查必须在 PR 模板中逐条写明原因，不可省略隐瞒。**
- **AI / Agent 辅助 PR 规范**：
  - 欢迎使用 AI 编程工具提效，但**贡献者须对提交的每一行代码与测试结果承担全部责任**。
  - 由 AI Agent 自动生成的 PR **须先以 Draft 状态发起**，待人工逐行审阅、补齐本地实测与回归验证证据后再转为 Ready for review；缺乏验证证据或未跑本地检查的 PR 不会进入正式评审。
- **自动化门禁**：
  - `CI & Release Build`（`windows-build`）与 `PR Check` 均为必过检查；任一失败、取消或未通过前，PR 不可合入。
  - 触及 `.github/`、`scripts/`、`Cargo.toml`、`crates/rustpin-core/`、`crates/rustpin-platform/`、`updater.rs`、`config.rs` 等高风险路径时，将依据 `.github/CODEOWNERS` 由维护者重点审核。

---

## 四、Commit 与 PR 标题规范

PR 标题与 Git Commit 均采用 **Conventional Commits 英文小写类型前缀 + 中文简明摘要**（半角冒号加空格，标题建议不超过 50 字，末尾不加句号）：

```text
<type>[(scope)]: <中文简明摘要>
```

### 允许的类型（必选）

| 类型 | 适用场景 |
| :--- | :--- |
| `feat` | 新功能、新标注工具、新设置项、新支持协议 |
| `fix` | Bug 修复、崩溃/泄漏/边界条件修正 |
| `perf` | 帧率、内存占用、启动速度、单文件体积优化 |
| `refactor` | 代码结构重构与模块拆分（不改变外部行为） |
| `style` | 仅代码格式调整（`rustfmt`）或纯视觉微调 |
| `docs` | README、贡献指南、注释、文档更新 |
| `test` | 新增或修复单元测试 |
| `ci` | GitHub Actions、CNB 同步与发布流水线变更 |
| `build` | Cargo 依赖、编译选项、打包脚本调整 |
| `chore` | 杂项维护、发版升版本号（如 `chore(release): 发布 RustPin v0.4.0`） |

### 推荐作用域（可选）

仅改动聚焦于单一模块时添加；跨多模块可省略：

`capture` · `canvas` · `pin` · `ocr` · `stitch` · `record` · `settings` · `updater` · `platform` · `release` · `ci` · `docs`

### 示例与禁止写法

```text
✅ fix(updater): 启用系统自动代理并绕过 GitHub API 403 限流
✅ feat(canvas): 支持折线工具提交前拖拽任意顶点微调
✅ perf(stitch): 引入行指纹条带加速长截图逐像素偏移搜索

❌ 新增：支持折线工具（禁止使用中文类型前缀）
❌ fix: fix bug / chore: 更新代码（摘要空泛无信息量）
```

---

## 五、代码架构与开发红线

编写或修改 `crates/` 下的 Rust 代码时，请严格遵守以下约束：

### 1. Workspace 分层边界

7 个 crate 保持清晰的单向依赖，不跨层耦合：

- `crates/rustpin-core`：纯几何、物理像素、色彩/HDR 色调映射与图像编解码；**禁止引入任何 Win32 依赖**。
- `crates/rustpin-platform`：Windows HAL（DPI、多屏、热键、托盘、剪贴板、单实例、内存修剪）。
- `crates/rustpin-capture`：DXGI / GDI 抓屏与 DWM / UIA 智能吸附。
- `crates/rustpin-ocr`：多引擎 OCR（本地 MMMojo / Windows 原生 / PP-OCR / AI 三协议）与翻译。
- `crates/rustpin-stitch`：双向滚动长截图拼接算法。
- `crates/rustpin-recorder`：原生 Media Foundation MP4 与零依赖 GIF89a 编码。
- `crates/rustpin-app`：主事件循环、UI 渲染、标注画布、配置持久化与在线更新。

### 2. 轻量单文件约束

- Release 构建开启 `opt-level = "z"`、`lto = "fat"`、`strip = "symbols"`、`panic = "abort"` 与重型 DLL 延迟加载，致力于将便携单文件控制在 **~1 MB 级**。
- **禁止随意引入重型第三方 crate**（如 `serde`、`reqwest`、`tokio`、`clap` 等）。优先使用标准库、`windows` crate 与项目既有轻量实现；确需引入新依赖时须在 PR 中评估体积与编译耗时影响。

### 3. 代码风格、模块化与 Windows 安全规范

- 严格遵守根目录 [`rustfmt.toml`](rustfmt.toml)（Edition 2021、`max_width = 100`、4 空格、LF）。
- 避免单个文件职责无限膨胀，优先按关注点拆分模块（参考 `settings_ui/`、`session/`、`canvas/`、`record_ui/`、`render/`），将纯逻辑从 Win32 调用中剥离以利于单元测试。
- 模块顶层使用 `//!`、公开接口与关键算法使用 `///` 编写简洁中文注释；行内注释重点解释“为什么这样做”。
- 所有 Win32 `unsafe` 代码块保持最小作用域，系统句柄/GDI/D2D/WinHTTP 资源必须通过 RAII `Drop` 类型管理。
- 持有 `thread_local! RefCell` 借用期间**禁止调用可能触发嵌套消息循环的 Win32 API**（如模态弹窗、文件对话框）。
- 耗时任务（网络、OCR、下载、编码）必须运行在后台线程并通过消息回传 UI 线程；调用外部命令行工具必须附加 `.creation_flags(0x0800_0000)`（`CREATE_NO_WINDOW`）防止弹出黑框。
- 瞬态窗口关闭后注意调用内存回收路径；Release 构建关键异常日志使用 `tracing::warn!` / `tracing::error!`。

---

## 六、本地开发环境

### 环境要求

- Windows 10 / 11（x64）
- [Rust 工具链](https://rustup.rs/)（`x86_64-pc-windows-msvc`，含 `rustfmt`、`clippy` 组件）
- Visual Studio 2022 或 Build Tools（勾选 **使用 C++ 的桌面开发**）

### 常用验证命令

```powershell
# 1. 自动格式化与格式检查
cargo fmt --all
cargo fmt --all -- --check

# 2. 静态检查（零警告门禁）
cargo clippy --workspace --all-targets -- -D warnings

# 3. 运行全量单元测试
cargo test --workspace

# 4. 调试运行（控制台输出 DEBUG/INFO/WARN/ERROR 日志）
cargo run -p rustpin-app

# 5. 编译 Release 单文件（产物位于 target/release/rustpin.exe）
cargo build --release
```

> 提示：若托盘中正在运行 `rustpin.exe`，重新编译前请先退出托盘进程以释放文件句柄。

---

## 七、维护者合并与发版同步规范

### PR 合并策略

合入 `dev` 的 PR 建议采用 **Merge commit**（或清晰整理后的单提交 Squash），确保被审阅的 PR 记录、关联 Issue 与回滚边界清晰可追溯。

### 发版流程（`dev` → `release/*` → `main` → 回流 `dev`）

1. **从 `dev` 创建发版分支**：
   ```bash
   git checkout dev
   git pull origin dev
   git checkout -b release/v0.4.0
   git push -u origin release/v0.4.0
   ```
2. **在 `release/*` 分支完成发版准备**：
   - 更新根 `Cargo.toml` 的 `[workspace.package].version` 并运行 `cargo test --workspace` 同步 `Cargo.lock`。
   - 核对 `README.md` / 更新日志并提交 `chore(release): 发布 RustPin v0.4.0 <核心主题>`。
   - 确认 CI 全部通过且单文件便携版真机回归无误。
3. **合入 `main` 并打附注标签触发 GitHub / CNB 双平台发布**：
   ```bash
   git checkout main
   git pull origin main
   git merge --no-ff release/v0.4.0
   git push origin main
   git tag -a v0.4.0 -m "RustPin v0.4.0: <版本核心摘要>"
   git push origin v0.4.0
   ```
4. **将 `main` 回流到 `dev`（发版后必做）**：
   ```bash
   git checkout dev
   git pull origin dev
   git merge main
   git push origin dev
   ```

---

再次感谢你为 RustPin 做出的每一次反馈、建议与代码提交！
