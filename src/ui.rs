//! Native notification-area host. Slint's winit loop also pumps these Win32 messages.
use crate::{data::log, hook::Hook, session, settings_window, wide};
use std::{
    cell::Cell,
    io,
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Shell::*, WindowsAndMessaging::*},
    },
    core::w,
};

const TRAY: u32 = WM_APP + 7;
const OPEN: i32 = 120;
const EXIT: i32 = 121;
const PROFILE_BASE: usize = 1000;
const TITLE: &str = "LangTap";
thread_local! {
    static TASKBAR: Cell<u32> = const { Cell::new(0) };
    static HOST: Cell<HWND> = const { Cell::new(null_mut()) };
    static RESTART: Cell<bool> = const { Cell::new(false) };
}

fn put(out: &mut [u16], s: &str) {
    let max = out.len() - 1;
    for (slot, c) in out[..max].iter_mut().zip(s.encode_utf16()) {
        *slot = c;
    }
}
pub fn small_icon() -> HICON {
    unsafe {
        LoadImageW(
            GetModuleHandleW(null()),
            101usize as _,
            IMAGE_ICON,
            GetSystemMetrics(SM_CXSMICON),
            GetSystemMetrics(SM_CYSMICON),
            LR_SHARED,
        )
    }
}
fn tray(h: HWND, action: u32, notice: &str) -> bool {
    let mut data = NOTIFYICONDATAW {
        cbSize: size_of::<NOTIFYICONDATAW>() as _,
        hWnd: h,
        uID: 1,
        uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
        uCallbackMessage: TRAY,
        hIcon: small_icon(),
        ..Default::default()
    };
    put(&mut data.szTip, TITLE);
    if !notice.is_empty() {
        data.uFlags |= NIF_INFO;
        data.dwInfoFlags = NIIF_INFO;
        put(&mut data.szInfoTitle, TITLE);
        put(&mut data.szInfo, notice);
    }
    unsafe { Shell_NotifyIconW(action, &data) != 0 }
}
fn message(h: HWND, text: &str) {
    log(text);
    unsafe {
        MessageBoxW(
            h,
            wide(text).as_ptr(),
            wide(TITLE).as_ptr(),
            MB_OK | MB_ICONWARNING,
        );
    }
}
pub fn error(text: &str) {
    message(null_mut(), text)
}

pub fn large_icon() -> HICON {
    unsafe { LoadIconW(GetModuleHandleW(null()), 101usize as _) }
}

pub fn warning(text: String) {
    message(HOST.get(), &text);
}
pub fn notify(text: &str) {
    tray(HOST.get(), NIM_MODIFY, text);
}
pub fn quit(restart: bool) {
    RESTART.set(restart);
    let _ = slint::quit_event_loop();
}

fn menu(h: HWND) {
    unsafe {
        let m = CreatePopupMenu();
        if m.is_null() {
            return;
        }
        AppendMenuW(m, MF_STRING, OPEN as usize, w!("设置…"));
        let (profiles, selected) = settings_window::tray_profiles();
        let submenu = CreatePopupMenu();
        if !submenu.is_null() {
            for (i, p) in profiles.iter().enumerate() {
                let checked = if Some(&p.id) == selected.as_ref() {
                    MF_CHECKED
                } else {
                    0
                };
                let name = wide(&format!("{}  {}", p.group().1, p.name.replace('&', "&&")));
                AppendMenuW(
                    submenu,
                    MF_STRING | checked,
                    PROFILE_BASE + i,
                    name.as_ptr(),
                );
            }
            if profiles.is_empty() {
                AppendMenuW(submenu, MF_GRAYED, 0, w!("暂无可用输入法"));
            }
            if AppendMenuW(m, MF_POPUP, submenu as usize, w!("输入法配置")) == 0 {
                DestroyMenu(submenu);
            }
        }
        AppendMenuW(m, MF_SEPARATOR, 0, null());
        AppendMenuW(m, MF_STRING, EXIT as usize, w!("退出"));
        let mut pt = POINT::default();
        GetCursorPos(&mut pt);
        SetForegroundWindow(h);
        let choice = TrackPopupMenu(
            m,
            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
            pt.x,
            pt.y,
            0,
            h,
            null(),
        );
        DestroyMenu(m);
        PostMessageW(h, WM_NULL, 0, 0);
        if let Some(item) = (choice as usize)
            .checked_sub(PROFILE_BASE)
            .and_then(|i| profiles.get(i))
        {
            let id = item.id.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Err(e) = settings_window::select_from_tray(&id) {
                    warning(format!("无法切换输入法配置。\n{e}"));
                }
            });
        } else if choice != 0 {
            PostMessageW(h, WM_COMMAND, choice as usize, 0);
        }
    }
}

unsafe extern "system" fn dialog(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    match msg {
        WM_INITDIALOG => return 1,
        WM_SETTINGCHANGE | WM_THEMECHANGED => {
            let _ = slint::invoke_from_event_loop(settings_window::theme_changed);
        }
        WM_COMMAND if wp as i32 == OPEN => {
            let _ = slint::invoke_from_event_loop(|| {
                if let Err(e) = settings_window::open() {
                    warning(format!("无法打开设置。\n{e}"));
                }
            });
        }
        WM_COMMAND if wp as i32 == EXIT => {
            let _ = slint::invoke_from_event_loop(settings_window::request_exit);
        }
        TRAY => match lp as u32 {
            WM_RBUTTONUP | WM_CONTEXTMENU => menu(h),
            WM_LBUTTONDBLCLK => unsafe {
                PostMessageW(h, WM_COMMAND, OPEN as usize, 0);
            },
            _ => {}
        },
        m if m != 0 && m == TASKBAR.get() => {
            if !tray(h, NIM_ADD, "") {
                log("托盘图标恢复失败");
            }
        }
        _ => return 0,
    }
    1
}

struct Window(HWND);
impl Window {
    fn create() -> io::Result<Self> {
        unsafe {
            TASKBAR.set(RegisterWindowMessageW(w!("TaskbarCreated")));
            let h = CreateDialogParamW(
                GetModuleHandleW(null()),
                102usize as _,
                null_mut(),
                Some(dialog),
                0,
            );
            if h.is_null() {
                return Err(io::Error::last_os_error());
            }
            HOST.set(h);
            Ok(Self(h))
        }
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            HOST.set(null_mut());
            DestroyWindow(self.0);
        }
    }
}
struct Tray(HWND);
impl Drop for Tray {
    fn drop(&mut self) {
        tray(self.0, NIM_DELETE, "");
    }
}
pub fn run(notices: &[String], ready: Option<&str>) -> io::Result<bool> {
    let window = Window::create()?;
    let h = window.0;
    let _hook = Hook::start().map_err(|e| io::Error::other(format!("键盘钩子无法启动：{e}")))?;
    if !tray(h, NIM_ADD, "") {
        return Err(io::Error::other("系统托盘无法启动"));
    }
    let _tray = Tray(h);
    if let Some(name) = ready {
        session::notify(name)?
    }
    if !notices.is_empty() {
        let msg = notices.join("\n");
        log(&msg);
        tray(h, NIM_MODIFY, &msg);
    }

    RESTART.set(false);
    let result = slint::run_event_loop_until_quit();
    settings_window::hide();
    result.map_err(|e| io::Error::other(e.to_string()))?;
    Ok(RESTART.get())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires an interactive Windows desktop with Explorer"]
    fn tray_and_hook_lifecycle() {
        let _apt = crate::startup::Apartment::init().unwrap();
        for restart in [false, true] {
            slint::Timer::single_shot(std::time::Duration::from_millis(100), move || {
                if restart {
                    quit(true);
                } else {
                    unsafe {
                        PostMessageW(HOST.get(), WM_COMMAND, EXIT as usize, 0);
                    }
                }
            });
            assert_eq!(run(&[], None).unwrap(), restart);
        }
    }
}
