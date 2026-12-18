# PureShot 开发与贡献

PureShot 是一个以自用和长期维护为导向的 Windows 截图工具。欢迎 Issue 反馈；如需提交代码，请先确认改动方向。

## 项目定位与原则

- 单文件、无安装、无重型运行时，release 保持 2MB 级与秒开启动
- 系统 API 优先（DXGI / GDI / Direct2D / DirectWrite / Media Foundation / Windows OCR），不引入 GUI 框架与重型依赖
- 启动路径零初始化：不在 `main` / `run_app` 中做网络请求、OCR 初始化、字体枚举或大文件 IO
- 体积预算：产物超过 3 MB 需先评估；新增依赖必须说明体积影响

## 开发环境

- Windows 10 / 11 x64
- Rust stable 与 Visual Studio C++ 桌面开发组件（MSVC）

```powershell
cargo run -p rustpin-app
cargo test --workspace
cargo build --release
```

## 提交前门禁

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

## 分支与发布

- `dev`：日常开发分支
- 打 `v*` tag 触发 GitHub Actions 构建并发布 `pureshot.exe`

## License

MIT
