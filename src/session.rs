use crate::wide;
use std::{
    io,
    os::windows::ffi::OsStrExt,
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Security::{
            Authentication::Identity::{GetUserNameExW, NameSamCompatible},
            Authorization::ConvertSidToStringSidW,
            *,
        },
        System::{Com::CoCreateGuid, Threading::*},
        UI::Shell::*,
    },
    core::w,
};

const PREFIX: &str = r"Local\LangTap.ElevationReady.";
const TIMEOUT: u32 = 30000;
struct Handle(HANDLE);
impl Handle {
    fn new(raw: HANDLE) -> io::Result<Self> {
        if raw.is_null() {
            Err(io::Error::last_os_error())
        } else {
            Ok(Self(raw))
        }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}

pub fn admin() -> bool {
    unsafe { IsUserAnAdmin() != 0 }
}
/// Use the token's SAM name, never a caller-supplied USERDOMAIN / USERNAME.
pub fn sam_name() -> Option<String> {
    let mut buf = vec![0u16; 256];
    let mut len = buf.len() as u32;
    unsafe {
        if !GetUserNameExW(NameSamCompatible, buf.as_mut_ptr(), &mut len) {
            if GetLastError() != ERROR_MORE_DATA || len == 0 {
                return None;
            }
            buf.resize(len as usize, 0);
            if !GetUserNameExW(NameSamCompatible, buf.as_mut_ptr(), &mut len) {
                return None;
            }
        }
    }
    String::from_utf16(&buf[..len as usize])
        .ok()
        .filter(|s| s.contains('\\'))
}

pub fn sid() -> io::Result<String> {
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        let token = Handle::new(token)?;
        // TOKEN_USER followed by its variable length SID, aligned for pointer access.
        let mut buffer = [0usize; 64];
        let mut size = 0;
        if GetTokenInformation(
            token.0,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            size_of_val(&buffer) as u32,
            &mut size,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        let user = &*buffer.as_ptr().cast::<TOKEN_USER>();
        let mut text = null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
            return Err(io::Error::last_os_error());
        }
        let mut n = 0;
        while *text.add(n) != 0 {
            n += 1;
        }
        let result = String::from_utf16_lossy(std::slice::from_raw_parts(text, n));
        LocalFree(text.cast());
        Ok(result)
    }
}

pub struct Instance(Handle);
impl Instance {
    pub fn acquire(wait: u32) -> io::Result<Option<Self>> {
        Self::named(r"Global\LangTap_SingleInstance", wait)
    }

    // The CLI deliberately runs alongside the tray. Serialize their read/modify/
    // write sections, but never wait for a UAC child while holding this mutex.
    pub fn settings_write() -> io::Result<Self> {
        let name = format!(r"Global\LangTap.SettingsWrite.{}", sid()?);
        Self::named(&name, 5000)?.ok_or_else(|| io::Error::other("其他实例正在更新设置，请重试。"))
    }

    fn named(name: &str, wait: u32) -> io::Result<Option<Self>> {
        unsafe {
            // CreateMutexW requests full access when the mutex exists. A standard
            // process can still wait for an elevated owner's mutex with these rights.
            let h = Handle::new(CreateMutexExW(
                null(),
                wide(name).as_ptr(),
                0,
                SYNCHRONIZATION_SYNCHRONIZE | MUTEX_MODIFY_STATE,
            ))?;
            match WaitForSingleObject(h.0, wait) {
                WAIT_OBJECT_0 | WAIT_ABANDONED => Ok(Some(Self(h))),
                WAIT_TIMEOUT => Ok(None),
                _ => Err(io::Error::last_os_error()),
            }
        }
    }
}
impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            ReleaseMutex(self.0.0);
        }
    }
}

fn launch_error(error: io::Error) -> io::Error {
    if error.raw_os_error() == Some(ERROR_CANCELLED as i32) {
        io::Error::other("已取消管理员权限请求")
    } else {
        error
    }
}

fn launch(args: &str) -> io::Result<Handle> {
    let exe = std::env::current_exe()?;
    let path: Vec<_> = exe.as_os_str().encode_wide().chain([0]).collect();
    let directory: Vec<_> = exe
        .parent()
        .ok_or_else(|| io::Error::other("无法确定程序所在目录"))?
        .as_os_str()
        .encode_wide()
        .chain([0])
        .collect();
    let args = wide(args);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as _,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: path.as_ptr(),
        lpDirectory: directory.as_ptr(),
        lpParameters: args.as_ptr(),
        nShow: 1,
        ..Default::default()
    };
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        return Err(launch_error(io::Error::last_os_error()));
    }
    Handle::new(info.hProcess)
}
pub fn elevated_cli(enable: bool) -> io::Result<()> {
    let cmd = if enable { "--install" } else { "--uninstall" };
    let h = launch(&format!("{cmd} --elevated-cli-child"))?;
    let mut code = 1;
    unsafe {
        if WaitForSingleObject(h.0, TIMEOUT) != WAIT_OBJECT_0
            || GetExitCodeProcess(h.0, &mut code) == 0
            || code != 0
        {
            return Err(io::Error::other(
                "管理员命令未确认成功，请检查启动设置和日志",
            ));
        }
    }
    Ok(())
}
pub fn valid_event(name: &str) -> bool {
    name.strip_prefix(PREFIX)
        .is_some_and(|id| id.len() == 32 && id.bytes().all(|c| c.is_ascii_hexdigit()))
}
pub fn notify(name: &str) -> io::Result<()> {
    if !admin() || !valid_event(name) {
        return Err(io::Error::other("管理员重启参数无效"));
    }
    unsafe {
        let h = Handle::new(OpenEventW(EVENT_MODIFY_STATE, 0, wide(name).as_ptr()))?;
        if SetEvent(h.0) == 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}
pub fn handoff(instance: Instance) -> io::Result<()> {
    unsafe {
        let mut id = std::mem::zeroed();
        if CoCreateGuid(&mut id) < 0 {
            return Err(io::Error::other("无法生成启动标识"));
        }
        let name = format!(
            "{PREFIX}{:08x}{:04x}{:04x}{:016x}",
            id.data1,
            id.data2,
            id.data3,
            u64::from_be_bytes(id.data4)
        );
        let event = Handle::new(CreateEventW(null(), 1, 0, wide(&name).as_ptr()))?;
        let child = launch(&format!("--elevated-restart {name}"))?;
        drop(instance);
        match WaitForMultipleObjects(2, [event.0, child.0].as_ptr(), 0, TIMEOUT) {
            WAIT_OBJECT_0 if WaitForSingleObject(child.0, 0) == WAIT_TIMEOUT => Ok(()),
            WAIT_TIMEOUT => {
                TerminateProcess(child.0, 1);
                WaitForSingleObject(child.0, 5000);
                Err(io::Error::other("管理员实例启动超时"))
            }
            _ => Err(io::Error::other("管理员实例未能完成启动")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn settings_writers_exclude_each_other_and_release_on_drop() {
        let name = format!(r"Local\LangTap.TestWrite.{}", std::process::id());
        let first = Instance::named(&name, 0).unwrap().unwrap();
        let second = || {
            std::thread::scope(|s| {
                s.spawn(|| Instance::named(&name, 0).unwrap().is_some())
                    .join()
                    .unwrap()
            })
        };
        assert!(!second());
        drop(first);
        assert!(second());
    }
    #[test]
    fn cancellation_is_localized_without_masking_other_errors() {
        assert_eq!(
            launch_error(io::Error::from_raw_os_error(1223)).to_string(),
            "已取消管理员权限请求"
        );
        assert_eq!(
            launch_error(io::Error::from_raw_os_error(5)).raw_os_error(),
            Some(5)
        );
    }
    #[test]
    fn event_scope() {
        assert!(valid_event(&format!("{PREFIX}{}", "a".repeat(32))));
        for name in ["", PREFIX, r"Global\other", "arbitrary"] {
            assert!(!valid_event(name))
        }
    }
    #[test]
    fn user_sid() {
        assert!(sid().unwrap().starts_with("S-1-"));
    }
}
