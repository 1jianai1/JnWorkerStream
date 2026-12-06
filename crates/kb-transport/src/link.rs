//! 链路选择器：USB CDC 与 BLE 收成同一个字段，应用层只认 [`TransportKind`]。
//!
//! 两条链路跑的是**同一份** `A5 5A` 帧协议（固件 `USB_CDC上位机接口协议.md` §1.4），
//! 差异只在传输：USB 是 COM 口字节流，BLE 是 sidecar 的 Notify/Write。
//! 所以应用层不需要分别持有两个实现，按 [`TransportCfg`] 的 `kind` 切换即可。
//!
//! 语义约定：
//!
//! - `kind()` 返回**最近一次 `open()` 选中的链路**，默认 `Usb`（与设置默认值一致）；
//! - 切换链路时先关掉旧链路，避免两边的读线程/事件混在一起；
//! - BLE 专有的自动重连配置在 `Usb` 模式下只保存不使用（USB 重连由用户重新点连接）。

use crate::ble::BleTransport;
use crate::usb::UsbTransport;
use crate::{
    LinkInfo, ReconnectPolicy, SidecarLaunch, Transport, TransportCfg, TransportEvent,
    TransportKind, TransportStats, MAX_PAYLOAD_USB,
};

/// USB / BLE 二选一的链路句柄。
#[derive(Debug)]
pub struct LinkTransport {
    usb: UsbTransport,
    ble: BleTransport,
    kind: TransportKind,
}

impl Default for LinkTransport {
    fn default() -> Self {
        Self::new(SidecarLaunch::default())
    }
}

impl LinkTransport {
    pub fn new(launch: SidecarLaunch) -> Self {
        Self {
            usb: UsbTransport::new(),
            ble: BleTransport::new(launch),
            kind: TransportKind::Usb,
        }
    }

    /// 最近一次选中（或已打开）的链路。
    pub fn kind(&self) -> TransportKind {
        self.kind
    }

    /// 当前链路是否已连接。
    pub fn is_connected(&self) -> bool {
        match self.kind {
            TransportKind::Usb => self.usb.is_connected(),
            TransportKind::Ble => self.ble.is_connected(),
        }
    }

    /// 当前链路信息。
    pub fn link(&self) -> Option<&LinkInfo> {
        match self.kind {
            TransportKind::Usb => self.usb.link(),
            TransportKind::Ble => self.ble.link(),
        }
    }

    /// 手动连接的超时（只对 BLE 生效；USB 打开端口是毫秒级）。
    pub fn set_connect_timeout(&mut self, timeout: std::time::Duration) {
        self.ble.set_connect_timeout(timeout);
    }

    /// 自动重连策略（只对 BLE 生效）。
    pub fn reconnect_policy(&self) -> &ReconnectPolicy {
        self.ble.reconnect_policy()
    }

    pub fn set_reconnect_policy(&mut self, policy: ReconnectPolicy) {
        self.ble.set_reconnect_policy(policy);
    }

    /// 立即重试：BLE 把下一次退避提前；USB 没有排期，恒为 `false`。
    pub fn retry_now(&mut self) -> bool {
        match self.kind {
            TransportKind::Usb => false,
            TransportKind::Ble => self.ble.retry_now(),
        }
    }

    /// 写入完整帧字节。
    pub fn write_frame(&mut self, frame: &[u8]) -> Result<(), crate::TransportError> {
        match self.kind {
            TransportKind::Usb => self.usb.write_frame(frame),
            TransportKind::Ble => self.ble.write_frame(frame),
        }
    }

    /// 传输统计（当前链路）。
    pub fn stats(&self) -> TransportStats {
        match self.kind {
            TransportKind::Usb => self.usb.stats(),
            TransportKind::Ble => self.ble.stats(),
        }
    }

    /// 测试用：用替身字节通道启动 USB 链路。
    #[cfg(test)]
    pub(crate) fn open_usb_with_port(
        &mut self,
        port: Box<dyn crate::platform::SerialPort>,
        address: &str,
    ) -> Result<LinkInfo, crate::TransportError> {
        self.kind = TransportKind::Usb;
        self.usb.open_with_port(port, address)
    }
}

impl Transport for LinkTransport {
    fn kind(&self) -> TransportKind {
        self.kind
    }

    fn max_payload(&self) -> usize {
        match self.kind {
            TransportKind::Usb => MAX_PAYLOAD_USB,
            TransportKind::Ble => self.ble.max_payload(),
        }
    }

    fn open(&mut self, cfg: &TransportCfg) -> Result<LinkInfo, crate::TransportError> {
        match cfg {
            TransportCfg::Usb(_) => {
                // 旧链路可能还连着：先关掉，避免两边的读线程同时产事件。
                let _ = self.ble.close();
                self.kind = TransportKind::Usb;
                self.usb.open(cfg)
            }
            TransportCfg::Ble(cfg) => {
                let _ = self.usb.close();
                self.kind = TransportKind::Ble;
                self.ble.open_ble(cfg)
            }
        }
    }

    fn write(&mut self, frame: &[u8]) -> Result<(), crate::TransportError> {
        self.write_frame(frame)
    }

    fn close(&mut self) -> Result<(), crate::TransportError> {
        let usb = self.usb.close();
        let ble = self.ble.close();
        usb.and(ble)
    }

    fn events(&mut self) -> Vec<TransportEvent> {
        match self.kind {
            TransportKind::Usb => self.usb.events(),
            TransportKind::Ble => self.ble.events(),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use kb_protocol::{build_frame, TYPE_TEST_DATA};

    use super::*;
    use crate::platform::{PortError, SerialPort};

    #[derive(Debug)]
    struct EchoPort {
        rx: Mutex<VecDeque<u8>>,
        closed: AtomicBool,
    }

    impl SerialPort for EchoPort {
        fn read(&self, buf: &mut [u8]) -> Result<usize, PortError> {
            if self.closed.load(Ordering::Acquire) {
                return Err(PortError::Cancelled);
            }
            let mut rx = self.rx.lock().unwrap();
            if rx.is_empty() {
                drop(rx);
                std::thread::sleep(Duration::from_millis(1));
                return Err(PortError::Timeout);
            }
            buf[0] = rx.pop_front().expect("非空");
            Ok(1)
        }

        fn write_all(&self, data: &[u8]) -> Result<(), PortError> {
            if self.closed.load(Ordering::Acquire) {
                return Err(PortError::Cancelled);
            }
            self.rx.lock().unwrap().extend(data.iter().copied());
            Ok(())
        }

        fn cancel(&self) {}

        fn close(&self) {
            self.closed.store(true, Ordering::Release);
        }
    }

    /// 帧字节必须原样往返：USB 链路上不额外加传输头/切分。
    #[test]
    fn usb_link_moves_raw_frame_bytes() {
        let mut link = LinkTransport::new(SidecarLaunch::default());
        assert_eq!(link.kind(), TransportKind::Usb, "默认应是 USB");
        link.open_usb_with_port(
            Box::new(EchoPort {
                rx: Mutex::new(VecDeque::new()),
                closed: AtomicBool::new(false),
            }),
            "MOCK",
        )
        .expect("打开替身端口");

        let raw = build_frame(TYPE_TEST_DATA, 0, 7, b"jnkb").expect("组帧");
        link.write_frame(&raw).expect("写入");

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut received = Vec::new();
        while Instant::now() < deadline && received.len() < raw.len() {
            for event in link.events() {
                if let TransportEvent::Bytes(bytes) = event {
                    received.extend_from_slice(&bytes);
                }
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(received, raw, "USB 链路应收发同一串字节");
        assert_eq!(link.max_payload(), 236, "payload 上限 = 247 - 11");
        link.close().expect("关闭");
    }

    /// USB 模式下没有排期的自动重连：`retry_now` 恒为 `false`，
    /// 重连策略的写入只落到 BLE 实现（切回 BLE 时仍生效）。
    #[test]
    fn usb_mode_has_no_scheduled_retry() {
        let mut link = LinkTransport::new(SidecarLaunch::default());
        assert!(!link.retry_now());

        let mut policy = link.reconnect_policy().clone();
        policy.auto = false;
        link.set_reconnect_policy(policy);
        assert!(!link.reconnect_policy().should_retry());
        assert!(!link.retry_now());
    }
}
