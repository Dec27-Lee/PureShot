# macOS 事实与待验证项

> **本文区分已登记证据与待验证项。** 已登记（run 51730016772 attempt 2，2026-12-25）：两轮审查修复后 macOS CI 全绿——**160 个壳层单测 0 失败**、release 构建、`--self-test`、`--self-test-gui` 产出三张截图（离屏标注渲染、设置窗口、整屏抓取且无鼠标箭头）、`.app` 打包；同 run 的 `macos-pure-crates` 与 `windows-build` 均通过。更早 run 51724683660（157 单测）、51709361544（152 单测）与 51273203749 / 51276299873（MVP 阶段）为历史证据。其余「待填写」表示尚无证据，不得预先改成「通过」；Apple 文档、目标选型和调研结论只能作为设计输入，不能包装成本机实测。

## 0. 当前实现状态（2026-12-25）

- `crates/pureshot-app-macos` 已在首批截图切片之上补齐 Windows 全部功能面。以下模块均通过 Windows 本机
  `aarch64-apple-darwin` 交叉 check/clippy（Rust 1.100.1 与 CI 同版本 1.101.0）；**160 个单测已在 CI 真实运行并全部通过（run 51730016772 attempt 2），但真实 Mac 上的交互仍未验收**：
  - `config_store.rs`：Application Support 配置目录、原子写入、旧配置迁移。
  - `app_config.rs`：配置模型与合并式 TOML 读写（保留未知 Windows 键与注释）、文件名模板展开。
  - `hotkey.rs`：Carbon `RegisterEventHotKey` 注册/注销、事件回调、热键字符串解析。
  - `menu.rs`：`NSStatusItem` 完整菜单（截图/窗口截图/打开图片/贴图/历史/OCR/翻译/长截图/录屏/更新/设置/权限/退出）。
  - `render/`：BGRA 软件位图、CGImage 往返、Core Text 字体栈（SF Pro Text/PingFang SC/Menlo）。
  - `annotation.rs`：标注编辑器（矩形/椭圆/线/箭头/高亮/马赛克/文字/序号，圆角/虚线/箭头样式/填充，撤销重做）。
  - `overlay.rs`：选区覆盖层 + 13 按钮工具栏与属性行、数字键工具切换、元素吸附与窗口悬停高亮/单击选中。
  - `snap.rs`：窗口目标枚举与边缘吸附（Quartz 全局坐标换算到显示器局部）。
  - `pin.rs`：贴图窗口（拖动/滚轮缩放/双击或 Esc 关闭/多窗口）。
  - `history.rs`：截图历史（PNG 落盘、按配置 `history_limit` 清理、原生列表窗口）。
  - `ocr.rs`：Vision 同步 OCR（zh-Hans/en-US、版面排序拼接）；`translate.rs`：OpenAI 兼容翻译（同步 POST、配置读取）。
  - `long_capture.rs`：辅助功能权限检查 + CGEvent 滚动注入 + 共享拼接算法。
  - `recording.rs`：AVCaptureScreenInput + AVCaptureMovieFileOutput 录屏；`record_result.rs`：AVPlayer 预览、
    起止裁剪与 `AVAssetExportSession` 导出。
  - `image_editor.rs`：打开图片、标注、框选裁剪（8 向控点）、条带裁切、图像撤销栈。
  - `region_picker.rs`：录屏区域选择；`update_check.rs`：GitHub Releases 检查与打开发布页。
  - `settings.rs`：五页设置窗口（通用/保存/快捷键/翻译/关于），可读写配置并套用主题。
  - `selftest.rs`：`--self-test-gui` 离屏渲染标注样例、打开设置窗口跑 runloop、截取自身窗口。
  - `capture.rs`：抓屏 ScreenCaptureKit 优先（`SCScreenshotManager` + block2/dispatch2 信号量），CoreGraphics 兜底；
    支持显示器/矩形/窗口抓取。
  - 共享层 `pureshot-ui`：`canvas/model.rs` 标注模型、`config.rs` 配置解析与主题色工具。
- **未执行（阻塞验收）**：真实 Mac 上的菜单点按、覆盖窗键盘焦点、TCC 授权对话框与授权后抓屏、标注与渲染质量、热键真实触发、贴图/历史/编辑器交互、录屏与导出、长截图滚动、OCR/翻译真实请求、多显示器、Gatekeeper。CI runner 上已证明抓屏与窗口截图可用（`screen.png` / `window-24.png`），但 runner 无交互桌面，不能替代真机。
- 标准 GitHub-hosted macOS runner（2026-12 核对）：`macos-15` / `macos-26` 为 arm64（M1，3 核 / 7 GB 内存），`macos-15-intel` / `macos-26-intel` 为 Intel；官方列表已不再包含 `macos-14`，CI 已改用 `macos-15`。公共仓库的标准 runner 分钟免费。
- `pureshot-macos --self-test` 可在无屏幕权限的情况下验证 AppKit/CoreGraphics 链接、PNG 编码与剪贴板；CI 上 `CGPreflightScreenCaptureAccess` 返回 true，但仍不覆盖交互。
- ad-hoc 签名每次构建可能变化，TCC 会按新应用处理；正式分发需要 Developer ID 签名与公证。

## 证据状态约定

- **待 spike**：需要在 macOS 环境实际运行探针，并记录命令、环境、输出和局限；spike 只证明本次探针覆盖的行为。
- **待 CI**：需要 macOS runner 的真实日志和产物；CI 绿灯不替代交互或真机验收。
- **待真实 Mac**：需要真实 Mac 上的交互、显示、权限或分发验收；没有该证据时最多标记「实验版／待真机验收」。

## 1. 坐标与显示器

| 待验证项 | 所需证据 | 证据状态 | 实际结果与证据位置 |
| --- | --- | --- | --- |
| 原生坐标原点方向、逻辑点/物理像素及与共享坐标的转换 | 坐标探针输出与截图 | 待 spike | 待填写 |
| `backingScaleFactor`、CGImage 像素尺寸与覆盖窗坐标的关系 | Retina 探针输出 | 待 spike | 待填写 |
| 每屏 scale、显示器标识及跨屏映射 | 多显示器探针记录 | 待 spike | 待填写 |
| Retina 单屏覆盖层的实际显示与命中 | 真实 Mac 验收记录 | 待真实 Mac | 待填写 |
| 跨屏混合 DPI 是否需要修改坐标模型（本轮不前置） | 混合 DPI 决策门记录 | 待真实 Mac | 待填写 |

## 2. 抓屏与权限

| 待验证项 | 所需证据 | 证据状态 | 实际结果与证据位置 |
| --- | --- | --- | --- |
| `SCScreenshotManager` 单帧抓屏及 CGImage → BGRA 转换 | 抓屏 spike 的输入/输出与像素核对 | 部分通过 | CI runner 上 `--self-test-gui` 的整屏抓取成功（`screen.png`）；代码为 SCK 优先、CG 兜底，日志未区分实际路径；真实 Mac 待验收 |
| `CGDisplayCreateImage` 兜底路径在 macOS 14/15 的实际输出与弃用影响 | 真实 Mac 抓屏结果与系统版本记录 | 待真实 Mac | 待填写 |
| 光标合成、黑帧/失败处理及多显示器数据传入 | 异常与多显示器探针记录 | 待 spike | 待填写 |
| macOS 抓屏代码的编译、链接和非交互测试 | macOS runner 日志 | 已通过 | `macos-app` Job（run 51730016772）：编译、链接、160 个单测、`--self-test` 与 GUI 自检通过；实际交互抓屏仍需真机 |
| TCC 首次授权、授权后重启及失败恢复 | 真实 Mac 权限验收记录 | 待真实 Mac | 待填写 |

## 3. AppKit 窗口、热键与输入事件

| 待验证项 | 所需证据 | 证据状态 | 实际结果与证据位置 |
| --- | --- | --- | --- |
| `NSWindow`/`NSPanel` 覆盖层、窗口层级与点击穿透 | 真实 Mac 交互记录 | 待真实 Mac | 代码已实现（屏保级覆盖层、`canBecomeKeyWindow`）；CI 截图不覆盖交互 |
| 原生鼠标、键盘、修饰键到中性事件的映射 | 真实 Mac 事件映射验收 | 待真实 Mac | 代码已实现（NSEvent 映射、数字键工具切换、Cmd+Z）；CI 不覆盖 |
| 菜单栏常驻（`LSUIElement`）与 `NSStatusItem` 行为 | 真实 Mac 菜单记录 | 待真实 Mac | 代码已实现（完整菜单 + channel 投递）；CI 不覆盖 |
| Carbon 全局热键在真实用户会话中的注册、触发与冲突 | 真实 Mac 热键验收记录 | 待真实 Mac | 已实现并有 8 个解析单测经 CI 通过；真实注册与触发待验收 |
| 选区拖拽、焦点及鼠标离开窗口行为 | 真实 Mac 交互验收记录 | 待真实 Mac | 待填写 |

## 4. 文字、IME 与渲染呈现

| 待验证项 | 所需证据 | 证据状态 | 实际结果与证据位置 |
| --- | --- | --- | --- |
| Core Text 测量、光栅化与 `TextRun` 绘制 | 文字 spike 及中英文混排结果 | 部分通过 | `render/text.rs` 8 个单测经 CI 通过，`annotation-sample.png` 中英文渲染正确；真机字体差异待验收 |
| 字体回退、选区与命中框一致性 | 混排和字体替换探针记录 | 部分通过 | 字体栈探测（SF Pro Text→PingFang SC→Hiragino Sans GB→Helvetica Neue）有单测覆盖；命中框真机待验收 |
| 中文 IME、`NSTextInputClient` 或等效输入承载 | 真实 Mac 中文输入验收记录 | 待真实 Mac | 待填写（当前文字标注用 `NSAlert` + `NSTextField` 输入） |
| 共享 BGRA Surface 到 Core Graphics/CALayer 的呈现 | 呈现 spike 与像素核对 | 部分通过 | `render/surface.rs` 7 个单测（CGImage 往返、预乘）与 GUI 自检截图经 CI 通过；真实呈现待验收 |
| 增量渲染与全量渲染的非交互像素一致性 | macOS CI 测试日志 | 部分通过 | 标注相关单测经 CI 通过；macOS 壳层按整屏重绘实现，未建立 Windows 同款的增量脏区模型 |
| Retina 首帧、拖拽、缩放及高分辨率呈现性能 | 真实 Mac 性能验收记录，不预设未经批准的数值阈值 | 待真实 Mac | 待填写 |

## 5. 剪贴板、保存与配置持久化

| 待验证项 | 所需证据 | 证据状态 | 实际结果与证据位置 |
| --- | --- | --- | --- |
| `NSPasteboard` 写 PNG 及与其他应用互操作 | 真实 Mac 剪贴板验收记录 | 部分通过 | CI `--self-test` 的剪贴板往返通过；跨应用粘贴待真实 Mac |
| `NSSavePanel` 保存流程与异常取消 | 真实 Mac 保存验收记录 | 待真实 Mac | 代码已实现（含失败提示与层级修正）；交互待验收 |
| 纯配置模型、默认值与 TOML 往返 | macOS 非交互测试日志 | 已通过 | `app_config.rs` / `config_store.rs` / `settings.rs` 单测经 CI 通过（含合并写、脏位判定、语言保留） |
| Application Support 平台 store、文件 IO 及旧配置迁移 | 平台 store spike 与兼容性记录 | 部分通过 | 原子写入与迁移有单测覆盖并经 CI 执行；真实目录迁移待验收 |

## 6. 后置平台服务（代码已实现，真机行为待验收）

| 待验证项 | 所需证据 | 证据状态 | 实际结果与证据位置 |
| --- | --- | --- | --- |
| Vision OCR 识别质量与版面拼接 | 真实 Mac 上的识别样本 | 待真实 Mac | 代码与 3 个单测已编译并经 CI 执行；识别准确率未评测 |
| HTTP 传输边界及 macOS 实现 | 非交互测试与真实请求记录 | 部分通过 | `translate.rs` / `update_check.rs` 使用 `NSURLConnection` 同步请求，15+ 个解析单测经 CI 通过；真实接口请求待验收 |
| 录屏流、MP4/音频后端 | 录制与导出实机记录 | 待真实 Mac | `AVCaptureScreenInput` + `AVAssetExportSession` 已实现，3 个单测经 CI 通过；真实录制未执行 |
| 长截图所需辅助功能授权与滚动注入 | 真实 Mac 记录 | 待真实 Mac | `AXIsProcessTrusted` + `CGEvent` 滚动已实现，5 个单测经 CI 通过 |
| macOS 更新器与 app bundle 更新流程 | 真实发布执行证据 | 待真实 Mac | `update_check.rs` 检查 GitHub Releases 并打开发布页，5 个单测经 CI 通过；自动替换 app 未实现 |

以上能力已在实验版壳层实现并通过 CI 单测与 GUI 自检，但真实交互、识别质量与录制结果均未验收，不得描述为「已支持」。

## 7. 构建、打包、签名与分发

| 待验证项 | 所需证据 | 证据状态 | 实际结果与证据位置 |
| --- | --- | --- | --- |
| macOS fmt、clippy、test 和 release 编译、链接 | macOS runner 日志 | 已通过 | `macos-pure-crates` 与 `macos-app`（run 51730016772）均 success，160 个单测 0 失败 |
| `macos-app` Job 构建壳层、打包 `.app` 并上传 zip | Actions 实际运行日志与产物 | 已通过 | run 51730016772 产出 `PureShot-macos.zip`（ad-hoc 签名）与 `macos-gui-smoke` 截图 artifact |
| `.app` 打包及可安装产物 | 打包日志与产物清单 | 已通过 | `macos-app` Job 产出 `PureShot.app` 与 zip artifact；未签名分发、未公证 |
| Developer ID 签名 | 凭据可用时的实际签名日志 | 待 CI | 待填写 |
| 公证与装订 | 凭据可用时的实际公证/装订日志 | 待 CI | 待填写 |
| 无开发工具的干净 Mac 上的 Gatekeeper 与启动体验 | 真实 Mac 分发验收记录 | 待真实 Mac | 待填写 |

签名、公证、CI 验证和真机验收必须分别记录，不能互相替代。
