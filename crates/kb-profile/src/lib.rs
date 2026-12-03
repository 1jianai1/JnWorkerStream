//! 本地按键配置（profile）持久化。
//!
//! 设计约束（见 `docs/ui-keypad-semantic-display.md` §8.3）：
//! - **独立文件**：`%APPDATA%\JnWorkerStream\profiles\default.json`，不塞进 `config.json`；
//! - **点「应用」才写**：不做输入防抖落盘；
//! - **用户意图为准**：这里保存的是用户配置，不是设备镜像（设备镜像由 `kb-app` 内存维护）；
//! - 损坏时备份原文并回默认值，绝不让坏 JSON 把应用卡死。
//!
//! JSON 形状与前端 `KeyConfig` 对齐（camelCase），字段全部 `#[serde(default)]`，
//! 后续加字段不会让旧文件读不出来。

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// 当前 profile schema；加字段不用升版本，改语义/删字段才升。
pub const PROFILE_SCHEMA_VERSION: u32 = 1;
/// 设备槽位数量（固件 `SLOT_COUNT`）。
pub const SLOT_COUNT: u8 = 20;
pub const PROFILE_DIR: &str = "profiles";
pub const PROFILE_FILE: &str = "default.json";

#[derive(Debug, Error)]
pub enum Error {
    #[error("读取 profile 失败（{path}）：{source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("profile JSON 解析失败：{0}")]
    Json(#[from] serde_json::Error),
    #[error("profile schema {found} 高于本程序支持的 {supported}，请升级上位机")]
    SchemaTooNew { found: u32, supported: u32 },
    #[error("profile 内容非法：{0}")]
    Invalid(String),
}

/// 一个宏步骤。`holdMs` 已从模型移除（固件固定 20 ms）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfileStep {
    pub id: String,
    /// `keys` | `delay`
    pub kind: String,
    /// 仅用于显示（如 `Ctrl+C`），不参与编码。
    pub keys: String,
    pub usage: Option<u16>,
    pub modifier: Option<u8>,
    pub delay_ms: u32,
    /// `keyboard` | `consumer`
    pub report: String,
    pub consumer_usage: Option<u16>,
}

impl Default for ProfileStep {
    fn default() -> Self {
        Self {
            id: String::new(),
            kind: "keys".to_string(),
            keys: String::new(),
            usage: None,
            modifier: None,
            delay_ms: 0,
            report: "keyboard".to_string(),
            consumer_usage: None,
        }
    }
}

/// 上位机动作（设备只存 `action_id`，细节在这里）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfileAction {
    /// `launch` | `openPath` | `openUrl` | `script`
    pub kind: String,
    pub target: String,
    pub args: String,
    /// `powershell` | `pwsh` | `cmd`
    pub shell: String,
    pub timeout_ms: u64,
    /// 键帽优先显示的名称（可空，空则由目标推断）。
    pub name: Option<String>,
}

impl Default for ProfileAction {
    fn default() -> Self {
        Self {
            kind: "launch".to_string(),
            target: String::new(),
            args: String::new(),
            shell: "powershell".to_string(),
            timeout_ms: 15_000,
            name: None,
        }
    }
}

/// 一个槽位的用户配置（形状对齐 `apps/desktop/src/lib/types.ts` 的 `KeyConfig`）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProfileKey {
    /// `none` | `devicePassthrough` | `deviceMacro` | `host`
    pub route: String,
    /// 用户自定义键帽名（仅本机）。
    pub name: Option<String>,
    /// HID usage，形如 `0x06`；空串表示未设置。
    pub usage: String,
    /// HID 修饰键掩码，形如 `0x01`；`none` 表示无。
    pub modifier: String,
    pub capture_label: Option<String>,
    /// JSON 字段名保持 `macro`（前端契约），Rust 里避开保留字。
    #[serde(rename = "macro")]
    pub macro_steps: Vec<ProfileStep>,
    pub action: ProfileAction,
    /// 设备上的 `action_id`；`None` 表示沿用历史约定 `action_id = slot`。
    pub action_id: Option<u8>,
    /// `press` | `pressRelease`
    pub trigger: String,
}

impl Default for ProfileKey {
    fn default() -> Self {
        Self {
            route: "none".to_string(),
            name: None,
            usage: String::new(),
            modifier: "none".to_string(),
            capture_label: None,
            macro_steps: Vec::new(),
            action: ProfileAction::default(),
            action_id: None,
            trigger: "press".to_string(),
        }
    }
}

/// `profiles/default.json` 的根。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct Profile {
    pub schema_version: u32,
    /// 配置名（当前固定 `default`，为多配置预留）。
    pub name: String,
    pub updated_at_ms: u64,
    /// 物理键位标定是否已确认；`false` 时 UI 应提示"未标定"。
    pub calibrated: bool,
    /// `key_id -> slot`；空表示使用 `layout.json` 的临时映射。
    pub layout: BTreeMap<u8, u8>,
    /// `slot -> 配置`。
    pub keys: BTreeMap<u8, ProfileKey>,
    /// 上次从设备同步（或成功下发）时的 `INFO.cfg_seq`；用于判断配置是否被别处改过。
    pub last_synced_cfg_seq: Option<u32>,
}

impl Default for Profile {
    fn default() -> Self {
        Self {
            schema_version: PROFILE_SCHEMA_VERSION,
            name: "default".to_string(),
            updated_at_ms: now_ms(),
            // 内置映射已按固件 `KEYMAP_KEY_LIST` 名字核对（2026-11-30 真机验证）；
            // 设备 KEYMAP 名字不一致时由 UI 单独报警，不靠这个标志。
            calibrated: true,
            layout: BTreeMap::new(),
            keys: BTreeMap::new(),
            last_synced_cfg_seq: None,
        }
    }
}

impl Profile {
    /// 取某槽配置；不存在时返回默认（`none`），方便 UI 直接渲染。
    pub fn key(&self, slot: u8) -> ProfileKey {
        self.keys.get(&slot).cloned().unwrap_or_default()
    }

    /// 写入某槽；`slot` 必须 < 20。
    pub fn put_key(&mut self, slot: u8, key: ProfileKey) -> Result<(), Error> {
        if slot >= SLOT_COUNT {
            return Err(Error::Invalid(format!(
                "slot {slot} 超出 0..{}",
                SLOT_COUNT - 1
            )));
        }
        validate_key(&key)?;
        self.keys.insert(slot, key);
        self.updated_at_ms = now_ms();
        Ok(())
    }

    /// 写入标定表；键与值都必须是 0..19。
    pub fn put_layout(&mut self, layout: BTreeMap<u8, u8>) -> Result<(), Error> {
        for (key_id, slot) in &layout {
            if *key_id >= SLOT_COUNT || *slot >= SLOT_COUNT {
                return Err(Error::Invalid(format!(
                    "标定项 {key_id}->{slot} 超出 0..{}",
                    SLOT_COUNT - 1
                )));
            }
        }
        self.layout = layout;
        self.calibrated = true;
        self.updated_at_ms = now_ms();
        Ok(())
    }
}

fn validate_key(key: &ProfileKey) -> Result<(), Error> {
    const ROUTES: [&str; 4] = ["none", "devicePassthrough", "deviceMacro", "host"];
    const TRIGGERS: [&str; 2] = ["press", "pressRelease"];
    if !ROUTES.contains(&key.route.as_str()) {
        return Err(Error::Invalid(format!("未知 route：{}", key.route)));
    }
    if !TRIGGERS.contains(&key.trigger.as_str()) {
        return Err(Error::Invalid(format!("未知 trigger：{}", key.trigger)));
    }
    if key.name.as_deref().unwrap_or("").chars().count() > 24 {
        return Err(Error::Invalid("名称最多 24 个字符".to_string()));
    }
    if key
        .macro_steps
        .iter()
        .filter(|step| step.kind != "delay")
        .count()
        > 8
    {
        return Err(Error::Invalid("宏最多 8 个按键步".to_string()));
    }
    Ok(())
}

/// 读取结果：`backup` 非空表示原文件损坏、已备份并回默认值。
#[derive(Debug, Clone)]
pub struct Loaded {
    pub profile: Profile,
    pub backup: Option<PathBuf>,
}

/// `profiles/default.json` 的读写器。
#[derive(Debug, Clone)]
pub struct ProfileStore {
    path: PathBuf,
}

impl ProfileStore {
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self { path: path.into() }
    }

    /// 默认位置：`%APPDATA%\JnWorkerStream\profiles\default.json`。
    pub fn default_store() -> Self {
        Self::new(default_profile_path())
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// 读；文件不存在返回默认值（首次运行不写盘）。
    pub fn load(&self) -> Result<Loaded, Error> {
        if !self.path.exists() {
            return Ok(Loaded {
                profile: Profile::default(),
                backup: None,
            });
        }
        let text = fs::read_to_string(&self.path).map_err(|source| Error::Io {
            path: self.path.clone(),
            source,
        })?;
        match serde_json::from_str::<Profile>(&text) {
            Ok(profile) => {
                if profile.schema_version > PROFILE_SCHEMA_VERSION {
                    return Err(Error::SchemaTooNew {
                        found: profile.schema_version,
                        supported: PROFILE_SCHEMA_VERSION,
                    });
                }
                Ok(Loaded {
                    profile,
                    backup: None,
                })
            }
            Err(_) => {
                // 原文备份后再回默认值：用户还能手工救回。
                let backup = self
                    .path
                    .with_file_name(format!("default.corrupt-{}.json", now_ms()));
                fs::copy(&self.path, &backup).map_err(|source| Error::Io {
                    path: backup.clone(),
                    source,
                })?;
                Ok(Loaded {
                    profile: Profile::default(),
                    backup: Some(backup),
                })
            }
        }
    }

    /// 原子替换写：`tmp` → 旧文件改名 `default.json.bak` → `tmp` 改名就位。
    ///
    /// 任何时刻至少有一份完整文件；Windows 上避免「删了再改名」的崩溃窗口。
    pub fn save(&self, profile: &Profile) -> Result<(), Error> {
        if profile.schema_version > PROFILE_SCHEMA_VERSION {
            return Err(Error::SchemaTooNew {
                found: profile.schema_version,
                supported: PROFILE_SCHEMA_VERSION,
            });
        }
        let parent = self
            .path
            .parent()
            .ok_or_else(|| Error::Invalid("profile 路径没有父目录".to_string()))?;
        fs::create_dir_all(parent).map_err(|source| Error::Io {
            path: parent.to_path_buf(),
            source,
        })?;

        let body = serde_json::to_string_pretty(profile)?;
        let temp = self.path.with_extension("json.tmp");
        fs::write(&temp, body).map_err(|source| Error::Io {
            path: temp.clone(),
            source,
        })?;

        let backup = self.path.with_extension("json.bak");
        if self.path.exists() {
            if backup.exists() {
                fs::remove_file(&backup).map_err(|source| Error::Io {
                    path: backup.clone(),
                    source,
                })?;
            }
            fs::rename(&self.path, &backup).map_err(|source| Error::Io {
                path: self.path.clone(),
                source,
            })?;
        }
        if let Err(source) = fs::rename(&temp, &self.path) {
            // 就位失败：把备份改回来，避免配置凭空消失。
            if backup.exists() {
                let _ = fs::rename(&backup, &self.path);
            }
            return Err(Error::Io {
                path: self.path.clone(),
                source,
            });
        }
        Ok(())
    }
}

/// `%APPDATA%\JnWorkerStream\profiles\default.json`；其它平台退回临时目录。
pub fn default_profile_path() -> PathBuf {
    let base = std::env::var_os("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("JnWorkerStream")
        .join(PROFILE_DIR)
        .join(PROFILE_FILE)
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../target/test-tmp")
            .join(format!("kb-profile-{label}-{nanos}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn sample_key() -> ProfileKey {
        ProfileKey {
            route: "deviceMacro".to_string(),
            name: Some("开发环境".to_string()),
            macro_steps: vec![ProfileStep {
                id: "s1".to_string(),
                kind: "keys".to_string(),
                keys: "Ctrl+C".to_string(),
                usage: Some(0x06),
                modifier: Some(0x01),
                delay_ms: 30,
                report: "keyboard".to_string(),
                consumer_usage: None,
            }],
            ..ProfileKey::default()
        }
    }

    #[test]
    fn missing_file_returns_default_without_writing() {
        let dir = temp_dir("missing");
        let store = ProfileStore::new(dir.join("default.json"));
        let loaded = store.load().unwrap();
        assert!(loaded.backup.is_none());
        assert_eq!(loaded.profile.schema_version, PROFILE_SCHEMA_VERSION);
        assert!(!store.path().exists(), "首次读取不应创建文件");
    }

    #[test]
    fn roundtrip_preserves_key_fields() {
        let dir = temp_dir("roundtrip");
        let store = ProfileStore::new(dir.join("profiles").join("default.json"));
        let mut profile = Profile::default();
        profile.put_key(3, sample_key()).unwrap();
        store.save(&profile).unwrap();

        let loaded = store.load().unwrap();
        assert_eq!(loaded.profile.keys.get(&3), Some(&sample_key()));
        assert!(loaded.profile.calibrated, "内置映射默认可信");
        // 写两次也不应残留 tmp。
        store.save(&loaded.profile).unwrap();
        assert!(!store.path().with_extension("json.tmp").exists());
        assert!(store.path().with_extension("json.bak").exists());
    }

    #[test]
    fn sync_metadata_and_action_id_roundtrip() {
        let dir = temp_dir("sync-meta");
        let store = ProfileStore::new(dir.join("default.json"));
        let mut profile = Profile::default();
        profile.last_synced_cfg_seq = Some(77);
        profile
            .put_key(
                13,
                ProfileKey {
                    route: "host".to_string(),
                    action_id: Some(9),
                    ..ProfileKey::default()
                },
            )
            .unwrap();
        store.save(&profile).unwrap();

        let loaded = store.load().unwrap();
        assert_eq!(loaded.profile.last_synced_cfg_seq, Some(77));
        assert_eq!(loaded.profile.keys.get(&13).unwrap().action_id, Some(9));
    }

    #[test]
    fn corrupt_file_is_backed_up_and_reset() {
        let dir = temp_dir("corrupt");
        let store = ProfileStore::new(dir.join("default.json"));
        fs::write(store.path(), "{ not json").unwrap();
        let loaded = store.load().unwrap();
        let backup = loaded.backup.expect("应产生损坏备份");
        assert!(backup.exists());
        assert_eq!(fs::read_to_string(backup).unwrap(), "{ not json");
        assert!(loaded.profile.keys.is_empty());
    }

    #[test]
    fn future_schema_is_rejected_not_overwritten() {
        let dir = temp_dir("future");
        let store = ProfileStore::new(dir.join("default.json"));
        let mut profile = Profile::default();
        profile.schema_version = PROFILE_SCHEMA_VERSION + 1;
        let error = store.save(&profile).unwrap_err();
        assert!(matches!(error, Error::SchemaTooNew { .. }));
    }

    #[test]
    fn delay_steps_do_not_count_toward_the_eight_step_limit() {
        let mut key = ProfileKey {
            route: "deviceMacro".to_string(),
            ..ProfileKey::default()
        };
        key.macro_steps = (0..8)
            .map(|index| ProfileStep {
                id: format!("s{index}"),
                kind: "keys".to_string(),
                usage: Some(0x04),
                ..ProfileStep::default()
            })
            .collect();
        key.macro_steps.push(ProfileStep {
            id: "d".to_string(),
            kind: "delay".to_string(),
            delay_ms: 30,
            ..ProfileStep::default()
        });
        let mut profile = Profile::default();
        profile
            .put_key(0, key)
            .expect("8 个按键步 + 1 个 delay 步应合法");
    }

    #[test]
    fn invalid_route_or_slot_is_rejected() {
        let mut profile = Profile::default();
        let bad = ProfileKey {
            route: "magic".to_string(),
            ..ProfileKey::default()
        };
        assert!(profile.put_key(0, bad).is_err());
        assert!(profile.put_key(SLOT_COUNT, ProfileKey::default()).is_err());
    }

    #[test]
    fn default_path_is_under_jnworkerstream() {
        let path = default_profile_path();
        assert!(path.ends_with(
            Path::new("JnWorkerStream")
                .join("profiles")
                .join("default.json")
        ));
    }
}
