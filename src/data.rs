use serde::{Deserialize, Serialize};
use std::{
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
    MicrosoftPinyinMode,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub run_as_administrator: bool,
    pub switching_method: Method,
    pub disable_system_hotkeys: bool,
    pub block_ctrl_space: bool,
    pub autostart: Option<bool>,
    pub long_press_ms: u32,
}
impl Default for Settings {
    fn default() -> Self {
        Self {
            run_as_administrator: false,
            switching_method: Method::default(),
            disable_system_hotkeys: true,
            block_ctrl_space: true,
            autostart: None,
            long_press_ms: 1000,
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
    if !(200..=2000).contains(&settings.long_press_ms)
        || !settings.long_press_ms.is_multiple_of(100)
    {
        return Err(serde::de::Error::custom("invalid long_press_ms"));
    }
    Ok(settings)
}

fn temporary_name(nonce: u128) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let sequence = NEXT.fetch_add(1, Ordering::Relaxed);
    format!(".settings-{}-{nonce}-{sequence}.tmp", std::process::id())
}

pub fn save_json(path: &Path, data: &impl Serialize) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other("无效的数据目录"))?;
    fs::create_dir_all(parent)?;
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temp = parent.join(temporary_name(nonce));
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

pub fn log(text: impl std::fmt::Display) {
    if cfg!(test) {
        return;
    }
    static LOCK: Mutex<()> = Mutex::new(());
    static DIR: OnceLock<PathBuf> = OnceLock::new();
    let Ok(_lock) = LOCK.lock() else { return };
    let root = DIR.get_or_init(dir);
    let _ = fs::create_dir_all(root);
    let path = root.join("langtap.log");
    if fs::metadata(&path).is_ok_and(|m| m.len() >= 1024 * 1024) {
        let prev = root.join("langtap.log.1");
        let _ = fs::rename(&prev, root.join("langtap.log.2"));
        let _ = fs::rename(&path, prev);
    }
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let mut t = Default::default();
        unsafe { windows_sys::Win32::System::SystemInformation::GetLocalTime(&mut t) };
        let _ = writeln!(
            f,
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {text}",
            t.wYear, t.wMonth, t.wDay, t.wHour, t.wMinute, t.wSecond
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn long_press_settings() {
        assert_eq!(decode(b"{}").unwrap().long_press_ms, 1000);
        for v in (200..=2000).step_by(100) {
            let s = Settings {
                long_press_ms: v,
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
        assert_eq!(s.switching_method, Method::MicrosoftPinyinMode);
        assert!(s.block_ctrl_space && s.disable_system_hotkeys);
        assert_eq!(s.autostart, None);
        assert_eq!(decode(&serde_json::to_vec(&s).unwrap()).unwrap(), s);
    }
    #[test]
    fn invalid_settings_are_not_silently_overwritten() {
        for s in [
            "[]",
            "null",
            r#"{"autostart":0}"#,
            r#"{"block_ctrl_space":null}"#,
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
