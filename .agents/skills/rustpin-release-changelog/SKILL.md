---
name: rustpin-release-changelog
description: >-
  Generates structured per-version changelogs, GitHub/CNB release notes, and
  guides the RustPin version release workflow. Use when preparing a release,
  bumping workspace version, updating CHANGELOG.md, or summarizing changes
  between Git tags.
---

# RustPin 版本发布与更新日志规范

在准备新版本发布、生成 `CHANGELOG.md` 或撰写 GitHub / CNB Release Notes 时，严格按本流程执行。模板见 [changelog-template.md](./references/changelog-template.md)。

## 1. 版本号与标签规则

- 采用语义化版本号 `MAJOR.MINOR.PATCH`：
  - `MAJOR`：破坏性架构调整或配置格式不兼容变更。
  - `MINOR`：新增核心功能或重要模块升级（如新工具、热更新、新录屏模式）。
  - `PATCH`：Bug 修复、交互细节与性能微调。
  - 预发布版本使用 `-rc.N` / `-beta.N` 后缀（`scripts/publish_cnb_release.ps1` 会自动将含 `-` 的标签标记为 prerelease）。
- 版本号**单一事实源**在根目录 `Cargo.toml` 的 `[workspace.package].version`，7 个子 crate 通过 `version.workspace = true` 自动继承；升级版本后运行一次 `cargo check` 或 `cargo test` 同步刷新 `Cargo.lock`。
- Git 标签格式固定为 `vX.Y.Z`（触发 `.github/workflows/ci.yml` 自动构建与双平台发布）。

## 2. 收集版本变更

生成更新日志前，必须从真实 Git 历史提取区间提交，不可凭记忆编造：

1. 查看已有标签：`git tag --sort=-v:refname`
2. 获取上一版本至当前的提交列表：
   `git log <prev_tag>..HEAD --oneline --no-merges`
3. 查看改动范围以确认重点模块：
   `git diff --stat <prev_tag>..HEAD`
4. **提炼与去噪原则**：
   - 将针对同一功能的多次零碎提交合并为 1 条面向用户的完整描述。
   - 过滤纯格式化、拼写修正、内部中间回退等对用户无感知的噪声提交。
   - 面向用户表达“带来了什么新能力 / 解决了什么问题”，**加粗功能关键词开头**，避免直接贴内部函数名或原始 commit 哈希。

## 3. 更新日志标准结构

统一适用于 `CHANGELOG.md`、GitHub Release Notes 与 CNB Release 正文（完整示例见 [changelog-template.md](./references/changelog-template.md)）：

- **版本标题**：`## [vX.Y.Z] - YYYY-MM-DD — <一句版本核心主题>`
- **标准分组**（按以下顺序排列，**仅保留有实际条目的分组，不留空标题**）：
  1. `### ✨ 新增功能`
  2. `### 🚀 优化与性能`
  3. `### 🐛 问题修复`
  4. `### ⚠️ 升级与兼容提示`（仅在配置字段变化、依赖变化或需手动覆盖升级时输出）
  5. `### 🔧 工程与构建`（仅在 CI/打包/分发渠道调整时简述）
- **下载与校验说明**：每版 Release Notes 末尾附上双渠道下载与完整性校验说明：
  - CNB 国内高速源：`https://cnb.cool/rustpin.cnb/RustPin/-/releases/tag/vX.Y.Z`
  - GitHub Releases：`https://github.com/just4pepsi/RustPin/releases/tag/vX.Y.Z`
  - 产物清单：`rustpin.exe`（Windows x64 单文件便携版）与 `rustpin.exe.sha256`（SHA-256 校验文件）

## 4. 完整发版检查清单（`dev` → `release/*` → `main` → 回流 `dev`）

执行发版时按顺序逐项确认：

1. **从 `dev` 创建发版分支**：
   `git checkout dev`、`git pull origin dev`，再切出 `git checkout -b release/vX.Y.Z`。
2. **更新版本号与文档**：
   - 修改根 `Cargo.toml` 的 `[workspace.package].version` 并同步 `Cargo.lock`。
   - 更新 `CHANGELOG.md`（若项目维护该文件），并核对 `README.md` 中的版本或新功能说明。
3. **全量验证通过**：工作区干净，且 `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace` 全部通过。
4. **提交发版 Commit 并推送发版分支**：
   - 使用 `chore(release): 发布 RustPin vX.Y.Z <核心主题>` 提交，并推送 `git push -u origin release/vX.Y.Z`。
5. **合入 `main` 并打附注标签触发双发**：
   - 将 `release/vX.Y.Z` 合入 `main`（可通过向 `main` 提 PR 过门禁，或本地 `git merge --no-ff release/vX.Y.Z`）：
   - 在 `main` 上创建附注标签（Annotated Tag）：`git tag -a vX.Y.Z -m "RustPin vX.Y.Z: <摘要>"`
   - 推送触发云端构建与双发：`git push origin main` 与 `git push origin vX.Y.Z`
6. **发布后核验**：确认 GitHub Actions 中 `Publish GitHub Release`、`Sync Git branch/tag to CNB`、`Publish CNB Release` 均成功，且两端均包含 `rustpin.exe` 与 `rustpin.exe.sha256`。
7. **将 `main` 回流至 `dev`（发版后必做）**：
   `git checkout dev` → `git pull origin dev` → `git merge main` → `git push origin dev`，确保下一轮开发基于已发布代码线继续推进。
