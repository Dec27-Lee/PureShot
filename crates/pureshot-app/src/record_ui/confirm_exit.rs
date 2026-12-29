//! 录制中误触退出的二次确认状态机（纯逻辑，可单测）。
//!
//! 规则：开启 `confirm_exit_shortcut` 且处于正在录制（含暂停）阶段时，首次 Esc / 取消
//! 只进入 2 秒等待确认窗口并显示提示；窗口内再次触发才真正结束录制；超时自动清除状态。
//! 开关关闭或非录制阶段保持原有立即响应行为。

use std::time::{Duration, Instant};

/// 二次确认有效窗口。
pub(super) const CONFIRM_EXIT_WINDOW: Duration = Duration::from_secs(2);

/// 触发退出确认的入口（仅影响提示文案与命中判定记录）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExitTrigger {
    Esc,
    Cancel,
}

impl ExitTrigger {
    /// 显示在录屏工具栏提示气泡中的文案。
    pub(super) const fn hint(self) -> &'static str {
        match self {
            Self::Esc => "再按一次 Esc 结束录制（2 秒内有效）",
            Self::Cancel => "再点一次取消结束录制（2 秒内有效）",
        }
    }
}

/// 一次退出请求的处理结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ConfirmExitOutcome {
    /// 配置关闭或不在录制阶段：立即执行原有退出/取消动作。
    Proceed,
    /// 首次触发：进入 2 秒等待确认窗口，不执行退出。
    Armed(ExitTrigger),
    /// 窗口内再次触发：确认通过，真正执行退出/取消。
    Confirmed(ExitTrigger),
}

/// 录制退出二次确认状态机。
#[derive(Debug, Default)]
pub(super) struct ExitConfirmState {
    /// `(deadline, trigger)`：等待二次确认的截止时间与首次触发入口。
    armed: Option<(Instant, ExitTrigger)>,
}

impl ExitConfirmState {
    /// 当前是否处于有效等待窗口内；若已超时则顺带清除状态。
    #[cfg(test)]
    pub(super) fn is_armed(&mut self, now: Instant) -> bool {
        self.armed_trigger(now).is_some()
    }

    /// 有效等待窗口内返回首次触发入口；超时会清除状态并返回 `None`。
    pub(super) fn armed_trigger(&mut self, now: Instant) -> Option<ExitTrigger> {
        match self.armed {
            Some((deadline, trigger)) if now <= deadline => Some(trigger),
            Some(_) => {
                self.armed = None;
                None
            }
            None => None,
        }
    }

    /// 清除等待确认状态（录制开始/停止、手动结束等）。
    pub(super) fn clear(&mut self) {
        self.armed = None;
    }

    /// 处理一次退出/取消请求：
    /// - `confirm_enabled == false` 或 `has_recording == false`：直接执行（`Proceed`）；
    /// - 首次触发：记录截止时间并返回 `Armed`；
    /// - 截止时间（含）内再次触发：清除状态并返回 `Confirmed`；
    /// - 超过截止时间后再触发：视为新的首次触发，返回 `Armed`。
    pub(super) fn request(
        &mut self,
        confirm_enabled: bool,
        has_recording: bool,
        trigger: ExitTrigger,
        now: Instant,
    ) -> ConfirmExitOutcome {
        if !confirm_enabled || !has_recording {
            self.armed = None;
            return ConfirmExitOutcome::Proceed;
        }
        if let Some((deadline, _)) = self.armed {
            if now <= deadline {
                self.armed = None;
                return ConfirmExitOutcome::Confirmed(trigger);
            }
        }
        self.armed = Some((now + CONFIRM_EXIT_WINDOW, trigger));
        ConfirmExitOutcome::Armed(trigger)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disabled_confirm_exits_immediately_even_while_recording() {
        let mut state = ExitConfirmState::default();
        let t0 = Instant::now();
        assert_eq!(
            state.request(false, true, ExitTrigger::Esc, t0),
            ConfirmExitOutcome::Proceed
        );
        assert!(!state.is_armed(t0));
        // 关闭开关时取消按钮同样立即执行。
        assert_eq!(
            state.request(false, true, ExitTrigger::Cancel, t0),
            ConfirmExitOutcome::Proceed
        );
    }

    #[test]
    fn non_recording_states_exit_immediately() {
        let mut state = ExitConfirmState::default();
        let t0 = Instant::now();
        // 空闲/倒计时阶段没有有效录制内容，无需确认。
        assert_eq!(
            state.request(true, false, ExitTrigger::Esc, t0),
            ConfirmExitOutcome::Proceed
        );
        assert!(!state.is_armed(t0));
        assert_eq!(
            state.request(true, false, ExitTrigger::Cancel, t0),
            ConfirmExitOutcome::Proceed
        );
    }

    #[test]
    fn first_trigger_arms_then_second_within_window_confirms() {
        let mut state = ExitConfirmState::default();
        let t0 = Instant::now();
        assert_eq!(
            state.request(true, true, ExitTrigger::Esc, t0),
            ConfirmExitOutcome::Armed(ExitTrigger::Esc)
        );
        assert!(state.is_armed(t0));
        assert_eq!(state.armed_trigger(t0), Some(ExitTrigger::Esc));

        let second = t0 + Duration::from_millis(1_900);
        assert_eq!(
            state.request(true, true, ExitTrigger::Esc, second),
            ConfirmExitOutcome::Confirmed(ExitTrigger::Esc)
        );
        // 确认后状态清除，下一次请求重新进入等待。
        assert!(!state.is_armed(second));
        assert_eq!(
            state.request(
                true,
                true,
                ExitTrigger::Esc,
                second + Duration::from_millis(100)
            ),
            ConfirmExitOutcome::Armed(ExitTrigger::Esc)
        );
    }

    #[test]
    fn second_trigger_at_exact_deadline_confirms() {
        let mut state = ExitConfirmState::default();
        let t0 = Instant::now();
        assert_eq!(
            state.request(true, true, ExitTrigger::Cancel, t0),
            ConfirmExitOutcome::Armed(ExitTrigger::Cancel)
        );
        // 2 秒窗口包含截止时刻本身。
        assert_eq!(
            state.request(true, true, ExitTrigger::Esc, t0 + CONFIRM_EXIT_WINDOW),
            ConfirmExitOutcome::Confirmed(ExitTrigger::Esc)
        );
    }

    #[test]
    fn cancelled_button_and_escape_share_the_same_window() {
        let mut state = ExitConfirmState::default();
        let t0 = Instant::now();
        // 点击取消按钮首次进入等待，随后按 Esc 视为二次确认。
        assert_eq!(
            state.request(true, true, ExitTrigger::Cancel, t0),
            ConfirmExitOutcome::Armed(ExitTrigger::Cancel)
        );
        assert_eq!(
            state.request(
                true,
                true,
                ExitTrigger::Esc,
                t0 + Duration::from_millis(500)
            ),
            ConfirmExitOutcome::Confirmed(ExitTrigger::Esc)
        );
    }

    #[test]
    fn timeout_clears_armed_state_and_requires_fresh_confirmation() {
        let mut state = ExitConfirmState::default();
        let t0 = Instant::now();
        assert_eq!(
            state.request(true, true, ExitTrigger::Esc, t0),
            ConfirmExitOutcome::Armed(ExitTrigger::Esc)
        );
        let just_inside = t0 + Duration::from_millis(2_000);
        assert!(state.is_armed(just_inside));
        let expired = t0 + Duration::from_millis(2_001);
        assert!(!state.is_armed(expired), "超过 2 秒后应自动清除等待状态");
        assert_eq!(state.armed_trigger(expired), None);

        // 超时后再按等同于新的首次触发，而不是确认。
        assert_eq!(
            state.request(true, true, ExitTrigger::Esc, expired),
            ConfirmExitOutcome::Armed(ExitTrigger::Esc)
        );
        assert_eq!(
            state.armed_trigger(expired),
            Some(ExitTrigger::Esc),
            "重新进入等待窗口后应能再次显示提示"
        );
    }

    #[test]
    fn expired_trigger_does_not_confirm_and_restarts_window() {
        let mut state = ExitConfirmState::default();
        let t0 = Instant::now();
        assert_eq!(
            state.request(true, true, ExitTrigger::Esc, t0),
            ConfirmExitOutcome::Armed(ExitTrigger::Esc)
        );
        let after_window = t0 + CONFIRM_EXIT_WINDOW + Duration::from_millis(1);
        assert_eq!(
            state.request(true, true, ExitTrigger::Esc, after_window),
            ConfirmExitOutcome::Armed(ExitTrigger::Esc)
        );
        assert_eq!(
            state.armed_trigger(after_window + Duration::from_millis(1)),
            Some(ExitTrigger::Esc)
        );
        assert_eq!(
            state.request(
                true,
                true,
                ExitTrigger::Esc,
                after_window + Duration::from_millis(1)
            ),
            ConfirmExitOutcome::Confirmed(ExitTrigger::Esc)
        );
    }

    #[test]
    fn clear_resets_window() {
        let mut state = ExitConfirmState::default();
        let t0 = Instant::now();
        assert_eq!(
            state.request(true, true, ExitTrigger::Esc, t0),
            ConfirmExitOutcome::Armed(ExitTrigger::Esc)
        );
        state.clear();
        assert!(!state.is_armed(t0));
        assert_eq!(
            state.request(
                true,
                true,
                ExitTrigger::Esc,
                t0 + Duration::from_millis(200)
            ),
            ConfirmExitOutcome::Armed(ExitTrigger::Esc)
        );
    }

    #[test]
    fn hint_texts_mention_esc_cancel_and_two_second_window() {
        assert_eq!(
            ExitTrigger::Esc.hint(),
            "再按一次 Esc 结束录制（2 秒内有效）"
        );
        assert!(ExitTrigger::Esc.hint().contains("Esc"));
        assert!(ExitTrigger::Cancel.hint().contains("取消"));
        assert!(ExitTrigger::Cancel.hint().contains("2 秒内有效"));
        assert_eq!(CONFIRM_EXIT_WINDOW, Duration::from_secs(2));
    }
}
