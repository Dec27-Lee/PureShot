//! 设置中心模态文件/目录对话框与数据目录切换。

use std::path::PathBuf;

use pureshot_platform::{pick_file_dialog, pick_folder_dialog, save_file_dialog};
use tracing::{error, info};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Gdi::InvalidateRect;

use crate::config::{apply_auto_start, AppConfig, DataDirSwitchOutcome};

use super::state::{path_field_mut, persist_config, set_notice, PathField, SettingsState};
use crate::toast::ToastTone;

use super::SETTINGS_WIN;

pub(super) enum ModalDialogAction {
    BrowseFolder {
        field: PathField,
        title: &'static str,
        initial: Option<PathBuf>,
    },
    BrowseFile {
        field: PathField,
        title: &'static str,
        filter: &'static str,
        initial: Option<PathBuf>,
    },
    BrowseDataDir {
        initial: Option<PathBuf>,
    },
    ResetDataDir,
    ExportConfig {
        toml: String,
    },
    ImportConfig,
    ExportLog {
        config: Box<AppConfig>,
    },
}

/// 在释放 `SETTINGS_WIN` 借用后执行模态系统文件/目录对话框，彻底规避嵌套消息循环重入 panic。
pub(super) fn run_modal_dialog(hwnd: HWND, action: ModalDialogAction) {
    match action {
        ModalDialogAction::BrowseFolder {
            field,
            title,
            initial,
        } => {
            let Some(chosen) = pick_folder_dialog(hwnd, title, initial.as_deref()) else {
                return;
            };
            let path_str = chosen.to_string_lossy().into_owned();
            SETTINGS_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    *path_field_mut(&mut st.config, field) = path_str;
                    persist_config(st, "目录路径已更新", false);
                    unsafe {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
        }
        ModalDialogAction::BrowseFile {
            field,
            title,
            filter,
            initial,
        } => {
            let Some(chosen) = pick_file_dialog(hwnd, title, filter, initial.as_deref()) else {
                return;
            };
            let path_str = chosen.to_string_lossy().into_owned();
            SETTINGS_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    *path_field_mut(&mut st.config, field) = path_str;
                    persist_config(st, "文件路径已更新", false);
                    unsafe {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
        }
        ModalDialogAction::BrowseDataDir { initial } => {
            let Some(chosen) = pick_folder_dialog(
                hwnd,
                "选择程序配置与数据目录（存放配置、截图历史与日志）",
                initial.as_deref(),
            ) else {
                return;
            };
            switch_data_dir(hwnd, Some(chosen.as_path()));
        }
        ModalDialogAction::ResetDataDir => {
            switch_data_dir(hwnd, None);
        }
        ModalDialogAction::ExportConfig { toml } => {
            let Some(dest) = save_file_dialog(
                hwnd,
                "导出配置文件",
                "TOML 配置文件 (*.toml)\0*.toml\0所有文件 (*.*)\0*.*\0\0",
                "toml",
                "PureShot_config.toml",
                Some(&AppConfig::app_data_dir()),
            ) else {
                return;
            };
            let write_res = std::fs::write(&dest, toml);
            SETTINGS_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    match write_res {
                        Ok(()) => set_notice(st, ToastTone::Success, "配置文件已导出", true),
                        Err(err) => {
                            set_notice(st, ToastTone::Error, format!("导出失败：{err}"), true);
                        }
                    }
                    unsafe {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
        }
        ModalDialogAction::ImportConfig => {
            let Some(src) = pick_file_dialog(
                hwnd,
                "选择要导入的 PureShot 配置文件",
                "TOML 配置文件 (*.toml)\0*.toml\0所有文件 (*.*)\0*.*\0\0",
                Some(&AppConfig::app_data_dir()),
            ) else {
                return;
            };
            let read_res = std::fs::read_to_string(&src);
            SETTINGS_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    match read_res {
                        Ok(content) => {
                            st.config = import_config_preserving_secrets(&st.config, &content);
                            st.ai_test_status = None;
                            persist_imported_config(st, "配置文件已导入并生效");
                        }
                        Err(err) => {
                            set_notice(st, ToastTone::Error, format!("读取失败：{err}"), true);
                        }
                    }
                    unsafe {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
        }
        ModalDialogAction::ExportLog { config } => {
            let default_name = crate::logging::default_export_log_filename();
            let initial_dir = crate::logging::default_export_log_dir();
            let Some(dest) = save_file_dialog(
                hwnd,
                "导出诊断日志",
                "日志文件 (*.log)\0*.log\0文本文件 (*.txt)\0*.txt\0所有文件 (*.*)\0*.*\0\0",
                "log",
                &default_name,
                Some(&initial_dir),
            ) else {
                return;
            };
            let report = crate::logging::build_diagnostic_log(&config);
            let write_res = std::fs::write(&dest, report);
            SETTINGS_WIN.with(|slot| {
                if let Some(st) = slot.borrow_mut().as_mut() {
                    match write_res {
                        Ok(()) => set_notice(st, ToastTone::Success, "诊断日志已导出", true),
                        Err(err) => {
                            set_notice(st, ToastTone::Error, format!("导出日志失败：{err}"), true);
                        }
                    }
                    unsafe {
                        let _ = InvalidateRect(hwnd, None, false);
                    }
                }
            });
        }
    }
}

/// 导入配置时保留本机的两个 API Key。
///
/// 导出走 `to_toml_string_redacted()`，两个 Key 在文件里是空串；导入时若文件里
/// 的 Key 为空而本机非空，沿用本机值，避免「导出→导入」把自己的 Key 清空。
fn import_config_preserving_secrets(current: &AppConfig, content: &str) -> AppConfig {
    let mut imported = AppConfig::from_toml_str(content);
    if imported.ai_ocr_api_key.is_empty() {
        imported.ai_ocr_api_key.clone_from(&current.ai_ocr_api_key);
    }
    if imported.translate_api_key.is_empty() {
        imported
            .translate_api_key
            .clone_from(&current.translate_api_key);
    }
    imported
}

/// 导入后按导入值整体落盘。
///
/// 不能复用 `persist_config`：它走 `save_merging_record_prefs`，会用磁盘上由
/// 录屏浮窗写入的录屏偏好与目标语言覆盖刚导入的值，与「导入后立即生效」不符。
fn persist_imported_config(st: &mut SettingsState, notice: &str) {
    if let Err(err) = st.config.save() {
        error!("failed to save imported config: {err}");
        set_notice(st, ToastTone::Error, format!("保存配置失败：{err}"), true);
        return;
    }
    if let Err(err) = apply_auto_start(st.config.auto_start) {
        error!("failed to sync auto-start registry: {err}");
    }
    let (active, warning) = (st.on_saved)(st.config.clone());
    st.active_hotkeys = active;
    if let Some(warn_msg) = warning {
        set_notice(st, ToastTone::Error, warn_msg, true);
    } else {
        set_notice(st, ToastTone::Success, notice, true);
    }
    info!(notice, "imported config persisted");
}

fn switch_data_dir(hwnd: HWND, target: Option<&std::path::Path>) {
    let current = SETTINGS_WIN.with(|slot| slot.borrow().as_ref().map(|st| st.config.clone()));
    let Some(current) = current else {
        return;
    };
    let result = AppConfig::change_data_dir(&current, target);
    SETTINGS_WIN.with(|slot| {
        if let Some(st) = slot.borrow_mut().as_mut() {
            match result {
                Ok(DataDirSwitchOutcome::Unchanged) => {
                    set_notice(st, ToastTone::Success, "当前已使用该配置目录", true);
                }
                Ok(DataDirSwitchOutcome::Migrated(loaded)) => {
                    st.config = loaded;
                    let (active, warn_msg) = (st.on_saved)(st.config.clone());
                    st.active_hotkeys = active;
                    if let Some(w) = warn_msg {
                        set_notice(st, ToastTone::Error, w, true);
                    } else {
                        set_notice(
                            st,
                            ToastTone::Success,
                            "已迁移配置、截图历史与日志到新目录",
                            true,
                        );
                    }
                }
                Ok(DataDirSwitchOutcome::SwitchedExisting(loaded)) => {
                    st.config = loaded;
                    let (active, warn_msg) = (st.on_saved)(st.config.clone());
                    st.active_hotkeys = active;
                    if let Some(w) = warn_msg {
                        set_notice(st, ToastTone::Error, w, true);
                    } else {
                        set_notice(st, ToastTone::Success, "已切换至目标目录中的已有配置", true);
                    }
                }
                Err(err) => {
                    set_notice(st, ToastTone::Error, err, true);
                }
            }
            unsafe {
                let _ = InvalidateRect(hwnd, None, false);
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config_with_keys(ocr_key: &str, translate_key: &str) -> AppConfig {
        AppConfig {
            ai_ocr_api_key: ocr_key.to_string(),
            translate_api_key: translate_key.to_string(),
            ..AppConfig::default()
        }
    }

    #[test]
    fn import_keeps_local_api_keys_when_file_redacted() {
        let local = config_with_keys("local-ocr-key", "local-translate-key");
        let redacted = local.to_toml_string_redacted();
        assert!(redacted.contains("ai_ocr_api_key = \"\""));
        assert!(redacted.contains("translate_api_key = \"\""));

        let imported = import_config_preserving_secrets(&local, &redacted);
        assert_eq!(imported.ai_ocr_api_key, "local-ocr-key");
        assert_eq!(imported.translate_api_key, "local-translate-key");
        // 非 Key 字段仍按文件内容生效。
        assert_eq!(imported, local);

        // 文件里非 Key 字段与本地不同时，导入值优先。
        let file = AppConfig {
            file_prefix: "Imported".to_string(),
            ..AppConfig::default()
        };
        let imported = import_config_preserving_secrets(&local, &file.to_toml_string());
        assert_eq!(imported.file_prefix, "Imported");
        assert_eq!(imported.ai_ocr_api_key, "local-ocr-key");
        assert_eq!(imported.translate_api_key, "local-translate-key");
    }

    #[test]
    fn import_overrides_local_api_keys_when_file_has_values() {
        let local = config_with_keys("local-ocr-key", "local-translate-key");
        let file = config_with_keys("file-ocr-key", "file-translate-key");

        let imported = import_config_preserving_secrets(&local, &file.to_toml_string());
        assert_eq!(imported.ai_ocr_api_key, "file-ocr-key");
        assert_eq!(imported.translate_api_key, "file-translate-key");
    }
}
