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
| 20261224-dec27lee-7AS9STJC | 设置中心对照 CC Switch 重设计 | `crates/pureshot-app/src/settings_ui/`<br>`crates/pureshot-app/src/config.rs`<br>`crates/pureshot-app/src/ui_theme.rs`<br>`crates/pureshot-ui/src/`<br>`crates/pureshot-app/src/toast.rs` | 九轮验收修复完成，门禁全绿；字体根因已修复（Medium 实际落 600→可变轴真 500） | [文档](202612/20261224-dec27lee-7AS9STJC-设置中心对照CCSwitch重设计.md) | 「系统」改「通用」并支持跟随系统/浅色/深色；配置项改为分组卡片行 + 问号说明；自绘 52dp 顶部栏（分隔线常驻）与三个窗口按钮；侧边栏可收起、底部显示版本号；恢复默认移到关于页；修复 DWM 灰边（运行时剥离 caption 位是根因）；字号/控件对齐 CC Switch（13/600 标签、15/600 分组、18/600 页面）；修复问号点击误触自动保存与 RefCell 嵌套借用崩溃；禁用按钮与纯图标按钮统一悬浮气泡（胶囊留页边距、阴影收紧）；通知改为紧凑主题气泡（44/56dp，220–420dp 自适应）；打开目录/导出日志移入通用→数据；删除重复的打开目录行。 |
| 20261224-dec27lee-ETX5VA37 | macOS 功能对齐 Windows | `crates/pureshot-app-macos/`<br>`crates/pureshot-ui/src/`<br>`crates/pureshot-app/src/`<br>`.github/workflows/ci.yml`<br>`docs/platform/macos-facts.md` | 9 批开发 + 两轮审查修复（15 + 16 条）+ CI 复验全绿（run 51730016772：160 单测 0 失败、GUI 自检 PASS）；待真机验收 | [文档](202612/20261224-dec27lee-ETX5VA37-macOS功能对齐Windows.md) | 已完成：区域/窗口/吸附截图（SCK 优先）、全套标注+属性+橡皮擦、贴图、历史、长截图、OCR、翻译、录屏+结果窗口（预览/裁剪导出）、图片编辑+框选裁剪+条带裁切、更新检查、菜单、热键、五页设置、配置存储、主题。审查修复：裁剪结果回写、历史读配置、设置脏位判定、复制/保存失败提示、导入保留 Key、flipped 绘制、源文件保护、导出脱敏、胶囊可见、客户区对齐、颜色解析。遗留：设置内改主题需重开、长图/录屏清理策略、超大图裁剪内存、覆盖层无预览缓存。真机未验收。 |
| 20261221-dec27lee-CZ9MSLXF | 应用图标重设计文案 | `assets/`<br>`crates/pureshot-app/src/`<br>`.temp/logo-design/`<br>`docs/tasks/` | 图标文件已随 v0.5.6 提交；大预览缓存与 GUI／托盘待验收 | [文档](202612/20261221-dec27lee-CZ9MSLXF-应用图标重设计文案.md) | 已换用户指定蓝图 PNG/SVG/ICO，更新两处旧橙色测试。图标文件（svg/png/ico 与断言）已提交到临时分支，Windows CI 依赖不再缺失；右侧大预览仍旧，暂排查大图标／缩略图及预览缓存。源文件无 alpha，透明边缘为重建蒙版；GUI／托盘待验收。 |
| 20261218-dec27lee-PFAVLFPM | 飞书对齐与架构优化方案 | `docs/`<br>`crates/`<br>`CLAUDE.md` | 第 51 轮审查修复完成（导出卡死、翻译语言、点击强化等） | [文档](202612/20261218-dec27lee-PFAVLFPM-飞书对齐与架构优化方案.md) | 第 51 轮：`/code-review max` 15 条发现，修复剪辑导出音频 EOS 忙循环卡死、翻译语言白名单与磁盘合并、点击强化独立开关、DROPFILES 清零、打码合并/归一化、GPU 格式校验、音频背压、热键未绑定显示与 panic 文档同步；暂缓预览结尾截断、GPU 引用、静止段音画漂移、提示卡超高。359 个测试定义，release 2,970,112 字节。 |
| 20261223-dec27lee-MACOSMVP | macOS 壳层 MVP | `crates/pureshot-app-macos/`<br>`docs/`<br>`.github/workflows/ci.yml` | macOS 与 Windows CI 均真实通过；待真机交互验收 | [文档](202612/20261223-dec27lee-MACOSMVP-macOS壳层MVP.md) | 首个 macOS 垂直切片：菜单栏常驻、主屏单帧抓屏、区域选区、复制/保存 PNG、TCC 权限引导、.app 打包与 `macos-app` CI。Actions run 51273203749：macOS app 与纯 crate success，`--self-test` PASS（PNG 编码、剪贴板往返），artifact 已上传；run 51276299873（v0.5.6 图标提交后）：macOS app 与 windows-build 均 success。真机菜单/覆盖窗/TCC 仍未验证。 |
| 20261223-dec27lee-TQ5878QU | 文档体系与双平台开发规范整理 | `README.md`<br>`docs/`<br>`CLAUDE.md`<br>`AGENTS.md`<br>`.agents/skills/` | 已完成文档整理、关于页重设计、通知统一、标签底色与调色板常用色 | [文档](202612/20261223-dec27lee-TQ5878QU-文档体系与双平台开发规范整理.md) | 新增 `docs/design/cross-platform.md`（crate 归属、平台分支规则、任务设计必答的双平台问题、能力对照、验证矩阵）；README 增加平台支持表；docs/reference 整目录改为本地保留并移出索引；CI 新增 repo-boundary Job 硬拦截 tasks/reference 入库；同步 CLAUDE/AGENTS、build-and-verify、macos-facts、handoff、coding skill 的过期状态；版本改为 1.0.0，CHANGELOG 重写为首发能力清单。 |
| 20261218-dec27lee-D7MSAHQ7 | 品牌独立迁移 | `Cargo.toml`<br>`crates/`<br>`docs/`<br>`CLAUDE.md` | 已完成 | [文档](202612/20261218-dec27lee-D7MSAHQ7-品牌独立迁移.md) | 脱离 RustPin 上游：更名 PureShot、仓库独立、历史清零、crate 改名 pureshot-*、移除 CNB 更新源、按 lingcub 方案搭建 docs 与任务台账。三件套门禁全绿。 |
