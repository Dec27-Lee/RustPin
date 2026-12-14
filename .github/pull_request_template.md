<!--
提交 PR 前请确认：
1. 外部贡献与日常开发 PR 请统一提向 `dev` 分支（仅 `release/*`、`hotfix/*` 或维护者同步才合入 `main`）。
2. PR 标题请遵循 Conventional Commits 规范：`<type>[(scope)]: <中文简明摘要>`，例如 `fix(stitch): 修复自动滚动长截图拼接残影`。
3. AI / Agent 辅助生成的 PR 须先以 Draft 发起，经人工核验并补齐验证证据后再转为 Ready for review。
详见 CONTRIBUTING.md。
-->

## 背景与问题

<!-- 关联 Issue、用户场景与问题根因；不要只写“修复了一个 bug”或“优化代码”。 -->

- 关联 Issue：（例如 `Fixes #123` / `Refs #123` / 无）
- 影响模块：（`capture` / `canvas` / `pin` / `ocr` / `stitch` / `record` / `settings` / `updater` / `platform` / `ci` / `docs`）
- 根因 / 背景：

## 变更内容

<!-- 一个 PR 只解决一类问题，无关重构或纯格式化改动请拆分为独立 PR。 -->

- 

## 验证证据（必填）

> 人工与 AI 辅助提交均须如实填写。**Bug 修复建议提供“旧代码失败 / 复现”与“新代码通过 / 修复”的对照证据**（单元测试命令与关键输出，或真机前后录屏/截图）。

- [ ] **格式检查**：`cargo fmt --all -- --check` 通过
- [ ] **静态检查**：`cargo clippy --workspace --all-targets -- -D warnings` 零警告通过
- [ ] **单元测试**：`cargo test --workspace` 通过
- [ ] **Release 构建与体积评估**（涉及依赖、编译选项或较大逻辑改动时）：`cargo build --release` 通过，单文件体积变化：`约 ___ KB -> ___ KB`
- [ ] **Windows 真机实测**（涉及 Win32 / DXGI / DPI / HDR / UI / 录屏 / 热键时）：系统版本与屏幕环境：

<details>
<summary>关键验证命令与输出（点击展开；Bug 修复请贴旧代码失败 → 新代码通过对照）</summary>

```text
# 旧代码失败 / 复现证据（Bug 修复建议提供）：


# 新代码通过 / 验证输出：

```

</details>

**未运行项（如有未执行的检查，必须逐条说明原因，不可省略）**

- 未运行项：无（或逐条说明原因）

## 架构、体积与安全确认

- [ ] 严格遵守 7 个 crate 单向分层边界（`crates/rustpin-core` 未引入 Win32 依赖）
- [ ] 未随意引入重型第三方 crate（如确需新增依赖，已在上方变更内容中说明必要性及对体积/编译耗时的影响）
- [ ] Win32 `unsafe` 作用域最小化并使用 RAII 资源管理；外部子进程已附加 `CREATE_NO_WINDOW`（`0x0800_0000`）
- [ ] 持有 `thread_local! RefCell` 借用时未触发嵌套消息循环；耗时操作运行在后台线程
- [ ] 未提交 API Key、Token、`dist/` 产物、`.old.exe` / `.new.exe` 临时文件或未脱敏隐私日志
- [ ] 未越权修改 `.github/`、发版脚本或 CI 门禁（如本 PR 旨在修改流程，已明确说明待维护者重点审查）
- [ ] 若使用 AI / Agent 辅助编写，已由本人逐行审阅并完成上述本地实测验证

## 风险、兼容性与回滚

- 影响范围：
- 配置 / 行为兼容性（是否变更 `%APPDATA%\RustPin\config.toml` 字段或默认快捷键，旧配置能否平滑兼容）：
- 回滚方式：

## 界面截图或录屏（涉及 UI / 交互变更时必填）

<!-- 建议提供改动前 / 改动后对比截图或 GIF；涉及多屏、高 DPI 或 HDR 时请注明分辨率与缩放比例。 -->
