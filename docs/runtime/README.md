# 运行与构建（runtime）

这里回答**它怎么跑起来**：构建环境、门禁、启动路径、空闲回收、OCR、录屏、长截图与更新器。
源码结构问题看 [`../design/architecture.md`](../design/architecture.md)。
当前正文以 Windows 实现为主；双平台目标、阶段计划和证据状态必须明确标注，不得把计划写成已通过。

## 按顺序读

| 顺序 | 文档 | 读完应该能回答 |
| --- | --- | --- |
| 1 | [build-and-verify.md](build-and-verify.md) | 当前 Windows 怎么构建、提交前要过哪些门禁？macOS 阶段 2 计划、CI 产物、签名/公证与真机证据分别处于什么状态？ |
| 2 | [runtime-behaviors.md](runtime-behaviors.md) | 当前 Windows 启动做了什么？空闲回收怎么触发？OCR/录屏/长截图/更新器怎么跑？哪些目标变化尚未实施？ |

## 什么该写进来

- 构建环境、工具链、CI 与发布产物的变化。
- 启动流程、懒加载与回收策略、后台线程与定时器的行为变化。
- OCR 引擎、录屏编码、长截图、更新器的运行机制变化。
- 双平台门禁及「当前实现／阶段计划／待验证」状态表；macOS CI 必须按实际阶段标注。

## 什么不该写进来

- Win32 平台 API 的实测行为 → [`../platform/win32-facts.md`](../platform/win32-facts.md)。
- macOS 待验证行为及 spike/CI/真机证据 → [`../platform/macos-facts.md`](../platform/macos-facts.md)。
- 模块分层与标注模型 → [`../design/architecture.md`](../design/architecture.md)。
- 某次任务的过程、真实命令输出与验收证据 → [`../tasks/`](../tasks/README.md)。
