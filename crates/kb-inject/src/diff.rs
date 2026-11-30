//! Partial 差分（Phase 3 预留）。
//!
//! Phase 1 只做 Final-only，本模块**不参与生产路径**，但先把「安全回退」的纯函数
//! 定下来并测住，避免 Phase 3 临时发挥：
//!
//! - 新假设必须以 `committed` 为前缀，否则返回 `None`（停止 Partial，等 Final）；
//! - 回退只发生在 `provisional` 上，按 `char` 计数（grapheme 化留到真机验证后）；
//! - 禁止「整段重发」修正 Partial。

/// 把屏幕上的 `committed + provisional` 改成 `committed + 新尾巴` 所需的编辑。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Revision {
    /// 需要先按退格删掉的字符数。
    pub backspaces: usize,
    /// 删除后要输入的文本。
    pub insert: String,
}

/// 两个字符串的公共前缀长度（按 `char` 计）。
pub fn common_prefix_len(a: &str, b: &str) -> usize {
    a.chars().zip(b.chars()).take_while(|(x, y)| x == y).count()
}

/// 计算一次 Partial 修订；不安全时返回 `None`。
///
/// `hypothesis` 是 ASR 给出的**完整假设**，不是增量。
pub fn plan(committed: &str, provisional: &str, hypothesis: &str) -> Option<Revision> {
    if !hypothesis.starts_with(committed) {
        // committed 已经回退不了，只能等 Final 或整段重来。
        return None;
    }
    let tail = &hypothesis[committed.len()..];
    let keep = common_prefix_len(provisional, tail);
    Some(Revision {
        backspaces: provisional.chars().count() - keep,
        insert: tail.chars().skip(keep).collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefix_len_is_char_aware() {
        assert_eq!(common_prefix_len("你好ab", "你好ac"), 3);
        assert_eq!(common_prefix_len("😀x", "😀y"), 1);
        assert_eq!(common_prefix_len("", "abc"), 0);
        assert_eq!(common_prefix_len("abc", "abc"), 3);
    }

    #[test]
    fn append_only_needs_no_backspace() {
        // 屏幕上还什么都没有：直接输入 committed 之后的部分。
        assert_eq!(
            plan("你好", "", "你好世界"),
            Some(Revision {
                backspaces: 0,
                insert: "世界".to_string()
            })
        );
        // 屏幕上的 provisional 已经是最新尾巴：不需要任何编辑。
        assert_eq!(
            plan("你好", "世界", "你好世界"),
            Some(Revision {
                backspaces: 0,
                insert: String::new()
            })
        );
    }

    #[test]
    fn revision_backspaces_the_diverging_tail() {
        // provisional = "def"，新尾巴 = "deX"：只退 1 个字符再打 X。
        assert_eq!(
            plan("abc", "def", "abcdeX"),
            Some(Revision {
                backspaces: 1,
                insert: "X".to_string()
            })
        );
        // 完全不同的尾巴：退掉整个 provisional。
        assert_eq!(
            plan("abc", "xyz", "abcdeX"),
            Some(Revision {
                backspaces: 3,
                insert: "deX".to_string()
            })
        );
    }

    #[test]
    fn committed_prefix_change_is_unsafe() {
        // 假设没有保留 committed 前缀 → 必须等 Final，不能硬改。
        assert_eq!(plan("abc", "def", "abXdef"), None);
    }

    #[test]
    fn empty_provisional_inserts_everything_after_committed() {
        assert_eq!(
            plan("前", "", "前缀"),
            Some(Revision {
                backspaces: 0,
                insert: "缀".to_string()
            })
        );
    }
}
