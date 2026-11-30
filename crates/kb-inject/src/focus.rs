//! 焦点决策：只决定「文字该打到哪个窗口」，**绝不切换前台**。
//!
//! 规则（ADR-022）：
//!
//! 1. 当前前台是外部窗口 → 就打到它（用户说话后主动换了光标，跟随最新光标）；
//! 2. 当前前台是上位机自己、而 PTT 时记录过外部目标 → 报 `FocusLost`，
//!    由用户自己点回目标窗口，**不调用 `SetForegroundWindow`**；
//! 3. 没有前台窗口 / 从一开始就是上位机自己 → 直接拒绝；
//! 4. 目标疑似密码框 → 拒绝（best-effort）。
//!
//! 决策是纯函数（窗口属性经 [`FocusProbe`] 读取），可单测。

use crate::backend::FocusProbe;

/// 拒绝注入的原因。`target` 为 PTT 时记录的目标窗口（若存在）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusReject {
    /// 当前没有前台窗口。
    NoForeground,
    /// 当前前台是上位机自己，且没有记录过外部目标。
    OwnProcess,
    /// PTT 时是外部窗口，注入时焦点已回到别处。
    FocusLost { target: isize, target_title: String },
    /// 目标疑似密码框。
    Sensitive { target: isize, target_title: String },
}

/// 焦点检查结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FocusCheck {
    Ready { target: isize, target_title: String },
    Rejected(FocusReject),
}

/// 检查当前焦点是否可用于注入。
///
/// `current` 由后端提供（`GetForegroundWindow`），`stored` 是 `Start` 时记录的目标。
/// 注意：`stored` 只影响错误文案与 `FocusLost` 判定，不会把文字打回旧窗口。
pub fn check(
    current: isize,
    stored: Option<isize>,
    probe: &mut impl FocusProbe,
) -> FocusCheck {
    if current == 0 {
        return FocusCheck::Rejected(FocusReject::NoForeground);
    }

    if probe.is_own_process(current) {
        return match stored.filter(|hwnd| *hwnd != 0 && *hwnd != current) {
            Some(target) => FocusCheck::Rejected(FocusReject::FocusLost {
                target,
                target_title: probe.title(target),
            }),
            None => FocusCheck::Rejected(FocusReject::OwnProcess),
        };
    }

    let target_title = probe.title(current);
    if probe.is_sensitive(current) {
        return FocusCheck::Rejected(FocusReject::Sensitive {
            target: current,
            target_title,
        });
    }

    FocusCheck::Ready {
        target: current,
        target_title,
    }
}

/// 把拒绝原因转成给用户看的错误文案（`injection-error.message` / 日志）。
pub fn describe(reject: &FocusReject) -> String {
    match reject {
        FocusReject::NoForeground => {
            "当前没有前台窗口，文字没有可输入的光标；请先把光标放到目标输入框再按 PTT".to_string()
        }
        FocusReject::OwnProcess => {
            "当前前台是上位机自己，文字没有可输入的光标；请先把光标放到目标输入框再按 PTT"
                .to_string()
        }
        FocusReject::FocusLost {
            target,
            target_title,
        } => format!(
            "说话时的目标窗口「{}」（0x{:X}）已不在前台；为安全起见没有注入，请点回目标输入框后重试",
            target_title, target
        ),
        FocusReject::Sensitive {
            target,
            target_title,
        } => format!(
            "目标窗口「{}」（0x{:X}）疑似密码框，已拒绝注入",
            target_title, target
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// 最小 fake：窗口 1/2 是外部窗口，`OWN` 是上位机自己，`PASSWORD` 是密码框。
    struct FakeProbe {
        own: HashSet<isize>,
        sensitive: HashSet<isize>,
    }

    const OWN: isize = 0xAAA;
    const PASSWORD: isize = 0xBBB;

    impl FakeProbe {
        fn new() -> Self {
            Self {
                own: HashSet::from([OWN]),
                sensitive: HashSet::from([PASSWORD]),
            }
        }
    }

    impl FocusProbe for FakeProbe {
        fn is_own_process(&mut self, hwnd: isize) -> bool {
            self.own.contains(&hwnd)
        }

        fn is_sensitive(&mut self, hwnd: isize) -> bool {
            self.sensitive.contains(&hwnd)
        }

        fn title(&mut self, hwnd: isize) -> String {
            format!("窗口{hwnd:X}")
        }
    }

    #[test]
    fn external_foreground_is_used() {
        let mut probe = FakeProbe::new();
        assert_eq!(
            check(1, Some(2), &mut probe),
            FocusCheck::Ready {
                target: 1,
                target_title: "窗口1".to_string()
            }
        );
    }

    #[test]
    fn follows_a_newer_external_window() {
        let mut probe = FakeProbe::new();
        // PTT 时是 2，注入时用户已把光标移到 1：跟随最新光标。
        assert_eq!(
            check(1, Some(2), &mut probe),
            FocusCheck::Ready {
                target: 1,
                target_title: "窗口1".to_string()
            }
        );
    }

    #[test]
    fn focus_lost_never_falls_back_to_the_stored_window() {
        let mut probe = FakeProbe::new();
        assert_eq!(
            check(OWN, Some(2), &mut probe),
            FocusCheck::Rejected(FocusReject::FocusLost {
                target: 2,
                target_title: "窗口2".to_string()
            })
        );
    }

    #[test]
    fn own_window_without_stored_target_is_rejected() {
        let mut probe = FakeProbe::new();
        assert_eq!(
            check(OWN, None, &mut probe),
            FocusCheck::Rejected(FocusReject::OwnProcess)
        );
        // 记录的就是自己：同样按 OwnProcess 处理。
        assert_eq!(
            check(OWN, Some(OWN), &mut probe),
            FocusCheck::Rejected(FocusReject::OwnProcess)
        );
    }

    #[test]
    fn no_foreground_is_rejected() {
        let mut probe = FakeProbe::new();
        assert_eq!(
            check(0, Some(2), &mut probe),
            FocusCheck::Rejected(FocusReject::NoForeground)
        );
    }

    #[test]
    fn sensitive_target_is_rejected() {
        let mut probe = FakeProbe::new();
        assert_eq!(
            check(PASSWORD, None, &mut probe),
            FocusCheck::Rejected(FocusReject::Sensitive {
                target: PASSWORD,
                target_title: "窗口BBB".to_string()
            })
        );
    }

    #[test]
    fn messages_explain_what_to_do() {
        for reject in [
            FocusReject::NoForeground,
            FocusReject::OwnProcess,
        ] {
            assert!(describe(&reject).contains("光标"));
        }
        let lost = describe(&FocusReject::FocusLost {
            target: 2,
            target_title: "记事本".to_string(),
        });
        assert!(lost.contains("已不在前台"));
        assert!(lost.contains("没有注入"));
    }
}
