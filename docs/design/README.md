# 设计正文（design）

这里回答**系统应该长什么样**：不可违反的原则、模块分层、渲染管线、标注模型及平台契约。
写代码之前读，改模块边界之前必读；换实现方式时先改这里，再改代码。
当前 Windows 实现与目标双平台架构必须明确分节或标注，目标设计不得写成已经存在、已经冻结或已经通过验证。

## 按顺序读

| 顺序 | 文档 | 读完应该能回答 |
| --- | --- | --- |
| 1 | [principles.md](principles.md) | 这个项目的五条不可违反原则是什么？当前 Windows 形态、目标双平台边界及证据要求分别是什么？违反哪条会导致什么？ |
| 2 | [architecture.md](architecture.md) | 当前 Windows crate 怎么分层？目标共享层与双壳架构、七类契约、macOS 能力边界和验证状态分别是什么？新增标注工具要改哪些点？ |
| 3 | [cross-platform.md](cross-platform.md) | 代码该放哪个 crate？哪些地方允许出现平台分支？设计一个任务时必须回答哪些双平台问题？两侧能力与验证做到什么程度？ |

## 什么该写进来

- 改变了「系统边界」的决定：新增一层、合并两层、换职责划分。
- 新增的不可违反约束（原则、禁止事项），并写清违反后果。
- 渲染管线、标注模型、会话模型的语义变化。
- 目标 crate 图、共享层禁区、坐标/事件/文本/渲染/抓屏/配置/平台服务契约及垂直切片边界。
- 双平台代码归属、任务设计的双平台检查清单、平台能力对照与验证矩阵（在 `cross-platform.md` 内维护）。
- 尚未实施的目标设计，但必须显著标注「目标／计划／待验证」，并区分当前代码事实。

## 什么不该写进来

- Win32 实测行为 → [`../platform/win32-facts.md`](../platform/win32-facts.md)。
- macOS 待验证项及 spike/CI/真机证据状态 → [`../platform/macos-facts.md`](../platform/macos-facts.md)。
- 构建命令与门禁 → [`../runtime/build-and-verify.md`](../runtime/build-and-verify.md)。
- 某次任务怎么做、接口冻结记录、验收了什么 → [`../tasks/`](../tasks/README.md)。
- 一次性的调研与选型依据 → `docs/reference/comparable-projects.md`（仅本地保留，不提交）。
