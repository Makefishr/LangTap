use crate::{
    data::{Method, Settings, log},
    ime,
};
use std::{
    cell::RefCell,
    io,
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, Ordering::Relaxed},
        mpsc::{Sender, channel, sync_channel},
    },
    thread::{self, JoinHandle},
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_HOOK_HANDLE, GetLastError, LPARAM, LRESULT, WPARAM},
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

static BLOCK: AtomicBool = AtomicBool::new(true);
static PINYIN: AtomicBool = AtomicBool::new(false);
pub fn configure(s: Settings) {
    BLOCK.store(s.block_ctrl_space, Relaxed);
    PINYIN.store(s.switching_method == Method::MicrosoftPinyinMode, Relaxed);
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum KeyResult {
    Pass,
    Block,
    Switch,
    Uppercase,
}
#[derive(Default)]
struct Keys {
    mods: u16,
    start: Option<u32>,
    pass_caps: bool,
    uppercase: bool,
}
const MODS: [u16; 9] = [
    VK_CONTROL,
    VK_LCONTROL,
    VK_RCONTROL,
    VK_SHIFT,
    VK_LSHIFT,
    VK_RSHIFT,
    VK_MENU,
    VK_LMENU,
    VK_RMENU,
];
impl Keys {
    fn resync(&mut self, down: impl Fn(u16) -> bool) {
        self.mods = 0;
        for (i, key) in MODS.iter().enumerate() {
            if i % 3 != 0 && down(*key) {
                self.mods |= 1 << i;
            }
        }
        // A release can be lost between removing the old hook and installing this one.
        if !down(VK_CAPITAL) {
            self.start = None;
            self.pass_caps = false;
        }
    }

    fn event(
        &mut self,
        key: u16,
        down: bool,
        time: u32,
        caps_on: bool,
        win: bool,
        block: bool,
    ) -> KeyResult {
        use KeyResult::*;
        if key == VK_CAPITAL {
            if down {
                if self.pass_caps {
                    return Pass;
                }
                if self.start.is_none() && (self.uppercase || caps_on) {
                    self.uppercase = false;
                    self.pass_caps = true;
                    return Pass;
                }
                self.start.get_or_insert(time);
                return Block;
            }
            self.pass_caps = false;
            return match self.start.take() {
                None => Pass,
                Some(t) if time.wrapping_sub(t) >= 1000 => {
                    self.uppercase = true;
                    Uppercase
                }
                Some(_) => Switch,
            };
        }
        if let Some(i) = MODS.iter().position(|&k| k == key) {
            if down {
                self.mods |= 1 << i
            } else {
                self.mods &= !(1 << i)
            }
        }
        if down && key == VK_SPACE && (win || (block && self.mods & 7 != 0 && self.mods & !7 == 0))
        {
            Block
        } else {
            Pass
        }
    }
}

thread_local! {
    static KEYS:RefCell<Keys>=RefCell::default();
    static WORK:RefCell<Option<Sender<KeyResult>>>=const{RefCell::new(None)};
}
fn held(key: u16) -> bool {
    unsafe { GetAsyncKeyState(key as i32) < 0 }
}
fn caps_on() -> bool {
    unsafe { GetKeyState(VK_CAPITAL as i32) & 1 != 0 }
}
unsafe extern "system" fn callback(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    // Windows owns this pointer until the hook returns. Never retain keyboard data.
    // The desktop smoke test registers a pass-through hook only.
    if !cfg!(test) && code == HC_ACTION as i32 && l != 0 {
        let e = unsafe { &*(l as *const KBDLLHOOKSTRUCT) };
        let key = e.vkCode as u16;
        if e.flags & LLKHF_INJECTED == 0
            && (key == VK_CAPITAL || key == VK_SPACE || MODS.contains(&key))
        {
            let down = matches!(w as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            let win = key == VK_SPACE && (held(VK_LWIN) || held(VK_RWIN));
            let block = key == VK_SPACE && BLOCK.load(Relaxed) && !held(VK_SHIFT) && !held(VK_MENU);
            let action = KEYS.with_borrow_mut(|k| {
                k.event(
                    key,
                    down,
                    e.time,
                    key == VK_CAPITAL && caps_on(),
                    win,
                    block,
                )
            });
            match action {
                KeyResult::Block => return 1,
                KeyResult::Switch | KeyResult::Uppercase => {
                    WORK.with_borrow(|tx| {
                        if let Some(tx) = tx {
                            let _ = tx.send(action);
                        }
                    });
                    if action == KeyResult::Switch {
                        return 1;
                    }
                }
                KeyResult::Pass => {}
            }
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, w, l) }
}

fn set_caps(on: bool) {
    // Refresh the worker's input queue before reading the toggle bit.
    unsafe {
        let mut msg = MSG::default();
        PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
        if caps_on() == on {
            return;
        }
        let pair = [0, KEYEVENTF_KEYUP].map(|flags| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VK_CAPITAL,
                    dwFlags: flags,
                    ..Default::default()
                },
            },
        });
        if SendInput(2, pair.as_ptr(), size_of::<INPUT>() as i32) != 2 {
            log(format!("CapsLock: {}", io::Error::last_os_error()));
        }
    }
}
fn dispatch(action: KeyResult) {
    if action == KeyResult::Switch {
        let method = if PINYIN.load(Relaxed) {
            Method::MicrosoftPinyinMode
        } else {
            Method::KeyboardLayouts
        };
        match ime::toggle(method) {
            Ok(()) => log(format!("IME {method:?} OK")),
            Err(e) => log(e),
        }
    }
    set_caps(action == KeyResult::Uppercase);
}

#[derive(Default)]
struct Installed(HHOOK);
impl Installed {
    fn refresh(&mut self) -> io::Result<()> {
        unsafe {
            if !self.0.is_null()
                && UnhookWindowsHookEx(self.0) == 0
                && GetLastError() != ERROR_INVALID_HOOK_HANDLE
            {
                return Err(io::Error::last_os_error());
            }
            self.0 = SetWindowsHookExW(WH_KEYBOARD_LL, Some(callback), GetModuleHandleW(null()), 0);
            if self.0.is_null() {
                return Err(io::Error::last_os_error());
            }
            KEYS.with_borrow_mut(|k| k.resync(held));
            Ok(())
        }
    }
}
impl Drop for Installed {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                UnhookWindowsHookEx(self.0);
            }
        }
    }
}

pub struct Hook {
    tid: u32,
    handle: Option<JoinHandle<()>>,
}
impl Hook {
    pub fn start() -> io::Result<Self> {
        let (ready, rx) = sync_channel(1);
        let (tx, actions) = channel();
        let worker = thread::Builder::new().name("IME".into()).spawn(move || {
            for action in actions {
                dispatch(action)
            }
        })?;
        let handle = thread::Builder::new()
            .name("Hook".into())
            .spawn(move || unsafe {
                let mut msg = MSG::default();
                PeekMessageW(&mut msg, null_mut(), WM_USER, WM_USER, PM_NOREMOVE);
                let mut hook = Installed::default();
                let timer = SetTimer(null_mut(), 0, 60_000, None);
                if timer == 0 {
                    let _ = ready.send(Err(io::Error::last_os_error()));
                    return;
                }
                if let Err(e) = hook.refresh() {
                    let _ = ready.send(Err(e));
                    return;
                }
                WORK.set(Some(tx));
                if ready.send(Ok(GetCurrentThreadId())).is_ok() {
                    while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                        if msg.message == WM_TIMER && msg.wParam == timer {
                            if let Err(e) = hook.refresh() {
                                log(format!("Hook refresh: {e}"))
                            }
                        } else {
                            TranslateMessage(&msg);
                            DispatchMessageW(&msg);
                        }
                    }
                }
                KillTimer(null_mut(), timer);
                drop(hook);
                WORK.set(None);
                let _ = worker.join();
            })?;
        let tid = rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(io::Error::other)??;
        Ok(Self {
            tid,
            handle: Some(handle),
        })
    }
}
impl Drop for Hook {
    fn drop(&mut self) {
        if unsafe { PostThreadMessageW(self.tid, WM_QUIT, 0, 0) } != 0
            && let Some(h) = self.handle.take()
        {
            let _ = h.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use KeyResult::*;
    #[test]
    fn release_lost_during_refresh_does_not_extend_next_press() {
        for caps_on in [false, true] {
            let mut k = Keys::default();
            k.event(VK_CAPITAL, true, 10, caps_on, false, false);
            k.resync(|_| false);
            assert_eq!(k.start, None);
            assert!(!k.pass_caps);
            assert_eq!(k.event(VK_CAPITAL, true, 2100, false, false, false), Block);
            assert_eq!(
                k.event(VK_CAPITAL, false, 2200, false, false, false),
                Switch
            );
        }
    }
    #[test]
    fn refresh_keeps_a_held_press_and_reseeds_modifiers() {
        let mut k = Keys::default();
        k.event(VK_LSHIFT, true, 1, false, false, false);
        k.event(VK_CAPITAL, true, 100, false, false, false);
        k.resync(|key| matches!(key, VK_CAPITAL | VK_RCONTROL));
        assert_eq!(k.event(VK_SPACE, true, 101, false, false, true), Block);
        assert_eq!(
            k.event(VK_CAPITAL, false, 1100, false, false, false),
            Uppercase
        );
        k.resync(|_| false);
        assert!(k.uppercase);
    }
    #[test]
    fn press_boundary_repeat_and_wrap() {
        for start in [0, 42, u32::MAX - 100] {
            for (elapsed, expect) in [
                (0, Switch),
                (999, Switch),
                (1000, Uppercase),
                (2000, Uppercase),
            ] {
                let mut k = Keys::default();
                assert_eq!(k.event(VK_CAPITAL, true, start, false, false, true), Block);
                assert_eq!(
                    k.event(
                        VK_CAPITAL,
                        true,
                        start.wrapping_add(elapsed / 2),
                        false,
                        false,
                        true
                    ),
                    Block
                );
                assert_eq!(
                    k.event(
                        VK_CAPITAL,
                        false,
                        start.wrapping_add(elapsed),
                        false,
                        false,
                        true
                    ),
                    expect
                );
                assert_eq!(k.event(VK_CAPITAL, false, 0, false, false, true), Pass);
            }
        }
    }
    #[test]
    fn next_press_after_long_passes_even_before_led_feedback() {
        let mut k = Keys::default();
        assert_eq!(k.event(VK_CAPITAL, true, 1, false, false, false), Block);
        assert_eq!(
            k.event(VK_CAPITAL, false, 1001, false, false, false),
            Uppercase
        );
        assert_eq!(k.event(VK_CAPITAL, true, 1002, false, false, false), Pass);
        assert_eq!(k.event(VK_CAPITAL, false, 1005, false, false, false), Pass);
        assert_eq!(k.event(VK_CAPITAL, true, 1007, false, false, false), Block);
    }
    #[test]
    fn uppercase_off_is_native() {
        let mut k = Keys::default();
        for (down, on) in [(true, true), (true, false), (false, false)] {
            assert_eq!(k.event(VK_CAPITAL, down, 0, on, false, true), Pass);
        }
    }
    #[test]
    fn shortcuts() {
        for ctrl in &MODS[..3] {
            let mut k = Keys::default();
            assert_eq!(k.event(*ctrl, true, 0, false, false, true), Pass);
            assert_eq!(k.event(VK_SPACE, true, 0, false, false, true), Block);
            assert_eq!(k.event(VK_SPACE, false, 0, false, false, true), Pass);
            assert_eq!(k.event(VK_SPACE, true, 0, false, false, false), Pass);
            for key in &MODS[3..] {
                k.event(*key, true, 0, false, false, true);
                assert_eq!(k.event(VK_SPACE, true, 0, false, false, true), Pass);
                assert_eq!(k.event(VK_SPACE, true, 0, false, true, false), Block);
                assert_eq!(k.event(0x54, true, 0, false, false, true), Pass);
                k.event(*key, false, 0, false, false, true);
            }
        }
    }
    #[test]
    fn independent_ctrl_keys() {
        let mut k = Keys::default();
        for (key, down) in [
            (VK_LCONTROL, true),
            (VK_RCONTROL, true),
            (VK_LCONTROL, false),
        ] {
            k.event(key, down, 0, false, false, true);
        }
        assert_eq!(k.event(VK_SPACE, true, 0, false, false, true), Block);
    }
}
