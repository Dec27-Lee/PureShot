# 平台事实与待验证项（platform）

这里记录**有证据支持的平台行为**，不是平台文档的转述。当前 Win32 事实与 macOS 已登记证据、待验证项分文件维护；
改任何系统调用前先读对应文档，发现新事实写回对应平台文件。

## 按顺序读

| 顺序 | 文档 | 读完应该能回答 |
| --- | --- | --- |
| 1 | [win32-facts.md](win32-facts.md) | 当前 Windows DPI/多屏怎么处理？吸附、热键、剪贴板、抓屏、媒体与 OCR 各有什么坑？ |
| 2 | [macos-facts.md](macos-facts.md) | macOS 哪些坐标、权限、输入、文字、渲染、剪贴板、配置和发布行为已有 CI 证据？哪些仍待 spike、CI 或真实 Mac？ |

`macos-facts.md` 已登记 macOS CI 的真实证据（编译、160 个单测、自检、GUI 截图、打包），其余条目仍是待验证项，不能作为 macOS 已稳定支持的证据。

## 什么该写进来

- 平台 API 的实际行为、限制、版本差异与规避方式，并注明证据来源。
- 命令、路径、注册表键、消息名、格式名等可核对的细节。
- macOS 的待验证项及「待 spike／待 CI／待真实 Mac」状态；只有真实执行后才能填写结果和证据位置。
- spike、CI 和真实 Mac 证据分别能证明什么、不能替代什么。

## 什么不该写进来

- 把 Apple 文档、目标选型或调研结论包装成本机实测。
- 模块设计与渲染管线 → [`../design/architecture.md`](../design/architecture.md)。
- 构建命令与正式门禁 → [`../runtime/build-and-verify.md`](../runtime/build-and-verify.md)。
- 某次任务的完整过程、命令输出和阻塞记录 → [`../tasks/`](../tasks/README.md)。
