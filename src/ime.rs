use crate::data::Method;
use std::{
    ptr::null_mut,
    thread::sleep,
    time::{Duration, Instant},
};
use windows_sys::{
    Win32::{
        Foundation::HWND,
        UI::{
            Input::{Ime::ImmGetDefaultIMEWnd, KeyboardAndMouse::*},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

const ZH: u16 = 0x0804;
const EN: u16 = 0x0409;
const GET_MODE: usize = 1;
const SET_MODE: usize = 2;
const GET_OPEN: usize = 5;
const SET_OPEN: usize = 6;

#[derive(Debug, Clone, Copy, PartialEq)]
enum Change {
    Layout(u16),
    Chinese,
    ConsoleEnglish,
    Pinyin(usize),
}
#[derive(Clone, Copy)]
struct State {
    lang: u16,
    mode: Option<usize>,
    open: Option<bool>,
    console: bool,
}
impl State {
    fn decide(self, method: Method) -> Result<Change, &'static str> {
        if method == Method::MicrosoftPinyinMode {
            if self.lang != ZH {
                return Err("当前键盘不是简体中文");
            }
            // Pinyin normalizes 0x400 back to 0x401. Request exactly 0 or 1.
            return Ok(Change::Pinyin(
                1 ^ (self.mode.ok_or("此输入框不支持 IMM")? & 1),
            ));
        }
        if self.lang != ZH {
            return Ok(Change::Layout(ZH));
        }
        if let Some(mode) = self.mode {
            if self.open == Some(false) || mode & 1 == 0 {
                return Ok(Change::Chinese);
            }
            if self.console && self.open.is_some() {
                return Ok(Change::ConsoleEnglish);
            }
        }
        Ok(Change::Layout(EN))
    }
}
fn language(window: HWND) -> Option<u16> {
    if window.is_null() {
        return None;
    }
    unsafe {
        let tid = GetWindowThreadProcessId(window, null_mut());
        if tid == 0 {
            return None;
        }
        let layout = GetKeyboardLayout(tid);
        (!layout.is_null()).then_some(layout as u16)
    }
}

fn target(fg: HWND) -> (HWND, bool) {
    unsafe {
        let mut name = [0; 128];
        let n = GetClassNameW(fg, name.as_mut_ptr(), name.len() as i32);
        let class = String::from_utf16_lossy(&name[..n as usize]);
        if class == "#32770" {
            let mut gui = GUITHREADINFO {
                cbSize: size_of::<GUITHREADINFO>() as _,
                ..Default::default()
            };
            let tid = GetWindowThreadProcessId(fg, null_mut());
            if tid != 0 && GetGUIThreadInfo(tid, &mut gui) != 0 && !gui.hwndFocus.is_null() {
                return (gui.hwndFocus, false);
            }
        }
        (fg, class == "ConsoleWindowClass")
    }
}
fn control(hwnd: HWND, command: usize, value: usize) -> Option<usize> {
    unsafe {
        let ime = ImmGetDefaultIMEWnd(hwnd);
        if ime.is_null() {
            return None;
        }
        let mut result = 0;
        (SendMessageTimeoutW(
            ime,
            WM_IME_CONTROL,
            command,
            value as isize,
            SMTO_ABORTIFHUNG,
            100,
            &mut result,
        ) != 0)
            .then_some(result)
    }
}
fn set_chinese(hwnd: HWND, mode: Option<usize>) -> bool {
    let open = control(hwnd, SET_OPEN, 1);
    control(hwnd, SET_MODE, mode.unwrap_or(0) | 1).is_some() && open.is_some()
}
fn layout(hwnd: HWND, lang: u16) -> bool {
    let name = if lang == ZH {
        w!("00000804")
    } else {
        w!("00000409")
    };
    unsafe {
        let hkl = LoadKeyboardLayoutW(name, KLF_NOTELLSHELL);
        if hkl.is_null() || PostMessageW(hwnd, WM_INPUTLANGCHANGEREQUEST, 0, hkl as isize) == 0 {
            return false;
        }
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(500) {
            if language(hwnd).or_else(|| language(ImmGetDefaultIMEWnd(hwnd))) == Some(lang) {
                return true;
            }
            sleep(Duration::from_millis(10));
        }
    }
    false
}

pub fn toggle(method: Method) -> Result<(), &'static str> {
    let fg = unsafe { GetForegroundWindow() };
    if fg.is_null() {
        return Err("没有前台窗口");
    }
    let (hwnd, console) = target(fg);
    let ime_lang = language(unsafe { ImmGetDefaultIMEWnd(hwnd) });
    let lang = if console {
        ime_lang.or_else(|| language(hwnd))
    } else {
        language(hwnd).or(ime_lang)
    }
    .ok_or("无法查询键盘布局")?;
    let mode = control(hwnd, GET_MODE, 0);
    let state = State {
        lang,
        mode,
        open: control(hwnd, GET_OPEN, 0).map(|v| v != 0),
        console,
    };
    let ok = match state.decide(method)? {
        Change::Pinyin(value) => {
            control(hwnd, SET_MODE, value).ok_or("拼音模式切换请求失败")?;
            sleep(Duration::from_millis(20));
            control(hwnd, GET_MODE, 0).is_some_and(|m| m & 1 == value)
        }
        Change::Chinese => set_chinese(hwnd, mode),
        Change::ConsoleEnglish => {
            control(hwnd, SET_MODE, mode.unwrap_or_default() & !1);
            control(hwnd, SET_OPEN, 0).is_some() || layout(hwnd, EN)
        }
        Change::Layout(EN) => layout(hwnd, EN),
        Change::Layout(_) => {
            if !layout(hwnd, ZH) {
                return Err("未能切换至中文键盘");
            }
            let (current, _) = target(fg);
            let mode = control(current, GET_MODE, 0);
            // Some windows accept the request but do not support querying IMM.
            let requested = set_chinese(current, mode);
            requested || mode.is_none()
        }
    };
    ok.then_some(()).ok_or("切换未生效或目标窗口无响应")
}

#[cfg(test)]
mod tests {
    use super::*;
    const BASE: State = State {
        lang: ZH,
        mode: Some(0x401),
        open: Some(true),
        console: false,
    };
    #[test]
    fn pinyin() {
        for (mode, expected) in [(0x401, 0), (0x400, 1), (1, 0), (0, 1)] {
            assert_eq!(
                State {
                    mode: Some(mode),
                    ..BASE
                }
                .decide(Method::MicrosoftPinyinMode),
                Ok(Change::Pinyin(expected))
            );
        }
        for state in [State { lang: EN, ..BASE }, State { mode: None, ..BASE }] {
            assert!(state.decide(Method::MicrosoftPinyinMode).is_err());
        }
    }
    #[test]
    fn layouts() {
        for (state, action) in [
            (BASE, Change::Layout(EN)),
            (State { lang: EN, ..BASE }, Change::Layout(ZH)),
            (State { mode: None, ..BASE }, Change::Layout(EN)),
            (
                State {
                    open: Some(false),
                    ..BASE
                },
                Change::Chinese,
            ),
            (
                State {
                    mode: Some(0),
                    ..BASE
                },
                Change::Chinese,
            ),
            (
                State {
                    console: true,
                    ..BASE
                },
                Change::ConsoleEnglish,
            ),
        ] {
            assert_eq!(state.decide(Method::KeyboardLayouts), Ok(action));
        }
    }
}
