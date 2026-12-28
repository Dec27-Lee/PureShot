# 构建与验证

> **当前事实与计划分开**：当前仓库提供 Windows 本机命令与 CI，以及已在 Actions 真实运行过的 macOS CI（`macos-pure-crates`、`macos-app`）。本文区分「CI 已通过」「开发完成」「真机验收完成」三种状态；签名、公证、Gatekeeper 与真机交互仍未验证，实际证据记录在本地任务文档中。

## 1. 环境

### 1.1 当前 Windows 实现

- Windows 10 / 11 x64
- Rust stable（edition 2021）
- Visual Studio C++ 桌面开发组件：`build.rs` 需要 Windows SDK 的 `rc.exe` 嵌入图标资源
- 本机工具链不在默认 PATH 时，先设置：

```powershell
$env:RUSTUP_HOME = '<Rustup 安装目录>'
$env:CARGO_HOME  = '<Cargo 安装目录>'
```

### 1.2 macOS 环境（CI 已真实运行，真机未验收）

- 最低系统版本为 macOS 14.0；CI 使用 `macos-15`（arm64），实际系统版本以 runner 日志为准。
- `macos-pure-crates` 与 `macos-app` 已在 Actions 真实执行编译、链接、160 个壳层单测、`--self-test`、GUI 自检截图与 `.app` 打包（run 51709361544、51724683660、51730016772 全绿）。
- 签名和公证依赖可用凭据，必须分别记录实际执行结果；没有凭据或未执行时不得标记为通过。
- TCC、Retina、IME、热键、剪贴板、性能和 Gatekeeper 等交互项另需真实 Mac 验收，见 [`../platform/macos-facts.md`](../platform/macos-facts.md)。

## 2. 常用命令

### 2.1 当前 Windows 命令

```powershell
cargo run -p pureshot-app          # 调试运行（托盘启动）
cargo test --workspace             # 全量测试
cargo build --release              # 产物 target/release/pureshot.exe
```

### 2.2 macOS 命令（CI 已在 Actions 真实运行）

`macos-pure-crates` Job 在 macOS runner 上执行以下命令，已于 Actions run 51273203749 与 51709361544 真实通过：

```powershell
cargo fmt --all -- --check
cargo clippy -p pureshot-core -p pureshot-stitch -p pureshot-ui --all-targets -- -D warnings
cargo test -p pureshot-core -p pureshot-stitch -p pureshot-ui
cargo build --release -p pureshot-core -p pureshot-stitch -p pureshot-ui
```

本机另可执行下面的补充类型检查；它不链接或运行 macOS 测试，不代替真实 macOS CI：

```powershell
cargo check --target aarch64-apple-darwin -p pureshot-core -p pureshot-stitch -p pureshot-ui --all-targets
```

macOS 壳层（`pureshot-app-macos`）由 `macos-app` Job 构建，run 51709361544（152 个单测）、run 51724683660（157 个）与 run 51730016772 attempt 2（160 个）均真实通过、0 失败：

```bash
cargo clippy -p pureshot-app-macos --all-targets -- -D warnings
cargo test -p pureshot-app-macos
cargo build --release -p pureshot-app-macos
./target/release/pureshot-macos --self-test
PURESHOT_SMOKE_OUT=gui-smoke ./target/release/pureshot-macos --self-test-gui
VERSION=$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -n1)
bash crates/pureshot-app-macos/packaging/macos-package.sh \
  target/release/pureshot-macos target/macos "$VERSION"
```

`--self-test` 在真实 macOS 上验证 AppKit/CoreGraphics 链接、PNG 编码与剪贴板往返，不需要屏幕录制权限，适合 CI 无交互执行；抓屏本身受 TCC 限制，自检只打印权限状态，不把未授权判为失败。`--self-test-gui` 额外离屏渲染标注样例、打开设置窗口跑 runloop，并截取自身窗口与整屏；run 51709361544 在 runner 上真实产出 `annotation-sample.png`、`window-24.png`、`screen.png` 三张截图（artifact `macos-gui-smoke`）。

打包产物为 `target/macos/PureShot.app` 与 `PureShot-macos.zip`，ad-hoc 签名、未公证；Gatekeeper、TCC 与真机交互仍未验证。测试步骤见 [`macos-mvp-test.md`](macos-mvp-test.md)。

## 3. 提交前门禁与证据状态

### 3.1 当前 Windows 三件套（全部必须实际通过）

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

### 3.2 不同改动的附加门禁

| 改动类型 | 必需检查 | 证据要求 |
| --- | --- | --- |
| Windows 改动 | 上述三件套，并按影响范围执行既有交互、DPI/多屏回归 | 本机真实命令输出；未运行不得写通过 |
| 渲染改动 | 运行 `incremental_render_matches_full_render_pixel_for_pixel`，按需增加像素/交互测试 | 相对一致性测试不替代 D2D、真实呈现层或真机验收 |
| 架构改动 | 检查依赖方向、exe 体积、启动路径及既有 DPI/多屏行为；新增依赖说明系统 API 为何不能替代及体积影响 | 阶段 1 的“共享层无直接 Win32/HWND/注册表依赖”只有在代码实际迁移后才能标记完成 |
| macOS 改动 | 在可用 macOS runner 或远程 Mac 上执行 fmt、clippy、test 和 release 构建 | `macos-pure-crates` / `macos-app` 已真实运行通过；新的 macOS 改动仍以实际 CI 运行为准，签名、公证和真机验收分别记录 |
| 文档改动 | 设计进 `docs/design/`，运行与构建进 `docs/runtime/`，平台事实进 `docs/platform/`，过程与证据进本地任务文档；维护规则同步两份入口文件 | 回读修改文件，检查当前事实/目标计划标签及 `CLAUDE.md`/`AGENTS.md` 一致性 |

### 3.3 平台、证据与状态表

| 平台／事项 | 当前事实或计划 | 所需证据 | 状态口径 |
| --- | --- | --- | --- |
| Windows 本机门禁 | 当前命令已存在 | 本机实际输出 | 每次相关改动重新验证，不信任历史结果 |
| Windows CI | 当前工作流包含 `windows-build` | GitHub Actions 日志与工件 | 以实际运行为准，不由本机结果替代 |
| macOS 纯 crate 目标类型检查 | 本机已执行 `aarch64-apple-darwin` 的 dev/release `cargo check` | 本机命令输出与目标工具链记录 | 仅作补充证据，不代替真实 macOS 编译、链接或测试 |
| macOS CI 编译、链接、测试与 release | `macos-pure-crates`（core/stitch/ui）与 `macos-app`（壳层 + 160 单测 + `--self-test` + GUI 截图 + `.app` 打包）均已在 Actions 真实运行 | macOS runner 日志与 artifact | **已通过**（run 51730016772 attempt 2；历史 run 51724683660、51709361544、MVP 阶段 run 51273203749 / 51276299873）；CI 通过不替代真机交互验收 |
| macOS 签名／公证 | 阶段 2 及后续发布计划，依赖凭据 | 实际签名、公证和装订日志 | 尚未实施；CI 产物为 ad-hoc 签名、未公证，不得声称已完成 |
| macOS 真机验收 | macOS 支持度的独立完成层 | 真实 Mac 上的权限、Retina、IME、热键、剪贴板、性能和 Gatekeeper 清单 | 待真实 Mac；否则最多标为「实验版／待真机验收」 |

“开发完成”“CI 验证完成”和“真机验收完成”是不同状态，定义见 [`../design/architecture.md`](../design/architecture.md)，不得笼统合并成“全部完成”。

## 4. Release 配置与体积预算

当前 Windows 使用根 `Cargo.toml` 的 `[profile.release]`：

```toml
opt-level = "z"
lto = "fat"
codegen-units = 1
strip = "symbols"
panic = "unwind"
```

- `panic = "unwind"`：窗口过程以 `catch_unwind` 兜底，panic 只记录日志并跳过本次绘制，不整进程闪退；
  展开表使 release 体积增加约 736 KB，已计入当前体积实测。
- 像素编解码与拼接/录屏热点单独覆盖 `opt-level = 3`（`png`、`fdeflate`、`flate2`、`miniz_oxide`、`pureshot-stitch`、`pureshot-recorder`）。
- 当前 Windows 体积目标 2 MB 级；**超过 3 MB 需先评估并说明原因**。
- 当前 Windows `build.rs` 把 d2d1 / d3d11 / dxgi / dwrite / mfplat / mfreadwrite / winhttp / comdlg32 / imm32 设为延迟加载，降低冷启动与常驻内存。
- 目标双平台改动必须使用 target-specific dependencies，检查 Windows 产物没有链接 AppKit、ScreenCaptureKit、Core Text，并记录 exe 体积与启动路径变化。
- macOS `.app` 的打包脚本已实现并在 CI 验证；体积统计口径与正式阈值仍待确定，不把调研数字直接写成已批准门禁。当前工作流没有自动体积门禁，未实施前不得文档化为“CI 已拦截超体积”。

一次性体积、编译耗时和冷启动样本写本地任务文档；本文只维护可复用命令、正式规则和状态口径。

## 5. CI 与发布

### 5.1 当前 Windows 实现

`.github/workflows/ci.yml` 的 Windows Job 为 `windows-build`（同文件另含已真实运行的 `macos-pure-crates` 与 `macos-app`，见下节）：

- push 到 `dev` / `main` / `release/**`，以及向这些分支发起 pull request：跑三件套门禁 + release 构建，上传 `pureshot.exe` 工件。
- push `v*` 标签：进入 Release 流程。`windows-build` 与 `macos-app` 各自汇出带版本号的发行附件：
  - `publish-release`（只依赖 `windows-build`）创建 Release 并上传 Windows 附件与正文；
    `pureshot.exe` 与 `pureshot.exe.sha256` 必须保留（应用内更新按固定文件名拼接下载地址）。
  - `publish-macos-assets`（依赖两个构建）在 macOS 构建成功时把 macOS 附件补挂到同一个 Release。
    macOS 是实验版，其 runner 排队或被取消不影响已发布的 Windows 附件。
  - 附件命名：`PureShot-X.Y.Z-windows-x64.exe`、`PureShot-X.Y.Z-macos-arm64-experimental.zip`，均附 `.sha256`。
- 当前工作流没有自动体积检查步骤。

**已发布的首次运行证据（2026-12-25）**：标签 `v1.0.0`（指向 `75f1eb4`），Actions run 51745924683 attempt 2 通过，Release
<https://github.com/Dec27-Lee/PureShot/releases/tag/v1.0.0> 为 `prerelease=false`、`draft=false`，正文取自
`CHANGELOG.md` 的 `## 1.0.0` 章节，上传 6 个附件（Windows 2 个、macOS 2 个、无版本号 2 个，均含 `.sha256`）。
本机重新下载 `pureshot.exe` 与 `PureShot-1.0.0-windows-x64.exe` 计算 SHA-256，与发布文件一致
（`44e00d83…f8e4b`），两者为同一二进制。首次 attempt 的两个 macOS Job 因 runner 未分配被平台取消，
重跑后通过。Release 产物体积：`pureshot.exe` 2,983,936 字节（约 2.85 MB，处于 2 MB 级预算内、低于 3 MB 上限）。

发版操作见 [`../../CLAUDE.md`](../../CLAUDE.md) 的「发版流程」节。

### 5.2 macOS CI 与发布（全功能构建已真实运行）

- `macos-pure-crates` Job 使用 `macos-15`（arm64；2026-12 起标准 runner 已不再提供 `macos-14` 标签），对 `core`/`stitch`/`ui` 执行 fmt、clippy、test 和 release build；不运行仍含 Win32 的全 workspace。
- `macos-app` Job 使用 `macos-15`，构建 `pureshot-app-macos`，执行 160 个壳层单测、`./target/release/pureshot-macos --self-test`（AppKit 链接、PNG 编码、剪贴板往返）、`--self-test-gui`（离屏标注渲染、设置窗口截图、整屏截图，产出 `macos-gui-smoke` artifact），再用 `packaging/macos-package.sh` 生成 ad-hoc 签名的 `PureShot.app` 并上传 `PureShot-macos.zip`。发版标签下 `macos-pure-crates` 与 `macos-app` 暂不运行（`if` 跳过标签），`publish-macos-assets` 暂时禁用，不再随 Release 附带 `PureShot-X.Y.Z-macos-arm64-experimental.zip`；分支/PR 上的 macOS CI 保持不变，恢复发布需负责人确认后改回工作流与 `CLAUDE.md`/`AGENTS.md`。
- 三个 Job 均已在 Actions 真实通过（run 51730016772 attempt 2、51724683660、51709361544：`macos-app`、`macos-pure-crates`、`windows-build` 全绿）；历史 MVP 阶段 run 51273203749 / 51276299873 仅覆盖编译、自检与打包。工作流支持 `workflow_dispatch` 手动触发任意分支（`temp/*` 不在 `push` 触发列表内，需手动触发）。
- 签名、公证只在凭据可用且实际执行时记录；CI 构建成功不自动等于签名、公证或真机验收完成，真机步骤见 [`macos-mvp-test.md`](macos-mvp-test.md)。
- 没有真实 Mac 时，产物最多标为「实验版／待真机验收」，不得宣称稳定支持或发布完成。

## 6. 验证证据落点

- 可复用的构建规则、正式门禁和当前/计划状态写本文。
- 每批真实命令、输出、CI 日志、产物、失败原因、阻塞项和真机记录写本地任务文档及主会话维护的索引。
- 验证结论不写进用户 `CHANGELOG.md`；用户文档只写真正可用、可验证的功能结论。
