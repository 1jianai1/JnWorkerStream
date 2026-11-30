//! 注入后端：把 Win32 调用收在 trait 后面，Actor 与单元测试不直接碰 OS。
//!
//! `focus::check()` 通过 [`FocusProbe`] 读窗口信息，[`InjectBackend`] 在此之上
//! 提供前台窗口与真正的注入动作。生产实现是 [`Win32Backend`]；测试用记录型 fake
//! （见 `controller.rs` 的 tests），因此 Actor 的串行/取消/焦点逻辑可以在没有桌面
//! 的机器上验证。

use crate::{InjectOutcome, InjectPlan};

/// 一次注入的执行配置（原 `Injector` 字段的下沉）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InjectConfig {
    /// 每个字符之间的间隔（毫秒）；0 表示不等待。
    pub per_char_ms: u32,
    /// 注入过程中前台窗口变化时是否中止。
    pub focus_guard: bool,
}

impl Default for InjectConfig {
    fn default() -> Self {
        Self {
            per_char_ms: 6,
            focus_guard: true,
        }
    }
}

/// 焦点探测：只读窗口属性，不做任何切换/注入。
pub trait FocusProbe {
    /// 窗口是否属于当前进程（上位机自己）。
    fn is_own_process(&mut self, hwnd: isize) -> bool;

    /// 是否疑似密码框（best-effort；浏览器/自绘控件无法保证）。
    fn is_sensitive(&mut self, _hwnd: isize) -> bool {
        false
    }

    /// 窗口标题，仅用于状态与错误文案。
    fn title(&mut self, _hwnd: isize) -> String {
        "（无标题）".to_string()
    }
}

/// 注入后端。实现者负责 `SendInput`/剪贴板等阻塞调用。
pub trait InjectBackend: FocusProbe + Send {
    /// 当前前台窗口；`0` 表示没有。
    fn foreground(&mut self) -> isize;

    /// 向**已经决定好**的目标窗口注入；实现不得自行切换前台。
    fn inject(&mut self, text: &str, plan: InjectPlan, target: isize) -> InjectOutcome;
}

#[cfg(windows)]
pub use windows_impl::Win32Backend;

#[cfg(windows)]
mod windows_impl {
    use crate::win;
    use crate::{
        FocusProbe, InjectBackend, InjectConfig, InjectOutcome, InjectPlan,
    };

    /// 生产后端：SendInput 优先、剪贴板兜底，UIPI 预检在 `win::inject_at` 内。
    #[derive(Debug)]
    pub struct Win32Backend {
        config: InjectConfig,
    }

    impl Win32Backend {
        pub fn new(config: InjectConfig) -> Self {
            Self { config }
        }

        pub fn config(&self) -> InjectConfig {
            self.config
        }

        pub fn set_config(&mut self, config: InjectConfig) {
            self.config = config;
        }
    }

    impl Default for Win32Backend {
        fn default() -> Self {
            Self::new(InjectConfig::default())
        }
    }

    impl FocusProbe for Win32Backend {
        fn is_own_process(&mut self, hwnd: isize) -> bool {
            win::is_own_window(hwnd)
        }

        fn is_sensitive(&mut self, hwnd: isize) -> bool {
            win::is_sensitive(hwnd)
        }

        fn title(&mut self, hwnd: isize) -> String {
            win::window_title(hwnd)
        }
    }

    impl InjectBackend for Win32Backend {
        fn foreground(&mut self) -> isize {
            win::foreground_window().unwrap_or(0)
        }

        fn inject(&mut self, text: &str, plan: InjectPlan, target: isize) -> InjectOutcome {
            win::inject_at(
                text,
                plan,
                self.config.per_char_ms,
                self.config.focus_guard,
                target,
            )
        }
    }
}
