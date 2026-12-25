//! 配置持久化：Application Support 目录、原子写入与旧配置迁移。
//!
//! 只使用标准库文件 API，不引入序列化依赖；配置内容按 TOML 文本保存，
//! 具体字段解析由后续纯配置模型负责，本模块只处理路径与文件读写。

use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// 应用目录名（`~/Library/Application Support/PureShot`）。
const APP_DIR_NAME: &str = "PureShot";
/// 配置文件名。
const CONFIG_FILE_NAME: &str = "config.toml";

/// 返回 macOS 配置目录：`$HOME/Library/Application Support/PureShot`。
///
/// `HOME` 缺失或为空时回退到相对路径 `.pureshot`（当前工作目录下），
/// 避免在拿不到用户目录时写入不确定的位置。
pub fn app_support_dir() -> PathBuf {
    match env::var_os("HOME") {
        Some(home) if !home.is_empty() => PathBuf::from(home)
            .join("Library")
            .join("Application Support")
            .join(APP_DIR_NAME),
        _ => PathBuf::from(".pureshot"),
    }
}

/// 返回配置文件路径：配置目录下的 `config.toml`。
pub fn config_path() -> PathBuf {
    app_support_dir().join(CONFIG_FILE_NAME)
}

/// 读取整个文本文件。
pub fn read_text(path: &Path) -> io::Result<String> {
    fs::read_to_string(path)
}

/// 原子写入文本：先写同目录临时文件，再用 rename 覆盖目标文件。
///
/// 父目录不存在时会自动创建。rename 在同一文件系统内是原子替换，
/// 写入过程中崩溃最多留下临时文件，不会产生半截配置。
// 壳层尚无保存入口，暂由单元测试覆盖；接入保存流程后删除该 allow。
#[allow(dead_code)]
pub fn write_text_atomic(path: &Path, contents: &str) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    fs::create_dir_all(parent)?;

    let file_name = path
        .file_name()
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    // 同目录临时文件：进程号 + 进程内自增序号，避免同一进程并发写入互相覆盖。
    let temp_name = format!(
        ".{}.{}.{}.tmp",
        file_name.to_string_lossy(),
        std::process::id(),
        next_temp_seq()
    );
    let temp_path = parent.join(temp_name);

    fs::write(&temp_path, contents)?;
    match fs::rename(&temp_path, path) {
        Ok(()) => Ok(()),
        Err(err) => {
            // rename 失败时清理临时文件，避免残留。
            let _ = fs::remove_file(&temp_path);
            Err(err)
        }
    }
}

/// 迁移旧配置：旧文件存在且新配置文件不存在时复制过去。
///
/// 返回是否发生了迁移。复制而非移动，保留旧文件便于回退。
// 壳层尚未调用迁移入口，暂由单元测试覆盖；接入旧配置迁移后删除该 allow。
#[allow(dead_code)]
pub fn migrate_legacy(legacy: &Path) -> io::Result<bool> {
    migrate_to(legacy, &config_path())
}

/// 迁移的实际实现，目标路径可注入，便于测试不触碰真实用户目录。
fn migrate_to(legacy: &Path, target: &Path) -> io::Result<bool> {
    if !legacy.is_file() || target.exists() {
        return Ok(false);
    }
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::copy(legacy, target)?;
    Ok(true)
}

/// 进程内临时文件序号。
static TEMP_SEQ: AtomicU64 = AtomicU64::new(0);

fn next_temp_seq() -> u64 {
    TEMP_SEQ.fetch_add(1, Ordering::Relaxed)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 测试用唯一临时目录，Drop 时递归清理。
    struct TestDir(PathBuf);

    impl TestDir {
        fn new(tag: &str) -> Self {
            static TEST_SEQ: AtomicU64 = AtomicU64::new(0);
            let path = env::temp_dir().join(format!(
                "pureshot-config-test-{}-{}-{}",
                std::process::id(),
                TEST_SEQ.fetch_add(1, Ordering::Relaxed),
                tag
            ));
            fs::create_dir_all(&path).expect("创建测试临时目录失败");
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn paths_point_into_application_support() {
        let dir = app_support_dir();
        let home_available = env::var_os("HOME").is_some_and(|home| !home.is_empty());
        if home_available {
            let suffix = Path::new("Library")
                .join("Application Support")
                .join(APP_DIR_NAME);
            assert!(
                dir.ends_with(&suffix),
                "配置目录应以 Application Support/PureShot 结尾，实际为 {dir:?}"
            );
        } else {
            assert_eq!(dir, PathBuf::from(".pureshot"));
        }

        let config = config_path();
        assert_eq!(config, dir.join(CONFIG_FILE_NAME));
        assert_eq!(
            config.file_name().map(|name| name.to_string_lossy()),
            Some(CONFIG_FILE_NAME.into())
        );
    }

    #[test]
    fn atomic_write_creates_parent_and_replaces_content() {
        let dir = TestDir::new("atomic");
        // 目标父目录不存在，写入时应自动创建。
        let target = dir.path().join("nested").join(CONFIG_FILE_NAME);

        write_text_atomic(&target, "a = 1\n").expect("首次写入失败");
        assert_eq!(read_text(&target).expect("读回失败"), "a = 1\n");

        write_text_atomic(&target, "a = 2\n").expect("覆盖写入失败");
        assert_eq!(read_text(&target).expect("读回失败"), "a = 2\n");

        // 临时文件应已被 rename 掉，目录中只剩目标文件。
        let mut names: Vec<String> = fs::read_dir(target.parent().unwrap())
            .expect("读取目录失败")
            .map(|entry| {
                entry
                    .expect("目录项失败")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        assert_eq!(names, vec![CONFIG_FILE_NAME.to_string()]);
    }

    #[test]
    fn read_missing_file_reports_not_found() {
        let dir = TestDir::new("missing");
        let err = read_text(&dir.path().join("absent.toml")).expect_err("缺失文件不应读取成功");
        assert_eq!(err.kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn migrate_copies_only_when_target_absent() {
        let dir = TestDir::new("migrate");
        let legacy = dir.path().join("legacy.toml");
        fs::write(&legacy, "old = true\n").expect("写入旧配置失败");

        let target = dir.path().join("store").join(CONFIG_FILE_NAME);
        assert!(migrate_to(&legacy, &target).expect("迁移失败"));
        assert_eq!(read_text(&target).unwrap(), "old = true\n");

        // 目标已存在：不再迁移，也不覆盖已有内容。
        fs::write(&target, "new = true\n").expect("写入新配置失败");
        assert!(!migrate_to(&legacy, &target).expect("迁移失败"));
        assert_eq!(read_text(&target).unwrap(), "new = true\n");

        // 旧文件不存在：直接返回未迁移，不创建目标。
        let absent_target = dir.path().join("store2").join(CONFIG_FILE_NAME);
        assert!(!migrate_to(&dir.path().join("absent.toml"), &absent_target).unwrap());
        assert!(!absent_target.exists());
    }

    #[test]
    fn migrate_legacy_ignores_missing_file() {
        let dir = TestDir::new("migrate-public");
        // 旧文件缺失时提前返回，不会写入真实用户配置目录。
        assert!(!migrate_legacy(&dir.path().join("absent.toml")).unwrap());
    }
}
