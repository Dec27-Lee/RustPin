# 更新日志

## [v0.4.1] - 2026-12-15 — 快捷键录制、长截图流畅度与图标细节修复

### 🚀 优化与性能
- **图像编辑器拖拽流畅度大幅提升**：引入持久化 GDI 双缓冲位图、`CanvasOnly` 增量重绘与视口滚动像素复用，消除长截图平移、条带裁切与框选裁剪拖动时的掉帧卡顿。
- **长截图悬浮工具栏拖动防卡顿**：拖动长截图悬浮工具栏期间自动暂停 80ms 同步 GDI 抓屏定时器，避免抓屏阻塞拖拽消息循环。

### 🐛 问题修复
- **支持录制 `PrintScreen` 快捷键**：修复 Windows 下 `PrintScreen`（`VK_SNAPSHOT`）仅触发 `WM_KEYUP` / `WM_SYSKEYUP` 导致设置页无法录制该按键的问题。
- **统一图像编辑器标题栏图标**：将图像编辑器左上角图标替换为真实的 RustPin 应用图标，与调色板及任务栏保持一致。

### 📦 下载与校验
- CNB 国内高速源：`https://cnb.cool/rustpin.cnb/RustPin/-/releases/tag/v0.4.1`
- GitHub Releases：`https://github.com/just4pepsi/RustPin/releases/tag/v0.4.1`
- 产物清单：`rustpin.exe`（Windows x64 单文件便携版）与 `rustpin.exe.sha256`（SHA-256 校验文件）
