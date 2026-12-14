# RustPin 更新日志标准模板

> 适用于 `CHANGELOG.md` 顶部追加条目，以及 GitHub / CNB Releases 正文。使用前请删除无内容的分组。

```markdown
## [vX.Y.Z] - YYYY-MM-DD — <一句版本核心主题>

### ✨ 新增功能
- **<功能名称>**：<面向用户的能力描述与使用入口>

### 🚀 优化与性能
- **<优化模块>**：<带来的体验、帧率、内存或体积改进，有量化数据时尽量给出>

### 🐛 问题修复
- **<受影响场景>**：<修复的现象与根因简述>

### ⚠️ 升级与兼容提示
- <如存在配置变更、旧版本手动覆盖要求等，在此明确说明；无则删除本节>

### 🔧 工程与构建
- <CI、打包、分发渠道等工程变更；无则删除本节>

---

### 📦 下载与校验
- **CNB 国内源（推荐）**：https://cnb.cool/rustpin.cnb/RustPin/-/releases/tag/vX.Y.Z
- **GitHub Releases**：https://github.com/just4pepsi/RustPin/releases/tag/vX.Y.Z
- **发布文件**：`rustpin.exe`（Windows x64 单文件便携版）、`rustpin.exe.sha256`（SHA-256 校验值）
```

---

## 参考示例（基于 RustPin 真实版本风格）

```markdown
## [v0.3.0] - 2026-12-12 — CNB 国内加速与应用内一键热更新

### ✨ 新增功能
- **应用内一键热更新**：发现新版本后支持直接在设置页下载并校验 `SHA-256`，完成后自动原子替换并重启应用。
- **更新源自由切换**：设置中心新增更新源下拉项，支持 `自动（CNB 优先）`、`CNB 国内源` 与 `GitHub` 三种模式。

### 🚀 优化与性能
- **WinHTTP 系统代理支持**：更新检测改用 `WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY`，自动遵循 Windows 系统代理与 PAC 规则。
- **零限流版本检测**：通过 CNB 与 GitHub `/releases/latest` 跳转解析版本号，避免匿名访问 `api.github.com` 触发 HTTP 403 限流。

### 🔧 工程与构建
- **GitHub + CNB 自动双发**：CI 发版自动同步仓库与 Tag 至 CNB，并生成上传 `rustpin.exe.sha256` 校验文件。
```
