# Win32 实测事实

> 记录原则：每条都注明「为什么这样写」，来自代码注释或实测；不要照平台文档猜。

## 1. DPI 与坐标

- 进程开启 **PerMonitorV2**（`app.manifest` + `enable_per_monitor_v2()`），所有内部坐标一律使用**物理像素**。
- `scale_factor = dpi / 96.0`，使用处统一 `clamp(1.0, 3.0)`；UI 尺寸 = 逻辑尺寸 × scale。
- 混合 DPI 多屏下，同一个窗口跨屏时以所在显示器（`monitor_for(pt)`）的 scale 为准，不做全局缩放。

## 2. 多屏

- 坐标是虚拟桌面全局坐标；每块显示器创建**独立 overlay 窗口**，选区渲染时按显示器裁剪（`PhysicalRect::intersect`）。
- 选区跨屏时，每块屏各自绘制与命中；工具栏跟随锚点所在显示器。

## 3. 窗口与元素吸附

- 顶层窗口矩形：`EnumWindows` + `GetWindowRect`（过滤不可见/工具窗口）。
- UI 元素矩形：UI Automation（`IUIAutomation`）遍历前台窗口，可能较慢，只在截图会话创建时采集一次。
- `Tab` 切换「智能最小 UI 元素 / 仅顶层窗口」；滚轮切换父子层级（`session/layout.rs` 吸附逻辑）。

## 4. 全局热键

- `RegisterHotKey` + `WM_HOTKEY`；ID 分配：1 截图、2 贴图、3 切换贴图、4 一键复制、5 延迟截图、6 翻译，额外截图热键从 100 起。
- 无修饰键 `RegisterHotKey(MOD_*, VK_ESCAPE)` 是**系统级独占**：注册后其他应用收不到 Esc，因此录屏/长截图浮层不再这样注册 Esc；录屏会话期间主窗口整体注销全局热键并在结束后重注册（`WM_RECORD_SESSION_STATE`），使录制中操作其他应用不被抢占。
- **`PrintScreen` 只有 `WM_KEYUP`/`WM_SYSKEYUP`**，没有 `WM_KEYDOWN`；快捷键录制必须同时处理两个消息。
- 注册可能被其他软件占用：注册失败时保留为空并在设置页提示，不阻塞启动。

## 5. 剪贴板

- 写图片：单次事务同时写 `CF_DIBV5`（兼容传统软件）与注册格式 `"PNG"`（保留透明通道）。
- 写文本：`CF_UNICODETEXT`（UTF-16）。
- 写文件：`CF_HDROP`（`DROPFILES` + UTF-16 双 NUL 结尾路径列表），由 `write_files_to_clipboard` 构造，用于历史批量「复制文件」与静默保存后复制文件；引用原路径而非副本。
- 读图片：优先 `CF_DIBV5`，回退 `CF_DIB`（`CF_DIB = 8`、`CF_DIBV5 = 17`）。

## 5.1 图片编解码与拖放

- JPEG 编码/解码走 WIC（`CLSID_WICImagingFactory`，`pureshot-platform` 已启用 `windows` crate 的 `Win32_Graphics_Imaging`、`Win32_System_Com_StructuredStorage`、`Win32_System_Variant` feature）；JPEG 透明像素按白底合成，质量 clamp 1..=100。
- `decode_image_file` 用 WIC 解码 PNG/JPEG/BMP，限制宽高 ≤16384、总像素 ≤1 亿；WIC 解码失败且文件为 PNG 时回退 `CapturedFrame::decode_png`。
- 图片编辑器窗口 `DragAcceptFiles` + `WM_DROPFILES`（`DragQueryFileW` 取 NUL 分隔的 UTF-16 路径，双 NUL 结尾）导入本地图片；多文件只打开首个可解码图片。
- BMP 编码为纯 Rust 24 位、自底向上、行 4 字节对齐；PNG 压缩级别映射 `png` crate `Compression`（Fast/Balanced/High），解码像素一致。

## 6. 抓屏

- 优先 DXGI Desktop Duplication（`DuplicateOutput1` 声明支持格式）。
  **注意**：向 `DuplicateOutput1` 声明支持 FP16 时，即便是 SDR 显示器，DWM 也可能返回不同色彩空间；格式声明要保守。
- DXGI 不可用（远程桌面、受保护内容、驱动异常）时回退 GDI `BitBlt`。
- 截图前 `DwmFlush`，避免取到尚未提交的合成帧（例如关闭 toast 后立即截图）。
- DXGI 帧不含系统光标：`capture_desktop_with_cursor(monitors, true)` 在帧返回后用 32bpp 自顶向下 DIB 分别以纯黑/纯白底 `DrawIconEx(DI_NORMAL)` 渲染两遍重建直通 alpha，再软件 source-over 合成；单色/异或掩码光标无固定 alpha，按不透明处理（避免透明空洞）。GDI 回退路径复用 `draw_system_cursor`。

## 7. 渲染

- 矢量标注走 Direct2D + DirectWrite（DC render target 绑定 GDI DIB）；极端环境回退软件 `Surface`。
- 文字开启 ClearType；切换渲染目标后要恢复 UI 原有 ClearType 状态。
- `build.rs` 延迟加载：`d2d1 / d3d11 / dxgi / dwrite / mfplat / mfreadwrite / winhttp / comdlg32 / imm32`——这些 DLL 在首次使用时才加载。

## 8. 媒体与 OCR

- MP4：Media Foundation `SinkWriter`；GIF：自写 LZW（无系统依赖）。
- MP4 SinkWriter 的交错按时间戳进行：两条流中若一条落后另一条约 1 秒以上（默认队列节流），`WriteSample` 会阻塞等待落后的流，表现为越写越慢、尾部卡死、内存上涨。剪辑导出必须把音频连续读到追上当前视频时间戳再写；每帧只读一个音频样本在音频样本短于视频帧距（如 21ms vs 31ms）时会持续累积滞后。
- 录制鼠标光标需在合成帧上叠加（DXGI 帧不含光标）；键盘按键叠加走 `GetAsyncKeyState` 轮询。
- Windows OCR：`Windows.Media.Ocr` 依赖系统语言包；中文系统通常可用，缺失时回退本地 MMOJO 子进程。

## 9. 窗口与进程

- 窗口类名统一 `PureShot.*` 前缀（如 `PureShot.OverlayWindow`、`PureShot.SettingsWindow`）。
- 无边框窗口处理 `WM_NCCALCSIZE`：`wParam≠0` 时 `lParam` 是 `NCCALCSIZE_PARAMS*`，`rgrc[0]` 已是本次提议的新窗口矩形，`rgrc[1]` 是移动前的旧矩形。**非最大化时不要改写 `rgrc[0]`**；把 `rgrc[1]` 写回会让拖动/缩放后客户区停留在旧尺寸（右侧或底部留白、点击命中偏移）。只有最大化分支需要把 `rgrc[0]` 对齐显示器工作区。
- 窗口带 `WS_EX_LAYERED` 却没有 `SetLayeredWindowAttributes` 或 `UpdateLayeredWindow` 时整窗不可见（不是「全透明」而是不绘制）。不需要分层合成的自绘浮层（如延迟截图倒计时胶囊）去掉该样式即可正常显示，点击穿透由 `WM_NCHITTEST` 返回 `HTTRANSPARENT` 保证。
- 单实例锁：`CreateMutexW(Local\PureShot.SingleInstance)`；更新后新进程带 `--after-update`，需等旧进程释放锁再接管。
- 托盘：`Shell_NotifyIcon` + 自定义消息（`WM_TRAY_ICON`）；双击与右键菜单在控制器窗口处理。
- 文件保存对话框：`IFileDialog`（`comdlg32`，延迟加载）。
- 开机自启：`HKCU\Software\Microsoft\Windows\CurrentVersion\Run` 下 `PureShot` 值（REG_SZ，路径带引号）。值指向不存在的 exe 时 Windows 开机**静默跳过**，不报错也不记录；`Explorer\StartupApproved\Run` 下同名二进制值首字节为 `3` 表示被任务管理器禁用，无该值即默认启用。应用启动时比对 Run 值与当前 exe，不一致则重写（自愈）。

## 10. 数据目录

- 默认 `%APPDATA%\PureShot`（`config.toml`、`history/`、`error.log`、`pins/`）。
- 贴图持久化：`pins/index.tsv`（`# PureShot pins v1` + 11 列 TAB：`id x y scale opacity topmost click_through collapsed locked created_at file`）与 `pins/pin_<id>.png`；关闭归档在 `pins/closed/`（`# PureShot closed pins v1` + 5 列：`id x y created_at file`、`closed_<id>.png`）。索引坏行/未知版本整文件忽略，写入用 `.tmp` 原子替换。
- 历史可编辑会话：`history/shot_<id>_raw.png` 与 `history/shot_<id>.anno`（首行 `PureShotSession\t1`）；`history/index.tsv` 第 7 列 `has_session`（旧 6 列行按 0 读取，写出统一 7 列）。
- 可在设置中迁移到自定义目录，记录在注册表 `HKCU\Software\PureShot\DataDir`。
