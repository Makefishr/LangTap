use crate::{
    data::{self, Method, Settings, log},
    hook::Hook,
    registry, session, startup, wide,
};
use std::{
    cell::Cell,
    io,
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::{Dwm::DwmSetWindowAttribute, Gdi::*},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Controls::*, Input::KeyboardAndMouse::EnableWindow, Shell::*, WindowsAndMessaging::*,
        },
    },
    core::w,
};
use winreg::types::FromRegValue;
const TBM_GETPOS: u32 = WM_USER;

const TRAY: u32 = WM_APP + 7;
const OPEN: i32 = 120;
const EXIT: i32 = 121;
const LAYOUT: i32 = 110;
const PINYIN: i32 = 111;
const HOTKEYS: i32 = 112;
const CTRL: i32 = 113;
const ADMIN: i32 = 114;
const START: i32 = 115;
const LOGS: i32 = 116;
const SLIDER: i32 = 117;
const DURATION: i32 = 118;
const STATUS: i32 = 201;
const HINT: i32 = 202;
const TITLE: &str = "LangTap";
const BLOCKED_HINT: &str = "Windows 已禁用本程序自启。重新勾选后保存即可启用。";
thread_local! {
    static BASE:Cell<Settings>=Cell::new(Settings::default());
    static BLOCKED:Cell<bool>=const{Cell::new(false)};
    static DARK:Cell<bool>=const{Cell::new(false)};
    static TASKBAR:Cell<u32>=const{Cell::new(0)};
    static BUSY:Cell<bool>=const{Cell::new(false)};
}

fn put(out: &mut [u16], s: &str) {
    let max = out.len() - 1;
    for (slot, c) in out[..max].iter_mut().zip(s.encode_utf16()) {
        *slot = c;
    }
}
fn small_icon() -> HICON {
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

fn system_dark() -> bool {
    registry::read(
        r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
        "AppsUseLightTheme",
    )
    .ok()
    .flatten()
    .and_then(|v| u32::from_reg_value(&v).ok())
        == Some(0)
}
fn theme(h: HWND, dark: bool) {
    DARK.set(dark);
    unsafe {
        let on = i32::from(dark);
        DwmSetWindowAttribute(h, 20, (&on as *const i32).cast(), 4);
        for id in [
            IDOK, IDCANCEL, LOGS, LAYOUT, PINYIN, HOTKEYS, CTRL, ADMIN, START, SLIDER, 210, 211,
            212,
        ] {
            let control = GetDlgItem(h, id);
            if !dark {
                SetWindowTheme(control, null(), null());
            } else if matches!(id, IDOK | IDCANCEL | LOGS) {
                SetWindowTheme(control, w!("DarkMode_Explorer"), null());
            } else {
                SetWindowTheme(control, w!(""), w!(""));
            }
        }
        InvalidateRect(h, null(), 1);
    }
}
fn text(h: HWND, id: i32, value: &str) {
    unsafe {
        SetDlgItemTextW(h, id, wide(value).as_ptr());
    }
}
fn slider_position(h: HWND) -> u32 {
    unsafe { SendDlgItemMessageW(h, SLIDER, TBM_GETPOS, 0, 0) as u32 }
}
fn duration_text(h: HWND) {
    let pos = slider_position(h);
    text(h, DURATION, &format!("{}.{} 秒", pos / 10, pos % 10));
}
fn fill(h: HWND, s: Settings, blocked: bool) {
    BASE.set(s);
    BLOCKED.set(blocked);
    unsafe {
        CheckRadioButton(
            h,
            LAYOUT,
            PINYIN,
            if s.switching_method == Method::KeyboardLayouts {
                LAYOUT
            } else {
                PINYIN
            },
        );
        for (key, b) in [
            (HOTKEYS, s.disable_system_hotkeys),
            (CTRL, s.block_ctrl_space),
            (ADMIN, s.run_as_administrator),
            (START, baseline_start()),
        ] {
            CheckDlgButton(h, key, b as u32);
        }
        SendDlgItemMessageW(h, SLIDER, TBM_SETRANGE, 1, (2 | (20 << 16)) as isize);
        SendDlgItemMessageW(h, SLIDER, TBM_SETTICFREQ, 2, 0);
        SendDlgItemMessageW(h, SLIDER, TBM_SETLINESIZE, 0, 1);
        SendDlgItemMessageW(h, SLIDER, TBM_SETPAGESIZE, 0, 2);
        SendDlgItemMessageW(h, SLIDER, TBM_SETPOS, 1, (s.long_press_ms / 100) as isize);
        duration_text(h);
        EnableWindow(GetDlgItem(h, IDOK), 0);
    }
    text(
        h,
        STATUS,
        if session::admin() {
            "当前为管理员模式"
        } else {
            "当前为普通模式"
        },
    );
    text(h, HINT, if blocked { BLOCKED_HINT } else { "" });
}
fn baseline_start() -> bool {
    BASE.get().autostart == Some(true) && !BLOCKED.get()
}
fn pending(h: HWND) -> Settings {
    let checked = |id| unsafe { IsDlgButtonChecked(h, id) == BST_CHECKED };
    let start = checked(START);
    Settings {
        autostart: if start == baseline_start() {
            BASE.get().autostart
        } else {
            Some(start)
        },
        switching_method: if checked(PINYIN) {
            Method::MicrosoftPinyinMode
        } else {
            Method::KeyboardLayouts
        },
        block_ctrl_space: checked(CTRL),
        disable_system_hotkeys: checked(HOTKEYS),
        run_as_administrator: checked(ADMIN),
        long_press_ms: slider_position(h) * 100,
    }
}
fn start_changed(h: HWND) -> bool {
    (unsafe { IsDlgButtonChecked(h, START) } == BST_CHECKED) != baseline_start()
}
fn change_hint(s: Settings, start_changed: bool, elevated: bool) -> &'static str {
    if s == BASE.get() && !start_changed {
        if BLOCKED.get() { BLOCKED_HINT } else { "" }
    } else if s.run_as_administrator && !elevated {
        "保存后将请求管理员权限。取消授权后继续以普通模式运行。"
    } else if !s.run_as_administrator && elevated && BASE.get().run_as_administrator {
        "当前实例保留管理员权限，下次启动使用普通模式。"
    } else if start_changed && s.autostart == Some(true) && s.run_as_administrator {
        "将创建按需计划任务。请确保普通用户无法修改程序及其目录。"
    } else if start_changed && s.autostart == Some(true) {
        "保存后将在 Windows 启动应用中启用本程序。"
    } else if BASE.get().disable_system_hotkeys && !s.disable_system_hotkeys {
        "将恢复原有系统快捷键，必要时请注销后重新登录。"
    } else {
        ""
    }
}
fn changed(h: HWND) {
    let s = pending(h);
    let explicit = start_changed(h);
    let dirty = s != BASE.get() || explicit;
    text(h, HINT, change_hint(s, explicit, session::admin()));
    unsafe {
        EnableWindow(GetDlgItem(h, IDOK), dirty as i32);
    }
}

fn open(h: HWND) -> io::Result<()> {
    unsafe {
        if IsWindowVisible(h) == 0 {
            let mut s = Settings::read()?;
            if s.autostart.is_none() {
                s.autostart = Some(startup::Startup::connect()?.registered()?);
            }
            let blocked = s.autostart == Some(true) && startup::disabled()?;
            theme(h, system_dark());
            fill(h, s, blocked);
        }
        ShowWindow(h, SW_RESTORE);
        SetForegroundWindow(h);
    }
    Ok(())
}
fn save(h: HWND) -> io::Result<()> {
    let settings = pending(h);
    let explicit = start_changed(h);
    if settings == BASE.get() && !explicit {
        return Ok(());
    }
    let (elevate, warnings) = crate::save_settings(settings, explicit)?;
    if !warnings.is_empty() {
        message(
            h,
            &format!("已保存，部分设置尚未生效。\n{}", warnings.join("\n")),
        );
    }
    unsafe {
        ShowWindow(h, SW_HIDE);
        if elevate {
            PostQuitMessage(1);
        } else if session::admin()
            && BASE.get().run_as_administrator
            && !settings.run_as_administrator
        {
            tray(h, NIM_MODIFY, "下次启动将使用普通模式。");
        }
    }
    Ok(())
}
fn command(h: HWND, id: i32) -> io::Result<()> {
    match id {
        OPEN => open(h)?,
        EXIT => unsafe { PostQuitMessage(0) },
        IDOK => save(h)?,
        IDCANCEL => unsafe {
            ShowWindow(h, SW_HIDE);
        },
        LAYOUT | PINYIN => {
            unsafe {
                CheckRadioButton(h, LAYOUT, PINYIN, id);
            }
            changed(h);
        }
        HOTKEYS..=START => changed(h),
        LOGS => {
            std::fs::create_dir_all(data::dir())?;
            let path = wide(&data::dir().to_string_lossy());
            if unsafe { ShellExecuteW(h, w!("open"), path.as_ptr(), null(), null(), SW_SHOWNORMAL) }
                as usize
                <= 32
            {
                return Err(io::Error::other("无法打开日志文件夹"));
            }
        }
        _ => {}
    }
    Ok(())
}
fn menu(h: HWND) {
    unsafe {
        let m = CreatePopupMenu();
        if m.is_null() {
            return;
        }
        AppendMenuW(m, MF_STRING, OPEN as usize, w!("设置…"));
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
        if choice != 0 {
            PostMessageW(h, WM_COMMAND, choice as usize, 0);
        }
    }
}
unsafe extern "system" fn dialog(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> isize {
    match msg {
        WM_INITDIALOG => {
            unsafe {
                SendMessageW(h, WM_SETICON, ICON_SMALL as usize, small_icon() as isize);
                let large = LoadIconW(GetModuleHandleW(null()), 101usize as _);
                SendMessageW(h, WM_SETICON, ICON_BIG as usize, large as isize);
            }
            text(h, 200, concat!("LangTap  ·  ", env!("CARGO_PKG_VERSION")));
        }
        WM_SETTINGCHANGE if unsafe { IsWindowVisible(h) } != 0 => {
            let dark = system_dark();
            if dark != DARK.get() {
                theme(h, dark);
            }
            return 0;
        }
        WM_CLOSE => unsafe {
            ShowWindow(h, SW_HIDE);
        },
        WM_HSCROLL if !BUSY.get() && lp as HWND == unsafe { GetDlgItem(h, SLIDER) } => {
            duration_text(h);
            changed(h);
            return 1;
        }
        WM_COMMAND => {
            if (wp >> 16) == 0 && !BUSY.replace(true) {
                if let Err(e) = command(h, (wp & 0xffff) as i32) {
                    message(h, &format!("操作未完成。\n{e}"));
                }
                BUSY.set(false);
            }
        }
        TRAY if !BUSY.get() => match lp as u32 {
            WM_RBUTTONUP | WM_CONTEXTMENU => menu(h),
            WM_LBUTTONDBLCLK => unsafe {
                PostMessageW(h, WM_COMMAND, OPEN as usize, 0);
            },
            _ => {}
        },
        WM_CTLCOLORDLG | WM_CTLCOLORSTATIC | WM_CTLCOLORBTN if DARK.get() => unsafe {
            let dc = wp as HDC;
            SetTextColor(dc, 0x00f0f0f0);
            SetBkColor(dc, 0x00232323);
            SetDCBrushColor(dc, 0x00232323);
            return GetStockObject(DC_BRUSH) as isize;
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
            let controls = INITCOMMONCONTROLSEX {
                dwSize: std::mem::size_of::<INITCOMMONCONTROLSEX>() as u32,
                dwICC: ICC_BAR_CLASSES,
            };
            if InitCommonControlsEx(&controls) == 0 {
                return Err(io::Error::last_os_error());
            }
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
            Ok(Self(h))
        }
    }
}
impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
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
    unsafe {
        let mut msg = MSG::default();
        loop {
            match GetMessageW(&mut msg, null_mut(), 0, 0) {
                -1 => return Err(io::Error::last_os_error()),
                0 => return Ok(msg.wParam == 1),
                _ => {
                    if IsDialogMessageW(h, &msg) == 0 {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
    fn caption(h: HWND, id: i32) -> String {
        let mut buf = [0u16; 128];
        let n = unsafe { GetDlgItemTextW(h, id, buf.as_mut_ptr(), buf.len() as i32) };
        String::from_utf16_lossy(&buf[..n as usize])
    }

    #[test]
    fn dark_controls_and_window_icon_sizes() {
        let window = Window::create().unwrap();
        let h = window.0;
        unsafe {
            for (kind, cx, cy) in [
                (ICON_SMALL, SM_CXSMICON, SM_CYSMICON),
                (ICON_BIG, SM_CXICON, SM_CYICON),
            ] {
                let icon = SendMessageW(h, WM_GETICON, kind as usize, 0) as HICON;
                let mut info = ICONINFO::default();
                assert_ne!(GetIconInfo(icon, &mut info), 0);
                let mut bm = BITMAP::default();
                let copied = GetObjectW(
                    info.hbmColor,
                    size_of::<BITMAP>() as i32,
                    (&mut bm as *mut BITMAP).cast(),
                );
                DeleteObject(info.hbmColor);
                DeleteObject(info.hbmMask);
                assert_ne!(copied, 0);
                assert_eq!(
                    (bm.bmWidth, bm.bmHeight),
                    (GetSystemMetrics(cx), GetSystemMetrics(cy))
                );
            }
            for dark in [true, false, true] {
                theme(h, dark);
                assert_eq!(DARK.get(), dark);
                if dark {
                    for id in [
                        LAYOUT, PINYIN, HOTKEYS, CTRL, ADMIN, START, SLIDER, 210, 211, 212,
                    ] {
                        assert_eq!(GetWindowTheme(GetDlgItem(h, id)), 0, "control {id}");
                    }
                    let dc = GetDC(h);
                    SendMessageW(
                        h,
                        WM_CTLCOLORSTATIC,
                        dc as usize,
                        GetDlgItem(h, CTRL) as isize,
                    );
                    let colors = (GetTextColor(dc), GetBkColor(dc));
                    ReleaseDC(h, dc);
                    assert_eq!(colors, (0xf0f0f0, 0x232323));
                }
            }
        }
    }

    #[test]
    fn ordinary_edits_do_not_repeat_elevation_hint() {
        let s = Settings::default();
        BASE.set(s);
        let edit = Settings {
            block_ctrl_space: false,
            ..s
        };
        assert_eq!(change_hint(edit, false, true), "");
        BASE.set(Settings {
            run_as_administrator: true,
            ..s
        });
        assert!(change_hint(edit, false, true).contains("下次启动使用普通模式"));
    }

    #[test]
    #[ignore = "requires an interactive Windows desktop with Explorer"]
    fn tray_and_hook_lifecycle() {
        let _apt = startup::Apartment::init().unwrap();
        for _ in 0..2 {
            unsafe {
                let mut msg = MSG::default();
                PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
                PostQuitMessage(0);
            }
            assert!(!run(&[], None).unwrap());
        }
    }
    #[test]
    fn native_settings_dialog() {
        let window = Window::create().unwrap();
        let h = window.0;
        theme(h, true);
        assert!(caption(h, HOTKEYS).starts_with("关闭系统语言切换快捷键"));
        let s = Settings {
            autostart: Some(true),
            ..Settings::default()
        };
        fill(h, s, true);
        assert_eq!(pending(h), s);
        unsafe {
            assert_eq!(slider_position(h), 10);
            assert_eq!(caption(h, DURATION), "1.0 秒");
            assert_eq!(IsWindowEnabled(GetDlgItem(h, IDOK)), 0);
            SendDlgItemMessageW(h, SLIDER, TBM_SETPOS, 1, 5);
            SendMessageW(h, WM_HSCROLL, 0, GetDlgItem(h, SLIDER) as isize);
            assert_eq!(pending(h).long_press_ms, 500);
            assert_eq!(caption(h, DURATION), "0.5 秒");
            assert_ne!(IsWindowEnabled(GetDlgItem(h, IDOK)), 0);
            SendDlgItemMessageW(h, SLIDER, TBM_SETPOS, 1, 10);
            SendMessageW(h, WM_HSCROLL, 0, GetDlgItem(h, SLIDER) as isize);
            assert_eq!(pending(h).long_press_ms, 1000);
            assert_eq!(caption(h, DURATION), "1.0 秒");
            assert_eq!(IsWindowEnabled(GetDlgItem(h, IDOK)), 0);
            for id in [
                IDOK, IDCANCEL, LAYOUT, PINYIN, HOTKEYS, CTRL, ADMIN, START, LOGS, HINT, STATUS,
            ] {
                assert!(!GetDlgItem(h, id).is_null());
            }
            assert_eq!(IsWindowVisible(h), 0);
            assert_eq!(IsDlgButtonChecked(h, START), 0);
            assert_eq!(caption(h, HINT), BLOCKED_HINT);
            SendDlgItemMessageW(h, CTRL, BM_CLICK, 0, 0);
            assert!(!pending(h).block_ctrl_space);
            assert_eq!(pending(h).autostart, Some(true));
            assert!(!start_changed(h));
            SendDlgItemMessageW(h, CTRL, BM_CLICK, 0, 0);
            assert_eq!(pending(h), s);
            assert_eq!(caption(h, HINT), BLOCKED_HINT);
            SendDlgItemMessageW(h, START, BM_CLICK, 0, 0);
            assert!(start_changed(h));
            SendDlgItemMessageW(h, START, BM_CLICK, 0, 0);
            assert!(!start_changed(h));
            assert_eq!(caption(h, HINT), BLOCKED_HINT);
            SendDlgItemMessageW(h, PINYIN, BM_CLICK, 0, 0);
            assert_eq!(pending(h).switching_method, Method::MicrosoftPinyinMode);
            assert_eq!(IsDlgButtonChecked(h, LAYOUT), 0);
        }
    }
}
