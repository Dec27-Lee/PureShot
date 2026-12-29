# 双平台开发与兼容约定

> 读者：维护者。写代码、评审代码、设计任务方案前读本文。
> 当前状态：**Windows 是正式支持平台**；**macOS 是实验版**——壳层已按 Windows 功能面对齐（截图/标注/贴图/历史/长截图/OCR/翻译/录屏/图片编辑/设置/热键/菜单），macOS CI 已真实通过 160 个单测、GUI 截图自检与 `.app` 打包（run 51730016772），但真机交互、TCC 授权与 Gatekeeper 未验收，不得写成稳定支持。

## 1. 一句话原则

**共享层只放纯逻辑；平台差异只留在 facade 或壳层；每个任务在技术设计阶段先回答「双平台影响」。**

## 2. crate 归属

| crate | 放什么 | 禁止 |
| --- | --- | --- |
| `pureshot-core` | 几何、颜色、像素缓冲 | Win32 / AppKit / 文件 IO / 注册表 |
| `pureshot-stitch` | 长截图拼接算法 | 平台 API |
| `pureshot-ui` | UI 状态与布局、标注模型、软件渲染、增量脏区 | Win32、`HWND`、注册表、AppKit、平台副作用 |
| `pureshot-platform` | 平台 facade：热键、剪贴板、托盘、对话框、显示器、单实例、自启动 | 被共享层反向依赖 |
| `pureshot-capture` | 抓屏 facade：Windows DXGI/GDI；macOS 目标 ScreenCaptureKit | 把平台类型泄漏进共享层 |
| `pureshot-recorder` | 媒体编解码 facade：Windows Media Foundation | 同上 |
| `pureshot-ocr` | OCR 与翻译 | 同上 |
| `pureshot-app` | Windows 壳层：Win32 窗口、消息循环、D2D 呈现、配置持久化 | 被其他 crate 依赖 |
| `pureshot-app-macos` | macOS 壳层：`NSApplication`/`NSWindow`、Core Graphics、PNG | 被其他 crate 依赖 |

依赖方向（当前）：`core` ← `ui` ← `app`；`core` ← platform/capture/ocr/stitch/recorder ← `app`。
`app-macos` 在 macOS 目标下依赖 workspace 内的 `pureshot-core`、`pureshot-stitch`、`pureshot-ui`（共享纯模块与标注模型）；其余平台 facade 暂未接入，后续按垂直切片推进。

## 3. 写代码时的硬性规则

1. `#[cfg(target_os = ...)]` 只出现在 facade 与两个壳层；共享 crate 内不写平台分支。
2. 平台依赖放 `[target.'cfg(target_os = "macos")'.dependencies]`；Windows 产物不得链接 AppKit、ScreenCaptureKit、Core Text。
3. 共享层不得持有窗口句柄、不得访问注册表、不得直接产生平台副作用（写剪贴板、注册热键、开窗口）。
4. 不引入跨平台 GUI 框架（Skia/egui/Tauri 等）和重型依赖；两侧都优先系统框架：Windows 用 Win32/D2D/DWrite/MF，macOS 用 AppKit/Core Graphics/ScreenCaptureKit。
5. 同一功能在两侧各自实现窗口与事件，不强行统一 `WndProc` 与 `NSWindow`。
6. 新增公共类型、签名、依赖边先冻结再并行开发；macOS 壳层接入共享层按垂直切片推进。
7. 非 macOS 目标下 `pureshot-app-macos` 必须仍能编译（当前为空 `main`），不得让 `cargo check --workspace` 在 Windows 上失败。

## 4. 任务设计必须回答的双平台问题

写任务文档「技术设计」小节时逐条回答（可简写，不能缺）：

1. **影响面**：改哪些 crate？是否触碰共享层接口或公共类型？
2. **Windows 行为**：改完 Windows 上是什么表现？需要回归哪些交互？
3. **macOS 行为**：macOS 上是已实现、未实现、还是不适用？未实现时是 `cfg` 跳过还是空实现？
4. **构建不红**：改动会不会让 macOS 侧（`cargo check --target aarch64-apple-darwin`、`macos-app` CI）编译失败？
5. **依赖与体积**：是否新增 target-specific 依赖？对 Windows exe 体积与 macOS `.app` 的影响？
6. **验证层级**：本机类型检查 / macOS CI / 真机验收各做到哪一层？没有证据的部分如何标注？
7. **文档同步**：需要更新 `architecture.md` 契约、`macos-facts.md` 状态、README 平台支持、CHANGELOG 中的哪些？

合格示例：

> 影响 `pureshot-recorder` 与 `pureshot-app`，共享层接口不变。Windows：剪辑导出改 NV12 直通，回归导出正确性与速度。macOS：本项不适用（该导出后端仅 Windows 使用，`app-macos` 用自己的 `AVAssetExportSession`，不引用此路径）。验证：Windows 三件套 + release 体积；macOS 仅 `cargo check --target aarch64-apple-darwin`。文档：`win32-facts.md` 补 Media Foundation 交错事实。

## 5. 平台能力对照（当前状态）

| 能力 | Windows | macOS |
| --- | --- | --- |
| 截图（区域 / 窗口 / 元素吸附） | 完整 | 区域（跟随鼠标所在屏）+ 窗口级 + 窗口悬停高亮与边缘吸附；抓屏 SCK 优先、CG 兜底 |
| 复制 / 保存 PNG | 完整 | 已实现（含标注合成、自动保存与文件名模板） |
| 标注（矩形、箭头、文字、马赛克等） | 完整 | 全套：矩形/椭圆/线/箭头/高亮/马赛克/文字/序号 + 属性面板 + 橡皮擦 + 工具栏 + 撤销重做 |
| 贴图、截图历史 | 完整 | 贴图窗口与截图历史（按配置 `history_limit` 清理/列表）已实现 |
| 长截图 | 完整 | 滚动采集 + 共享拼接已实现（需辅助功能授权） |
| OCR 与翻译 | 完整 | Vision OCR 与 OpenAI 兼容翻译已实现 |
| 录屏 | 完整 | AVCapture 全屏/区域录制 + 结果窗口（预览、起止裁剪导出） |
| 图片编辑 | 完整 | 打开图片、标注、框选裁剪（8 向控点）、条带裁切、撤销（12 步） |
| 更新检查 | 完整 | GitHub Releases 检查 + 打开发布页 |
| 全局热键 | 完整（`RegisterHotKey`） | Carbon `Cmd+Shift+A` 已实现 |
| 设置中心 | 完整 | 五页可读写（外观/延迟/历史、保存、快捷键、翻译、关于）+ 主题 |
| 配置存储 | 完整（`%APPDATA%`） | Application Support 原子写 + 迁移 + 合并写（保留 Windows 键） |
| CI | `windows-build`：三件套 + release + 产物 | `macos-pure-crates` + `macos-app` + GUI smoke 截图 artifact |
| 证据状态 | 本机实测 + CI | CI 实跑 160 个 macOS 单测 0 失败（run 51730016772）、GUI 截图自检 PASS；真机交互、权限、Gatekeeper 待验收 |

更新此表以 `docs/tasks/INDEX.md` 与任务文档的实际验收结论为准，不得把计划写成能力。

## 6. 验证矩阵

| 改动类型 | 本机必须 | CI | 真机 |
| --- | --- | --- | --- |
| 纯 Windows 功能 | fmt / clippy / test / release + 交互回归 | `windows-build` | — |
| 共享层（`core`/`ui`/`stitch`） | Windows 三件套不回归 | `windows-build` + `macos-pure-crates` | — |
| macOS 壳层 | `cargo clippy -p pureshot-app-macos --target aarch64-apple-darwin --all-targets -- -D warnings` | `macos-app` | 按 [`macos-mvp-test.md`](../runtime/macos-mvp-test.md) |
| 文档 / 版本号 | `cargo fmt --all -- --check`、`cargo check` | 视改动而定 | — |

本机 `cargo check --target aarch64-apple-darwin` 只证明类型可编译，不证明链接、运行或权限行为；不得用它替代 macOS CI 或真机结论。

## 7. 常见反模式

- 把 macOS 计划、CI 通过或交叉 `cargo check` 写成「已支持 macOS」。
- 在 `pureshot-core` / `pureshot-ui` 里 `use windows::...` 或持有 `HWND`。
- 用 `#[cfg(windows)]` 包住共享类型，导致 macOS 侧缺少定义而编译失败。
- 为 macOS 引入跨平台 GUI 框架或重型异步运行时，破坏体积与「系统 API 优先」。
- 只跑 Windows 本机检查就合并会让 macOS 构建变红的改动。
- 把 ad-hoc 签名、未公证的 `.app` 当作可分发正式版本。

## 8. 相关文档

- 五条原则与证据边界：[`principles.md`](principles.md)
- 目标 crate 图与七类契约：[`architecture.md`](architecture.md)
- 构建、门禁与 CI 状态：[`../runtime/build-and-verify.md`](../runtime/build-and-verify.md)
- Windows 实测事实：[`../platform/win32-facts.md`](../platform/win32-facts.md)
- macOS 待验证项与证据：[`../platform/macos-facts.md`](../platform/macos-facts.md)
- macOS 真机验收步骤：[`../runtime/macos-mvp-test.md`](../runtime/macos-mvp-test.md)
