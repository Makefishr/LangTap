use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Debug, Default, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Method {
    #[default]
    KeyboardLayouts,
    // Keep writing the v3.2 key so an older binary can still read saved settings.
    #[serde(rename = "microsoft_pinyin_mode", alias = "ime_native_mode")]
    ImeNativeMode,
}

#[derive(Debug, Default, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToggleKey {
    #[default]
    Recommended,
    LeftShift,
    RightShift,
    LeftCtrl,
    RightCtrl,
    CtrlSpace,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImeSettings {
    pub switching_method: Method,
    pub block_ctrl_space: bool,
    pub block_win_space: bool,
    pub long_press_ms: u32,
    pub toggle_key: ToggleKey,
    pub secondary: Option<String>,
    pub allow_unknown_composition: bool,
}
impl Default for ImeSettings {
    fn default() -> Self {
        Self {
            switching_method: Method::default(),
            block_ctrl_space: true,
            block_win_space: true,
            long_press_ms: 1000,
            toggle_key: ToggleKey::Recommended,
            secondary: None,
            allow_unknown_composition: false,
        }
    }
}

impl ImeSettings {
    pub fn initial(legacy: Option<Self>, native: bool) -> Self {
        let mut options = legacy.unwrap_or_else(|| Self {
            switching_method: if native {
                Method::ImeNativeMode
            } else {
                Method::KeyboardLayouts
            },
            ..Self::default()
        });
        if !native {
            options.switching_method = Method::KeyboardLayouts;
        }
        options
    }
    fn valid(&self) -> bool {
        (200..=2000).contains(&self.long_press_ms)
            && self.long_press_ms.is_multiple_of(100)
            && self.secondary.as_ref().is_none_or(|v| !v.trim().is_empty())
    }
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub run_as_administrator: bool,
    pub disable_system_hotkeys: bool,
    pub autostart: Option<bool>,
    pub selected_ime: Option<String>,
    pub ime_profiles: BTreeMap<String, ImeSettings>,
    // Older settings store the profile fields at top level. Consume them once
    // when binding the first profile. New profiles never copy their neighbour.
    #[serde(
        flatten,
        deserialize_with = "legacy_fields",
        skip_serializing_if = "Option::is_none"
    )]
    pub legacy: Option<ImeSettings>,
}

// A legacy file with explicit default values is different from a new installation.
// Keep the flat fields until the first profile is chosen, including across CLI saves.
fn legacy_fields<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<ImeSettings>, D::Error> {
    let fields = serde_json::Map::<String, serde_json::Value>::deserialize(d)?;
    if ![
        "switching_method",
        "long_press_ms",
        "block_ctrl_space",
        "block_win_space",
    ]
    .iter()
    .any(|key| fields.contains_key(*key))
    {
        return Ok(None);
    }
    serde_json::from_value(fields.into())
        .map(Some)
        .map_err(serde::de::Error::custom)
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            run_as_administrator: false,
            disable_system_hotkeys: true,
            autostart: None,
            selected_ime: None,
            ime_profiles: BTreeMap::new(),
            legacy: None,
        }
    }
}
pub fn dir() -> PathBuf {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("USERPROFILE").unwrap_or_default())
                .join(r"AppData\Local")
        })
        .join("LangTap")
}

impl Settings {
    pub fn active(&self) -> ImeSettings {
        self.selected_ime
            .as_ref()
            .and_then(|key| self.ime_profiles.get(key))
            .or(self.legacy.as_ref())
            .cloned()
            .unwrap_or_default()
    }

    pub fn select(&mut self, id: &str, native: bool) {
        let first = self.selected_ime.is_none() && self.ime_profiles.is_empty();
        let legacy = self.legacy.take().filter(|_| first);
        self.ime_profiles
            .entry(id.to_owned())
            .or_insert_with(|| ImeSettings::initial(legacy, native));
        self.selected_ime = Some(id.to_owned());
    }

    pub fn read() -> io::Result<Self> {
        Self::read_from(&dir().join("settings.json"))
    }
    fn read_from(path: &Path) -> io::Result<Self> {
        match fs::read(path) {
            Ok(bytes) => decode(&bytes).map_err(|err| {
                let path = std::path::absolute(path).unwrap_or_else(|_| path.to_owned());
                let reason = if err.is_data() {
                    "配置项的类型或取值不正确".to_owned()
                } else {
                    format!("JSON 格式错误（第 {} 行，第 {} 列）", err.line(), err.column())
                };
                io::Error::new(io::ErrorKind::InvalidData, format!(
                    "无法读取配置文件，{reason}。\n{}\n原文件已保留。请修正文件，或先将它重命名后再启动，以使用默认设置。",
                    path.display()
                ))
            }),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(e),
        }
    }
    pub fn save(&self) -> io::Result<()> {
        self.save_to(&dir().join("settings.json"))
    }
    fn save_to(&self, path: &Path) -> io::Result<()> {
        // The file may have changed while the settings window was open.
        Self::read_from(path)?;
        save_json(path, self)
    }
}
fn decode(bytes: &[u8]) -> serde_json::Result<Settings> {
    let obj: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(bytes)?;
    let settings: Settings = serde_json::from_value(obj.into())?;
    if settings.legacy.as_ref().is_some_and(|p| !p.valid())
        || settings
            .selected_ime
            .as_ref()
            .is_some_and(|id| !settings.ime_profiles.contains_key(id))
        || settings.ime_profiles.iter().any(|(id, p)| {
            id.trim().is_empty() || !p.valid() || p.secondary.as_deref() == Some(id.as_str())
        })
    {
        return Err(serde::de::Error::custom("invalid IME configuration"));
    }
    Ok(settings)
}

fn temporary_name(timestamp_ns: u128) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    format!(
        ".settings-{}-{timestamp_ns}-{sequence}.tmp",
        std::process::id()
    )
}

pub fn save_json(path: &Path, data: &impl Serialize) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("无效的数据目录"))?;
    fs::create_dir_all(parent)?;
    let timestamp_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temp = parent.join(temporary_name(timestamp_ns));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&temp)?;
    let result = (move || {
        serde_json::to_writer_pretty(&mut file, data)?;
        file.write_all(b"\n")?;
        file.sync_all()
    })()
    .and_then(|_| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

const LOG_LIMIT: u64 = 1024 * 1024;
// Serializes writes and lets the settings window open the last successful destination.
static LOG_DIR: Mutex<Option<&'static Path>> = Mutex::new(None);

pub fn log_dir() -> io::Result<&'static Path> {
    LOG_DIR
        .lock()
        .map_err(|_| io::Error::other("无法获取日志位置"))?
        .ok_or_else(|| io::Error::other("尚未成功写入日志，请检查目录权限"))
}

fn append_log(root: &Path, entry: &str) -> io::Result<()> {
    let path = root.join("langtap.log");
    let open = || OpenOptions::new().create(true).append(true).open(&path);
    let rotate = || {
        // Replace the single backup in one rename, including on Windows.
        fs::rename(&path, root.join("langtap.log.1"))?;
        // An older build may have kept a second generation in this directory.
        // Only retire it once the new backup is in place.
        let _ = fs::remove_file(root.join("langtap.log.2"));
        open()
    };
    let mut file = open()?;
    let mut size = file.metadata()?.len();
    if size >= LOG_LIMIT {
        // Existing full log, or a previous rotation was blocked by another program.
        drop(file);
        file = rotate()?;
        size = 0;
    }
    file.write_all(entry.as_bytes())?;
    if size + entry.len() as u64 >= LOG_LIMIT {
        // Keep each record intact. The write already succeeded, so a failed rename
        // must not cause a duplicate record in the fallback directory.
        drop(file);
        let _ = rotate();
    }
    Ok(())
}

fn write_log<'a>(exe: Option<&'a Path>, fallback: &'a Path, entry: &str) -> io::Result<&'a Path> {
    if let Some(root) = exe.and_then(Path::parent)
        && append_log(root, entry).is_ok()
    {
        return Ok(root);
    }
    fs::create_dir_all(fallback)?;
    append_log(fallback, entry)?;
    Ok(fallback)
}

pub fn log(text: impl std::fmt::Display) {
    if cfg!(test) {
        return;
    }
    static EXE: OnceLock<Option<PathBuf>> = OnceLock::new();
    static FALLBACK: OnceLock<PathBuf> = OnceLock::new();
    let exe = EXE.get_or_init(|| std::env::current_exe().ok()).as_deref();
    let Ok(mut last) = LOG_DIR.lock() else { return };
    let mut t = Default::default();
    unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t) };
    let entry = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {text}\n",
        t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
    );
    if let Ok(root) = write_log(exe, FALLBACK.get_or_init(dir), &entry) {
        *last = Some(root);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn log_test_dir() -> PathBuf {
        let dir = std::env::temp_dir().join(temporary_name(0));
        fs::create_dir(&dir).unwrap();
        dir
    }

    #[test]
    fn logs_rotate_at_one_mib_and_replace_the_only_backup() {
        let root = log_test_dir();
        let exe = root.join("LangTap.exe");
        let fallback = root.join("AppData");
        let current = root.join("langtap.log");
        let backup = root.join("langtap.log.1");
        let write = |text: &str| {
            assert_eq!(write_log(Some(&exe), &fallback, text).unwrap(), root);
        };
        write(&"a".repeat(LOG_LIMIT as usize - 1));
        assert!(!backup.exists());
        fs::write(root.join("langtap.log.2"), "legacy").unwrap();
        write("\n");
        assert_eq!(fs::metadata(&backup).unwrap().len(), LOG_LIMIT);
        assert_eq!(fs::metadata(&current).unwrap().len(), 0);
        assert!(!root.join("langtap.log.2").exists());
        write(&"b".repeat(LOG_LIMIT as usize - 2));
        write("切换\n");
        let previous = fs::read_to_string(&backup).unwrap();
        assert!(previous.starts_with('b') && previous.ends_with("切换\n"));
        write("next\n");
        assert_eq!(fs::read_to_string(current).unwrap(), "next\n");
        assert_eq!(fs::read_dir(&root).unwrap().count(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn logs_use_appdata_only_when_needed_and_preserve_existing_files() {
        let root = log_test_dir();
        let fallback = root.join("user");
        let exe = root.join("LangTap.exe");
        let current = root.join("langtap.log");
        // A directory in place of the log blocks writes even for elevated tests.
        fs::create_dir(&current).unwrap();
        assert_eq!(
            write_log(Some(&exe), &fallback, "first\n").unwrap(),
            fallback
        );
        assert_eq!(write_log(None, &fallback, "second\n").unwrap(), fallback);
        fs::remove_dir(&current).unwrap();
        let full = vec![b'x'; LOG_LIMIT as usize];
        fs::write(&current, &full).unwrap();
        assert_eq!(write_log(Some(&exe), &fallback, "new\n").unwrap(), root);
        assert_eq!(fs::read(root.join("langtap.log.1")).unwrap(), full);
        assert_eq!(fs::read_to_string(current).unwrap(), "new\n");
        assert_eq!(
            fs::read_to_string(fallback.join("langtap.log")).unwrap(),
            "first\nsecond\n"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn blocked_rotation_retries_without_repeating_a_written_entry() {
        let root = log_test_dir();
        let exe = root.join("LangTap.exe");
        let fallback = root.join("user");
        let backup = root.join("langtap.log.1");
        fs::create_dir(&backup).unwrap();
        let entry = "x".repeat(LOG_LIMIT as usize);
        assert_eq!(write_log(Some(&exe), &fallback, &entry).unwrap(), root);
        assert!(!fallback.exists());
        fs::remove_dir(&backup).unwrap();
        assert_eq!(write_log(Some(&exe), &fallback, "after\n").unwrap(), root);
        assert_eq!(fs::read_to_string(backup).unwrap(), entry);
        assert_eq!(
            fs::read_to_string(root.join("langtap.log")).unwrap(),
            "after\n"
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn explicit_defaults_migrate_even_after_a_global_only_save() {
        let old = decode(br#"{"switching_method":"keyboard_layouts","long_press_ms":1000,"block_ctrl_space":true,"block_win_space":true}"#).unwrap();
        let mut upgraded = decode(&serde_json::to_vec(&old).unwrap()).unwrap();
        upgraded.select("tip:one", true);
        assert_eq!(upgraded.active().switching_method, Method::KeyboardLayouts);
        upgraded.select("tip:two", true);
        assert_eq!(upgraded.active().switching_method, Method::ImeNativeMode);
        let mut fresh = decode(br#"{"autostart":true}"#).unwrap();
        fresh.select("tip:one", true);
        assert_eq!(fresh.active().switching_method, Method::ImeNativeMode);
    }

    #[test]
    fn manual_profiles_preserve_old_values_once_and_survive_restarts() {
        let mut s = decode(br#"{"switching_method":"microsoft_pinyin_mode","long_press_ms":1300,"block_ctrl_space":false,"disable_system_hotkeys":false,"autostart":true}"#).unwrap();
        s.select("tip:a", true);
        let original = s.active();
        assert_eq!(original.long_press_ms, 1300);
        assert!(!original.block_ctrl_space);
        s.select("tip:b", true);
        assert_eq!(s.active().long_press_ms, 1000);
        assert!(s.active().block_ctrl_space);
        let second = s.ime_profiles.get_mut("tip:b").unwrap();
        second.toggle_key = ToggleKey::RightShift;
        second.long_press_ms = 500;
        second.block_win_space = false;
        second.secondary = Some("tip:a".into());
        let encoded = serde_json::to_vec(&s).unwrap();
        let mut restored = decode(&encoded).unwrap();
        assert_eq!(restored, s);
        restored.select("tip:a", true);
        assert_eq!(restored.active(), original);
        restored.select("tip:b", true);
        assert_eq!(restored.active(), s.active());
        assert!(!restored.disable_system_hotkeys);
        assert_eq!(restored.autostart, Some(true));
    }

    #[test]
    fn invalid_profiles_cannot_overwrite_settings() {
        for bad in [
            r#"{"selected_ime":"missing","ime_profiles":{}}"#,
            r#"{"ime_profiles":{"a":{"long_press_ms": 251}}}"#,
            r#"{"ime_profiles":{"a":{"secondary":"a"}}}"#,
            r#"{"ime_profiles":{"a":{"toggle_key":"something_else"}}}"#,
        ] {
            assert!(decode(bad.as_bytes()).is_err());
        }
    }

    #[test]
    fn long_press_settings() {
        assert_eq!(decode(b"{}").unwrap().active().long_press_ms, 1000);
        for v in (200..=2000).step_by(100) {
            let s = Settings {
                legacy: Some(ImeSettings {
                    long_press_ms: v,
                    ..Default::default()
                }),
                ..Settings::default()
            };
            assert_eq!(decode(&serde_json::to_vec(&s).unwrap()).unwrap(), s);
        }
        for json in [
            r#"{"long_press_ms":0}"#,
            r#"{"long_press_ms":100}"#,
            r#"{"long_press_ms":250}"#,
            r#"{"long_press_ms":2100}"#,
            r#"{"long_press_ms":null}"#,
            r#"{"long_press_ms":"1000"}"#,
        ] {
            assert!(decode(json.as_bytes()).is_err(), "{json}");
        }
    }
    #[test]
    fn old_settings() {
        let s = decode(br#"{"switching_method":"microsoft_pinyin_mode","unknown":42}"#).unwrap();
        assert_eq!(s.active().switching_method, Method::ImeNativeMode);
        let generic = decode(br#"{"switching_method":"ime_native_mode"}"#).unwrap();
        assert_eq!(s, generic);
        assert_eq!(
            serde_json::to_value(generic).unwrap()["switching_method"],
            "microsoft_pinyin_mode"
        );
        assert!(s.active().block_ctrl_space && s.disable_system_hotkeys);
        assert_eq!(s.autostart, None);
        assert_eq!(decode(&serde_json::to_vec(&s).unwrap()).unwrap(), s);
    }
    #[test]
    fn win_space_is_blocked_by_default_but_can_be_released_independently() {
        let old = decode(br#"{"switching_method":"microsoft_pinyin_mode"}"#).unwrap();
        let new =
            decode(br#"{"switching_method":"microsoft_pinyin_mode","block_win_space":false}"#)
                .unwrap();
        assert_ne!(old, new);
        assert_eq!(old.active().block_ctrl_space, new.active().block_ctrl_space);
        assert_eq!(serde_json::to_value(old).unwrap()["block_win_space"], true);
        assert_eq!(serde_json::to_value(new).unwrap()["block_win_space"], false);
    }

    #[test]
    fn invalid_settings_are_not_silently_overwritten() {
        for s in [
            "[]",
            "null",
            r#"{"autostart":0}"#,
            r#"{"block_ctrl_space":null}"#,
            r#"{"block_win_space":null}"#,
            r#"{"switching_method":"other"}"#,
        ] {
            assert!(decode(s.as_bytes()).is_err());
        }
    }
    #[test]
    fn invalid_file_reports_full_path_and_preserves_contents() {
        let directory = std::env::temp_dir().join(temporary_name(0));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("settings.json");
        let before = Settings::read_from(&path).unwrap();
        for bytes in ["{", r#"{"autostart":42}"#] {
            fs::write(&path, bytes).unwrap();
            let err = Settings::read_from(&path).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidData);
            let message = err.to_string();
            assert!(message.contains("原文件已保留"));
            assert!(message.contains(&path.display().to_string()));
            assert!(!message.contains("invalid type"));
            assert_eq!(
                before.save_to(&path).unwrap_err().kind(),
                io::ErrorKind::InvalidData
            );
            assert_eq!(fs::read_to_string(&path).unwrap(), bytes);
        }
        fs::remove_file(path).unwrap();
        fs::remove_dir(directory).unwrap();
    }
    #[test]
    fn distinct_names_with_the_same_clock_tick() {
        assert_ne!(temporary_name(123), temporary_name(123));
    }
    #[test]
    fn replace_existing() {
        let path = std::env::temp_dir().join(format!("langtap-test-{}.json", std::process::id()));
        let mut s = Settings::default();
        save_json(&path, &s).unwrap();
        s.autostart = Some(true);
        save_json(&path, &s).unwrap();
        assert_eq!(decode(&fs::read(&path).unwrap()).unwrap(), s);
        fs::remove_file(path).unwrap();
    }
}
