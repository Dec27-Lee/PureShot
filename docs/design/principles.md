# 五条原则

违反任意一条，都会让「单文件、2 MB、秒开」的产品定位或双平台架构边界受损。判断取舍时先对照这五条。
以下同时区分当前 Windows 实现和目标双平台架构；目标项按阶段实施，未实际验证的能力不得被解读为已经支持或已经通过验证。

## 1. 单文件轻量

当前 Windows 发布物是**一个 `pureshot.exe`**：无安装器、无运行时、无外部资源目录。
目标 macOS 形态是后续阶段验证的 `.app` 打包与分发，不代表 `.app`、安装包或发布链路已经存在。
不得引入 GUI 框架（Skia / egui / iced / tauri / slint）、WebView、脚本运行时，不设计通用跨平台 GUI 框架，也不复制一份 `pureshot-app`。

**违反后果**：安装/部署成本回归，体积失控，启动变慢，维护面失控。

## 2. 系统 API 优先与共享层纯逻辑

当前 Windows 能用系统自带组件完成的，不引第三方库：

| 能力 | 当前 Windows 系统 API |
| --- | --- |
| 抓屏 | DXGI Desktop Duplication / GDI |
| 渲染 | Direct2D / DirectWrite / GDI |
| 视频编码 | Media Foundation |
| OCR | Windows.Media.Ocr（另有可选引擎见 runtime 文档） |
| 网络 | WinHttp |
| 配置/哈希 | 手写 TOML、手写 SHA-256 |

目标 macOS 同样优先系统框架，例如 ScreenCaptureKit、Core Graphics/CALayer、Core Text、NSPasteboard；这些只是目标选型，实际行为必须写入 macOS 平台事实并附证据，不能照文档猜。

目标共享层只保留纯 UI 模型、标注、布局、软件渲染和纯内存数据处理：

- `pureshot-ui` 不直接调用 Win32、不持有 `HWND`、不访问注册表，平台副作用只留在 facade 或壳层。
- macOS 依赖全部使用 target-specific dependencies，Windows 产物不链接 AppKit、ScreenCaptureKit、Core Text。
- 叶子服务优先 `cfg` facade；只有共享代码真正调用的边界才建立 trait，不把 WndProc 与 NSWindow 强行统一。
- 确需新增依赖时，先写清「为什么系统 API 做不到」与体积增量，再动手。

**违反后果**：体积与启动时间被依赖绑架，升级供应链风险上升，平台副作用泄漏进共享层。

## 3. 启动路径零初始化

当前 Windows 的 `main` / `run_app` 只做：单实例锁 → 读配置 → 注册热键 → 托盘 → 消息循环。
禁止在启动路径做网络请求、OCR 初始化、字体枚举、大文件 IO；重资源一律在首次使用时懒加载，
并在进入托盘空闲态时回收（见 `runtime-behaviors.md`）。

目标 Windows/macOS 双壳都必须遵守同一 invariant；目标 macOS 壳层尚未实现，其启动流程和性能尚未验证，不能据此推断已经达标。

**违反后果**：冷启动从「瞬间」退化为「几秒」，托盘或菜单栏常驻体验崩坏。

## 4. 体积预算

当前 Windows release 产物目标 **2 MB 级**；超过 3 MB 必须先评估并说明原因。
`opt-level = "z"` + fat LTO + strip 是基线；`panic = "unwind"` 为当前配置——窗口过程在外层用
`catch_unwind` 兜底，单个绘制缺陷只记录日志并跳过本次绘制，不再整进程闪退（代价是展开表，
实测约 +736 KB）。不得为了局部性能全局关闭 LTO/strip，也不得在没有 catch_unwind 兜底的情况下
改回 `panic = "abort"`。

目标双平台改动必须检查 Windows exe 体积与启动路径是否回退，并保证 macOS 依赖不会被链接进 Windows 产物。
macOS `.app` 的体积统计口径和正式阈值留待阶段 2 构建链验证后确定，不把调研中的警告线或性能数字直接当作已批准门禁。

**违反后果**：「轻量」定位失效，下载与更新成本上升。

## 5. 平台事实与渲染证据可追溯

当前 Win32、DPI、媒体、OCR 的行为以 [`../platform/win32-facts.md`](../platform/win32-facts.md) 的记录为准。
目标 macOS 事实使用 [`../platform/macos-facts.md`](../platform/macos-facts.md)，并明确区分：

- **待 spike／spike 证据**：只能证明该次探针实际覆盖的行为，Apple 文档或调研不能冒充本机实测。
- **待 CI／CI 证据**：只能证明 macOS runner 实际执行过的编译、链接、非交互测试和打包，不能替代交互与真机验收。
- **待真实 Mac／真机证据**：TCC、Retina、真实显示、中文 IME、全局热键、剪贴板互操作、呈现性能和 Gatekeeper 等必须保留真实 Mac 验收记录。

渲染改动必须保持增量脏区与全量渲染像素一致（`incremental_render_matches_full_render_pixel_for_pixel`）。
该测试是相对一致性检查，不能单独证明 D2D、真实呈现层或 macOS 呈现正确，仍需手工或真机证据。
发现新事实写回对应平台文档，不散落在代码注释或对话里；过程证据写本地任务文档。

**违反后果**：同一个坑在不同模块反复踩，修复成本翻倍，未经证据验证的平台能力被误宣称为已支持。
