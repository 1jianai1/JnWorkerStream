//! 注入会话状态：会话 id、phase、committed、统计与取消集合。
//!
//! Phase 1 是 **Final-only**：一次 PTT = 一个 `session_id`，只有 `Final` 会推进
//! `committed`。`provisional` 字段保留给 Phase 3，当前始终为空。
//!
//! 规则（`docs/text-injection-engine.md` §2.3）：
//!
//! - `committed` 永不回退；
//! - 取消或过期的 `session_id` 不能再注入；
//! - 注入失败不清空 `committed`，只记录错误。

use std::collections::HashSet;

use crate::InjectMode;

/// 注入会话阶段（对应 `injection-status.phase`）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InjectionPhase {
    Idle,
    Listening,
    Injecting,
    Failed,
}

impl InjectionPhase {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Idle => "idle",
            Self::Listening => "listening",
            Self::Injecting => "injecting",
            Self::Failed => "failed",
        }
    }
}

/// 对外的注入状态快照（Tauri `get_injection_status` / CoreEvent 用）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InjectionStatus {
    pub session_id: u64,
    pub phase: InjectionPhase,
    pub mode: InjectMode,
    pub committed_len: usize,
    pub provisional_len: usize,
    pub target: Option<isize>,
    pub target_title: Option<String>,
    pub last_error: Option<String>,
    pub injected_chars: u64,
    pub dropped: u64,
    pub uipi_suspected: bool,
}

impl Default for InjectionStatus {
    fn default() -> Self {
        Self {
            session_id: 0,
            phase: InjectionPhase::Idle,
            mode: InjectMode::Auto,
            committed_len: 0,
            provisional_len: 0,
            target: None,
            target_title: None,
            last_error: None,
            injected_chars: 0,
            dropped: 0,
            uipi_suspected: false,
        }
    }
}

/// Actor 内部状态机（不跨线程共享，由 Actor 线程独占）。
#[derive(Debug)]
pub struct InjectionState {
    session_id: u64,
    phase: InjectionPhase,
    mode: InjectMode,
    committed: String,
    provisional: String,
    target: Option<isize>,
    target_title: Option<String>,
    last_error: Option<String>,
    injected_chars: u64,
    dropped: u64,
    uipi_suspected: bool,
    cancelled: HashSet<u64>,
}

impl InjectionState {
    pub fn new(mode: InjectMode) -> Self {
        Self {
            session_id: 0,
            phase: InjectionPhase::Idle,
            mode,
            committed: String::new(),
            provisional: String::new(),
            target: None,
            target_title: None,
            last_error: None,
            injected_chars: 0,
            dropped: 0,
            uipi_suspected: false,
            cancelled: HashSet::new(),
        }
    }

    pub fn status(&self) -> InjectionStatus {
        InjectionStatus {
            session_id: self.session_id,
            phase: self.phase,
            mode: self.mode,
            committed_len: self.committed.chars().count(),
            provisional_len: self.provisional.chars().count(),
            target: self.target,
            target_title: self.target_title.clone(),
            last_error: self.last_error.clone(),
            injected_chars: self.injected_chars,
            dropped: self.dropped,
            uipi_suspected: self.uipi_suspected,
        }
    }

    pub fn mode(&self) -> InjectMode {
        self.mode
    }

    pub fn set_mode(&mut self, mode: InjectMode) {
        self.mode = mode;
    }

    pub fn target(&self) -> Option<isize> {
        self.target
    }

    /// `Start`：新会话开始（PTT 按下）。
    pub fn begin(&mut self, session_id: u64, target: Option<isize>, target_title: Option<String>) {
        self.session_id = session_id;
        self.phase = InjectionPhase::Listening;
        self.committed.clear();
        self.provisional.clear();
        self.target = target;
        self.target_title = target_title;
        self.last_error = None;
        self.cancelled.remove(&session_id);
    }

    /// `Cancel`：同 `session_id` 后续消息（含已在队列里的）一律丢弃。
    pub fn cancel(&mut self, session_id: u64) {
        self.cancelled.insert(session_id);
        if session_id == self.session_id {
            self.phase = InjectionPhase::Idle;
            self.provisional.clear();
        }
    }

    pub fn is_cancelled(&self, session_id: u64) -> bool {
        self.cancelled.contains(&session_id)
    }

    /// `Final` 是否仍可注入；过期/取消的消息返回 `false` 并计入 `dropped`。
    pub fn accept_final(&mut self, session_id: u64) -> bool {
        if session_id == self.session_id && !self.is_cancelled(session_id) {
            self.phase = InjectionPhase::Injecting;
            true
        } else {
            self.dropped += 1;
            false
        }
    }

    pub fn record_success(&mut self, text: &str) {
        self.committed.push_str(text);
        self.injected_chars += text.chars().count() as u64;
        self.phase = InjectionPhase::Idle;
        self.last_error = None;
    }

    pub fn record_failure(&mut self, message: &str) {
        if message.contains("UIPI") {
            self.uipi_suspected = true;
        }
        self.phase = InjectionPhase::Failed;
        self.last_error = Some(message.to_string());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn started() -> InjectionState {
        let mut state = InjectionState::new(InjectMode::Auto);
        state.begin(7, Some(0x10), Some("记事本".to_string()));
        state
    }

    #[test]
    fn start_moves_to_listening_and_remembers_target() {
        let state = started();
        let status = state.status();
        assert_eq!(status.phase, InjectionPhase::Listening);
        assert_eq!(status.session_id, 7);
        assert_eq!(status.target, Some(0x10));
        assert_eq!(status.target_title.as_deref(), Some("记事本"));
    }

    #[test]
    fn only_the_current_session_may_commit() {
        let mut state = started();
        assert!(state.accept_final(7));
        assert_eq!(state.status().phase, InjectionPhase::Injecting);
        // 过期的 seg_id 不能注入。
        assert!(!state.accept_final(6));
        assert_eq!(state.status().dropped, 1);
    }

    #[test]
    fn cancel_drops_queued_finals() {
        let mut state = started();
        state.cancel(7);
        assert!(!state.accept_final(7));
        assert_eq!(state.status().phase, InjectionPhase::Idle);
        assert_eq!(state.status().dropped, 1);
    }

    #[test]
    fn success_advances_committed_and_counts_chars() {
        let mut state = started();
        assert!(state.accept_final(7));
        state.record_success("你好ab");
        let status = state.status();
        assert_eq!(status.committed_len, 4);
        assert_eq!(status.injected_chars, 4);
        assert_eq!(status.phase, InjectionPhase::Idle);
        assert!(status.last_error.is_none());
    }

    #[test]
    fn failure_keeps_committed_and_flags_uipi() {
        let mut state = started();
        state.record_failure("UIPI 完整性不匹配：上位机=Low，目标=Medium");
        let status = state.status();
        assert_eq!(status.phase, InjectionPhase::Failed);
        assert_eq!(status.committed_len, 0);
        assert!(status.uipi_suspected);
        assert!(status.last_error.unwrap().contains("UIPI"));
    }

    #[test]
    fn a_new_session_resets_the_previous_one() {
        let mut state = started();
        state.record_success("旧文本");
        state.begin(8, None, None);
        let status = state.status();
        assert_eq!(status.session_id, 8);
        assert_eq!(status.committed_len, 0);
        assert_eq!(status.phase, InjectionPhase::Listening);
        assert_eq!(status.target, None);
    }
}
