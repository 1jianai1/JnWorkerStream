//! 事务会话：一条在途请求 + 队列 + 超时重发（同 seq）+ 事件去重与自动 ACK。
//!
//! 设计约束（`docs/device-config-bridge-plan.md` §3.2）：
//!
//! - **不阻塞**：由调用方周期 `tick()`，每次最多产出一帧待发；
//! - 重发**复用同一个 seq**（设备对 COMMIT 按 seq 去重，换 seq 会重复擦写 Flash）；
//! - 同一时刻只有 1 条在途请求（设备队列只有 8 深）；
//! - 收到 `KB_EVENT` 立即产出 ACK 帧，重复 seq 仍回 ACK，但只上报一次。

use std::collections::VecDeque;
use std::fmt;

use kb_protocol::{
    build_frame, Frame, FRAME_FLAG_ACK, FRAME_FLAG_RETRANSMIT, TYPE_KB_CFG_REQ, TYPE_KB_CFG_RSP,
    TYPE_KB_EVENT, TYPE_KB_EVENT_ACK,
};

use crate::codec::decode_event;
use crate::model::{DevCfgError, DeviceEvent, MsgHeader, Request};

/// 默认等待响应的超时（毫秒）。
pub const DEFAULT_TIMEOUT_MS: u64 = 200;
/// 默认最大重发次数。
pub const DEFAULT_MAX_RETRIES: u8 = 3;
/// 事件去重表深度。
const SEEN_EVENTS: usize = 64;

/// 请求最终失败的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailReason {
    /// 重发次数用尽仍无响应。
    Timeout,
    /// 链路断开（pending 与队列全部作废）。
    LinkDown,
}

impl fmt::Display for FailReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Timeout => write!(f, "设备未响应（已重发）"),
            Self::LinkDown => write!(f, "链路已断开"),
        }
    }
}

/// 会话产出的事件。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// 收到与请求同 seq 的 `KB_CFG_RSP`（含非 OK 状态，由上层解释）。
    Response {
        seq: u16,
        header: MsgHeader,
        body: Vec<u8>,
    },
    /// 请求重发用尽 / 链路断开。
    Failed {
        seq: u16,
        kind: u8,
        op: u8,
        slot: u16,
        reason: FailReason,
    },
    /// 收到行为事件（已自动生成 ACK，见 [`FrameOutcome::ack`]）。
    Event {
        seq: u16,
        event: DeviceEvent,
        /// 同一 seq 重发（只上报一次，但仍回 ACK）。
        duplicate: bool,
    },
}

/// 一次 `tick()` 的结果。
#[derive(Debug, Default)]
pub struct Tick {
    pub outcomes: Vec<Outcome>,
    /// 需要写进链路的完整帧字节（没有则 `None`）。
    pub tx: Option<Vec<u8>>,
}

/// 一次收帧的结果。
#[derive(Debug, Default)]
pub struct FrameOutcome {
    pub outcomes: Vec<Outcome>,
    /// 需要回给设备的 `KB_EVENT_ACK` 帧。
    pub ack: Option<Vec<u8>>,
}

#[derive(Debug)]
struct Queued {
    seq: u16,
    request: Request,
    payload: Vec<u8>,
}

#[derive(Debug)]
struct Pending {
    seq: u16,
    kind: u8,
    op: u8,
    slot: u16,
    payload: Vec<u8>,
    sent_at_ms: u64,
    retries: u8,
}

/// 配置事务会话（传输无关）。
#[derive(Debug)]
pub struct Session {
    next_seq: u16,
    pending: Option<Pending>,
    queue: VecDeque<Queued>,
    timeout_ms: u64,
    max_retries: u8,
    seen_events: VecDeque<u16>,
}

impl Default for Session {
    fn default() -> Self {
        Self::new(DEFAULT_TIMEOUT_MS, DEFAULT_MAX_RETRIES)
    }
}

impl Session {
    pub fn new(timeout_ms: u64, max_retries: u8) -> Self {
        Self {
            next_seq: 1,
            pending: None,
            queue: VecDeque::new(),
            timeout_ms: timeout_ms.max(1),
            max_retries,
            seen_events: VecDeque::with_capacity(SEEN_EVENTS),
        }
    }

    pub fn timeout_ms(&self) -> u64 {
        self.timeout_ms
    }

    pub fn set_timeout_ms(&mut self, timeout_ms: u64) {
        self.timeout_ms = timeout_ms.max(1);
    }

    pub fn max_retries(&self) -> u8 {
        self.max_retries
    }

    /// 排队一条请求，返回分配的 `seq`（该 seq 会用于重发与响应匹配）。
    pub fn enqueue(&mut self, request: Request) -> Result<u16, DevCfgError> {
        let payload = request.payload()?;
        let seq = self.alloc_seq();
        self.queue.push_back(Queued {
            seq,
            request,
            payload,
        });
        Ok(seq)
    }

    /// 队列 + 在途请求都为空。
    pub fn is_idle(&self) -> bool {
        self.pending.is_none() && self.queue.is_empty()
    }

    /// 在途请求的 seq（调试用）。
    pub fn pending_seq(&self) -> Option<u16> {
        self.pending.as_ref().map(|pending| pending.seq)
    }

    pub fn queued(&self) -> usize {
        self.queue.len()
    }

    /// 失败/断连时清空（不再产出 `Failed`；由调用方决定语义）。
    pub fn clear(&mut self) {
        self.pending = None;
        self.queue.clear();
    }

    /// 链路断开：把在途与排队请求全部标记失败。
    pub fn on_link_down(&mut self) -> Vec<Outcome> {
        let mut outcomes = Vec::new();
        if let Some(pending) = self.pending.take() {
            outcomes.push(Outcome::Failed {
                seq: pending.seq,
                kind: pending.kind,
                op: pending.op,
                slot: pending.slot,
                reason: FailReason::LinkDown,
            });
        }
        while let Some(queued) = self.queue.pop_front() {
            outcomes.push(Outcome::Failed {
                seq: queued.seq,
                kind: queued.request.kind,
                op: queued.request.op,
                slot: queued.request.slot,
                reason: FailReason::LinkDown,
            });
        }
        outcomes
    }

    /// 推进一步：超时重发 / 失败 / 启动下一条。
    pub fn tick(&mut self, now_ms: u64) -> Tick {
        self.tick_gated(now_ms, true)
    }

    /// 同 [`Session::tick`]，但 `allow_start=false` 时只做「重发/超时」，
    /// 不启动队列里的新请求（录音期间让出链路）。
    pub fn tick_gated(&mut self, now_ms: u64, allow_start: bool) -> Tick {
        let mut tick = Tick::default();

        if let Some(pending) = &mut self.pending {
            let due = now_ms.saturating_sub(pending.sent_at_ms) >= self.timeout_ms;
            if due {
                if pending.retries < self.max_retries {
                    pending.retries += 1;
                    pending.sent_at_ms = now_ms;
                    tick.tx = build_frame(
                        TYPE_KB_CFG_REQ,
                        FRAME_FLAG_ACK | FRAME_FLAG_RETRANSMIT,
                        pending.seq,
                        &pending.payload,
                    )
                    .ok();
                    return tick;
                }
                let failed = self.pending.take().expect("pending");
                tick.outcomes.push(Outcome::Failed {
                    seq: failed.seq,
                    kind: failed.kind,
                    op: failed.op,
                    slot: failed.slot,
                    reason: FailReason::Timeout,
                });
            }
        }

        if allow_start && self.pending.is_none() {
            if let Some(queued) = self.queue.pop_front() {
                tick.tx =
                    build_frame(TYPE_KB_CFG_REQ, FRAME_FLAG_ACK, queued.seq, &queued.payload).ok();
                self.pending = Some(Pending {
                    seq: queued.seq,
                    kind: queued.request.kind,
                    op: queued.request.op,
                    slot: queued.request.slot,
                    payload: queued.payload,
                    sent_at_ms: now_ms,
                    retries: 0,
                });
            }
        }

        tick
    }

    /// 丢掉尚未发出的请求（失败快速收尾），保留在途请求。
    pub fn clear_queue(&mut self) {
        self.queue.clear();
    }

    /// 处理一帧（只关心 `0x11` 响应与 `0x12` 事件）。
    pub fn on_frame(&mut self, frame: &Frame) -> FrameOutcome {
        let mut outcome = FrameOutcome::default();
        match frame.ty {
            TYPE_KB_CFG_RSP => {
                let Some(header) = MsgHeader::from_bytes(&frame.payload) else {
                    return outcome;
                };
                let Some(pending) = &self.pending else {
                    return outcome;
                };
                if pending.seq != frame.seq {
                    return outcome; // 迟到的响应：忽略
                }
                let pending = self.pending.take().expect("pending");
                let body = if frame.payload.len() > MsgHeader::LEN {
                    frame.payload[MsgHeader::LEN..].to_vec()
                } else {
                    Vec::new()
                };
                outcome.outcomes.push(Outcome::Response {
                    seq: pending.seq,
                    header,
                    body,
                });
            }
            TYPE_KB_EVENT => {
                let Some(event) = decode_event(&frame.payload) else {
                    return outcome;
                };
                let duplicate = self.seen_events.contains(&frame.seq);
                if !duplicate {
                    if self.seen_events.len() >= SEEN_EVENTS {
                        self.seen_events.pop_front();
                    }
                    self.seen_events.push_back(frame.seq);
                }
                let ack_seq = self.alloc_seq();
                outcome.ack =
                    build_frame(TYPE_KB_EVENT_ACK, 0, ack_seq, &frame.seq.to_le_bytes()).ok();
                outcome.outcomes.push(Outcome::Event {
                    seq: frame.seq,
                    event,
                    duplicate,
                });
            }
            _ => {}
        }
        outcome
    }

    fn alloc_seq(&mut self) -> u16 {
        let seq = self.next_seq;
        self.next_seq = if seq == u16::MAX { 1 } else { seq + 1 };
        seq
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{DeviceEvent, KIND_SYS, OP_GET};
    use kb_protocol::FrameParser;

    fn frame(ty: u8, seq: u16, payload: &[u8]) -> Vec<u8> {
        build_frame(ty, 0, seq, payload).unwrap()
    }

    fn rsp(seq: u16, status: u8) -> Frame {
        let mut payload = vec![1u8, KIND_SYS, OP_GET, status, 0, 0, 0, 0];
        payload.extend_from_slice(&[0u8; 92]);
        let raw = frame(TYPE_KB_CFG_RSP, seq, &payload);
        let mut parser = FrameParser::default();
        parser.feed(&raw).pop().unwrap()
    }

    #[test]
    fn enqueue_starts_one_request_and_matches_response() {
        let mut session = Session::new(200, 3);
        let seq = session.enqueue(Request::get(1)).unwrap();
        assert_eq!(seq, 1);
        assert_eq!(session.queued(), 1);

        let tick = session.tick(0);
        assert!(tick.tx.is_some());
        assert!(tick.outcomes.is_empty());
        assert_eq!(session.pending_seq(), Some(seq));

        let outcome = session.on_frame(&rsp(seq, 0));
        assert_eq!(outcome.outcomes.len(), 1);
        match &outcome.outcomes[0] {
            Outcome::Response {
                seq: got,
                header,
                body,
            } => {
                assert_eq!(*got, seq);
                assert_eq!(header.status, 0);
                assert_eq!(body.len(), 92);
            }
            other => panic!("unexpected {other:?}"),
        }
        assert!(session.is_idle());
    }

    #[test]
    fn retry_reuses_same_seq_and_sets_retransmit_flag() {
        let mut session = Session::new(100, 2);
        let seq = session.enqueue(Request::get(2)).unwrap();
        assert!(session.tick(0).tx.is_some());

        // 未到超时：不发
        assert!(session.tick(50).tx.is_none());

        // 第一次重发：同 seq + RETRANSMIT
        let tick = session.tick(100);
        let raw = tick.tx.expect("重发帧");
        assert_eq!(raw[4] & FRAME_FLAG_RETRANSMIT, FRAME_FLAG_RETRANSMIT);
        let seq_le = u16::from_le_bytes([raw[5], raw[6]]);
        assert_eq!(seq_le, seq);

        assert!(session.tick(200).tx.is_some()); // 第二次重发
        let tick = session.tick(300);
        assert!(tick.tx.is_none());
        assert_eq!(tick.outcomes.len(), 1);
        assert!(matches!(
            tick.outcomes[0],
            Outcome::Failed {
                reason: FailReason::Timeout,
                ..
            }
        ));
    }

    #[test]
    fn response_with_other_seq_is_ignored() {
        let mut session = Session::new(100, 3);
        let seq = session.enqueue(Request::get(3)).unwrap();
        session.tick(0);
        let outcome = session.on_frame(&rsp(seq + 1, 0));
        assert!(outcome.outcomes.is_empty());
        assert_eq!(session.pending_seq(), Some(seq));
    }

    #[test]
    fn event_dedupes_but_always_acks() {
        let mut session = Session::default();
        let event = DeviceEvent {
            event: 1,
            slot: 13,
            action_id: 7,
            flags: 0,
            dev_ms: 100,
        };
        let raw = frame(TYPE_KB_EVENT, 0x2A, &crate::codec::encode_event(&event));
        let mut parser = FrameParser::default();
        let parsed = parser.feed(&raw).pop().unwrap();

        let first = session.on_frame(&parsed);
        assert_eq!(first.outcomes.len(), 1);
        assert!(first.ack.is_some());
        match &first.outcomes[0] {
            Outcome::Event {
                duplicate,
                event: got,
                ..
            } => {
                assert!(!duplicate);
                assert_eq!(*got, event);
            }
            other => panic!("unexpected {other:?}"),
        }
        // ACK payload 是事件帧的 seq
        let ack = first.ack.unwrap();
        assert_eq!(ack[3], TYPE_KB_EVENT_ACK);
        assert_eq!(&ack[9..11], &0x2Au16.to_le_bytes());

        let second = session.on_frame(&parsed);
        assert!(second.ack.is_some(), "重发也要回 ACK");
        match &second.outcomes[0] {
            Outcome::Event { duplicate, .. } => assert!(duplicate),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn link_down_fails_pending_and_queue() {
        let mut session = Session::default();
        session.enqueue(Request::info()).unwrap();
        session.enqueue(Request::get(1)).unwrap();
        session.tick(0);
        let outcomes = session.on_link_down();
        assert_eq!(outcomes.len(), 2);
        assert!(outcomes.iter().all(|outcome| matches!(
            outcome,
            Outcome::Failed {
                reason: FailReason::LinkDown,
                ..
            }
        )));
        assert!(session.is_idle());
    }

    #[test]
    fn oversized_request_never_enqueues() {
        let mut session = Session::default();
        let request = Request {
            kind: crate::model::KIND_MACRO,
            op: crate::model::OP_SET,
            slot: 0,
            body: vec![0u8; 200],
        };
        assert!(session.enqueue(request).is_err());
        assert!(session.is_idle());
    }
}
