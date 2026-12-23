# 任务索引

> 默认仅本地保留；仅当前 `temp/pureshot-dev-20261221` 交接分支经负责人明确授权跟踪本文件，维护规则见 [`README.md`](README.md)。

- **文档角色**：研发任务台账、AI 的当前知识
- **读取时机**：开始任何新增、修复、排查、设计、实现、测试或续接任务时，在读代码之前
- **更新条件**：新增任务、复用已有任务、任务状态／范围变化，或任务文档新增、移动、重命名时
- **事实来源**：用户确认的任务范围、当前任务文档、代码与自测、Git 历史、`CHANGELOG.md`

> 维护规则、任务 ID 分配、目录命名和文档头部模板见 [`README.md`](README.md)。
> 定位**某个**历史任务优先按任务 ID、任务名或关键词检索 `YYYYMM/` 下的文档与小节；
> 需要看**完整清单**或状态总览时才用本表。命中已有任务时续接原任务 ID，不重复创建。

## 1. 当前任务清单

> 排序：按任务 ID 的创建日期倒序（最近任务在前）；同日保留录入顺序。
> 新增、补录与续接规则见 [任务文档维护](README.md#4-索引维护)。
> 状态只写任务自身的研发阶段，不写 Git 提交／推送状态。

| 任务 ID | 任务 | 涉及模块 | 当前状态 | 相关文档 | 任务概述 |
| --- | --- | --- | --- | --- | --- |
| 20261221-dec27lee-CZ9MSLXF | 应用图标重设计文案 | `assets/`<br>`crates/pureshot-app/src/`<br>`.temp/logo-design/`<br>`docs/tasks/` | 图标文件已随 v0.5.6 提交；大预览缓存与 GUI／托盘待验收 | [文档](202612/20261221-dec27lee-CZ9MSLXF-应用图标重设计文案.md) | 已换用户指定蓝图 PNG/SVG/ICO，更新两处旧橙色测试。图标文件（svg/png/ico 与断言）已提交到临时分支，Windows CI 依赖不再缺失；右侧大预览仍旧，暂排查大图标／缩略图及预览缓存。源文件无 alpha，透明边缘为重建蒙版；GUI／托盘待验收。 |
| 20261218-dec27lee-PFAVLFPM | 飞书对齐与架构优化方案 | `docs/`<br>`crates/`<br>`CLAUDE.md` | 第 51 轮审查修复完成（导出卡死、翻译语言、点击强化等） | [文档](202612/20261218-dec27lee-PFAVLFPM-飞书对齐与架构优化方案.md) | 第 51 轮：`/code-review max` 15 条发现，修复剪辑导出音频 EOS 忙循环卡死、翻译语言白名单与磁盘合并、点击强化独立开关、DROPFILES 清零、打码合并/归一化、GPU 格式校验、音频背压、热键未绑定显示与 panic 文档同步；暂缓预览结尾截断、GPU 引用、静止段音画漂移、提示卡超高。359 个测试定义，release 2,970,112 字节。 |
| 20261223-dec27lee-MACOSMVP | macOS 壳层 MVP | `crates/pureshot-app-macos/`<br>`docs/`<br>`.github/workflows/ci.yml` | macOS CI 真实运行通过（编译/自检/打包）；Windows CI 因图标任务未提交失败 | [文档](202612/20261223-dec27lee-MACOSMVP-macOS壳层MVP.md) | 首个 macOS 垂直切片：菜单栏常驻、主屏单帧抓屏、区域选区、复制/保存 PNG、TCC 权限引导、.app 打包与 `macos-app` CI。Actions run 51273203749：macOS app 与纯 crate 均 success，`--self-test` PASS（PNG 编码、剪贴板往返），artifact 已上传；windows-build 失败于 `titlebar_renders_pureshot_blue_app_icon`（依赖 CZ9MSLXF 未提交的 icon.svg）。真机交互仍未验证。 |
| 20261218-dec27lee-D7MSAHQ7 | 品牌独立迁移 | `Cargo.toml`<br>`crates/`<br>`docs/`<br>`CLAUDE.md` | 已完成 | [文档](202612/20261218-dec27lee-D7MSAHQ7-品牌独立迁移.md) | 脱离 RustPin 上游：更名 PureShot、仓库独立、历史清零、crate 改名 pureshot-*、移除 CNB 更新源、按 lingcub 方案搭建 docs 与任务台账。三件套门禁全绿。 |
