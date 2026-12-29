# 运行行为

## 1. 启动路径

`main()`（`crates/pureshot-app/src/main.rs`）只做：

1. 初始化日志（release 仅记录 WARN/ERROR 到 `<数据目录>\error.log`）
2. `enable_per_monitor_v2()` 开启 DPI 感知
3. 获取单实例锁（`Local\PureShot.SingleInstance`）
4. 清理残留的更新临时文件
5. `run_app()`：注册隐藏控制窗口 → 读配置 → 注册热键 → 创建托盘 → 进入消息循环

**不得在此路径新增**网络请求、OCR 初始化、字体枚举或大文件 IO。

## 2. 截图流程

`F1`/托盘触发 → `capture_desktop()`（DXGI，失败回退 GDI）→ 每块显示器创建 `ActiveOverlay` 蒙层窗口
→ `CaptureSession` 负责选区、吸附、标注画布与工具栏 → 完成后由 `CaptureOutcome` 分派复制/保存/贴图/翻译等出口。

渲染走 `render_monitor_incremental` 的 11 图层增量脏区，鼠标移动与拖拽只重绘受影响区域。

蒙层交互补充：

- 延迟截图秒数由设置页「延迟截图秒数」配置（`delay_capture_seconds`，设置页可选 3/5/10/15/30 秒，配置值解析时 clamp 1–30，默认 5），快捷键页延迟截图文案随配置显示。
- 标注不透明度：`[` / `]` 每次 ±10 个百分点，作用于草稿、选中项或最近绘制项；颜色型标注 alpha 限制 10%–100%，聚光灯/水印 opacity 限制 5%–100%；马赛克与背景还原不支持。
- 打码滤镜 6 项：马赛克、高斯模糊、灰度、反色、浮雕、亮度（`MosaicEffect::ALL`）；配置键 `mosaic_effect` 兼容旧值并新增 `grayscale/invert/emboss/brightness`。
- 橡皮擦样式条新增「还原背景」开关（每次截图默认关闭，不持久化）：开启后橡皮擦按当前矩形/笔刷模式（`eraser_mode`/`eraser_size`）把原始底图对应区域像素画回（`Annotation::Restore`），覆盖此前标注；画布含 `Restore` 时绕过 D2D 缓存走软件合成。图片编辑器旋转/翻转/扩展时同步变换 `Restore` 的矩形与笔刷点。
- Esc 二次确认（`confirm_exit_shortcut`，默认开）：有选区或已有标注且处于空闲态时，首次 Esc 在蒙层顶部提示「再按一次 Esc 退出」（2 秒内有效，按其他键重置），2 秒内再按 Esc 才取消退出；开关关闭或无选区无标注保持一次退出。弹层、文本输入、折线、预设命名/面板等子状态的 Esc 行为保持原样。
- 选区命名预设（`selection_presets`，最多 12 条、名称 ≤20 字符）：选区左上角尺寸胶囊右侧「预设」胶囊或 `F6` 打开面板，可保存当前选区为命名预设（输入名称，同名覆盖）、点击应用、删除；应用时与当前虚拟桌面求交裁剪，完全在屏外或过小则提示不可用。保存/删除通过 `load_from` 后只替换预设再 `save_to` 写盘；主程序 `save_merging_record_prefs` 合并磁盘上的 `selection_presets`，避免内存旧值覆盖。
- 重新捕获底图：`F5` 隐藏全部蒙层约 120ms 后重新抓取虚拟桌面，替换底图并保留当前选区与标注，完成后提示并强制全量重绘；贴图蒙层不响应，失败保留原底图并提示。
- 智能选区像素吸附兜底（`smart_pixel_snap`，默认关）：开启后在后台线程对初始快照调用 `pureshot_ui::visual_regions::detect_frame_regions`（全局坐标、≤256 个），结果回主线程作为吸附兜底候选；默认层级优先最小 UIA 元素，其次最小包含光标点的像素区域，再退回整窗边界；滚轮层级切换合并去重，Tab 仅窗口模式忽略像素区域。

## 3. 空闲回收（`memory.rs` + `main.rs`）

- `TIMER_IDLE_MAINTENANCE` 每 60 秒巡检一次；仅在完全没有活跃浮窗与贴图时执行回收。
- 释放线程级 Direct2D / DirectWrite 渲染目标与字宽缓存（下次打开 UI 自动重建）。
- 关闭超时闲置的本地 OCR（MMMojo）子进程：TTL 180 秒。
- `trim_working_set()` 紧缩进程默认堆并修剪工作集，使托盘常驻内存回落。

## 4. OCR 与翻译（`pureshot-ocr`）

引擎在设置中心选择，按需创建：

| 引擎 | 说明 |
| --- | --- |
| Windows 原生 | Windows.Media.Ocr，无模型、随系统语言包 |
| 本地 MMojo | 独立子进程会话，空闲 180 秒回收 |
| PP-OCR | 外部组件直连 |
| AI 视觉 | 多协议 HTTP（WinHttp），需配置 |

默认本地失败自动回退 Windows 原生；`ocr_engine = "auto"`（自动：AI 已配置时优先）按「AI 视觉 → 本地 OCR →（`ocr_fallback_windows` 开启时）Windows 原生」顺序尝试，跳过不可用引擎，首个成功结果生效，非链首引擎名称带「（已回退）」。AI 模型配置（`ai_ocr_*`）独立于 OCR 引擎选择，同时供 AI 多模态 OCR 与 AI 转 Markdown/HTML 使用，设置页始终可配置。AI 转 Markdown/HTML 在转换成功后（含缓存命中）自动弹出保存对话框，默认文件名 `PureShot_Convert_<时间戳>.md/.html`，初始目录取配置的 `save_dir`（不存在时回退系统默认）；保存成功提示「已保存转换结果」，取消后保留转换结果视图，可复制或再点「保存文本」另存；Markdown/HTML 只作为文本展示与保存，不渲染。翻译支持选区翻译（`O` 原文 / `T` 译文覆盖）与全局 `Ctrl+Alt+T`。
划词翻译：全局热键 `hotkey_translate_selection`（设置中心快捷键页可录制，默认空）触发 `translate_ui::trigger_selection_translate()`：后台线程优先用 UI Automation TextPattern 读取当前选区文字，失败回退「保存剪贴板快照 → 等待修饰键松开 → Ctrl+C → 轮询文本 → 恢复剪贴板」，规范化（≤5000 字符）后打开置顶单实例「PureShot 划词翻译」窗口（原文/译文卡片、复制译文/复制原文/重试/关闭，Esc 关闭）；目标语言为自动时按原文自动判断中英方向；AI 优先，失败回退免 Key 翻译；再次触发会更新已有窗口并置前。
AI 模型多档案：设置页「文字识别」AI 卡片新增厂商预设下拉（自定义/OpenAI/通义千问/DeepSeek/豆包/Kimi/Gemini/智谱，`ai_ocr_provider`）、档案下拉（首项「未保存（当前配置）」）、档案名称输入、保存当前配置为档案与删除激活档案按钮。档案存于 `ai_profiles`（最多 16 档、名称 ≤40 字符，留空自动以「厂商/模型」命名，同名覆盖）；拖敏导出清空全部档案 Key。唯一生效源仍是 `ai_ocr_*` 字段，AI OCR 与 AI 转 Markdown/HTML 共用。
协议与端点配置在 `config.rs` 的 `translate_*` 字段。

## 5. 录屏（`pureshot-recorder` + `record_ui`）

- MP4 走 Media Foundation 编码；GIF 为自写 LZW 编码（`GIF_MAX_FPS = 30`，支持 15/30FPS）。
- 采集与编码在独立 worker 线程，记录鼠标光标；支持格式、帧率、延迟记忆（`record_format` / `record_fps` / `record_delay`）。
- 录屏浮窗会绕过主程序内存配置直接写盘，主程序保存必须走 `save_merging_record_prefs()`。
- 录屏工具栏「编码」按钮（仅导出格式 MP4 且未录制/倒计时时可点）打开编码设置弹层 5 行：编码器 H.264/H.265（`record_codec`）、画质 低/标准/高（`record_quality`）、最大尺寸 原尺寸/2560/1920/1280/854（`record_max_size`，0=原尺寸）、硬件编码 开/关（`record_hardware_encode`，仅开启且宽≥1280、高≥720 时启用硬件转换）、编码预设 速度/均衡/质量（`record_encoding_preset`）；点击即时保存配置。最大尺寸按双线性缩放缩到目标长边（宽高取偶），码率按基础码率乘画质与预设倍率并钳制在 0.5M–30M。H.265 初始化失败自动记录警告并以 H.264 重试（成功则继续录制 MP4），仍失败才按原逻辑回退 GIF。
- 误触退出确认：`confirm_exit_shortcut` 开启且正在录制/暂停时，首次 Esc 或点击「取消」不结束，显示提示气泡「再按一次 Esc 结束录制（2 秒内有效）」/「再点一次取消结束录制（2 秒内有效）」，2 秒内再次触发任一入口才关闭；超时后重新等待；空闲/倒计时/开关关闭保持立即关闭；「停止并保存」不确认。

## 6. 长截图（`pureshot-stitch` + `stitch_ui`）

框选后按 `L` 打开；自动滚动抓屏，拼接算法为纯函数（无 IO），支持纵向/横向与遮挡剥离。
长截图保存/复制/贴图成功后写入一条分类「长图」的历史记录（`history_enabled=false` 时不归档，取消保存不归档），并刷新已打开的历史窗口。

## 7. 更新器（`updater.rs`）

- 检查：主路径走 GitHub API `releases/latest`（WinHttp，带 ETag；匿名额度为 **60 次/小时/出口 IP**）。命中 403/429 时自动回退到网页路径 `https://github.com/Dec27-Lee/PureShot/releases/latest`，只读 302 的 `Location` 解析版本标签，该路径不受 API 配额限制。后台线程执行，结果缓存。
- 下载：`pureshot.exe` + `.sha256`（固定文件名，与带版本号的发行附件同时发布），SHA-256 校验通过后原子替换。
- 重启：以 `--after-update` 参数启动新进程，等待旧进程释放单实例锁后接管。
- 自动检查由定时器触发（`TIMER_BG_UPDATE_CHECK`），用户可跳过指定版本。

## 8. 线程与定时器清单

| 资源 | 位置 | 说明 |
| --- | --- | --- |
| 主消息循环 | `main.rs` | 托盘 / 热键 / 控制器 |
| 蒙层消息循环 | `overlay.rs` | 每显示器一个窗口 |
| 空闲巡检 | `main.rs` `TIMER_IDLE_MAINTENANCE` | 60 秒 |
| 后台更新检查 | `main.rs` `TIMER_BG_UPDATE_CHECK` | 1 小时 |
| 录屏 worker | `record_ui/worker.rs` | 采集 + 编码 |
| OCR 子进程 | `pureshot-ocr` | MMojo 会话，180 秒 TTL |
| 更新下载线程 | `updater.rs` | 下载 + 校验 + 替换 |
| 蒙层 UIA 检测线程 | `overlay.rs` | 窗口元素枚举，结果消息回主线程 |
| 蒙层像素检测线程 | `overlay.rs` `WM_PIXEL_SNAP_READY` | `smart_pixel_snap` 开启时后台运行视觉区域检测 |
| 蒙层重抓线程 | `overlay.rs` `WM_RECAPTURE_READY` | F5 隐藏蒙层约 120ms 后重新抓屏 |
| 蒙层提示定时器 | `overlay.rs` `TIMER_OVERLAY_HINT` | 2 秒后清除 Esc 退出确认提示 |
| 划词翻译线程 | `translate_ui.rs` | 读取选中文本并后台翻译，消息回窗口线程 |

## 9. 历史、拼图、图片编辑与贴图扩展

- 操作反馈统一为独立置顶悬浮气泡（`toast.rs`，非阻塞、自动消失、悬停暂停、可点击）：位置取触发操作所在显示器的工作区中央——有宿主窗口时跟随窗口所在屏，无宿主时跟随鼠标所在屏，不再固定主屏右下角；分屏/负坐标副屏同样居中。翻译窗口与录屏结果窗口不再在页面内绘制复制/转换成功胶囊或临态状态文本，改为统一气泡；导出进度与 GIF 不可预览等持续状态仍显示在窗口内。
- 历史索引 `history/index.tsv` 扩展为 10 列（`id/ts/w/h/kind/path/has_session/origin_x/origin_y/category`），兼容旧 6/7 列读取：缺 origin 读为未知，缺 category 按 kind 推断（`capture`/`long`/`edit`）；新增记录 origin 自动取 `frame.bounds` 左上角。长截图归档分类「长图」，图片编辑器保存/复制成功后归档分类「图片编辑」（`history_mode=full` 时保存可继续编辑的原始会话）。多个历史写入入口通过索引文件指纹 `sync_external()` 合并，避免外部新增记录被内存旧列表覆盖。
- 历史窗口：内容区第一行即标签栏（不再有独立标题头，窗口标题由系统标题栏显示），左侧为胶囊分段筛选（全部/截图/长图/图片编辑实时计数）及紧随其后的「全选/取消全选」，右侧依次靠右对齐「刷新」「清空全部」「删除选中」（删除选中为危险红，含二次确认）；列表不分页，全部可见条目在同一网格中滚动展示，缩略图按预览槽尺寸生成并裁剪在槽位内（不再溢出卡片边框），键盘方向键/`Home`/`End` 移动选择时自动滚动到目标行；简化灯箱（「预览」/`Enter` 打开，`←`/`→`/`Home`/`End` 切换、复制图片、另存为）、`Ctrl+A`、`Esc` 清选保持；底栏仅在有单选时显示 `[类型] 尺寸` 信息（无选中/多选不显示提示备注），下方按「单张」（继续编辑、预览、重新贴图、原位贴图、复制图片、另存为…）与「批量」（拼接、批量另存、复制文件）两行分组，按钮带矢量图标；「继续编辑」单选即可用：有保存的原始会话时恢复会话继续编辑，否则加载该记录成品图直接打开图片编辑器；「原位贴图」按记录 origin 贴到原屏幕位置，不在当前虚拟桌面时回退普通贴图并提示；「拼接」≥2 条可用；双击缩略图仍为快速贴图。历史窗口不提供「打开图片」（本地图片可通过图片编辑器 `Ctrl+O` 打开）。
- 多图拼接：`pureshot-core::collage` 纯布局/合成（纵向/横向、原尺寸/统一尺寸、间距 0–64、透明/白/浅灰/深色背景；输出单边 ≤16384 且总像素 ≤1 亿），`collage_ui` 独立窗口实时预览，底栏提供「复制」（把合成结果直接写入剪贴板并提示尺寸）与「导出 PNG…」（默认文件名 `PureShot_Collage_<时间戳>.png`，压缩级别取 `png_compression`）；`Esc` 或关闭按钮关闭。
- 图片编辑器：底部工具栏在工具组与撤销/导出组之间新增 6 个图像变换按钮（逆时针旋转 90°、顺时针旋转 90°、水平翻转、垂直翻转、向下扩展 32px 白边、向右扩展 32px 白边），窄窗时按钮按档位自动收缩以保持底栏单行；快捷键 `Ctrl+R` / `Ctrl+Shift+R` / `Ctrl+Shift+H` / `Ctrl+Shift+V`。像素变换为 `pureshot-core::transform` 纯函数，标注坐标同步变换为 `pureshot-ui::canvas::transform`（`Watermark` 偏移不变，`Restore` 的矩形/笔刷点随图变换）；图像几何变换与标注一起进入图像撤销栈，一次撤销原子回退。
- 贴图：Shift+左键多选（亮蓝描边+外发光，普通左键清空）、选中 ≥2 时右键菜单提供「保存选中贴图 (N)」「复制选中贴图文件 (N)」（PNG 写到 `%TEMP%\PureShot\pin_clipboard\pin_01.png`… 并以文件列表写入剪贴板）、「关闭选中贴图 (N)」，`Delete` 批量关闭。`pin_hide_to_top`（默认开）开启时，拖动结束顶边进入所在显示器工作区顶边 + 12 逻辑像素即收起为 220×28dp 主题蓝窄条「贴图已收起 · 单击展开」，单击恢复拖动前位置（500ms 内忽略双击防误关），右键「恢复显示」、中键复位、菜单折叠或 `0` 还原也可恢复；收起状态不持久化，持久化保存收起前位置。
