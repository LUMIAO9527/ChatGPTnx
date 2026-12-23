use crate::account_switch::SwitchFailure;
use nx_continuation::{machine::State, store::ContinuationStore};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchNotice {
    Switching,
    Relaying,
    Switched,
    AlreadyCurrent,
    Failed(&'static str),
    Resuming,
    Resumed,
    ResumeNeedsReview,
}

pub type SwitchNoticeSink = Arc<dyn Fn(SwitchNotice, &str) + Send + Sync>;

impl SwitchNotice {
    pub fn text(self) -> &'static str {
        match self {
            Self::Switching => "正在切换账号…",
            Self::Relaying => "额度已用完，正在切换账号…",
            Self::Switched => "账号已切换",
            Self::AlreadyCurrent => "已是当前账号",
            Self::Failed(message) => message,
            Self::Resuming => "账号已切换，正在接续任务…",
            Self::Resumed => "任务已接续",
            Self::ResumeNeedsReview => "任务接续待确认",
        }
    }
}

pub(super) fn failure_message(failure: &SwitchFailure) -> &'static str {
    if failure.recovery_needed {
        return "切换未完成，请先恢复账号";
    }
    match failure.code {
        "invalid_target" | "target_missing" | "target_unreadable" | "expected_target_mismatch" => {
            "目标账号凭据不可用，请重新登录"
        }
        "lock_busy" => "账号正在使用，请稍后重试",
        "desktop_busy" => "桌面端仍有任务，稍后切换",
        "trigger_changed" | "auth_changed" | "quota_expired" => "状态已变化，切换已取消",
        "desktop_restart_failed" => "桌面端未能重启，切换未完成",
        "stop_failed" => "桌面端未能退出，切换未完成",
        _ => "账号切换未完成",
    }
}

pub(super) fn continuation_notice(
    ledger: &ContinuationStore,
    operation: &str,
) -> Option<SwitchNotice> {
    let mut waiting = false;
    let mut review = false;
    let mut started = false;
    for attempt in ledger
        .attempts()
        .filter(|a| a.action().expected.switch_operation.as_deref() == Some(operation))
    {
        match attempt.state() {
            State::Started | State::SameTurnResumed | State::Finished => started = true,
            State::Blocked | State::TurnFailed => review = true,
            State::Superseded | State::Cancelled => {}
            _ => waiting = true,
        }
    }
    if !waiting && !review && !started {
        for row in ledger
            .work_rows()
            .iter()
            .filter(|r| r.str_at("operation_id") == Some(operation))
        {
            match row.str_at("state") {
                Some("queued" | "sending" | "awaiting_start") => waiting = true,
                Some("blocked" | "failed" | "uncertain") => review = true,
                Some("done") if row.str_at("linked").is_some() => started = true,
                _ => {}
            }
        }
    }
    if waiting {
        Some(SwitchNotice::Resuming)
    } else if review {
        Some(SwitchNotice::ResumeNeedsReview)
    } else if started {
        Some(SwitchNotice::Resumed)
    } else {
        None
    }
}
