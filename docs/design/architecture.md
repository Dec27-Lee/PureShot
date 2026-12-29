# 架构

> **阅读边界**：第 1 节描述以 Windows 壳为主的当前实现，阶段 1 零散共享层抽取已完成，后续抽取须有真实壳层或配置契约；第 2 节描述目标双平台架构。每批具体类型、签名、依赖边和文件边界由主会话先冻结，目标图不代替当前 workspace 事实或接口基线。各阶段的实际验证证据只记录在本地任务文档中。

## 1. 当前 Windows 实现

### 1.1 Workspace 分层

严格单向依赖，`pureshot-core` 是被所有 crate 依赖的基础层：

```text
pureshot-core        几何 / 颜色 / 像素帧 / 中性 Snap、QR DTO（禁止 Win32 依赖）
  ├── pureshot-ui        阶段 1 共享层：B1 已迁入 theme、render::surface、根 color_picker；B2 已迁入中性文本模型、测量 trait 和 size_editor；B2c 已迁入 caret 纯计算；B2d/B2e 已迁入选区胶囊与 tooltip 布局；B2f 已迁入马赛克模型与 BGRA 像素核；B2g 已迁入 canvas 纯几何簇
  ├── pureshot-platform   Win32 集成：热键、托盘、剪贴板、单实例、DPI、窗口枚举、PNG 保存
  ├── pureshot-capture    DXGI / GDI 抓屏与帧缓冲
  ├── pureshot-ocr        多引擎 OCR（Windows 原生 / MMojo 本地 / PP-OCR / AI 视觉）、二维码、翻译
  ├── pureshot-stitch     长截图拼接算法（纯函数）
  └── pureshot-recorder   Media Foundation MP4 / GIF 录屏编码
pureshot-app          Windows 壳及其余 UI：截图蒙层、标注画布、贴图、设置、历史、翻译窗、录屏 HUD、图片编辑器、更新器
```

`pureshot-app` 是 bin crate（二进制名 `pureshot`），其余 crate 是库。依赖方向不得反转；
平台相关代码集中在 `platform` / `capture` / `recorder` / `app` 的 Windows 模块中。B1 后，
`theme`、`render::surface` 和根 `color_picker` 的实现位于 `pureshot-ui`，app 通过兼容 re-export
保持既有调用路径；后续模块归属必须随实际迁移同步更新。B0 后，`CaptureSession` 使用 core 的
`SnapRegion`/`QrDetection`，原生 `SnapWindow` 和 HWND 仅留 Windows 壳，OCR 通过兼容 re-export
保留既有 QR API。B2 已完成 Windows 自动门禁：中性 `TextStyle`/`TextAlign`/`TextRun`、
`TextStyleSpec` 及仅测量的 `TextEngine` 位于 ui，DirectWrite/GDI 实现与 mask 光栅化留 app；
`size_editor` 已移入 ui 并通过 `Rc<dyn TextEngine>` 注入测量能力。B2c 又将 caret 的纯 mask
包围盒计算移入 ui，Windows wrapper、缓存及两套 fallback 留 app，同机旧/新探针输出仍逐字节相同。
B3 已将尺寸胶囊矩形计算移至 `session/layout.rs`，消除了 `session/layout → render` 反向边；
B2d 再将该纯布局移入 ui `layout`，B2e 将多消费者的 tooltip 纯度量移入同一模块，app 均保留
同签名 facade 和零大小 Windows adapter；真实 engine 的 PILL 及 tooltip 指标/原始宽度 bits
old/new 均逐行相同。B2f 将 `StrokeMode`/`MosaicEffect` 及马赛克 BGRA 像素核移入 ui `canvas`，
app 通过 re-export 保持软件/D2D 路径；14 组完整缓冲 old/new 相同，独立审查修复及 7 组变异反证通过。
B2g 将七个纯几何函数移入 ui `canvas::geometry`，app 通过兼容 re-export 保持既有调用；25 组探针记录
（含两组完整软件 BGRA）old/new 逐字节相同，新增 5 个绝对测试，11 组变异反证通过。
当前测试数量与 macOS CI 执行结果见 [`../runtime/build-and-verify.md`](../runtime/build-and-verify.md)，不在此处重复；清单仅含各批预期新增。B2g 后停止零散抽取；图片编辑器含马赛克时按
`frame_epoch`/`canvas_fp` 缓存完整合成帧，非马赛克保留原局部图块，独立复审及 6 组变异反证通过。
第 19 轮已完成单机 4K release characterization，确认全图重合成存在交互性能风险；第 20 轮私有 Blur
滑窗已落地，755 组旧/新完整 BGRA 一致、11 组变异均被永久测试捕获，最终复审无阻塞发现。同口径样本中
Blur strength=32 内容变化降至约 178–190 ms。第 21 轮行主序候选在 12/12 对比中更慢，已否决；第 22 轮
本地 app 副本测量显示离屏马赛克特效约 174–187 ms 为主导，拷贝与视口计算较小，因此不新增性能重写。
真实交互性能仍待验证，进程峰值不等于新增内存孤立测量。人工 DPI/IME/D2D/呈现及真实 macOS 验证仍未执行。

### 1.2 当前渲染管线

截图蒙层是「缓存底图 + 分层重绘」的增量渲染：

```text
MonitorCache
  ├── veiled_bgra   预压暗底图（每块显示器一份）
  └── snapshot      原始快照（零拷贝取高亮像素）
        ↓
Surface（BGRA 软件光栅，SDF 抗锯齿）
  或 canvas/d2d（Direct2D + DirectWrite 矢量/文字，极端环境回退软件）
        ↓
render_monitor_incremental —— 11 个图层按画家顺序合成：
  0 canvas         标注画布（items + draft + erasing 框）
  1 region         选区边框 / 8 点手柄 / 尺寸胶囊
  2 shape handles  活动图形、折线、箭头控点
  3 toolbar        主工具栏与下拉菜单
  4 style bar      二级样式条与滑块弹层
  5 ruler          像素标尺
  6 guide          快捷键提示卡
  7 magnifier      像素放大镜
  8 color picker   调色板
  9 size editor    尺寸/坐标内联编辑
 10 brush cursor   橡皮擦范围光标（圆环 + 准星）
```

每层有内容指纹（`LayerKey`），帧间只重绘「指纹变化 + 被脏区波及」的图层；
`incremental_render_matches_full_render_pixel_for_pixel` 用于检查增量与全量结果的相对一致性。
该测试不能单独证明 D2D、真实呈现层或未来 macOS 呈现路径正确，仍需相应的手工或真机验收。

### 1.3 当前标注模型

`AnnotationCanvas`（`crates/pureshot-app/src/canvas`）是标注的唯一状态源：

- `items`：已提交标注（`Annotation` 枚举：形状、画笔、箭头、折线、文字、水印、序号、马赛克）
- `draft` / `polyline_draft` / `editing_text` / `eraser_rect`：进行中的操作
- `undo_stack` / `redo_stack`：撤销重做
- 工具状态：`active_tool`（`ToolKind`）+ 各工具的参数（颜色、粗细、字号、马赛克强度、橡皮擦尺寸等）

交互入口在 `CaptureSession`（`session/`）：`on_mouse_move` / `on_left_down` / `on_left_up` 根据
`active_tool`、`drag`、命中测试分派到画布或选区；`session/layout.rs` 负责工具栏、样式条、弹层的布局与命中。

导出语义已统一：图片编辑器的 `export_frame` 先 `finish_draw` 再合成；截图 outcome 先 `crop_global`
选区、再以裁剪帧 bounds 为原点合成，并把 outcome 矩形更新为实际 clipped bounds，避免下游二次裁剪。
马赛克的 `clip` 同时限制写入和源像素，因此选区外内容不参与成品边缘的均值或模糊。

#### 当前新增标注工具的改动清单

1. `canvas/mod.rs`：新增 `ToolKind` 变体与画布状态、`begin_draw` / `update_draw` / `finish_draw` 分支
2. `canvas/mod.rs`：新增 `Annotation` 变体与 `render_fingerprint` / `hit_test` / 绘制入口
3. `canvas/draw.rs` + `canvas/d2d.rs`：软件与 D2D 两条绘制路径同时实现（或走公共路径）
4. `session/mod.rs`：`ToolbarAction::ALL`、样式条 `StyleWidget`、命中与快捷键
5. `session/layout.rs`：样式条布局与交互
6. `render/toolbar.rs`：工具栏/样式条绘制与 `collect_*_bounds`
7. `render/mod.rs`：如需要独立图层，增加 `LayerKey`、脏区收集与绘制
8. `render/mod.rs` 测试：追加该工具的增量/全量一致性步骤

阶段 1 迁移后，以上路径和模块归属必须随实际代码同步更新，不得提前改写成尚不存在的位置。

### 1.4 当前窗口与会话模型

每个功能窗口都是**独立 Win32 窗口 + 自绘 + 自己的消息循环**，模式一致：

| 窗口 | 模块 | 说明 |
| --- | --- | --- |
| 截图蒙层 | `overlay.rs` | 每块显示器一个覆盖窗；`CaptureSession` 持有选区、画布、光标、拖拽状态 |
| 贴图 | `pin.rs` | 置顶分层窗口，支持缩放/透明度/穿透/编辑 |
| 设置中心 | `settings_ui/` | 分页 + 控件树 + 下拉/滑块 |
| 历史 | `history_ui.rs` | 截图历史列表 |
| 区域录屏 | `record_ui/` | 工具栏 + HUD + 后台编码线程 |
| 翻译 | `translate_ui.rs` | 识别结果与译文对照 |
| 图片编辑器 | `image_editor/` | 长截图结果编辑、裁剪、标注；打开本地图片、拖放/粘贴导入、长图分割入口 |
| 长截图 | `stitch_ui.rs` | 滚动抓屏与拼接控制 |
| 长图分割 | `split_ui.rs` | 方向/等分/精确/网格、可编辑分割线与 PNG 子目录导出 |

主控制器 `AppController`（`main.rs`）持有托盘、全局热键、配置、历史与更新状态；
所有窗口通过 `PostMessage` / 共享状态与主控制器通信。

### 1.5 当前配置与持久化

`AppConfig`（`config.rs`）是零依赖手写 TOML，落盘 `%APPDATA%\PureShot\config.toml`；
截图历史 `HistoryStore`（TSV 索引 + PNG 帧；可编辑会话另存 `shot_<id>_raw.png` + `shot_<id>.anno`）落盘 `%APPDATA%\PureShot\history`；
活动贴图与最近关闭归档落盘 `%APPDATA%\PureShot\pins`（`index.tsv` + PNG，`closed/` 为关闭归档小环）。
共享纯模块：`pureshot-core::image_ops`（长图分割/网格切片）、`pureshot-core::frame`（PNG 压缩级别、BMP 编码）、
`pureshot-ui::canvas::session_io`（标注会话序列化与平移）、`pureshot-ui::canvas::frame_style`（成品圆角/边框/阴影）、
`pureshot-ui::selection_aspect`、`pureshot-ui::save_name`、`pureshot-ocr::text_format`（OCR 文本整理）。
录屏浮窗会绕过主程序内存副本直接写盘，主程序保存时必须走 `save_merging_record_prefs()`，
避免把录屏偏好（含两路音频增益）覆盖回旧值。

## 2. 目标双平台架构（尚未完全实施）

### 2.1 目标 crate 图

以下是目标设计，不是当前 workspace 清单。`pureshot-ui` 已建立并完成 B1/B0/B2/B2c/B2d/B2e/B2f/B2g 的 Windows 自动门禁，阶段 1 零散抽取已结束，后续共享模块须基于真实壳层或配置契约重新冻结；`pureshot-app-macos` 已建功能对齐的壳层（截图/标注/贴图/历史/长截图/OCR/翻译/录屏/图片编辑/设置/热键/菜单），macOS CI（`macos-pure-crates`、`macos-app`）已在 Actions 真实通过 160 个单测、GUI 截图自检与 `.app` 打包（run 51730016772），真机交互与权限验收未完成。双平台代码归属、任务设计检查清单与能力对照见 [`cross-platform.md`](cross-platform.md)。

```text
pureshot-core       纯几何、颜色、帧处理（保持纯逻辑）
pureshot-stitch     纯拼接算法（保持纯逻辑）
pureshot-ui         目标共享库：UI 状态/布局、标注模型、软件渲染、增量脏区、TextRun、中性事件
pureshot-platform   目标平台 facade：Windows/macOS 的剪贴板、热键、托盘、对话框、显示器、单实例、自启动等
pureshot-capture    目标抓屏 facade：DXGI/GDI ↔ ScreenCaptureKit；单帧与录屏流边界分开
pureshot-ocr        复用现有 OcrEngine；目标支持 Windows OCR ↔ Vision，HTTP 传输可替换
pureshot-recorder   GIF/LZW 等纯逻辑共享；MP4/音频后端后置
pureshot-app        Windows 壳层：HWND、wnd_proc、thread_local、Win32 事件与呈现
pureshot-app-macos  macOS 壳层（功能对齐）：NSApplication、NSWindow/NSPanel、NSStatusItem、AppKit 事件与呈现
```

主会话不得据目标图推断已经允许的公开类型、函数签名或依赖边；每批接口先冻结，冻结结果及接口变化应同步留档。

### 2.2 共享层禁区与依赖规则

- 目标 `pureshot-ui` 只保存共享 UI 模型和纯内存处理，不直接调用 Win32、不持有 `HWND`、不访问注册表，不依赖 Windows 专属命令；平台副作用只留在 facade 或平台壳层。
- `pureshot-core` 与 `pureshot-stitch` 保持纯逻辑；共享层不得反向依赖 Windows 或 macOS 壳层。
- macOS 依赖全部使用 target-specific dependencies；Windows 产物不得链接 AppKit、ScreenCaptureKit、Core Text。
- 不复制一份 `pureshot-app`，不引入 Skia/egui/Tauri，不设计通用跨平台 GUI 框架，不把 WndProc 与 NSWindow 强行统一成 trait。
- 叶子服务优先用 `cfg` facade；只有共享代码真正调用的边界才做 trait，避免为所有服务建立超前抽象。
- 阶段 1 的退出门包括：共享层无直接 Win32/HWND/注册表依赖，Windows 三件套、像素一致性、DPI/多屏冒烟、体积与启动检查均有实际证据。

### 2.3 七类目标契约（分批冻结与平台验证）

以下内容约束后续实现；每批以主会话的冻结记录为准，平台验证尚未通过。

| 契约 | 目标边界 | 验证重点 |
| --- | --- | --- |
| 坐标与显示器 | 保留现有 BGRA 物理像素渲染和每屏 overlay 模型，不在共享层一次性改成另一套逻辑坐标；壳层负责原生坐标 ↔ 共享坐标转换，明确原点方向、逻辑点/物理像素、每屏 scale、显示器标识和映射关系 | macOS 已实现多显示器枚举、AppKit↔Quartz 换算与主屏翻转基准；跨屏混合 DPI 单独设决策门，当前模型无法正确表达时先修坐标模型再继续 |
| 输入事件 | 共享层接收中性鼠标、键盘、修饰键和动作事件；Win32/macOS 壳层各自完成原生键码与窗口事件映射 | 选区拖拽、工具栏命中、快捷键、焦点与鼠标离开窗口行为一致 |
| 文字与 IME | 建立目标 `TextEngine`：测量、光栅化、绘制 `TextRun`；Windows 用 DirectWrite/GDI，macOS 用 Core Text；文本编辑和 IME 属于壳层，macOS 使用 `NSTextInputClient` 或等效 AppKit 输入承载 | 中英文混排测量、字体回退、中文输入、选区与命中框一致 |
| 渲染与呈现 | 共享软件 BGRA Surface、标注模型和增量脏区；Direct2D 只留 Windows 加速路径，macOS 目标使用 Core Graphics/CALayer 呈现 | 增量渲染与全量渲染像素一致；Retina 首帧、拖拽和缩放需实际验收，相对像素测试不替代真实呈现验证 |
| 抓屏 | 单帧与连续流分开设计；Windows 保留 DXGI/GDI 及回退；macOS 单帧走 ScreenCaptureKit（`SCScreenshotManager`，CoreGraphics 兜底），录屏走 `AVCaptureScreenInput` | 截图像素、光标合成、黑帧/失败处理、多显示器数据传入方式 |
| 配置与持久化 | 纯配置模型/TOML 与注册表、文件 IO、自启动分离；Windows `%APPDATA%` 与 macOS Application Support 分别由平台 store 处理，保留旧配置迁移 | 配置往返、默认值、旧配置兼容、平台副作用不泄漏进共享层 |
| 其他平台服务 | 剪贴板、热键、托盘、对话框、显示器枚举、单实例、自启动优先 `cfg` facade；OCR 复用 `OcrEngine`，HTTP 建立传输边界；录屏 `Mp4Writer`/音频后端后置 | Windows/macOS 实现可替换，且不会为了统一接口增加不必要的间接层 |

### 2.4 目标垂直切片与 macOS 能力边界

- 阶段 1 先按垂直切片建立目标共享层，迁移几何、icons/theme/surface、canvas、session、render 和配置模型，并保持 Windows 行为不回退。
- 阶段 4 再用「高亮预设」和「标签（Text 样式）」分别验证渲染/alpha、全局颜色隔离、TextEngine、IME、文字测量和命中边界；其余飞书功能在阶段 5 分批对齐。
- **macOS 首批垂直切片（已实施）**：最低 macOS 14.0；菜单栏常驻（`LSUIElement`）；Carbon 全局热键；TCC 屏幕录制权限引导；ScreenCaptureKit 单帧抓屏（CG 兜底）；Retina 覆盖层；区域与顶层窗口选区；矩形、椭圆、箭头、画笔、文字、马赛克及撤销/重做；剪贴板 PNG；`NSSavePanel` 保存；基础设置；macOS CI 构建与 `.app` 打包。
- **后续批次（已在同一实验版壳层实施）**：元素吸附与窗口截图、完整标注工具栏与属性行、贴图、历史、完整设置页与主题、长截图、录屏与结果窗口（预览/裁剪导出）、Vision OCR、OpenAI 兼容翻译、图片编辑器（标注/框选裁剪/条带裁切）、GitHub Releases 更新检查。跨屏混合 DPI 与摄像头画中画仍在外。
- 以上能力均已通过 macOS CI 的 160 个单测与 GUI 自检（run 51730016772），并完成两轮代码审查修复；**真实 Mac 上的交互、TCC 授权与 Gatekeeper 验收仍未完成**，对外只能标注「实验版／待真机验收」。

### 2.5 完成与验证状态定义

以下仅定义允许使用的状态，不代表当前已经达到任何一项。

| 状态 | 只有具备以下证据才可标记 |
| --- | --- |
| 开发完成 | 共享层与对应平台壳层代码、测试和文档已完成，Windows 回归实际通过 |
| CI 验证完成 | macOS runner 的编译、链接、测试、打包均有真实执行日志并产出可安装产物；签名/公证仅在凭据可用且实际执行成功时单独声称完成 |
| 真机验收完成 | 真实 Mac 上通过权限、Retina、IME、热键、剪贴板、性能和 Gatekeeper 清单，并保留验收记录 |
| 实验版／待真机验收 | 没有真实 Mac 验收时允许使用的最高状态，不得标记为稳定支持或发布完成 |
| 外部阻塞 | 真实 Mac、签名/公证凭据、Actions 执行权限或产品决策缺失时，精确记录所需输入，不得把阻塞项写成通过 |
