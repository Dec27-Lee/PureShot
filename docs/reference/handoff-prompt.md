# 交接提示词

> 开新窗口接手本项目时，把下面这段交给新会话即可恢复工作。请按新电脑的实际路径和工具链调整，不要照抄原机绝对路径。

```text
项目：PureShot，纯净、轻量的 Windows 截图工具，Rust + Win32 原生，单文件 pureshot.exe。
当前开发同步分支：temp/pureshot-dev-20261221；当前版本：0.5.2。
当前任务 ID：20261218-dec27lee-PFAVLFPM（飞书对齐与架构优化方案）。

重要边界：
- 当前完整 app 仅支持 Windows。macOS 只有纯共享 crate 和 CI Job 配置，没有 macOS 壳层、安装包或真机验收。
- 当前 temp 分支已按负责人明确授权，额外跟踪 docs/tasks/INDEX.md 及其链接的两份顶层 Markdown 任务文档，可直接续接原任务。
- 日志、探针、CSV 和实验 workspace 仍未推送；如需这些原始证据，再向原机负责人单独导出。
- 上述任务文档例外仅限当前 temp 分支，不适用于 main/dev；合并前必须重新确认是否保留。

先按顺序读：
1. CLAUDE.md / AGENTS.md —— 同一份维护者上下文，两者必须保持同步。
2. docs/README.md —— 文档路由。
3. docs/design/architecture.md 和 docs/runtime/build-and-verify.md —— 当前架构与验证状态。
4. docs/platform/win32-facts.md；改 macOS 调用前另读 macos-facts.md，模板不是实测结论。
5. docs/tasks/INDEX.md 和命中的原任务文档；续接原任务 ID，不要新建重复任务。

当前已完成：
- PureShot 品牌与 crate 独立、pureshot-ui 共享层垂直切片、正式文档与纯 crate macOS CI Job 配置。
- 图片编辑器完整合成帧缓存、草稿先完成再导出、截图先按选区裁剪再合成。
- 第 19–22 轮 4K 性能 characterization、Blur 滑窗保真优化、行主序候选否决及实际 app 成本分解。
- 当前共 180 个测试定义；最近主工作区为 179 passed、1 ignored，fmt、Clippy、测试、release 和纯 crate macOS target check 均已实际执行通过。

仍待验证或阻塞：
- Windows 真实 DPI/多屏、D2D 呈现、冷启动、IME、交互性能，以及早期 Z 序、异步 UIA 回填和 QR epoch 旧结果丢弃冒烟。
- macOS runner、真实 Mac、Actions 实际执行、签名/公证和真机验收。temp/** 分支按当前 workflow 过滤不会自动触发 CI。
- config / 平台 store 的真实消费契约。不要直接开始飞书批量对齐，也不要把 macOS 计划写成稳定支持。
- 不要直接重写依赖感知缓存；它涉及跨视口缓存键和 Z 序源依赖，必须另行冻结正确性设计。

环境与验证：
- 完整 app 需要 Windows 10/11 x64、Rust stable 和 Visual Studio C++ 桌面组件；按新电脑实际情况配置 Rust，不照抄原机 RUSTUP_HOME / CARGO_HOME。
- 提交前执行：cargo fmt --all -- --check、cargo clippy --workspace --all-targets -- -D warnings、cargo test --workspace。
- 需要产物时执行 cargo build --release。跨目标 cargo check 不代替真实 macOS 编译、链接、测试、签名、公证或真机验收。

Git 边界：当前 temp 分支的代码同步及本次任务文档交接提交、推送已获负责人明确授权；之后新的提交、推送、合并、tag 或 Release 必须重新取得授权。
```
