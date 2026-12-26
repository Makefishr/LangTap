use crate::data::{dir, save_json};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeMap, fs, io};
use windows_sys::Win32::UI::WindowsAndMessaging::{SPI_SETLANGTOGGLE, SystemParametersInfoW};
use winreg::{
    RegKey, RegValue,
    enums::*,
    types::{FromRegValue, ToRegValue},
};

pub fn read(key: &str, name: &str) -> io::Result<Option<RegValue<'static>>> {
    match RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(key)
        .and_then(|k| k.get_raw_value(name))
    {
        Ok(v) => Ok(Some(v)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}
pub fn write(key: &str, name: &str, val: Option<&RegValue>) -> io::Result<()> {
    let root = RegKey::predef(HKEY_CURRENT_USER);
    if let Some(v) = val {
        root.create_subkey_with_flags(key, KEY_SET_VALUE)?
            .0
            .set_raw_value(name, v)
    } else {
        match root
            .open_subkey_with_flags(key, KEY_SET_VALUE)
            .and_then(|k| k.delete_value(name))
        {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }
}
const KEY: &str = r"Keyboard Layout\Toggle";
const NAMES: [&str; 3] = ["Hotkey", "Language Hotkey", "Layout Hotkey"];
type Backup = BTreeMap<String, Option<Entry>>;

#[derive(Serialize, Deserialize)]
struct Entry {
    data: Value,
    #[serde(rename = "type")]
    kind: usize,
    binary: bool,
}
fn invalid() -> io::Error {
    io::Error::other("系统快捷键备份无效，已停止写入")
}
impl Entry {
    fn encode(v: RegValue) -> io::Result<Self> {
        let (data, binary) = match v.vtype {
            REG_SZ | REG_EXPAND_SZ => (String::from_reg_value(&v)?.into(), false),
            REG_MULTI_SZ => (Vec::<String>::from_reg_value(&v)?.into(), false),
            REG_DWORD => (u32::from_reg_value(&v)?.into(), false),
            REG_QWORD => (u64::from_reg_value(&v)?.into(), false),
            _ => (STANDARD.encode(&v.bytes).into(), true),
        };
        Ok(Self {
            data,
            kind: v.vtype as usize,
            binary,
        })
    }
    fn decode(&self) -> io::Result<RegValue<'static>> {
        let kind = [
            REG_NONE,
            REG_SZ,
            REG_EXPAND_SZ,
            REG_BINARY,
            REG_DWORD,
            REG_DWORD_BIG_ENDIAN,
            REG_LINK,
            REG_MULTI_SZ,
            REG_RESOURCE_LIST,
            REG_FULL_RESOURCE_DESCRIPTOR,
            REG_RESOURCE_REQUIREMENTS_LIST,
            REG_QWORD,
        ]
        .into_iter()
        .nth(self.kind)
        .ok_or_else(invalid)?;
        let bytes = if self.binary {
            STANDARD
                .decode(self.data.as_str().ok_or_else(invalid)?)
                .map_err(|_| invalid())?
        } else {
            match kind {
                REG_SZ | REG_EXPAND_SZ => self
                    .data
                    .as_str()
                    .ok_or_else(invalid)?
                    .to_reg_value()
                    .bytes
                    .into_owned(),
                REG_DWORD => u32::try_from(self.data.as_u64().ok_or_else(invalid)?)
                    .map_err(|_| invalid())?
                    .to_le_bytes()
                    .to_vec(),
                REG_QWORD => self
                    .data
                    .as_u64()
                    .ok_or_else(invalid)?
                    .to_le_bytes()
                    .to_vec(),
                REG_MULTI_SZ => serde_json::from_value::<Vec<String>>(self.data.clone())?
                    .to_reg_value()
                    .bytes
                    .into_owned(),
                _ => return Err(invalid()),
            }
        };
        Ok(RegValue {
            vtype: kind,
            bytes: bytes.into(),
        })
    }
}
fn validate(b: &Backup) -> io::Result<Vec<Option<RegValue<'static>>>> {
    if b.len() != NAMES.len() {
        return Err(invalid());
    }
    NAMES
        .iter()
        .map(|name| {
            b.get(*name)
                .ok_or_else(invalid)?
                .as_ref()
                .map(Entry::decode)
                .transpose()
        })
        .collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hotkeys {
    Disable,
    Restore,
    RestoreIfPresent,
}

pub fn apply_hotkeys(action: Hotkeys) -> io::Result<()> {
    update(
        action,
        &dir().join("language_hotkeys_backup.json"),
        |name| read(KEY, name),
        |name, value| write(KEY, name, value),
        || unsafe { SystemParametersInfoW(SPI_SETLANGTOGGLE, 0, std::ptr::null_mut(), 0) != 0 },
    )
}

fn update(
    action: Hotkeys,
    path: &std::path::Path,
    mut get: impl FnMut(&str) -> io::Result<Option<RegValue<'static>>>,
    mut set: impl FnMut(&str, Option<&RegValue>) -> io::Result<()>,
    reload: impl FnOnce() -> bool,
) -> io::Result<()> {
    let disable = action == Hotkeys::Disable;
    let off = "3".to_reg_value();
    let backup: Backup = match fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes)?,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            match action {
                Hotkeys::Restore => {
                    return Err(io::Error::other(
                        "找不到原始快捷键备份，未恢复系统快捷键。请放回 language_hotkeys_backup.json 后重试，或在 Windows「高级键盘设置」中手动设置。",
                    ));
                }
                Hotkeys::RestoreIfPresent => return Ok(()),
                Hotkeys::Disable => {}
            }
            let mut b = Backup::new();
            let mut already_disabled = true;
            for name in NAMES {
                let original = get(name)?;
                already_disabled &= original.as_ref() == Some(&off);
                b.insert(name.into(), original.map(Entry::encode).transpose()?);
            }
            if already_disabled {
                // No change is needed. After backup loss these may be our own
                // writes, so saving them as the user's originals would be false.
                return Ok(());
            }
            save_json(path, &b)?;
            b
        }
        Err(e) => return Err(e),
    };
    // Validate every entry before the first registry write. A failed reload keeps the backup.
    let original = validate(&backup)?;
    for (name, value) in NAMES.into_iter().zip(original) {
        set(name, if disable { Some(&off) } else { value.as_ref() })?;
    }
    if !reload() {
        return Err(io::Error::other(
            "快捷键已写入，Windows 未重新载入，请注销后重新登录",
        ));
    }
    if !disable {
        fs::remove_file(path)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use Hotkeys::*;

    #[test]
    fn a_requested_restore_must_not_succeed_without_a_backup() {
        let path =
            std::env::temp_dir().join(format!("missing-hotkeys-{}.json", std::process::id()));
        let run = |action| update(action, &path, |_| panic!(), |_, _| panic!(), || panic!());
        let err = run(Restore).unwrap_err().to_string();
        assert!(err.contains("备份") && err.contains("高级键盘设置"));
        run(RestoreIfPresent).unwrap();
        assert!(!path.exists());
    }
    #[test]
    fn restarting_after_backup_loss_does_not_replace_the_original_with_disabled_values() {
        let path = std::env::temp_dir().join(format!("lost-hotkeys-{}.json", std::process::id()));
        let off = |_: &str| Ok(Some("3".to_reg_value()));
        let mut writes = 0;
        update(
            Disable,
            &path,
            off,
            |_, _| {
                writes += 1;
                Ok(())
            },
            || true,
        )
        .unwrap();
        let replaced = path.exists();
        if replaced {
            fs::remove_file(&path).unwrap();
        }
        assert!(
            !replaced,
            "an already disabled registry cannot reconstruct the missing backup"
        );
        assert_eq!(writes, 0);
        assert!(update(Restore, &path, off, |_, _| panic!(), || panic!()).is_err());
    }

    #[test]
    fn retry_restore_without_touching_hkcu() {
        let path = std::env::temp_dir().join(format!("hotkeys-test-{}.json", std::process::id()));
        let get = |name: &str| Ok((name != "Hotkey").then(|| "2".to_reg_value()));
        let mut writes = 0;
        update(RestoreIfPresent, &path, get, |_, _| panic!(), || panic!()).unwrap();
        update(
            Disable,
            &path,
            get,
            |_, v| {
                assert!(path.exists());
                assert_eq!(v, Some(&"3".to_reg_value()));
                writes += 1;
                Ok(())
            },
            || true,
        )
        .unwrap();
        assert_eq!(writes, 3);
        let original = fs::read(&path).unwrap();
        update(Disable, &path, |_| panic!(), |_, _| Ok(()), || true).unwrap();
        assert_eq!(original, fs::read(&path).unwrap());
        assert!(
            update(
                Restore,
                &path,
                |_| panic!(),
                |_, _| Err(io::Error::other("denied")),
                || panic!()
            )
            .is_err()
        );
        assert!(update(Restore, &path, |_| panic!(), |_, _| Ok(()), || false).is_err());
        assert!(path.exists());
        update(
            Restore,
            &path,
            |_| panic!(),
            |name, v| {
                assert_eq!(get(name)?.as_ref(), v);
                Ok(())
            },
            || true,
        )
        .unwrap();
        assert!(!path.exists());
        fs::write(&path, b"{}").unwrap();
        assert!(update(Disable, &path, |_| panic!(), |_, _| panic!(), || panic!()).is_err());
        fs::remove_file(path).unwrap();
    }
    #[test]
    fn python_backup() {
        let mut b:Backup=serde_json::from_str(r#"{"Hotkey":{"type":1,"data":"2","binary":false},"Language Hotkey":null,"Layout Hotkey":{"type":3,"data":"Af8=","binary":true}}"#).unwrap();
        let values = validate(&b).unwrap();
        assert_eq!(values[0], Some("2".to_reg_value()));
        assert!(values[1].is_none());
        assert_eq!(&*values[2].as_ref().unwrap().bytes, &[1, 255]);
        b.get_mut("Layout Hotkey").unwrap().as_mut().unwrap().data = "??".into();
        assert!(validate(&b).is_err());
        b.remove("Layout Hotkey");
        assert!(validate(&b).is_err());
    }
    #[test]
    fn value_roundtrip() {
        for v in [
            "设置".to_reg_value(),
            123u32.to_reg_value(),
            42u64.to_reg_value(),
            vec!["a".to_owned(), "b".into()].to_reg_value(),
        ] {
            let expected = v.bytes.to_vec();
            assert_eq!(
                Entry::encode(v).unwrap().decode().unwrap().bytes.as_ref(),
                expected
            );
        }
    }
}
