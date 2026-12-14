---
name: rustpin-commit
description: >-
  Generates standardized Conventional Commits messages and pre-commit review
  checks for RustPin. Use when committing code, drafting commit messages, or
  summarizing staged/working-tree diffs.
---

# RustPin Git Commit 提交规范

生成或审核 RustPin 仓库的 Git Commit 信息时，按本规范执行，统一采用 **Conventional Commits 英文类型前缀 + 中文简明摘要**，确保提交历史清晰且便于自动生成版本更新日志。

## 1. 提交信息格式

使用半角冒号加空格 `:` 分隔类型与摘要：

```text
<type>[(scope)]: <中文简明摘要，不超过 50 字，末尾不加句号>

[可选正文：用短横线分条说明关键改动点与原因，复杂提交必填]

[可选脚注：BREAKING CHANGE、配置迁移提示或关联 Issue]
```

### 允许的类型（必选，仅用英文小写）

| 类型 | 适用场景 |
| :--- | :--- |
| `feat` | 新功能、新标注工具、新设置项、新支持协议 |
| `fix` | Bug 修复、崩溃/泄漏/边界条件修正 |
| `perf` | 帧率、内存占用、启动速度、安装包体积优化 |
| `refactor` | 代码结构重构与模块拆分（不改变外部行为） |
| `style` | 仅代码格式调整（如 `rustfmt`）或纯视觉样式微调 |
| `docs` | README、设计文档、注释、Skill 更新 |
| `test` | 新增或修复单元测试 |
| `ci` | GitHub Actions、CNB 同步与发布流水线变更 |
| `build` | Cargo 依赖、编译选项、打包脚本调整 |
| `chore` | 杂项维护、发版升版本号（如 `chore(release): 发布 v0.3.1`） |

> 禁止使用中文类型前缀（如 `新增：`、`修复：`、`优化：`、`发布：`）。体验类改进按实际性质归入 `feat`、`fix`、`perf` 或 `refactor`。

### 推荐作用域（可选）

仅在改动聚焦于单一模块时添加半角括号作用域；跨多模块可省略：

`capture` · `pin` · `canvas` · `ocr` · `stitch` · `record` · `settings` · `updater` · `platform` · `release` · `ci` · `docs`

## 2. 编写与审查步骤

1. **检查真实变更**：先运行 `git status -s` 与 `git diff --staged`（若暂存区为空则查看 `git diff`），严禁脱离 diff 凭记忆撰写。
2. **敏感信息与脏文件排查**：确认未误提交 API Key / Token、`dist/` 产物、临时 `.old.exe` / `.new.exe` 或调试日志。
3. **判断提交粒度**：若一次改动混杂了互不相关的重构与新功能，主动提醒并建议拆分提交。
4. **撰写标题与正文**：
   - 摘要用中文动宾结构直接说明结果（例如“新增……”、“修复……”），避免“更新代码”“修复问题”等空泛描述。
   - 单点小改动可只写标题；涉及多文件、行为变化、配置字段新增或 Bug 根因说明时，必须补充正文要点。
   - 正文说明 **改了什么 + 为什么改**，不逐行复述 diff。

## 3. 标准示例

### 简洁单行提交
```text
fix(updater): 启用系统自动代理并绕过 GitHub API 403 限流
```

### 带正文的多要点提交
```text
feat(updater): 支持 CNB/GitHub 更新源切换与应用内一键热更新

- 设置页新增更新源下拉项（自动 / CNB 国内源 / GitHub），并持久化至 config.toml
- 内置零依赖 SHA-256 校验，下载安装包并校验通过后原子替换重启
- CI 发版同步生成并上传 rustpin.exe.sha256 至 GitHub 与 CNB Releases
```

### 版本发布提交
```text
chore(release): 发布 RustPin v0.3.0 应用内热更新
```

### 避免的写法
- `新增：...` / `修复：...` / `优化：...`（不要使用中文类型前缀）
- `fix: fix bug` / `chore: 更新代码`（摘要空泛无信息量）
- 标题末尾加句号，或在首行塞入过多实现细节导致超长
