use crate::account_switch::SwitchFailure;
use nx_continuation::{machine::State, store::ContinuationStore};
use std::{collections::HashSet, sync::Arc};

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
    let mut tracked = HashSet::new();
    for attempt in ledger
        .attempts()
        .filter(|a| a.action().expected.switch_operation.as_deref() == Some(operation))
    {
        let cut = &attempt.action().cut;
        tracked.insert((cut.target.provider_thread.as_str(), cut.old_turn.as_str()));
        match attempt.state() {
            State::Started | State::SameTurnResumed | State::Finished => started = true,
            State::Blocked | State::TurnFailed => review = true,
            State::Superseded | State::Cancelled => {}
            _ => waiting = true,
        }
    }
    for row in ledger.work_rows().iter().filter(|r| {
        r.str_at("operation_id") == Some(operation)
            || r.str_at("review_operation") == Some(operation)
    }) {
        let cut = row.str_at("thread_id").zip(row.str_at("turn_id"));
        // The attempt is authoritative for this exact turn. Other work for
        // the same switch still participates before it has an attempt.
        if cut.is_some_and(|key| tracked.contains(&key)) {
            continue;
        }
        match row.str_at("state") {
            Some("queued" | "sending" | "sent" | "awaiting_start" | "resuming") => waiting = true,
            Some("blocked" | "failed" | "uncertain") => review = true,
            Some("done") if row.str_at("linked").is_some() => started = true,
            _ => {}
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::continuation_exec::{self as exec, tests::Fixture};
    use nx_continuation::machine::{Attempt, Host};
    use nx_vault::json::Json;

    #[test]
    fn switch_notice_accounts_for_all_work_before_reporting_completion() {
        let fixture = Fixture::new(Host::CodexCli);
        let mut ledger = fixture.open();
        let reserved = fixture.reserve(&mut ledger).unwrap();
        let dispatching = exec::change(&mut ledger, &reserved, 12, Attempt::begin)
            .unwrap()
            .unwrap();
        let accepted = exec::admission(
            &mut ledger,
            &dispatching,
            12,
            Some("isolated-child"),
            None,
            false,
        )
        .unwrap()
        .unwrap();
        let started = exec::confirm(
            &mut ledger,
            &accepted,
            26,
            "cccccccc-1111-2222-3333-444444444444",
            &exec::StartedTurn {
                started_at: 25,
                ordinal: 2,
                finished: None,
            },
        )
        .unwrap()
        .unwrap();
        assert_eq!(started.state(), State::Started);
        assert_eq!(
            continuation_notice(&ledger, "switch-1"),
            Some(SwitchNotice::Resumed)
        );

        let other_thread = "eeeeeeee-1111-2222-3333-444444444444";
        let mut row = ledger.work_rows().into_iter().next().unwrap();
        row.set("thread_id", Json::from(other_thread));
        row.set(
            "turn_id",
            Json::from("ffffffff-1111-2222-3333-444444444444"),
        );
        for (state, notice) in [
            ("queued", SwitchNotice::Resuming),
            ("sending", SwitchNotice::Resuming),
            ("sent", SwitchNotice::Resuming),
            ("resuming", SwitchNotice::Resuming),
            ("awaiting_start", SwitchNotice::Resuming),
            ("blocked", SwitchNotice::ResumeNeedsReview),
            ("failed", SwitchNotice::ResumeNeedsReview),
            ("uncertain", SwitchNotice::ResumeNeedsReview),
            ("done", SwitchNotice::Resumed),
        ] {
            row.set("state", state.into());
            ledger
                .data
                .get_mut("work")
                .unwrap()
                .set(other_thread, row.clone());
            assert_eq!(continuation_notice(&ledger, "switch-1"), Some(notice));
        }
        // A review row linked to this switch still participates when another
        // task already has an established attempt.
        row.set("state", "blocked".into());
        row.set("operation_id", Json::from("switch-2"));
        row.set("review_operation", Json::from("switch-1"));
        ledger
            .data
            .get_mut("work")
            .unwrap()
            .set(other_thread, row.clone());
        assert_eq!(
            continuation_notice(&ledger, "switch-1"),
            Some(SwitchNotice::ResumeNeedsReview)
        );
        row.set("state", "queued".into());
        row.set("operation_id", "switch-2".into());
        row.set("review_operation", Json::Null);
        ledger.data.get_mut("work").unwrap().set(other_thread, row);
        assert_eq!(
            continuation_notice(&ledger, "switch-1"),
            Some(SwitchNotice::Resumed)
        );
    }
}
