<div align="center">

<img src="assets/icon.png" alt="RustPin Logo" width="88" />

# RustPin

**一款轻量、顺手的 Windows 截图与屏幕工作流工具**

[![Windows](https://img.shields.io/badge/Platform-Windows%2010%20%2F%2011%20x64-0078D6.svg?logo=windows)](https://github.com/just4pepsi/RustPin)
[![Download](https://img.shields.io/badge/Download-GitHub%20Releases-2589FF.svg)](https://github.com/just4pepsi/RustPin/releases)
[![Portable](https://img.shields.io/badge/Release-单文件绿色版-2EA043.svg)](https://github.com/just4pepsi/RustPin/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-green.svg)](https://opensource.org/licenses/MIT)

<br />

<img src="docs/media/demo.gif" alt="RustPin 截图、标注与贴图演示" width="900" />

<sub>截图、标注、贴图、OCR、长截图与录屏，一套工具完成。</sub>

</div>

---

## RustPin 能做什么？

RustPin 是一款面向 Windows 的桌面截图工具。按下快捷键即可截图、标注、复制或保存，也可以把截图固定在屏幕最上层，方便对照资料、整理教程或做演示。

它适合这些场景：

- **日常截图**：截取窗口、网页区域或任意矩形区域，直接复制到聊天、文档或设计稿。
- **教程与汇报配图**：用矩形、箭头、文字、序号、马赛克等工具快速标注重点。
- **对照资料**：把截图贴在桌面上，随时查看，不来回切换窗口。
- **文字提取与翻译**：识别图片中的文字，复制原文或按需显示译文。
- **长网页与长表格**：将纵向网页或横向表格合成为一张长图。
- **操作演示**：录制指定屏幕区域，导出 MP4 或 GIF，并可在录屏中显示鼠标和键盘按键。

## 下载与安装

1. 打开 [GitHub Releases](https://github.com/just4pepsi/RustPin/releases)，或使用 [CNB 国内下载源](https://cnb.cool/rustpin.cnb/RustPin/-/releases)。
2. 选择最新版本，下载 `rustpin.exe` 即可；同一页面还提供 `rustpin.exe.sha256` 校验文件。
3. 将 `rustpin.exe` 放到任意文件夹，双击运行，无需安装。
4. 首次启动后，RustPin 会驻留在系统托盘中。托盘图标上双击可唤起截图，右键可打开截图、历史、设置和退出等菜单。

> 如果你的组织要求校验下载文件，可使用 PowerShell 计算 SHA-256：`Get-FileHash .\rustpin.exe -Algorithm SHA256`，结果应与 `rustpin.exe.sha256` 中的哈希一致。

## 快速上手

### 1. 截图

- 按 **`F1`**，或双击托盘图标，开始截图。
- 移动鼠标，RustPin 会优先吸附窗口、按钮和网页区域；拖动鼠标可自由框选。
- 未框选时滚动鼠标滚轮可切换父/子 UI 元素，按 **`Tab`** 可切换“智能元素 / 仅窗口”吸附模式。
- 框选完成后，按 **`Enter`** 复制，按 **`F2`** 贴到桌面，按 **`Ctrl+S`** 另存为 PNG。
- 按 **`Esc`** 或右键可取消本次截图。

### 2. 标注图片

框选完成后，工具栏会出现在选区下方。选择矩形、箭头、画笔、文字、序号或马赛克等工具，直接在截图上绘制；按 **`Ctrl+Z` / `Ctrl+Y`** 撤销或重做，完成后复制、保存或贴图。

- **`M`**：显示像素标尺，方便对齐和测量。
- **`Shift+2 / 3`**：切换折线 / 箭头工具。
- **`Shift+8 / -`**：切换文本 / 水印工具。
- **`C`**：复制当前吸管取到的颜色值，最近取色可在托盘的“最近取色”中找回。

### 3. 桌面贴图

按 **`F2`** 把截图固定在桌面最上层；也可以复制图片、文字或颜色值后，按 **`F3`** 直接贴到鼠标附近。

贴图支持滚轮缩放、拖动位置、`Ctrl+滚轮` 调整透明度、`Ctrl+C` 复制、`Ctrl+S` 保存。右键贴图可以编辑标注、识别文字、旋转、镜像、置顶或设置鼠标穿透；按 **`Shift+F3`** 可隐藏或显示全部贴图。

### 4. 识别文字与翻译

框选图片后按 **`O`** 仅提取原文，按 **`T`** 打开识别并自动翻译的窗口。识别结果可以直接选中复制；翻译会按段落原位覆盖回截图，也可切换“显示译文 / 原文对照”。另提供全局翻译快捷键 **`Ctrl+Alt+T`**，按下后直接框选，松开鼠标即打开翻译窗口。

默认使用本地 OCR，并开启失败自动回退到 Windows 原生 OCR。如果本机没有可用的 OCR 组件，或想使用 AI 模型识别，可在 **托盘 → 设置中心 → 文字识别** 中切换引擎并检查配置。

翻译方式（自动 / AI 模型 / 免 Key 在线）、目标语言与免 Key 渠道优先级（Bing / Google）在 **设置中心 → 翻译** 独立分页配置，与 OCR 引擎互不影响。

### 5. 长截图与录屏

- 框选区域后按 **`L`**：打开长截图。可选择纵向或横向拼接，使用自动滚动，完成后复制、保存、贴图或编辑图片。
- 框选区域后按 **`G`**：打开录屏工具栏。可选择 MP4 / GIF、帧率、倒计时和声音来源，点击开始录制；停止后文件会保存到设置中的目录，并可通过右下角通知直接定位。录屏格式、帧率与倒计时会自动记忆；GIF 支持 15/30FPS。

### 6. 设置与文件位置

右键托盘图标，选择 **设置中心**，可以修改快捷键、保存目录、贴图外观、OCR 和自动启动等选项。

- 默认保存目录：`图片\RustPin`
- 配置目录：`%APPDATA%\RustPin`
- 截图历史：托盘 → 截图历史，可在设置中调整保留数量

---

## 常用快捷键

| 快捷键 | 作用 |
| :--- | :--- |
| `F1` | 开始截图（可自定义） |
| `F4` | 框选后直接复制到剪贴板（可自定义） |
| `F3` | 把剪贴板中的图片、文字或颜色值贴到桌面 |
| `Shift+F3` | 隐藏 / 显示全部桌面贴图 |
| `Enter` | 复制当前截图 |
| `F2` | 将当前截图贴到桌面 |
| `Ctrl+S` | 保存当前截图为 PNG |
| `O` | 对当前选区仅提取文字 |
| `T` | 识别并翻译当前选区 |
| `Ctrl+Alt+T` | 直接框选并打开翻译窗口（全局） |
| `L` | 对当前选区进行长截图 |
| `G` | 对当前选区进行录屏 |
| `Esc` | 取消当前操作或关闭贴图 |

更多吸附、取色、标注和贴图快捷键，可在 **设置中心 → 快捷键** 中查看，也可以按自己的习惯重新设置。

## 常见问题

- **需要安装吗？**<br>
  不需要。下载 `rustpin.exe` 后直接双击运行即可，也可以放进 U 盘随身使用。
- **截图保存在哪里？**<br>
  默认保存到 `图片\RustPin`。可在 **设置中心 → 保存** 中修改目录，并开启“截图复制或贴图时自动保存 PNG”。
- **录屏保存在哪里？**<br>
  保存在设置中心配置的保存目录。录屏结束后，点击右下角完成通知即可在资源管理器中定位文件。
- **OCR 没有结果怎么办？**<br>
  打开 **设置中心 → 文字识别**，确认已选择可用的引擎；也可以切换为 Windows 原生 OCR，或填写本地 OCR / AI OCR 所需配置。默认已开启失败回退，通常无需手动处理。
- **快捷键冲突怎么办？**<br>
  打开 **设置中心 → 快捷键**，点击对应的快捷键框重新录制；如果组合键已被其他软件占用，换一个组合即可。
- **如何退出 RustPin？**<br>
  右键托盘图标并选择 **退出**。直接关闭截图框或贴图窗口只会结束当前操作，不会退出后台程序。

## 开发与构建

如果你希望从源码构建，需要 Windows 10 / 11、Rust 工具链和 Visual Studio C++ 桌面开发组件：

```powershell
cargo run -p rustpin-app
cargo test --workspace
cargo build --release
```

更多开发约定请阅读 [CONTRIBUTING.md](CONTRIBUTING.md)。

---

## RustPin 问题反馈

欢迎加入 RustPin 问题反馈群，交流使用心得、反馈问题或提出功能建议：

- 微信群：请扫描[腾讯文档 - RustPin 问题反馈群](https://docs.qq.com/doc/DSmdNaGpNaGxtaHJR)中的二维码加入。

---

## License

本项目基于 [MIT License](https://opensource.org/licenses/MIT) 开源，欢迎提交 Issue 与 Pull Request。参与贡献前请先阅读 [贡献指南（CONTRIBUTING.md）](CONTRIBUTING.md)。