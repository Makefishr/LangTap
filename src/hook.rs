use crate::{
    data::{Method, Settings, log},
    ime,
};
use std::{
    cell::RefCell,
    io,
    ptr::{null, null_mut},
    sync::{
        atomic::{AtomicBool, AtomicU32, Ordering::Relaxed},
        mpsc::{channel, sync_channel},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{ERROR_INVALID_HOOK_HANDLE, GetLastError, LPARAM, LRESULT, WPARAM},
    System::{
        LibraryLoader::GetModuleHandleW, SystemInformation::GetTickCount,
        Threading::GetCurrentThreadId,
    },
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

const REFRESH_MS: u32 = 60_000;
// Allow a second press immediately after SendInput while the toggle bit catches up.
const CAPS_FEEDBACK_MS: u32 = 150;
const SWITCH_IME: u32 = WM_APP + 1;
const ENABLE_CAPS: u32 = WM_APP + 2;
static BLOCK_WIN: AtomicBool = AtomicBool::new(true);
static BLOCK_CTRL: AtomicBool = AtomicBool::new(true);
static ACTIVE_PROFILE: std::sync::RwLock<Option<ime::Binding>> = std::sync::RwLock::new(None);
static LONG_PRESS_MS: AtomicU32 = AtomicU32::new(1000);
pub fn configure(s: &Settings) {
    let list = ime::catalog::list_installed_imes().unwrap_or_default();
    configure_with(s, &list);
}

pub fn configure_with(s: &Settings, list: &[ime::catalog::ImeProfile]) {
    let profile = ime::Binding::from_settings(s, list);
    let options = &profile.options;
    let available = profile.check().is_ok();
    BLOCK_CTRL.store(available && options.block_ctrl_space, Relaxed);
    BLOCK_WIN.store(available && options.block_win_space, Relaxed);
    LONG_PRESS_MS.store(options.long_press_ms, Relaxed);
    *ACTIVE_PROFILE.write().unwrap_or_else(|e| e.into_inner()) = Some(profile);
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum KeyResult {
    Pass,
    Block,
    Switch,
    Uppercase,
}

#[derive(Default)]
enum Caps {
    #[default]
    Idle,
    Pending(u32), // Deadline fixed by the first physical key-down.
    Fired(u32),   // Latest activity while waiting for the physical release.
    AwaitingFeedback(u32),
    Native, // Pass through this entire press.
}

fn remaining_ms(deadline: u32, now: u32) -> u32 {
    // Keyboard timestamps and the system tick count wrap every 2^32 ms.
    (deadline.wrapping_sub(now) as i32).max(0) as u32
}

#[derive(Default)]
struct Keys {
    mods: u16,
    caps: Caps,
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
    fn can_refresh(&self, now: u32) -> bool {
        // GetAsyncKeyState need not reflect a blocked key-down. Skip the refresh
        // during a hold, but recover at the next interval if key-up was lost.
        match self.caps {
            Caps::Pending(t) | Caps::Fired(t) => (now.wrapping_sub(t) as i32) >= REFRESH_MS as i32,
            _ => true,
        }
    }

    fn timeout(&mut self, now: u32) -> Option<KeyResult> {
        if let Caps::Pending(deadline) = self.caps
            && remaining_ms(deadline, now) == 0
        {
            self.caps = Caps::Fired(now);
            return Some(KeyResult::Uppercase);
        }
        None
    }

    fn release_caps(&mut self, on: bool) {
        self.caps = match self.caps {
            // Once the toggle bit has been observed, a later off state is real
            // even if another application (rather than a physical key) set it.
            Caps::Fired(at) | Caps::AwaitingFeedback(at) if !on => Caps::AwaitingFeedback(at),
            _ => Caps::Idle,
        };
    }

    fn caps_event(&mut self, down: bool, time: u32, on: bool, threshold_ms: u32) -> KeyResult {
        use KeyResult::*;
        if down {
            if let Caps::AwaitingFeedback(at) = self.caps
                && time.wrapping_sub(at) >= CAPS_FEEDBACK_MS
            {
                self.caps = Caps::Idle;
            }
            return match self.caps {
                Caps::Pending(_) => Block,
                Caps::Fired(_) => {
                    self.caps = Caps::Fired(time);
                    Block
                }
                Caps::Idle if !on => {
                    self.caps = Caps::Pending(time.wrapping_add(threshold_ms));
                    Block
                }
                _ => {
                    self.caps = Caps::Native;
                    Pass
                }
            };
        }
        let action = match self.caps {
            // The key-up can beat a delayed timer message to the queue.
            Caps::Pending(_) => self.timeout(time).unwrap_or(Switch),
            Caps::Fired(_) => Block,
            _ => Pass,
        };
        self.release_caps(on);
        action
    }

    fn resync(&mut self, down: impl Fn(u16) -> bool) {
        self.mods = 0;
        for (i, key) in MODS.iter().enumerate() {
            if i % 3 != 0 && down(*key) {
                self.mods |= 1 << i;
            }
        }
        // A release can be lost between removing the old hook and installing this one.
        if !down(VK_CAPITAL) {
            self.release_caps(false);
        }
    }

    #[allow(clippy::too_many_arguments)] // Keeps the hook event inputs explicit without hot-path allocation.
    fn event(
        &mut self,
        key: u16,
        down: bool,
        time: u32,
        caps_on: bool,
        win: bool,
        block: bool,
        threshold_ms: u32,
    ) -> KeyResult {
        use KeyResult::*;
        if key == VK_CAPITAL {
            return self.caps_event(down, time, caps_on, threshold_ms);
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

struct Timer(usize);
impl Timer {
    fn new(ms: u32) -> io::Result<Self> {
        let id = unsafe { SetTimer(null_mut(), 0, ms, None) };
        if id == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(id))
    }
}
impl Drop for Timer {
    fn drop(&mut self) {
        unsafe {
            KillTimer(null_mut(), self.0);
        }
    }
}

#[derive(Default)]
struct Keyboard {
    keys: Keys,
    hold_timer: Option<Timer>,
}
impl Keyboard {
    fn input(&mut self, key: u16, down: bool, time: u32, on: bool, threshold_ms: u32) -> KeyResult {
        let win = key == VK_SPACE && (held(VK_LWIN) || held(VK_RWIN));
        let block_ctrl = key == VK_SPACE
            && !win
            && BLOCK_CTRL.load(Relaxed)
            && !held(VK_SHIFT)
            && !held(VK_MENU);
        let block_win = win && BLOCK_WIN.load(Relaxed);
        let action = self
            .keys
            .event(key, down, time, on, block_win, block_ctrl, threshold_ms);
        if key == VK_CAPITAL {
            self.sync_timer();
        }
        action
    }

    fn sync_timer(&mut self) {
        let Caps::Pending(deadline) = self.keys.caps else {
            self.hold_timer = None;
            return;
        };
        if self.hold_timer.is_none() {
            // A failed SetTimer still leaves the timestamp-based key-up fallback.
            self.hold_timer = Timer::new(remaining_ms(deadline, unsafe { GetTickCount() })).ok();
        }
    }

    fn timer(&mut self, id: usize) -> Option<KeyResult> {
        if self.hold_timer.as_ref()?.0 != id {
            return None;
        }
        // KillTimer cannot retract queued messages. Recheck the current deadline
        // in case Windows reused the ID or the timer woke up a tick early.
        self.hold_timer = None;
        let action = self.keys.timeout(unsafe { GetTickCount() });
        self.sync_timer();
        action
    }
}

thread_local! {
    static KEYBOARD: RefCell<Keyboard> = RefCell::default();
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
        if e.dwExtraInfo != ime::keys::MARK
            && e.flags & LLKHF_INJECTED == 0
            && (key == VK_CAPITAL || key == VK_SPACE || MODS.contains(&key))
        {
            let down = matches!(w as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            let action = KEYBOARD.with_borrow_mut(|k| {
                k.input(
                    key,
                    down,
                    e.time,
                    key == VK_CAPITAL && caps_on(),
                    LONG_PRESS_MS.load(Relaxed),
                )
            });
            // Keep SendInput outside the hook callback, including the key-up fallback.
            let message = match action {
                KeyResult::Pass => None,
                KeyResult::Block => return 1,
                KeyResult::Switch => Some(SWITCH_IME),
                KeyResult::Uppercase => Some(ENABLE_CAPS),
            };
            if let Some(message) = message {
                unsafe {
                    PostThreadMessageW(GetCurrentThreadId(), message, 0, 0);
                }
                return 1;
            }
        }
    }
    unsafe { CallNextHookEx(null_mut(), code, w, l) }
}

fn set_caps(on: bool) {
    unsafe {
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
const PROCESS_IME: u32 = WM_APP + 3;
type Pending = (Method, Result<ime::Request, &'static str>);

struct ImeWorker {
    tx: std::sync::mpsc::Sender<Pending>,
    tid: u32,
    thread: Option<JoinHandle<()>>,
}

impl ImeWorker {
    fn start() -> io::Result<Self> {
        let (tx, rx) = channel::<Pending>();
        let (ready, id) = sync_channel(1);
        let worker = thread::Builder::new().name("IME".into()).spawn(move || {
            let _apartment = crate::startup::Apartment::init().ok();
            let mut msg = MSG::default();
            unsafe {
                PeekMessageW(&mut msg, null_mut(), WM_USER, WM_USER, PM_NOREMOVE);
            }
            if ready.send(unsafe { GetCurrentThreadId() }).is_err() {
                return;
            }
            let mut notice: Option<(&'static str, Instant)> = None;
            while unsafe { GetMessageW(&mut msg, null_mut(), 0, 0) } > 0 {
                if msg.message != PROCESS_IME || !msg.hwnd.is_null() {
                    unsafe {
                        TranslateMessage(&msg);
                        DispatchMessageW(&msg);
                    }
                    continue;
                }
                let Ok((method, request)) = rx.try_recv() else {
                    continue;
                };
                match request.and_then(ime::Request::apply) {
                    Ok(Some(name)) => log(format!("IME {method:?} OK ({name})")),
                    Ok(None) => log(format!("IME {method:?} OK")),
                    Err(e) => {
                        log(e);
                        if ime::should_notify(e)
                            && notice.is_none_or(|(last, at)| {
                                last != e || at.elapsed() >= Duration::from_secs(10)
                            })
                        {
                            notice = Some((e, Instant::now()));
                            let _ = slint::invoke_from_event_loop(move || crate::ui::notify(e));
                        }
                    }
                }
            }
        })?;
        let tid = id
            .recv_timeout(Duration::from_secs(2))
            .map_err(io::Error::other)?;
        Ok(Self {
            tx,
            tid,
            thread: Some(worker),
        })
    }
    fn request(&self) {
        let binding = ACTIVE_PROFILE
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_default();
        let method = binding.options.switching_method;
        if self
            .tx
            .send((method, ime::Request::capture(binding)))
            .is_ok()
        {
            unsafe {
                PostThreadMessageW(self.tid, PROCESS_IME, 0, 0);
            }
        }
    }
}

impl Drop for ImeWorker {
    fn drop(&mut self) {
        if unsafe { PostThreadMessageW(self.tid, WM_QUIT, 0, 0) } != 0
            && let Some(h) = self.thread.take()
        {
            let _ = h.join();
        }
    }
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
            KEYBOARD.with_borrow_mut(|k| {
                k.keys.resync(held);
                k.sync_timer();
            });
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
        let worker = ImeWorker::start()?;
        let handle = thread::Builder::new()
            .name("Hook".into())
            .spawn(move || unsafe {
                let mut msg = MSG::default();
                PeekMessageW(&mut msg, null_mut(), WM_USER, WM_USER, PM_NOREMOVE);
                let mut hook = Installed::default();
                let refresh = match Timer::new(REFRESH_MS) {
                    Ok(timer) => timer,
                    Err(e) => {
                        let _ = ready.send(Err(e));
                        return;
                    }
                };
                if let Err(e) = hook.refresh() {
                    let _ = ready.send(Err(e));
                    return;
                }
                if ready.send(Ok(GetCurrentThreadId())).is_ok() {
                    while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                        // Only the hook thread changes CapsLock. A slow IME switch
                        // must neither delay a long press nor turn its light back off.
                        match msg.message {
                            WM_TIMER if msg.wParam == refresh.0 => {
                                if KEYBOARD.with_borrow(|k| k.keys.can_refresh(GetTickCount()))
                                    && let Err(e) = hook.refresh()
                                {
                                    log(format!("Hook refresh: {e}"))
                                }
                            }
                            WM_TIMER => {
                                if KEYBOARD.with_borrow_mut(|k| k.timer(msg.wParam))
                                    == Some(KeyResult::Uppercase)
                                {
                                    set_caps(true);
                                }
                            }
                            ENABLE_CAPS => set_caps(true),
                            SWITCH_IME => {
                                set_caps(false);
                                worker.request();
                            }
                            _ => {
                                TranslateMessage(&msg);
                                DispatchMessageW(&msg);
                            }
                        }
                    }
                }
                drop(hook);
                KEYBOARD.set(Keyboard::default());
                drop(worker);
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
    fn windows_timer_fires_without_repeat_or_release() {
        // Use a private message queue. No keyboard hook, real keystrokes or IME calls.
        let mut kb = Keyboard::default();
        let mut msg = MSG::default();
        let guard = Timer::new(2000).unwrap();
        unsafe {
            let start = GetTickCount();
            assert_eq!(kb.input(VK_CAPITAL, true, start, false, 200), Block);
            let action = loop {
                assert!(GetMessageW(&mut msg, null_mut(), WM_TIMER, WM_TIMER) > 0);
                if msg.wParam == guard.0 {
                    break None;
                }
                if let Some(action) = kb.timer(msg.wParam) {
                    break Some(action);
                }
            };
            assert_eq!(action, Some(Uppercase));
            assert!(GetTickCount().wrapping_sub(start) >= 200);
            assert_eq!(
                kb.input(VK_CAPITAL, false, GetTickCount(), true, 200),
                Block
            );
        }
    }

    #[test]
    fn held_caps_lights_once_before_release() {
        let mut k = Keys::default();
        assert_eq!(k.caps_event(true, 100, false, 1000), Block);
        assert_eq!(k.timeout(1099), None);
        assert_eq!(k.timeout(1100), Some(Uppercase));
        assert_eq!(k.caps_event(true, 1200, false, 1000), Block);
        assert_eq!(k.caps_event(true, 1300, true, 1000), Block);
        assert_eq!(k.timeout(2100), None);
        assert_eq!(k.caps_event(false, 2200, true, 1000), Block);
        assert_eq!(k.caps_event(true, 2300, true, 1000), Pass);
        assert_eq!(k.caps_event(false, 2400, false, 1000), Pass);
        assert_eq!(k.caps_event(true, 2500, false, 1000), Block);
        assert_eq!(k.caps_event(false, 2600, false, 1000), Switch);
    }

    #[test]
    fn old_timeouts_cannot_light_a_later_press() {
        let mut k = Keys::default();
        assert_eq!(k.caps_event(true, 0, false, 200), Block);
        assert_eq!(k.caps_event(false, 199, false, 200), Switch);
        assert_eq!(k.timeout(200), None);
        assert_eq!(k.caps_event(true, 201, false, 500), Block);
        assert_eq!(k.timeout(202), None);
        assert_eq!(k.caps_event(false, 701, false, 500), Uppercase);
        assert_eq!(k.timeout(702), None);
    }

    #[test]
    fn held_press_uses_the_slider_value_at_key_down() {
        for threshold in (200..=2000).step_by(100) {
            let mut k = Keys::default();
            let start = u32::MAX - 123;
            let deadline = start.wrapping_add(threshold);
            assert_eq!(k.caps_event(true, start, false, threshold), Block);
            // Neither auto-repeat nor changing the setting mid-press resets the timer.
            assert_eq!(k.caps_event(true, start + 100, false, 1000), Block);
            assert_eq!(k.timeout(deadline - 1), None);
            assert_eq!(k.timeout(deadline), Some(Uppercase));
            assert_eq!(k.caps_event(false, deadline, false, 1000), Block);
        }
    }

    #[test]
    fn refresh_does_not_interrupt_a_swallowed_press() {
        let mut k = Keys::default();
        let start = u32::MAX - 300;
        assert!(k.can_refresh(start));
        assert_eq!(k.caps_event(true, start, false, 1000), Block);
        assert!(!k.can_refresh(start + 1));
        let deadline = start.wrapping_add(1000);
        assert_eq!(k.timeout(deadline), Some(Uppercase));
        assert!(!k.can_refresh(deadline + 10));
        // A lost release must not disable the watchdog indefinitely. Repeats
        // still count as evidence of a real hold, even across refresh periods.
        assert!(k.can_refresh(deadline + REFRESH_MS));
        let next = deadline + REFRESH_MS;
        assert_eq!(k.caps_event(true, next - 1, true, 1000), Block);
        assert!(!k.can_refresh(next));
        assert_eq!(k.caps_event(false, next + 20, true, 1000), Block);
        assert!(k.can_refresh(next + 21));
    }

    #[test]
    fn release_lost_during_refresh_does_not_extend_next_press() {
        for caps_on in [false, true] {
            let mut k = Keys::default();
            k.event(VK_CAPITAL, true, 10, caps_on, false, false, 1000);
            k.resync(|_| false);
            assert_eq!(k.timeout(1010), None);
            assert_eq!(
                k.event(VK_CAPITAL, true, 2100, false, false, false, 1000),
                Block
            );
            assert_eq!(
                k.event(VK_CAPITAL, false, 2200, false, false, false, 1000),
                Switch
            );
        }
    }
    #[test]
    fn refresh_keeps_a_held_press_and_reseeds_modifiers() {
        let mut k = Keys::default();
        k.event(VK_LSHIFT, true, 1, false, false, false, 1000);
        k.event(VK_CAPITAL, true, 100, false, false, false, 1000);
        k.resync(|key| matches!(key, VK_CAPITAL | VK_RCONTROL));
        assert_eq!(
            k.event(VK_SPACE, true, 101, false, false, true, 1000),
            Block
        );
        assert_eq!(
            k.event(VK_CAPITAL, false, 1100, false, false, false, 1000),
            Uppercase
        );
        k.resync(|_| false);
        assert_eq!(
            k.event(VK_CAPITAL, true, 1200, false, false, false, 1000),
            Pass
        );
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
                assert_eq!(
                    k.event(VK_CAPITAL, true, start, false, false, true, 1000),
                    Block
                );
                assert_eq!(
                    k.event(
                        VK_CAPITAL,
                        true,
                        start.wrapping_add(elapsed / 2),
                        false,
                        false,
                        true,
                        1000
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
                        true,
                        1000
                    ),
                    expect
                );
                assert_eq!(
                    k.event(VK_CAPITAL, false, 0, false, false, true, 1000),
                    Pass
                );
            }
        }
    }
    #[test]
    fn an_external_caps_off_restores_short_press_after_a_confirmed_hold() {
        let mut k = Keys::default();
        assert_eq!(k.caps_event(true, 10, false, 200), Block);
        assert_eq!(k.timeout(210), Some(Uppercase));
        assert_eq!(k.caps_event(false, 260, true, 200), Block);
        // A different program turned Caps Lock off, without a physical press.
        assert_eq!(k.caps_event(true, 300, false, 200), Block);
        assert_eq!(k.caps_event(false, 350, false, 200), Switch);
    }

    #[test]
    fn a_missing_caps_acknowledgement_cannot_swallow_a_future_tap() {
        for start in [0u32, u32::MAX - 250] {
            let mut k = Keys::default();
            assert_eq!(k.caps_event(true, start, false, 200), Block);
            assert_eq!(
                k.caps_event(false, start.wrapping_add(200), false, 200),
                Uppercase
            );
            k.resync(|_| false);
            assert_eq!(
                k.caps_event(true, start.wrapping_add(500), false, 200),
                Block
            );
            assert_eq!(
                k.caps_event(false, start.wrapping_add(570), false, 200),
                Switch
            );
        }
    }

    #[test]
    fn next_press_after_long_passes_even_before_led_feedback() {
        let mut k = Keys::default();
        assert_eq!(
            k.event(VK_CAPITAL, true, 1, false, false, false, 1000),
            Block
        );
        assert_eq!(
            k.event(VK_CAPITAL, false, 1001, false, false, false, 1000),
            Uppercase
        );
        assert_eq!(
            k.event(VK_CAPITAL, true, 1002, false, false, false, 1000),
            Pass
        );
        assert_eq!(
            k.event(VK_CAPITAL, false, 1005, false, false, false, 1000),
            Pass
        );
        assert_eq!(
            k.event(VK_CAPITAL, true, 1007, false, false, false, 1000),
            Block
        );
    }
    #[test]
    fn uppercase_off_is_native() {
        let mut k = Keys::default();
        for (down, on) in [(true, true), (true, false), (false, false)] {
            assert_eq!(k.event(VK_CAPITAL, down, 0, on, false, true, 1000), Pass);
        }
    }
    #[test]
    fn shortcuts() {
        for ctrl in &MODS[..3] {
            let mut k = Keys::default();
            assert_eq!(k.event(*ctrl, true, 0, false, false, true, 1000), Pass);
            assert_eq!(k.event(VK_SPACE, true, 0, false, false, true, 1000), Block);
            assert_eq!(k.event(VK_SPACE, false, 0, false, false, true, 1000), Pass);
            assert_eq!(k.event(VK_SPACE, true, 0, false, false, false, 1000), Pass);
            for key in &MODS[3..] {
                k.event(*key, true, 0, false, false, true, 1000);
                assert_eq!(k.event(VK_SPACE, true, 0, false, false, true, 1000), Pass);
                assert_eq!(k.event(VK_SPACE, true, 0, false, true, false, 1000), Block);
                assert_eq!(k.event(0x54, true, 0, false, false, true, 1000), Pass);
                k.event(*key, false, 0, false, false, true, 1000);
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
            k.event(key, down, 0, false, false, true, 1000);
        }
        assert_eq!(k.event(VK_SPACE, true, 0, false, false, true, 1000), Block);
    }
    #[test]
    fn rapid_short_presses_switch_once_each() {
        let mut k = Keys::default();
        for i in 0..100 {
            let t = i * 20;
            assert_eq!(
                k.event(VK_CAPITAL, true, t, false, false, true, 1000),
                Block
            );
            assert_eq!(
                k.event(VK_CAPITAL, true, t + 1, false, false, true, 1000),
                Block
            );
            assert_eq!(
                k.event(VK_CAPITAL, false, t + 10, false, false, true, 1000),
                Switch
            );
            assert_eq!(
                k.event(VK_CAPITAL, false, t + 11, false, false, true, 1000),
                Pass
            );
        }
    }
    #[test]
    fn custom_threshold_boundaries() {
        for threshold in [300_u32, 1500] {
            for start in [50_u32, u32::MAX - threshold / 2] {
                for (elapsed, expected) in [(threshold - 1, Switch), (threshold, Uppercase)] {
                    let mut k = Keys::default();
                    assert_eq!(
                        k.event(VK_CAPITAL, true, start, false, false, true, threshold),
                        Block
                    );
                    assert_eq!(
                        k.event(
                            VK_CAPITAL,
                            false,
                            start.wrapping_add(elapsed),
                            false,
                            false,
                            true,
                            threshold
                        ),
                        expected
                    );
                }
            }
        }
    }
}
