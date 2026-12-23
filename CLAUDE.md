# CLAUDE.md — 给 AI 的上下文

本仓库是 PureShot：当前为纯净、轻量的 Windows 截图工具（Rust + Win32 原生，单文件便携版）。阶段 1 B1/B0/B2/B2c/B2d/B2e/B2f/B2g 及 B3 依赖清理已完成并通过 Windows 自动门禁，文本、布局、马赛克像素与 canvas 几何均有 old/new 差分证据，B2f 完成独立审查修复及 7 组变异反证、B2g 完成 11 组变异反证；图片编辑器完整合成帧缓存修复另完成独立复审及 6 组变异反证，当前共 180 个测试定义，Blur 滑动窗口保真优化另完成 755 组旧/新完整像素差分及 11 组变异反证，最终独立复审未发现阻塞性生产缺陷；后续本地性能调查不新增重写，真实交互性能仍待验证。B2g 后停止零散抽取，后续接口按垂直切片冻结；草稿导出会先完成当前草稿，截图会先按选区裁剪再合成；纯共享 crate 的 macOS CI Job 已配置但尚未实际运行；不代表真实 macOS 编译、链接、测试、签名、公证或真机验收已经通过。

## 双文件同步（必须遵守）

本仓库同时维护 [`CLAUDE.md`](CLAUDE.md) 与 [`AGENTS.md`](AGENTS.md)，两者是**同一份维护者上下文**：
任何对规则、分工、硬约束、版本流程的修改，必须**同时更新两个文件**并保持内容一致；
只改一份视为未完成。不确定时以 `CLAUDE.md` 为基准，逐条同步到 `AGENTS.md`。

## 文档分工（先看这里再动手）

| 文件 | 读者 | 写什么 |
| --- | --- | --- |
| `README.md` | 使用者 | 这个项目解决什么问题、怎么开始用 |
| `CLAUDE.md` / `AGENTS.md`（本文件） | 维护者（AI） | 技术概览、开发规范、维护约束、文档分工 |
| `CHANGELOG.md` | 使用者 | 版本变化 |
| `docs/README.md` | 维护者 | 按任务选择入口的路由表 + 各份文档分别写什么 |
| `docs/design/` | 维护者 | 当前 Windows 与目标双平台的原则、架构、标注模型、渲染及契约 |
| `docs/runtime/` | 维护者 | Windows 当前构建验证与运行行为，以及明确标注的 macOS 阶段计划和证据状态 |
| `docs/platform/` | 维护者 | Win32 事实，以及 macOS 待验证模板；spike/CI/真机证据分开 |
| `docs/reference/` | 维护者 | 同类项目参考台账、交接提示词 |
| `docs/tasks/` | 维护者 | 任务台账，过程记录 |

**写新内容前先判断它属于哪一格**，不要往本文件继续堆——它只放「维护者必须知道的公共约束」。
具体设计进 `docs/`，过程记录进 `docs/tasks/`。当前实现与目标设计必须分开标注，不得把计划写成当前事实。

## 起手必读（按序）

1. `docs/design/principles.md` — 不可违反的五条，含共享层与证据边界
2. `docs/design/architecture.md` — 当前 Windows 分层、目标双平台 crate 图、渲染管线、七类契约与标注模型
3. `docs/runtime/build-and-verify.md` — Windows 当前门禁，以及 macOS 阶段 2 实施状态和平台/证据/状态表
4. `docs/platform/win32-facts.md` — 当前 Win32 事实
5. 改 macOS 相关调用前，再读 `docs/platform/macos-facts.md` — 待验证项及 spike/CI/真实 Mac 证据状态；模板不是实测结论

## 任务台账（接到任务的第一件事）

任务先有文档再动手，不是做完再补。接到任何新增、修复、排查、设计、实现、测试或续接任务后，
**在写第一行代码前**：先按 [`docs/README.md`](docs/README.md) 的路由表找到该读的文档，
再用 `docs/tasks/INDEX.md` 判断有没有相关任务——命中就续接原任务（不新建 ID），
没命中就新建任务文档、写下需求与技术设计再开工。

文档结构（需求描述 / 技术设计 / 实施计划）、实施计划按轮追加的规则、命名与索引维护，
全部只在 [`docs/tasks/README.md`](docs/tasks/README.md)，本文件不重复抄写。

**任务台账的提交边界**：默认 `docs/tasks/` 下只有 `README.md` 进入版本库；
`INDEX.md` 与 `YYYYMM/` 下的任务文档仅本地保留（`.gitignore` 已忽略），**不得提交**。
**临时交接例外**：负责人已明确授权，仅在 `temp/pureshot-dev-20261221` 分支额外跟踪
`INDEX.md` 及其当前链接的两份顶层 Markdown 任务文档，便于换电脑续接；日志、探针和实验目录仍不提交。
该例外不适用于 `main`／`dev`，合并前必须重新确认是否保留。

文档是**上下文的落点**：会话里只记任务 ID 和索引行，设计与决策都进文档；换会话或上下文被压缩后
靠读文档恢复，不靠回忆。临时进度记在 todo 板，设计与证据必须进文档——板子会丢，文档不会。

## 硬规则

- **当前 Windows 依赖方向**：`pureshot-core` ← `pureshot-ui` ← `pureshot-app`；`pureshot-core` ← `pureshot-platform`/`pureshot-capture`/`pureshot-ocr`/`pureshot-stitch`/`pureshot-recorder` ← `pureshot-app`；`core` 禁止引入 Win32 依赖，`ui` 共享层不得泄漏平台副作用。
- **目标双平台边界（分阶段实施）**：`pureshot-ui` 已建立并完成 B1/B0/B2/B2c/B2d/B2e/B2f/B2g 的 Windows 自动门禁，阶段 1 零散抽取已结束，后续共享模块必须根据真实壳层或配置契约重新冻结垂直切片；`pureshot-app-macos` 已建 MVP 壳层（菜单栏截图，仅完成类型检查，未在真实 macOS 构建或真机验证），阶段 3 其余能力待实施。目标共享层不直接调用 Win32、不持有 `HWND`、不访问注册表，平台副作用只留在 facade 或壳层；`core`/`stitch` 保持纯逻辑。每批公共类型、签名、依赖边和文件边界必须先由主会话冻结，目标图不代替接口基线。
- **系统 API 优先**：当前 Windows 抓屏用 DXGI/GDI、渲染用 Direct2D/DirectWrite、编码用 Media Foundation、OCR 用 Windows.Media.Ocr、网络用 WinHttp；目标 macOS 同样优先系统框架。macOS 依赖必须使用 target-specific dependencies，Windows 产物不链接 AppKit、ScreenCaptureKit、Core Text。不引入 Skia/egui/Tauri 或通用跨平台 GUI 框架及重型依赖（`serde`、`reqwest`、`tokio`、`clap` 等），不复制 app，不强行统一 WndProc/NSWindow。
- **启动路径零初始化**：当前 Windows 的 `main` / `run_app` 及目标双壳都不得在启动路径做网络、OCR、字体枚举或大文件 IO；重资源一律懒加载并在空闲时回收。目标 macOS 启动行为尚需实际验证。
- **体积预算**：当前 Windows release 产物目标 2 MB 级，超过 3 MB 需先评估；架构改动必须记录 exe 体积与启动路径变化，新增依赖必须说明系统 API 为何不能替代及体积影响。macOS `.app` 的统计口径和正式阈值待阶段 2 确定，不直接采用调研数字。
- 渲染改动必须保持增量脏区与全量渲染像素一致（`incremental_render_matches_full_render_pixel_for_pixel`）；该相对一致性测试不替代 D2D、真实呈现层或 macOS 真机验收。
- **配置字段**：当前集中在 `crates/pureshot-app/src/config.rs`。目标是纯配置模型/TOML 与注册表、文件 IO、自启动分离，Windows `%APPDATA%` 与 macOS Application Support 由平台 store 处理并保留旧配置迁移；阶段 1 实际迁移后同步文档，不提前改写路径。
- **提交前验证**：Windows 改动必须通过 `cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`。macOS 改动还需在可用 runner 或远程 Mac 实际执行 fmt、clippy、test 和 release 构建；纯共享 crate 的 CI Job 已配置但尚未运行，未执行必须如实标记。签名、公证、CI 与真机验收分别记录。
- **Git 边界**：未经负责人允许不提交代码。自主连续开发不等于自动 commit、push、向上游提 PR 或发布外部产物，这些操作均需另行明确授权。

## 并行开发与集成边界

1. 主会话启动子代理前，必须先冻结公共接口，并分配不重叠的文件/模块边界；子代理不得同时修改同一文件，不得擅自改变公共类型、依赖方向、配置 schema 或平台契约，冲突时改为串行。
2. 主会话负责审查、集成、解决冲突并运行完整门禁；子代理须返回改动文件、接口变化、实际测试命令与结果及剩余风险，不能只报“完成”。
3. 每批检查点、真实证据和阻塞项写本地任务文档，索引由主会话维护。真实 Mac、凭据、Actions 权限或产品决策缺失时标记阻塞，不得伪造通过。

## 平台契约（有证据，别照文档猜）

当前 DPI/多屏坐标、窗口与元素吸附、全局热键、剪贴板、Media Foundation、Windows OCR 的行为以 [`docs/platform/win32-facts.md`](docs/platform/win32-facts.md) 为准。
目标 macOS 行为使用 [`docs/platform/macos-facts.md`](docs/platform/macos-facts.md)，当前仅为待验证模板，必须区分「待 spike／待 CI／待真实 Mac」；Apple 文档和调研不得包装成本机实测。
改系统调用前读对应平台文档，发现新事实写回对应文件，不写进本文件；过程证据写本地任务文档。

## 版本与变更日志

`CHANGELOG.md` 是产品版本日志。提交变更前必须查看暂存区 diff，并为本次提交追加一个小版本记录；
条目与本次变更同批提交，提交前一次写定，不得写「待提交」，不得提交后补写或为补写另建提交。

- 每次提交合并成一个小版本，本地未提交修改不产生版本记录；同一变更随后进入主分支时不再改写、不重复新增，
  只有主分支带来独立的新功能或修复才新增条目。
- 仓库还没有提交时，第一次提交产出唯一一条初始版本，不保留从未发布过的中间版本号。
- 版本标题只能写纯版本号（`## 0.5.1`），不得写日期、预发、正式、分支或 SHA；
  `CHANGELOG.md` 最新版本、根 `Cargo.toml` 的 `[workspace.package].version`、本次发版的 tag 三处同号。
- 版本号小步走：修一处上 `0.1.x`，不因为改得多就跳版。
- 按暂存区 diff 逐项覆盖本次每个独立、可感知的变化，不得只把提交标题改写成一条。
- 条目写用户视角：能完成什么操作、看见什么结果、避开什么问题；不写类名、函数、协议、测试、构建细节。
- 多个独立变化拆成多条，同一功能不重复描述；标签只有［新增］［优化］［修复］，按此顺序排。
- 不写发布日期、验证结论、部署说明、风险、维护规则或实现过程——验证结论写 `docs/tasks/`，规则只维护在本文件。
- 用户 `README.md`/`CHANGELOG.md` 只写真正可用、可验证的功能；不得把 macOS 计划、共享层抽取、CI/签名/公证或待真机状态包装成稳定支持。没有真实 Mac 验收时，最多标为「实验版／待真机验收」。

## 发版流程

以下是**当前 Windows 发版流程**。macOS `.app` 的打包、签名、公证与发布流程待相应阶段实际实现并验证后另行同步，不属于当前已完成能力。

版本号随提交递增并写入 `CHANGELOG.md`；需要对外发布时：

1. 确认 `Cargo.toml` 版本与 `CHANGELOG.md` 最新条目同号，工作区干净。
2. 创建与版本同号的附注标签：`git tag -a vX.Y.Z -m "PureShot vX.Y.Z: <摘要>"`。
3. 推送标签：`git push origin vX.Y.Z`，由 `.github/workflows/ci.yml` 构建并发布当前 Windows 的 `pureshot.exe` 与 `pureshot.exe.sha256`。

## 验证

- 纯逻辑（几何、配置、拼接、编码器）用单元测试；渲染层用像素级增量/全量一致性测试
  （`incremental_render_matches_full_render_pixel_for_pixel`），但该测试不单独证明 D2D、真实呈现层或 macOS 呈现正确。
- **变异反证只对纯函数与纯内存路径做**。有真实副作用的操作（注册全局热键、写剪贴板、创建窗口、
  改注册表自启动）只做可重复的本地验证与预演输出，不在测试里动生产状态；macOS 的 spike、CI 和真实 Mac 证据分别记录，不互相替代。
- 当前 Windows 改完跑 `cargo fmt --all -- --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`。
  纯共享 crate 的 macOS CI Job 已配置但尚未运行；真实 macOS 的 fmt、clippy、test、release 与后续 `.app` 打包，只有实际执行后才能记录通过。
- 验证结论写进 `docs/tasks/` 的任务文档，不写进 `CHANGELOG.md`。
