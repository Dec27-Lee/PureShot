# 20261218-dec27lee-PFAVLFPM 飞书对齐与架构优化方案

- **任务 ID**：20261218-dec27lee-PFAVLFPM
- **任务名**：飞书对齐与架构优化方案
- **创建人**：Dec27-Lee
- **创建时间**：2026-12-18 23:59:00
- **最后更新人**：Dec27-Lee
- **更新时间**：2026-12-21 18:05:48
- **相关材料**：
  - 任务索引：`INDEX.md`（仅本地保留）
  - 参考台账：[`../../reference/comparable-projects.md`](../../reference/comparable-projects.md)

## 需求描述

为 PureShot 确定一套可连续执行的双平台开发方案（**当前只定方案，不开发**），范围与顺序调整为：

1. **先定架构与仓库规范**：固定共享层、平台壳层、坐标/事件/文本/配置契约、测试门禁、文档分工和提交流程。
2. **再做 macOS MVP 垂直切片**：Windows 行为不回退；macOS 先实现热键截图、选区、基础标注、复制/保存，Retina 单屏可用。
3. **用少量飞书功能验证架构**：默认先做「高亮预设」和「标签（Text 样式）」，分别验证渲染/alpha 与文字/IME/命中边界。
4. **最后批量对齐飞书**：通过垂直切片证明边界可用后，再按模块分批实施其余 P0/P1 功能，避免大爆炸式重构和完整功能提前对齐。

**评估口径**：只评估技术可行性、代码复用边界、架构影响、风险与实施方案，不作人日、工期或开发成本估算；优先级按用户价值、可行性和架构契合度确定。

验收：形成可执行的定稿技术设计、分阶段实施计划、并行子代理分工、自动继续规则与明确完成门；本轮不写业务代码，不启动开发子代理。

## 定稿技术设计（后续执行以本节为准）

> 本节与下方「实施计划」是当前执行基准。本文后面的「技术设计与调研方向（过程记录）」「调研结论」「调研方案汇总」及早期工作分解保留为调研证据；若范围、顺序或抽象方式冲突，一律以本节和定稿实施计划为准。

### 1. 目标架构

```text
pureshot-core       纯几何、颜色、帧处理（保持纯逻辑）
pureshot-stitch     纯拼接算法（保持纯逻辑）
pureshot-ui         新增共享库：UI 状态/布局、标注模型、软件渲染、增量脏区、TextRun、中性事件
pureshot-platform   平台 facade：Windows/macOS 的剪贴板、热键、托盘、对话框、显示器、单实例、自启动等
pureshot-capture    抓屏 facade：DXGI/GDI ↔ ScreenCaptureKit；单帧与录屏流边界分开
pureshot-ocr        复用现有 OcrEngine；Windows OCR ↔ Vision，HTTP 传输可替换
pureshot-recorder   GIF/LZW 等纯逻辑共享；MP4/音频后端后置
pureshot-app        Windows 壳层：HWND、wnd_proc、thread_local、Win32 事件与呈现
pureshot-app-macos  新增 macOS 壳层：NSApplication、NSWindow/NSPanel、NSStatusItem、AppKit 事件与呈现
```

- 共享 `pureshot-ui` **不直接调用 Win32、不持有 `HWND`、不访问注册表，不依赖 Windows 专属命令**；平台副作用只留在 facade 或壳层。
- macOS 依赖全部使用 target-specific dependencies，Windows 产物不链接 AppKit、ScreenCaptureKit、Core Text。
- 不复制一份 `pureshot-app`，不引入 Skia/egui/Tauri，不设计通用跨平台 GUI 框架，不把 WndProc 与 NSWindow 强行统一成 trait。
- 叶子服务优先用 `cfg` facade；只有共享代码真正调用的边界才做 trait，避免为所有服务建立超前抽象。

### 2. 必须固定的契约

| 契约 | 定稿方案 | 验证重点 |
| --- | --- | --- |
| 坐标与显示器 | MVP 先保留现有 BGRA 物理像素渲染和每屏 overlay 模型，不在共享层一次性改成另一套逻辑坐标；壳层负责原生坐标 ↔ 共享坐标转换，明确原点方向、逻辑点/物理像素、每屏 scale、显示器标识和映射关系 | macOS spike 实测 bottom-left 点坐标、`backingScaleFactor`、CGImage 像素尺寸与覆盖窗坐标；跨屏混合 DPI 单独设决策门，当前模型无法正确表达时先修坐标模型再继续 |
| 输入事件 | 共享层接收中性鼠标、键盘、修饰键和动作事件；Win32/macOS 壳层各自完成原生键码与窗口事件映射 | 选区拖拽、工具栏命中、快捷键、焦点与鼠标离开窗口行为一致 |
| 文字与 IME | 建立 `TextEngine`：测量、光栅化、绘制 `TextRun`；Windows 用 DirectWrite/GDI，macOS 用 Core Text；文本编辑和 IME 属于壳层，macOS 使用 `NSTextInputClient` 或等效 AppKit 输入承载 | 中英文混排测量、字体回退、中文输入、选区与命中框一致 |
| 渲染与呈现 | 共享软件 BGRA Surface、标注模型和增量脏区；Direct2D 只留 Windows 加速路径，macOS 用 Core Graphics/CALayer 呈现 | 增量渲染与全量渲染像素一致；Retina 首帧、拖拽和缩放无明显卡顿 |
| 抓屏 | 单帧与连续流分开设计；Windows 保留 DXGI/GDI 及回退，macOS MVP 用 `SCScreenshotManager`，录屏流后置 | 截图像素、光标合成、黑帧/失败处理、多显示器数据传入方式 |
| 配置与持久化 | 纯配置模型/TOML 与注册表、文件 IO、自启动分离；Windows `%APPDATA%` 与 macOS Application Support 分别由平台 store 处理，保留旧配置迁移 | 配置往返、默认值、旧配置兼容、平台副作用不泄漏进共享层 |
| 其他平台服务 | 剪贴板、热键、托盘、对话框、显示器枚举、单实例、自启动优先 `cfg` facade；OCR 复用 `OcrEngine`，HTTP 建立传输边界；录屏 `Mp4Writer`/音频后端后置 | Windows/macOS 实现可替换，且不会为了统一接口增加不必要的间接层 |

### 3. macOS MVP 范围与完成定义

**纳入 MVP**：最低 macOS 14.0；菜单栏常驻（`LSUIElement`）；Carbon 全局热键；TCC 屏幕录制权限引导；`SCScreenshotManager` 单帧抓屏；Retina 单屏覆盖层；区域与顶层窗口选区；矩形、椭圆、箭头、画笔、文字、马赛克及撤销/重做；剪贴板 PNG/TIFF；`NSSavePanel` 保存；基础设置；macOS CI 构建与 `.app` 打包。

**不纳入 MVP 前置**：贴图、历史、完整设置页、长截图、录屏、OCR、翻译、图片编辑器、更新器、跨屏混合 DPI、摄像头画中画。需要这些能力时再按独立垂直切片扩展，不提前把全部平台服务抽象完。

**完成状态分三级**：
1. **开发完成**：共享层与 macOS 壳层代码、测试和文档已完成，Windows 回归通过。
2. **CI 验证完成**：macOS runner 编译、链接、测试、打包通过，并产出可安装产物；签名/公证仅在凭据可用时声称完成。
3. **真机验收完成**：真实 Mac 上通过权限、Retina、IME、热键、剪贴板、性能和 Gatekeeper 清单。没有真实 Mac 时只能标记「实验版／待真机验收」，不能标记稳定支持或发布完成。

### 4. 仓库规范与文档落点

| 文件 | 启动后需要固化的内容 |
| --- | --- |
| `docs/design/architecture.md` | 目标 crate 图、依赖方向、共享层禁区、坐标/事件/文本/渲染契约、垂直切片边界 |
| `docs/design/principles.md` | 系统 API 优先、共享层纯逻辑、体积/启动预算、渲染一致性等不变量 |
| `docs/runtime/build-and-verify.md` | Windows/macOS 双平台门禁、CI 产物、签名公证与真机验收状态 |
| `docs/platform/win32-facts.md`、新增 `docs/platform/macos-facts.md` | 平台实测事实；macOS 事实必须标明证据来自 spike、CI 还是真实 Mac，不照文档猜 |
| `CLAUDE.md`、`AGENTS.md` | 新依赖方向、共享层约束、双平台验证和提交流程；两份文件必须同步修改 |
| `README.md`、`CHANGELOG.md` | 只在功能真正可用、可验证后写用户可见结论；不得提前宣称 macOS 已稳定支持 |
| `docs/tasks/` | 每批次的实施记录、测试证据、阻塞项和下一步；仍仅本地保留，不提交 |

## 技术设计与调研方向（过程记录）

### 1. 飞书对齐（方向）

- 工具类：直线、高亮、标签、截图态裁剪
- 能力类：翻译语言扩充、一键打码（OCR 规则 + 二维码定位）
- 录屏类：鼠标高亮/点击效果、录制时隐藏自身、滚动截图失败提示
- 重改造类：画布缩放（Ctrl+滚轮）、摄像头画中画、独立图片查看器

### 2. 架构优化（方向）

- `pureshot-app` 拆分：UI 模型/布局/渲染 → 库 crate，bin 只留 Win32 壳
- 巨型文件拆分：`settings_ui`、`session`、`canvas`、`render/toolbar`
- 窗口壳抽象：6+ 个独立 Win32 窗口的重复消息循环/绘制模式
- cargo feature：OCR 变体、录屏等可选能力
- 测试基线：bin 内测试 → 库测试；像素级一致性测试的边界

### 3. macOS 支持（方向）

- 平台抽象层：capture / render / window / hotkey / tray / clipboard / media / ocr / http 的 trait 边界
- macOS 实现映射：ScreenCaptureKit、Core Graphics/Text、NSWindow/NSStatusItem、CGEventTap、NSPasteboard、AVFoundation、Vision
- 构建与发布：macOS runner、签名与公证、独立产物
- 关键风险：TCC 权限、Retina/多屏、App Sandbox、双平台维护面

### 4. 并行调研（本轮执行）

- 子代理 A：macOS 可行性深度调研（已完成，结论见下）
- 子代理 B：架构优化对抗性评审（已完成，结论见下）
- 子代理 C：飞书对齐价值评审与实现路径核对（已完成，结论见下）

## 调研结论（第 1 轮）

### B. 架构优化对抗评审（已完成）

**核实基线**：61,766 行 Rust（app 50,402 + 库 11,364）；release 1,878,016 字节（1.79 MiB）；PE `.text` 1.305 MB / `.rdata` 440 KB / `.rsrc` 92 KB；直接外部依赖仅 5 个（png、rqrr、thiserror、tracing、windows）；CI 无体积门禁；app 内测试约 83 个、约 4,822 行。
**编译实测**（临时副本、debug profile）：全量 170s；改 app 文件增量 12s；改库 crate 13s；改 `pureshot-core` 16s。**增量编译时间与 crate 大小几乎无关，拆库的编译收益在噪声范围内。**

#### 逐项结论

| 项 | 判定 | 关键依据 |
| --- | --- | --- |
| 1. 拆分 `pureshot-app` 为库 crate | **挂起（过度设计）** | 渲染引用 `CaptureSession` 40+ 成员，拆库要么把 session/config/ocr 一起拖进库（30–45K 行），要么抽象 40+ 成员 view trait；16 个 wnd_proc 约 4,200 行须先在窗口文件内部切壳/UI 两半；config 是双向依赖枢纽；20+ 处 thread_local 跨 crate 不可直接访问；fat LTO 使体积收益 ±1%（±20KB） |
| 2. 巨型文件拆分 | **值得做** | `settings_ui/mod.rs` 2,559 行无测试（其中 wnd_proc 783 行最高风险）；`render/toolbar.rs` 2,099 行无测试；`translate_ui.rs` 1,543 行无测试；且这些正是飞书对齐要持续改的文件 |
| 3. 窗口壳抽象 | **只做 helper，不做 trait** | 三种生命周期（overlay/pin/settings）+ 三种呈现方式（增量 BitBlt / UpdateLayeredWindow / HDC+EDIT 子控件）无法统一 trait；`floating_ui.rs` 已共享通用组件；trait 化在 331 处 unsafe 上再叠状态擦除，净省仅 100–200 行 |
| 4. cargo feature 开关 | **伪需求（挂起）** | 体积收益上限 150–300KB（8–16%），实际仅 8–12%；爆炸半径大：app 内 10 文件引用 OCR、settings 页 105 处字段、config 114 个 pub 项；3 feature → 8 测试组合、CI ×2–4；当前 1.79MB 距评估线余量约 12%，无变体需求 |
| 5. 测试迁移为库测试 | **不做** | `cargo test --workspace` 已覆盖 bin crate，测试不建真实窗口（假句柄），无生产副作用；迁移 4.8K 行收益≈0。**但须认清盲区**：像素一致性测试是「相对测试」——`render_monitor` 与 `render_monitor_incremental` 共用 `draw_*`，只能证明合成/脏区一致，不能证明正确；D2D 路径 1,218 行完全无测试；文字 runs 在像素缓冲外绘制；呈现层 BitBlt 不在测试内；只覆盖单屏 1280×800/120 DPI |
| 6. 依赖管理纪律 | **立即做** | 现状干净（54 包/5 个直接依赖）但体积预算无自动化门禁，一次顺手加依赖就可能 +100–500KB（serde+json 约 150–350KB、image 约 300–600KB、reqwest+tokio >1MB） |

#### 伪需求 / 过度设计清单（含反例）

| 提法 | 判定 | 反例 |
| --- | --- | --- |
| settings_ui 按页拆 | 已做 | `settings_ui/pages.rs` 已有 9 个 tab 函数（最大 407 行）；该拆的是 `mod.rs` 的职责块 |
| canvas 按工具拆 | 部分已做 | `canvas/draw.rs` 已按工具拆函数；状态集中 `AnnotationCanvas` 是 image_editor 复用的前提 |
| 测试迁移为库测试 | 伪需求 | bin 测试已跑在 CI，且不建真实窗口 |
| 拆成单一 UI 库 | 过度设计 | 拆完仍是 45K 行单库，增量编译仍 12s |
| 窗口壳 trait 抽象 | 过度设计 | 三种生命周期/呈现模型；`floating_ui` 已共享通用部分 |
| cargo feature | 伪需求 | 无变体需求；cfg 面 10 文件 + 105 处字段 + 8 组合矩阵 |

#### 重构步骤与验证（若做）

| 步骤 | 内容 | 验证 | 回滚 |
| --- | --- | --- | --- |
| 0 | CI 体积门禁 + 记录基线（exe 1,878,016 B；增量 12s；全量 170s） | CI 跑通，故意超阈值能失败 | 删除脚本 |
| 1 | `settings_ui/mod.rs` 按职责拆 5–6 个文件（窗口/事件、键盘+对话框、下拉+弹层、更新、持久化），pages.rs 不动 | 三件套 + 设置各页冒烟 + exe 字节数不变 | 单提交 revert |
| 2 | session（tests/输入/吸附/弹层）、canvas、render/toolbar 拆文件 | 三件套 + 像素一致性测试 + 交互冒烟 | 逐提交 revert，`git mv` 保历史 |
| 3 | 窗口样板 helper 化（注册/创建/居中/鼠标跟踪/图标/DPI），不做 trait | 逐窗口冒烟 + 150%/200% DPI 切换 | 同左 |
| 4 | 仅在出现第二个消费者（如 macOS 壳）后：抽 `pureshot-ui`（canvas+surface/text/theme/icons），render 留壳，并同步建立 `TextEngine` 边界 | 体积、启动、增量编译、测试全对比 | 分支对照 |

每步固定验证：三件套门禁 + exe 字节数 + 增量编译时间 + 冷启动秒表（3 次取中位）。feature 不进入顺序。

#### 技术影响总表

| 项 | exe 体积 | 启动速度 | 架构与维护影响 |
| --- | --- | --- | --- |
| 拆库 crate | ±0~1%（±20KB） | 无实质变化 | 扩大公开接口与依赖面；只有第二个消费者时才有明确收益 |
| 文件拆分 | 不变 | 不变 | 降低定位、评审和并行修改的耦合，不改变行为 |
| 窗口壳（helper） | 可能小幅下降 | 不变 | 减少重复样板；trait 化反而增加状态与生命周期复杂度 |
| cargo feature | 可裁剪部分能力 | 可能小幅变化 | 显著增加配置兼容与测试矩阵，当前无变体需求 |
| 测试迁移 | 不变 | 不变 | 不提升现有门禁，保留 bin 内测试即可 |
| 依赖纪律 | 守住体积预算 | 守住启动基线 | 用 CI 门禁和评审清单阻止重型依赖进入 |

#### 关键风险

1. 拆库会扩大接口与依赖面，且 config 双向依赖需先清理，否则会制造反向依赖。
2. 窗口 trait 化在 331 处 unsafe 上叠状态擦除与生命周期管理，回归风险高于收益。
3. feature 化后老配置文件中「已关闭能力」字段的解析/保留策略必须设计，否则升级丢配置。
4. 像素一致性测试不覆盖 D2D 与呈现层，新增工具仍须人工截图对比，不能当作渲染正确性的唯一证据。

**总体结论**：当前真正值得做的是第 2 项（按职责拆巨型文件，与下一次功能改动合并进行）和第 6 项（CI 体积门禁）；拆库、窗口壳 trait、feature、测试迁移均挂起，按触发条件再评估。

### C. 飞书对齐价值评审（已完成）

**核心反转：差集里有一半是「伪缺口」**，现有能力已具备或只差入口/预设，真正的新功能只有「一键打码」等少数项。

#### 伪缺口核实（静态代码证据）

| 项 | 现状 | 证据 |
| --- | --- | --- |
| 直线 | **已具备**：`ToolKind::Polyline` 拖拽超 10px 直接提交两顶点折线；缺的只是「直线」名称与入口 | `canvas/mod.rs:753-782`；测试 `shapes_arrows_and_lines_support_post_draw_reedit_and_curve_bending`（`session/mod.rs:2667`） |
| 高亮 | **渲染已通**：Pen 颜色 alpha 在软件路径由 `put_pixel` 混合、D2D 路径传给画刷；调色器已有 alpha 轨道；缺的只是一键「记号笔」预设 | `canvas/draw.rs:1463-1501`、`canvas/d2d.rs:163-169,1089-1132`、`color_picker.rs:36-51` |
| 标注不透明度 | **已具备**：同上，调色器 alpha 已实现 | `session/mod.rs:2525-2536` |
| 截图态裁剪 | **已具备**：标注状态下选区 8 向手柄仍可拖拽，标注按选区裁剪渲染，导出先合成再按选区裁像素；参考台账「仅编辑器有裁剪」的说法不准确 | `session/mod.rs:1176-1197,1609-1612,528-537`；`overlay.rs:542-548`；`main.rs:593,621` |
| 录屏点击效果 | **已完成**：`WH_MOUSE_LL` 钩子记录点击，波纹烧录进视频帧；只剩「鼠标高亮（光标环形/聚光）」 | `record_ui/hud_state.rs:183-201,359-378`、`hud_render.rs:311-376` |

#### 逐项可行性与方案评估

| 项 | 价值 | 可行性与实现方式 | 结论 |
| --- | --- | --- | --- |
| 直线 | 中高 | 已具备几何与渲染能力，复用 Polyline 补入口和文案即可；新增独立 ToolKind 会重复渲染与配置分支 | P0（入口/命名）；独立图元不做 |
| 高亮 | 高 | 复用 Pen + alpha 补「记号笔」预设；必须隔离全局颜色，避免半透明污染其他工具 | P0（预设） |
| 标签(Tag) | 中 | 复用 TextEdit/IME/命中，给 Text 增加背景样式；独立图元会扩大 Annotation 及渲染匹配面 | P1（Text 样式）；独立 Tag 不做 |
| 截图态裁剪 | 中高 | 已复用选区手柄与导出裁剪；专用模式需另增遮罩、确认/取消及交互状态 | P0（提示）；专用模式 P2 |
| 翻译语言 4→16 | 中 | 配置、选项与描述可直接扩充；关键验证是各渠道实际支持范围和翻译质量 | P0；按渠道实际支持提供语言，不承诺同等质量 |
| 一键打码 | 高 | 复用 OCR 行/词边界与 Mosaic；需补 QR 边界、异步流程、敏感信息规则及误报/漏报验证 | P1，**唯一真正差异化项** |
| 录屏鼠标高亮 | 中 | 复用 InputHudShared/HUD 绘制光标环形或聚光；需与点击波纹、按键胶囊协调 | P1 |
| 录屏隐藏自身 | 中高 | 已有 WDA helper，接入录屏工具栏或弹层；需确认系统版本限制 | P0 |
| 滚动截图失败提示 | 中 | 已有 idle timeout 与抓屏错误状态，补用户可理解的失败原因和提示 | P0 |
| 画布缩放（overlay） | 中低 | 技术上可实现，但会触及绝对屏幕坐标、命中、手柄、吸附和增量脏区，架构冲突高 | 不建议；需要缩放时走 image_editor |
| 摄像头画中画 | 低 | 需要设备枚举、权限、预览、合成和拔插异常处理，超出当前截图/录屏采集边界 | 不做 |
| 独立图片查看器 | 低 | 可实现，但会形成第三套窗口与渲染；现有历史和 image_editor 已覆盖核心场景 | 不做，合并到编辑器 |

参考台账把「标签、翻译语言、鼠标高亮、隐藏自身、滚动失败提示」全列 P0；**标签涉及文本样式、命中与 IME，耦合面高于其余 P0 项，降为 P1**。

#### 反向清单（明确不做）

- **摄像头画中画——不做**：仓库无任何摄像头采集代码；设备枚举、权限、预览窗、音视频同步、拔插异常明显破坏「单文件、2 MB、秒开」定位。
- **独立图片查看器——不做，合并进 `image_editor`**：`history_ui` 已有缩略图浏览/复制/贴图/保存/删除，`image_editor` 已有缩放/平移/裁剪，`decode_png` 与 `pick_file_dialog` 已存在（`pureshot-platform/src/save.rs:114-160`）。
- **overlay 画布缩放——不在截图态做**：截图 overlay 多显示器各一窗口、标注用绝对屏幕坐标、渲染依赖增量脏区；加缩放要改全部命中/手柄/吸附/吸管/标注坐标。需要缩放时送进 `image_editor`（已支持 10%–500%）。
- **独立「直线」图元——不做**：Polyline 两顶点即直线且已支持拖拽提交/二次编辑/线型；新增 `ArrowStyle::Line` 要动 `draw.rs:727-950`、`d2d.rs:952-1045`、`render/toolbar.rs:1530+`、`config.rs:1564-1585` 四处穷举，属重复建设。
- **独立「标签」图元——先不做**：Text 已有编辑/IME/命中/颜色/字号/描边，标签增量只是背景框；做成 Text 的 `boxed` 样式即可。
- **录屏点击效果——不重复做**：已有波纹 + 按键胶囊且烧录进视频。
- **16 语言「全量适配」不是单纯的开发项**：关键验证在逐语言渠道质量，按渠道实际支持范围提供语言，不承诺同等质量。
- **企业水印/证书、云上传、美颜**——沿用参考台账结论，与轻量定位冲突。

#### 四项实现路径核对

1. **直线**：复用 Polyline，不新增几何。改 `session/mod.rs:235` 文案为「直线 / 折线」+ tooltip「拖拽画直线，连续点击画折线」，`session/layout.rs:194` 菜单同步。若坚持独立图标，**复用 `Annotation::Polyline` 和 `PolylineDraft`** 只加「首段结束即提交」标志，不新增 `ArrowStyle::Line`。风险几乎为零，主要风险是用户不知道折线可拖拽。
2. **高亮**：复用 Pen + alpha。在画笔样式条（`session/layout.rs:421-428`）加「记号笔」预设：`thickness ≈ 18–24`、alpha ≈ `0x59`；或在 `begin_draw` 的 Pen 分支按 `pen_highlight` 标志派生半透明色。**关键注意：不要让高亮 alpha 污染全局 `canvas.color`**——`set_color` 与偏好导出/应用会持久化当前颜色，污染后形状/箭头/文字都会变半透明。需独立 `pen_highlight` 标志。风险：软件渲染逐段 alpha 在折点处可能叠加变深，D2D 单条平滑几何无此问题，需在无 D2D 环境验收。
3. **标签**：给 `Annotation::Text` 和 `TextEdit` 增加 `boxed: bool`，`draw_text_label`/`draw_text_d2d` 画圆角背景 + 内边距，撤销/重做/颜色/字号/IME 自动复用。入口放文本样式条（已有粗体/斜体/描边三个开关，`session/layout.rs:443-455`）加「标签」开关，不占工具栏槽位。顺带修正 Text 命中宽度：当前按「字符数 × 字号 × 0.85」估算（`canvas/mod.rs:326`），CJK/ASCII 混排会偏，建议改用 `measure_text_width_px`（`text.rs:618`），让背景框与命中框一致。带尖角、自动避让的完整 Tag 会增加布局与避让逻辑，v1 不做。
4. **截图裁剪**：复用选区手柄，不搬 `image_editor` 的 `CropHandle`（那是图像局部坐标，`state.rs:76-89,262-279`，搬过来要重做屏幕坐标换算）。若要补按钮：复用 `ResizeHandle` + 现有 selection，按钮只负责高亮手柄/进入裁剪提示，导出天然按选区裁剪；飞书式「暗区 + 确认/取消」模式需要增加 `crop_mode`、遮罩和确认/取消状态。需确认产品语义：当前是「标注保持屏幕锚定，裁剪只裁像素」；若期望「裁剪后标注跟着移动」，则必须重新设计标注坐标随选区变换，不能沿用当前方案。

#### 优先级表

| 优先级 | 项 | 说明 |
| --- | --- | --- |
| P0 | 高亮预设（Pen + alpha） | 复用现有渲染，方案最直接，但需隔离全局颜色 |
| P0 | 直线入口/命名（Polyline 拖拽） | 不改变几何与渲染，解决感知差 |
| P0 | 截图裁剪提示（选区手柄） | 能力已有，先明确交互语义并补提示/帮助 |
| P0 | 录屏隐藏自身 | WDA helper 已有，接入录屏工具栏/弹层并验证系统版本 |
| P0 | 滚动截图失败提示 | 目前 idle timeout / 抓屏失败只静默停止/打日志 |
| P0 | 翻译语言扩充 | 选项 + 白名单 + `target_desc`；以渠道实际支持范围为边界 |
| P1 | 一键打码 v1 | 唯一差异化项；强制本地 OCR，QR 补 bounds（`rqrr::Grid.bounds` 公开） |
| P1 | 标签（Text 样式） | 复用编辑/命中；不新增 Annotation |
| P1 | 录屏鼠标高亮 | 光标已合成，只缺环形/聚光 HUD |
| P1 | 「在图片编辑器中打开」 | 用现有编辑器承接裁剪/缩放/查看 |
| P2 | 专用截图裁剪模式 | 若提示后仍有明确需求再做 |
| P2 | overlay 画布缩放 | 不建议；改走 image_editor |
| P2 | 独立图片查看器 | 合并到 image_editor / history |
| 不做 | 摄像头画中画、独立直线/标签图元、录屏点击效果、企业水印/云上传/美颜 | 见反向清单 |

**工具栏扩展约束**：固定 16 槽（`session/mod.rs:211-228,267`）、二级菜单固定 2 行（`session/layout.rs:166-206`）、图标逐个手绘 SDF（`icons.rs:259-373`）。新增顶层工具按钮会同时触及布局、菜单、图标、命中和配置，**优先做成样式/预设/菜单项，不轻易新增 `ToolKind`**。

#### 验证方式（落地时）

| 项 | 验证 |
| --- | --- |
| 直线 | 复用 `pixpin_polyline_dropdown_draw_edit_and_commit` 等；手工验收菜单文案与拖拽/连续点击两种画法 |
| 高亮 | 新增像素测试：Pen + alpha 128 画白底断言混合色；断言预设后切回形状 alpha 仍为 255；D2D 与软件回退各验一次 |
| 标签 | 单元测试背景框像素、CJK/ASCII 混排命中、IME；必须通过像素一致性测试 |
| 截图裁剪 | 复用 `create_move_and_resize_selection`；手工验收标注跨选区边缘后缩选区，导出 PNG 无重复裁剪/坐标偏移 |
| 翻译语言 | 配置往返 + `target_desc` 测试；三渠道各测 2 个新增语言，不支持时显示错误而非 panic |
| 一键打码 | 纯规则测试（手机号/身份证/邮箱/银行卡正负样本）、bbox→Mosaic 覆盖、QR 边界（扩展现有 `decodes_standard_and_inverted_qr_and_detects_urls`）；手工验收打码位置/撤销/无网络请求 |
| 录屏鼠标高亮 | HUD 快照单元测试；手工确认环形跟随、选区外不绘制、与点击波纹不冲突 |
| 录屏隐藏自身 | 手工验收工具栏与选区重叠录制；单测已有 `exclude_from_capture_requires_win10_2004_or_newer` |
| 滚动失败提示 | 失败原因状态机单测；手工制造 idle timeout 与抓屏失败 |
| 在图片编辑器中打开 | 复用 `zoom_around_point_keeps_anchor_image_pixel_fixed` 等；手工走 截图→编辑器→缩放→裁剪→保存 |

> 本结论为静态代码核对，未运行测试与应用；落地前按三件套门禁执行。

### A. macOS 可行性深度调研（已完成）

**结论：技术可行，但不是简单重新编译或直接全量移植；建议验证「共享 UI 库 + macOS 独立壳层」路线。**
建议最低支持 **macOS 14.0 Sonoma**（`SCScreenshotManager` 单帧抓屏、SCK 成熟、`SMAppService`、Vision revision 3，并避开旧抓屏 API 在 macOS 15+ 的额外提醒）。是否可行的关键在于坐标、权限、文本、呈现性能和发布链路能否通过实测验证，不以工期或人日作为判断依据。

#### 现有代码依赖面

| crate | 规模（约） | 平台依赖 | 复用性 |
| --- | ---: | --- | --- |
| `pureshot-core` | 433 行 | 无 | 高，原样复用 |
| `pureshot-stitch` | 1,052 行 | 无 | 高，原样复用 |
| `pureshot-platform` | 1,792 行 | Win32 全直接引用 | 低，需 macOS 实现 |
| `pureshot-capture` | 1,245 行 | DXGI/D3D11/GDI | 低，需 macOS 实现 |
| `pureshot-ocr` | 5,083 行 | WinRT/LoadLibrary/reg/WinHTTP | 中，QR/段落纯逻辑可复用；已有 `OcrEngine` trait |
| `pureshot-recorder` | 1,593 行 | Media Foundation/WASAPI | 中，GIF/LZW/混音纯逻辑可复用 |
| `pureshot-app` | 53,511 行 | Win32 窗口/GDI/D2D/DWrite/WinHTTP/注册表/IMM32 | 中高，**约 23,123 行不直接引用 `windows::`**（纯 BGRA/几何/布局） |

**关键发现**：

1. **无现成平台抽象层**：`pureshot-platform`/`pureshot-capture` 是 Windows 实现，不是「接口 + 实现」。库代码没有任何平台条件编译，**当前 macOS 构建会在编译期直接失败**。
2. **UI 与 Win32 的耦合在窗口壳和文字出口，不在布局/标注算法**：`render_monitor` 输出 BGRA + `Vec<TextRun>`，`overlay.rs` 再用 `FontSet::draw_runs` 画到 DIB。macOS 侧只需替换「窗口 + 文字引擎 + 事件映射」。
3. **Direct2D 有完整软件回退**：macOS 可完全禁用 D2D，用软件 Surface + Core Text，**不需要 Skia/Metal 标注渲染**。
4. **窗口统一由主线程消息循环驱动**（仅 `main.rs` 一个 `GetMessage` 循环），符合 macOS「UI 必须在主线程」约束，是移植有利因素。
5. **隐藏耦合点**：`text.rs`（1,330 行，DirectWrite+GDI，Mac 移植第一优先级适配点）、`config.rs` 顶部无条件 `use std::os::windows::process::CommandExt`、`updater.rs`（WinHTTP+PowerShell 替换 exe）、`stitch_ui.rs`（`SendInput` 模拟滚动→需 CGEvent/辅助功能）、`record_ui/hud_state.rs`（低级键鼠钩子→需输入监控权限）。

#### macOS 能力对照（已查证 Apple 文档）

| 能力 | macOS 方案 | 最低版本 |
| --- | --- | --- |
| 单帧抓屏 | `SCScreenshotManager.captureImage` + `SCContentFilter` | 14.0+ **首选** |
| 连续抓屏/录屏 | `SCStream` + `SCStreamOutput` | 12.3+ |
| 旧抓屏 API | `CGWindowListCreateImage`/`CGDisplayStream` 已弃用，macOS 15 起触发额外提醒 | 不推荐 |
| 屏幕录制权限 | TCC；`CGPreflightScreenCaptureAccess`/`CGRequestScreenCaptureAccess`，授权后通常需重启 | 10.15+ |
| 窗口列表/吸附 | `SCShareableContent.windows` 或 `CGWindowListCopyWindowInfo`；UI 元素吸附用 `AXUIElement`（需辅助功能） | 12.3+/10.5+ |
| 2D 渲染 | Core Graphics `CGBitmapContext`/`CGImage` | 10.0+ |
| 文字 | Core Text（`CTLine`/`CTFramesetter`），字体 PingFang SC / SF Pro / Menlo | 10.8+ |
| 窗口 | `NSWindow`/`NSPanel`（level/collectionBehavior/ignoresMouseEvents/透明） | — |
| 菜单栏托盘 | `NSStatusItem` + `NSMenu` | — |
| 全局热键 | Carbon `RegisterEventHotKey`（无需辅助功能）；**不用 CGEventTap** | — |
| 剪贴板 | `NSPasteboard`，写 PNG+TIFF | 10.0+ |
| 录屏编码 | `AVAssetWriter`（H.264/MP4）+ `VTCompressionSession` | 10.7+/10.8+ |
| OCR | Vision `VNRecognizeTextRequest`，中文 revision 1 起支持，revision 3（13+）更强 | 10.15+ |
| HTTP | Foundation `URLSession`（系统 TLS/代理/HTTP2，无额外体积） | 10.9+ |
| 自启动 | `SMAppService.mainApp` | 13.0+ |
| 单实例 | `NSRunningApplication` 或文件锁 | 10.6+ |
| 签名/公证 | Developer ID + hardened runtime + `notarytool` + `stapler`；99 美元/年 | 10.15+ |

Rust 绑定：`objc2` 0.6.5 + `objc2-*` 0.3.x；或安全封装 `screencapturekit` 12.x。

#### 平台抽象层设计

```text
pureshot-core       纯几何/颜色/帧（不变）
pureshot-stitch     纯拼接算法（不变）
pureshot-ui         新：纯 UI 状态/布局/软件渲染/TextRun 模型 + TextEngine trait
pureshot-platform   facade：win32 | macos（cfg 选择）
pureshot-capture    facade：dxgi/gdi | sck
pureshot-ocr        引擎 trait：windows_native | vision；HTTP 传输 trait
pureshot-recorder   GIF 纯逻辑 + mf | avfoundation 后端
pureshot-app        Windows 壳层（改为依赖 pureshot-ui）
pureshot-app-macos  新：AppKit 壳层
```

**需要 trait 的（共享代码调用）**：`TextEngine`（measure/rasterize_mask/draw_runs，最重要边界）、`CaptureBackend`、`Mp4Writer`、`HttpTransport`、`OcrEngine`（已有）。
**用 `#[cfg]` 即可、不必 trait 的（仅壳层调用）**：剪贴板、托盘、热键、文件对话框、显示器枚举、单实例、自启动、工作集修剪；用中性 `WindowHandle`/`WindowId` 替代 `HWND`。
**不抽象**：窗口消息循环、WndProc、NSWindow 生命周期；键盘快捷键应抽成「中性 `Key` + 修饰键 → 动作」纯逻辑，两壳各自映射键码。

**crate 边界**：叶子服务用 `cfg(target_os)` 放现有 crate 内（target-specific dependencies 保证 Windows 构建不编译 objc2/AppKit）；**不急着建 `pureshot-platform-macos`**（超 3,000 行或需 Obj-C/Swift 辅助文件时再拆）；**共享 UI 必须独立成 `pureshot-ui`**；macOS 壳独立 `pureshot-app-macos` bin。

**对 Windows 版影响**：macOS 依赖全放 target-specific，Windows 二进制不链接 AppKit/CoreText/SCK，体积预计无实质变化（1.8 MB 基线可继续作 CI 门禁）；启动路径继续零初始化，SCK/Core Text/URLSession 懒加载。

#### 可行性边界与风险

**复用边界**：几何、颜色、帧处理、拼接算法、标注模型、软件光栅、增量渲染和 GIF/LZW 等纯逻辑可以共享；窗口生命周期、输入映射、文字引擎、权限、抓屏/录屏后端、更新器和发布链路必须分别适配。macOS 版不是另一份 UI 代码，而是共享 `pureshot-ui` 之上的独立 AppKit 壳层。

| 风险 | 等级 | 缓解 |
| --- | --- | --- |
| Retina/多屏坐标（点坐标 vs 像素、左下原点、混合 DPI） | 高 | MVP 先单屏；spike 实测 `SCWindow`/`AX` 坐标，不照文档猜 |
| TCC 权限体验（授权、重启生效、辅助功能另授权） | 高 | 引导页 + preflight + 深链 + 稳定签名身份（否则重编译反复弹权限） |
| 文本/中文 IME | 中高 | Core Text 度量 + `NSTextInputClient`；字体替换后验收溢出 |
| 5K/6K 呈现性能 | 中高 | 软件 BGRA 首帧/上传可能慢；用 CALayer/CGImage/IOSurface，实测再定是否 Metal |
| 录屏/音频同步 | 中高 | 先无音频 MP4 再加音频 |
| 更新器 | 高 | 不能替换 exe；MVP 关闭自动更新，后续 Sparkle 或 helper |
| 长截图合成滚动 | 中高 | `CGEventPost` 需辅助功能；先手动滚动模式 |
| 快捷键冲突 | 中 | F1–F4 与 macOS 冲突，默认改 `Cmd+Shift+...` |
| 维护分叉 | 中高 | 共享 `pureshot-ui` + 双平台 CI + 像素回归 |
| 依赖风险 | 中 | `objc2` 生态迭代快；锁版本，保留薄 Obj-C 桥接 |

#### 推荐路线与分阶段

**不做**：先设计完整跨平台 GUI 框架；复制一份 `pureshot-app` 做 Mac 版；Skia/egui/Tauri 重写 UI；Mac App Store 首发（沙箱/审核/权限变量多，Developer ID 直接分发更贴合定位）。

| 阶段 | 内容 | 决策门 |
| --- | --- | --- |
| P0 技术 spike | SCK 抓屏、CGImage→BGRA、覆盖窗呈现、Core Text、Carbon 热键、NSPasteboard | 5K 呈现性能、坐标映射和权限流程是否达标；不达标则调整呈现方案或停止 |
| P1 边界抽取 | `pureshot-ui`、`TextEngine`、`WindowHandle` 中性化；Windows 回归 | Windows 体积/启动/测试全绿，且共享边界真正可复用 |
| P2 MVP | 菜单栏、权限、截图、选区、标注、复制/保存、窗口吸附、签名/公证 | 核心截图流程与中文输入可用，Mac 用户试用反馈明确 |
| P3 功能对齐一 | 贴图、历史、设置完整、长截图（手动滚动优先） | 确认继续对齐功能有真实需求，且双壳维护边界可接受 |
| P4 功能对齐二 | 录屏、OCR、翻译、图片编辑器 | 录屏性能、音画同步和 Vision/URLSession 后端达标 |
| P5 发布硬化 | 更新器、崩溃日志、性能/内存、文档 | 更新、签名、公证和崩溃处理形成完整发布链路 |

**MVP 范围**：菜单栏常驻（`LSUIElement` 无 Dock 图标）+ 全局热键 + 权限引导 + `SCScreenshotManager` 抓屏 + 多屏覆盖层 + 区域/窗口吸附 + 尺寸/放大镜/标尺 + 标注（矩形/椭圆/箭头/画笔/文字/马赛克/撤销）+ 剪贴板（PNG+TIFF）/保存 + 基础设置 + 签名公证 universal `.app`。
**MVP 不含**：贴图、历史、长截图、录屏、OCR、翻译、更新器。
**验收门槛**：Retina 5K 首帧 <150ms、选区拖拽无卡顿；截图像素与系统截图一致；中文 IME 可用；冷启动到菜单栏 <1s；公证 `.app` 在无开发工具 Mac 上可启动。

**可行性结论**：如果产品明确需要 macOS，技术路线成立，但必须接受「共享 UI + 两个平台壳层」的结构，并先通过 spike 验证 Retina/多屏坐标、TCC 权限、中文 IME 和 5K 呈现性能。若目标是低改动、单一代码库直接跨平台，则当前方案不成立；是否启动取决于产品需求与这些技术边界，而非开发工期。

## 调研方案汇总（过程记录；执行以定稿节为准）

### 1. 三路结论交叉校准

| 交叉点 | B（架构对抗） | A（macOS） | 裁决 |
| --- | --- | --- | --- |
| 拆 `pureshot-app` / 抽 `pureshot-ui` | 无第二消费者时是过度设计，挂起；触发条件正是「macOS 壳」 | 抽 `pureshot-ui` + `TextEngine` 是 macOS 路线第一步 | **不冲突，是条件依赖**：pureshot-ui 抽取不作为纯架构优化，只作为 macOS 决策门的第一步（P0 spike 通过后才做 P1）；不做 macOS 就不抽 |
| B 称「UI 库仍绑 Win32，对 macOS 无帮助」 | 指 `text.rs` 的 DirectWrite/GDI | `TextEngine` trait 正是第一优先级边界 | **B 的反对以「抽库不抽 TextEngine」为前提**；若抽库，TextEngine 边界是必要条件，否则不抽 |
| 文件拆分 vs 边界抽取 | 按职责拆巨型文件（纯移动，低风险） | 抽 crate + trait（接口级，风险高） | 两者分先后：先做 B 的文件拆分（服务 Windows 维护），macOS 决策明确后再做 A 的边界抽取 |
| 功能开发与重构的关系 | 文件拆分应与下一次功能改动合并进行 | — | C 的 P0 六项正是「下一次功能改动」，可与 settings_ui 拆文件同批做 |
| 飞书对齐其余项 | 0 新增依赖，不影响体积/启动 | 无 Windows 影响 | 无冲突；所有 P0/P1 项均不破坏 2 MB 预算 |

### 2. 定稿结论（三方向）

#### 2.1 飞书对齐：先补「入口/预设」而非造新功能

**核心认识**：差集一半是伪缺口（直线/高亮/裁剪/点击效果/透明度已有）。多数需求应通过复用现有能力、补入口/预设/提示解决，真正需要新增能力链路的集中在一键打码等少数项。

**优先 P0**：高亮预设、直线命名/入口、截图裁剪提示、录屏隐藏自身、滚动截图失败提示、翻译语言扩充；这些项的共同点是复用边界清晰、架构影响小。
**后续 P1**：一键打码 v1（唯一差异化，需先设计 OCR/QR 边界、异步流程和隐私规则）、标签（Text `boxed` 样式）、录屏鼠标高亮、「在图片编辑器中打开」。
**不做**：摄像头画中画、独立图片查看器、overlay 画布缩放、独立直线/标签图元、录屏点击效果（已有）、企业水印/云上传/美颜；原因分别是平台依赖超界、重复窗口体系、坐标与渲染架构冲突或能力已存在。

#### 2.2 架构优化：只做两件事 + 一次顺手拆分

**优先建立护栏**：CI 体积门禁（>2.2MB 警告、>3MB 失败），记录基线（exe 1,878,016 B、增量 12s、全量 170s）。
**随下一次功能改动拆分**：`settings_ui/mod.rs` 按职责拆 5–6 个文件（窗口/事件、键盘+对话框、下拉+弹层、更新、持久化），pages.rs 不动。
**后续随 P1 功能顺势拆分**：session（tests/输入/吸附/弹层）、canvas、render/toolbar 拆文件，保持行为不变。
**窗口壳仅 helper 化**：只做注册/创建/居中/鼠标跟踪/图标/DPI helper，**不做 trait**；在新增同类窗口或重复问题出现时再触发。
**挂起（等触发条件）**：拆库、cargo feature、测试迁移、窗口 trait。
**测试补强**：认清像素一致性测试只是「相对测试」；D2D 路径与呈现层无测试是已知盲区，新增渲染功能仍须人工截图对比。

#### 2.3 macOS：独立决策门，先 spike 再投入

**技术结论**：可行，但必须跨越平台壳层、坐标、权限、文本与发布链路；建议最低 macOS 14.0；不引入 Skia/egui/Tauri；不复制 app 代码。

**决策顺序**：
1. **P0 spike**：SCK 抓屏、CGImage→BGRA、覆盖窗呈现、Core Text、Carbon 热键、NSPasteboard，验证 5K 呈现性能、坐标映射和权限流程。**关键边界过不了则调整方案或停止**。
2. **P1 边界抽取**：`pureshot-ui` + `TextEngine`/`CaptureBackend`/`Mp4Writer`/`HttpTransport` trait + `WindowHandle` 中性化；Windows 回归全绿，确认共享边界真正可复用。
3. **P2 MVP**：菜单栏 + 权限引导 + 截图/选区/标注/复制保存 + 签名公证 universal `.app`。
4. P3–P5 按真实需求、试用反馈和双平台维护边界再决定是否继续。

**关键风险前置**：Retina/多屏坐标（spike 实测）、TCC 引导、中文 IME、更新器（MVP 关闭自动更新）、快捷键默认改 `Cmd+Shift+...`。

### 3. 调研阶段顺序（已被定稿实施计划替代）

| 顺序 | 内容 | 前置条件与说明 |
| --- | --- | --- |
| 1 | CI 体积门禁 + 基线记录 | 不依赖其他改动，先建立可量化的体积与启动护栏 |
| 2 | 飞书 P0 六项 | 复用边界清晰；实施前先确认交互语义，尤其裁剪后标注是否跟随选区 |
| 3 | `settings_ui` 拆文件 | 与 P0 改动同批，降低后续修改和评审的耦合 |
| 4 | 飞书 P1 四项 | 一键打码需先确认本地 OCR、QR 边界、敏感信息规则和误报处理 |
| 5 | session/canvas/toolbar 拆文件 | 与 P1 改动同批，必须保持行为与像素一致 |
| 6 | **macOS 决策点**：是否需要 macOS 版 | 做 → 先从 P0 spike 验证关键边界；不做 → 不为假设需求抽 `pureshot-ui` |
| 7 | 窗口 helper 化（可选） | 新增同类窗口或同类 DPI/鼠标跟踪问题重复出现时再触发 |

每批改动均按仓库规则：三件套门禁 + exe 体积变化记录 + CHANGELOG 小版本 + 用户确认后才提交。

## 调研阶段的工作分解（过程记录）

**范围理解**：Windows 版行为不变；macOS 先交付「全局热键截图 → 区域/窗口选区 → 标注 → 复制/保存」的 MVP，支持 Retina 单屏。跨屏混合 DPI、贴图、历史、长截图、录屏、OCR、翻译和更新器后续按需求接入。既然已确定 macOS 方向，架构优化应直接面向「共享内核 + 双平台壳层」，避免先建立一套与 macOS 无关的抽象再返工。

| 块 | 必做内容 | 完成标准 |
| --- | --- | --- |
| 1. 基线与 macOS spike | 记录 Windows 三件套、像素一致性、exe 体积、启动和 DPI/多屏基线；实测 SCK 抓屏、CGImage→BGRA、覆盖窗呈现、Core Text、Carbon 热键、NSPasteboard | Windows 基线可复现；macOS 的坐标映射、权限流程、文本和 5K 呈现性能通过实测，再开始大规模抽取 |
| 2. 抽共享 UI 层 `pureshot-ui` | 将 session 状态/布局、canvas 标注模型与软件绘制、render/surface/增量脏区、toolbar/overlays、icons/theme，以及可复用的 settings pages/controls 迁入共享库；定义中性几何、事件和 `TextRun` 模型，并明确坐标契约：原点方向、逻辑点/物理像素、每屏 scale 与跨屏映射 | 共享层不直接调用 Win32；Windows 壳只保留窗口、系统 API 和事件映射，现有交互行为不变 |
| 3. 建平台边界 | `TextEngine`（DirectWrite/GDI ↔ Core Text）；渲染/呈现边界（共享 BGRA Surface，Direct2D 只留 Windows，macOS 用 Core Graphics/CALayer）；抓屏后端（DXGI/GDI ↔ SCK，单帧与录屏流可分开）、`HttpTransport`（WinHTTP ↔ URLSession）；OCR 复用现有 `OcrEngine`；剪贴板、热键、托盘、对话框、显示器、单实例、自启动用 `cfg` facade，不为所有服务强行做 trait | 共享代码只依赖中性接口或数据；Windows/macOS 实现可替换，target-specific 依赖互不链接 |
| 4. 拆配置与持久化 | 把纯 TOML/配置模型与注册表、文件 IO、自启动分开；处理 `%APPDATA%` ↔ macOS Application Support、数据目录和旧配置迁移；移除共享代码中的 `std::os::windows` 依赖 | 两平台使用同一配置模型，Windows 老配置不丢，平台副作用只留在壳层 |
| 5. Windows 壳适配与回归 | `pureshot-app` 改为依赖 `pureshot-ui`；`wnd_proc`、`HWND`、thread_local 窗口状态留在壳层；Direct2D 保留为可选加速后端，软件 Surface 仍是共享基线 | 三件套全绿、像素一致性通过、DPI/多屏冒烟通过、exe 体积与启动不回退 |
| 6. 建 macOS 壳 MVP | 新增 `pureshot-app-macos`：`NSApplication` 主循环、`NSStatusItem`、Carbon 热键、TCC 权限引导、`SCScreenshotManager`、`NSWindow`/`NSPanel` 覆盖层、Core Graphics/CALayer 呈现、Core Text、中文 IME、`NSPasteboard`、`NSSavePanel` | Retina 单屏上可完成热键截图、选区、标注、复制/保存和中文输入；截图像素与系统抓屏一致 |
| 7. 双平台构建、发布与 CI | macOS 依赖全部放在 target-specific dependencies；增加 macOS runner 和双平台 fmt/clippy/test；准备 Info.plist、Developer ID、Hardened Runtime、`notarytool`/`stapler`，按需生成 universal binary | Windows 产物不链接 AppKit/SCK/Core Text；签名公证后的 macOS `.app` 可在无开发工具的 Mac 上启动 |

**推荐顺序**：1 → 2 → 3/4 → 5 → 6 → 7。第 1 块的 macOS spike 可与低风险文件整理并行，但大规模共享层抽取必须等 spike 通过；Windows 第 5 块是进入 macOS MVP 前的强制回归门。

**后置块（不是 macOS MVP 前置）**：录屏需 `Mp4Writer`/音频后端（Media Foundation/WASAPI ↔ AVAssetWriter/SCStream/AVCaptureSession）；OCR 需 Vision 引擎；翻译需 URLSession 传输；长截图需 CGEvent/辅助功能或手动滚动模式；更新器需 app bundle 替换、helper 或 Sparkle；贴图/历史/图片编辑器需要各自的 macOS 壳适配。

**明确不做**：不设计通用跨平台 GUI 框架；不把 WndProc 与 NSWindow 生命周期强行统一成 trait；不复制一份 `pureshot-app`；不引入 Skia/egui/Tauri；没有变体需求时不做 cargo feature，也不为“库测试”迁移现有测试。

## 无本地 Mac 时的验证方案

**结论**：没有本地 Mac 可以完成开发、编译、自动化测试、打包和签名公证，但不能仅凭 Windows 本机或 CI 绿灯宣称 macOS 版已完整验证。推荐「Windows 本机回归 + macOS CI + 至少一次真实 Mac 验收」三层闭环。

| 验证层 | 能验证什么 | 不能替代什么 |
| --- | --- | --- |
| Windows 本机 | 共享几何、标注、配置、拼接、GIF/LZW 等纯逻辑测试；Windows 三件套、像素一致性、体积、启动和交互回归 | 不能证明 macOS 能编译链接，也不能验证 AppKit、TCC、Core Text、Retina 和 macOS 交互 |
| macOS CI / 远程构建机 | macOS 下 fmt、clippy、test、release 构建、链接、`.app` 打包；执行非交互测试；按需完成 Developer ID 签名、`notarytool` 公证和 `stapler` 装订，产出待验收安装包 | CI 绿灯不等于截图权限、真实显示、中文 IME、全局热键和用户体验已通过 |
| 真实 Mac 验收 | 在干净系统上安装 CI 产物，验证权限引导、热键截图、像素一致性、Retina 呈现、标注/撤销、中文 IME、剪贴板、保存、签名与 Gatekeeper、性能及异常恢复 | 这是发布前必须保留的最终验收层；可借用、租用或远程连接实体 Mac 完成 |

**必须真实 Mac 或等价真实 macOS 环境验收的项目**：屏幕录制 TCC 首次授权及授权后重启、Retina/外接显示器与混合 DPI、全局热键在真实用户会话中的行为、中文 IME、窗口层级与点击穿透、剪贴板互操作、5K 呈现性能、公证包在无开发工具机器上的启动体验。CI 可以覆盖其中部分非交互逻辑，但不能替代这些验收。

**推荐执行闭环**：
1. 每次改动先跑 Windows 三件套与既有像素/交互回归，确认共享层没有引入 Windows 回退。
2. 提交后由 macOS runner 跑相同门禁和 release 构建，产出测试报告及带签名的 `.app`；发布标签再执行公证。
3. 借用、租用或远程连接一台实体 Mac，安装 CI 产物，按上述清单验收并把结果写回任务文档；跨屏和录屏等后续能力各自增加对应真机用例。
4. 如果完全无法获得真实 Mac，只能将产物标为「实验版／未完成真机验收」，不能作为稳定版宣称 macOS 已支持。

**不建议**：不要把 Windows 交叉编译当最终 macOS 构建与验证方案；不要把 Windows 上的 macOS 虚拟机或 Hackintosh 当最终验收环境，授权限制、WindowServer、GPU、TCC 和真实显示行为都可能与实体 Mac 不同。

## 实施计划

> **启动条件**：只有用户明确指示「开工／开始实施／继续实施」后才启动下面的开发阶段。用户已明确指示「开工」，主会话按本计划自主连续推进；各批真实状态以轮次记录为准。
>
> **执行方式**：启动后由主会话自主连续推进，不再每批等待用户确认；主会话负责接口、集成、门禁和文档，多个子代理按无重叠模块并行实现。直到范围内批次全部完成，或只剩下明确的外部阻塞项为止。

### 1. 分阶段实施与并行分工

| 阶段 | 交付内容 | 可并行的工作流 | 前置条件与退出门 |
| --- | --- | --- | --- |
| **0. 冻结基线与接口** | 记录 Windows 测试、像素、体积、启动和交互基线；梳理模块依赖与文件边界；确定目标 crate 图、中性类型、trait 和文档模板 | 主会话先串行冻结公共接口；只读子代理可并行盘点依赖、测试盲区和文档缺口，不同时改代码 | **G0**：基线可复现，公共接口、模块归属和文件边界已写入文档；现有 Windows 门禁绿 |
| **1. 共享层垂直抽取** | 建立 `pureshot-ui`；按垂直切片迁移几何、icons/theme/surface、canvas、session、render 和配置模型；Windows 壳适配新边界；测试随实现移动并比较抽取前/后清单；高风险渲染迁移前补绝对 BGRA、文本与坐标 characterization 测试 | 公共接口冻结后，叶子模块可并行迁移；session/canvas/render 等强耦合模块由主会话切成小批次，冲突时串行集成 | **G1**：共享层无直接 Win32/HWND/注册表依赖；测试无静默消失；Windows 三件套、像素一致性、DPI/多屏冒烟、体积与启动均通过 |
| **2. macOS spike 与构建链** | macOS Job 先只选择已经纯化的 core/stitch/ui，平台 facade 完成后再扩展 workspace；实测抓屏、CGImage→BGRA、坐标映射、覆盖窗呈现、Core Text、Carbon 热键、NSPasteboard；准备 `.app` 打包和签名公证流程 | 可拆为抓屏/坐标、AppKit 窗口/热键、文字/渲染/剪贴板、CI/打包四个无重叠工作流；实际编译验证必须在 macOS 环境执行 | **G2**：macOS 编译、链接和非交互测试有真实执行证据，关键 spike 通过。未授权推送、无法运行 macOS CI 或缺少签名凭据时，对应项标记阻塞，不得标记为通过 |
| **3. Windows 回归 + macOS MVP** | 完成 Windows 壳层全面回归；实现 `pureshot-app-macos` 的菜单栏、权限、抓屏、选区、基础标注、复制/保存和基础设置 | Windows 壳回归与 macOS 壳层可并行；macOS 内部分为抓屏/覆盖层、标注/文字/输入、剪贴板/保存/设置等模块，主会话统一集成 | **G3**：Windows 全量回归通过；macOS MVP 有 CI 构建/测试和安装包证据。真实 Mac 验收未完成时，状态只能是「实验版／待真机验收」 |
| **4. 飞书垂直切片验证架构** | 默认并行实现「高亮预设」与「标签（Text 样式）」，分别验证渲染/alpha、全局颜色隔离、TextEngine、IME、文字测量和命中检测 | 两个功能尽量按独立文件/模块拆分；若共同修改 session/layout、render 或 config，主会话先拆接口或改为先后批次，不强行并行 | **G4**：两项均通过 Windows 门禁和 macOS CI；共享契约因实测需要调整时由主会话统一修改并同步文档；真机交互验收单独记录 |
| **5. 批量飞书对齐与硬化** | 按既有优先级分批实施其余 P0/P1；一键打码先完成 OCR/QR、异步、隐私规则和误报设计；巨型文件与窗口 helper 只在触发条件出现时处理 | 按模块拆分多个子代理批次；每批只改声明的文件，主会话串行审查、集成和跑门禁 | **G5**：每批均有测试证据、双平台影响评估和文档更新；最终报告区分已完成、CI 已验证、待真机验收和外部阻塞，不笼统宣称全部完成 |

### 2. 主会话自主连续执行规则

1. **自动选下一批**：每批集成并通过适用的门禁后，主会话直接选择下一个可执行批次，不等待用户逐批确认；常规编译、测试和局部重构问题由主会话或子代理继续修复。
2. **并行有边界**：启动多个子代理前，主会话先冻结共享接口并分配文件/模块边界。子代理不得同时修改同一文件，不得擅自改变公共类型、依赖方向、配置 schema 或平台契约；有冲突时改为串行，不靠合并后猜测意图。
3. **主会话负责集成**：子代理返回改动文件、接口变化、执行的测试命令与结果、剩余风险；主会话审查代码、解决冲突、运行完整门禁，再决定是否进入下一批。
4. **每批留检查点**：及时追加本任务文档的轮次记录，包含本轮范围、改动文件、接口/文档变化、测试命令与真实结果、产物、阻塞项和下一批计划；同步更新 `INDEX.md`。上下文压缩后以文档恢复，不依赖记忆。
5. **失败不隐藏**：门禁失败先定位并修复、重跑；无法修复时保留失败输出和原因。不得用「应该可以」「理论可行」替代验证。
6. **外部阻塞不伪造完成**：真实 Mac、Apple 签名/公证凭据、仓库推送与 Actions 执行权限、需要用户决定的产品语义，均属于外部或方向性阻塞。遇到时精确记录所需输入，该项标记阻塞，同时继续其他独立批次；不因此假装 macOS 稳定版或 CI 已通过。
7. **Git 与发布边界**：自主开发不等于自动提交。未经用户另行明确授权，不 commit、不 push、不向上游提 PR、不发布外部产物；`docs/tasks/` 具体文档仍不提交。规则变化时同步修改 `CLAUDE.md` 与 `AGENTS.md`，提交和发版时另按仓库版本规则执行。
8. **结束条件**：范围内批次全部完成，或只剩外部阻塞项。最终汇报必须列出「已完成／已验证／待真机／阻塞」四类状态及证据，不能只报一个笼统的「完成」。

### 3. 每批固定门禁

- Windows 改动：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`。
- 渲染改动：保留并运行 `incremental_render_matches_full_render_pixel_for_pixel`，并按需增加像素/交互测试；D2D 和真实呈现层仍需人工或真机验收，不把相对一致性测试当成唯一正确性证据。
- 架构改动：检查共享层依赖方向、exe 体积、启动路径和既有 DPI/多屏行为；新增依赖必须说明系统 API 为何不能替代及体积影响。
- macOS 改动：在可用的 macOS runner 或远程 Mac 上执行 fmt、clippy、test 和 release 构建；CI 未实际运行时如实标记。签名、公证和真机验收分别记录，不互相替代。
- 文档改动：设计进 `docs/design/`，运行与构建进 `docs/runtime/`，平台事实进 `docs/platform/`，过程与证据进本任务文档；维护规则同步 `CLAUDE.md`/`AGENTS.md`。

### 4. 已有设计轮次记录

- [x] 第 0 轮：建任务文档，确定三个调研方向与分工。
- [x] 第 1 轮：完成 macOS、架构对抗、飞书价值三路并行调研。
- [x] 第 2 轮：汇总调研证据，移除工期/开发成本估算，形成可行性与架构结论。
- [x] 第 3 轮：按用户选择调整为「架构边界先行 → Windows 回归 → macOS MVP → 少量飞书垂直切片 → 批量功能」，完成本定稿技术设计与自主实施计划；尚未开工。
- [x] 第 4 轮：阶段 0「冻结基线与接口」（2026-12-20 22:37 启动，自动基线与接口冻结完成；文档落地继续并行）
  - 主会话基线已完成（退出码均为 0）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --release`。测试合计 138 passed、1 ignored（OCR live smoke 为 ignored）；release 产物 `target/release/pureshot.exe` 为 1,878,016 字节。release 输出显示本次复用构建缓存，文件时间为 2026-12-18 23:51:39，后续架构批次仍需重新验证。
  - 三路盘点均已完成。静态共有 139 个测试定义，抽取前完整清单已保存到 `docs/tasks/202612/20261218-dec27lee-PFAVLFPM-test-list-before.txt`（`cargo test --workspace -- --list` 退出 0）。关键约束：`SnapWindow` 含 `hwnd`、session/render 测试耦合 OCR `QrDetection`、canvas/layout/size_editor 直接依赖 DirectWrite 文本测量，因此不能按文件名整体搬迁；当前也不能直接给全 workspace 增加 macOS job。
  - 接口冻结：继续复用 core 的 `PhysicalPoint`/`PhysicalRect`/`MonitorInfo`/`CapturedFrame`/颜色类型，本批不改坐标单位、原点或 BGRA 格式；`TextRun` 与 dirty rect 明确为显示器局部物理坐标。`TextEngine`、中性 `SnapRegion`/QR DTO、InputEvent 和 CaptureBackend 不在本批提前实现，留到各自垂直切片。
  - 文档盘点已转为阶段 0 文档落地，仅允许修改定稿指定的设计/运行/平台路由及 CLAUDE.md、AGENTS.md，不改业务代码、CI、用户 README/CHANGELOG 或本任务文档。
  - 曾登记的 CI Release Notes 格式问题已在第 6 轮附批单独修复并通过本地夹具验证；GitHub Actions 仍待授权推送后的真实运行。
  - 人工 DPI/多屏、D2D/软件呈现和冷启动基线仍需在后续门禁补证，不拿自动测试代替。
- [x] 第 5 轮：阶段 1 B1「theme + surface + 根 color_picker」叶子模块迁移（2026-12-20 22:47 启动，自动门禁完成）
  - 主会话已完成：新建 `crates/pureshot-ui/Cargo.toml`、`src/lib.rs`、`src/render/mod.rs`；根 workspace 增加 `pureshot-ui` member/dependency；app 增加依赖，并在 `main.rs` 增加 `pub(crate) use pureshot_ui::{color_picker, theme};`。集成后统一审查并运行完整门禁。
  - 阶段 0 文档落地已完成 11 个文件；主会话复核后同步更新 CLAUDE.md/AGENTS.md 的当前状态和依赖方向，明确 ui 骨架已建立、B1 边界已冻结，macOS/CI/真机仍未验证。
  - 子代理 A 文件边界：移动 `theme.rs`、`render/surface.rs`，调整 Surface 可见性，并修改 `render/mod.rs`、`render/color_picker.rs` 的兼容调用；不碰根 `color_picker.rs`、Cargo 或 main.rs。
  - 子代理 B 文件边界：仅移动根 `color_picker.rs` 并处理其内部导入/测试；不碰 theme/surface、render、Cargo 或 main.rs。两代理在主会话集成前不运行全 workspace 构建，避免中间缺文件状态互相干扰。
  - 兼容合同：app 继续通过 `crate::theme`、`crate::color_picker`、`render::surface` 路径访问；实现只移动一份。Surface 构造改为 `Surface::new`，直接像素写入优先改用现有 `pixels_mut()`，字段保持私有；方法可见性仅开放 app 实际需要的项。
  - 集成验证已完成：首次 fmt 仅发现 surface 两个函数签名排版差异，执行 `cargo fmt --all` 后复检通过；clippy 退出 0；workspace 测试 138 passed、1 ignored，其中 app 82、新增 pureshot-ui 3，`incremental_render_matches_full_render_pixel_for_pixel` 通过。`cargo test --workspace -- --list` 前后名称集合均为 139，`Compare-Object` 结果 `TEST_NAME_DIFF=NONE`，清单保存为 `20261218-dec27lee-PFAVLFPM-test-list-after-b1.txt`。release 实际重新编译退出 0，exe 从 1,878,016 变为 1,880,064 字节（增加 2,048）。边界检索未发现残留 Surface 结构字面量/直接字段访问或新 crate 的 Win32 代码依赖。
  - 本批仅完成自动门禁；人工 DPI/多屏、D2D/软件呈现和冷启动验证仍待补证。macOS CI/签名/公证/真机尚未执行，不得标记通过。

- [x] 第 6 轮：阶段 1 下一批「中性 Snap/QR 边界 + TextEngine」实施设计（2026-12-20 22:55 启动，两路设计均完成）
  - B1 自动门禁已完成，当前架构文档及 CLAUDE.md/AGENTS.md 已同步为真实模块归属；双文件比较除标题和自身称谓外无差异。
  - Snap/QR 设计已用于第 7 轮实施。TextEngine 设计建议「测量先行 + size_editor 作为第一个共享调用方」：中性文本模型和 object-safe测量 trait 进 ui，Windows DirectWrite/GDI adapter 留 app；首批不移动 mask、D2D、FontSet::draw_runs，不增加 Send+Sync，不建立 platform→ui 依赖。
  - B2 必须等待 B0 集成完成后再动 session/mod.rs，避免两批同时修改同一文件；mask/caret、session/layout 与 render 测量调用留后续独立批次。
- [x] 第 6 轮附批（并行独立批次）：修复 CI Release Notes 纯版本号提取
  - `.github/workflows/ci.yml` 现在从 `vX.Y.Z` 提取 `X.Y.Z`，精确匹配 `## X.Y.Z`，以任意下一级 `##` 标题结束；非法 tag、缺少 CHANGELOG 或缺少对应章节均直接失败。
  - 本地从工作流原文提取同一段 PowerShell，在 `docs/tasks/202612/ci-notes-test/` 夹具中验证：当前版本、上一版本边界、非法 tag、缺失章节均通过（`CI_SCRIPT_TESTS_OK`）。YAML 解析与 `git diff --check` 通过。
  - 未提交、未推送，GitHub Actions 尚未真实运行；不能将本地夹具结果写成 CI 已通过。

- [x] 第 7 轮：阶段 1 B0「中性 Snap/QR 数据边界」实施（2026-12-20 23:00 启动，自动门禁完成）
  - 冻结类型：core 新增 `SnapRegion { bounds, elements }`（无 hwnd/WindowId）、`QrDetection { text, is_url }` 和原样 `is_safe_http_url`；OCR 通过 `pub use pureshot_core::{is_safe_http_url, QrDetection}` 保留既有路径，decoder 留在 OCR。
  - 主会话文件边界：`core/src/geometry.rs`、新建 `core/src/qr.rs`、`core/src/lib.rs`、`ocr/src/qr.rs`。上述修改已完成，URL 测试随实现移至 core 但保持原测试名称；主会话定向验证已通过：`cargo clippy -p pureshot-core -p pureshot-ocr --all-targets -- -D warnings` 退出 0；`cargo test -p pureshot-core -p pureshot-ocr` 中 core 5 passed（含移至 core 的 URL whitelist）、OCR 29 passed、1 ignored，解码测试仍通过。结构检索确认三类中性实现均只有一份，OCR 无重复 URL 测试。
  - app 并行边界：session/mod.rs + session/layout.rs 一路；render/mod.rs + overlay.rs 一路。两路均已完成并经主会话复核：session 无 platform/OCR 残留；render fixture 改用 core 类型；overlay 的 `split_snap_windows` 保序拆分 targets/regions，新增 `split_snap_windows_preserves_z_order_and_uia_indexes` 验证顺序及 elements 索引回填，PendingQrResult 改 core 类型，decode 仍调用 OCR，QR epoch/线程逻辑未变。首次 fmt 仅调整新增测试排版，已格式化并复检通过；完整 workspace 门禁后台执行中。
  - 禁止：不引入共享 WindowId，不改 Snap Z 序/索引、QR epoch/线程/取消/消息、坐标、URL 二次校验；不混入胶囊函数或 TextEngine；不改 Cargo、main、platform、pin、render/toolbar。
  - 集成验证已完成：fmt、clippy、test、list、release 均退出 0（首次 fmt 仅排版并已修复）；workspace 139 passed、1 ignored，共 140 个测试定义，像素一致性测试通过。与 B1 清单比较为 139→140，唯一差异是新增 `overlay::tests::split_snap_windows_preserves_z_order_and_uia_indexes`（`B0_TEST_DIFF_EXPECTED_ONLY`），清单保存为 `20261218-dec27lee-PFAVLFPM-test-list-after-b0.txt`。release 实际重编译成功，exe 为 1,879,552 字节，比 B1 减少 512 字节。人工 Z 序/UIA/QR epoch 冒烟仍待补证。

- [x] 第 8 轮：阶段 1 B2a/B2b「TextEngine 测量先行 + size_editor」（2026-12-20 23:13 启动，2026-12-20 23:26 自动门禁及 old/new 差异验证完成）
  - B2a 边界已落地：新增 `pureshot-ui/src/text.rs`，抽 TextStyle/TextAlign/TextRun、FontWeight/TextStyleSpec 及仅含 `measure_width` 的 object-safe `TextEngine: Debug`；公开 app 已使用的 COUNT/ALL/index/helper，DirectWrite metrics 局部变量、mask 元组、px/多行测量留后续批次（后续只读盘点确认当前没有项目自定义 TextMetrics/TextMask 类型）。app/text.rs 保留 DWrite/GDI/mask/D2D、既有 free-function wrapper 和缓存回收，增加零初始化 `windows_text_engine() -> Rc<dyn TextEngine>`，实现委托原函数，不改 Cargo。
  - B2b 边界已落地：将 `size_editor.rs` 移入 ui；`SizeEditorState` 私有持有 `Rc<dyn TextEngine>`，`open` 和 `CaptureSession::open_size_editor` 增加 engine 参数，char_index 改用 trait 测量。只有 overlay、render 测试及 session 测试共 5 个 open 调用点适配，未修改 on_mouse_move 等几十处签名。主会话预先修改 ui lib 和 app main 的模块声明/re-export。
  - 并行边界：子代理 A 只负责新建 ui text.rs + app text.rs；子代理 B 只负责移动 size_editor.rs + session/mod.rs + overlay.rs + render/mod.rs。两路均已完成并经主会话回读，主会话执行 `cargo fmt --all` 后复检通过。
  - 集成验证实际执行：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 均退出 0；workspace 合计 **142 passed、1 ignored，共 143 个测试定义**（app 81、ui 8，OCR live smoke 仍为唯一 ignored），`incremental_render_matches_full_render_pixel_for_pixel` 通过。release 实际重编译成功，exe 为 **1,880,576 字节**，比 B0 的 1,879,552 字节增加 1,024 字节。`git diff --check` 通过，ui 内检索未发现 Win32/HWND/注册表代码依赖（仅 color_picker 文档注释提到解耦）。
  - 带 crate 身份的清单比较通过（`B2_CRATE_AWARE_TEST_DIFF_EXPECTED_ONLY`）：140→143，无删除；仅新增 `size_editor::tests::char_index_at_x_uses_engine_and_utf8_boundaries`、`text::tests::text_style_spec_clamps_scale`、`text::tests::text_style_spec_preserves_family_size_and_weight`；仅有既有两个 size_editor 测试从 `pureshot-app` 移至 `pureshot-ui`，app DirectWrite 两个测试留原地。清单保存为 `20261218-dec27lee-PFAVLFPM-test-list-after-b2.txt`。
  - Old/new 测量探针最终有效：首次使用 Git 暂存区文件得到更早的 rustpin_core 版本，该失败基线已废弃。B2a 子代理按修改前完整 Read 原文重建 `docs/tasks/202612/b2-text-probe-old/src/text.rs`，SHA-256 为 `fb069c535fcc2b717f292ed1706d01e11bada8c012d1103610a045db3094d191`；当前 app/text.rs 为 `e6aba90e41ac077398933a15581b8eeb9672bf656b0a82e6c015751df7fd4cce`。独立探针补齐 windows feature，并在仅探针入口显式调用 `release_dwrite_cache()` 避免线程局部 COM 对象在进程退出时产生非零码；生产代码未为此调整。旧/新可执行文件直接运行均退出 0，WIDTH/WIDTH_PX/MULTILINE/CARET/MASK 完整 stdout 均为 1,681 字节，SHA-256 同为 `e24bab464b1406183f010b77f031ddde41bfa974b15f271afe24bcd3e8134fbe`，逐字节 identical（`B2_OLD_NEW_PROBE_OUTPUT_IDENTICAL`）。输出及探针源码仅保存在本地 `docs/tasks/202612/`。
  - 本批仅完成 Windows 自动门禁及同机 DirectWrite/GDI 探针比较；人工 DPI、CJK/IME、D2D/软件呈现、缓存回收仍待补证。macOS CI、签名、公证和真机验收均未执行。下一批只做 `compute_region_pill_local_rect` 从 render/overlays.rs 下沉到 session/layout.rs，消除 session/layout → render 反向边。

- [x] 第 9 轮：阶段 1 B3「尺寸胶囊计算下沉，消除 session/layout → render 反向边」（2026-12-20 23:26 启动，23:32 自动门禁完成）
  - 已按冻结接口原样移动 `compute_region_pill_local_rect` 到 `session/layout.rs`，由 `session/mod.rs` 以 `pub(crate) use` 重导出，并删除 `render/mod.rs` 旧 re-export；算法、取整、坐标和可见性范围均未变。只修改了 `session/layout.rs`、`session/mod.rs`、`render/overlays.rs`、`render/mod.rs`，主会话串行实施，未改 Cargo、共享层或配置。
  - 调用方已适配：layout 内直接调用，render/overlays 从 `crate::session` 导入，render 与 session 测试使用新路径。检索确认 `session/` 下无 `crate::render` 或 `render::` 残留，反向边已消除，没有保留兼容转发。
  - 实际验证：fmt、clippy、workspace test/list、release 均退出 0；workspace 仍为 **142 passed、1 ignored，共 143 个测试定义**，像素一致性测试通过。与 B2 比较的带 crate 身份清单完全一致（`B3_CRATE_AWARE_TEST_LIST_IDENTICAL`，各 crate 数量及测试名无差异），清单保存为 `20261218-dec27lee-PFAVLFPM-test-list-after-b3.txt`。release 实际重编译成功，exe 保持 **1,880,576 字节**；`git diff --check` 与 fmt 复检通过。
  - 人工 DPI/多屏和真实呈现仍未执行，macOS CI/签名/公证/真机均未执行，不拿本批自动测试替代。

- [x] 第 10 轮：阶段 1 B2c「caret 纯计算下沉与 fallback characterization」（2026-12-20 23:32 启动，23:37 自动门禁及 old/new 差异验证完成）
  - 只读盘点修正：当前没有项目自定义 `TextMetrics`/`TextMask`，mask 是 `(Vec<u8>, usize, usize)`，DirectWrite metrics 是局部变量。本批未迁移 `rasterize_text_mask`、多行测量、D2D 或 HUD/canvas 混合逻辑，未扩展 `TextEngine`，未新增通用 mask 抽象。
  - 已落地接口：ui 新增 `caret_offset_from_mask(mask: &[u8], width: usize, height: usize) -> Option<(i32, i32)>`，只移动 alpha＞16 扫描、inclusive 包围盒及现有 f32 round 中心计算；零尺寸、长度不匹配或无有效墨迹返回 `None`。app 的 `measure_text_caret_offset` 公开签名、`font_px.max(10)`、64 项缓存及回收不变；私有 `caret_offset_with_fallback` 保留「有 mask 无墨迹 → `(2, round(mh*0.5))`」和「光栅化失败 → `(2, round(px*0.68))`」两套不同 fallback。
  - 文件边界实际仅修改 `pureshot-ui/src/text.rs`、`pureshot-app/src/text.rs`、本地当前版探针副本及任务文档；未改 Cargo、模块声明、session/layout/render、canvas、HUD、config 或 platform，主会话串行实施。
  - 新增测试实际通过：ui 的 `caret_offset_from_mask_preserves_threshold_bounds_and_rounding` 固定 16/17 阈值、single/inclusive bounds、odd/even round；`caret_offset_from_mask_rejects_empty_and_invalid_buffers` 固定全零、全≤16、零尺寸、长度不匹配及乘法溢出输入；app 的 `caret_offset_preserves_empty_mask_and_rasterization_fallbacks` 固定两种不同 fallback。
  - 过程失败与修复：首次完整门禁 fmt 通过，但 clippy 因 ui 测试 `even[1 * 4 + 1]` 触发 `clippy::identity_op` 退出 101，尚未进入全量测试；已将两个坐标改为直接索引 5/15 并保留坐标注释，未放宽 lint。定向 ui clippy 及测试通过后重跑完整门禁。
  - 最终实际验证：fmt、clippy、workspace test/list、release 均退出 0；workspace 合计 **145 passed、1 ignored，共 146 个测试定义**（app 82、ui 10），像素一致性测试通过。与 B3 的带 crate 身份清单比较为 143→146，无删除，仅上述 3 个预期新增（`B2C_CRATE_AWARE_TEST_DIFF_EXPECTED_ONLY`），清单保存为 `20261218-dec27lee-PFAVLFPM-test-list-after-b2c.txt`。release 实际重编译成功，exe 保持 **1,880,576 字节**；`git diff --check` 与 fmt 复检通过。
  - 刷新当前版探针并直接运行旧/新可执行文件，二者均退出 0；完整 stdout 仍为 1,681 字节，SHA-256 同为 `e24bab464b1406183f010b77f031ddde41bfa974b15f271afe24bcd3e8134fbe`，并与 B2 前基线一致（`B2C_OLD_NEW_PROBE_OUTPUT_IDENTICAL`）。人工 IME/D2D/呈现及 macOS CI/签名/公证/真机均未执行。下一批 B2d 目前仅进行测量调用方只读盘点，尚未修改调用方。

- [x] 第 11 轮：阶段 1 B2d「选区尺寸胶囊布局垂直切片」（2026-12-20 23:42 启动，23:47 自动门禁及真实 engine old/new 验证完成）
  - 只读盘点共找到 text.rs 外 26 个生产测量调用点，本批只处理已经纯化、同时服务 session 命中与 render 绘制/脏区的 `compute_region_pill_local_rect`。未给 `CaptureSession` 增加 engine，未扩展 `TextEngine`，未迁移任意 font_px、多行、canvas、translate、pin、QR、toolbar 或 settings 调用方。
  - 已落地接口：新增 `pureshot-ui/src/layout.rs` 并导出 `compute_region_pill_local_rect(sel, mb, scale, label, engine: &dyn TextEngine) -> Option<PhysicalRect>`；app `session/layout.rs` 保留原 `pub(crate)` 同名同签名 facade，现有 session re-export 和 render/session 调用方全部不变。ui 实现只在原可见性判断后调用一次测量，原始 scale、ceil/round、20/26/10 间距、x clamp、上下翻转和显示器局部物理坐标均保留。
  - 主会话未采用盘点建议中的热路径 `Rc` 分配：仅将现有零大小 `WindowsTextEngine` 改为 `pub(crate)`，facade 借用局部值传入 `&dyn TextEngine`。实际只新增 ui `layout.rs`，修改 ui `lib.rs`、app `session/layout.rs`、app `text.rs` 及本地探针/文档；未改 `session/mod.rs`、render、Cargo、config 或 platform。
  - 永久测试新增 3 个并通过：`region_pill_uses_engine_and_preserves_ceil_and_flip` 固定 engine 参数/次数、ceil 和上下翻转；`region_pill_preserves_scale_rounding_and_monitor_edges` 固定 1.0/1.25/1.5/3.0、左右 clamp 和极小监视器；`region_pill_skips_measurement_for_invisible_selection` 固定四个方向不可见时不测量。
  - 真实 engine 差分：移动前临时探针退出 0，记录 10 组 PILL 输出到 `b2d-pill-old-output.txt`，源码保存为 `b2d-pill-probe.rs`；移动后同一探针再次退出 0，10 组输出逐行相同（`B2D_REAL_ENGINE_PILL_OLD_NEW_IDENTICAL`，见 `b2d-pill-new-output.txt`）。临时探针已从 crates 删除，最终检索及测试清单均无 `b2d_probe`/`print_region_pill_rects` 残留。
  - 最终实际验证：fmt、clippy、workspace test/list、release 均退出 0；workspace 合计 **148 passed、1 ignored，共 149 个测试定义**（app 82、ui 13），像素一致性及既有 session/render 集成测试通过。与 B2c 的带 crate 身份清单比较为 146→149，无删除，仅上述 3 个 ui layout 新增（`B2D_CRATE_AWARE_TEST_DIFF_EXPECTED_ONLY`），清单保存为 `20261218-dec27lee-PFAVLFPM-test-list-after-b2d.txt`。release 实际重编译成功，exe 保持 **1,880,576 字节**；`git diff --check` 与 fmt 复检通过，ui 无新增 Win32 依赖。
  - 人工 DPI/IME/D2D/呈现及 macOS CI/签名/公证/真机均未执行。下一候选切片目前仅进行只读评估，未叠加代码修改。

- [x] 第 12 轮：阶段 1 B2e「tooltip 纯度量下沉」（2026-12-20 23:51 启动，23:57 自动门禁及真实 engine old/new 验证完成）
  - 候选对抗结论：`truncate_single_line` 目前只有二维码菜单一个消费者，`compute_shortcut_guide_layout` 直接绑定 `CaptureSession` 并调用 `toolbar_layout`，均未纳入本批。只将输入输出已中性、主题度量已在 ui、并服务截图工具栏/图片编辑器/录屏/长截图的 `measure_tooltip` 下沉。
  - 已落地接口：在既有 ui `layout.rs` 追加 `measure_tooltip(label, keys, scale, engine: &dyn TextEngine) -> (tip_w, tip_h, label_w, key_widths)`，未新增公共结构体或 trait。app `floating_ui.rs` 保留原三参数同签名 facade，局部借用已有 `pub(crate)` 零大小 `WindowsTextEngine`，不使用 Rc，所有调用方不变。实际只修改 ui `layout.rs`、app `floating_ui.rs` 及本地探针/文档，未改 Cargo、依赖方向或其他模块。
  - 不变量已保留：先经 `ToolbarTheme::for_scale` 夹紧 scale，label 按 UiRegular 测一次，keys 按原顺序最多前三个且按 UiCaption 测量；原 ceil/round、4/11/20 像宽度、5 像 gap、pad_x、tip_h 加法顺序、空 label/key 行为及未使用槽位 0 均未变。未合并重复测量，未改缓存、DirectWrite 懒初始化或 fallback。
  - 永久测试新增 3 个并通过：`tooltip_measurement_uses_engine_and_preserves_metric_rounding` 固定文本/style/scale/顺序/次数及小数取整；`tooltip_measurement_preserves_scale_clamp_and_theme_metrics` 固定 1.0/1.25/1.5/3.0及越界 clamp 的主题度量；`tooltip_measurement_preserves_key_cap_min_width_and_empty_inputs` 固定空 label/key、0–4 keys、最小 key 宽、前三 key 截断和未使用槽位。既有 B2d 函数与测试未变，layout 共 6 个测试通过。
  - 真实 engine 差分：移动前探针退出 0，完整提取 48 条记录到 `b2e-tooltip-old-output.txt`（12 组 TOOLTIP 及对应 WIDTH f32 bits），源码保存为 `b2e-tooltip-probe.rs`；移动后同一探针再次退出 0，48 条记录逐行相同（`B2E_REAL_ENGINE_TOOLTIP_OLD_NEW_IDENTICAL`，见 `b2e-tooltip-new-output.txt`）。临时探针已删除，最终检索及清单均无 `b2e_probe`/`print_tooltip_metrics_and_width_bits` 残留。
  - 最终实际验证：fmt、clippy、workspace test/list、release 均退出 0；workspace 合计 **151 passed、1 ignored，共 152 个测试定义**（app 82、ui 16），像素一致性通过。与 B2d 的带 crate 身份清单比较为 149→152，无删除，仅上述 3 个 ui 新增（`B2E_CRATE_AWARE_TEST_DIFF_EXPECTED_ONLY`），清单保存为 `20261218-dec27lee-PFAVLFPM-test-list-after-b2e.txt`。release 实际重编译成功，exe 为 **1,880,064 字节**，比 B2d 减少 512 字节；`git diff --check` 与 fmt 复检通过，ui 无新增 Win32 依赖。
  - 人工 DPI/IME/D2D/呈现及 macOS CI/签名/公证/真机均未执行。下一批转向「非文本且确有共享价值」的只读评估，不为了凑批次继续零散搬函数。

- [x] 第 13 轮：阶段 1 B2f「马赛克模型与 BGRA 像素核垂直迁移」（2026-12-21 00:03 启动，00:24 审查修复及最终门禁完成）
  - 候选对抗结论：translate 仅服务非 MVP 的翻译流程，popover 仍含 Win32 RECT/HWND 且消费者不在 MVP 前置，config 整体耦合 OCR/注册表/文件 IO，均不适合当前小批次。马赛克明确属于 macOS MVP，软件与 D2D 已共用同一分派，故只迁 `StrokeMode`、`MosaicEffect`、`draw_mosaic_annotation` 及两个私有像素核；canvas 几何、config、translate、popover 不混入。
  - 冻结接口：ui 新增 `canvas` 模块，公开路径为 `pureshot_ui::canvas::{StrokeMode, MosaicEffect, draw_mosaic_annotation}`。枚举 variants/derives、`MosaicEffect::ALL` 顺序及中文 label 原样移动；函数参数顺序和返回值不变，`draw_mosaic_rect`/`draw_blur_rect` 保持私有。app `canvas/mod.rs` 以 `pub use` 重导出两个枚举，`canvas/draw.rs` 仅保留 `pub(super) use` 重导出函数，直接维持软件及 D2D 的既有路径，不增加 wrapper、trait 或通用渲染框架。
  - 文件边界：只修改 ui `lib.rs`，新增 ui `canvas/mod.rs`、`canvas/mosaic.rs`，修改 app `canvas/mod.rs`、`canvas/draw.rs` 及本地探针/文档；不改 `canvas/d2d.rs`、session、render、image_editor、config、Cargo 或平台 crate。主会话串行实施，先录制基线再移动。
  - 像素不变量：`width` 是每行 stride，`origin`/`clip` 保持全局物理坐标；保持裁剪顺序、原点减法、边界 clamp、block size max(4)、brush radius round().max(4)、rect/brush 不同 strength 预处理、radius 2..=18、水平后垂直整数除法及写入区 Alpha=255。只修改传入 BGRA，裁剪外及 stride padding 字节不变，不引入 HWND/HDC/D2D/注册表/文件/全局缓存，不合并进 Surface 混合逻辑，不悄悄改变 invalid buffer 前置条件。
  - 永久测试预期新增 5 个 ui 测试（当前 152→157，app 82 不变、ui 16→21）：pixelate 的非零 origin/clip、stride padding 与边缘块绝对 BGRA；blur 的两步整数除法绝对 BGRA；brush 的 radius/strength/重叠及裁剪外字节；空交集和单像素 blur 目标全缓冲不变；effect ALL 顺序与 label。夹具必须能区分算法意图，不用随机快照或仅相对渲染比较。
  - 旧/新证据：先在 app `canvas/draw.rs` 加入临时 `#[cfg(test)]` 探针，覆盖 rect/brush × pixelate/blur、非零 origin/clip、空交集、单像素、多 strength/radius、重叠点及 stride padding，输出每个固定矩阵的完整字节 hex。移动后运行相同探针逐行比较，最终删除探针。完成门为完整 fmt/clippy/test/list/release、最终清单仅新增上述 5 项、既有 session/config/incremental 测试通过及 exe 体积记录；D2D 真实呈现和 macOS Retina 另需独立验证。

  - 基线与实施进度：移动前临时探针退出 0，记录 14 组完整 BGRA hex 到 `b2f-mosaic-old-output.txt`，源码保存为 `b2f-mosaic-probe.rs` 并通过同一 `include!` 在旧/新两次编译。ui 模块及 app re-export 落地后，新增 5 个绝对像素/模型测试全部通过；同一探针再次退出 0，14 组完整缓冲逐行相同（`B2F_FULL_BGRA_OLD_NEW_IDENTICAL`，见 `b2f-mosaic-new-output.txt`；旧/新输出均为 5,000 字节，SHA-256 同为 `98e64fb13c446df054f0c83241b1455d0a4ffe5db3e7b950c898b4d7f4da3b1d`）。临时 include 已删除，app 旧像素核及失效枚举导入已清理，最终检索无探针残留。完整门禁已通过：fmt/clippy/test/list/release 均退出 0，workspace 为 **156 passed、1 ignored，共 157 个测试定义**（app 82、ui 21），像素一致性通过；与 B2e 的带 crate 身份清单比较为 152→157，无删除，仅预期 5 个 ui 新增（`B2F_CRATE_AWARE_TEST_DIFF_EXPECTED_ONLY`），清单保存为 `20261218-dec27lee-PFAVLFPM-test-list-after-b2f.txt`。release 为 **1,880,064 字节**，与 B2e 相同。初次门禁通过，随后进入独立审查与修复。

  - 独立审查与修复：审查确认了新公开函数的数值前置条件未写明、blur brush 自比对、pixelate 单块夹具、brush uniform/单点夹具等测试有效性问题，并另指出图块 origin 导致预览/导出差异的 **pre-existing** 逻辑风险。已将公开契约写为 `strength 4..=48`、Brush `brush_radius` 有限的 `3.0..=50.0`（UI brush size 6..=100 的一半）、完整 stride BGRA 缓冲及坐标不溢出前提，并显式记录非法输入的 panic/不保证返回边界，不新增静默恢复或改变既有算法；pre-existing 的图块 origin 差异只登记，不在本次保真迁移中顺手修改。
  - 测试已加强但数量仍为 5：pixelate 增加完整块/右底残余块/多块推进及 max(4) 反证；blur 改为非零 origin/clip 的独立绝对期望；brush pixelate 改用非均匀 16×16 缓冲、radius 6.5 及独立 4×4 块颜色，blur brush 改用旧版 512 个 hex 字符完整期望，并增加重叠多点、原顺序、首点及反序断言。过程中一次新增夹具误用 `Vec::with_capacity` 后按索引写像素导致测试失败，已改为 `vec![0; len]` 并重跑通过，未掩盖失败。
  - 独立临时 workspace `docs/tasks/202612/b2f-mutation/` 已实际执行 7 组变异：`blur_origin_index`、`pixelate_min_block`、`pixelate_block_advance`、`brush_floor_radius`、`brush_double_strength`、`brush_take_one`、`brush_reverse_points`。全部以退出 101 及对应测试断言失败告终（不是编译错误），日志逐项保存在该目录；恢复原始源码后基线再次退出 0（`restored.log`，`MUTATION_FAILURES=[]`）。生产源码未被变异实验修改。加强后的完整门禁已通过：fmt/clippy/test/list/release 均退出 0，workspace 仍为 **156 passed、1 ignored，共 157 个测试定义**（app 82、ui 21），像素一致性通过；审查前/后的带 crate 身份清单完全一致（`B2F_REVIEW_TEST_LIST_IDENTICAL`），最终清单保存为 `20261218-dec27lee-PFAVLFPM-test-list-after-b2f-review.txt`。release 仍为 **1,880,064 字节**，`git diff --check` 与 fmt 复检通过。

  - 剩余风险与下一步：人工 DPI/多屏、真实 D2D/呈现、冷启动、IME 及 macOS CI/签名/公证/真机均未执行，阶段 1 G1 不能仅凭自动门禁标记完成；图块 origin 的预览/导出一致性作为 pre-existing 待办保留。下一批是否实施 MVP canvas 几何、config 或转入外部阻塞，目前仅进行只读评估，不预设结论。

- [x] 第 14 轮：阶段 1 B2g「canvas 纯几何簇（最后一个零散抽取批次）」（2026-12-21 00:30 冻结并启动，00:44 自动门禁、old/new 差分及变异反证完成）
  - 范围与停止线：只迁移已被 session/render/image_editor/软件绘制共同使用、且属于 MVP 箭头/形状/吸附路径的 `quad_bezier_midpoint`、`quad_control_from_midpoint`、`sample_quad_bezier`、`dist_to_quad_bezier`、`quad_bezier_bounds`、`snap_45_degrees`、`dist_to_segment`。`sample_quad_bezier` 必须随簇公开，因为 app 软件渲染仍直接调用；不接受该前提就停止，不复制算法或只搬零散子集。B2g 后不再抽形状枚举、样式、toolbar bounds、AnnotationCanvas 或撤销栈；config/平台 store 因完整 schema、旧配置兼容和平台目录尚未冻结，不纳入。
  - 冻结接口与文件：新增 ui `canvas/geometry.rs` 并在 ui `canvas/mod.rs` 导出 `geometry`；七个函数参数顺序、返回值和数值算法原样移动。app `canvas/draw.rs` 对四个既有公开函数使用 `pub use`、对 `sample_quad_bezier`/`dist_to_segment`/`quad_bezier_bounds` 使用 `pub(super) use`，保留现有调用及临时探针路径；预计 `canvas/mod.rs` 无需修改，以编译和调用方检索验证。不改 Cargo、ui `lib.rs`、session、render、image_editor、d2d、config 或平台 crate。
  - 数值契约：只承诺当前调用域，相关 i32 加减、rect right/bottom 不溢出且浮点中间量有限，不对非法输入新增静默恢复。保持 None 的整数除法截断、Some 的 f32 round、control 距离 <=6 返回 None、采样长度估算/6 并 clamp 16..=96 及 steps+1 点、曲线距离为采样折线各段最小值、线段 len_sq>0.0001 及投影 clamp、bounds 为控制多边形保守包围盒、snap 的 dist<1/45°扇区/round。模块文档明确跨平台浮点最后位需真实 macOS 验证，不同平台不得提前声称 bit-identical。
  - 证据与永久测试：先用同一本地 include 探针记录固定输入的完整采样点、point/rect、距离 f32::to_bits，以及非零 origin/clip 的弯曲箭头和折线软件路径完整 BGRA；移动后逐行比较并删除探针。新增 5 个 ui 绝对测试（157→162，app 82 不变、ui 21→26）：midpoint/control 取整及 6px 阈值；线段/曲线距离的投影、退化及 None 分派；采样数量/上下 clamp/点序列及折线近似；直线规范化与控制多边形 bounds；snap 方向扇区、负坐标、round 和重合点。永久期望独立硬编码，不拿 app wrapper 与 ui 自比对。
  - 完成门：完整 fmt/clippy/test/list/release、既有 session/render 像素测试通过、最终清单仅新增上述 5 项、old/new 几何与完整 BGRA 相同、exe 体积及依赖方向记录。对 6px 阈值、采样 clamp、None 分派、bounds 和 snap 至少各做一个能实际失败的独立变异反证。人工呈现和 macOS 数值/Retina/CI/真机另行标记；B2g 后停止阶段 1 零散抽取，转入外部阻塞与剩余人工验收登记。
  - 实际文件与接口：新增 `crates/pureshot-ui/src/canvas/geometry.rs`，在 ui `canvas/mod.rs` 公开 `geometry`；七个函数的参数、返回值和计算顺序原样移动，`sample_quad_bezier` 按冻结前提在 ui 公开。app `canvas/draw.rs` 删除旧定义，四个既有公开函数改为 `pub use`，其余三个改为 `pub(super) use`；编译及调用方检索确认 app `canvas/mod.rs` 本批无需修改。未改 Cargo、ui `lib.rs`、session、render、image_editor、d2d、config 或平台 crate，无新增依赖和启动路径变化。
  - old/new 证据：迁移前探针退出 0。原计划「24 组」漏计距离用例，实际为 **25 组**（23 组几何记录 + 2 组完整软件 BGRA），已按真实输出更正，没有删减基线。迁移后相同 include 探针退出 0，25 行逐字节相同，输出 SHA-256 均为 `51c723e643a5a716cfcb73317a1c2716e12299e8335b84c1b6fdd42607963c96`；两组 BGRA 均为 12,288 字节。证据见 `b2g-geometry-old-output.txt`、`b2g-geometry-new-output.txt` 及对应 raw 日志。临时 include 已删除，`crates/` 检索无 `b2g_probe`、探针测试名或探针文件包含残留。
  - 永久测试与完整门禁：新增上述 5 个 ui 独立绝对期望测试（非零浮点距离使用 1e-6 绝对容差，已知采样点的零距离保持精确断言；Windows 最后位一致性只由 old/new 探针证明），ui 21→26、app 保持 82。`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 均实际退出 0；workspace 为 **161 passed、1 ignored，共 162 个测试定义**。带 crate 身份的清单比较为旧 157、新 162、新增 5、删除 0，且新增项完全匹配预期（`b2g-test-list-compare.txt`）。比较脚本首次把 Doc-tests 的 0 计数误归入 ui 而触发自身断言，修正段落解析后重跑通过；这是证据脚本问题，不是生产测试失败。release 为 **1,880,576 字节**，较 B2f 增加 512 字节，SHA-256 为 `6ed45260dba6fc5555e3b0988b25b3a88683d1cf7eb3525b93227f7f092da03b`。
  - 独立变异反证：`docs/tasks/202612/b2g-mutation/` 仅包含 core/ui 的临时 workspace，未变异基线退出 0。实际执行 `midpoint_none_round`、`control_threshold_strict`、`sampling_lower_clamp`、`sampling_upper_clamp`、`none_dispatch_zero`、`curve_distance_chord`、`bounds_ignore_control_max_x`、`snap_floor_sector`、`snap_trunc_coordinate`、`segment_no_projection_clamp`、`segment_degenerate_divide_zero` 共 **11 组**；全部以退出 101、运行 26 个测试及对应绝对断言失败告终，均不是编译错误。恢复后基线再次退出 0，生产 `geometry.rs` 前后 SHA-256 均为 `c242a02083313ccf7832e8a1c4800d9ce956e64a8b3de9a87508256e84159e16`，生产源码未被变异实验修改。
  - 停止线与剩余风险：B2g 后不再抽形状枚举、样式、toolbar bounds、`AnnotationCanvas` 或撤销栈。config/平台 store 等待完整 schema、旧配置兼容、平台目录注入和真实壳层消费契约；macOS runner、真实 Mac、Actions 推送授权及 Apple 签名/公证凭据仍是外部阻塞。人工 Windows DPI/多屏、真实 D2D/呈现、冷启动、IME 尚未执行，阶段 1 G1 不能仅凭自动门禁标记完成；跨平台浮点最后位也尚需真实 macOS CI/spike 验证。B2f 的图块 origin 预览/导出差异及早期 B0 冒烟待办继续独立保留。

- [x] 第 15 轮：阶段 2「纯共享 crate 的 macOS CI 与本地目标检查」（2026-12-21 08:15 冻结并启动，08:19 本地配置及补充验证完成）
  - 范围：按实施计划进入阶段 2，先只覆盖已盘点为纯逻辑的 `pureshot-core`、`pureshot-stitch`、`pureshot-ui`。在现有 workflow 增加独立 `macos-pure-crates` Job，使用 macOS 14 runner，执行 fmt、针对这三个 package 的 clippy/test/release build；不运行仍含 Win32 的全 workspace，不新增 `.app`、签名、公证或对外发布步骤。
  - 文件与接口边界：修改 `.github/workflows/ci.yml`、`docs/runtime/build-and-verify.md` 及本地任务文档；因“当前没有 macOS Job”的事实变化，同步 `docs/design/architecture.md` 和 `CLAUDE.md`/`AGENTS.md` 中受影响的状态表述。保留现有 Windows Job 和 Release 提取逻辑，不改 Cargo、crate 源码、公共接口或依赖。主会话串行实施，不启动写代码子代理。
  - 本地补充验证：安装 `aarch64-apple-darwin` Rust 标准库后，对三个 package 执行 `cargo check --target aarch64-apple-darwin --all-targets`；这只是跨目标类型检查，不代替真实 macOS 编译、链接、测试或真机验收。另做 YAML 解析、workflow 结构断言和 Windows 完整门禁。
  - 完成门与证据边界：本地命令必须实际执行并记录退出码；workflow 只能标记为「已添加、待 Actions 实际运行」，不得标为 macOS CI 通过。真实 runner、推送授权、`.app`、签名/公证和真机仍分别登记。完成本批后继续选择可本地验证的独立待办，不把外部阻塞误写成整个计划结束。

  - 实际改动：`.github/workflows/ci.yml` 新增 `macos-pure-crates`（`macos-14`，仅 `contents: read`），依次执行 fmt、三个纯 package 的 clippy/test/release build；现有 `windows-build` 及 Release 逻辑保留。同步更新 `docs/runtime/build-and-verify.md`、`docs/design/architecture.md`、`CLAUDE.md`/`AGENTS.md`，统一写成「Job 已配置、Actions 未运行」。未改 Cargo 或 crate 源码。
  - 实际验证：`rustup target add aarch64-apple-darwin` 退出 0；三个 package 的 `cargo check --target aarch64-apple-darwin --all-targets` 在 dev 和 release 下均退出 0（`macos-pure-check.log`、`macos-pure-release-check.log`）。CI 中的四条 package 命令在本机均退出 0；PyYAML 解析及 Job 范围/命令/权限断言通过，`windows-build` 仍存在。本机未安装 `actionlint`，该项未运行。完整 Windows fmt/clippy/test/list/release 均退出 0，仍为 **161 passed、1 ignored，共 162 个测试定义**，像素一致性通过；release 保持 **1,880,576 字节**，SHA-256 仍为 `6ed45260dba6fc5555e3b0988b25b3a88683d1cf7eb3525b93227f7f092da03b`。
  - 证据边界与下一步：没有 push，GitHub Actions 没有实际运行；没有真实 macOS 链接、测试执行、`.app`、签名、公证或真机证据，阶段 2 G2 尚未完成。跨目标 `cargo check` 只是补充证据。下一批继续处理可本机复现的马赛克图块预览/导出待办，不因 macOS runner 缺失而停止其他独立工作。

- [x] 第 16 轮：图片编辑器已提交马赛克的预览、导出与缓存一致性修复（2026-12-21 08:19 启动，09:01 最终门禁及复审完成）
  - 需求与假设：B2f 独立审查登记的 pre-existing 风险需要实际复现。当前预览经 `image_editor/render.rs` 的 `AnnotationTileCache` 按视口图块渲染，导出经 `ImageEditorDoc::export_frame` 在完整帧合成；马赛克的块均值和模糊窗口可能受图块可见边界影响。先比较同一文档的完整帧与多个图块，区分「单纯 origin 变化」「clip/图块边界」和「软件/D2D 分派」三类原因，不按审查措辞直接改算法。
  - 冻结初始边界：先只添加本地 characterization 探针和永久回归测试，生产修改候选限于 `image_editor/render.rs` 的图块源范围、`crates/pureshot-ui/src/canvas/mosaic.rs` 的纯像素核及直接相关测试；任何公共接口变化必须先在此轮明确冻结。不改配置、session、D2D 矢量绘制或无关渲染逻辑。
  - 验证设计：固定非均匀 BGRA，覆盖 Rect/Brush × Pixelate/Blur、马赛克跨图块边界、不同 origin/clip 及完整帧导出；比较重叠区域完整字节，并保留裁剪外字节不变断言。若复现，测试必须在修复前实际失败，修复后通过；对块边界或图块范围做独立变异反证。最后运行完整 Windows 门禁、测试清单比较和 release 体积记录。
  - 证据边界：纯内存比较不替代真实 D2D 呈现和 macOS Retina 验收；macOS CI Job 仍只是已配置、未运行。

  - 基线与根因：初版线性渐变及块对齐夹具未复现部分差异，已记录为无效阴性，没有据此下结论。改用非线性固定 BGRA 和非块对齐坐标后，纯内核完整帧/裁剪图块对照实际出现 Rect Pixelate 14241、Rect Blur 808、Brush Pixelate 1849、Brush Blur 172 个差异像素；实际图片编辑器大图零边距探针也分别复现 Rect Pixelate 4096、Rect Blur 512、Brush Pixelate 1849、Brush Blur 172。根因是图块没有提供完整效果源区域，而不是单纯 origin 或 D2D 特有。
  - 实际修复：`image_editor/render.rs` 新增私有 `annotation_tile_rect`，在原有视口 pad 范围上并入与 `vis_src` 相交、且已 clamp 到图像内的完整 Rect/Brush 源区域；已提交items及draft均覆盖，Brush 半径计算与既有内核一致。未新增公共接口，未改共享像素算法、完整帧导出、session、D2D 矢量路径或配置。ui `mosaic.rs` 仅补充文档：`clip` 同时限制写入和参与计算的源像素，调用方需提供完整效果区域。临时纯内核探针已删除。
  - 永久测试：新增 `mosaic_tiles_match_full_export_with_padding` 和 `mosaic_tiles_match_full_export_without_padding`，覆盖 Rect/Brush × Pixelate/Blur、非线性像素、多图块及整个视口重叠区完整字节。最终断言形式在修复前均实际退出 101 且对应测试失败（`b2h-padding-test-before-fix.log`、`b2h-zero-padding-test-before-fix.log`）；修复后均退出 0（`b2h-*-full-region-after-fix.log`）。既有 UI 测试继续覆盖裁剪外字节不变。
  - 独立变异：`docs/tasks/202612/b2h-mutation/` 为完整临时 workspace。首次基线因夹具漏复制 `assets/` 编译失败，已排除且不计入证据；补齐后基线 2 个目标测试通过。`disable_all_mosaic_expansion`、`ignore_rect_source_area`、`ignore_brush_source_areas`、`brush_source_radius_minus_one` 共 4 组均退出 101、对应永久测试断言失败且非编译错误；恢复后 2 个测试再次通过，生产 `render.rs` 哈希未变。
  - 当前门禁：完整 fmt/clippy/test/list/release 及 macOS 纯 crate 目标检查均退出 0；清单为 162→164，仅新增上述 2 个 app 测试，删除 0，当前 **163 passed、1 ignored，共 164 个测试定义**（app 84、ui 26），增量/全量像素测试通过。release 为 **1,881,600 字节**，SHA-256 `7533ba1d3529f2af70a9423eda9215ff982d2c0a0134430f91f95af08417ffaa`。独立只读审查已返回并发现高严重度问题，本轮继续返修，暂不标记完成。

  - 审查返修与方案修正：独立只读审查用独立整数核计算指出，扩区域方案会引入新的跨 vis 缓存误命中，且前序 item/Brush point 对后续马赛克源像素的修改没有纳入依赖闭包；这些结论必须用 Rust 测试复核，不能直接采信其数值。弃用当前扩区域方案，改为「含马赛克时按 `(frame_epoch, canvas_fp)` 缓存完整合成帧，非马赛克保留原 pad 图块及缓存行为」。完整帧与视口无关，同时覆盖缓存键和 Z 序源依赖；草稿变化时正确性优先重新合成，性能风险另行记录，不声称已优化。
  - 返修验证边界：将审查的双 item 跨 vis 缓存反例、Rect Z 序反例和多点 Brush Z 序反例分别写成永久 Rust 测试，并把周期行夹具改为含 x/y 的非周期二维哈希及脉冲。替换实现前，这些测试必须在实际代码上失败；替换后比较完整视口字节。水印 origin 与导出路径需先读代码确认，不在修复中顺手改变无关语义。
  - 独立登记且不混入本修复：审查另指出「拖拽第一个马赛克时快捷键导出可能得到未打码原图／草稿与 guide 语义不一致」和「截图选区预览 clip 与完整 snapshot 导出的源区域不同」。二者均为 pre-existing 且涉及产品导出语义，分别登记为后续独立任务；本轮不直接清空草稿、不擅自删除选区 clip，也不把它们写成已修复。

  - 复审结论与补充验证：同一审查代理复审确认，完整帧方案在静态调用链上已关闭跨 vis 缓存误命中和 Rect/Brush Z 序源依赖，非马赛克局部路径及 watermark anchor 等价，未发现新的生产像素正确性缺陷。剩余中等级测试缺口是「像素通过不证明全图缓存确实复用」及缺少 frame_epoch 失效变异；补充跨 vis sentinel 复用测试、frame_epoch 失效测试和对应变异，另补 watermark＋Mosaic＋非零 orig_origin 组合，并将夹具 alpha 改为非固定值。完整帧在内容变化时重合成及 4K 峰值内存仍是未实测性能风险，不声称已优化。
  - 草稿风险实际复现：临时 `b2i_draft_export_probe` 退出 0，输出首个 `items=0/draft=true` 时 `first_export_equals_original=true`；提交一个 item 后新增 draft 时 `draft_changes_export=true`。日志见 `b2i-draft-export-probe.log`。该临时测试随后删除，不把探针留在最终清单；导出语义仍按第 17 轮等待产品决策。

  - 最终实现与完成边界：已撤消前述扩区域方案。最终由 `canvas_has_mosaic` 分流，含马赛克时 `required_rect`/`tile_rect` 均为完整图像，按 `frame_epoch`、`canvas_fp`、矩形包含和缓冲长度复用完整合成帧；非马赛克保留原 pad 局部图块及跨 vis 缓存。未新增公共接口，未改共享像素算法。独立复审确认跨 vis 缓存和 Rect/Brush Z 序问题已在静态调用链上关闭，watermark anchor 等价。本轮只标记「图片编辑器已提交马赛克的预览、导出与缓存一致性」完成，不把活跃 draft 导出或截图选区问题写成已修复。
  - 最终测试与变异：最终新增 10 个 app 测试，覆盖整个视口字节、跨 vis 缓存、Rect/Brush Z 序、内容指纹、非马赛克局部缓存、真实 100% blit、sentinel 证明的全图缓存复用、frame_epoch 失效，以及 watermark＋Mosaic＋非零 orig_origin；夹具为非周期二维哈希、脉冲和非固定 alpha。关键反例在旧方案上已实际失败。最终独立 workspace 六组变异 `final-disable-mosaic-detection`、`final-force-all-annotations`、`final-clip-to-viewport`、`final-ignore-canvas-fingerprint`、`final-disable-cache-reuse`、`final-ignore-frame-epoch` 均退出 101 且对应断言失败、非编译错误；基线及恢复后均为 11 个相关测试通过，生产 `render.rs` SHA-256 为 `4be2868f46a189298d34e6f75ebfff0ecee3fe676143b85d60ebc7beb0b28ef3`。临时 b2h/b2i 探针已从 `crates/` 移除。
  - 最终门禁与剩余风险：fmt/clippy/test/list/release 及 macOS 纯 crate 目标检查均退出 0；清单 162→172，仅新增上述 10 项、删除 0，当前 **171 passed、1 ignored，共 172 个测试定义**（app 92、ui 26），增量/全量像素测试通过。release 为 **1,880,576 字节**，SHA-256 `068f5712bdfcf8c1f89eca5886a7f664d59d04b0dcc89081605fe61893a685aa`。内容变化时仍会全图重合成，4K 下图块、Blur temp、D2D scratch 三份缓冲的约 95 MiB 是架构估算而非实测峰值；拖拽性能和内存尚需实测。直接修改公开 `doc.frame` 而不递增 epoch 不受缓存键保护，生产调用必须保持现有不变量。真实 D2D 呈现、人工验收和 macOS 验证未执行。

- [x] 第 17 轮：图片编辑器草稿导出语义（用户选择「先完成草稿再导出」，2026-12-21 09:17 完成）
  - 已确认决策：导出前调用现有 `finish_draw`，有效草稿转为正式标注后合成，无效草稿沿用现有规则；不直接清空草稿，不导出 Rect guide。先增加空 items/draft 与已有 item/draft 两条测试并确认修复前失败，再修改 `ImageEditorDoc::export_frame`，最后做独立变异和完整门禁。
  - 已核对代码、文档并实际复现：`ImageEditorDoc::export_frame` 经 `composite_onto_frame` 导出，当前 `items` 为空时直接返回原帧，非空时又会渲染 draft；快捷键路径不会先 `finish_draw`。临时探针已确认首个草稿导出等于原图、已有 item 时草稿会改变导出结果。现有用户/设计文档没有定义拖拽未结束时 Ctrl+S/Ctrl+C 应采用哪种语义。
  - 实施约束：不直接清空用户草稿，不让空、非空 items 走出不同的隐私结果；补空 items/draft、已有 item/draft 的导出测试。

  - 实际实现与验证：`ImageEditorDoc::export_frame` 仅在原有克隆/合成前增加 `self.canvas.finish_draw()`，有效草稿按既有规则提交，Rect guide 不再进入成品。`export_frame_finishes_first_mosaic_draft`、`export_frame_finishes_draft_when_items_already_exist` 在修复前均因 `draft.is_none()` 断言失败而退出 101，修复后均通过；独立变异移除该调用后测试重新失败。最终 `state.rs` SHA-256 为 `49103453bdf5a5b3bb8bc62e64c24b284255512c28a3b1a3430cb6c98f28a0a3`。

- [x] 第 18 轮：截图选区马赛克的源区域语义（用户选择「先裁剪再合成」，2026-12-21 09:17 完成）
  - 已确认决策：以选区作为隐私边界和源区域，先 `crop_global`，再以裁剪帧 bounds 为 origin 合成，并把 outcome 矩形更新为实际 clipped bounds，避免下游 `capture_image` 二次裁剪。计划抽出 crate 内协调函数供 overlay 调用及纯测试覆盖；复制、保存、贴图、OCR 入口统一，LongScreenshot/RecordScreen 的矩形映射也按枚举穷尽检查。
  - 已核对调用链：预览经 `session.render_annotations` 使用 `Some(selection)` clip，导出经 `ActiveOverlay::take_result` 先在完整 snapshot 合成，再由 `capture_image` 裁选区；共享内核文档已明确 clip 同时限制源像素。现有文档没有说明选区外像素是否应影响成品边缘。
  - 实施约束：统一预览、复制、保存、贴图及 OCR 入口，补选区边界绝对像素测试；不保留会让预览与成品源区域不同的旧路径。

  - 实际实现与验证：session 内私有补齐 `image_rect`/`set_image_rect` 的全部 outcome 映射，新增 crate 内 `composite_outcome_frame`；overlay 改调用该函数，main `capture_image` 保持不变。函数先裁剪、再以 cropped bounds 合成，并更新 outcome 为实际 clipped bounds。绝对夹具确认旧完整快照路径边缘 B=36、新路径 B=0，且新成品与选区 clip 预览整个缓冲逐字节相同；部分越界选区及下游防二次裁剪测试通过，全部 7 类矩形 outcome 和 3 类非矩形 outcome 映射覆盖。`session.rs` SHA-256 为 `9286216d45edfc6f3a84668bcb36d691e78b73c6ba8159fd59b800f1aa102448`，`overlay.rs` 为 `6fbe42e63e2df15952213a6b146c276849dafe6bf41a72ac374246526e0a4bba`。
  - 两轮联合证据：新增共 5 个测试，修复前第 17 轮 2 个测试均实际失败；第 18 轮通过独立变异验证。`b2i-remove-export-finish`、`b2j-full-snapshot-then-crop-final`、`b2j-skip-bounds-update`、`b2j-drop-record-screen-mapping-valid` 均退出 101 且对应断言失败、非编译错误，恢复后目标测试全部通过。首次测试夹具的 i32 索引编译错误及首次 RecordScreen 非法 OR 模式变异均已排除并修正，不计入有效证据。最终 fmt/clippy/test/list/release/macOS 纯 crate 检查均退出 0，清单 172→177、仅新增预期 5 项，当前 **176 passed、1 ignored，共 177 个测试定义**（app 97、ui 26），像素一致性通过；release **1,881,088 字节**，SHA-256 `fe3eab0f9bf1f81f339b2e9400247c608a25874ebfc9e5bd2fdfbb4c0a727add`。

- [x] 第 19 轮：完整合成帧的 4K 时间与内存 characterization（2026-12-21 启动，最终门禁完成）
  - 范围：只解决第 16 轮复审遗留的本地性能证据缺口，先不改生产算法。使用 3840×2160 非周期 BGRA，分别测量 Rect Pixelate/Blur 的首次完整合成、不变内容跨视口缓存命中、内容变化后重合成，以及非马赛克局部路径对照；记录 `std::time::Instant` 实际耗时、缓冲字节数和可获取的进程峰值工作集，区分实测与架构估算。
  - 实际命令与样本：`cargo test --release -p pureshot-app b2k_full_frame_perf_probe --no-run --message-format=json` 退出 0，编译输出见 `b2k-release-build.jsonl`，可执行文件路径见 `b2k-executable.txt`。随后直接执行该测试程序 `b2k_full_frame_perf_probe --nocapture --test-threads=1`，共 3 个独立进程，退出码均为 0；输出见 `b2k-sample-{1,2,3}.out`，对应 `.err` 无错误，峰值见 `b2k-process-samples.csv`。没有额外预热用例，每进程内顺序为 Pixelate→Blur→Control；因此 Pixelate first 是进程冷首次，Blur first 是已使用进程中的冷用例，Control 还包含首次文字/DirectWrite 工作。
  - 设备与工具链：LENOVO 82JQ，AMD Ryzen 7 5800H（8 核/16 线程，MaxClockSpeed 3201 MHz），34,204,610,560 字节物理内存；Windows 11 家庭版中文版 10.0.26300（64 位）；rustc/cargo 1.100.1，host `x86_64-pc-windows-msvc`，LLVM 23.1.5。完整记录见 `b2k-environment.txt`，临时探针源码另存 `b2k-probe-source.rs`，三次样本的机读汇总见 `b2k-performance-summary.csv`。
  - 实测耗时（毫秒；first/change 为单次 `AnnotationTileCache::ensure`，不是端到端交互帧时间）：

    | 用例 | Sample 1 | Sample 2 | Sample 3 | 三次范围 |
    | --- | ---: | ---: | ---: | ---: |
    | Pixelate first，strength=8 | 81.225 | 77.784 | 83.431 | 77.784–83.431 |
    | Pixelate change_1，strength=14 | 59.352 | 53.977 | 63.951 | 53.977–63.951 |
    | Pixelate change_2，strength=32 | 65.826 | 60.622 | 69.481 | 60.622–69.481 |
    | Blur first，strength=8 | 511.550 | 490.905 | 528.757 | 490.905–528.757 |
    | Blur change_1，strength=16 | 906.434 | 811.906 | 843.055 | 811.906–906.434 |
    | Blur change_2，strength=32 | 1501.387 | 1503.893 | 1483.831 | 1483.831–1503.893 |
    | 非马赛克 Step Control first | 543.083 | 524.007 | 483.488 | 483.488–543.083 |

    Pixelate 与 Blur 的 20 次不变内容缓存命中总耗时分别仅为 0.004–0.007 ms；输出的平均值因保留三位小数显示为 0.000，不能理解为零成本。Control 的局部图块为 704×584、1,644,544 字节，且不是与马赛克同类的纯算法对照，不能用它的首次文字初始化耗时反推马赛克开销。
  - 缓冲与进程内存：4K 原帧及完整合成图块均为 33,177,600 字节（31.640625 MiB）。`B2K_BUFFER` 中的 Blur temp、D2D scratch 均为代码/夹具推导值，不是分配器实测；三份满图缓冲的约 94.921875 MiB 也只是架构估算。外部每 15 ms 轮询得到的进程峰值工作集为 173,740,032／173,232,128／173,240,320 字节，即 165.69／165.21／165.21 MiB；其中包含原帧、用例克隆、测试 harness、D2D/资源及其他分配，不能当作新增内存的孤立测量。
  - 结论与证据边界：当前 4K 全图 Blur 在 strength=32 内容变化时约 1.48–1.50 s，确认存在需要单独处理的交互性能风险；Pixelate 内容变化约 54–69 ms，但本探针没有预设通过阈值。探针经现有 `render_onto` 分派，优先 D2D、失败才回退软件，因此不是纯软件内核隔离测量，也不是真实窗口呈现测量；三次单机 release 样本不证明真实拖拽帧率、D2D 呈现或 macOS 性能。
  - 清理与最终门禁：临时探针已从 `crates/pureshot-app/src/image_editor/render.rs` 移除，`crates/` 检索无 `B2K`/`b2k` 残留，`git diff --check` 通过。清理后 `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 均退出 0；日志见 `b2k-final-{fmt,clippy,test,release}*`（fmt 的显式退出码为 0）。三个纯 package 的 macOS target dev/release `cargo check --all-targets` 也均退出 0，日志见 `b2k-final-macos*-check.log`，仍不代替真实 macOS 编译、链接、测试或真机验收。带 crate 身份清单与第 18 轮完全一致：177→177、新增 0、删除 0，实际为 **176 passed、1 ignored**，app 97、ui 26，增量/全量像素测试通过；证据见 `b2k-final-test-list-compare.txt`。release 为 **1,881,088 字节**，本次 SHA-256 `AA32A6F044BC4A3C5343F1EF4645AE42A40081E2EE064EB772C8E0B8EF6593D7`。真实 D2D 呈现、人工交互和 macOS 性能分别保持未验证。

- [x] 第 20 轮：4K Rect Blur 滑动窗口保真优化（2026-12-21 完成）
  - 问题与范围：第 19 轮确认全图内容变化存在交互性能风险；代码检查另显示当前可分离盒式模糊会对每个输出像素重新遍历完整水平/垂直窗口，半径增大时算法工作量上升，但现有探针不是内核隔离 profiling。本批先只优化 `crates/pureshot-ui/src/canvas/mosaic.rs` 的私有 `draw_blur_rect` 及其测试；不改公开函数签名、`clip`/origin 契约、Brush 分派、Pixelate、完整帧缓存、session、D2D、Cargo 或依赖方向。app `image_editor/render.rs` 只允许临时恢复同一性能探针用于复测，最终必须再次删除。优化前 `mosaic.rs` 已固化为本地 `b2l-mosaic-before.rs`，二者 SHA-256 均为 `c44a96c05f7821b73376aa5f272a215c02ee8864abab5065f97dc0cd640fb458`。
  - 技术设计：水平、垂直两-pass 均保留当前边界公式 `saturating_sub(rad)` 与 `min(rw/rh)`、`u32` 累加、相同计数及整数除法、temp 布局和写回 Alpha=255。每个行/列先计算第一个窗口，此后每前进一像素只减去离开窗口的像素、加上新进入窗口的像素；垂直 pass 可按列推进，因为各输出相互独立且此阶段只读 temp。整数加减不改变窗口内集合，必须用完整字节差分证明，而不是只比较均值或宣称“数学等价”。
  - 验证与接口冻结：新增独立朴素参考实现的永久测试，覆盖非零 origin/clip、stride padding、非固定 Alpha、极小尺寸、半径下/上 clamp 和残余边缘；同时用临时探针记录旧/新多组完整 BGRA，逐字节比较。独立临时 workspace 至少验证水平移出、垂直移入、边缘计数和半径 clamp 等变异会实际触发断言失败，编译失败不计入证据。完成前请独立只读审查算法与测试，审查意见须经可执行用例复核。
  - 实施前独立审查：只读代理未修改文件或运行 Cargo，确认严格滑窗在合法输入域及题述不变量下未发现改变完整 BGRA 的反例；其不落盘整数模型比较的 12,938 组仅作为设计线索，**不计入 Rust 验证证据**。审查指出现有 2×2 绝对测试不会触发滑窗，现有重叠点顺序测试实际为 Pixelate，因此本轮补充非方形/非对称绝对 BGRA、独立朴素参考、真实 Brush Blur 正序/反序、tiny／完全越界、上下 clamp 和 stride 外字节用例。实现只替换水平/垂直重复求和，完整保留裁剪、early return、rad、temp 分配；每次由边界重新计算 cnt，不用 saturating_sub 掩盖错误移出，不跨行/列/Brush 点复用状态，不引入前缀和、并行或公共抽象。
  - 影响范围修正：私有 `draw_blur_rect` 同时服务 Rect 与 Brush，D2D 成功时也在 scratch DIB 上调用同一内核，因此正确性证据覆盖共享核；第 19/20 轮性能数字仍只属于实际测量的 4K Rect 夹具，不外推 Brush 加速，也不把「未修改 D2D 文件」写成「D2D 路径完全不受影响」。
  - 性能复测与完成门：优化后恢复第 19 轮同一探针、同样 3 个独立 release 进程和外部峰值监控，输出另存 `b2l-*`，与 `b2k-*` 同口径比较；不预设普适毫秒阈值。最终运行 fmt、clippy、workspace test/list、release、macOS 纯 crate 目标检查，比较带 crate 身份的测试清单、记录 exe 体积/SHA-256，并同步任务文档、INDEX、架构文档及 `CLAUDE.md`/`AGENTS.md`。真实交互、D2D 呈现和 macOS 性能仍分别标记，不因内核变快而自动标记通过。
  - 实际实现与文件边界：生产修改仅限 `crates/pureshot-ui/src/canvas/mosaic.rs` 的私有 `draw_blur_rect` 及同文件测试，公开签名、依赖、配置、启动路径和缓存键均未变。水平/垂直每行或每列初始化首窗口，此后按新旧边界差集加减，计数仍逐输出计算；垂直按列推进但 temp 布局和 Brush 点顺序不变。app 性能探针已再次删除，`image_editor/render.rs` 最终 SHA-256 恢复为 `4be2868f46a189298d34e6f75ebfff0ecee3fe676143b85d60ebc7beb0b28ef3`；最终 `mosaic.rs` 为 `be39f11444ca9ca311647866059cac27ab5428b508a600a681274b939516c895`，含新测试的旧实现基线 `b2l-mosaic-tests-old.rs` 为 `d02142233c59d8b98ac9fc7f389befce19e3f8d38d9f6a20779d848313c55b15`。
  - 永久测试与旧基线：新增 `blur_sliding_windows_match_absolute_non_square_stride_bgra`、`blur_sliding_windows_match_independent_naive_reference`、`blur_brush_preserves_overlap_order_and_absolute_endpoints` 3 个 ui 测试，并扩展既有 tiny／越界测试。独立 Python 模型生成的完整期望见 `b2l-absolute-fixtures.{py,json,log}`；旧实现先实际通过 29 个 ui 测试及 Clippy（`b2l-old-tests.log`、`b2l-old-clippy.log`），滑窗后同样 29 个测试通过，不是只用新实现自比对。
  - 旧/新差分与变异：同一临时探针在旧/新源码下均退出 0，提取 **755 组**完整 BGRA 记录逐行相同，SHA-256 均为 `024437bc21239301506fa3c76150da54bb1923b74e525a6ff261ea952ab7d847`（`b2l-diff-{old,new}.log`）。11 组变异最终均有实际断言失败；其中 `vertical_double_incoming` 首次只跑单一绝对夹具时退出 0、未计入有效证据，同一变异改跑独立朴素参考矩阵后在 case 5（23×6、strength=4）退出 101 且断言失败。原始 10/11 记录保留在 `b2l-verification-summary.json`，补充及最终 11/11 汇总见 `b2l-verification-final.json` 和 `b2l-mutation-vertical_double_incoming-naive.log`；变异前后主源码哈希一致。
  - 同口径性能结果：Blur first（strength=8）由 490.905–528.757 ms 变为 **201.316–218.582 ms**；change_1（16）由 811.906–906.434 ms 变为 **178.755–188.720 ms**；change_2（32）由 1483.831–1503.893 ms 变为 **177.756–189.973 ms**，中位数比值分别约 2.515／4.518／7.994。Pixelate 首次及内容变化仍在原有约 54–83 ms 波动范围。优化后进程峰值为 173,244,416／173,244,416／173,236,224 字节（165.22／165.22／165.21 MiB），与基线同量级，没有证明内存下降。完整样本、CSV 和比值见 `b2l-sample-{1,2,3}.out`、`b2l-process-samples.csv`、`b2l-performance-summary.csv`、`b2l-performance-compare.json`。
  - 性能证据的反向信号与剩余风险：Control 首次文字耗时由基线 483.488–543.083 ms 变为 579.055–610.800 ms，而本轮未改文字路径，说明顺序样本存在不可忽略的运行变异，不能宣称受控 A/B。优化后 Blur 内容变化仍约 180 ms，不能仅凭中位数改善宣称拖拽交互达标；仍需分解拷贝、D2D scratch、水平/垂直内核和视口重采样的剩余成本。所有性能结论仍限于单机、指定 4K Rect 夹具及 `AnnotationTileCache::ensure`，不外推 Brush、真实呈现或 macOS。
  - 最终自动门禁：探针清理后 `crates/` 检索无 `B2K/B2L/b2k/b2l`，fmt、workspace Clippy/test/list、release、`git diff --check` 及三个纯 package 的 macOS target dev/release check 均退出 0。带 crate 身份清单 **177→180，仅新增上述 3 个 ui 测试、删除 0**，实际 **179 passed、1 ignored**（app 97、ui 29），增量/全量像素测试通过；证据见 `b2l-final-*`。release 为 **1,882,112 字节**（较 1,881,088 字节增加 1,024），SHA-256 `A67A7ED2ADA2FC1D9AC8654B47D6BE647198E881B022034D7D34BFC571D0AEFE`。macOS target check 仍不代替真实编译、链接、测试或真机验收。
  - 完成状态：最终独立只读复审未发现必须修复的生产缺陷或阻塞性正确性问题，并独立核对 755 组差分哈希；当前文档已同步 180 个测试定义及最终证据，本轮完成。真实交互、D2D 呈现、人工验收和 macOS 性能分别保持未验证。

- [x] 第 21 轮：垂直遍历成本分解与行主序候选本地可行性（否定结果，2026-12-21 完成）
  - 已有只读线索：`AnnotationTileCache::ensure` 会复制完整原帧；`render_canvas_d2d` 又执行 scratch `copy_in`、像素特效和 `copy_out`，后者还逐像素写 Alpha；当前垂直滑窗按列访问 temp，4K 下相邻访问跨度较大。第 19/20 轮探针只包住 `ensure`，不含后续视口重采样，因此不能把约 180 ms 当作完整交互帧时间。
  - 冻结实验边界：先只在 `docs/tasks/202612/` 的临时 workspace 副本插桩和实现候选，不修改主工作区生产代码，不引入依赖、并行、unsafe 或公共接口。分别记录原帧拷贝、D2D copy_in/copy_out、水平 pass、垂直 pass 及（另行探针）视口重采样耗时；插桩副本不用于像素正确性证据。
  - 候选而非决定：若垂直 pass 确实占剩余主要成本，再在本地副本比较当前列主序与「行主序输出、每列独立保存窗口和」的实现。候选只增加 O(rw) 的小型累加状态，每行仍按旧/新 y 边界差集更新、逐输出重算 cnt，不跨 Brush 点复用；必须完整 BGRA 相同且重复 release 样本稳定改善，才另冻结生产批次，否则保留当前实现并记录风险。
  - 完成门：先有本地测量和旧/候选完整输出比较，再决定是否值得增加生产复杂度；不预设毫秒阈值，不把局部内核结果写成真实 D2D 呈现、端到端交互或 macOS 性能结论。
  - 本地实验与正确性：仅在 `docs/tasks/202612/b2m-lab/` 生成核心／ui 副本，主 `mosaic.rs` 前后 SHA-256 均为 `be39f11444ca9ca311647866059cac27ab5428b508a600a681274b939516c895`；格式化后的实验副本为 `0efdc99383e822b06d3cf4cc82a97a95a4a6756bdb719d4b580dbac4c65b4a9a`。列主序、行主序候选及旧式朴素参考在 **755 组**用例上完整缓冲三方一致，`b2m_candidate_diff_probe` 退出 0（`b2m-diff.log`），release 探针编译也退出 0。生成器首次因签名匹配串过宽在创建 workspace 前中止，已修正并排除，不计入测试或性能证据。
  - 总耗时结果（4 次独立 release 进程，执行顺序交替）：strength=8 时列主序 158.736–169.522 ms、中位数 168.621，行主序 178.031–186.143 ms、中位数 181.562，row/column≈1.077；strength=16 时列主序 162.773–177.872 ms、中位数约 164.463，行主序 174.752–184.751 ms、中位数 179.063，比值约 1.089；strength=32 时列主序 163.145–173.005 ms、中位数约 169.379，行主序 172.512–180.948 ms、中位数 179.470，比值约 1.060。**全部 12/12 对比均是行主序更慢**。原始输出见 `b2m-sample-{1,2,3,4}.out`，机读汇总见 `b2m-performance-summary.json`。
  - 分阶段结果与字段边界：另 2 次进程中，列主序 vertical 中位数按 strength=8／16／32 分别为 87.482／94.563／88.695 ms，行主序为 102.707／102.091／101.997 ms；候选 `sums` 分配 setup 仅约 0.007–0.041 ms。原始字段 `horizontal_ms` 实际是「函数入口到水平 pass 结束」，包含预处理及 temp 分配/清零，**不是孤立水平循环耗时**；候选初始窗口求和包含在 vertical 中。证据见 `b2m-sample-{5,6}.out`，不能把字段误读成更细的 profiling。
  - 决策与剩余证据缺口：行主序候选被拒绝，不进入生产，当前列主序实现保留。进程峰值 131.39–131.81 MiB 包含原帧、两个完整输出、temp 及测试 harness，不是候选内存的孤立比较。此 ui 实验没有测量真实 app 的 D2D `copy_in/copy_out`、窗口呈现、端到端视口重采样或 macOS 性能，这些不擅自用内核数据代替，转入下轮本地 app 副本测量。

- [x] 第 22 轮：实际 app 合成与视口路径成本分解（完成，不新增性能重写）
  - 原因与范围：第 21 轮已否决行主序候选，但真实 app 的完整原帧拷贝、D2D scratch `copy_in/copy_out`、像素特效及视口重采样仍缺少分阶段实测。只在 `docs/tasks/202612/b2n-app-lab/` 复制完整源码和 `assets/`，在本地副本增加 `cfg(test)` 计时与临时探针；主工作区生产代码不修改，不引入依赖、并行或公共接口。实验前 E 盘可用空间约 176.73 GB。
  - 测量设计：沿用 3840×2160 非周期 BGRA 和 Rect Blur strength=8／16／32，分别记录 `AnnotationTileCache::ensure` 的原帧拷贝与 `render_onto`、D2D `copy_in`／特效／`copy_out`，以及 100% 直接 blit 和缩放 `resample_region_into`。总耗时样本不开启阶段打印，另用独立进程采集阶段数据；保留退出码、完整输出和进程峰值，明确进程峰值不是阶段内存孤立测量。
  - 证据与决策门：计时副本只用于性能归因，不用于生产像素正确性证据；主工作区的第 20 轮像素、差分和门禁证据保持独立。根据实际占比决定是否存在值得冻结的新生产切片；若没有稳定、可保真且显著的候选，或只剩真实交互才能回答的问题，就明确停止性能重写并转入人工／外部验证，不为了继续优化而引入复杂缓存。
  - 本地副本与验证过程：完整源码及 `assets/` 仅复制到 `b2n-app-lab/`，主 `render.rs`／`d2d.rs`／`mosaic.rs` 哈希始终分别为 `4be2868f…28ef3`、`38de8a91…efe53`、`be39f114…c895`。首次副本编译因 `copy_out` 打印被误插进 `Drop::drop` 而失败，尚未执行测试或性能样本；失败日志保留为 `b2n-app-lab-test-compile-failure.log`。修正本地插入位置及生成器后，副本全工作区测试通过，含临时探针共 181 个定义、**180 passed、1 ignored**，release 探针编译退出 0；正式日志见 `b2n-app-lab-test.log`。
  - 总耗时样本（本地插桩副本，3 次独立 release 进程，不开启阶段打印）：ensure first／change_1／change_2 分别为 213.243–220.321／195.722–211.267／194.887–216.818 ms；blit zoom=1／0.5／2 分别为 211.447–220.863／217.413–221.311／210.614–220.300 ms。这些数字只用于本副本内部分析，不与主二进制第 20 轮样本直接相减或宣称回归，因为插桩、工作负载和顺序运行变异均存在。
  - 阶段成本（2 个开启打印的进程，原始输出见 `b2n-sample-{4,5}.out`）：马赛克特效 n=12 为 **173.953–186.874 ms，中位数 180.448**；`render_onto` 为 184.230–198.418 ms、中位数 191.173。原帧拷贝 n=12 为 2.912–3.783 ms、中位数 3.465；D2D copy_in 为 3.388–6.627 ms、中位数 3.846，copy_out 为 4.914–6.483 ms、中位数 5.439。100% 视口拷贝 n=2 为 0.395–0.491 ms、中位数 0.443；缩放 `compute_ms` n=4 为 1.365–3.037 ms、中位数 2.468。机读汇总见 `b2n-performance-summary.json` 和 `b2n-phase-summary.csv`。
  - 决策：离屏马赛克特效是绝对主导项，拷贝与视口计算只占很小部分；第 21 轮行主序候选又在 12/12 对比中更慢，因此**不从当前证据新增生产性能重写**。依赖感知区域缓存会重新涉及跨视口缓存键和 Z 序源依赖，是新的高风险正确性设计，不能为继续优化而直接引入；需要真实交互需求与单独冻结方案时再评估。当前结论是「停止本轮性能重写」，不是「性能风险已解决」。
  - 内存与证据边界：本探针 6 个用例持有更多帧和 surface，进程峰值为 230.35–230.83 MiB，不能与第 19/20 轮的约 165 MiB 直接比较，也不是阶段内存孤立测量。实验测量的是离屏 `render_onto`/D2D scratch 和软件视口路径，不等于真实窗口呈现、真实用户交互或 macOS 性能；这些验证仍分别待执行。
  - 后续状态：本地性能调查关闭，不留下临时生产探针或候选代码。剩余项转为人工／外部验证：Windows 真实 DPI/多屏、D2D 呈现、冷启动、IME 和交互性能；macOS runner、真实 Mac、Actions 推送执行、签名/公证和真机验收；config/平台 store 的真实消费契约；早期 Z 序、异步 UIA 回填及 QR epoch 旧结果丢弃冒烟。未获得相应证据前不得标记完成。
  - 主工作区最终复核：全部实验结束后，`crates/` 检索无 `B2K/B2L/B2M/B2N` 及小写标记，主 `render.rs`／`d2d.rs`／`mosaic.rs` 哈希未变。主工作区 fmt、Clippy、workspace test/list、release、`git diff --check` 及纯 crate macOS target dev/release check 均退出 0；测试清单 **180→180、新增 0、删除 0**，实际 **179 passed、1 ignored**，增量/全量像素测试通过，证据见 `b2n-main-final-*`。release 仍为 **1,882,112 字节**，SHA-256 与第 20 轮相同 `A67A7ED2ADA2FC1D9AC8654B47D6BE647198E881B022034D7D34BFC571D0AEFE`。`CLAUDE.md`／`AGENTS.md` 仅既有第 1、9 行标题/自称差异，正文一致。macOS target check 仍不代替真实 macOS 编译、链接、测试、签名、公证或真机验收；全程未 commit、未 push、未发布外部产物。
  - 开发验证产物交付（用户明确要求）：将主工作区已通过自动门禁的 Windows release `target/release/pureshot.exe` 复制到 `D:\Software_on\pureshot-dev-20261221.exe`，大小 **1,882,112 字节**，复制后源／目标 SHA-256 均为 `A67A7ED2ADA2FC1D9AC8654B47D6BE647198E881B022034D7D34BFC571D0AEFE`，未覆盖已有文件。该产物是供用户人工验证的开发验证版，不是 debug 产物或正式发布；复制和哈希核对不等于 GUI 启动、真实交互或 macOS 验收已经通过。
  - 临时分支开发同步（用户明确授权提交和推送）：已将当前完整项目修改提交为 `cd706222e85cf2864ee1ea5fb7b36cb8ac9b5747`（`同步 PureShot v0.5.1 开发进展（临时分支）`），并推送到 `origin/temp/pureshot-dev-20261221`；远程 `git ls-remote` 哈希与本地一致，本地分支干净并跟踪该远程分支。提交共 121 个文件，附要求的 Co-Authored-By 署名；未推送 dev/main、未使用 force、未创建 tag 或 Release。当前 workflow 仅在 main/dev/release/** 分支及 tag 推送时触发，因此此 temp 分支推送按配置不会触发 CI。
  - 提交前版本与门禁：根 `Cargo.toml`、`CHANGELOG.md` 最新版及 Cargo.lock 中 8 个 PureShot crate 均同步为 **0.5.1**；新增用户可见的更新源、旧 RustPin 数据不自动迁移、打码／导出修复和模糊重绘优化记录。fmt、Clippy、workspace test/list、release 及纯 crate macOS target dev/release check 均退出 0，测试清单 **180→180、新增 0、删除 0**，实际 **179 passed、1 ignored**。新 release 为 **1,881,088 字节**，SHA-256 `A9C402A4FA9ECF9FB1E06DF474B84D5D2189B24ACF74626F81F68C9DC3BDE81A`。
  - 换电脑交接边界（0.5.1 当时状态，后由第 23 轮补充）：`docs/reference/handoff-prompt.md` 已改为可移植 continuation，记录当前分支、版本、原任务 ID、已完成状态和剩余阻塞，不再照抄原机绝对路径。具体 `docs/tasks/INDEX.md`、轮次文档和实验 workspace 按当时规则均未推送，新电脑需要依靠该交接文档及 Git 提交恢复上下文，完整证据仍需另行导出。此前 `D:\Software_on\pureshot-dev-20261221.exe` 仍是旧验证产物（1,882,112 字节、SHA-256 `A67A7ED2…D0AEFE`），本次未覆盖；新 0.5.1 release 仅位于本机 `target/release/pureshot.exe`。
- 第 23 轮：临时分支任务台账交接（2026-12-21，负责人明确要求）
  - 原因：续接会话反馈只获得 `docs/tasks/README.md`，缺少 `INDEX.md` 和原任务文档，无法按原任务 ID 恢复完整上下文。
  - 范围：仅额外跟踪 `docs/tasks/INDEX.md`、`202612/20261218-dec27lee-D7MSAHQ7-品牌独立迁移.md` 和本任务文档；日志、探针、CSV、JSON、变异 workspace 和构建产物均不提交。通过一次性强制暂存这三份文件，不扩权 `.gitignore`。
  - 规则边界：这是仅限 `temp/pureshot-dev-20261221` 的交接例外，已同步 `docs/tasks/README.md`、`CLAUDE.md`、`AGENTS.md` 和 `docs/reference/handoff-prompt.md`；不适用于 `main`／`dev`，合并前必须重新确认是否保留。品牌任务文档中的“远程为空、不推送”也已标注为历史约束。
  - 提交方式：采用普通新提交，不 amend、不 force、不改写已推送的 0.5.1 历史；最终提交哈希以 Git 历史为准。
  - 提交前验证：根 `Cargo.toml`、`CHANGELOG.md` 和 Cargo.lock 中 8 个 PureShot crate 均同步为 **0.5.2**。fmt、Clippy、workspace test/list、release 及纯 crate macOS target dev/release check 均退出 0；测试清单 **180→180、新增 0、删除 0**，实际 **179 passed、1 ignored**，增量/全量像素测试通过。release 为 **1,881,600 字节**，SHA-256 `17F6E3C17DE550361772E227DE980FF1E2CBF3FCC59E1DE096AA859DF63E31B9`。macOS target check 仍不代替真实 macOS 编译、链接、测试或真机验收。

- [x] 第 24 轮：Windows 优先「高亮预设」垂直切片（2026-12-21 启动，自动门禁与独立复审完成，人工验收待执行）
  - 用户确认按「Windows 优先，先做高亮预设」续接本任务，只做一个垂直切片，不批量实施飞书 P0/P1，不commit、不push、不创建tag或Release。
  - 冻结范围与接口：`AnnotationCanvas` 新增 crate 内 `pen_highlight: bool` 及私有 `last_drawn_highlight`、`draft_pen_highlight` 状态，默认均为 `false`；不新增 `ToolKind`／`Annotation` 变体，不改共享 crate、公开渲染签名、依赖方向或配置 schema。新建 Pen 时，开启状态下 RGB 沿用当前 `canvas.color`，alpha 固定 `0x59`，线宽固定 `20.0`；关闭时沿用原颜色和线宽。开关不改写全局 `color`／`thickness`，不改已有图元或进行中草稿；私有 `set_last_drawn_index` 统一维护最近图元标记，只有关闭前最近提交的是高亮 Pen 才清除索引，普通 Pen 往返开关保留既有编辑关联，不按 alpha／线宽猜测图元类型。草稿在 `begin_draw` 捕获创建模式，提交时不按当前全局开关反推。现有颜色／粗细控件仍编辑普通基准值，第一版不提供独立的高亮态调色／调粗。新画布会话默认关闭，本批不持久化开关，避免在配置消费契约尚未冻结时扩展 schema；是否持久化及是否需要独立高亮态调色／调粗，留待用户试用后确认。
  - 样式与渲染边界：`StyleWidget` 新增 `PenHighlight`，只出现在 Pen 二级样式条，Polyline 布局不变；动作仅切换上述标志。`render/toolbar.rs` 绘制「记号笔」文本按钮，`render/mod.rs` 的 `LayerKey::StyleBar` 纳入该标志，保证增量重绘与全量一致。软件与 D2D 继续消费现有 `Annotation::Pen` 的颜色和线宽，不修改两条渲染路径。
  - 实际实现：修改 `crates/pureshot-app/src/canvas/mod.rs`、`session/mod.rs`、`session/layout.rs`、`render/toolbar.rs`、`render/mod.rs`。首轮无差别清除索引虽能阻止高亮图元被追溯改写，但独立审查确认它同时破坏普通 Pen 往返开关后的既有编辑语义；现改为私有标记定向清除，并扩展 `set_color`／`sync_last_thickness` 对当前开关、高亮草稿及最近高亮图元的保护。另为 crate 内公开状态机增加草稿创建时刻标记：当前 GUI 经鼠标捕获、松开先 `finish_draw` 的顺序不能草稿中期点击预设，`image_editor` 也无 highlighter 调用，因此该硬化明确只属于防御性边界，不冒充当前生产 GUI 缺陷。切换预设不删除或修改图元／草稿；普通 Pen 恢复既有语义，已提交高亮在关闭后不被基准样式追溯。未修改 Cargo、config、CHANGELOG、CLAUDE.md／AGENTS.md 或无关模块，未启动写代码子代理。
  - 协作边界：「应用 Logo 介绍」窗口并行维护 CZ9MSLXF 自己的行和文档；本轮保留其最新第 22 行，不还原、不覆盖，仅更新 PFAVLFPM 第 23 行及本任务文档。
  - 基线与最终自动验证：基线 `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list` 均退出 0，实际 **179 passed、1 ignored，180 个测试定义**。最终 final6 在撤回试探性布局回退后，`cargo fmt --all`、`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list` 及 `cargo build --release` 全部退出 0；app 为 **101 passed**，工作区合计 **183 passed、1 ignored，184 个测试定义**。清单比较为 **180→184、新增 4、删除 0**，新增项为 `canvas::tests::pen_highlight_preserves_base_style_and_blends_absolute_pixels`、`canvas::tests::pen_highlight_toggle_preserves_ordinary_pen_reedit`、`canvas::tests::pen_highlight_draft_style_is_captured_at_begin_draw` 和 `session::tests::pen_highlight_style_is_pen_only_and_preserves_exported_prefs`；证据见 `.temp/highlighter/final6-test-list.txt` 及同目录 final6 日志。`incremental_render_matches_full_render_pixel_for_pixel` 已通过，绝对软件像素夹具仍验证纯红 alpha `0x59` 叠白底中心像素为 BGRA `[166,166,255,255]`。
  - 过程失败与修复：首次扩展增量测试时因测试模块漏导入 `StyleAction` 编译失败（退出 101），补充导入后通过。首轮「关闭高亮后继续调色／改粗细」回归曾实际退出 101，高亮被改成不透明绿色；无差别清除索引后，新增普通 Pen 往返回归又在修复前实际退出 101（实际旧红、期望新绿）。草稿创建时刻回归也在硬化前实际退出 101（实际不透明绿色、期望红 alpha `0x59`）。私有最近图元标记及草稿创建标记落地后，定向命令实际为 **4 passed、0 failed、97 filtered out**。final4 曾因新增测试 3 处 `Default::default()` 后立即赋字段触发 `clippy::field_reassign_with_default` 而退出 101；仅将测试改为结构体更新语法后，final5 完整门禁通过；撤回试探性布局回退后，final6 再次完整通过，失败未被隐藏。
  - 最新 release 与开发版：`target/release/pureshot.exe` 为 **1,882,624 字节**，SHA-256 `7903BF2C1DBFE0C5CCC72055D56B5F578D95817F7216AE8CA9B8A9F879BCA97F`。曾按用户要求结束旧版 PID 6256 并覆盖旧命名文件，首次因文件占用失败、进程退出后重试成功；随后确认两个交付文件内容完全相同且无进程占用，按用户选择删除 `D:\Software_on\pureshot-dev-20261221-0.5.2-6db3c00.exe` 副本，**最终仅保留 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`**。保留文件的大小及 SHA-256 与 release 一致，未自动重启应用，也未启动 GUI 验证。
  - 剩余风险与证据边界：独立复审已完成，未保留阻塞性新增生产缺陷，普通 Pen／草稿状态路径也未确认泄漏；真实 D2D 呈现、GUI 按钮可读性与交互、DPI／多屏、IME、软件折线接点 alpha 叠加及导出结果仍需人工验证；macOS CI／签名／公证／真机均未执行。当前标记本 Windows 自动切片及复审完成，不标记人工验收、飞书阶段 4、双平台架构验证或真实交互性能完成。下一批应先由用户试用本切片并确认是否需要持久化高亮开关／独立高亮态调色调粗，再决定后续垂直切片。
  - 独立登记（pre-existing，本轮不修复）：静态调用链复核确认 `canvas/mod.rs:1950-1954` 在 `items` 为空时直接返回，而 `session/mod.rs:444-463` 的截图导出协调路径没有先 `finish_draw`，因此「无已提交图元、仍持有 Pen 草稿时结束导出」可能丢失草稿。该问题存在于本次 diff 前，未在本轮执行 GUI 复现，也不混入高亮切片修改；后续应单独冻结导出语义并补空／非空图元回归。
  - 布局复核与范围控制：审查曾报告窄屏高 DPI 下新增按钮导致样式条色块裁切。复核计算显示主工具栏在相同 DPI 下始终更宽，900px／192 DPI 时主工具栏为 1524px、完整 Pen 样式条为 990px，故不作为可独立成立的阻塞回归；但在主工具栏已超宽的降级场景中，仍保留最右侧色块增量裁切的观察，列入后续 DPI 布局待办。曾试加 Pen 快捷色块折叠回退及回归测试，因会改变既有色块可见性，且该结论经复核降级，已完整撤回，最终不保留该行为或测试。

- [x] 第 25 轮：记号笔独立粗细调整（2026-12-21 自动门禁、替换交付与用户验收完成）
  - 需求与证据边界：用户反馈第 1–4 组手工交互均正常，并要求「记号笔」模式支持调整粗细；这是用户反馈，不是本会话独立完成的 GUI 自动化证据。本轮只扩展高亮宽度，不批量实施其他飞书功能。
  - 冻结语义（替换第 24 轮「线宽固定 20px／不提供调粗」条款）：`AnnotationCanvas` 新增 crate 内 `pen_highlight_thickness: f32`，默认 `20.0`，仅当前会话有效，不持久化，不改 `AnnotationPrefs`、配置 schema 或 `Annotation` 模型。高亮 alpha 仍固定 `0x59`，RGB 仍沿用普通基准色。开启记号笔时，`current_size_value`、粗细滑块和滚轮读写高亮宽度，范围仍为 `1..=100`；普通 `canvas.thickness` 不被高亮态调粗覆盖，切换预设保留已调整宽度。
  - 编辑对象：`set_thickness_value`／`adjust_thickness` 在 Pen＋高亮态路由到高亮宽度。若 `draft_pen_highlight` 或 `last_drawn_highlight` 为真，同步更新对应高亮草稿／已提交 Pen；否则只更新预设，不误伤普通 Pen。关闭记号笔后沿用第 24 轮保护，普通基准控件不追溯修改已有高亮。
  - 显示与渲染：`session/layout.rs` 的 Pen `MainSize` 滑块值改用 `current_size_value`；`render/mod.rs` 的 `LayerKey::StyleBar.thickness_bits` 在 Pen＋高亮态使用高亮宽度的 bits，确保宽度变化触发增量重绘，不新增公开渲染签名或共享 crate 接口。
  - 文件边界：实际修改 `canvas/mod.rs`、`session/layout.rs`、`render/mod.rs` 及 `session/mod.rs`／render 测试；不碰另一窗口正在处理的 `assets/icon.*`、`github-mark.svg` 或 INDEX 第 22 行，不改 Cargo、config、CHANGELOG、CLAUDE.md／AGENTS.md。
  - 测试计划：覆盖默认 20px 不变、自定义宽度新建高亮、最近高亮与草稿同步、普通 Pen 隔离、关闭后保护、滚轮步进及 clamp、导出 prefs 不变、增量／全量像素一致。新回归先在旧代码实际失败，再实施；完整 fmt／Clippy／workspace test/list／release 等另一窗口图标修改结束后再执行。
  - 实际实现：新增 `pen_highlight_thickness` 及 `active_stroke_thickness`／`set_active_stroke_thickness`／`sync_highlight_thickness`，新建高亮读取独立宽度；高亮态可同步最近高亮草稿／图元，普通分支仍经既有 `sync_last_thickness`。滑块改读 `current_size_value`，StyleBar 渲染键按 Pen＋高亮态选择宽度 bits。新增两个 canvas 回归，并扩展原有像素、session prefs／滑块和增量渲染测试；实现已通过下列定向及完整门禁。
  - 旧代码反证：实施前 `cargo test -p pureshot-app pen_highlight -- --nocapture` 实际退出 101，**2 passed、4 failed**；新增宽度、原有基准样式和 session 显示测试均按预期失败。`cargo test -p pureshot-app incremental_render_matches_full_render_pixel_for_pixel -- --nocapture` 也退出 101，普通粗细实际 `32.0`、期望保持 `6.0`。日志见 `.temp/gui-highlighter-20261221/round25-before-highlight.log` 和 `round25-before-render.log`。
  - 定向与最终验证：图标窗口完成资源替换后，本窗口仅格式化自己负责的四份文件，`cargo fmt --all -- --check` 退出 0。`cargo test -p pureshot-app pen_highlight -- --nocapture` 为 **6 passed**；`incremental_render_matches_full_render_pixel_for_pixel` 为 **1 passed**。最终 `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list` 及 `cargo build --release` 全部退出 0；app 为 **103 passed**，工作区合计 **185 passed、1 ignored，186 个测试定义**。日志见 `.temp/highlighter/round25-final-*`。
  - 清单与协作口径：相对第 24 轮 final6 清单为 **184→186**，本轮新增上述 2 个 canvas 测试；另一窗口将 `titlebar_renders_pureshot_orange_app_icon` 改名为 `titlebar_renders_pureshot_blue_app_icon`，所以原始集合比较为 added 3、removed 1、净增 2，不是本轮删除测试。双方分别执行门禁，结果不互相冒充；图标窗口也已回复其替换及自动验证完成、最新 fmt 通过。
  - 最新 release 与交付：`target/release/pureshot.exe` 为 **1,988,096 字节**，SHA-256 `176670016A055B377D4294DC14EA3FDDBE23BCD72272F17D4AA8BEE97A47EBE2`。产物包含另一窗口的新图标资源，较第 24 轮增加 105,472 字节，仍低于 3 MB 评估线；本轮未改 Cargo／Cargo.lock 依赖。已按用户明确授权结束旧版 PID 51056，并将该 release 替换到 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`；替换后源／目标大小及 SHA-256 均一致。未自动重启应用；用户随后回复「记号笔的需求验证没问题了」，记录为记号笔当前需求的用户验收通过，不替代其他平台或全面回归验证。
  - 交付边界：替换交付与记号笔当前需求用户验收均完成；不 commit、push、tag 或 Release。
  - 后续盘点（用户提问时记录）：其余飞书功能尚未实施，P0 为直线入口／命名、截图裁剪提示、录屏隐藏自身、滚动截图失败提示、翻译语言扩充；P1 为一键打码 v1、标签（Text 样式）、录屏鼠标高亮、「在图片编辑器中打开」。P2 及明确不做项仍以本文优先级表为准。
  - 仍待修复或验证：截图态无已提交图元时带草稿导出可能丢失草稿、主工具栏超宽场景色块裁切；Windows 真实 DPI／多屏、D2D／软件呈现、冷启动、IME、交互性能、Z 序／UIA／QR epoch 冒烟；macOS 壳层、真实 CI 编译链接测试、`.app`、签名／公证／真机；config／平台 store 消费契约。高亮开关／宽度持久化及独立颜色／alpha 是尚未确认的可选需求，不是已验收缺陷。图标任务由 CZ9MSLXF 另行跟踪：exe 内嵌及资源管理器显示已核实／获用户确认，真实 GUI／托盘验收仍待执行，不重复替换 exe。

- [x] 第 26 轮：Windows「标签（Text 样式）」自动实现与复审（2026-12-21 仅自动门禁完成，交互方案转入第 27 轮返工）
  - 授权与范围：用户回复「好的，继续」后，按原实施计划只做标签这一个垂直切片；不批量开展其余 P0/P1，不改动已验收的记号笔逻辑，不 commit、push、tag、Release 或自动替换 exe。复用现有 `ToolKind::Text`、`Annotation::Text`、`TextEdit`、IME、撤销/重做和导出路径，不新增工具、独立 Tag 图元、尖角或自动避让。
  - 参考边界（用户询问后澄清）：功能方向来自 `docs/reference/comparable-projects.md` 对飞书截图 8.12.1 的本机解包及工具栏对比，其中 Tag 只记录为「可放带文字标签」。当前仓库资料没有飞书标签的详细视觉／交互规格，本次也没有飞书实机逐项对比证据；圆角 8、横向／纵向 padding 12／6、Rec.601 亮度阈值 150、正文配色及 mask 上限均为 PureShot v1 自行冻结的实现参数。因此准确口径是「参考飞书标签功能方向的简化实现」，不是官方参数照搬、像素级复刻或已证明完整交互一致。
  - 冻结模型与配置：`Annotation::Text` 和 `TextEdit` 各增加 `boxed: bool`；`AnnotationCanvas` 增加 `text_boxed: bool`，默认 `false`。新增 `toggle_text_boxed`，沿用 `sync_active_text` 同步当前编辑态或最近 Text 图元，普通文本默认无背景。为与既有粗体/斜体/描边偏好保持一致，`AnnotationPrefs` 增加 `text_boxed`，TOML 键为 `anno_text_boxed`；缺省及旧配置均解析为 `false`，应用/导出偏好时往返保留，不新增独立背景色、alpha 或设置页控件。
  - 视觉语义：开启标签时，圆角背景沿用当前标注颜色的 RGBA（不修改全局 `canvas.color`），正文按 Rec.601 亮度阈值 150 自动选择白色或深色 `#1F2329` 以保证对比；关闭时仍使用原颜色、原描边和原软件/D2D 文字路径。v1 使用固定物理像素横向内边距 12、纵向内边距 6、圆角半径 8，不引入可配置视觉参数；`outline` 仍作用于正文，背景先绘制、文字后绘制。软件与 D2D 共用 halo 颜色选择：标签白色正文按 RGB 判断并选用深色 halo（不受 alpha 影响），普通文本保留原有完整 RGBA 比较及各自 alpha 策略。
  - 共同度量与命中：新增 `CanvasTextMetrics` 和 canvas 内部共享的 `TextLabelGeometry`，直接复用软件 mask 的 DirectWrite 单行度量、overhang padding 及既有 2048×512 上限，不再按「字符数 × 字号 × 0.85」估算；软件、D2D、`hit_test` 和 `intersects_rect` 使用同一几何计算。普通 Text 命中框按实际 mask 尺寸修正，标签命中框包含背景及内边距。标签框按「正文＋一个光标 mask 宽度」预留右侧空间，编辑态显示光标但几何按不含光标的正文计算，提交后框宽不变；空正文仍保留最小可击中尺寸。超限 Text 只在**自身图元**使用软件合成，前后普通图元仍按原 D2D 批次处理，避免整画布改变渲染路径，同时保留精确 Z 序。
  - 输入与状态边界：生产文本追加、字号 slider/滚轮、粗体/斜体及最近 Text 的样式追溯都先测量候选「正文＋光标」；超过既有 mask 上限时拒绝本次输入或样式变更，退格和缩小样式仍可恢复。当前达到上限时 `push_text_char` 返回 `false`、样式操作不生效且不弹提示，这是本 v1 明确的产品边界，不是无限长文本支持，需人工验收。`TextEdit` 的文本/样式字段改为 canvas 内部可写，壳层只通过只读 `pos()`／`font_size()` getter 定位 IME，防止生产调用绕过守卫；内部直接构造的超限已提交 `Annotation` 仍由单图元软件路径兜底。
  - 样式与增量渲染：`StyleWidget` 增加 `TextBoxed`，只在 Text 二级样式条显示「标签」文本开关；动作调用上述 toggle。`LayerKey::StyleBar` 增加 `text_boxed`，`hash_annotation` 和编辑态指纹纳入 `boxed`，保证开关、最近图元同步及增量/全量渲染一致；保留第 25 轮高亮宽度条件，不回退记号笔修改。
  - 文件与协作边界：主会话串行修改 `canvas/mod.rs`、`canvas/draw.rs`、`canvas/d2d.rs`、`text.rs`、`config.rs`、`session/mod.rs`、`session/layout.rs`、`render/mod.rs`、`render/toolbar.rs`、`overlay.rs`、`image_editor/mod.rs` 及本任务文档、INDEX 的 PFAVLFPM 行。后两份仅为 IME getter 适配，未改 `image_editor/render.rs`。已通知「应用 Logo 介绍」窗口并收到无冲突回复；保留其 `assets/icon.*`、`icons/svg.rs`、`image_editor/render.rs` 图标改动和 INDEX 第 22 行。
  - 测试与完成门：先增加并实际运行旧代码失败回归，再覆盖默认无背景、标签绝对 BGRA 像素、普通文本不受影响、编辑态/最近 Text 同步、CJK/ASCII 真实测量与命中、撤销/重做、配置旧缺省/往返、渲染指纹及增量/全量一致。完成后实际执行定向测试、完整 fmt/Clippy/workspace test/list/release，并比较第 25 轮 186 个测试定义基线；真实 GUI、D2D、IME、导出和人工验收仍单独记录，macOS CI/签名/公证/真机未执行，不得将阶段 4 或双平台标记为完成。
  - 已落地实现：`text.rs` 增加 canvas 专用、含 italic 的 `CanvasTextMetrics` 及有界缓存，软件 mask 与测量共用 padding/上限计算，D2D 使用直接 factory 入口避免线程级 `RefCell` 重入。`render_canvas_d2d` 按 Z 序穿插单图元软件 Text，编辑态超限时按「polyline/guide → editing → eraser」合成；普通短文本和图形不因另一个超限 Text 改变路径。canvas 共用几何同时服务软件、D2D 和命中，软件复用圆角矩形填充，D2D 使用 `FillRoundedRectangle`。Text 编辑态分别传入显示文本与不含光标的正文字符串，提交、撤销/重做、最近图元同步和内容指纹均保留 `boxed`。未修改图标资源、Cargo 依赖或记号笔逻辑。
  - 复审与修复完成：首轮只读复审指出半透明白色标签的 halo 比较、超长文本 mask 裁剪不一致及 D2D 单点测试盲区。临时探针实测 60 个 CJK 字符（40px）时旧路径软件右侧 0 像素、D2D 右侧 6228 个非白像素（`round26-long-text-probe.log`）。第一版全局回退曾让单图元探针一致，但定向复审否决其混合画布副作用和编辑光标裁剪，已废弃（`round26-long-text-after-fallback.log` 仅保留过程证据）；当前改为单图元方案。独立复审及针对最终差异的定向复审均未发现可复现生产正确性缺陷或生产 `TextEdit` 写入绕过。复审另定位到 `color.a=0` 时软件 halo 仍可见：`draw_text_label` 现在这类输入直接返回，修复前回归已实际失败、修复后普通/标签分支均通过。半透明场景仍保留软件固定 `0xCC/0xDC` 与 D2D layer opacity 的既有不同策略，只共享 halo 颜色选择，不声称跨渲染器半透明像素一致。
  - 已执行证据（独立复审已完成）：旧估算命中回归在实施前实际退出 101（`round26-before-hit.log`）；标签测试在旧接口编译时实际退出 101（`round26-before-label-compile.log`）。最终标签定向 **16 passed**；原始 `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list` 和 `cargo build --release` 均已串行退出 0。app 为 **121 passed**，工作区合计 **203 passed、1 ignored，共 204 个测试定义**；清单相对第 25 轮为 **186→204，新增 18、删除 0**（`round26-final-verified-test-list-compare.txt`）。隔离副本 **7 组**变异（移除输入守卫、移除样式守卫、全画布软件化、移除单图元回退、错误整体覆盖层顺序、移除透明守卫、单独 eraser 前移）均以预期断言失败且非编译失败，基线及恢复哈希已核对（`.temp/text-label/mutation-guards-20261221/`）。曾并行 Cargo 导致 list 失败、首次 fmt/Clippy 失败均保留日志，未把失败清单或未格式化结果当作通过证据。
  - 最终产物：`target/release/pureshot.exe` 为 **1,996,288 字节**，SHA-256 `5AC76D9149B13C3B548380E0E962A73FD6B7847DA3243E05ED30A101FE99B53A`，较第 25 轮增加 8,192 字节，仍低于 3 MB 评估线；这是透明 halo 修复后的重新构建。
  - 交付替换记录（用户明确授权）：替换前核对源文件为上述哈希、目标旧文件为 `176670016A055B377D4294DC14EA3FDDBE23BCD72272F17D4AA8BEE97A47EBE2`。用户回复「允许结束占用进程，并替换上述 PureShot 文件」后，仅结束从 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe` 启动的 PID 47476；首次停止脚本因 PowerShell 只读 `$pid` 未执行，校正变量后进程退出，等待命令异常又经进程表复核确认无占用。旧版备份至 `.temp/text-label/pureshot-highlighter-17667001-backup.exe` 并校验哈希，随后只覆盖上述指定目标。替换后目标为 **1,996,288 字节**，SHA-256 与源文件同为 `5AC76D9149B13C3B548380E0E962A73FD6B7847DA3243E05ED30A101FE99B53A`；未自动启动，未动目录内其他 exe。
  - 剩余证据边界：相邻 D2D 路径证据来自像素差分及全画布软件化变异，没有仪器化 D2D API 调用；eraser 有独立前移变异，但未逐像素证明其与每个 glyph/halo 的重叠顺序。透明回归的修复前日志和移除守卫变异均在 `boxed=false` 首分支停止，最终测试的 `boxed=false/true` 才均实际通过，不把首分支失败冒充两个旧代码分支的独立证据。软件绝对像素及 D2D 离屏测试不替代真实 GUI 呈现、IME、导出和人工验收；macOS CI/签名/公证/真机均未执行，阶段 4 G4 不标记完成。
  - 旧人工验收计划（已被用户否定，停止执行）：直接运行 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`；文件名仍沿用旧的 highlighter 命名，但内容已是上述标签新版，以 SHA-256 `5AC76D9149B1…` 为准。必测：①默认普通文本无背景、「标签」按钮仅属 Text；②编辑前及刚提交后开启标签，检查圆角底色、对比正文、光标及提交前后框宽；③最近 Text 的颜色、粗斜体、描边、字号同步和 Ctrl+Z/Ctrl+Y；④中文 IME、`A界🙂B` 混排、复制/保存成品无光标或工具栏；⑤矩形/箭头/记号笔与普通文本、标签混合时的 Z 序及记号笔粗细回归；⑥字号 40 时连续输入约 100 个「界」，确认达到实际宽度上限后不再追加、尾部和光标不裁切，退格可恢复，后续样式变更只在放得下时生效。可选 125%/150% DPI、副屏、完全透明颜色及偏好重启持久化。问题按步骤号反馈，截图仅使用非隐私内容。

- [x] 第 27 轮：按用户截图纠正标签交互（2026-12-21 自动门禁、复审修复、悬停光标与倾斜图标完成，用户验收通过）
  - 用户原需求：「标签不用这个交互形式，在文本旁边加个标签的按钮，点击后是这个效果，飞书的就是这样」。本轮修正方向以用户本次截图及文字为准，替换第 26 轮「不新增工具、独立 Tag 图元」的旧范围假设。
  - 截图可见事实：主工具栏「T」右侧有独立标签图标；其下二级条显示 `12pt` 字号下拉和颜色色块，没有旧方案的粗体／斜体／描边开关。画布标签由左侧彩色圆点、**指向圆点的深色三角尾巴**、深灰圆角文字框及文字组成；选中标签的蓝色圆角外框包住圆点、尾巴和文字框，未选中标签不带蓝色外框。截图中的文字内容仅为 `55555`。本地放大证据仅保存在 `.temp/text-label/feishu-reference-20261221/labels-full-2x.png` 和 `toolbar-full-2x.png`，不上传。
  - 用户澄清（优先于对截图颜色的推测）：圆点颜色和文字颜色都使用当前选中的颜色，不再采用旧方案「背景跟随标注色、正文自动对比色」。主会话按「新建时单击画布立即输入文字；创建后拖拽移动；双击已有标签重新编辑文字」理解用户的操作说明。
  - 配色证据冲突（待解包或用户再次确认，不得静默二选一）：原图为 1636×970；圆点核心常见 RGB 为 `(210,97,84)`，蓝色选区核心为 `(93,146,240)`，文字区域仍采样到纯白 `(255,255,255)`，与「圆点和文字同用选中色」的文字说明不完全一致。深灰框的常见像素受背后渐变影响，也不能直接当成不透明源色。证据见 `.temp/text-label/feishu-reference-20261221/pixel-analysis.txt` 和 `color-counts.txt`；实现前须用直接行为证据或用户确认消除这一矛盾。
  - 旧方案处置：文本二级样式条的「标签」开关及旧配色交互不符合用户要求，旧人工验收计划已标为停止执行。第 26 轮自动测试只能证明旧方案自身的实现质量，不代表产品需求通过。
  - 待解包确认：三角尾巴的几何及方向变化、圆点与尾巴间距、默认偏移、圆角／内边距、`pt` 与物理像素换算、选中框／命中区域、拖拽目标、完成／取消编辑、删除、alpha 及持久化。已定位本机飞书 **8.12.4** `D:\software_in\Feishu`，存在 `app\backend.dll`、`monitor.dll`、`sketch.dll`、`frame.dll`、`resources.pak` 及中本文案包；只读子代理正在收集直接证据，不运行飞书程序、不改进程、不上传文件。
  - 首轮解包证据（本机 8.12.4，不等同既有 8.12.1 台账）：直接证据指向 `D:\software_in\Feishu\app\frame.dll`。`DrawTextCommand` 位于文件 `0x15BADC11`、`DrawLabelCommand` 位于 `0x15BADC21`；`locales\frame\zh-CN.pak` 的 ID 61396／61397 分别是「标签」／「文本」。Label 创建函数 RVA `0x58F9D80`、Text 创建函数 RVA `0x58F9C20`，二者共用调用 RVA `0x5970A70`；另有 `components/screenshot/label_view.cc`、`LabelView`、`selected_rect` 和 `MoveLabel` 字符串证据。`sketch.dll` 的 NameplateStyle 属于白板／会议模块，未建立与截图 DrawLabelCommand 的调用链，不得借用其 padding／radius 作为截图标签参数。首轮静态字符串仍不能证明尾巴几何、默认偏移、精确 RGBA、pt／px 和完整事件分支，已转入对上述 RVA 及 LabelView RTTI／vtable 的定向反汇编。主会话另独立解析 PE 节表核对：上述三个 RVA 均映射到可执行 `.text`（该节 VA `0x1000`、RAW `0x600`），文件偏移分别为 `0x58F9220`、`0x58F9380`、`0x5970070`，与子代理报告一致；证据见 `.temp/text-label/feishu-reference-20261221/frame-pe-sections.txt`，避免把数据字符串误当成指令证据。
  - PureShot 只读影响盘点：独立工具会触达 `ToolbarAction::ALL`、固定 16 槽工具栏数组（`session/layout.rs:93-96`，`buttons: [ToolbarButton; 16]`）、分隔线索引（`layout.rs:106-110`，`i == 7`／`i == 8`）、文本下拉锚点 `buttons[3]`（`layout.rs:184`），以及 `ToolKind`／`Annotation` 的穷尽分派。当前文本没有拖拽移动和双击重编辑状态；截图 session 的 `DragMode`（`session/mod.rs:116-184`）无文本项，`on_double_click`（`session/mod.rs:2065-2078`）在活跃工具下直接返回，图片编辑器双击目前用于缩放复位（`image_editor/mod.rs:1166-1183`）。因此不能只加一个 `StyleWidget` 了事，必须重新设计命中、拖拽、编辑路由及撤销语义。
  - 现有可复用模式（`session/mod.rs:1427-1616` 的 `on_left_down`）：Shape／Arrow／Mosaic／Polyline 均为「命中当前活动图元 → 选中已有图元并进入拖拽 → 否则按 Inside 新建」；独立标签应沿用该顺序，但需新增 `DragMode::MovingLabel` 一类拖拽态，并在 `on_double_click` 的「活跃工具直接返回」之前插入「双击命中已有标签 → 进入文字编辑」。新建标签时 `begin_draw` 应直接进入文字编辑态而非创建拖拽草稿。
  - 图标来源：工具栏图标不是位图资源，而是 `icons.rs` 中按 `ToolbarAction` 分支的 SDF 矢量绘制（如 `ToolbarAction::Tool(ToolKind::Text)` 绘制衬线 T）；新增标签工具必须同时新增标签形状的 SDF 图标，不能复用文本的「T」，也不引入图片资源。
  - 反汇编纠偏（停止项）：定向反汇编确认 `DrawLabelCommand` 只是工具栏命令对象；`LabelView`／`MoveLabel` 与 `AmplifierView` 在同一函数配对创建，并传入 OCR 文案「框选提取文字的区域」（locale ID `0xEDC2`），属于 OCR 提示框而非截图标签。没有找到 `DrawLabelCommand` 到该链的代码边；Tag 的视觉参数、颜色赋值链、12pt 换算、选中框和完整事件分支均无法由静态文件证明，不再据此返工。证据见子代理分析记录。
  - 截图测量（原图 1636×970，直接用于 v1 参数）：未选中标签组件 `x699–796, y525–583`；圆点 10×10，圆点右缘到尾巴尖 4 px；尾巴尖 `x699` 逐列加宽到 `x707`（基高 17），矩形左缘 `x708`；矩形 88×59；正文「55555」glyph 高 14 px、距矩形左右各约 17 px、垂直居中；矩形圆角约 4–6 px（取 6）；选中蓝框 `139×87`、线宽 2 px、圆角约 10 px、颜色实测 RGB(93,146,240)，为内容外扩 14 px；框填充实测 RGB(52,48,68)。证据：`label-geometry.txt`、`label-box-measure.txt`、`tail-measure.txt`、`box-colors.txt`。
  - 冻结设计（v1）：
    - 模型：`ToolKind::Label`（枚举与 `ToolbarAction::ALL` 均插在 Text 之后，ALL 16→17，`ToolbarLayout.buttons` 同步改为 17，分隔线索引 7/8 改为 8/9）；`Annotation::Label { dot: PhysicalPoint, text, color, font_px }`，`dot` 是圆点中心的全局物理像素；`LabelEdit { dot, text, color, font_px, editing_index: Option<usize> }` 存于 canvas。圆点与文字同用 `color`（用户明确需求，优先于截图中白字观感）；矩形填充固定 RGB(52,48,68)，不作为可配字段。
    - 几何（实施口径）：圆点半径 5；圆点右缘到尾巴尖 4，尾巴水平长 9、基高 18（上下各 9），矩形左缘 = dot.x+18；矩形宽 = text_mask_w + 左右各 15，高 = max(18, text_mask_h + 上下各 18)，圆角 6；正文按 mask 在框内水平、垂直居中；选中框 = 内容（圆点、尾巴、框）并集外扩 14、线宽 2、圆角 10、颜色(93,146,240)。
    - 交互：Label 工具下点击空白 → 立即新建并进入文字编辑（圆点落在点击处）；编辑中点击别处/Enter/Esc 提交，空文本丢弃；已提交标签单击选中并进入拖拽（`DragMode::MovingLabel`），拖动按可见内容整组限制在选区内；双击已提交标签 → 原地编辑（原图元保留、渲染跳过，提交就地替换），Z 序不变，编辑中撤销只取消编辑；橡皮擦只按可见内容命中删除，点击/双击可用选中外扩范围。
    - 样式条：`StyleWidget::LabelSizeBtn` 显示 `Npt` + 分隔 + 现有调色板；弹出沿用现有 `StylePopover::Slider(SliderTarget::MainSize)`，范围 8–48pt，内部 `font_px = round(pt*96/72*monitor_scale)`；选中已有标签时同步其颜色与字号；字号提升前校验「正文＋光标」仍不越过 mask 上限。
    - 配置：`AnnotationPrefs.label_font_pt`（TOML `anno_label_font_pt`，默认 12，旧配置缺省 12）。
    - 渲染：软件与 D2D 共用同一几何函数；软件用抗锯齿圆点/三角/圆角矩形/文字 mask，D2D 用 FillEllipse + FillGeometry + FillRoundedRectangle + DrawTextLayout；超长文字沿用既有 2048×512 上限与输入守卫。
    - 清理：移除第 26 轮被否定的 Text 二级「标签」开关及其 `boxed` 字段/配置/测试；保留共享 `CanvasTextMetrics`、单图元软件回退、输入上限、`TextEdit` 封装与透明 halo 修复。
  - 已落地实现（本轮代码）：`canvas/mod.rs` 新增 `ToolKind::Label`、`Annotation::Label`、`LabelEdit`、`LabelGeometry`／`label_geometry`（含 `content` 可见并集与 `selection` 选中外扩）、`label_font_pt`／`label_scale` 与全部标签常量，删除旧 `text_boxed`／`toggle_text_boxed`／`TextLabelGeometry` 系列；新增 `begin_label`／`push_label_char`／`commit_label`／`label_hit_index_at`／`select_label_at`／`begin_label_edit_at`／`move_label`／`selected_label_index`／`active_label_geometry`／`set_label_font_pt`，并补齐 `hit_test`／`intersects_rect`／`finish_draw`／`has_renderables`／`render_fingerprint`／`hash_annotation` 分支。标签字号以 **pt 为唯一源**，`label_scale` 记录点击/选中所在显示器缩放，渲染时换算 px；因此偏好不再随光标漂移，滚轮、滑块与 8–48pt 范围一致（最高 192px@300%）。双击重编辑改为**原地编辑**：原图元保留在列表中、渲染时按 `editing_index` 跳过，提交就地替换，Z 序不变；编辑中 Ctrl+Z 先放弃本次编辑，不会提交后再弹出无关图元。拖拽按可见内容整组夹紧在选区内。`canvas/draw.rs` 新增 `draw_label_annotation`（圆角框、4×4 超采样三角尾巴、抗锯齿圆点、文字 mask）并简化 `draw_text_label`；`canvas/d2d.rs` 新增 `draw_label_d2d`、编辑态预览与按索引跳过原始图元，超限标签按单图元软件回退。`session/mod.rs` 将 `ToolbarAction::ALL` 扩到 17、`ToolbarLayout.buttons` 同步、新增 `DragMode::MovingLabel`／`StyleWidget::LabelSizeBtn`／`scale_at`，在 `on_left_down` 加入「命中标签 → 选中并拖拽」、在 `on_double_click` 的活跃工具早退前加入标签编辑；`session/layout.rs` 调整分隔线至 8/9、新增 Label 样式条与滑块范围、补全 `update_style_hover` 的 `LabelSizeBtn` 自动展开与保持打开匹配、允许 `MovingLabel` 期间工具栏继续显示；`render/toolbar.rs` 新增 `LabelSizeBtn` 绘制与蓝色选中框，`render/mod.rs` 新增 `LayerKey::LabelSelection` 及脏区，`icons.rs` 新增标签 SDF 图标；`config.rs` 以 `label_font_pt`／`anno_label_font_pt` 替换 `text_boxed`；`overlay.rs`／`image_editor/mod.rs` 增加标签编辑的 IME 定位，`WM_CHAR` 复用 `push_text_char`；`clear_annotations` 同步清理 `label_edit`。用户验收反馈「悬停已有标签时鼠标仍是十字」，已新增 `Session::label_drag_hover_at`（仅标签工具、非编辑态、命中选中范围）并在 `WM_SETCURSOR` 中返回 `IDC_SIZEALL`，悬停可拖拽标签时显示移动光标。随后按反馈重画标签图标：由斜置圆角长条（易被读成尺子）改为经典吊牌——左尖右方的牌面、靠近尖端的小孔、圆角连接，保持统一的 24 网格描边粗细与光学包围盒；用户确认形状后又按「加个倾斜」将整枚吊牌逆时针旋转 30°，牌尖朝左下、牌身朝右上，颜色/孔位随旋转一起变换。
  - 独立复审与修复：只读复审覆盖模型、命中、拖拽、双击、撤销、D2D/软件、工具栏 17 槽、配置、IME 与图片编辑器，未发现崩溃或重复图元。复审指出的高严重度缺陷已修复并有回归：`update_style_hover` 两处匹配漏掉 `LabelSizeBtn`，导致字号弹层松开鼠标即关闭；未修复前 `label_size_popover_stays_open_after_mouse_up_on_button` 实际失败。另修复：重编辑提交时「先插回再弹出」会误删其他图元（改为原地编辑 + 编辑中撤销只取消编辑）、橡皮擦按选中外扩误删不可见区域（点击/双击仍用 selection，橡皮擦与框选改用 content）、`MovingLabel` 拖拽期间工具栏消失、pt/px 上限不一致导致高 DPI 下滑块失效、偏好随光标所在屏漂移、拖拽只夹紧圆点导致文字框出界。仍未实现：**已提交的标签文字修改不进入撤销栈**（与图形移动/改色等属性修改一致，之后 Ctrl+Z 仍按现有语义弹出栈顶图元），已在验收说明中标注，不把「可撤销重编辑」写成已支持。
  - 自动验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list` 与 `cargo build --release` 均串行退出 0。app 为 **125 passed**，工作区合计 **207 passed、1 ignored，共 208 个测试定义**。标签定向测试覆盖：冻结几何绝对像素（圆点/尾巴/框/选中框/content）、点击即编辑与空文本丢弃、指纹、选中拖拽与撤销/重做、双击原地编辑保持 Z 序与编辑中撤销、点击与橡皮擦命中范围分离、软件与 D2D 颜色、编辑光标不出框、输入上限与字号守卫、pt↔px 缩放与滚轮上限、样式同步、超长文本单图元回退、前后 Z 序与相邻 D2D 批次、配置默认/往返/裁剪、样式条 pt 换算与偏好往返、字号弹层悬停/保持打开、拖拽期间工具栏可见、悬停已有标签的拖拽光标判定、增量/全量逐像素一致。
  - 变异反证（隔离后串行恢复，共 10 组，均以预期断言失败而非编译失败）：圆点半径 5→6、框横向 padding 15→14、重编辑改为追加（重复图元）、移除标签单图元软件回退、橡皮擦命中改回选中外扩、D2D 框色改为黑色、移除字号守卫、编辑中撤销改为先提交、字号弹层缺自动展开、字号弹层缺保持打开。`canvas/mod.rs`、`canvas/d2d.rs`、`session/layout.rs` 最终 SHA-256 与基线一致；日志见 `.temp/text-label/mutation-label-20261221/mutation-round27-final.log`（其中一次撤销变异因锚点重复恢复失败，已人工逐字节还原并以唯一锚点重跑，日志已注明）。
  - 最终产物：`target/release/pureshot.exe` 为 **2,003,968 字节**，SHA-256 `1CEC85A0CC4DBDBEB212A5F0EEE7F1D92DFE388A6DCB26C5944B898189E05E15`（含悬停拖拽光标与倾斜吊牌图标），较第 26 轮的 1,996,288 字节增加 7,680 字节（约 +0.38%），仍低于 3 MB 评估线；未改 Cargo 依赖。说明：同一源码多次链接的 PE 时间戳不同，修复前同尺寸构建哈希分别为 `FDB44244…`、`B9EB07D2…`、`175C2322…`、`98EB64B5…`，交付以本条哈希为准。
  - 交付替换记录（用户回复「替换吧，我来测试」后执行）：替换前目标为第 26 轮 **1,996,288 字节**、SHA-256 `5AC76D9149B13C3B548380E0E962A73FD6B7847DA3243E05ED30A101FE99B53A`，进程名即 exe 文件名，PID 51800 占用；结束该进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，首次替换后为 `B9EB07D2…`。用户随后反馈悬停光标问题，修复后再次替换（PID 54948，`175C2322…`）。用户反馈图标像尺子后重画吊牌图标，用户确认形状后又加入 30° 倾斜并第四次替换：结束时 PID 55160 后的目标为 **2,003,968 字节**、SHA-256 `1CEC85A0CC4DBDBEB212A5F0EEE7F1D92DFE388A6DCB26C5944B898189E05E15`，与源文件一致；第 26 轮旧文件备份在 `.temp/text-label/pureshot-pre-round27-5AC76D91.exe`。三次均未自动启动，未动目录内其他文件。
  - 人工验收记录（用户已执行并通过）：按下列清单验证后回复「没问题，标签功能验收通过」；①T 右侧出现独立标签工具，图标为左尖带孔、倾斜 30° 的吊牌（非尺子），二级条只有 `12pt` 与颜色；②点击画布立即输入，Enter/Esc/点别处提交，空文本不留图元；③圆点与文字均为选中色、框为深灰、尾巴朝向圆点；④**悬停已有标签时光标变为移动箭头（非十字）**，单击出现蓝色选中框并可拖拽，整组贴边不出选区，松手后位置保持；⑤双击已有标签可改字，提交后层级不变；编辑中按 Ctrl+Z 只取消编辑、不删除其他图元（已提交的文字修改仍不可撤销）；⑥橡皮擦需擦到标签可见内容才删除，选中外扩的空白不误删；⑦字号 `12pt` 弹层悬停即展开、点击后保持可拖，滚轮停在 48pt；⑧中英文/IME、12pt 与实际像素观感、缩放屏表现；⑨复制/保存产物不含蓝色选中框或编辑光标。其中悬停光标与图标问题在验收过程中提出并已修复；混合 DPI、IME 与导出项仍无独立仪器化证据。
  - 证据边界：截图为静态像素测量，二进制反汇编已在 OCR 提示框处停止，因此本轮是「按用户说明＋截图测量冻结的 v1」，不宣称与飞书逐像素一致；标签字号以 pt 持久化、按创建/选中时所在显示器缩放换算像素，混合 DPI 下已有标签不会随显示器重算（与现有 Text 字号同一现状），观感待人工确认；图片编辑器工具栏仍是原有固定工具列表，未加入标签入口（图片编辑器双击仍是缩放复位），本轮标签能力只在截图会话与共享画布生效；软件/D2D 离屏像素与增量一致测试不替代真实 GUI、IME、导出和性能验收；macOS 计划、CI、签名/公证/真机均未执行。
  - 用户验收（2026-12-21）：用户先反馈悬停光标与图标问题，修复后回复「图标可以，加个倾斜就更好了」，倾斜版交付后回复「没问题，标签功能验收通过」。记录为**标签当前需求用户验收通过**，交付 exe 为 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`（2,003,968 字节，SHA-256 `1CEC85A0…E05E15`）。该结论只覆盖本轮标签交互与视觉，不替代其他飞书功能、混合 DPI、IME、导出或性能验收。
  - 验收后的剩余开发项（截至本轮，按本文优先级表）：
    - P0：直线入口/命名（Polyline 拖拽，不新增图元）；截图裁剪提示（能力已有，补交互语义与提示）；录屏隐藏自身（WDA helper 已有，接入录屏工具栏并验证系统版本）；滚动截图失败提示（当前 idle timeout／抓屏失败只静默停止或打日志）；翻译语言扩充（4→16，按渠道实际支持）。
    - P1：一键打码 v1（唯一差异化项，需 OCR/QR 边界、异步、隐私规则与误报验证）；录屏鼠标高亮（InputHud 环形/聚光）；「在图片编辑器中打开」。
    - 标签、高亮预设、记号笔粗细已在之前轮次完成并通过用户验收。
    - P2：专用截图裁剪模式、overlay 画布缩放（建议改走 image_editor）、独立图片查看器（合并进 image_editor/history）。
    - 不做：摄像头画中画、独立直线/标签图元、录屏点击效果（已有）、企业水印/云上传/美颜。
    - 非飞书产品项：截图草稿导出可能丢失草稿、主工具栏超宽/高 DPI 裁切、依赖感知缓存需另行冻结设计、`settings_ui` 拆文件；macOS 壳层、CI、签名/公证与真机验收均未开始。

- [x] 第 28 轮：并行开发剩余飞书 P0/P1 八项（2026-12-21 自动门禁与 release 完成，待用户验收）
  - 授权与范围：用户要求「并行子代理同时开发，自主规划自主测试，完成后我帮你进行测试，你都开发完」，范围即第 27 轮验收后列出的 P0 五项与 P1 三项。本轮不 commit／push／tag／Release；不动已验收的标签、记号笔交互；不新增 macOS 承诺。
  - 分批原则：按仓库「并行开发与集成边界」规则，主会话先冻结公共接口与文件边界，子代理只改各自声明文件；文件重叠的功能合并同组或串行。批 1 并行四组加 OCR 纯逻辑一组；批 2（一键打码 app 接线）因与批 1 的 `session/mod.rs` 重叠，等批 1 集成后串行。
  - 批 1-A（截图主链路三项）——文件：`session/mod.rs`、`session/layout.rs`、`render/toolbar.rs`、`render/overlays.rs`、`render/mod.rs`、`overlay.rs`、`image_editor/mod.rs`、`main.rs`、`icons.rs`。
    - 直线入口/命名：仅改文案与提示，复用 `ToolKind::Polyline`（拖拽两顶点即直线），不新增 ToolKind／Annotation；`ToolbarAction::ALL` 保持 17 槽、`ToolbarLayout.buttons` 保持 17。
    - 截图裁剪提示：保留「标注屏幕锚定、导出按选区裁像素」语义；补选区手柄/状态提示，不改专用裁剪模式（仍 P2）。
    - 「在图片编辑器中打开」：新增截图态 `Ctrl+E`，把当前选区合成结果（含标注、不含工具栏/选中框）送现有图片编辑器；不改顶层工具栏按钮数量。
  - 批 1-B（录屏两项）——文件：`record_ui/mod.rs`、`record_ui/layout.rs`、`record_ui/hud_state.rs`、`record_ui/hud_render.rs`、`record_ui/worker.rs`、`config.rs`。
    - 冻结配置：`record_hide_self: bool` 默认 `true`、`record_mouse_highlight: bool` 默认 `false`（TOML 同名键，`merge_record_prefs_from` 与 `save_merging_record_prefs` 同步）。
    - 录屏隐藏自身：复用 `floating_ui::exclude_from_capture`（`WDA_EXCLUDEFROMCAPTURE`，Win10 2004+）排除录屏工具栏与弹层；不支持时按钮禁用并在 tooltip 说明系统要求。
    - 录屏鼠标高亮：`RecordBtn` 新增 `HideSelf`、`MouseHighlight`（`RecordBarLayout.buttons` 8→10）；光标环形同时用于屏幕 HUD 与烧录帧，选区外不绘制，与点击波纹协调。
  - 批 1-C（翻译语言扩充）——文件：`settings_ui/mod.rs`、`pureshot-ocr/src/translate.rs`。
    - `TRANSLATE_LANG_OPTIONS` 5→17（auto + 16 语言）：`zh-CN`、`zh-TW`、`en`、`ja`、`ko`、`fr`、`de`、`es`、`pt`、`ru`、`it`、`ar`、`th`、`vi`、`id`、`hi`；`target_desc` 同步中文名。
    - 按渠道实际支持：Bing／Google／AI 三渠道做语言代码映射与不支持时的明确错误（不 panic、不静默回退错语言）；不承诺各语言翻译质量。
    - 不改 `config.rs`（`translate_target_lang` 已是自由字符串）。
  - 批 1-D（滚动截图失败提示）——文件：`stitch_ui.rs`。
    - idle timeout 静默停止改为工具栏可见提示（如「未检测到滚动，已停止」）；`capture_gdi` 失败改为可见失败提示并可重试；失败原因枚举放在 `stitch_ui.rs` 内部，不改 `pureshot-stitch` 公共接口；补状态机单元测试。
  - 批 1-E1（打码纯逻辑，可并行）——文件：`pureshot-ocr/src/privacy.rs`（新）、`pureshot-ocr/src/lib.rs`。
    - 冻结 API：`SensitiveKind { Phone, IdCard, Email, BankCard }`、`SensitiveRegion { kind, bounds }`、`detect_sensitive_text(&OcrResult) -> Vec<SensitiveRegion>`、`decode_qr_bgra_with_bounds(&[u8], u32, u32) -> Vec<(QrDetection, PhysicalRect)>`。
    - 规则：手机号 `1[3-9]` 11 位、身份证 18 位含出生日期与校验码、邮箱简化 RFC5322、银行卡 13–19 位含空格/连字符且 Luhn 通过；正负样本与跨 word 拼接测试；QR bounds 用 `rqrr::Grid::bounds` 外接矩形并按下采样比例还原，外扩 2px。纯本地、无网络。
  - 批 2（一键打码 app 接线，批 1 后串行）——文件：`canvas/mod.rs`、`session/mod.rs`、`session/layout.rs`、`render/toolbar.rs`、`icons.rs`（与批 1 重叠故不并行）。
    - 入口放马赛克样式条（不新增顶层按钮）；点击后用原始选区帧异步本地 OCR + QR，批量生成矩形 `Annotation::Mosaic`；完成后 toast「已隐藏 N 处敏感信息」，无命中/失败均有提示；不联网；撤销语义沿用现有栈，若一次撤销整批需要改撤销架构则 v1 不做，文档注明逐项撤销。
  - 每组完成标准：先加可失败回归再实现；实际运行 `cargo test -p <crate> <过滤>`；报告改动文件、公共接口变化、命令与结果、剩余风险。主会话负责最终 `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 与集成冲突解决。
  - 证据边界：Windows GUI 交互（录屏排除、光标高亮、打码位置、Ctrl+E、裁剪提示、滚动失败提示）由用户手工验收；本轮自动测试不替代 D2D/GUI/真实录屏/DXGI 证据；macOS 未执行。
  - 实施与集成结果（2026-12-21）：
    - 批 1-A 已落地：Polyline tooltip／二级菜单改为「直线 / 折线」，下拉项宽度 158→176；选区手柄悬浮显示「拖动裁剪图像」提示并避让工具栏、尺寸胶囊、快捷键提示卡与放大镜（手柄悬浮时不再显示像素放大镜）；新增 `CaptureOutcome::EditImage(PhysicalRect)`、`CaptureSession::confirm_edit_image()`、`hovered_resize_handle()`，截图态 `Ctrl+E` 复用复制/保存的合成裁剪路径后调用现有 `image_editor::open_image_editor`，并按保存/复制收尾关闭 overlay。快捷键提示卡新增 `Ctrl+E` 与 `Shift+2` 两行。`ToolbarAction::ALL` 仍 17 槽。
    - 批 1-B 已落地：`record_hide_self`（默认 true）与 `record_mouse_highlight`（默认 false）进入 config 序列化、解析、`merge_record_prefs_from` 与录屏浮窗写盘；`RecordBtn` 新增 `HideSelf`、`MouseHighlight`，工具栏 8→10 按钮；`floating_ui::exclude_from_capture` 应用于录屏工具栏与弹层，系统不支持时按钮禁用并提示需要 Win10 2004+；HUD 新增 `HudCursor` 与环形高亮层，屏幕 HUD 与烧录帧共用渲染，环形位于点击波纹之下，选区外不绘制；仅鼠标高亮开启时 HUD 也保持活跃。
    - 批 1-C 已落地：`TRANSLATE_LANG_OPTIONS` 扩到 17 项（auto + 16 语言）；`target_desc` 覆盖 16 语言；Free Bing 映射 `zh-CN→zh-Hans`、`zh-TW→zh-Hant`，Google 使用 `zh-CN`/`zh-TW`，AI 使用中文描述；旧别名 `zh`/`zh-SG`/`zh-Hans`/`zh-HK` 等继续兼容；未知语言在发请求前返回 `TranslateError::Failed`，不 panic、不静默回退。
    - 批 1-D 已落地：新增私有 `StitchNotice`/`StitchNoticeState`（`ScrollIdle`、`CaptureRetrying`、`CaptureFailed`，连续失败阈值 3），复用会话已有 `FloatingTooltip` 气泡并按选区避让；idle timeout 显示「未检测到页面滚动，已停止」，首次抓屏失败显示「画面抓取失败，正在重试」，连续 3 次显示「画面抓取失败，请检查后重试」并停止自动滚动，成功帧清除瞬时提示，终止提示保持到用户重新开始/切换方向/关闭。
    - 批 1-E1 已落地：新增 `pureshot-ocr/src/privacy.rs`，导出 `SensitiveKind`、`SensitiveRegion`、`detect_sensitive_text`、`decode_qr_bgra_with_bounds`；手机号（`1[3-9]` 11 位）、身份证（18 位＋出生日期＋校验码）、邮箱（简化 RFC5322）、银行卡（13–19 位、允许空格/连字符、Luhn 通过）；QR bounds 取 `rqrr::Grid::bounds` 外接矩形，下采样路径 ×2 还原并外扩 2px。`decode_qr_bgra` 公共行为不变；QrDetection 结构未改。
    - 批 2 已落地：`StyleWidget::AutoMaskBtn`（仅马赛克样式条，文案「一键打码」）；`CaptureSession` 新增 `request_auto_mask`/`take_auto_mask_request`/`is_auto_mask_busy`/`finish_auto_mask`/`fail_auto_mask`；`AnnotationCanvas::add_mosaic_rects` 批量追加 Pixelate 矩形 Mosaic；overlay 用 `WM_USER+208` 回填，后台线程强制 `WindowsOcrEngine`（系统原生、离线）＋规则/QR，局部坐标加选区原点、裁剪与重叠合并；提示「已隐藏 N 处敏感信息」/「未识别到敏感信息」/「识别失败，请重试」；识别期间按钮显示忙碌态且重复点击无效。贴图窗口不提供入口（帧已含既有标注，避免自污染）；v1 撤销为逐项弹出，未改撤销架构。
    - 主会话集成修复：`settings_ui/controls.rs` 长列表下拉改为双列（>12 项），新增 `dropdown_layout` 纯函数与 4 个布局测试，覆盖默认窗口、锚点贴底、单列短列表、选项矩形不重叠；`settings_ui/pages.rs` 快捷键说明改为「直线 / 折线（拖拽画直线、连续点选画折线）」；`ToggleArrowMenu` tooltip 统一为「切换箭头 / 直线」。
    - 定向证据：各组均先写旧代码失败回归（编译错误或断言失败）再实现；1-A 最终 app 148 passed；1-B 149 passed；1-C `pureshot-ocr translate` 14 passed、app translate 10 passed；1-D `stitch_notice` 7 passed；1-E1 `pureshot-ocr` 43 passed／1 ignored；批 2 `auto_mask` 4 passed、`add_mosaic_rects` 2 passed、app 158 passed（其中 1 失败由主会话新加的布局测试预期错误引起，已修正）。
    - 最终门禁（主会话串行执行）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0。app **159 passed**；工作区合计 **255 passed、1 ignored，共 256 个测试定义**（第 27 轮 208 → 本轮 256，新增 48、删除 0）。release 产物 `target/release/pureshot.exe` 为 **2,033,152 字节**，SHA-256 `0DC31A63D1D54258366D97AD49D6745290A25F050B6BCB95EDF557C6994DEBE8`，较第 27 轮 2,003,968 增加 29,184 字节（约 +1.46%），仍低于 3 MB 评估线；未改 Cargo 依赖。
    - 仍未验证／待用户验收：录屏工具栏/弹层在实录视频中是否真正显示底层内容（WDA 在 GDI 实录下的表现）、鼠标高亮环实机观感与多 DPI 位置、滚动截图伪造 idle/抓屏失败提示、Ctrl+E 全链路与编辑器收尾、手柄裁剪提示视觉、17 项翻译下拉实际选择最后一项、一键打码真实 OCR/QR 位置与四种号码规则、贴图窗口无入口、识别中关窗不崩溃；未执行 D2D/真实呈现层/性能仪器化证据；macOS 未执行；本轮未 commit／push／tag／Release。
    - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 27 轮 **2,003,968 字节**、SHA-256 `1CEC85A0CC4DBDBEB212A5F0EEE7F1D92DFE388A6DCB26C5944B898189E05E15`，被 PID 60232 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round28-1CEC85A0.exe` 并核对哈希。结束进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，替换后目标与源文件同为 **2,033,152 字节**、SHA-256 `0DC31A63D1D54258366D97AD49D6745290A25F050B6BCB95EDF557C6994DEBE8`；未自动启动，未动目录内其他文件。
    - 人工验收清单（待用户执行）：①工具栏 Polyline 显示「直线 / 折线」，拖拽即直线、连续点选即折线，设置页快捷键说明已同步；②鼠标悬浮选区 8 向手柄出现「拖动裁剪图像」且放大镜不再同时出现，拖手柄可裁剪，复制/保存结果按新选区；③截图态 `Ctrl+E` 在图片编辑器中打开当前选区（含标注、无工具栏/选中框），随后截图关闭；④录屏工具栏新增「隐藏自身」「鼠标高亮」两按钮；开始录制后工具栏区域在视频中应显示底层内容（Win10 2004+），不支持时按钮禁用；开启鼠标高亮后录屏出现跟随光标的环形，点击波纹仍可见；⑤开始自动滚动到页面底部约 1.4–3 秒出现「未检测到页面滚动，已停止」；锁定工作站或改分辨率制造抓屏失败，首次「正在重试」、连续 3 次「请检查后重试」并停止；重启自动滚动后提示清除；⑥设置 → 翻译 → 目标语言下拉应为双列 17 项且最后一项可选，选法文/德文等各试一次，不支持时给出错误而非崩溃；⑦截图后选马赛克工具 → 样式条「一键打码」：含手机号/身份证/邮箱/银行卡/二维码的页面应一次覆盖并提示「已隐藏 N 处敏感信息」，无敏感信息提示「未识别到敏感信息」，重复点击在识别中无效，Ctrl+Z 逐项撤销；贴图窗口不应出现该按钮；⑧回归标签、记号笔、形状/箭头原有交互。
    - 证据边界：本轮自动测试与 release 构建均实际执行；GUI 交互、真实录屏、真实 OCR 识别与多 DPI 仍需用户实机验收，不得据此宣称全部功能已验收通过。

- [x] 第 29 轮：按用户测试反馈修复四项（2026-12-22 自动门禁与 release 完成，待用户复测）
  - 用户反馈原文：「1. 直线和折线还是不放在一起了，拆分两两个选项，相当于三种模式：箭头、直线、折线；2. 翻译语言 4→16：目前翻译弹窗不支持选择指定的翻译语言，都是用的设置里的，需要显示出来默认的并支持手动修改么；3. 一键打码没有生效；4. 我看很多点击按钮的提示，文字都是灰色的，气泡背景是黑色的，这都看不清啊，要么就文字都是白色的，背景是黑色的这种，或者用标准的通知气泡提示」。
  - 第 1 项设计：新增 `ToolKind::Line`，与 `ToolKind::Polyline`、`ToolKind::Arrow` 组成箭头组三级菜单（箭头／直线／折线）。两者仍生成 `Annotation::Polyline`，不新增 Annotation 或渲染分支：直线只支持拖拽两点，原地单击不进入连续折线态；折线保留拖拽即直线、连续点选画折线、二次编辑与弯曲。`ToolbarMenuLayout.items` 从定长 2 数组改为 `Vec`，菜单高度按项数计算；`ToolbarAction::ALL` 与 `ToolbarLayout.buttons` 保持 17 槽。Shift+2 改为直线，折线在菜单内无独立快捷键。配置 `arrow_group_polyline: bool` 改为 `arrow_group_tool: String`（`arrow`/`line`/`polyline`），解析旧 `anno_arrow_group_polyline` 时映射 true→polyline、false→arrow，导出写新键。图标：直线为两点一线，折线保留现有折线图标。
  - 第 2 项设计：翻译弹窗内新增目标语言选择控件，默认显示设置中的目标语言（含「自动判断」），点击展开 `TRANSLATE_LANG_OPTIONS` 全量 17 项并即时切换本次翻译；切换后写回配置（与录屏偏好相同的「读盘合并再写」路径，避免覆盖其他字段）。选项列表复用弹窗现有浮层样式，长列表按需滚动或双列，保证 17 项可达。
  - 第 3 项排查计划：先复核按钮出现/命中/请求消费链路，再在 `pureshot-ocr` 增加后台线程 OCR 可用性回归，确认 `Windows.Media.Ocr` 在未初始化 COM 的线程上是否失败；失败则在线程入口初始化 MTA（`initialize_mta`，已初始化时忽略错误）并保证识别线程无论成功/失败都回填状态，避免忙碌态永久卡住。修复后补回归测试。
  - 第 4 项设计：pill 提示当前为近黑背景 `FEEDBACK_BG` + 深灰文字 `TOOLBAR_ICON`，改为深底白字：主标题与会话提示使用 `WHITE`，倒计时秒数使用深底高亮蓝 `ACCENT_ON_DARK`；复制成功勾选保留绿色。不改变截图 overlay 上的白底 tooltip。
  - 验证：四项各自先加可失败回归；第 1 项覆盖菜单三项、直线单击不进入连续态、拖拽提交、旧配置映射与新配置往返；第 2 项覆盖弹窗默认语言、切换后翻译请求目标语言、配置写回；第 3 项覆盖后台线程 OCR 可用性与忙碌态清理；第 4 项覆盖 pill 渲染文字颜色。最终执行完整 fmt/clippy/test/list/release，交付待用户复测。
  - 实施结果（2026-12-22）：
    - 第 1 项已落地：`ToolKind` 新增 `Line`（位于 `Arrow` 与 `Polyline` 之间）；直线与折线都生成 `Annotation::Polyline`，不新增图元。直线只在拖拽超过阈值时提交两顶点，原地单击直接丢弃草稿、不进入连续折线态；折线保留拖拽即直线、连续点选、二次编辑与弯曲。`ToolbarMenuLayout.items` 从定长 2 数组改为 `Vec`，箭头组菜单为「箭头（Shift+3）／直线（Shift+2）／折线」三项，文本组仍两项，菜单高度按项数计算，空快捷键不占位。`Shift+2` 改为直线。`AnnotationPrefs.arrow_group_polyline` 改为 `arrow_group_tool: String`（`arrow`/`line`/`polyline`，TOML `anno_arrow_group_tool`），旧键 `anno_arrow_group_polyline` 解析为 true→polyline、false→arrow；`apply/export_annotation_prefs` 三态往返。新增直线图标（斜线 + 两端圆点），折线保留原三段图标；样式条与粗细弹层把 Line 与 Pen/Polyline 同组处理；`select_arrow_group_tool` 接受 Line。快捷键提示卡与设置页说明改为「Shift+2 直线：拖拽画线」「折线在同组下拉菜单中」。
    - 第 2 项已落地（子代理，`translate_ui.rs` 独占）：footer 新增「目标语言」按钮，显示当前语言短名（自动/简体中文/法文…），点击展开 17 项浮层，当前项高亮，最多 10 行并按需滚轮滚动，打开时自动滚到当前项；选择后更新窗口内 `translate_config.target_lang`、`AppConfig::load()` 合并后 `save()` 写回，已有译文或失败时清空并按序号丢弃旧翻译线程结果后强制重译；点击浮层外/ESC 关闭，浮层打开期间临时隐藏对照栏 EDIT。未打开浮层时原行为不变。
    - 第 3 项排查与修复：后台线程 OCR 探针显示未初始化 COM 与 MTA 初始化后 `WindowsOcrEngine::is_available()` 均为 true，排除 COM 根因；新增「渲染手机号 → 系统 OCR → 隐私规则」与「裁剪选区 → 识别 → 局部坐标合并 → 批量打码 → 渲染」两条整链测试均实际识别到 1 个区域且马赛克改变像素；样式条点击 → `request_auto_mask` 忙碌态测试通过。据此判断原「没生效」至少部分是提示不可见与规则漏报叠加，已修复：pill 提示改深底白字（见第 4 项），手机号规则支持 `138 0013 8000`、`138-0013-8000`、`+86 13800138000`、`8613800138000`，连续 12 位仍不命中；识别失败改为携带可读原因（「系统 OCR 不可用，请安装系统 OCR 语言包」/「OCR 识别失败：…」）。仍未找到可复现的确定性根因，需用户按新交付复测并反馈点击后是否出现「识别中…」与右下角提示文案。
    - 第 4 项已落地：`render_pill` 主标题与会话提示由深灰 `TOOLBAR_ICON` 改为白色 `WHITE`，倒计时秒数改为深底高亮蓝 `ACCENT_ON_DARK`；新增对比度回归（白/深底 ≥ 4.5，旧深灰 < 4.5）。截图 overlay 白底 tooltip、录屏与设置中心白底提示不受影响。
  - 自动验证（主会话串行执行）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0。app **172 passed**；工作区 **270 passed、1 ignored，共 271 个测试定义**（第 28 轮 256 → 271，新增 15）。release `target/release/pureshot.exe` 为 **2,042,368 字节**，SHA-256 `CBCE64AB7E32B7C66AFD445D7FB1081BE63D7F319B4CA2B562DA531C52D1C490`，较第 28 轮 2,033,152 增加 9,216 字节（约 +0.45%），仍低于 3 MB；未改 Cargo 依赖（仅 `pureshot-ocr` 的 windows feature 增加 `Win32_System_Com` 供测试探针使用，未新增 crate）。
  - 未验证／待用户复测：三项菜单的实机视觉与直线/折线切换、直线单击不产生图元、折线连续点选仍可用；翻译弹窗目标语言按钮位置、17 项滚动选择最后一项、切换后实际译文语言与 `config.toml` 写回；一键打码在真实页面上的识别与马赛克位置（需反馈点击后是否出现「识别中…」及提示文案）；深底白字 pill 的可读性；混合 DPI、D2D、真实录屏/OCR 与 macOS 仍未验证；本轮未 commit／push／tag／Release。
  - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 28 轮 **2,033,152 字节**、SHA-256 `0DC31A63D1D54258366D97AD49D6745290A25F050B6BCB95EDF557C6994DEBE8`，被 PID 55532 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round29-0DC31A63.exe` 并核对哈希。结束进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，替换后目标与源文件同为 **2,042,368 字节**、SHA-256 `CBCE64AB7E32B7C66AFD445D7FB1081BE63D7F319B4CA2B562DA531C52D1C490`；未自动启动，未动目录内其他文件。
  - 复测要点：①箭头组下拉应有三项「箭头／直线／折线」，选直线后拖拽直接成线、单击不留图元，选折线后可连续点选；Shift+2 切直线。②翻译窗口 footer 应有「目标语言」按钮（默认显示设置值），点开可滚动选择 17 项，切换后译文语言应立即变化，重启后保持。③截图后选马赛克 →「一键打码」：点击后按钮变「识别中…」，完成时右下角出现白字提示（已隐藏 N 处／未识别到／识别失败：原因）；若仍无反应，请反馈是否有「识别中…」和提示文案，以便继续定位。④任意工具栏按钮悬停提示与右下角 pill 提示应为深底白字，清晰可读。

- [x] 第 30 轮：按第二轮用户反馈调整翻译语言入口与打码规则（2026-12-22 自动门禁完成，待用户复测）
  - 用户反馈原文：「1. 切换翻译语言的交互，参考飞书的处理吧，就是翻译图标旁边有个下拉选择翻译语言，默认是是设置里选中的模式，这是飞书的[截图]；2. 一键打码，很多没生效」。
  - 第 1 项设计：把目标语言选择从翻译弹窗移到截图工具栏——`ToolbarAction` 新增 `ToggleTranslateMenu` / `SelectTranslateLang(&'static str)`，`ToolbarMenu` 新增 `TranslateLang`；`ToolbarLayout` 新增 `translate_chevron_rect`，紧贴翻译按钮右侧显示当前语言短名 + 下三角；`CaptureSession` 新增 `translate_target_lang`（默认来自 `OverlayOptions`，最终来自设置）；选择后写回 `AppConfig.translate_target_lang`（`save_merging_record_prefs` 保留录屏浮层字段）；`CaptureOutcome::TranslateImage` 携带所选语言，main 打开翻译窗口时覆盖 `TranslateConfig.target_lang`。菜单标题「将内容翻译为」，17 项排两列并显示选中勾。语言表统一为 `pureshot_ocr::TARGET_LANGUAGES`，设置页、工具栏与翻译弹窗共用，消除三处重复。
  - 第 2 项设计：按「打码宁可多遮」重新评估规则——身份证只要求 18 位结构（17 位数字 + 数字/X），不再校验出生日期与校验码；银行卡只要求 13–19 位数字（允许空格/连字符分组），不再要求 Luhn；手机号支持分组与 `+86` 前缀；OCR 全角数字/字母统一转半角后再匹配；同一行重叠命中时按「身份证 > 手机号 > 邮箱 > 银行卡、同优先级取更长区间」只保留一个，避免同一段文字重复打码和计数。代价是长订单号等 13–19 位数字也可能被打码，这是打码场景的明确取舍。
  - 验证：新增工具栏语言选择器（默认设置值、菜单 17 项两列、选择后会话与 outcome 携带语言）、身份证结构匹配与校验码无关、银行卡 13–19 位不依赖 Luhn、全角号码、跨类型重叠去重等回归；最终执行完整 fmt/clippy/test/list/release，交付待用户复测。
  - 实施与自动验证（2026-12-22）：`ToolbarAction` 新增 `ToggleTranslateMenu` / `SelectTranslateLang`，`ToolbarMenu::TranslateLang`，`ToolbarLayout.translate_chevron_rect` 显示当前语言短名（自动/中文/繁中/EN/日/韩/FR…）+ 下三角；`CaptureSession.translate_target_lang` 从 `OverlayOptions` 初始化，`select_arrow_group_tool` 之外新增语言选择分支；`CaptureOutcome::TranslateImage(rect, lang)` 携带语言，main 覆盖 `target_lang` 并以 `save_merging_record_prefs` 写回设置。`ToolbarMenuLayout` 增加 `title` 与 `ToolbarMenuItem::{Tool, Lang}`，语言菜单「将内容翻译为」17 项两列、选中项显示勾。`pureshot_ocr::TARGET_LANGUAGES` 成为设置页、工具栏、翻译弹窗共用的唯一语言表。打码规则按「宁可多遮」调整：身份证仅 18 位结构、银行卡 13–19 位不校验 Luhn、手机号分组/+86、全角数字归一化、跨类型重叠按身份证>手机号>邮箱>银行卡去重。`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0；app **173 passed**，工作区 **272 passed、1 ignored，共 273 个测试定义**；release `target/release/pureshot.exe` 为 **2,048,512 字节**，SHA-256 `D178F2635C8B9E9AD55E8425A0A85D328B734EE28A957CADD46167F7AB42A103`，仍低于 3 MB，未新增 crate。本轮未 commit／push／tag／Release。
  - 证据边界：工具栏语言选择器、两列菜单、写回设置与放宽后的打码命中均只有单元/状态测试，真实 GUI 呈现、实际 OCR 漏遮与误遮比例、翻译网络结果与 macOS 仍未验证，需用户实机复测。
  - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 29 轮 **2,042,368 字节**、SHA-256 `CBCE64AB7E32B7C66AFD445D7FB1081BE63D7F319B4CA2B562DA531C52D1C490`，被 PID 52712 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round30-CBCE64AB.exe` 并核对哈希。结束进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，替换后目标与源文件同为 **2,048,512 字节**、SHA-256 `D178F2635C8B9E9AD55E8425A0A85D328B734EE28A957CADD46167F7AB42A103`；未自动启动，未动目录内其他文件。

- [x] 第 31 轮：翻译语言下拉简化与一键打码可观测性（2026-12-22 自动门禁完成，待用户复测）
  - 用户反馈原文：「1. 下拉切换语言，就和箭头旁边的下拉箭头一样就行了，不要展示出来选的是什么，并且不要做记忆，因为设置里已经配置了翻译偏好了不是吗；2. 一键打码还是有问题」。
  - 第 1 项已落地：翻译按钮右侧只保留与箭头/文本一致的下拉三角（不再绘制语言短名），工具栏宽度恢复为三个 chevron；选择语言只更新本次 `CaptureSession.translate_target_lang` 并随 `CaptureOutcome::TranslateImage` 传给翻译窗口，不再写回 `AppConfig`，设置页的「翻译目标语言」仍是唯一持久化入口；菜单仍显示 17 项与选中勾。删除未再使用的语言短名函数。
  - 第 2 项排查：新增 16px 小字号手机号 OCR 探针并实际通过（识别到 1 个区域），确认不是小字识别率导致；`recognize_sensitive_regions` 的整链测试仍通过。为定位真实运行时问题，`schedule_auto_mask` 与 `WM_AUTO_MASK_READY` 增加 WARN 级诊断日志（requested/recognized/applied/failed/dropped，写入 `%APPDATA%\PureShot\error.log`），并用 `catch_unwind` 包裹识别线程，保证线程异常时也会回填失败提示、不会让「识别中…」永久卡住。未找到确定性根因，需用户复测后查看日志定位。
  - 验证：工具栏语言选择器测试仍覆盖 17 项、选择后会话与 outcome 携带语言；新增小字号识别探针；最终执行完整 fmt/clippy/test/list/release，交付待用户复测。
  - 实施与自动验证（2026-12-22）：`translate_chevron_rect` 恢复为单个 chevron 宽（16×scale），只绘制下三角；`select_translate_lang` 只更新会话字段，main 不再写回配置；删除 `translate_lang_short_name`。`schedule_auto_mask` 增加 requested/recognized/applied/failed/dropped 五处 WARN 日志（写入 `%APPDATA%\PureShot\error.log`），识别线程加 `catch_unwind` 兜底并保证回填。`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0；app **174 passed**，工作区 **273 passed、1 ignored，共 274 个测试定义**；release `target/release/pureshot.exe` 为 **2,052,096 字节**，SHA-256 `269BDFB0CD2DA21DA795FB814380C6A762BABFC2A7BA7C7B0B15A5B5F31D937E`，仍低于 3 MB，未新增 crate。本轮未 commit／push／tag／Release。
  - 复测要点：①翻译按钮右侧只有一个下拉三角（与箭头旁一致），不显示语言文字；选择语言不应改变设置页的「翻译目标语言」，下次截图默认仍是设置值。②一键打码复测时，无论成功/无命中/失败，`%APPDATA%\PureShot\error.log` 应出现 `auto mask requested` 以及 `auto mask recognized/applied/failed/dropped` 之一；若仍无反应，请提供该日志片段与点击后按钮是否显示「识别中…」，以便定位是按钮未命中、识别失败还是回填失败。
  - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 30 轮 **2,048,512 字节**、SHA-256 `D178F2635C8B9E9AD55E8425A0A85D328B734EE28A957CADD46167F7AB42A103`，被 PID 34888 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round31-D178F263.exe` 并核对哈希。结束进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，替换后目标与源文件同为 **2,052,096 字节**、SHA-256 `269BDFB0CD2DA21DA795FB814380C6A762BABFC2A7BA7C7B0B15A5B5F31D937E`；未自动启动，未动目录内其他文件。

- [x] 第 32 轮：按测试页截图修复 OCR 误识导致的漏遮（2026-12-22 自动门禁完成，待用户复测）
  - 用户反馈：给出 9 组测试页截图，可见手机号连字符行、银行卡连字符行、邮箱行、小字号手机号未被遮。
  - 诊断证据：新增一次性诊断测试（已删除）渲染 7 行文本并打印 Windows OCR 实际输出，得到：`138-0013-8000` → `138 一 0013 一 8000`（连字符被识别成汉字「一」）；`6222 0212 3456 7890` → `6222 0212 34S6 7890`（5→S）；`4111-1111-1111-1111` → `4111 一 1 1 1 1 一 1 1 1 1 一`（连字符→「一」且 OCR 漏掉一组 4 位）；`user.name+tag@example.co.uk` → `user.name+tag@example co.uk`（域名点→空格）；`zhangsan_2026@company.com` → `zhangsan 2026.com/any.com`（@ 与 _ 被严重误识）。
  - 规则修复：`normalize_wide_char` 增加全角/不换行/窄空格、U+2010–2015 连字符与 en/em dash、减号归一化；`is_card_separator` 增加汉字「一」（仅在数字之间作为分隔符）；新增 `ocr_digit_value` 容忍 S↔5、O↔0、I/l↔1、Z↔2、G↔6、B↔8，用于手机号、身份证、银行卡扫描；邮箱域名允许被 OCR 识别成空格的「点」（两侧均为域名字符时跳过空格），单标签域名仍拒绝。
  - 诊断复跑：同一批 7 行文本命中从 2 个提升到 5 个（两个手机号分组行、连字符手机号、S 混淆卡号、域名点空格邮箱全部命中）；`4111-…` 行因 OCR 实际只输出 12 位数字（漏一组）仍无法命中，`zhangsan_2026@company.com` 因 @ 被识别成空格且域名被识别成 `2026.com/any.com` 无法命中，均属 OCR 识别率限制，不是规则遗漏。
  - 测试：新增各类空格/dash 变体、OCR 数字混淆与汉字「一」、邮箱域名空格等回归；`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0；app **174 passed**，工作区 **276 passed、1 ignored，共 277 个测试定义**；release `target/release/pureshot.exe` 为 **2,052,608 字节**，SHA-256 `32A7CAED440C933304DAE0E176F3413D2DAD5C26E72651F0BBE3939B8D036C5B`，仍低于 3 MB。未 commit／push／tag／Release。
  - 测试页更新：`.temp/auto-mask-cases/index.html` 中用例 8 改为整行不换行，避免卡号被页面折行拆断造成误判；其余用例不变。
  - 证据边界：以上为离屏 OCR 与规则证据；真实浏览器渲染、小字号、深色背景与多目标位置仍需用户复测，OCR 漏字/符号误识无法由规则完全弥补。
  - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 31 轮 **2,052,096 字节**、SHA-256 `269BDFB0CD2DA21DA795FB814380C6A762BABFC2A7BA7C7B0B15A5B5F31D937E`，被 PID 41120 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round32-269BDFB0.exe` 并核对哈希。结束进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，替换后目标与源文件同为 **2,052,608 字节**、SHA-256 `32A7CAED440C933304DAE0E176F3413D2DAD5C26E72651F0BBE3939B8D036C5B`；未自动启动，未动目录内其他文件。

- [x] 第 33 轮：双引擎 OCR 与邮箱/小字漏遮修复（2026-12-22 自动门禁完成，待用户复测）
  - 用户反馈：第 32 轮测试页截图中手机号、身份证、银行卡已全部命中，但邮箱（用例 4、8）、小字号手机号（用例 6）和行内空格号码（用例 9）仍未打码。
  - 诊断证据：新增可复用诊断测试（`PURESHOT_DIAG_PNG` 环境变量指定截图，默认 ignore）直接对用户截图跑识别。中文引擎对页面小字识别极差（把「手机号」识别成「几号」、数字拆成单字、邮箱整段丢失）；英文引擎（`en-US`）对数字和邮箱明显更好：`user . name+tag@example.co . uk`、`zhangsan_2Ø26@company.com`、`13800138000,`、`138 0013 8000,` 都能识别。
  - 修复：
    - `recognize_sensitive_regions` 改为「系统语言引擎 + en-US 引擎」双引擎识别，合并两份敏感区域后统一去重/合并打码；英文引擎不可用时自动跳过；两者都不可用才返回「系统 OCR 不可用」。
    - 邮箱 local 允许被识别成空格的「点」（`user . name` → `user.name`），校验前过滤空格，首尾仍要求字母数字。
    - 银行卡增加「首组至少 4 位」约束，避免英文引擎把「12 位数字 622202123456」拼成 14 位误报；OCR 拆成单字符的连字符卡号因首组为 4 位不受影响。
  - 诊断复跑：对同一张已打码截图（只剩余邮箱/小字可见），识别命中从中文单引擎 1 个提升到 6 个，覆盖用例 4 两个邮箱、用例 8 邮箱与电话、用例 6 小字手机号、用例 9 电话；负样本用例 5 无误报。
  - 性能与边界：双引擎使后台识别时间约翻倍（本例截图 1.4s 含 PNG 解码），仍在后台线程，不阻塞界面；系统未安装英文 OCR 语言包时只跑系统语言引擎，邮箱/小字命中率会低于本例。诊断测试保留为 `#[ignore]`，不影响常规门禁。
  - 测试：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0；app **174 passed、1 ignored**，工作区 **276 passed、2 ignored，共 278 个测试定义**；release `target/release/pureshot.exe` 为 **2,053,632 字节**，SHA-256 `9B8603791153526271B19EAAC2454A2C2B750B59C0732E9A98AE6205C9954D3B`，仍低于 3 MB。未 commit／push／tag／Release。
  - 证据边界：命中提升来自对一张已打码截图的离屏识别，真实浏览器页面、不同 DPI 与系统语言包组合仍需用户复测；英文引擎对中文上下文会产生乱码，规则已用「首组 ≥4 位」限制误报，但仍可能存在个别误遮。
  - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 32 轮 **2,052,608 字节**、SHA-256 `32A7CAED440C933304DAE0E176F3413D2DAD5C26E72651F0BBE3939B8D036C5B`，被 PID 41452 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round33-32A7CAED.exe` 并核对哈希。结束进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，替换后目标与源文件同为 **2,053,632 字节**、SHA-256 `9B8603791153526271B19EAAC2454A2C2B750B59C0732E9A98AE6205C9954D3B`；未自动启动，未动目录内其他文件。

- [x] 第 34 轮：第 33 轮测试结果确认与 11px 极限评估（2026-12-22 自动门禁完成，待用户复测）
  - 用户反馈：提供第 33 轮测试页截图。用例 1（手机号 4 种写法）、用例 2（身份证）、用例 3（银行卡含连字符）、用例 4（两个邮箱）、用例 5（负样本未误遮）、用例 7（深色背景）、用例 8（同行三目标）、用例 9（混合段落 4 处）全部符合预期；仅用例 6 第二行 11px 的 `13800138000` 未遮（同页 12px 行已遮）。
  - 尝试与回退：在双引擎基础上增加「英文引擎 2× 与 3× 双线性放大后再识别、坐标缩回」，对第 33 轮截图诊断均无新增命中，3× 版本耗时约 6s（原约 1.4s），收益为零，已整体回退，避免无谓开销。`upscale_bgra` 一并删除。
  - 结论：11px 低于 Windows OCR 可用分辨率，12px 已实际验证可命中；保留双引擎与全部规则修复，不再为 11px 增加放大/锐化链路。若后续真实页面存在 <12px 的敏感信息，应优先建议页面字号或手动补马赛克。
  - 诊断测试保留：`auto_mask_diagnostic_on_screenshot` 通过 `PURESHOT_DIAG_PNG` 指定任意截图，默认 `#[ignore]`，便于后续按真实截图复现漏遮。
  - 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0；app **174 passed、1 ignored**，工作区 **276 passed、2 ignored，共 278 个测试定义**；release `target/release/pureshot.exe` 为 **2,053,632 字节**，SHA-256 `DEEB32B2EC7AC46566ABC7AB86017BD2624DE8F607757A0EBD2D8C9F8BE0B2A9`（与第 33 轮同尺寸，PE 时间戳不同），仍低于 3 MB。未 commit／push／tag／Release。
  - 证据边界：以上结论基于用户提供的已打码页面截图离屏识别；真实 PureShot 选区、DPI 与系统语言包组合仍需用户复测；11px 限制为实测结论，不保证更小字号。
  - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 33 轮 **2,053,632 字节**、SHA-256 `9B8603791153526271B19EAAC2454A2C2B750B59C0732E9A98AE6205C9954D3B`，被 PID 58456 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round34-9B860379.exe` 并核对哈希。结束进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，替换后目标与源文件同为 **2,053,632 字节**、SHA-256 `DEEB32B2EC7AC46566ABC7AB86017BD2624DE8F607757A0EBD2D8C9F8BE0B2A9`；未自动启动，未动目录内其他文件。

- [x] 第 35 轮：11px 小字与同行多目标漏遮的规则修复（2026-12-22 自动门禁完成，待用户复测）
  - 用户反馈：第 34 轮测试页截图，仅用例 6 第二行 11px 手机号仍可见，其余全部符合预期。
  - 诊断方法：用浏览器（agent-browser）打开测试页并以 `body { zoom: 1.5 }` 重新截图，得到与用户 150% DPI 相近的清晰渲染；再用 `PURESHOT_DIAG_PNG` 诊断测试按「引擎 × 放大倍率」打印 OCR 原文与命中，定位到两个具体原因。
  - 原因一：英文引擎把 11px 行的 `13800138000` 读成 `13800138øee`（0 → ø/e），原规则不认 ø/e。已把 `ø`/`Ø`/`e`/`E` 加入 `ocr_digit_value` 的 0 混淆集合。
  - 原因二：同一行「手机号 + 身份证 + 卡号」被空格连成一个超长数字串（29 位），手机号扫描因整段超长而放弃。已在 `scan_phone` 增加：若数字串以手机号开头、且第 12 位数字前存在分隔符（区别于连续 12 位数字），仍命中前 11 位；连续 12 位（`138001380001`）保持不命中，长数字串后接手机号也不从中间截取，均有回归锁定。
  - 复验：干净 150% 渲染上流水线命中从 41 升至 44，用例 6 第二行手机号（673,988）已命中；用例 1 第二行的 16px 分组号码在该缩放下被英文引擎截断为 `138 0013`（丢最后 4 位）、中文引擎读成 `138 9@13 8999`，属于该渲染的 OCR 截断，无法由规则恢复；用户实机此前该行已能正常打码。
  - 未采用方案：英文引擎 2×/3× 放大二次识别对 11px 行无新增命中且 3× 耗时约 6s，已确认无收益（第 34 轮结论），本轮未再加放大链路。
  - 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0；app **174 passed、1 ignored**，工作区 **277 passed、2 ignored，共 279 个测试定义**；release `target/release/pureshot.exe` 为 **2,053,632 字节**，SHA-256 `8DDEAD25EF7E190021CBDE3E5C9DE46B08C9C7871B99AE2CD3FB6B151BF991CA`，仍低于 3 MB。未 commit／push／tag／Release。
  - 证据边界：结论基于浏览器 zoom 1.5 的离屏渲染与真实 Windows OCR，不等同用户屏幕逐像素；e/E→0 的混淆映射在打码场景按「宁可多遮」取舍，字母密集的长串理论上可能被误判为数字串。
  - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 34 轮 **2,053,632 字节**、SHA-256 `DEEB32B2EC7AC46566ABC7AB86017BD2624DE8F607757A0EBD2D8C9F8BE0B2A9`，被 PID 60580 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round35-DEEB32B2.exe` 并核对哈希。结束进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，替换后目标与源文件同为 **2,053,632 字节**、SHA-256 `8DDEAD25EF7E190021CBDE3E5C9DE46B08C9C7871B99AE2CD3FB6B151BF991CA`；未自动启动，未动目录内其他文件。

- [x] 第 36 轮：12px 邮箱与手机号同行时的漏遮修复（2026-12-22 自动门禁完成，用户实机复测符合预期）
  - 用户反馈：第 35 轮测试页截图，9 组中仅用例 6 第一行（12px）`user@example.com` 仍可见；同行 12px 手机号、第二行 11px 三段（手机号/身份证/卡号）以及其余用例、负样本均符合预期。
  - 诊断方法：先对已打码截图跑 `PURESHOT_DIAG_PNG` 诊断（英文引擎 1× 可正确读出该邮箱并单独命中），确认 OCR 与规则本身没问题；再对第 35 轮的干净 150% 渲染跑诊断，看到英文引擎 1× 把该行读成 `13800138000 user@example.com`（LINE[28]），但命中列表里只有手机号、没有邮箱，据此定位到区间重叠导致去重丢弃。
  - 原因：`scan_email` 为容忍 OCR 把点读成空格，会跨过空格向左扩展 local 部；`13800138000 user@example.com` 的邮箱起点因此被拉到行首，与手机号命中重叠。`text_match_wins` 中手机号优先级高于邮箱，整条邮箱被丢弃。`email_domain_end` 同类问题也存在于反方向：域名跨空格向右扩展会把后面的号码吞进域名，使整段校验失败、邮箱漏遮。
  - 修复（`crates/pureshot-ocr/src/privacy.rs`）：
    - 新增 `number_like_local_segment`：跨空格向左扩展前先看空格前的词，数字 ≥2 且多于字母时视为号码词、空格按词边界处理；对 `13800138øee`、`13800138e99` 等 OCR 噪声同样生效。
    - 新增 `email_domain_end`：域名跨空格扩展后若校验失败，按空格分段回退取最长合法前缀，邮箱与号码同行时只覆盖邮箱本身。
    - 新增回归测试 `phone_then_email_on_same_line_masks_both_without_swallowing_each_other`（普通空格/全角空格/两种 OCR 噪声，断言邮箱区域只覆盖邮箱 word）与 `email_then_number_on_same_line_keeps_email_domain_intact`（号码/卡号/日期三种后缀）。
  - 复验：干净 150% 渲染上流水线命中从 44 升至 46，12px 邮箱新增 `(800, 954) 160×21`，与手机号 `(673, 956) 111×15` 并列；诊断测试的 1× 行打印条件放宽到同时输出含 `@` 的行（仅测试代码）。
  - 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0；app **174 passed、1 ignored**，工作区 **279 passed、2 ignored，共 281 个测试定义**；release `target/release/pureshot.exe` 为 **2,054,144 字节**，SHA-256 `8E8AEC46173E9DE8DFF1109A2A11C751C5E084C7E4519221337378750C9D1335`，仍低于 3 MB。未 commit／push／tag／Release。
  - 证据边界：结论基于浏览器 150% 离屏渲染 + 真实 Windows OCR，不等同用户屏幕逐像素；邮箱与号码之间没有任何分隔符、由 OCR 直接拼接时仍可能整条漏遮（`13800138000user@example.com`），本轮未处理，待真实样本再评估。
  - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 35 轮 **2,053,632 字节**、SHA-256 `8DDEAD25EF7E190021CBDE3E5C9DE46B08C9C7871B99AE2CD3FB6B151BF991CA`，被 PID 37908 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round36-8DDEAD25.exe` 并核对哈希。结束进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，替换后目标与源文件同为 **2,054,144 字节**、SHA-256 `8E8AEC46173E9DE8DFF1109A2A11C751C5E084C7E4519221337378750C9D1335`；未自动启动，未动目录内其他文件。
  - 用户实机复测（2026-12-22，用户提供的测试页截图逐块放大判读）：用例 1（4 行）、2（3 行）、3（3 行）、4（2 个邮箱）、6（12px 手机号+邮箱、11px 三段）、7（深色 3 行）、8（同行 3 块）、9（4 处）全部打码；用例 5 负样本无误遮；第 35 轮遗留的 12px 邮箱已遮住，本轮修复在用户实机生效。分组号码里的空格位置在马赛克上呈浅色格，是空格区域的像素平均，不是残留文字。判读基于截图，不等同逐像素验证。
  - 补充观察（2026-12-22，用户追问「高斯模糊和马赛克没感觉出区别」）：深色背景 + 细白字场景下两种效果观感接近——马赛克块均值与半径 7 的模糊都把 1–2px 笔画压成低对比灰斑，属内容特性；用户改用彩色插画对比（左马赛克右模糊）后区分明显。代码核实：预览（`canvas/d2d.rs`、`canvas/draw.rs`）、导出合成、图片编辑器三条路径均按 `MosaicEffect` 分派，马赛克为分块均值、模糊为可分离盒式模糊（半径 = strength/2，2..=18），未退化为同一实现。本轮未改代码。

- [x] 第 37 轮：工程遗留三项修复 / 重构（2026-12-22 三项完成、全量门禁通过、用户实机验证通过）
  - 核实结论：①截图态带草稿导出丢失——真 bug；②主工具栏超宽/高 DPI 裁切——真问题（1366 宽屏 200% 时栏宽约 1640px、1920 屏 250% 时约 2050px，右侧按钮出屏）；③依赖感知区域缓存——非已确认缺陷，交接文档要求不直接重写、第 21 轮实测无收益，本轮不实现；④`settings_ui` 拆文件——真结构债（5524 行：mod 2584 / pages 2008 / controls 932），纯机械拆分。
  - 技术设计：
    - 草稿导出：`AnnotationCanvas::composite_onto_frame` 在 `commit_text()`／`commit_polyline()` 后调用 `finish_draw()`，提交有效草稿并执行橡皮擦，再按 `items` 是否为空决定是否渲染；马赛克引导虚线只在 `draft` 存在时绘制，提交后不会进入导出。语义与鼠标松开一致（不足阈值的草稿丢弃）。
    - 工具栏适配：新增「适配后有效缩放」作为布局与渲染的唯一来源；`ToolbarTheme` 增加纯函数计算给定缩放的栏宽与能放下全部按钮的最大缩放（下限 1.0，不改变 `for_scale` 对外的 1.0..=3.0 语义），`ToolbarLayout` 携带有效缩放供 `render/toolbar.rs` 复用；正常尺寸下缩放不变、像素不变。
    - `settings_ui`：`pages.rs` 按页拆为 `pages/` 子模块；`mod.rs` 按职责抽出 `state`／`render`／`hit`／`input`／`dialogs`／`update` 子模块；只移动代码，不改签名、文案、行为和测试。
  - 并行子代理与文件边界（三者不重叠，同时执行）：A=`canvas/mod.rs`（草稿导出）；B=`pureshot-ui/src/theme.rs`、`session/layout.rs`、`session/mod.rs`、`render/toolbar.rs`（工具栏适配）；C=`settings_ui/` 目录（拆文件）。主会话负责审查、集成与全量门禁。
  - 实施结果：
    - A：`composite_onto_frame` 增加 `finish_draw()` 并补注释；新增 5 条测试（无图元草稿提交、马赛克草稿像素化、引导虚线不烘入且与「先完成草稿」逐像素一致、橡皮擦拖拽删除、空画布像素不变），并做变异反证（去掉调用后 4 条失败）。
    - B：`ToolbarTheme::toolbar_bar_width`／`fit_toolbar_scale`（二分求最大可放缩放，能放下时原样返回）；`toolbar_layout()` 按可用宽度（显示器宽 -16）求有效缩放，`bar_w` 改用统一函数；`ToolbarLayout` 新增 `pub scale`；`draw_toolbar` 与 `collect_toolbar_bounds` 统一用 `layout.scale`，菜单/提示卡仍用显示器原始缩放。新增 theme 4 条、session 3 条测试：1366×768@200% 下 17/18 按钮栏与全部按钮/chevron/QR 均在界内；1920×1080@100% 锁定 820×50、按钮 38（原值）；@125% 锁定 1035。
    - C：pages.rs 拆为 `pages/{mod,system,capture,annotation,save,translate,ocr,shortcuts,misc}.rs`；mod.rs 抽出 `state(157)/update(207)/render(279)/hit(12)/input(314)/dialogs(236)`，mod.rs 2584→1480；controls.rs 仅 1 行 import；符号核对 64 个函数/类型与 30 个常量各保留 1 份，settings 测试 6 条名称与断言不变。
  - 验证（主会话串行执行，工作树稳定后）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0；app **182 passed、1 ignored**，工作区 **291 passed、2 ignored，共 293 个测试定义**（较第 36 轮 +12：A +5、B +7、C 0）；release `target/release/pureshot.exe` 为 **2,055,168 字节**，SHA-256 `3C9C883EA3FFE709C0D7A774E2852A8F52997D930328E484ED82BDA4A546CA7E`，仍低于 3 MB。未 commit／push／tag／Release。
  - 并发期间的中间态：C 在 A/B 编辑过程中运行测试时曾见 `incremental_render_matches_full_render_pixel_for_pixel` 在 `qr-toolbar-menu-next-copied` 步骤失败；工作树稳定后单独复跑与全工作区复跑均通过，判定为并发编辑中间态，非产品缺陷。
  - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 36 轮 **2,054,144 字节**、SHA-256 `8E8AEC46173E9DE8DFF1109A2A11C751C5E084C7E4519221337378750C9D1335`，被 PID 39340 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round37-8E8AEC46.exe` 并核对哈希。结束进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，替换后目标与源文件同为 **2,055,168 字节**、SHA-256 `3C9C883EA3FFE709C0D7A774E2852A8F52997D930328E484ED82BDA4A546CA7E`；未自动启动，未动目录内其他文件。
  - 证据边界 / 剩余风险：①工具栏修复只覆盖主工具栏，二级样式条、样式弹层与工具下拉在极窄高 DPI 下仍可能超界；可用宽度小于 1.0 缩放下栏宽（约 836px 以下）仍会溢出（下限固定 1.0）；菜单/提示卡保持显示器原始缩放，未做目视验收。②`composite_onto_frame` 现在会改变画布状态（提交草稿、橡皮擦删除），导出不再是纯只读操作，语义与第 17 轮「先完成草稿再导出」一致。③settings_ui 拆分为纯移动，行为等价依赖编译、clippy、既有 6 条 settings 测试与符号唯一性核对；设置窗口 UI 无像素级自动测试，未做真实 GUI 目视验收。④依赖感知缓存项本轮未动，仍待真实性能需求与单独冻结设计。⑤macOS 壳层、CI、签名/公证、真机验收均未开始。
  - 用户实机验证（2026-12-22）：用户回复「以上验证均没问题」，覆盖草稿导出（拖拽未松手 Ctrl+C 保留图形/马赛克、引导虚线不入图、阈值丢弃、正常导出回归）、工具栏常规尺寸外观回归、设置窗口 9 个分页与下拉/快捷键录制、截图→标注→复制/保存、一键打码入口、Ctrl+E 图片编辑器冒烟。记录为第 37 轮三项用户验收通过；窄屏 250% 缩放项用户未单独执行，仍以布局测试为证据。

- [ ] 第 38 轮（调研，未实施）：飞书录屏能力对比
  - 方法：解包本机飞书 8.0.2（`D:\software_in\Feishu\app`），在 `frame.dll`（384 MB）与 `webcontent/*.asar` 中按 UTF-8/UTF-16 双编码检索录屏标识符与配置键，再与 `pureshot-app` 的 `record_ui`、`record_result` 现有能力逐项对照。证据为二进制字符串，UI 文案由标识符推断，未做 GUI 实机走查。
  - 飞书有、PureShot 没有：
    1. 摄像头画中画：`is_camera`、`screenrecord_camera_id`、`screenrecord_camera_is_on`、`screenrecord_mouse_camera_size`，以及 `lark_camera_recorder_impl` / `camera_screen_recorder`。
    2. 摄像头美颜/镜像/背景虚化：`is_beauty`、`is_mirror`、`is_bokeh` 与 `screenrecord_mouse_{beauty,mirror,bokeh}_enabled`。
    3. 音频设备选择：系统声音输出设备与麦克风设备分别可选（`screenrecord_speaker_id`、`screenrecord_microphone_id`）；PureShot 只有「不录制/系统声音/麦克风/两者」来源选择，使用系统默认设备。
    4. 鼠标轨迹开关（`screenrecord_use_mouse_track`）；且「显示鼠标」（`screenrecord_mouse_is_on`）与「鼠标高亮」（`is_mouse_highlight`）是两个独立开关。
    5. 录制完成后的内置预览窗：播放/暂停、下载、裁剪视频、确认（`public_screen_record_preview_view` 的 `play_video`/`pause_video`/`download`/`crop_video`/`confirm`）；PureShot 结果窗只有首帧缩略图、外部播放器打开、打开文件夹、复制文件。
    6. 录屏全局快捷键：默认 `Ctrl+Shift+R`（`lark.shortcut.screen_record`）；PureShot 只能从截图工具栏进入。
    7. 点击强化可独立开关（`screenrecord_use_mouse_click` / `is_click_strengthen`）；PureShot 的点击波纹始终开启。
  - PureShot 有、飞书字符串中未发现：暂停/继续、帧率选择（15/24/30/60）、录制延迟倒计时、录制中按键显示 HUD、结果窗复制文件到剪贴板。
  - 双方都有：截图工具栏录屏入口、MP4/GIF、系统声音+麦克风、鼠标环形高亮、点击反馈、隐藏录制窗口（`WDA_EXCLUDEFROMCAPTURE`）、选区录制。
  - 建议：摄像头相关已在既有「不做」清单（采集依赖与体积）；优先候选为音频设备选择、录屏全局快捷键、点击效果开关、鼠标轨迹；内置预览+裁剪需 Media Foundation 播放/解码，成本高且与单文件体积目标冲突，应单独立项评估。
  - 证据边界：标识符与配置键存在只证明能力/开关存在，可能受 `lark.feature_gating` 控制；未验证当前账号实际可见性，也未做 UI 走查。证据文件在 `.temp/`（`ctx-public_screen_record.txt`、`ctx-screenrecord.txt`、`ids-screenrecord.txt` 等）。

- [x] 第 39 轮：录屏增强五项（2026-12-22 三项并行开发完成、全量门禁通过，待用户验收）
  - 范围：音频设备选择、鼠标轨迹与点击强化开关、录屏全局快捷键、录制完成后的内置预览、剪辑导出。摄像头画中画/美颜/镜像/背景虚化不做。
  - 结论（已定，不再讨论）：
    1. **音频设备选择**：录制栏新增「设备」入口，分「系统声音」「麦克风」两组，每组首项为「跟随系统默认」，列表可滚动、名称过长截断；选择以 WASAPI 设备 ID 持久化。设备不存在时回落系统默认并轻提示；录制中设备被拔除则停止对应音轨并在提示中说明，视频继续录制。音频来源（不录/系统/麦克风/两者）一并持久化，默认「系统声音」。
    2. **鼠标轨迹与点击强化**：原「鼠标高亮」按钮改为「鼠标效果」弹层（高亮 / 轨迹 / 点击强化三个开关），录制栏按钮数量不变。默认：高亮关、轨迹关、点击强化开。轨迹采样上限 60Hz、寿命 500ms、缓冲上限 128 点、按选区裁剪，并同样进入烧录帧。
    3. **录屏全局快捷键**：默认 `Ctrl+Shift+R`，设置中心快捷键页可录制/重置并参与冲突检测；注册失败提示被占用。按下后进入截图选择态（录屏模式），松开选区直接开始录制（沿用延迟倒计时）。同一时间只允许一个录制会话。
    4. **内置预览**：复用「编辑录屏」窗口内置播放器，支持播放/暂停、拖动定位、入点/出点、区间循环；带声音，音频为主时钟，无音轨时用 QPC 时钟。解码失败时回落当前首帧卡片并提示，不影响文件。
    5. **剪辑导出**：仅 MP4；入点/出点精确到 100ms；**重编码**导出（与飞书一致：其 `cccreator.dll` 通过 `setTrimIn`/`setTrimOut`/`VECompileImpl` 本地 compile 并上报进度），后台线程执行，显示进度、可取消；输出 `原名-trim.mp4`，成功后保留原文件，失败清理半成品。GIF 不支持剪辑并给出提示。
  - 冻结契约（主会话已落地并通过 `cargo check` 与配置测试）：
    - `AppConfig` 新增：`record_audio_source`（`none/system/mic/both`，默认 `system`）、`record_speaker_id`、`record_microphone_id`、`record_mouse_trail`（默认 false）、`record_click_effect`（默认 true）、`hotkey_record`（默认空 → `Ctrl+Shift+R`）；TOML 读写与录屏偏好合并已接好。
    - `pureshot-recorder` 新增并导出：`AudioDevice{id,name,is_default}`、`AudioDevices{speakers,microphones}`、`list_audio_devices()`、`AudioSelection{source,speaker_id,microphone_id}`、`PlaybackSession`（`open/duration_ms/has_audio/play/pause/is_playing/position_ms/seek/set_loop/next_frame`）、`VideoFrame{width,height,bgra,pts_ms}`、`TrimRequest{input,output,in_ms,out_ms}`、`TrimProgress{done_ms,total_ms}`、`export_trim(&TrimRequest, &mut dyn FnMut(TrimProgress)->bool)`。Cargo 已加 `Win32_Devices_FunctionDiscovery`、`Win32_UI_Shell_PropertiesSystem`。
  - 并行实施与文件所有权（互不重叠）：
    - **主会话**：`crates/pureshot-app/src/config.rs`、`crates/pureshot-recorder/{Cargo.toml,src/lib.rs}`、文档与索引；最终集成、门禁、体积测量。
    - **代理 A（音频设备 + 鼠标效果）**：`crates/pureshot-recorder/src/{devices.rs,audio.rs,mp4.rs}`、`crates/pureshot-app/src/record_ui/{mod.rs,layout.rs,hud_state.rs,hud_render.rs,worker.rs}`。
    - **代理 B（录屏热键）**：`crates/pureshot-platform/src/hotkey.rs`、`crates/pureshot-app/src/{main.rs,session/mod.rs}`、`crates/pureshot-app/src/settings_ui/{mod.rs,state.rs,input.rs,pages/shortcuts.rs}`。
    - **代理 C（预览 + 剪辑）**：`crates/pureshot-app/src/record_result.rs`、`crates/pureshot-recorder/src/{playback.rs,trim.rs}`。剪辑的重编码在 `trim.rs` 内自包含实现（可复用 `bgra_to_nv12` 与 mp4.rs 的写法），不改 `mp4.rs`，避免与代理 A 的实时采集链路耦合。
  - 验收标准：录制栏可选具体扬声器/麦克风并持久化；轨迹与点击强化可独立开关且出现在成品；热键可在设置页录制、按下去选区即开录；结果窗可播放（有声）、定位、设入出点并导出新 MP4，进度与取消可用；`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo build --release` 全绿。
  - 体积预算：合计 +50–105 KB，release 预计 2.10–2.16 MB，按 2.25 MB 预留，仍低于 3 MB 评估线；实施完成后记录实测字节数与差值。
  - 风险与回退：WASAPI 独占/热插拔、MF 解码器兼容性、音画同步漂移、重编码 CPU 与一次性画质损失、逐帧 DIB 拷贝性能。预览解码不可用时回落首帧卡片；剪辑失败保留原文件并提示；GIF 剪辑不提供。
  - 飞书对照证据（第 38 轮已记录）：预览为 `record_preview_client` + 原生播放器；裁剪进入视频编辑器，`frame.dll` 有 `OnVideoEditorPreviewStart/CompileProgress/CompileDone`，`cccreator.dll` 有 `setTrimIn/setTrimOut/VECompileImpl`；即本地重编码并显示进度。
  - 实施结果（三代理并行，文件边界无重叠、无越界改动）：
    - **音频设备 + 鼠标效果**：`devices.rs` 用 `IMMDeviceEnumerator` 枚举活动端点、读 `PKEY_Device_FriendlyName`（显式处理 `VT_LPWSTR`/`VT_BSTR`），默认置顶、按名排序、按 ID 去重、空名回退「未命名设备」，COM 容忍 `RPC_E_CHANGED_MODE`；`audio.rs` 的 `AudioCapturer::start(&AudioSelection)` 按设备 ID `GetDevice`，失败 `warn!` 并回落默认；`mp4.rs` 的 `create` 改收 `&AudioSelection`；录制栏 10→11 按钮（新增「设备」，原「鼠标高亮」改「鼠标效果」），设备弹层分组 + 默认项 + 最多 8 行滚动、打开时重新枚举并归一化失效 ID，效果弹层三开关；HUD 新增轨迹（≥16ms 采样、500ms 寿命、128 点上限、选区外与工具栏区域不记录、渐隐折线 4px→1px、位于光标环与波纹之下），点击强化开关生效；录制栏按选区所在显示器宽度二分收窄，HUD 保持原始 DPI。
    - **录屏热键**：`HOTKEY_RECORD_ID=7`、默认 `Ctrl+Shift+R`；启动与配置变更时重绑；设置页新增「屏幕录制」行（空配置显示默认标签），参与冲突检测；`WM_HOTKEY` 在录制中或已有蒙层时忽略，否则以主线程待生效标记让新建会话进入录屏热键模式，松手直接返回 `RecordScreen`；蒙层创建失败撤销标记。
    - **预览 + 剪辑**：`playback.rs` 后台 MTA 解码线程 + WASAPI 渲染线程，视频队列 8 帧（满则丢帧不阻塞）、音频队列 1 秒；有音频时以 WASAPI 播放位置为主时钟，无音频/失败降级 QPC；seek 用序号握手等待（5s 超时），loop 约 100ms 粒度；实测发现 `MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING` 与 `..._ADVANCED_VIDEO_PROCESSING` 同时设置会让 `MFCreateSourceReaderFromURL` 返回 0x80070057，已实现「组合→高级→普通→空」回退链，并先用 `std::path::absolute` 规范化路径（含 `..` 时原会 E_INVALIDARG）；`trim.rs` 复用同一解码配置，RGB32→BGRA→`bgra_to_nv12`→H.264 + PCM→AAC，帧时长取源 PTS 差、末帧截断到出点，写 `.part.mp4` 再 rename，取消/失败清理半成品；结果窗 `record_result.rs` 后台打开播放（10s 超时）、16ms 轮询贴帧、时间轴（拖动 seek 限频 60ms）、入/出点、保存剪辑（进度/取消）、GIF 与不可解码文件禁用剪辑，关闭时先取消并 join 导出线程再销毁窗口。
  - 验证（主会话串行执行）：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0；app **203 passed、1 ignored**，工作区 **326 passed、3 ignored，共 332 个测试定义**（较第 37 轮 +39）；含真实 Media Foundation/WASAPI 集成测试：`decodes_mp4_and_seek_produces_poster_frame`、`audio_clock_advances_while_playing`、`exports_trimmed_mp4_and_cancel_cleans_up`。
  - 实测体积：release `target/release/pureshot.exe` 为 **2,167,296 字节**，SHA-256 `FE74AF3AAF7F2F084A65040A5461BA6EFD0E8314B57E42C48B7D62EBF8E09B8F`；较第 37 轮 2,055,168 增加 **112,128 字节（约 +109 KB）**，略高于估算上限 105 KB（剪辑与预览的 MF/WASAPI 管线代码量偏大），仍远低于 3 MB 评估线。未 commit／push／tag／Release。
  - 已知边界：热插拔仅在打开设备弹层时重新枚举，录制中拔设备不中途切换；WASAPI 仍为共享模式；弹层滚轮依赖系统「悬停在非活动窗口上时滚动」设置；窄屏收窄下限 1.0（1× 下整栏约 580px）；预览只实测本仓库产出的 H.264/AAC，第三方编码可能不可解码并回落缩略图；点强化的波纹仍受「键鼠实时提示」总开关约束；seek 同步等待最长 5s（UI 可能短暂卡顿）；4K60 软解依赖跳帧。真实 GUI 交互（弹层外观、滚轮、真实设备录制、结果窗拖动与导出）尚未人工验收。
  - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 37 轮 **2,055,168 字节**、SHA-256 `3C9C883EA3FFE709C0D7A774E2852A8F52997D930328E484ED82BDA4A546CA7E`，被 PID 48132 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round39-3C9C883E.exe` 并核对哈希。结束进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，替换后目标与源文件同为 **2,167,296 字节**、SHA-256 `FE74AF3AAF7F2F084A65040A5461BA6EFD0E8314B57E42C48B7D62EBF8E09B8F`；未自动启动，未动目录内其他文件。
  - 用户验收反馈（2026-12-22）：鼠标效果与录屏热键通过；音频设备入口要求改成与主工具栏一致的「声音按钮右侧下拉箭头」；预览窗口「卡得厉害、直接闪退、画面非常糊」。

- [x] 第 40 轮：录屏验收问题修复（2026-12-22 自动门禁完成，待用户复测）
  - 设备入口改为下拉箭头：`RecordBtn::Devices` 不再是独立按钮，`RecordBarLayout.buttons` 由 11 项回到 10 项，新增 `devices_chevron_rect`（声音按钮右侧 16×scale）；`hit_button` 在箭头区域返回 `Devices`，`button_rect(Devices)` 返回箭头矩形（弹层锚点随之移动）；箭头由 `draw_chevron_icon` 绘制，展开时朝上，选中了自定义设备时用强调色；删除原独立按钮图标 `draw_devices_icon`。交互与主工具栏「箭头/直线」下拉一致。
  - 预览卡顿/糊/闪退的三个根因与修复（`pureshot-recorder/src/playback.rs`、`pureshot-app/src/record_result.rs`）：
    1. **按原分辨率解码**：4K 录制单帧 33 MB，视频队列 8 帧 + DIB + 解码器缓冲，内存峰值可达数百 MB（分配失败即 abort，对应「直接闪退」），逐帧拷贝也拖垮 UI。修复：`open_reader` 新增 `max_width` 参数，预览固定按 `MAX_PREVIEW_WIDTH = 1280` 等比缩小解码（奇数宽高对齐偶数；解码器拒绝自定义尺寸时回落源尺寸），剪辑导出传 `None` 保持原分辨率；视频队列 `8 → 3`。
    2. **定位阻塞 UI**：`seek()` 会同步等待解码线程完成（最长 5 s），拖动时间轴每秒触发数十次即卡死。修复：新增非阻塞 `request_seek()`，UI 全部改走它并由定时器轮询位置；同步 `seek()` 保留给剪辑与测试。
    3. **GDI 拉伸模式发糊**：DC 默认 `BLACKONWHITE` 均值压缩，放大时既糊又慢。修复：放大/等比用 `COLORONCOLOR`（最近邻，锐利），缩小用 `HALFTONE`（保留细节）。
  - 新增测试：`preview_decode_caps_width_to_1280`（1600 宽视频经真实 MF 解码后宽度为 1280、宽高均为偶数，本机实测命中缩放路径）；`decodes_mp4_and_seek_produces_poster_frame` 增加 `request_seek` 断言（50 ms 内返回且位置立即回填 200 ms）；`record_bar_exposes_ten_buttons_plus_audio_device_chevron`（验证箭头紧跟声音按钮、箭头中心命中设备选择、箭头宽 16）。
  - 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0；app **203 passed、1 ignored**，工作区 **329 passed、3 ignored，共 333 个测试定义**；release **2,166,784 字节**（比第 39 轮少 512 字节），SHA-256 `00A8A148046F5DC8CD002BA6F718786B14D22285E0D26E334002634A1299404A`。未 commit／push／tag／Release。
  - 证据边界：缩放与定位改动由真实 Media Foundation 集成测试覆盖；GDI 拉伸模式属于呈现层，自动化测试不覆盖，仍需用户实机确认清晰度与流畅度；仍未做「录制→预览→拖动→导出」的完整人工走查。
  - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 39 轮 **2,167,296 字节**、SHA-256 `FE74AF3AAF7F2F084A65040A5461BA6EFD0E8314B57E42C48B7D62EBF8E09B8F`，被 PID 55176 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round40-FE74AF3A.exe` 并核对哈希。结束进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，替换后目标与源文件同为 **2,166,784 字节**、SHA-256 `00A8A148046F5DC8CD002BA6F718786B14D22285E0D26E334002634A1299404A`；未自动启动，未动目录内其他文件。

- [x] 第 41 轮：预览再次闪退与清晰度修复（2026-12-22 自动门禁完成，待用户复测）
  - 用户复测反馈：预览窗口「又闪退了，而且预览区域还是比较糊」，并质疑是否无法处理。
  - 诊断证据：
    1. Windows 事件日志两次崩溃均为 `0xc0000409`（failfast 7 = `FATAL_APP_EXIT`，即 `abort`），分别发生在「saved MP4 recording」后约 11 秒与 20 秒，均在结果窗预览期间；`%APPDATA%\PureShot\error.log` 无 panic 记录（旧 release 为 `panic = "abort"`，且 GUI 无 stderr）。
    2. 用真实崩溃产物 `PureShot_Record_2026-12-22_17-02-21.mp4` 跑 `playback_diagnostic_on_mp4`（open/play/3 秒解码/40 次拖动 seek/同步 seek/loop/drop）：duration 33816ms、first frame 1920x1044、decoded 46 frames、`after drag-seeks pos=32994`、`sync seek ok`、`loop phase done`，全程无 panic。解码线程与 seek 路径不是崩溃来源，崩溃在窗口侧；具体 panic 行本次未能定位（无日志可查）。改动完成后用同一文件复跑仍通过。
  - 结构性根因与修复：
    1. **`panic = "abort"` 让任何一处 panic 直接终止进程**：release 配置改为 `panic = "unwind"`（`Cargo.toml` 注释写明原因）；`record_result.rs` 的 `card_wnd_proc` 拆为外层 `catch_unwind` + 内层 `card_wnd_proc_inner`，panic 时记录并回落 `DefWindowProcW`，窗口不再随一处绘制缺陷退出。
    2. **panic 无日志**：`logging.rs` 新增 `install_panic_hook()`，把线程名、`文件:行:列`、panic 消息追加到 `%APPDATA%\PureShot\error.log`（`[PANIC]` 行）并写 stderr；`main.rs` 在 `init_logging()` 后安装。下次若仍 panic，日志可直接定位。
    3. **1280 固定解码导致二次放大发糊**：`PlaybackSession::open` 改为 `open(path, max_width: Option<u32>)`，预览按结果窗画面区**物理像素宽度**解码（`start_preview` 传 `stage_rect` 宽），`MAX_PREVIEW_WIDTH 1280 → 2560`、新增 `MIN_PREVIEW_WIDTH = 640` 夹取；`open_reader` 仅在源宽超过上限时等比缩小，否则保持源尺寸，贴图接近 1:1；剪辑导出仍传 `None` 保持原分辨率。
    4. **GDI 状态残留**：`paint_stage` 用 `SaveDC`/`RestoreDC` 包裹 `SetStretchBltMode`，`HALFTONE` 时先 `SetBrushOrgEx(0,0)`；放大用 `COLORONCOLOR`（最近邻，锐利），缩小用 `HALFTONE`（保细节）。
  - 接口与测试变化：`PlaybackSession::open(path, max_width: Option<u32>)`（`trim.rs` 走 `open_reader` 不受影响）；原 `preview_decode_caps_width_to_1280` 改为 `preview_decode_respects_width_cap`（默认 `None` 保持 1600 源宽；`Some(1024)` 缩到 1024 且宽高为偶数）；保留手动诊断测试 `playback_diagnostic_on_mp4`（`#[ignore]`，读 `PURESHOT_DIAG_MP4`）。
  - 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0；app **204 passed、1 ignored**，工作区 **331 passed、3 ignored，共 334 个测试定义**；release 体积与 panic 策略归因见下。
  - 实测体积与归因：`cargo build --release --config 'profile.release.panic="abort"'` 实测 **2,170,880 字节**，标准配置（unwind）**2,924,544 字节**；即本轮代码净增约 4 KB，`panic = "unwind"` 的展开表带来 **+753,664 字节（约 +736 KB）**，合计较第 40 轮 +757,760 字节。仍低于 3 MB 评估线，但余量收窄到约 75 KB，后续新增依赖或功能需先核算体积。SHA-256 `8F844820CC3E8E1112A63F3C8884CB1887BE486C0F85F9FDA8AD07EAD4FC8425`。未 commit／push／tag／Release。
  - 证据边界：GDI 呈现清晰度与真实交互流畅度自动化测试不覆盖，需用户实机复测；窗口侧 panic 的具体行待 `error.log` 复现定位，本轮只保证「不再闪退」与「可定位」；`panic = "unwind"` 的代价是展开表增大，体积变化如实记录。
  - 过程事故：体积实验脚本误用 Windows PowerShell 5.1 的 `Set-Content`（默认 ANSI 编码）写坏 `Cargo.toml` 中文注释，已 `git checkout -- Cargo.toml` 恢复并重新应用本轮改动，最终文件为合法 UTF-8；后续同类实验改用 `cargo --config` 覆盖或 pwsh 7 显式 UTF-8。
  - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 40 轮 **2,166,784 字节**、SHA-256 `00A8A148046F5DC8CD002BA6F718786B14D22285E0D26E334002634A1299404A`，被 PID 62164 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round41-00A8A148.exe` 并核对哈希一致。结束进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，替换后目标与源文件同为 **2,924,544 字节**、SHA-256 `8F844820CC3E8E1112A63F3C8884CB1887BE486C0F85F9FDA8AD07EAD4FC8425`；未自动启动，未动目录内其他文件。

- [x] 第 42 轮：预览清晰度修复（2026-12-22 自动门禁完成，待用户复测）
  - 用户复测反馈：「不闪退了，但是预览还是好糊」。闪退兜底生效，只剩清晰度问题。
  - 诊断证据：
    1. 码率估算：`PureShot_Record_2026-12-22_17-02-21.mp4` 15.9 MB / 33.8 秒 ≈ **3.9 Mbps**（目标 12 Mbps 未达到，但静态 IDE 画面下编码内容本身不糊）。
    2. 用 `playback_dump_frames_to_png`（新增 `#[ignore]` 诊断测试）把 10 秒处解码帧按原尺寸导出 PNG：**源视频实际为 3840×2088（4K）**，解码帧文字、表格全部锐利——判定源编码无问题。第 41 轮看到的 1920/2560 都是上限缩放后的采样结果。
    3. 对比实验 `preview_sharpness_compare`（新增 `#[ignore]`，同一帧五种路径导出 PNG 到 `.temp/frames/`）：MF 预缩到 1128 宽最糊（= 第 41 轮产品行为，正是用户所见）；GDI HALFTONE 缩小居中仍虚；**自写面积平均（box filter）缩小最清晰**；MF 缩到 2560 再 box 与 4K 全解码再 box 肉眼几乎无差；1920 再 box 开始变软。
  - 根因：第 40/41 轮把「按窗口宽度解码」当作省内存手段，但 MF 视频处理器把 3840 缩到窗口宽（约 0.3×）时的重采样质量差，文字被糊掉；糊在解码缩放，不在编码、不在 GDI 1:1 贴图。
  - 修复：
    1. `playback.rs`：`MAX_PREVIEW_WIDTH` 定为 **2560**（4K 源先由 MF 缩到 2560；不再按窗口宽度预缩），`PlaybackSession::open(path, None)` 即使用该上限；`Some(w)` 仍可显式指定更小宽度（保留能力）。
    2. `record_result.rs`：`start_preview` 改为 `PlaybackSession::open(&path, None)`；`paint_stage` 在目标尺寸小于解码帧时走 `resample_bgra`（面积平均缩小）+ `blit_bgra`，结果按「帧序号 + 目标尺寸」缓存（`StageCache`），同帧不重算；放大或 1:1 时仍走 GDI `COLORONCOLOR` 最近邻（CPU 低）。
    3. 删除第 41 轮为「按窗口预缩」服务的 HALFTONE/SaveDC 包裹逻辑（放大路径改用 `COLORONCOLOR` 并保留 `SaveDC`/`RestoreDC`），`CardState` 新增 `frame_seq` / `stage_cache`。
  - 性能实测（release `opt-level="z"`，测试内计时）：box 缩小 3840×2088→1128×613 为 19.6 ms；**2560×1392→1128×613 为 12.8 ms**，30fps 预算内；解码内存从 4K 的 96 MB（3 帧队列）降到 43 MB。缓存命中时（暂停、重绘）零重算。
  - 新增测试：`playback_dump_frames_to_png`（`#[ignore]`，按 `PURESHOT_DIAG_MP4` 导出指定时刻 PNG）、`preview_sharpness_compare`（`#[ignore]`，五种缩放路径对比 PNG）；`preview_decode_respects_width_cap` 语义更新（`None` 使用 2560 上限、`Some(1024)` 仍等比缩到 1024）；recorder 增加 `png` dev-dependency。**测试定义 334 → 336**。
  - 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0；app **204 passed、2 ignored**，工作区 **332 passed、4 ignored**；release **2,926,080 字节**，SHA-256 `122AB5728E03712FBEB3E83CC15C30C533E47D049D5C2792E9D3F213346AF9B5`（较第 41 轮 +1,536 字节）。未 commit／push／tag／Release。
  - 证据边界：清晰度对比是真实 4K 录屏的解码帧 PNG（人工目视），已覆盖「源帧清晰 / 各缩放路径差异」；但 `paint_stage` 的最终屏幕呈现仍需用户实机确认。播放流畅度只按代码路径与单帧耗时估算，未做真实 30fps 连续播放的帧率测量。
  - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 41 轮 **2,924,544 字节**、SHA-256 `8F844820CC3E8E1112A63F3C8884CB1887BE486C0F85F9FDA8AD07EAD4FC8425`，被 PID 36356 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round42-8F844820.exe` 并核对哈希一致。结束进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，替换后目标与源文件同为 **2,926,080 字节**、SHA-256 `122AB5728E03712FBEB3E83CC15C30C533E47D049D5C2792E9D3F213346AF9B5`；未自动启动，未动目录内其他文件。

- [x] 第 43 轮：预览闪屏修复与清晰度二次修复（2026-12-23 自动门禁完成，待用户复测）
  - 用户复测反馈：「清晰度好了一些，但还是有些糊」「预览播放的时候存在闪屏状态，影响比较大」。
  - 闪屏根因（第 42 轮引入）：缩小路径在窗口 DC 上分多笔绘制——先 `fill_rect_gdi` 铺背景，再 `blit_bgra`（每次新建 memDC + CreateDIBSection + memcpy + BitBlt）。GDI 对窗口的绘制不是原子批处理，DWM 可能合成到「背景已擦、图像未贴」的中间态；第 42 轮之前的放大/1:1 路径是单笔 `StretchDIBits`，所以旧版不闪。
  - 闪屏修复（`record_result.rs`）：`StageCache` 改为**持久离屏 DIB**（尺寸 = 画面区物理尺寸；背景色只在建缓冲时铺一次），每帧把重采样结果直接写进 DIB，窗口 DC 上只做一次 `StretchDIBits`。所有路径（面积平均 / GDI HALFTONE / 恒等拷贝）都先合成进缓存再贴图。
  - 清晰度根因：结果窗可被拉到 4K 宽（用户截图即接近全屏），而解码上限固定 2560 → 放大 1.5× 发糊。修复：解码宽度改为**画面区物理宽度 × 1.5 超采样**（夹 640–3840），窗口变大 350ms 防抖（`TIMER_PREVIEW_RESIZE`）后**异步重开**预览（`maybe_reopen_preview`，解宽度不足时保留位置与播放状态重新打开）；`adopt_preview_result` 通过 `reopen_restore` 恢复位置/入出点/播放状态。
  - 缩放分档（`use_gdi_stretch`，阈值 ratio ≥ 0.85）：接近 1:1 时面积平均的输出像素与源几乎一样多、CPU 太贵而视觉差异极小，改用 GDI HALFTONE 单笔画进离屏 DIB（全屏 3840→3800 走此路径）；明显缩小仍走自写面积平均（行优先 + 定点倒数乘法替代运行时除法，`resample_box_into` + `StageTarget`）。
  - 尝试并否决的两条路（有实测依据）：
    1. **两阶段 box（先水平再垂直）**：输出中间像素 2.36M 是单遍的 3.4 倍，4K→1128 实测 47ms（单遍 12.8–16.3ms），弃用。
    2. **给 `pureshot-app` 单独 `opt-level = 3`**：实测反而更慢（4K→1128 33.7ms）且 release 体积 3,597,824 字节（超 3MB 线），已回退，profile 保持 `"z"`。
  - 性能实测（release，`resample_timing_probe`）：3840×2088 → 1128×613 为 16.3ms、→1660×900 为 19.0ms、→1920×1044 为 22.4ms；产品路径中默认窗口解码 2538（比 4K 少 34% 读取）约 12–13ms/帧，30fps 预算内；全屏走 GDI 仅 2–3ms。
  - 新增测试：`preview_target_width_scales_with_stage`（640 下限 / 1692→2538 / 3800→3840）、`near_one_to_one_scaling_uses_gdi_path`（全屏走 GDI、默认窗口走面积平均、放大、空尺寸）、`resample_box_averages_covered_source_pixels`、`resample_box_writes_only_inside_rect_with_stride`、`resample_box_identity_copy_preserves_pixels`；诊断对照新增 `cmp-near-box.png` / `cmp-near-gdi.png`（3300 宽，ratio≈0.86，GDI 目视清晰可用）。
  - 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0；app **209 passed、3 ignored**，工作区 **336 passed、6 ignored，共 342 个测试定义**；release **2,928,640 字节**（较第 42 轮 +2,560），SHA-256 `1817BED53F0B0EBCB1CE49A34D94918AB308D435C930E6E720DEF5632A4BAFD3`。未 commit／push／tag／Release。
  - 证据边界：闪屏由「窗口 DC 多笔绘制」结构性消除（单笔贴图），但 DWM 合成行为无法自动化验证，需用户实机确认；面积平均清晰度用真实 4K 帧 PNG 对照过（cmp-box / cmp-near-gdi），最终屏幕观感仍需人工验收。窗口拉大后的重开有约 350ms 防抖延迟，期间时间轴显示「正在准备预览…」。
  - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 42 轮 **2,926,080 字节**、SHA-256 `122AB5728E03712FBEB3E83CC15C30C533E47D049D5C2792E9D3F213346AF9B5`，被 PID 43280 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round43-122AB572.exe` 并核对哈希一致。结束进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，替换后目标与源文件同为 **2,928,640 字节**、SHA-256 `1817BED53F0B0EBCB1CE49A34D94918AB308D435C930E6E720DEF5632A4BAFD3`；未自动启动，未动目录内其他文件。

- [x] 第 44 轮：预览掉帧修复（2026-12-23 自动门禁完成，待用户复测）
  - 用户复测反馈：「等了几秒钟后，清晰度很不错了。闪屏问题没有了。只是预览状态现在有点掉帧，卡卡的」——闪屏与清晰度目标达成，剩掉帧。
  - 实测各环节成本（`preview_frame_cost_probe`，release）：
    - **GDI HALFTONE 3840×2088 → 3800×2066：131.96 ms/帧**——全屏预览卡顿的直接原因；
    - 32 MB Vec 分配 + 拷贝：约 20 ms/帧（解码线程侧）；
    - 面积平均 4K→1660×900：16.7 ms/帧；
    - 单笔贴图（memDC）：微秒级。
  - 根因：第 43 轮「ratio ≥ 0.85 走 GDI HALFTONE」把用户的近全屏窗口推进了 GDI 路径，而 GDI 的 HALFTONE 是 CPU 抖动算法，4K 尺寸下极慢（当时只对比了静态图质量，没测耗时）。
  - 修复思路：**让解码尺寸精确对齐显示尺寸**，呈现层做 1:1 拷贝（几毫秒），把缩放交给 MF 解码器（硬件路径）：
    1. `playback.rs`：`Probe` / `PlaybackSession` 新增解码输出宽高 `frame_size()`（来自 `GetCurrentMediaType` 的实际输出尺寸）。
    2. `desired_decode_width(stage, src_w, src_h)`：显示宽度 ≥ 2560 时按等比适配后的显示宽度精确解码；< 2560 时固定 2560 超采样（小窗口仍需超采样 + 面积平均，MF 大幅预缩会糊）。
    3. `adopt_preview_result` 校准：实际解码尺寸与期望差 > 6px 且解码器接受了自定义尺寸（输出 ≈ 请求宽度）时，丢弃这次会话、按校准宽度异步重开（`reopen_restore` 保留位置与播放状态）；解码器回落到源尺寸时不反复重试。
    4. `maybe_reopen_preview` 用同一校准逻辑（防抖 350ms 后，放大/缩小方向都会按需重开）。
    5. 删除 GDI 0.85 分档（`use_gdi_stretch`）；GDI HALFTONE 只保留给真正的放大场景（stage > 3840 的超宽屏）。
    6. `near_copy_into`：缩放比例 ≥ 99.5% 时逐像素最近邻（宽度相同时退化为整行 `copy_from_slice`），避免「差几个像素」也做全帧面积平均。
  - 稳态每帧成本（估算）：全屏 3310×1800 解码 → 恒等行拷贝 24 MB（约 3 ms）+ copy_bgra（约 3 ms）+ 单笔贴图；默认窗口走 2560 超采样 + 面积平均（约 12 ms）。
  - 测试：新增 `initial_and_desired_decode_widths`（首次 2560/3800；全屏 3800×1800 stage、3840×2088 源 → 3310；默认 1660 → 2560）、`near_copy_uses_nearest_neighbor_for_tiny_differences`（200→199 逐像素原值）；删除 `use_gdi_stretch` 及其测试；`resample_box_*` 三个测试继续覆盖面积平均与跨步/偏移。
  - 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0；app **209 passed、4 ignored**，工作区 **336 passed、7 ignored，共 343 个测试定义**；release **2,930,176 字节**（较第 43 轮 +1,536），SHA-256 `C9327D524226A0B04D8AA965A6C18400584601442163B18D22B4B0A2FEC9010E`。未 commit／push／tag／Release。
  - 证据边界：GDI 132 ms 与各组件耗时是实测；1:1 路径的端到端流畅度（含 MF 解码线程、DWM 呈现）未做真实 30fps 测量，需用户实机确认。超宽屏（画面区 > 3840 宽）仍会走面积平均缩到大尺寸输出，可能偏慢，属已知限制。
  - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 43 轮 **2,928,640 字节**、SHA-256 `1817BED53F0B0EBCB1CE49A34D94918AB308D435C930E6E720DEF5632A4BAFD3`，被 PID 58336 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round44-1817BED5.exe` 并核对哈希一致。结束进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，替换后目标与源文件同为 **2,930,176 字节**、SHA-256 `C9327D524226A0B04D8AA965A6C18400584601442163B18D22B4B0A2FEC9010E`；未自动启动，未动目录内其他文件。

- [x] 第 45 轮：预览播放卡顿根治（GPU 解码）与录制端帧率根因（2026-12-23 自动门禁完成，待用户复测）
  - 用户复测反馈：「播放还是感觉有掉帧的情况，不顺畅」。
  - 诊断（三层，全部实测）：
    1. **解码吞吐**（`playback_decode_throughput_probe`，release）：2560 宽 19.3 fps、3312 宽 13.0 fps、3840 宽 12.0 fps——低于文件帧率即掉帧。
    2. **格式矩阵**（`playback_format_matrix_probe`）：NV12 原生 **96–106 fps**、RGB32 原生 32.7 fps、RGB32+自定义缩放 23.6 fps——判断慢在 MF 的 **CPU 视频处理器**（YUV→RGB32 + 缩放）。
    3. **D3D 矩阵**（`playback_d3d_matrix_probe`）：带 MF D3D 设备管理器时 NV12 140/299 fps、**RGB32+自定义尺寸 167 fps**，且样本全部是 GPU 纹理（fmt=88 B8G8R8X8）。
    4. **管线吞吐**（`gpu_pipeline_throughput_probe`）：GPU 路径 2560 宽 **103.8 fps（8.5ms/帧）**、3312 宽 **59.6 fps（14.4ms/帧）**。
    5. **源文件真实帧率**：帧 PTS 间隔 51ms ≈ **19.6fps**（录制选的是 30FPS）——所谓「19.7fps」正是文件帧率，管线有余量。
  - 修复（`pureshot-recorder`）：
    1. 新增 `src/gpu.rs`（`D3dReader`）：D3D11 硬件设备（BGRA+VIDEO_SUPPORT）+ `MFCreateDXGIDeviceManager` + `ID3D10Multithread::SetMultithreadProtected(TRUE)`（**必需**：不开启时 release 构建 Map 与解码并发直接 access violation）+ staging 纹理读回（复用、按尺寸重建）。
    2. `open_reader` 改为「GPU 优先、CPU 回退」：`open_reader_impl(url, max_width, Option<D3dReader>)`；GPU 模式挂 `MF_SOURCE_READER_D3D_MANAGER` + ADVANCED_VIDEO_PROCESSING；任何一步失败 warn 后回退原 CPU 链路（预览不因 GPU 不可用而失效）。
    3. `read_video_frame` 增加 GPU 分支：样本是 D3D 纹理时经 `read_bgra` 读回（BGRA、尺寸取自纹理）；读回失败回退 CPU 拷贝。
    4. `ReaderBundle.gpu: Option<Mutex<D3dReader>>`；Cargo 增加 `Win32_Graphics_Direct3D{,10,11}`、`Win32_Graphics_Dxgi{,_Common}` 特性。
  - 修复（结果窗 `record_result.rs`，**第 41 轮起的隐藏 panic**）：日志中每次结果窗都出现 `[PANIC] RefCell already mutably borrowed`。根因：`finish_scrub` 在持有 `ACTIVE_CARD.borrow_mut()` 时调用 `ReleaseCapture()`，Windows 同步重入窗口过程触发 `WM_CAPTURECHANGED` → 再次 `borrow()` 崩溃（被 catch_unwind 兜住所以只表现为某些操作失灵）。修复：`ReleaseCapture`/`SetCapture` 全部移到借用结束后调用。
  - 修复（录制端，`pureshot-capture/src/dxgi_region.rs`）：`AcquireNextFrame(0)` 零超时在采集节拍与 DWM 呈现相位错位时大量空转（`stale`），实测录制只有 11.8–25fps（日志 `frames=212/18s`）。改为 `AcquireNextFrame(15ms)` 短超时；`capture loop stopped` 统计日志从 `info!` 提升为 `warn!`（release 只编译 warn/error，之前无法诊断 sent/dropped/stale）。
  - 实测否决：
    1. 每帧新建 staging / 不缓存：无必要（复用正确）。
    2. `ID3D11Texture2D::from_raw` + Drop Release：会干扰解码器帧池引用，改为 `ManuallyDrop` 借用语义（sample 存活期间纹理有效）。
    3. 编码链基准（`encode_throughput_probe_4k`）：4K 90 帧 55.3 fps（18.1ms/帧），**不是**录制瓶颈；瓶颈在采集节拍。
  - 新增探针/测试（均 `#[ignore]`）：`playback_decode_throughput_probe`、`playback_format_matrix_probe`、`playback_d3d_matrix_probe`、`gpu_pipeline_throughput_probe`、`gpu_readback_smoke`、`encode_throughput_probe_4k`。**测试定义 343 → 349**。
  - 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0；app **209 passed、4 ignored**，recorder **22 passed、8 ignored**，工作区 **336 passed、13 ignored，共 349 个测试定义**；release **2,934,784 字节**（较第 44 轮 +4,608），SHA-256 `DB3C8C9C142A08A457979BD74A598B1CA445F6DECF9ACAE2BEE07D2D3BB46D4F`。未 commit／push／tag／Release。
  - 证据边界：GPU 读回与吞吐为 release 实测；`AcquireNextFrame` 短超时的录制帧率提升需用户实机录制确认（本机无 GUI 自动化授权）；录制「11.8fps 时隐时现」是否完全由零超时导致，仍需实测 sent/dropped/stale 数据验证；GPU 不可用（无显卡/RDP）时自动回退 CPU 路径，性能回到第 44 轮水平。
  - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 44 轮 **2,930,176 字节**、SHA-256 `C9327D524226A0B04D8AA965A6C18400584601442163B18D22B4B0A2FEC9010E`，被 PID 34796 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round45-C9327D52.exe` 并核对哈希一致。结束进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，替换后目标与源文件同为 **2,934,784 字节**、SHA-256 `DB3C8C9C142A08A457979BD74A598B1CA445F6DECF9ACAE2BEE07D2D3BB46D4F`；未自动启动，未动目录内其他文件。
  - 用户复测（2026-12-23）：「感觉好了很多」。实测当次产物 `PureShot_Record_2026-12-23_11-12-54.mp4`：3840×2088、19.9s、846 帧、**41.1 fps**（目标 60FPS）、帧间隔 p50=p95=24ms、无长空洞；录制日志 `sent=846 dropped=15 stale=261`；结果窗无 PANIC（RefCell 修复生效）。对比修复前 18s/212 帧（11.8fps）：帧率提升 3.5×、时间轴均匀。剩余 60fps 差距在采集循环单轮耗时（DXGI 等待 15ms + 32MB 回读 > 16.7ms 预算），需双缓冲异步回读，风险高，用户同意「可以先这样」。

- [x] 第 46 轮：结果窗交互修复（2026-12-23 自动门禁完成，待用户复测）
  - 用户反馈三项：
    1. 设置入点后，时间轴应从入点开始显示蓝色；
    2. 导出时时间轴中央「正在导出 N%」与轨道重叠；
    3. 结果窗强制置顶，切换其他应用仍盖在最上层。
  - 修复（`crates/pureshot-app/src/record_result.rs`）：
    1. **时间轴蓝色语义改为剪辑区间**：原来把「0→播放头」（播放进度）染蓝，设了入点后蓝区仍从 0 开始，与剪辑语义不符。改为「入点→出点」区间用 ACCENT 填充（导出时底色 ACCENT_SOFT +「已处理进度」ACCENT 叠加）；播放位置只由播放头圆点表达。
    2. **去掉导出中的中央提示**：导出进度已由轨道进度、左侧百分比、底部操作条三处表达，中央再放一行会与轨道垂直重叠；同时把轨道底色的绘制移入 `preview_ok` 分支，无预览状态（准备中/GIF/无法预览）只显示居中提示、不再画空轨道。
    3. **移除 `WS_EX_TOPMOST`**：窗口创建改用 `WINDOW_EX_STYLE::default()`，保留创建时一次 `SetForegroundWindow` 激活；切换其他应用后可被正常遮挡。
  - 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0；工作区 **336 passed、14 ignored，共 350 个测试定义**（+1：`source_frame_stats_probe` 源帧率探针）；release **2,934,784 字节**（与第 45 轮同体积），SHA-256 `280FDAFB54C1DCFAE05C158312E2547C6E658A59EBA20BB3DFCD7F9F3C123499`。未 commit／push／tag／Release。
  - 证据边界：三项均为呈现/窗口行为，自动化测试不覆盖，需用户实机确认。
  - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 45 轮 **2,934,784 字节**、SHA-256 `DB3C8C9C142A08A457979BD74A598B1CA445F6DECF9ACAE2BEE07D2D3BB46D4F`，被 PID 31480 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round46-DB3C8C9C.exe` 并核对哈希一致。结束进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，替换后目标与源文件同为 **2,934,784 字节**、SHA-256 `280FDAFB54C1DCFAE05C158312E2547C6E658A59EBA20BB3DFCD7F9F3C123499`；未自动启动，未动目录内其他文件。

- [x] 第 47 轮：键盘快捷键与剪辑按钮层级（2026-12-23 自动门禁完成，待用户复测）
  - 用户反馈两项：
    1. 预览需要键盘快捷键：空格 播放/暂停、左右键 前进后退；
    2. 「恢复全长 / 设为入点 / 设为出点」与主操作按钮同排同样式，层级混乱，应移到进度条下方用次级交互。
  - 键盘快捷键（`WM_KEYDOWN`，仅结果窗聚焦时生效，不装全局钩子）：
    - 空格：播放 / 暂停（只响应首次按下，忽略自动重复）；
    - ← / →：跳转 ±5 秒（`KEY_SEEK_STEP_MS`，允许按住连续跳）；
    - I / O：以当前位置设入点 / 出点（与次级按钮等价，便于按钮移走后仍可快捷操作）；
    - Esc 关闭保持不变。无预览时空格不触发「用系统播放器打开」，避免误操作。
  - 按钮层级重构：
    - `TIMELINE_H` 42 → 70（逻辑），上 38px 为轨道行（轨道、时间文字、提示），下 32px 为次级剪辑按钮行；
    - 三个按钮从底部操作条移到时间轴下半部分，改为**文字链接样式**（无边框无填充，hover 只显示浅色圆角底，禁用态变灰），与主操作条（播放圆钮 / 保存剪辑 / 打开文件夹 / 复制到剪贴板）形成清晰层级；
    - 删除 `in_point_rect` / `out_point_rect` / `reset_range_rect`，新增 `timeline_action_rect_for(scale, index)`；`hit_test` 优先判断时间轴区域按钮；`track_hit_rect` 仍是轨道行客户区坐标，不与按钮行重叠；
    - 按钮行右侧显示快捷键提示「空格 播放 · ←→ 5 秒 · I/O 入出点」，提升发现性；窗口过窄时提示会被按钮行右边界挤开（LeftEllipsis 截断）；
    - 抽 `apply_range_action` 供鼠标与键盘共用，删除 `handle_click` 内联的三段逻辑。
  - 新增测试：`timeline_action_buttons_sit_below_track_row`（三按钮完全位于轨道行下方、彼此不重叠、保持 ≥60×20 可点击尺寸、不超出时间轴）。**测试定义 350 → 351**。
  - 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0；app **210 passed、4 ignored**，工作区 **337 passed、14 ignored**；release **2,936,320 字节**（较第 46 轮 +1,536），SHA-256 `8D5EFB8136F9DBBFE5814A9A1220C91B279825E21001F594C8B165C76969B579`。未 commit／push／tag／Release。
  - 证据边界：键盘响应与按钮外观属窗口交互，自动化仅覆盖按钮几何；快捷键需用户实机确认（焦点在结果窗时生效）。时间轴加高 28 逻辑像素后画面区相应变矮（窗口总高不变）。
  - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 46 轮 **2,934,784 字节**、SHA-256 `280FDAFB54C1DCFAE05C158312E2547C6E658A59EBA20BB3DFCD7F9F3C123499`，被 PID 56280 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round47-280FDAFB.exe` 并核对哈希一致。结束进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，替换后目标与源文件同为 **2,936,320 字节**、SHA-256 `8D5EFB8136F9DBBFE5814A9A1220C91B279825E21001F594C8B165C76969B579`；未自动启动，未动目录内其他文件。
  - 用户复测（2026-12-23）：快捷键「生效了」；但次级按钮「太丑了，看起来就很随意」——三个文字链接散在轨道行左侧，缺少结构感。

- [x] 第 48 轮：次级剪辑按钮改为分段控件（2026-12-23 自动门禁完成，待用户复测）
  - 用户反馈：第 47 轮的三个文字链接「太丑了，看起来就很随意」。
  - 修复（`crates/pureshot-app/src/record_result.rs`）：
    1. 三个按钮合并为一个**分段控件**：`timeline_action_group_rect` 给出整组外框（3×102×26 逻辑像素），三段等宽首尾相接，组内两条内缩分隔线；段间无间隙，视觉上是一组剪辑工具而不是散落按钮。
    2. 每段加**自绘小图标**（12×12 逻辑，扫描线填充，随 DPI 放大）：恢复全长 = 水平双向箭头、设为入点 = `[`、设为出点 = `]`；图标 + 文字左对齐排布（12px 内边距 + 12px 图标 + 6px 间距）。
    3. 悬停：段内浅色圆角底（圆角跟随外框）、图标与文字转白；禁用：图标与文字同时变灰。
    4. 快捷键提示颜色从 `TOOLBAR_ICON_DISABLED` 提升到可读级别，位置保持在按钮组右侧、不与其重叠（窄窗口时按按钮组右边界挤压）。
  - 新增测试：`timeline_action_buttons_sit_below_track_row` 更新为分段控件语义（三段共享同一行、首尾相接、与外框两端对齐）；新增 `#[ignore]` 视觉检查 `timeline_range_group_preview_png`（离屏画出外框、分隔线与三个图标，导出 1×/3× PNG 到 `.temp/frames/`，已人工确认图标成形为 ↔ [ ]）。**测试定义 351 → 352**。
  - 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0；app **210 passed、5 ignored**，工作区 **337 passed、15 ignored**；release **2,937,856 字节**（较第 47 轮 +1,536），SHA-256 `AE471DBA50F44CE5D637E74345DABC75ABFE4025192F1DF29461EF8E5D517219`。未 commit／push／tag／Release。
  - 证据边界：图标与控件外观用离屏 PNG 人工确认；真实界面下的文字排布、hover 与禁用态仍需用户实机查看。
  - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 47 轮 **2,936,320 字节**、SHA-256 `8D5EFB8136F9DBBFE5814A9A1220C91B279825E21001F594C8B165C76969B579`，被 PID 56796 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round48-8D5EFB81.exe` 并核对哈希一致。结束进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，替换后目标与源文件同为 **2,937,856 字节**、SHA-256 `AE471DBA50F44CE5D637E74345DABC75ABFE4025192F1DF29461EF8E5D517219`；未自动启动，未动目录内其他文件。

- [x] 第 49 轮：剪辑导出提速（NV12 直通 + 解码/编码双线程流水）（2026-12-23 自动门禁完成，待用户复测）
  - 用户反馈：第 48 轮界面「看着还可以」，但「保存剪辑，感觉导出的有点慢」。
  - 原管线与实测：`open_reader(None)` 解码 RGB32（4K 读回 ~20ms）→ `bgra_to_nv12`（~10ms）→ SinkWriter H.264 硬件编码（~9ms）全串行，约 25fps，50 秒视频导出约 96 秒。
  - 阶段一（NV12 直通，`playback.rs` + `trim.rs`）：新增 `ReaderOutput{Bgra,Nv12}` 与 `open_reader_with(path,max_width,output)`；NV12 模式跳过 GPU 读回链，直接请求解码器原生 NV12（宽高偶数才尝试），被拒时 `warn!` 并回退 RGB32。新增 `ClipPixels{Bgra,Nv12}`、`ClipFrame`、`read_clip_frame`：NV12 时从锁定的 MF buffer 逐行收缩 stride 拷贝为紧密 `w*h*3/2`；源 stride 等于宽度时无多余拷贝。`ClipWriter::write_video` 按像素类型分派：NV12 校验尺寸后直接写编码器，BGRA 保留 `bgra_to_nv12` 回退。实测该文件 stride=3840=宽度，NV12 生效。
  - 阶段一实测（release，10 秒片段）：300 帧解码 5.51s（54.5fps / 18.4ms）、300 帧编码 2.82s（106.5fps / 9.4ms）；`export_throughput_probe` 10 秒片段 14.12s（0.7x 实时），瓶颈为两者串行相加。
  - 阶段二（双线程流水，`trim.rs`）：`export_trim_inner` 在调用线程（MTA）创建 writer 后，把 reader 与解码循环整体交给 `trim-decode` 线程（`sync_channel(2)` 有界队列，约 25MB 峰值），编码线程只负责 `WriteSample`/`write_audio` 与进度回调；`ClipWork{Video,Audio,Failed}` 保持原有音视频交错顺序与 PTS/时长裁剪逻辑（`decode_clip_work` 从原循环原样迁移，含「无有效帧」错误）。COM 接口未实现 `Send`，用 `DecoderBundle` newtype + `unsafe impl Send` 表达「MTA 下同一时刻单线程独占」约定，并注释安全前提；调用线程为 STA 时（`CoInitializeEx(MTA)` 失败）退化为同线程串行路径。取消：进度回调返回 false → 编码侧返回 Interrupted → 丢弃接收端 → 解码线程 send 失败退出 → join；解码错误经 `ClipWork::Failed` 回传；线程 panic 映射为错误。
  - 阶段二实测（release，同一 10 秒片段）：导出 8.57s（1.2x）与 7.63s（1.3x，磁盘缓存暖机后），输出经 `probe_duration_ms` 复读为 10017ms；50 秒视频预计约 38–42 秒（原约 96 秒，整体约 2.3–2.5 倍）。
  - 新增探针（均 `#[ignore]`）：`export_throughput_probe`（导出前 10 秒并复读时长）、`export_stage_cost_probe`（分别测 NV12 解码与重编码帧率，定位瓶颈）。`ReaderOutput` 增加 `Debug` 派生供探针打印。**测试定义 352 → 354**。
  - 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0；app **210 passed、5 ignored**，工作区 **337 passed、17 ignored，共 354 个测试定义**；release **2,969,600 字节**（较第 48 轮 +31,744，NV12 直通与线程流水），SHA-256 `1D9284E52352C5B69AF20BD2E3B5C04D57CC3AD79C7FA65D44DE31F0B2E6D4B3`，仍低于 3 MB。未 commit／push／tag／Release。
  - 证据边界：速度数据来自本机该 4K 录屏文件的 release 探针与 `probe_duration_ms` 复读；真实界面导出（进度条节奏、取消、失败提示）仍需用户复测。NV12 直通只在源尺寸偶数且解码器接受时生效，否则自动回退旧管线（速度回落到本轮之前）。剩余瓶颈为软件解码约 18ms/帧，GPU NV12 解码与真正的零拷贝直通未实施。
  - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 48 轮 **2,937,856 字节**、SHA-256 `AE471DBA50F44CE5D637E74345DABC75ABFE4025192F1DF29461EF8E5D517219`，被 PID 25388 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round49-AE471DBA.exe` 并核对哈希一致。结束进程后覆盖 `D:\Software_on\pureshot-dev-20261221-0.5.2-highlighter-7903BF2C.exe`，替换后目标与源文件同为 **2,969,600 字节**、SHA-256 `1D9284E52352C5B69AF20BD2E3B5C04D57CC3AD79C7FA65D44DE31F0B2E6D4B3`；未自动启动，未动目录内其他文件。

- [x] 第 50 轮：导出尾部卡顿／「越往后越慢」根因修复（音频交错落后）（2026-12-23 自动门禁完成，待用户复测）
  - 用户反馈：第 49 轮交付后感觉「越往后导出越慢」，询问是否与电脑性能有关。
  - 复现：对用户新录的 30 秒 4K 文件（`PureShot_Record_2026-12-23_12-59-32.mp4`，3840×2088、31.8fps）导出前 8 秒，进度到 6 秒只用了约 4 秒，随后尾部停住，总耗时 38.7 秒；导出完整 27 秒时进程内存涨到 2 GB 以上且吞吐骤降。不是 CPU 降频或电脑性能问题。
  - 临时诊断：给解码/写入路径加 `PURESHOT_DIAG_TRACE` 环境变量控制的逐项日志（定位后已删除），发现视频 PTS 6.5s 时音频 PTS 只有 4.5s——**音频时间戳逐渐落后视频约 2 秒**，`WriteSample(video)` 每帧阻塞约 1 秒。
  - 根因：解码循环每帧只读一个音频样本。该文件音频样本约 21ms，视频帧约 31.4ms，音频时间戳每帧落后约 11ms，随时间累积到约 2 秒；MP4 SinkWriter 的交错器要等另一条流（默认约 1 秒队列节流）才接受视频写入，于是越往后越慢、尾部卡死，音频交错也可能被推迟。旧串行管线同样每帧只读一个音频样本，只是此前文件音视频时长更接近、滞后不足 1 秒没有触发节流。
  - 修复（`crates/pureshot-recorder/src/trim.rs` 的 `decode_clip_work`）：新增 `video_clock_ms`／`audio_clock_ms`，每个循环把音频**连续读到追上当前视频时间戳**（或音频 EOS／越过出点）为止；视频 tick 不推进时钟，样本 PTS 推进。线程流水与 STA 串行两条路径共用该函数，同时生效。
  - 实测（release）：同一 8 秒片段 38.7s → **7.4s（1.08x 实时）**；完整 27 秒文件 **16.0s／17.7s（1.5–1.7x 实时）**，每 2 秒窗口 1.2–2.4x 且无下行趋势，容器时长 26979ms 与源一致；无进程内存暴涨。
  - 探针增强：`export_throughput_probe` 支持 `PURESHOT_DIAG_MS`（默认仍为 10 秒，按源时长截断），按每 2 秒输出区间打印实时倍率，并打印 finalize 耗时；无新增测试定义。
  - 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0；app **210 passed、5 ignored**，工作区 **337 passed、17 ignored，共 354 个测试定义**；release **2,970,112 字节**（较第 49 轮 +512），SHA-256 `C938BBC756AED61E5B990C92A87D99E25764C49AF731DAF34D713AD3A5BA93F0`，仍低于 3 MB。未 commit／push／tag／release。
  - 证据边界：速度与卡顿结论来自本机两个 4K 录屏文件的 release 探针；音频样本帧率、流偏移不同的其他文件（如麦克风 16k 单声道转 48k 立体声）仍需实测。自动测试用样例视频无音轨，未覆盖音频交错回归；本轮证据为真实文件探针日志。
  - 交付替换记录（用户选择「结束进程并替换」后执行）：替换前目标为第 49 轮 **2,969,600 字节**、SHA-256 `1D9284E52352C5B69AF20BD2E3B5C04D57CC3AD79C7FA65D44DE31F0B2E6D4B3`，被 PID 64044 占用；旧文件备份至 `.temp/text-label/pureshot-pre-round50-1D9284E5.exe` 并核对哈希一致。结束进程后首次覆盖因文件句柄未释放失败（目标未变），等待进程退出后重试成功；替换后目标与源文件同为 **2,970,112 字节**、SHA-256 `C938BBC756AED61E5B990C92A87D99E25764C49AF731DAF34D713AD3A5BA93F0`；未自动启动，未动目录内其他文件。
  - 用户实机复测（2026-12-23）：重新导出后回复「这次好了，没问题了」，确认导出速度与尾部卡顿问题均已解决；第 49–50 轮导出优化验收通过。

- [x] 第 51 轮：全仓代码审查与关键缺陷修复（2026-12-23 自动门禁完成）
  - 来源：用户执行 `/code-review max`（全工作树，462k tokens），共 15 条发现：7 条 important、2 条 pre-existing、6 条 nit。
  - 本轮修复：
    1. **剪辑导出忙循环卡死**（`trim.rs`，第 50 轮引入）：视频先于音频 EOS 时视频时钟冻结，音频循环不再读取，`audio_eos` 永远为 false，外层循环 100% CPU 空转且取消无效。音频循环条件改为「视频 EOS 时继续读到音频 EOS 或越过出点」；完整 27 秒文件导出复测 14.3s（1.88x 实时），无卡顿。
    2. **翻译目标语言白名单**（`config.rs`）：改为与 `pureshot_ocr::TARGET_LANGUAGES` 共用 17 项，修复 zh-TW/fr/de 等 12 种语言写盘后被静默丢弃；`merge_record_prefs_from` 同时合并磁盘 `translate_target_lang`，修复翻译窗口切换语言后被其他保存覆盖回旧值。
    3. **点击强化独立开关**（`record_ui/hud_state.rs`、`mod.rs`、`layout.rs`）：`push_click`、`snapshot` 波纹、`is_active`、HUD 浮窗活跃条件与工具栏按钮激活态全部按 `click_effect` 独立判断，不再依赖「键鼠提示」；原测试中「键鼠提示关闭时不记录波纹」的旧断言改为验证独立性。
    4. **剪贴板 DROPFILES 未初始化**（`record_result.rs`）：`GlobalAlloc` 加 `GMEM_ZEROINIT`，不再把未初始化堆内存作为拖放坐标交给其他进程。
    5. **打码区域合并**（`session/mod.rs`）：并集扩张后反复扫描到无重叠；新增「扩张覆盖更早矩形」回归用例。
    6. **GPU 读回格式校验**（`gpu.rs`）：仅接受 `B8G8R8A8/B8G8R8X8` 且 `RowPitch >= width*4`，否则回退 CPU，避免非 BGRA 纹理越界读取。
    7. **音频队列背压**（`playback.rs`）：音频线程失效（`AUDIO_DISABLED`）时 `push_audio` 直接清队返回，避免解码线程永久阻塞。
    8. **录屏热键状态显示**（`settings_ui/pages/shortcuts.rs`）：注册失败时显示「默认 (未绑定)」，不再把失败的默认值显示成已生效。
    9. **打码 word 归一化**（`pureshot-ocr/privacy.rs`）：`word_char_spans` 先对 word 文本做 `normalize_wide_char` 再匹配；新增全角数字词参与外接矩形的回归测试（修复「1380013 ８０００」后四位裸露）。
    10. **文档同步**（`docs/design/principles.md`、`docs/runtime/build-and-verify.md`、`logging.rs`）：`panic = "unwind"` 与 catch_unwind 兜底、约 +736 KB 展开表代价写入维护者文档，不再写 `panic="abort"`。
  - 暂缓项（记录原因，不在本轮改）：
    - 预览播放读到 EOS 即结束，结尾约 0.5s 音频/1–2 帧视频被截掉：需重设「播放结束」判定为队列播完，改动集中在播放状态机，留待预览体验专项。
    - GPU 纹理 `ManuallyDrop` 不 Release：第 45 轮实测 `from_raw` 后 Release 会破坏帧池并崩溃，属有意取舍；泄漏按解码器帧池有界，暂保持并保留注释。
    - `mp4.rs` 帧时长钳制 10–1000ms 导致静止段音画漂移（pre-existing）：需改录制时间戳策略（按 job.pts 或补帧），单独立项评估。
    - 快捷键提示卡在 1366×768@150% / 1920×1080@200% 超出屏幕被隐藏：需要面板按可用高度缩放/减行，属布局专项。
  - 验证：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`、`cargo test --workspace -- --list`、`cargo build --release` 全部退出 0；`cargo clippy -p pureshot-app-macos --target aarch64-apple-darwin --all-targets -- -D warnings` 退出 0；工作区 **342 passed、17 ignored，共 359 个测试定义**（+1 OCR 归一化回归）；release **2,970,112 字节**，SHA-256 `CF8295A72CAFFBCE1E25F167181F34D6571DC4D2767FBA99AA179FE28A9705A6`。未 commit／push／tag／Release。
  - 证据边界：忙循环修复以真实文件整段导出复测，未构造「音频轨更长」的确定性夹具；预览结尾截断、GPU 引用、静止段漂移三项仍存在，未修复前不得声称已解决。

### 5. 后续轮次记录模板

```markdown
- [ ] 第 N 轮：<本批目标>
  - 改动文件与模块：
  - 公共接口/配置/文档变化：
  - 并行子代理及各自边界：
  - 实际执行的验证命令与结果：
  - macOS CI／签名／真机证据（未执行必须写明）：
  - 问题、修复与剩余风险：
  - 下一批计划或外部阻塞项：
```

## 验证

- 第 0–3 轮仅完成设计，之后已进入实施。B1、B0、B2、B3、B2c、B2d、B2e、B2f 均已完成 Windows 自动门禁；B2/B2c 完成 old/new 文本探针逐字节比较，B2d/B2e 完成真实 engine 的布局与 tooltip old/new 逐行比较，B2f 完成完整 BGRA old/new 比较、独立审查修复及 7 组变异反证，B3/B2c/B2d/B2e/B2f 完成带 crate 身份的测试清单比较。各批真实状态以各轮次记录为准，不沿用早期“只设计、未改代码”的初始状态。
- 后续每个开发批次必须以实际命令输出、CI 日志或真机验收记录作为完成证据；未执行的验证必须显式标注，不得推测通过。
