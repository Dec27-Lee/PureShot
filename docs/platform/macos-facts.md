# macOS 事实与待验证项

> **本文区分已登记证据与待验证项。** 已登记：macOS CI 的真实编译、`--self-test`（PNG 编码、剪贴板往返）与 `.app` 打包（Actions run 51273203749 / 51276299873）。其余「待填写」表示尚无证据，不得预先改成「通过」；Apple 文档、目标选型和调研结论只能作为设计输入，不能包装成本机实测。

## 0. 当前实现状态（2026-12-24）

- `crates/pureshot-app-macos` 在截图 MVP 之上新增（均通过 Windows 本机 `aarch64-apple-darwin`
  交叉 check/clippy，尚未在 macOS 上运行）：
  - `config_store.rs`：Application Support 配置目录、原子写入、旧配置迁移（5 个单测待 macOS 执行）。
  - `hotkey.rs`：Carbon `RegisterEventHotKey` 注册/注销、事件回调、热键字符串解析（8 个单测待执行）。
  - `menu.rs`：`NSStatusItem` 菜单（截图/贴图/历史/设置/权限/退出），channel 投递动作。
  - `render/`：BGRA 软件位图、CGImage 往返、Core Text 字体栈探测/测量/绘制（15 个单测待执行）。
  - `annotation.rs`：标注编辑器（矩形/椭圆/直线/箭头/高亮/马赛克/文字/序号、撤销重做，18 个单测待执行）。
  - `pin.rs`：贴图窗口（拖动/滚轮缩放/双击或 Esc 关闭/多窗口层叠，3 个单测待执行）。
  - `history.rs`：截图历史（PNG 落盘、最多 50 条清理、原生列表窗口，3 个单测待执行）。
  - `ocr.rs`：Vision 同步 OCR（zh-Hans/en-US、版面排序拼接，3 个单测待执行）。
  - `translate.rs`：OpenAI 兼容翻译（手工 JSON 构建/解析、同步 POST、`translate_*` 配置读取）。
  - `overlay.rs`：选区 + 标注 + 12 按钮工具栏（数字键 1–8 快捷键等价）。
  - 共享层 `pureshot-ui::config`：`AnnotationPrefs`、主题色解析、TOML 转义、枚举键名、数值 clamp。
  - `display.rs`：多显示器枚举与坐标（3 个单测待执行）；`capture.rs` 支持按显示器/矩形抓取，
    ScreenCaptureKit 因缺少 `block2`/`dispatch2` 直接依赖暂为显式回退。
  - `settings.rs`：设置窗口骨架（通用/保存/快捷键/关于，仅展示）。
  - `overlay.rs`：接入标注编辑器（选区拖拽 + 标注绘制 + 复制/保存渲染标注 + Cmd+Z 撤销）。
  - `app.rs`：接入 StatusMenu + NSTimer 轮询、Carbon 热键 `Cmd+Shift+A`、启动读取配置。
- **未执行**：真实 Mac 上的菜单点按、覆盖窗键盘焦点、TCC 授权后的实际截图、标注交互与渲染质量、
  热键真实触发、剪贴板/保存面板与其他应用互操作、Gatekeeper、多显示器、设置窗口渲染。
- 标准 GitHub-hosted macOS runner（2026-12 核对）：`macos-15` / `macos-26` 为 arm64（M1，3 核 / 7 GB 内存），`macos-15-intel` / `macos-26-intel` 为 Intel；官方列表已不再包含 `macos-14`，CI 已改用 `macos-15`。公共仓库的标准 runner 分钟免费。
- `pureshot-macos --self-test` 可在无屏幕权限的情况下验证 AppKit/CoreGraphics 链接、PNG 编码与剪贴板；CI 上 `CGPreflightScreenCaptureAccess` 返回 true，但仍不覆盖交互。
- MVP 抓屏暂用 `CGDisplayCreateImage`（macOS 14 起弃用但可用）；`SCScreenshotManager` 仍需补充
  `block2`/`dispatch2` 依赖后才能接入。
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
| 跨屏混合 DPI 是否需要修改坐标模型（MVP 不前置） | 混合 DPI 决策门记录 | 待真实 Mac | 待填写 |

## 2. 抓屏与权限

| 待验证项 | 所需证据 | 证据状态 | 实际结果与证据位置 |
| --- | --- | --- | --- |
| `SCScreenshotManager` 单帧抓屏及 CGImage → BGRA 转换 | 抓屏 spike 的输入/输出与像素核对 | 待 spike | 待填写 |
| `CGDisplayCreateImage`（MVP 临时路径）在 macOS 14/15 的实际输出与弃用影响 | 真实 Mac 抓屏结果与系统版本记录 | 待真实 Mac | 待填写 |
| 光标合成、黑帧/失败处理及多显示器数据传入 | 异常与多显示器探针记录 | 待 spike | 待填写 |
| macOS 抓屏代码的编译、链接和非交互测试 | macOS runner 日志 | 已通过 | `macos-app` Job（run 51273203749 / 51276299873）：编译、链接、`--self-test` 通过；实际抓屏画面仍需真机 |
| TCC 首次授权、授权后重启及失败恢复 | 真实 Mac 权限验收记录 | 待真实 Mac | 待填写 |

## 3. AppKit 窗口、热键与输入事件

| 待验证项 | 所需证据 | 证据状态 | 实际结果与证据位置 |
| --- | --- | --- | --- |
| `NSWindow`/`NSPanel` 覆盖层、窗口层级与点击穿透 | AppKit spike 记录 | 待 spike | 待填写 |
| 原生鼠标、键盘、修饰键到中性事件的映射 | 事件映射探针及边界用例 | 待 spike | 待填写 |
| 菜单栏常驻（`LSUIElement`）与 `NSStatusItem` 行为 | 菜单栏 spike 记录 | 待 spike | 待填写 |
| Carbon 全局热键在真实用户会话中的注册、触发与冲突 | 真实 Mac 热键验收记录 | 待真实 Mac | 待填写 |
| 选区拖拽、焦点及鼠标离开窗口行为 | 真实 Mac 交互验收记录 | 待真实 Mac | 待填写 |

## 4. 文字、IME 与渲染呈现

| 待验证项 | 所需证据 | 证据状态 | 实际结果与证据位置 |
| --- | --- | --- | --- |
| Core Text 测量、光栅化与 `TextRun` 绘制 | 文字 spike 及中英文混排结果 | 待 spike | 待填写 |
| 字体回退、选区与命中框一致性 | 混排和字体替换探针记录 | 待 spike | 待填写 |
| 中文 IME、`NSTextInputClient` 或等效输入承载 | 真实 Mac 中文输入验收记录 | 待真实 Mac | 待填写 |
| 共享 BGRA Surface 到 Core Graphics/CALayer 的呈现 | 呈现 spike 与像素核对 | 待 spike | 待填写 |
| 增量渲染与全量渲染的非交互像素一致性 | macOS CI 测试日志 | 待 CI | 待填写 |
| Retina 首帧、拖拽、缩放及高分辨率呈现性能 | 真实 Mac 性能验收记录，不预设未经批准的数值阈值 | 待真实 Mac | 待填写 |

## 5. 剪贴板、保存与配置持久化

| 待验证项 | 所需证据 | 证据状态 | 实际结果与证据位置 |
| --- | --- | --- | --- |
| `NSPasteboard` 写 PNG/TIFF 及与其他应用互操作 | 真实 Mac 剪贴板验收记录 | 待真实 Mac | 待填写 |
| `NSSavePanel` 保存流程与异常取消 | 真实 Mac 保存验收记录 | 待真实 Mac | 待填写 |
| 纯配置模型、默认值与 TOML 往返 | macOS 非交互测试日志 | 待 CI | 待填写 |
| Application Support 平台 store、文件 IO 及旧配置迁移 | 平台 store spike 与兼容性记录 | 待 spike | 待填写 |

## 6. 后置平台服务（不属于 macOS MVP 前置）

| 待验证项 | 所需证据 | 证据状态 | 实际结果与证据位置 |
| --- | --- | --- | --- |
| Vision OCR 与现有 `OcrEngine` 的边界 | 后续垂直切片的 spike／测试证据 | 待 spike | 待填写 |
| HTTP 传输边界及 macOS 实现 | 后续垂直切片的非交互测试证据 | 待 CI | 待填写 |
| 录屏流、MP4/音频后端 | 后续垂直切片的 spike 与真机记录 | 待 spike | 待填写 |
| 长截图所需辅助功能或手动滚动流程 | 后续垂直切片的真机记录 | 待真实 Mac | 待填写 |
| macOS 更新器与 app bundle 更新流程 | 后续发布硬化的真实执行证据 | 待真实 Mac | 待填写 |

以上后置项不得因模板存在而被描述为 MVP 已支持。

## 7. 构建、打包、签名与分发

| 待验证项 | 所需证据 | 证据状态 | 实际结果与证据位置 |
| --- | --- | --- | --- |
| macOS fmt、clippy、test 和 release 编译、链接 | macOS runner 日志 | 已通过 | `macos-pure-crates`（run 51273203749）与 `macos-app` 均 success |
| `macos-app` Job 构建 MVP、打包 `.app` 并上传 zip | Actions 实际运行日志与产物 | 已通过 | run 51273203749 / 51276299873 产出 `PureShot-macos.zip`（ad-hoc 签名） |
| `.app` 打包及可安装产物 | 打包日志与产物清单 | 已通过 | `macos-app` Job 产出 `PureShot.app` 与 zip artifact；未签名分发、未公证 |
| Developer ID 签名 | 凭据可用时的实际签名日志 | 待 CI | 待填写 |
| 公证与装订 | 凭据可用时的实际公证/装订日志 | 待 CI | 待填写 |
| 无开发工具的干净 Mac 上的 Gatekeeper 与启动体验 | 真实 Mac 分发验收记录 | 待真实 Mac | 待填写 |

签名、公证、CI 验证和真机验收必须分别记录，不能互相替代。
