---
name: pureshot-release-changelog
description: >-
  Generates structured per-version changelogs and GitHub release notes, and
  guides the PureShot version release workflow. Use when preparing a release,
  bumping workspace version, updating CHANGELOG.md, or summarizing changes
  between Git tags.
---

# PureShot 版本发布与更新日志规范

在准备新版本发布、生成 `CHANGELOG.md` 或撰写 GitHub Release Notes 时，按本流程执行。模板见 [changelog-template.md](./references/changelog-template.md)。

## 1. 版本号与标签

- 语义化版本 `MAJOR.MINOR.PATCH`；预发布使用 `-rc.N` / `-beta.N` 后缀。
- 版本号单一事实源在根 `Cargo.toml` 的 `[workspace.package].version`，子 crate 通过 `version.workspace = true` 自动继承；升级后运行一次 `cargo check` 同步刷新 `Cargo.lock`。
- 标签格式固定为 `vX.Y.Z`，推送后触发 `.github/workflows/ci.yml` 构建并发布 `pureshot.exe`。
- **从未对外发布过（没有 tag／Release）时，首个对外版本定为 `1.0.0`**，`CHANGELOG.md` 只保留该版本的完整能力清单，不保留开发期中间版本号。
- 递增幅度：修复只递增补丁位（`1.0.0` → `1.0.1`），新增能力递增次版本位。

## 2. 收集版本变更

生成更新日志前必须从真实 Git 历史提取，不可凭记忆编造：

1. 查看已有标签：`git tag --sort=-v:refname`
2. 获取上一版本至当前的提交：`git log <prev_tag>..HEAD --oneline --no-merges`
3. 查看改动范围：`git diff --stat <prev_tag>..HEAD`
4. 提炼与去噪：合并同一功能的零碎提交，过滤纯格式化与内部回退；面向用户描述"带来了什么能力 / 解决了什么问题"，避免直接贴函数名或 commit 哈希。

## 3. 更新日志结构

统一适用于 `CHANGELOG.md` 与 GitHub Release Notes（完整示例见 [changelog-template.md](./references/changelog-template.md)）：

- 版本标题只写纯版本号：`## X.Y.Z`，**不写日期、主题、emoji 分组、下载链接或产物清单**。
- 条目标签只有三种，按此顺序：`［新增］`、`［优化］`、`［修复］`；无条目的类别整类省略。
- 每条写用户视角的能力与结果，不写类名、函数、测试、构建细节或验证结论。

## 4. 发版检查清单

1. 工作区干净，`dev` 已是最新。
2. 更新根 `Cargo.toml` 版本并同步 `Cargo.lock`。
3. 更新 `CHANGELOG.md` 与 README 中受影响的说明。
4. 全量验证通过：`cargo fmt --all -- --check`、`cargo clippy --workspace --all-targets -- -D warnings`、`cargo test --workspace`。
5. 提交 `chore(release): 发布 PureShot vX.Y.Z <主题>` 并推送。
6. 在 `dev` 上创建附注标签并推送：`git tag -a vX.Y.Z -m "PureShot vX.Y.Z: <摘要>"`、`git push origin vX.Y.Z`。
7. 核验 GitHub Actions 的 `Publish GitHub Release` 成功，Release 包含 `pureshot.exe` 与 `pureshot.exe.sha256`。
