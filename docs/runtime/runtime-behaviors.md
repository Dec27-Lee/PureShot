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

默认本地失败自动回退 Windows 原生；翻译支持选区翻译（`O` 原文 / `T` 译文覆盖）与全局 `Ctrl+Alt+T`。
协议与端点配置在 `config.rs` 的 `translate_*` 字段。

## 5. 录屏（`pureshot-recorder` + `record_ui`）

- MP4 走 Media Foundation 编码；GIF 为自写 LZW 编码（`GIF_MAX_FPS = 30`，支持 15/30FPS）。
- 采集与编码在独立 worker 线程，记录鼠标光标；支持格式、帧率、延迟记忆（`record_format` / `record_fps` / `record_delay`）。
- 录屏浮窗会绕过主程序内存配置直接写盘，主程序保存必须走 `save_merging_record_prefs()`。

## 6. 长截图（`pureshot-stitch` + `stitch_ui`）

框选后按 `L` 打开；自动滚动抓屏，拼接算法为纯函数（无 IO），支持纵向/横向与遮挡剥离。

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
