# macOS MVP 测试指引（待真机验证）

> 这是第一版 macOS 壳层的**测试指引**，不是"已支持 macOS"的发布说明。
> 真实编译、链接、自检与 `.app` 打包已在 GitHub Actions 的 macOS runner 上通过；真实 Mac 上的运行、权限与交互仍未验证。
> 请按本文步骤执行，并把结果和问题反馈回来。

## 0. 这一版有什么

- 菜单栏常驻（无 Dock 图标），点状态栏 **PS** 菜单 → **截图**；
- 截取**主显示器**整屏，覆盖窗内拖拽矩形选区；
- **Enter / Return**：复制选区为 PNG 到剪贴板；
- **S**：打开保存面板，保存 PNG；
- **Esc**：取消；
- 屏幕录制权限检测与引导（首次使用会请求授权）。

没有：标注/马赛克/文字、全局热键、多显示器、窗口吸附、录屏、预览剪辑、OCR、贴图、设置。这些属于后续轮次。

## 1. 环境要求

- macOS 14 或更高（Sonoma+），Apple Silicon 或 Intel 均可（CI 默认 arm64）；
- 安装 Xcode Command Line Tools：`xcode-select --install`；
- 安装 Rust：<https://rustup.rs>（`rustup` 默认安装 stable 即可）。

## 2. 构建与打包

在仓库根目录执行：

```bash
cargo build --release -p pureshot-app-macos
VERSION=$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n1)
bash crates/pureshot-app-macos/packaging/macos-package.sh \
  target/release/pureshot-macos target/macos "$VERSION"
```

产物：`target/macos/PureShot.app`（ad-hoc 签名，未公证）与 `target/macos/PureShot-macos.zip`。

也可以直接用 CI 产物：仓库 Actions → `CI & Release Build` → `macOS app (MVP screenshot)` → 下载 `pureshot-macos-mvp`。
触发方式：Actions 页面选择该工作流 → Run workflow（分支选择临时开发分支），或向 `main` / `dev` 推送触发该工作流的提交。

## 2.1 无界面自检（不需要屏幕录制权限）

构建后先跑自检，确认 AppKit/CoreGraphics 链接、PNG 编码与剪贴板在目标机上正常：

```bash
./target/release/pureshot-macos --self-test
```

期望输出包含 `[selftest] png encode ... signature_ok=true`，最后一行 `[selftest] PASS`，退出码 0。
CI 的 `macos-app` Job 也会自动执行该自检。屏幕录制权限在自检中只打印状态（以实际输出为准，CI 上曾返回 true），不影响结果。

## 3. 首次运行与授权

1. 打开 `target/macos/PureShot.app`。
   - 如果系统提示"无法验证开发者"：右键 → 打开，或 `系统设置 › 隐私与安全性` 里允许。
2. 菜单栏出现 **PS**。点它 → **截图**，会弹出系统屏幕录制授权提示（或应用内的权限说明）。
3. 打开 `系统设置 › 隐私与安全性 › 屏幕录制`，勾选 **PureShot**。
4. **退出 PureShot 并重新打开**（macOS 对屏幕录制权限通常要求重启应用后生效）。
5. 再次点 **PS → 截图**，应出现全屏覆盖层。

> 如果重新构建后系统再次要求授权：ad-hoc 签名每次构建都可能变化，TCC 会把它当成新应用；这是预期行为，正式分发需要 Developer ID 签名。

## 4. 验收项（逐项记录通过/失败）

| # | 操作 | 期望结果 |
| --- | --- | --- |
| 1 | 启动应用 | 菜单栏出现 PS，Dock 无图标，无主窗口 |
| 2 | 首次点截图且未授权 | 出现权限提示，可跳转到系统设置页 |
| 3 | 授权并重启后点截图 | 出现全屏截图覆盖层，画面压暗，鼠标可拖拽 |
| 4 | 拖拽选区 | 选区内恢复原亮度，有白色边框 |
| 5 | 按 Enter / Return（键码 36/76） | 覆盖层关闭；在 Preview/微信/文档中粘贴得到选区 PNG |
| 6 | 拖拽后按 S | 弹出保存面板，保存 `.png` 后覆盖层关闭 |
| 7 | 保存面板点取消 | 覆盖层保持，可重新选区或保存 |
| 8 | 按 Esc | 覆盖层关闭，剪贴板不变 |
| 9 | 拖拽距离接近 0 | 覆盖层直接关闭（视为取消） |
| 10 | Retina 屏选区边缘 | 保存/复制出的图像像素尺寸约等于选区点数 × 2（缩放屏按实际 scale） |
| 11 | 多显示器 | 只截主显示器（已知限制，不算失败） |

## 5. 需要反馈的信息

- macOS 版本与芯片（如 macOS 15.3 / M2）；
- 显示器缩放设置（如"更多空间"、默认、放大）与是否外接屏；
- 每项验收结果，失败时截图覆盖层/保存面板/系统设置页面；
- 如果能看到控制台日志（`console.app` 过滤 PureShot）请附上崩溃或异常输出；
- 剪贴板粘贴出来的 PNG 若发糊/尺寸不对，附上原图与实际像素尺寸。

## 6. 已知风险（本机无法验证）

1. `CGDisplayCreateImage` 在 macOS 14 起被标记弃用；若系统未来移除，需迁移到 ScreenCaptureKit。
2. 菜单项通过响应链（target 为空）触发；若点击后无反应，是首个要排查的点。
3. 快捷键 `S` 使用 ANSI 键码 1；非美式键盘布局可能不同。
4. 覆盖窗能否成为 key window 并接收键盘事件、是否盖住菜单栏/全屏应用，均未实测。
5. 裁剪使用统一缩放假设（`scale_x`/`scale_y` 分别计算，异形缩放下可能差 1 像素）。
6. 未做黑帧检测：无权限时可能出现"只截到桌面壁纸"的画面。
7. ad-hoc 签名、未公证：Gatekeeper 会拦截；仅用于内部测试。
