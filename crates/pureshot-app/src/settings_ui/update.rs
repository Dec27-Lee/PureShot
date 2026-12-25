//! 更新检查、下载安装事件轮询与状态同步。

use std::sync::mpsc;

use tracing::error;
use windows::Win32::Foundation::{HWND, LRESULT};
use windows::Win32::Graphics::Gdi::InvalidateRect;
use windows::Win32::UI::WindowsAndMessaging::{KillTimer, PostQuitMessage, SetTimer};

use crate::toast::{show_message_for_window, ToastTone};
use crate::updater::{
    cached_available_update, check_latest_release, download_and_install,
    sync_cached_from_check_result, DownloadProgress, ReleaseCheck, UpdateCheckResult, UpdateSource,
    UpdateSourcePref,
};

use super::state::SettingsState;
use super::{notify_controller_update_state, SETTINGS_WIN, TIMER_UPDATE};

pub(super) enum UpdateEvent {
    Checked(ReleaseCheck),
    Progress(DownloadProgress),
    Installed(Result<(), String>),
}

pub(super) fn sync_cached_update_into_state(st: &mut SettingsState) {
    if st.update_checking || st.update_installing {
        return;
    }
    if !st.config.auto_check_update {
        st.update_available = None;
        return;
    }
    if let Some(info) = cached_available_update() {
        if crate::update_schedule::should_suppress_version(&st.config.skipped_version, &info.latest)
        {
            st.update_available = None;
            return;
        }
        st.update_available = Some((info.latest.clone(), info.source));
        if st.update_status.is_none() {
            st.update_status = Some((
                true,
                format!(
                    "发现新版本 {}（{}），点击右侧按钮一键更新",
                    info.latest,
                    info.source.label()
                ),
                Some(info.url),
            ));
        }
    }
}

/// “检查更新”只呈现结果；已发现版本时，用户点击“立即更新”才下载安装。
pub(super) fn start_check_or_install_update(hwnd: HWND, st: &mut SettingsState) {
    if st.update_checking || st.update_installing {
        return;
    }
    let pref = UpdateSourcePref::from_key(&st.config.update_source);
    let desired_source = match pref {
        UpdateSourcePref::GitHub => UpdateSource::GitHub,
    };

    if let Some((tag, source)) = st.update_available.clone() {
        if source == desired_source {
            st.update_installing = true;
            st.download_progress = None;
            st.update_status = Some((
                true,
                format!("正在通过 {} 下载新版本 {tag}...", source.label()),
                None,
            ));
            let (tx, rx) = mpsc::channel();
            st.update_events = Some(rx);
            unsafe {
                let _ = SetTimer(hwnd, TIMER_UPDATE, 150, None);
            }
            std::thread::spawn(move || {
                let result = download_and_install(&tag, source, &mut |p| {
                    let _ = tx.send(UpdateEvent::Progress(p));
                });
                let _ = tx.send(UpdateEvent::Installed(result));
            });
            return;
        }
    }

    st.update_checking = true;
    st.update_installing = false;
    st.update_status = Some((true, "正在检查新版本...".into(), None));
    st.update_available = None;
    st.download_progress = None;
    let (tx, rx) = mpsc::channel();
    st.update_events = Some(rx);
    unsafe {
        let _ = SetTimer(hwnd, TIMER_UPDATE, 150, None);
    }
    std::thread::spawn(move || {
        let check = check_latest_release(pref);
        let _ = tx.send(UpdateEvent::Checked(check));
    });
}

pub(super) unsafe fn poll_update_events(hwnd: HWND) -> LRESULT {
    let mut installed = false;
    let mut state_changed = false;
    let mut toast: Option<(String, ToastTone)> = None;
    SETTINGS_WIN.with(|slot| {
        if let Some(st) = slot.borrow_mut().as_mut() {
            let mut finished = false;
            // 先收集事件、释放 rx 对 st 的借用，事件处理里才能写入通知与配置。
            let events: Vec<UpdateEvent> = st
                .update_events
                .as_ref()
                .map(|rx| rx.try_iter().collect())
                .unwrap_or_default();
            for event in events {
                match event {
                    UpdateEvent::Checked(check) => {
                        st.config.record_update_check(&check, false);
                        sync_cached_from_check_result(&check.result);
                        if let Err(error) = st.config.save_merging_record_prefs() {
                            error!(%error, "failed to save manual update check");
                        }
                        (st.active_hotkeys, _) = (st.on_saved)(st.config.clone());
                        let res = check.result;
                        finished = true;
                        state_changed = true;
                        st.update_checking = false;
                        st.update_available = None;
                        let (status, tone) = match res {
                            UpdateCheckResult::UpToDate { current, source } => (
                                (
                                    true,
                                    format!("已是最新版本 v{current}（{}）", source.label()),
                                    None,
                                ),
                                ToastTone::Success,
                            ),
                            UpdateCheckResult::UpdateAvailable {
                                current,
                                latest,
                                url,
                                source,
                            } => {
                                st.update_available = Some((latest.clone(), source));
                                (
                                    (
                                        true,
                                        format!("发现新版本 {latest}（当前 v{current}）"),
                                        Some(url),
                                    ),
                                    ToastTone::Info,
                                )
                            }
                            UpdateCheckResult::NoReleasePublished { current } => (
                                (
                                    true,
                                    format!("暂未发布线上 Release（当前 v{current}）"),
                                    None,
                                ),
                                ToastTone::Info,
                            ),
                            UpdateCheckResult::NotModified => {
                                ((true, "更新清单未变化".into(), None), ToastTone::Info)
                            }
                            UpdateCheckResult::Failed(err) => {
                                ((false, err, None), ToastTone::Error)
                            }
                        };
                        toast = Some((status.1.clone(), tone));
                        st.update_status = Some(status);
                    }
                    UpdateEvent::Progress(p) => {
                        st.download_progress = Some(p);
                        let tag_prefix = st
                            .update_available
                            .as_ref()
                            .map(|(tag, _)| format!("正在更新至 {tag}："))
                            .unwrap_or_else(|| "正在下载并校验：".to_string());
                        let message = match p.total {
                            Some(total) => format!(
                                "{tag_prefix}{}%",
                                (p.received.saturating_mul(100) / total.max(1)).min(100)
                            ),
                            None => {
                                format!("{tag_prefix}{} MB", p.received / (1024 * 1024))
                            }
                        };
                        st.update_status = Some((
                            true,
                            message,
                            st.update_status.as_ref().and_then(|s| s.2.clone()),
                        ));
                    }
                    UpdateEvent::Installed(Ok(())) => {
                        installed = true;
                        finished = true;
                    }
                    UpdateEvent::Installed(Err(err)) => {
                        let message = format!("更新失败：{err}");
                        toast = Some((message.clone(), ToastTone::Error));
                        st.update_status = Some((false, message, None));
                        finished = true;
                    }
                }
            }
            if finished {
                st.update_checking = false;
                st.update_installing = false;
                st.update_events = None;
                let _ = KillTimer(hwnd, TIMER_UPDATE);
            }
            let _ = InvalidateRect(hwnd, None, false);
        }
    });
    if let Some((message, tone)) = toast {
        show_message_for_window(hwnd, message, tone);
    }
    if state_changed {
        notify_controller_update_state();
    }
    if installed {
        PostQuitMessage(0);
    }
    LRESULT(0)
}
