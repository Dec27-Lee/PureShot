# 20261218-dec27lee-PFAVLFPM 飞书对齐与架构优化方案

- **任务 ID**：20261218-dec27lee-PFAVLFPM
- **任务名**：飞书对齐与架构优化方案
- **创建人**：Dec27-Lee
- **创建时间**：2026-12-18 23:59:00
- **最后更新人**：Dec27-Lee
- **更新时间**：2026-12-21 09:18:31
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
