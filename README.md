<div align="center">

<img src="assets/icon.png" alt="PureShot Logo" width="88" />

# PureShot

**一款纯净、轻量的桌面截图工具，开箱即用**

[![Windows](https://img.shields.io/badge/Platform-Windows%2010%20%2F%2011%20x64-0078D6.svg?logo=windows)](https://github.com/Dec27-Lee/PureShot)
[![macOS](https://img.shields.io/badge/macOS-14%2B%20实验版-555555.svg?logo=apple)](docs/runtime/macos-mvp-test.md)
[![Download](https://img.shields.io/badge/Download-GitHub%20Releases-2589FF.svg)](https://github.com/Dec27-Lee/PureShot/releases)
[![Portable](https://img.shields.io/badge/Release-单文件绿色版-2EA043.svg)](https://github.com/Dec27-Lee/PureShot/releases)
[![License: MIT](https://img.shields.io/badge/License-MIT-green.svg)](https://opensource.org/licenses/MIT)

<br />

<sub>截图、标注、贴图、OCR、长截图与录屏，一套工具完成。</sub>

</div>

---

## PureShot 能做什么？

PureShot 是一款轻量的桌面截图工具。按下快捷键即可截图、标注、复制或保存，也可以把截图固定在屏幕最上层，方便对照资料、整理教程或做演示。

它适合这些场景：

- **日常截图**：截取窗口、网页区域或任意矩形区域，直接复制到聊天、文档或设计稿。
- **教程与汇报配图**：用矩形、箭头、文字、序号、马赛克等工具快速标注重点。
- **对照资料**：把截图贴在桌面上，随时查看，不来回切换窗口。
- **文字提取与翻译**：识别图片中的文字，复制原文或按需显示译文。
- **长网页与长表格**：将纵向网页或横向表格合成为一张长图。
- **操作演示**：录制指定屏幕区域，导出 MP4 或 GIF，并可在录屏中显示鼠标和键盘按键。

## 平台支持

| 平台 | 状态 | 说明 |
| --- | --- | --- |
| Windows 10 / 11 x64 | **正式支持** | 下文介绍的全部截图、标注、贴图、OCR、长截图与录屏功能 |
| macOS 14+ | **实验版（待真机验收）** | 功能面对齐 Windows：多屏截图与窗口吸附、完整标注、贴图、历史、长截图、OCR 与翻译、录屏与结果剪辑、图片编辑与裁剪、更新检查、设置中心与主题。未签名、未公证，需自行构建或使用 CI 产物 |

macOS 版目前没有经过签名与公证的正式安装包；Release 中的 macOS 附件为实验版，只用于内部测试，不代表 macOS 已获得稳定支持。

### macOS 实验版怎么用

- 启动后菜单栏出现 **PS**，没有 Dock 图标；默认截图热键为 **`Cmd+Shift+A`**（可在设置中修改）。
- 拖拽选区后按 **`Enter`** 复制、按 **`S`** 保存、按 **`Esc`** 取消；数字键 **`1`–`9`** 切换标注工具，**`Cmd+Z`/`Shift+Cmd+Z`** 撤销/重做。
- 菜单里还可以窗口截图、打开图片、贴图、历史、识别文字、翻译、长截图、录屏与剪辑、检查更新。
- 首次截图需要授予 **屏幕录制** 权限；使用长截图还需要 **辅助功能** 权限，授权后请重启应用。
- 设置窗口包含通用、保存、快捷键、翻译、关于五页；配置文件位于 `~/Library/Application Support/PureShot/config.toml`。

## 下载与安装（Windows）

1. 打开 [GitHub Releases](https://github.com/Dec27-Lee/PureShot/releases)。
2. 选择最新版本，下载 `PureShot-<版本>-windows-x64.exe`（例如 `PureShot-1.0.0-windows-x64.exe`）；同一页面提供同名 `.sha256` 校验文件。
3. 把文件放到任意文件夹，双击运行，无需安装（可自行改名为 `pureshot.exe`）。
4. 首次启动后，PureShot 会驻留在系统托盘中。托盘图标上双击可唤起截图，右键可打开截图、历史、设置和退出等菜单。

> 如果你的组织要求校验下载文件，可使用 PowerShell 计算 SHA-256：`Get-FileHash .\PureShot-1.0.0-windows-x64.exe -Algorithm SHA256`，结果应与同名 `.sha256` 文件中的哈希一致。

macOS 实验版的构建包也会附在同一个 Release 中（`PureShot-<版本>-macos-arm64-experimental.zip`）。它未签名、未公证，尚未完成真机验收，只用于测试；构建与授权步骤见 [macOS 验收测试指引](docs/runtime/macos-mvp-test.md)。

## 快速上手

### 1. 截图

- 按 **`F1`**，或双击托盘图标，开始截图。
- 移动鼠标，PureShot 会优先吸附窗口、按钮和网页区域；拖动鼠标可自由框选。
- 未框选时滚动鼠标滚轮可切换父/子 UI 元素，按 **`Tab`** 可切换“智能元素 / 仅窗口”吸附模式。
- 框选完成后，按 **`Enter`** 复制，按 **`F2`** 贴到桌面，按 **`Ctrl+S`** 另存为 PNG。
- 按 **`Esc`** 或右键可取消本次截图。

### 2. 标注图片

框选完成后，工具栏会出现在选区下方。选择矩形、箭头、画笔、文字、序号或马赛克等工具，直接在截图上绘制；按 **`Ctrl+Z` / `Ctrl+Y`** 撤销或重做，完成后复制、保存或贴图。

- 绘制尚未结束时按 **`Ctrl+S` / `Ctrl+C`**，会先完成当前有效草稿再导出，不把绘制辅助线带入成品。
- 马赛克和模糊只使用选区内像素计算，选区外内容不会影响边缘结果。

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

- 默认保存目录：`图片\PureShot`
- 配置目录：`%APPDATA%\PureShot`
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
  不需要。下载 `pureshot.exe` 后直接双击运行即可，也可以放进 U 盘随身使用。
- **截图保存在哪里？**<br>
  默认保存到 `图片\PureShot`。可在 **设置中心 → 保存** 中修改目录，并开启“截图复制或贴图时自动保存 PNG”。
- **录屏保存在哪里？**<br>
  保存在设置中心配置的保存目录。录屏结束后，点击右下角完成通知即可在资源管理器中定位文件。
- **OCR 没有结果怎么办？**<br>
  打开 **设置中心 → 文字识别**，确认已选择可用的引擎；也可以切换为 Windows 原生 OCR，或填写本地 OCR / AI OCR 所需配置。默认已开启失败回退，通常无需手动处理。
- **快捷键冲突怎么办？**<br>
  打开 **设置中心 → 快捷键**，点击对应的快捷键框重新录制；如果组合键已被其他软件占用，换一个组合即可。
- **如何退出 PureShot？**<br>
  右键托盘图标并选择 **退出**。直接关闭截图框或贴图窗口只会结束当前操作，不会退出后台程序。

## 开发与构建

如果你希望从源码构建：

**Windows**（需要 Windows 10 / 11、Rust 工具链和 Visual Studio C++ 桌面开发组件）：

```powershell
cargo run -p pureshot-app
cargo test --workspace
cargo build --release
```

**macOS**（需要 macOS 14+、Xcode Command Line Tools 与 Rust）：

```bash
cargo build --release -p pureshot-app-macos
VERSION=$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n1)
bash crates/pureshot-app-macos/packaging/macos-package.sh \
  target/release/pureshot-macos target/macos "$VERSION"
```

更多开发约定请阅读 [CLAUDE.md](CLAUDE.md) 与 [双平台开发与兼容约定](docs/design/cross-platform.md)。

---

## 文档

| 文档 | 内容 |
| --- | --- |
| [docs/README.md](docs/README.md) | 文档索引与按任务选择入口 |
| [docs/design/cross-platform.md](docs/design/cross-platform.md) | 双平台开发与兼容约定（Windows / macOS） |
| [docs/runtime/macos-mvp-test.md](docs/runtime/macos-mvp-test.md) | macOS 实验版构建与验收步骤 |
| [CLAUDE.md](CLAUDE.md) | 维护者规范、硬规则、版本与发版流程 |
| [CHANGELOG.md](CHANGELOG.md) | 版本变化 |

---

## 来源与致谢

PureShot 起源于开源项目 [RustPin](https://github.com/just4pepsi/RustPin)（MIT License）的深度改造。原项目提供了 Windows 截图与贴图工具的基础架构；此后本项目重写了渲染、标注、图像编辑、OCR 与翻译、长截图、录屏与剪辑链路，并新增 macOS 壳层，两者在功能与实现上已有较大差异。原项目的版权声明与 MIT 许可保留在 [LICENSE](LICENSE) 中。

## License

本项目基于 [MIT License](LICENSE) 开源，其中保留了上游 RustPin 项目的版权声明。