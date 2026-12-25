# 文档索引

`docs/` 放**需要展开写**的东西。入口文件（`README.md` / `CLAUDE.md` / `AGENTS.md` / `CHANGELOG.md`）
只放读者必须知道的公共约束，具体内容进这里。`CLAUDE.md` 与 `AGENTS.md` 是同一份维护者上下文，必须同步修改。

根目录只有本文件；其余文档一律归到下面五个分组里，每组有自己的 `README.md` 说明边界与阅读顺序。

| 分组 | 回答什么问题 | 什么时候读 |
| --- | --- | --- |
| [`design/`](design/README.md) | 系统**应该**长什么样，以及哪些只是目标设计 | 写代码前、改模块边界前 |
| [`runtime/`](runtime/README.md) | 它**怎么跑起来**、怎么构建验证，以及各平台证据处于什么状态 | 改构建、启动、OCR、录屏、更新器 |
| [`platform/`](platform/README.md) | 外部平台**实际**是什么样，以及哪些事实尚待 spike/CI/真机验证 | 改任何 Win32 / macOS / 媒体 / 网络调用前 |
| `reference/`（仅本地，不提交） | 别人怎么做的、怎么交接（竞品调研与交接提示词） | 选型、开新窗口接手 |
| [`tasks/`](tasks/README.md) | 某件事**做过什么、验收了什么** | 接到任何任务的第一件事（仅 `README.md` 提交，其余仅本地保留） |

## 1. 按任务选择入口

| 当前任务 | 必须读取 | 发生变化时必须更新 |
| --- | --- | --- |
| 任意新增、修复、排查、设计、实现、测试或续接任务 | [`tasks/README.md`](tasks/README.md)、`tasks/INDEX.md` 和命中的任务文档 | 任务索引、范围、状态、验收标准、文档元数据 |
| 改模块边界、新增标注工具、改渲染管线 | [`design/architecture.md`](design/architecture.md)、[`design/principles.md`](design/principles.md) | 设计正文（边界改动要先在这里说理由，并区分当前实现与目标设计） |
| 实现跨平台功能、设计任何任务方案、评审是否会让 macOS 构建变红 | [`design/cross-platform.md`](design/cross-platform.md)、[`design/architecture.md`](design/architecture.md) | 双平台检查清单、crate 归属与能力对照表；技术设计必须回答的双平台问题 |
| 改构建、门禁、发布产物 | [`runtime/build-and-verify.md`](runtime/build-and-verify.md) | 构建说明、平台/证据/状态表与 CI；macOS 证据状态按实际运行结果更新 |
| 改启动路径、空闲回收、OCR、录屏、更新器 | [`runtime/runtime-behaviors.md`](runtime/runtime-behaviors.md) | 运行行为文档与任务文档；尚未实施的平台行为不得写成当前事实 |
| 改 Windows DPI/多屏、吸附、热键、剪贴板、Media Foundation、Windows OCR | [`platform/win32-facts.md`](platform/win32-facts.md) | 平台实测事实与任务文档 |
| 改 macOS 抓屏、AppKit、Core Text、热键、剪贴板、TCC 或打包 | [`platform/macos-facts.md`](platform/macos-facts.md)、[`design/architecture.md`](design/architecture.md) 的目标契约、[`runtime/macos-mvp-test.md`](runtime/macos-mvp-test.md) | 用实际 spike/CI/真机证据更新对应事实和任务文档；不得直接把模板项改成通过 |
| 改配置项 | `crates/pureshot-app/src/config.rs`（当前 Windows 实现）、[`design/architecture.md`](design/architecture.md) | 配置字段与任务文档；阶段 1 迁移后同步新归属，不提前改写路径 |
| 发版本、写 CHANGELOG | [`../CLAUDE.md`](../CLAUDE.md) 的版本与发版流程节 | `CHANGELOG.md` 与 `Cargo.toml` |
| 同类项目选型、参考台账 | 本地 `docs/reference/comparable-projects.md`（不提交） | 参考结论与任务文档 |
| 交接给新开发窗口 | 本地 `docs/reference/handoff-prompt.md`（不提交） | 交接提示词 |

不知道应该读取哪份资料时，先看本表，**不要全文扫描 `docs/`**。

## 2. 各份文档写什么

| 文档 | 读者 | 内容 |
| --- | --- | --- |
| [`design/principles.md`](design/principles.md) | 维护者 | 五条原则与违反后果，含共享层纯逻辑、target-specific 依赖及证据限制 |
| [`design/architecture.md`](design/architecture.md) | 维护者 | 当前 Windows 分层、渲染管线、标注模型，以及明确标注的目标双平台 crate 图、七类契约、macOS 能力边界与验证状态 |
| [`design/cross-platform.md`](design/cross-platform.md) | 维护者 | 双平台代码归属、平台分支规则、任务设计必答清单、能力对照与验证矩阵 |
| [`runtime/build-and-verify.md`](runtime/build-and-verify.md) | 维护者 | Windows 当前构建环境、三件套门禁、release 产物与体积预算；macOS CI 实际运行结果及平台/证据/状态表 |
| [`runtime/macos-mvp-test.md`](runtime/macos-mvp-test.md) | 维护者／Mac 测试者 | macOS 实验版的构建、打包、权限授权与真机验收步骤（功能对齐 Windows）；构建、单测与打包已在 CI 验证，真机权限与交互未验证，不代表已稳定支持 macOS |
| [`runtime/runtime-behaviors.md`](runtime/runtime-behaviors.md) | 维护者 | 当前 Windows 启动流程、空闲回收、OCR 引擎、录屏、长截图、更新器；目标变化需另行标注 |
| [`platform/win32-facts.md`](platform/win32-facts.md) | 维护者 | Win32 实测事实：DPI/多屏、吸附、热键、剪贴板、Media Foundation、Windows OCR |
| [`platform/macos-facts.md`](platform/macos-facts.md) | 维护者 | macOS 已登记 CI 证据与其余待验证项，不包含预设的实测结论 |
| `reference/` | 维护者（仅本地） | 同类工具参考台账、交接提示词；整个目录不提交 |
| [`tasks/README.md`](tasks/README.md) | 维护者 | 任务台账规则：检索顺序、三段结构、编号、命名、头部模板、索引维护 |
| `tasks/INDEX.md` | 维护者 | 任务清单，一行一个任务，看总览用（仅本地保留） |

## 3. 写新内容前

1. **先判断它属于哪个分组**（看上面第一张表）。能被现有文档吸收的，不新开文件。
2. 文件名用**语义**命名，小写连字符，不加数字编号；阅读顺序由各组的 `README.md` 给出，不靠文件名前缀。
3. 在所属分组的 `README.md` 表里加一行（写清「什么时候读 / 内容边界」）；影响任务类型的，同时补第 1 节路由表。
4. 过程记录不写进这些文档，写进 [`tasks/`](tasks/README.md)。
5. 新开分组目录时要同时写它的 `README.md`：这份目录回答什么问题、按什么顺序读、什么不该放进来。
6. **当前实现与目标设计必须分开标注**。尚未存在的 crate、尚未运行的 CI、签名、公证和真机验收不得写成当前事实或通过结论；实际证据仍写本地任务文档。
