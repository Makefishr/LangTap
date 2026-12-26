pub mod catalog;
pub(crate) mod keys;
mod profile;
mod vendor;

use crate::data::{ImeSettings, Method, Settings, ToggleKey};
use catalog::{ImeProfile, Kind, Scope};
pub(crate) use profile::Provider;
use std::{
    ptr::null_mut,
    thread::sleep,
    time::{Duration, Instant},
};
use windows::Win32::UI::Input::KeyboardAndMouse::{GetKeyboardLayoutList, HKL as WinHkl};
use windows_sys::Win32::{
    Foundation::HWND,
    UI::{
        Input::{
            Ime::{
                IMC_SETCONVERSIONMODE, IMC_SETOPENSTATUS, IME_CMODE_ALPHANUMERIC,
                IME_CMODE_FULLSHAPE, IME_CMODE_NATIVE, IME_CMODE_ROMAN, ImmGetDefaultIMEWnd,
            },
            KeyboardAndMouse::*,
        },
        WindowsAndMessaging::*,
    },
};

// HKLs are opaque, pointer-sized identifiers. Keep the full value across threads.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Layout(usize);

impl Layout {
    fn lang(self) -> u16 {
        self.0 as u16
    }

    fn ime(self) -> Option<Ime> {
        match self.lang() & 0x03ff {
            0x04 => Some(Ime::Chinese),
            0x11 => Some(Ime::Japanese),
            0x12 => Some(Ime::Korean),
            _ => None,
        }
    }
}

pub const TOO_FEW: &str = "可用键盘布局不足两个。只用一个输入法时，请选择「切换输入模式」。";

#[derive(Debug)]
struct Layouts(Vec<Layout>);

impl Layouts {
    fn for_cycle(order: Vec<Layout>) -> Result<Self, &'static str> {
        if order.len() < 2 {
            return Err(TOO_FEW);
        }
        Ok(Self(order))
    }

    fn next(&self, current: Layout) -> Layout {
        let index = self
            .0
            .iter()
            .position(|&layout| layout == current)
            .or_else(|| {
                self.0
                    .iter()
                    .position(|layout| layout.lang() == current.lang())
            })
            .map(|idx| (idx + 1) % self.0.len())
            .unwrap_or(0);
        self.0[index]
    }

    fn reached(&self, from: Layout, to: Layout, actual: Layout) -> bool {
        // A language-only match is inconclusive for e.g. US -> Dvorak.
        actual == to
            || (from.lang() != to.lang()
                && actual.lang() == to.lang()
                && self.0.iter().filter(|l| l.lang() == to.lang()).count() == 1)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Ime {
    Chinese,
    Japanese,
    Korean,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Mode {
    Native(u32),
    English,
    Close,
}

#[derive(Clone, Copy, Debug)]
struct ImeState {
    mode: u32,
    open: Option<bool>,
}

impl ImeState {
    fn needs_native(self) -> bool {
        self.open == Some(false) || self.mode & IME_CMODE_NATIVE == 0
    }
}

impl Ime {
    fn native_mode(self, mode: u32) -> Mode {
        if self != Self::Japanese {
            return Mode::Native(mode | IME_CMODE_NATIVE);
        }
        // Reopening an IME with a saved kana mode must preserve kana/romaji input.
        let flags = if mode & IME_CMODE_NATIVE == 0 {
            IME_CMODE_NATIVE | IME_CMODE_FULLSHAPE | IME_CMODE_ROMAN
        } else {
            IME_CMODE_FULLSHAPE
        };
        Mode::Native(mode | flags)
    }

    fn toggle_mode(self, state: ImeState) -> Result<Mode, &'static str> {
        if self == Self::Japanese {
            let open = state.open.ok_or("无法读取日语输入法的开关状态")?;
            return Ok(if open && state.mode & IME_CMODE_NATIVE != 0 {
                Mode::Close
            } else {
                self.native_mode(state.mode)
            });
        }
        // Closed IMEs may retain the last native bit. Request exactly 0 or 1:
        // Pinyin normalizes 0x400 back to 0x401.
        Ok(if state.needs_native() {
            Mode::Native(IME_CMODE_NATIVE)
        } else {
            Mode::English
        })
    }
}

pub const UNSUPPORTED: &str = "当前键盘不支持输入法内部切换，请切换到中文、日语或韩语输入法。";
pub const NO_IMM: &str = "当前输入框未响应输入法控制，请换一个输入框重试。";
const NO_FOREGROUND: &str = "没有前台窗口";

pub fn should_notify(message: &str) -> bool {
    // Only a normal focus transition is silent. The worker rate-limits repeats.
    !matches!(message, FOCUS_CHANGED | NO_FOREGROUND)
}

enum Switch {
    Layouts(Layouts),
    Internal,
}

#[derive(Debug, PartialEq, Eq)]
enum Action {
    Layout(Layout),
    Set(Mode),
}

impl Switch {
    fn prepare(
        method: Method,
        layouts: impl FnOnce() -> Result<Vec<Layout>, &'static str>,
    ) -> Result<Self, &'static str> {
        match method {
            Method::KeyboardLayouts => layouts().and_then(Layouts::for_cycle).map(Self::Layouts),
            Method::ImeNativeMode => Ok(Self::Internal),
        }
    }

    fn decide(
        &self,
        current: Layout,
        state: Option<ImeState>,
        console: bool,
    ) -> Result<Action, &'static str> {
        match self {
            Self::Internal => current
                .ime()
                .ok_or(UNSUPPORTED)?
                .toggle_mode(state.ok_or(NO_IMM)?)
                .map(Action::Set),
            Self::Layouts(layouts) => {
                if let (Some(ime), Some(state)) = (current.ime(), state)
                    && state.needs_native()
                {
                    return Ok(Action::Set(ime.native_mode(state.mode)));
                }
                let next = layouts.next(current);
                // Keep the legacy console workaround without trapping a multilingual
                // cycle in two submodes of the same Chinese keyboard.
                if console
                    && layouts.0.len() == 2
                    && current.ime() == Some(Ime::Chinese)
                    && next.lang() & 0x03ff == 0x09
                    && state.is_some_and(|s| s.open == Some(true))
                {
                    return Ok(Action::Set(Mode::Close));
                }
                Ok(Action::Layout(next))
            }
        }
    }
}

fn read_state(layout: Layout, mut read: impl FnMut(usize) -> Option<u32>) -> Option<ImeState> {
    let ime = layout.ime()?;
    let mode = read(GET_MODE);
    let open = read(GET_OPEN).map(|v| v != 0);
    // A closed Japanese IME may expose its open flag but no conversion mode.
    let mode = match (mode, ime, open) {
        (Some(mode), _, _) => mode,
        (None, Ime::Japanese, Some(false)) => 0,
        _ => return None,
    };
    Some(ImeState { mode, open })
}

fn apply_mode(
    ime: Ime,
    requested: Mode,
    mut control: impl FnMut(usize, u32) -> Option<u32>,
    mut wait: impl FnMut(),
) -> Result<(), &'static str> {
    match requested {
        Mode::English => {
            control(SET_MODE, IME_CMODE_ALPHANUMERIC).ok_or(NO_IMM)?;
        }
        Mode::Close => {
            if ime == Ime::Chinese {
                control(SET_MODE, IME_CMODE_ALPHANUMERIC);
            }
            control(SET_OPEN, 0).ok_or(NO_IMM)?;
        }
        Mode::Native(mode) => {
            control(SET_OPEN, 1).ok_or(NO_IMM)?;
            control(SET_MODE, mode).ok_or(NO_IMM)?;
        }
    }
    // A successful SendMessageTimeout only confirms delivery, not the new state.
    for attempt in 0..3 {
        wait();
        let ok = match requested {
            Mode::English => control(GET_MODE, 0).ok_or(NO_IMM)? & IME_CMODE_NATIVE == 0,
            Mode::Close => control(GET_OPEN, 0).ok_or(NO_IMM)? == 0,
            Mode::Native(_) => {
                let mode = control(GET_MODE, 0).ok_or(NO_IMM)?;
                if ime == Ime::Japanese {
                    let kana = IME_CMODE_NATIVE | IME_CMODE_FULLSHAPE;
                    mode & kana == kana && control(GET_OPEN, 0).ok_or(NO_IMM)? != 0
                } else {
                    mode & IME_CMODE_NATIVE != 0 && control(GET_OPEN, 0) != Some(0)
                }
            }
        };
        if ok {
            return Ok(());
        }
        if attempt == 0 && requested == Mode::Close && ime == Ime::Japanese {
            let old = control(GET_MODE, 0).ok_or(NO_IMM)?;
            control(SET_MODE, old & !IME_CMODE_NATIVE);
            control(SET_OPEN, 0).ok_or(NO_IMM)?;
        }
    }
    Err("输入法模式切换未生效")
}

fn loaded_layouts() -> Result<Vec<Layout>, &'static str> {
    // SAFETY: None queries the size. The binding passes the length of the
    // borrowed output slice, which stays alive throughout the synchronous call.
    read_layouts(|buffer| unsafe { GetKeyboardLayoutList(buffer) })
}

// A single HKL is valid for the catalog and for two TSF profiles sharing it.
fn read_layouts(
    mut query: impl FnMut(Option<&mut [WinHkl]>) -> i32,
) -> Result<Vec<Layout>, &'static str> {
    const FAILED: &str = "无法读取系统键盘布局";
    for _ in 0..3 {
        let count = query(None);
        if count <= 0 || count == i32::MAX {
            return Err(FAILED);
        }
        // One spare slot distinguishes a complete snapshot from a growing list.
        let mut buffer = vec![WinHkl::default(); count as usize + 1];
        let copied = query(Some(&mut buffer));
        if copied <= 0 || copied as usize > buffer.len() {
            return Err(FAILED);
        }
        if copied as usize == buffer.len() {
            continue;
        }
        let mut order = Vec::with_capacity(copied as usize);
        for handle in &buffer[..copied as usize] {
            let layout = Layout(handle.0 as usize);
            if !handle.is_invalid() && !order.contains(&layout) {
                order.push(layout);
            }
        }
        return Ok(order);
    }
    Err("系统键盘布局正在变化，请重试")
}

// IMC_GETCONVERSIONMODE and IMC_GETOPENSTATUS are missing from windows-sys.
const GET_MODE: usize = 1;
const GET_OPEN: usize = 5;
const SET_MODE: usize = IMC_SETCONVERSIONMODE as usize;
const SET_OPEN: usize = IMC_SETOPENSTATUS as usize;
const FOCUS_CHANGED: &str = "前台窗口已改变，取消切换";

const WRONG_PROFILE: &str = "当前输入法与所选配置不符，请先切换系统输入法，或从托盘选择对应配置。";
const MISSING: &str = "所选输入法已卸载或不可用，请刷新列表并重新选择。";
const CHOOSE: &str = "请先在设置或托盘中选择输入法配置。";
const ACTIVATION_FAILED: &str = "无法确认指定输入法已生效，请检查 Windows 语言设置。";

#[derive(Clone, Default)]
pub struct Binding {
    pub options: ImeSettings,
    primary: Option<ImeProfile>,
    secondary: Option<ImeProfile>,
    missing: bool,
}
impl Binding {
    pub fn from_settings(s: &Settings, list: &[ImeProfile]) -> Self {
        let find = |id: &Option<String>| {
            id.as_ref()
                .and_then(|id| list.iter().find(|p| p.id == *id))
                .cloned()
        };
        let options = s.active();
        let primary = find(&s.selected_ime);
        let secondary = find(&options.secondary);
        let missing = (s.selected_ime.is_some() && primary.is_none())
            || (options.switching_method == Method::KeyboardLayouts
                && options.secondary.is_some()
                && secondary.is_none());
        Self {
            options,
            primary,
            secondary,
            missing,
        }
    }
    pub fn for_test(profile: ImeProfile, options: ImeSettings) -> Self {
        Self {
            options,
            primary: Some(profile),
            secondary: None,
            missing: false,
        }
    }
    pub(crate) fn check(&self) -> Result<(), &'static str> {
        if self.missing {
            return Err(MISSING);
        }
        if self.primary.is_none() {
            return Err(CHOOSE);
        }
        if self.secondary.is_some() && self.primary == self.secondary {
            return Err(ACTIVATION_FAILED);
        }
        Ok(())
    }
}

pub struct Request {
    foreground: usize,
    binding: Binding,
    switch: Option<Switch>,
}

impl Request {
    // Read layouts on each cycle from the existing hook message loop. A TIP
    // pair may share a single HKL and must never go through the two-HKL check.
    pub fn capture(binding: Binding) -> Result<Self, &'static str> {
        binding.check()?;
        let fg = unsafe { GetForegroundWindow() };
        if fg.is_null() {
            return Err(NO_FOREGROUND);
        }
        let method = binding.options.switching_method;
        let switch = if method == Method::KeyboardLayouts && binding.secondary.is_some() {
            None
        } else {
            Some(Switch::prepare(method, loaded_layouts)?)
        };
        Ok(Self {
            foreground: fg as usize,
            binding,
            switch,
        })
    }

    pub fn test(binding: Binding) -> Result<&'static str, &'static str> {
        if binding.options.toggle_key != ToggleKey::Recommended
            && !binding.options.allow_unknown_composition
        {
            return Err(keys::UNKNOWN);
        }
        let request = Self::capture(binding)?;
        let target = Target::current(request.foreground as HWND)?;
        let mut pid = 0;
        unsafe { GetWindowThreadProcessId(target.hwnd, &mut pid) };
        if pid == 0 || pid == std::process::id() {
            return Err("请在倒计时结束前聚焦其他程序的输入框。");
        }
        let current = target.layout().ok_or(FOCUS_CHANGED)?;
        let primary = request.binding.primary.clone().ok_or(CHOOSE)?;
        if !target.scope().active(&primary, current)? {
            return Err(WRONG_PROFILE);
        }
        let before = target.read_state(current, primary.provider).ok_or(NO_IMM)?;
        request.apply()?;
        if !target.matches(current, Some(&primary)) {
            return Err(FOCUS_CHANGED);
        }
        let after = target.read_state(current, primary.provider).ok_or(NO_IMM)?;
        if before.needs_native() == after.needs_native() {
            return Err(keys::FAILED);
        }
        Ok(if after.needs_native() {
            "已切换为英文"
        } else {
            "已切换为本地语言"
        })
    }

    pub fn apply(self) -> Result<Option<&'static str>, &'static str> {
        let target = Target::current(self.foreground as HWND)?;
        let current = target.layout().ok_or("无法查询键盘布局")?;
        let Some(switch) = self.switch else {
            let a = self.binding.primary.as_ref().ok_or(CHOOSE)?;
            let b = self.binding.secondary.as_ref().ok_or(MISSING)?;
            let next = pair_target(a, b, target.scope().active(a, current)?);
            return target.activate(current, next).map(|()| None);
        };
        let selected = self.binding.primary.as_ref();
        let bound = target.bound(current, selected)?;
        if matches!(switch, Switch::Internal) {
            let p = bound.ok_or(WRONG_PROFILE)?;
            if !p.supports_mode() {
                return Err(UNSUPPORTED);
            }
            let options = &self.binding.options;
            if options.toggle_key != ToggleKey::Recommended && p.customizable() {
                return keys::simulate(
                    &target,
                    current,
                    p,
                    options.toggle_key,
                    options.allow_unknown_composition,
                )
                .map(|()| p.provider.label());
            }
        }
        // No background profile following: only the explicitly selected profile
        // may supply vendor commands. A different layout uses the generic path.
        let provider = bound.map_or(Provider::Generic, |p| p.provider);
        let state = target.read_state(current, provider);
        let action = switch.decide(current, state, target.console)?;
        let next = match action {
            Action::Layout(to) => to,
            Action::Set(mode) => {
                let result = target.set_mode(current, bound, state.ok_or(NO_IMM)?, mode);
                match (&switch, result) {
                    (Switch::Layouts(list), Err(_)) if target.matches(current, bound) => {
                        list.next(current)
                    }
                    (_, result) => return result.map(|()| provider.label()),
                }
            }
        };
        let Switch::Layouts(list) = switch else {
            return Err(UNSUPPORTED);
        };
        target
            .switch_layout(&list, current, next, selected)
            .map(|()| None)
    }
}

fn pair_target<'a>(a: &'a ImeProfile, b: &'a ImeProfile, on_a: bool) -> &'a ImeProfile {
    if on_a { b } else { a }
}

fn window_layout(hwnd: HWND) -> Option<Layout> {
    if hwnd.is_null() {
        return None;
    }
    let tid = unsafe { GetWindowThreadProcessId(hwnd, null_mut()) };
    if tid == 0 {
        return None;
    }
    let hkl = unsafe { GetKeyboardLayout(tid) };
    (!hkl.is_null()).then_some(Layout(hkl as usize))
}

struct Target {
    foreground: HWND,
    hwnd: HWND,
    console: bool,
    scope: std::cell::OnceCell<Scope>,
}

impl Target {
    fn scope(&self) -> &Scope {
        self.scope.get_or_init(Scope::current)
    }

    fn bound<'a>(
        &self,
        layout: Layout,
        selected: Option<&'a ImeProfile>,
    ) -> Result<Option<&'a ImeProfile>, &'static str> {
        if let Some(profile) = selected
            && self.scope().active(profile, layout)?
        {
            Ok(Some(profile))
        } else {
            Ok(None)
        }
    }

    fn current(foreground: HWND) -> Result<Self, &'static str> {
        unsafe {
            if foreground != GetForegroundWindow() {
                return Err(FOCUS_CHANGED);
            }
            let tid = GetWindowThreadProcessId(foreground, null_mut());
            if tid == 0 {
                return Err(FOCUS_CHANGED);
            }
            let mut name = [0; 128];
            let n = GetClassNameW(foreground, name.as_mut_ptr(), name.len() as i32);
            let console = name[..n as usize]
                .iter()
                .copied()
                .eq("ConsoleWindowClass".encode_utf16());
            let mut gui = GUITHREADINFO {
                cbSize: size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            let hwnd =
                if !console && GetGUIThreadInfo(tid, &mut gui) != 0 && !gui.hwndFocus.is_null() {
                    gui.hwndFocus
                } else {
                    foreground
                };
            Ok(Self {
                foreground,
                hwnd,
                console,
                scope: std::cell::OnceCell::new(),
            })
        }
    }

    fn layout(&self) -> Option<Layout> {
        if unsafe { GetForegroundWindow() } != self.foreground {
            return None;
        }
        let layout = window_layout(self.hwnd)?;
        if self.console && layout.ime().is_some() {
            let ime = unsafe { ImmGetDefaultIMEWnd(self.hwnd) };
            return window_layout(ime).or(Some(layout));
        }
        Some(layout)
    }

    fn control(&self, layout: Layout, command: usize, value: u32) -> Option<u32> {
        if layout.ime().is_none() || self.layout() != Some(layout) {
            return None;
        }
        unsafe {
            let ime = ImmGetDefaultIMEWnd(self.hwnd);
            if ime.is_null() {
                return None;
            }
            let mut result = 0;
            (SendMessageTimeoutW(
                ime,
                WM_IME_CONTROL,
                command,
                value as isize,
                SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
                100,
                &mut result,
            ) != 0)
                .then_some(result as u32)
        }
    }

    fn focused(&self, layout: Layout) -> bool {
        self.layout() == Some(layout)
            && Self::current(self.foreground).is_ok_and(|now| now.hwnd == self.hwnd)
    }

    fn activate(&self, current: Layout, profile: &ImeProfile) -> Result<(), &'static str> {
        if !self.focused(current) {
            return Err(FOCUS_CHANGED);
        }
        let scope = self.scope();
        let tip = matches!(profile.kind, Kind::Tip(..)) && matches!(scope, Scope::Session);
        // A session TIP can be activated by GUID even if the optional HKL bridge is unavailable.
        let hkl = match loaded_layouts() {
            Ok(layouts) => scope.bridge(profile, &layouts)?,
            Err(_) if tip => None,
            Err(error) => return Err(error),
        };
        if !self.focused(current) {
            return Err(FOCUS_CHANGED);
        }
        if tip {
            scope.request_session_tip(profile);
        }
        let start = Instant::now();
        let mut posted = false;
        let mut retried = false;
        while start.elapsed() < Duration::from_millis(500) {
            let now = Self::current(self.foreground)?;
            let layout = now.layout().ok_or(FOCUS_CHANGED)?;
            if scope.active(profile, layout)? {
                return now.restore_native(layout, Some(profile));
            }
            // TSF can accept a profile but defer it until the input language
            // changes. Only bridge to an already loaded HKL, then verify the GUIDs.
            if !posted && (!tip || start.elapsed() >= Duration::from_millis(80)) {
                posted = true;
                if let Some(h) = hkl
                    && (!tip || layout.lang() != profile.lang)
                    && unsafe { PostMessageW(now.hwnd, WM_INPUTLANGCHANGEREQUEST, 0, h as isize) }
                        == 0
                {
                    return Err(ACTIVATION_FAILED);
                }
            }
            if tip && posted && !retried && layout.lang() == profile.lang {
                retried = true;
                scope.request_session_tip(profile);
            }
            sleep(Duration::from_millis(15));
        }
        Err(ACTIVATION_FAILED)
    }

    fn matches(&self, layout: Layout, selected: Option<&ImeProfile>) -> bool {
        self.focused(layout) && selected.is_none_or(|p| self.scope().active(p, layout) == Ok(true))
    }

    fn read_state(&self, layout: Layout, provider: Provider) -> Option<ImeState> {
        if provider.specialized() {
            let mode = self.control(layout, GET_MODE, 0);
            let open = self.control(layout, GET_OPEN, 0).map(|v| v != 0);
            return vendor::state(provider, mode, open);
        }
        read_state(layout, |cmd| self.control(layout, cmd, 0))
    }

    fn set_mode(
        &self,
        layout: Layout,
        selected: Option<&ImeProfile>,
        initial: ImeState,
        mode: Mode,
    ) -> Result<(), &'static str> {
        if !self.matches(layout, selected) {
            return Err(FOCUS_CHANGED);
        }
        let provider = selected.map_or(Provider::Generic, |p| p.provider);
        if provider.specialized() {
            return vendor::apply(
                provider,
                initial,
                matches!(mode, Mode::Native(_)),
                |command| {
                    if !self.matches(layout, selected) {
                        return Err(FOCUS_CHANGED);
                    }
                    let (cmd, value) = match command {
                        vendor::Command::Open(on) => (SET_OPEN, u32::from(on)),
                        vendor::Command::Convert(value) => (SET_MODE, value),
                        vendor::Command::WeaselAscii(ascii) => {
                            return vendor::set_weasel_ascii(ascii);
                        }
                    };
                    self.control(layout, cmd, value).ok_or(NO_IMM).map(|_| ())
                },
                || {
                    if !self.matches(layout, selected) {
                        return None;
                    }
                    self.read_state(layout, provider)
                },
                || sleep(Duration::from_millis(20)),
            );
        }
        apply_mode(
            layout.ime().ok_or(UNSUPPORTED)?,
            mode,
            |cmd, value| self.control(layout, cmd, value),
            || sleep(Duration::from_millis(20)),
        )
    }

    fn switch_layout(
        &self,
        list: &Layouts,
        from: Layout,
        to: Layout,
        selected: Option<&ImeProfile>,
    ) -> Result<(), &'static str> {
        if !self.focused(from) {
            return Err(FOCUS_CHANGED);
        }
        self.scope().request_layout(to, |hkl| unsafe {
            PostMessageW(self.hwnd, WM_INPUTLANGCHANGEREQUEST, 0, hkl as isize) != 0
        })?;
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(500) {
            let actual = self.layout().ok_or(FOCUS_CHANGED)?;
            if list.reached(from, to, actual) {
                let target = Self::current(self.foreground)?;
                return target.restore_native(actual, target.bound(actual, selected)?);
            }
            sleep(Duration::from_millis(10));
        }
        Err("窗口未接受目标键盘布局或响应超时")
    }

    // Pair and cycle mode both arrive here only after verifying the destination.
    // The new layout may have replaced the focused child and its IME context.
    fn restore_native(
        &self,
        layout: Layout,
        bound: Option<&ImeProfile>,
    ) -> Result<(), &'static str> {
        if bound.is_some_and(|p| !p.supports_mode()) {
            return Ok(());
        }
        let provider = bound.map_or(Provider::Generic, |p| p.provider);
        if let Some((state, mode)) = on_arrival(layout, || self.read_state(layout, provider)) {
            self.set_mode(layout, bound, state, mode)
                .map_err(|_| RESTORE_FAILED)?;
        }
        Ok(())
    }
}

const RESTORE_FAILED: &str = "键盘布局已切换，但未能开启本地输入模式。";

fn on_arrival(layout: Layout, read: impl FnOnce() -> Option<ImeState>) -> Option<(ImeState, Mode)> {
    let ime = layout.ime()?;
    let state = read()?;
    state
        .needs_native()
        .then(|| (state, ime.native_mode(state.mode)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unconfirmed_switches_are_reported_but_an_interrupted_switch_is_quiet() {
        let error = apply_mode(
            Ime::Chinese,
            Mode::English,
            |cmd, _| Some(if cmd == GET_MODE { 0x401 } else { 1 }),
            || {},
        )
        .unwrap_err();
        assert!(should_notify(error));
        assert!(should_notify("窗口未接受目标键盘布局或响应超时"));
        assert!(should_notify(
            "无法发送键盘布局切换请求，请检查目标窗口权限"
        ));
        assert!(!should_notify(FOCUS_CHANGED));
        assert!(!should_notify(NO_FOREGROUND));
    }

    #[test]
    fn manual_selection_never_follows_a_different_or_missing_profile() {
        let sample = |id: &str, guid: u128| ImeProfile {
            id: id.into(),
            name: "同一语言".into(),
            lang: 0x0804,
            kind: Kind::Tip(Default::default(), windows::core::GUID::from_u128(guid)),
            provider: Provider::Generic,
            system: false,
        };
        let a = sample("tip:a", 1);
        let b = sample("tip:b", 2);
        let installed = [a.clone(), b.clone()];
        let mut s = Settings::default();
        assert_eq!(Binding::from_settings(&s, &installed).check(), Err(CHOOSE));
        s.select(&a.id, true);
        assert_eq!(
            Binding::from_settings(&s, std::slice::from_ref(&b)).check(),
            Err(MISSING)
        );
        let config = s.ime_profiles.get_mut(&a.id).unwrap();
        config.switching_method = Method::KeyboardLayouts;
        config.secondary = Some(b.id.clone());
        assert_eq!(
            Binding::from_settings(&s, std::slice::from_ref(&a)).check(),
            Err(MISSING)
        );
        let binding = Binding::from_settings(&s, &installed);
        assert!(binding.check().is_ok());
        assert_eq!(pair_target(&a, &b, true), &b);
        assert_eq!(pair_target(&a, &b, false), &a);
        assert_eq!(s.selected_ime.as_deref(), Some("tip:a"));
    }

    #[test]
    fn arrival_restores_only_an_inactive_cjk_mode() {
        for (keyboard, old, want) in [
            (PINYIN, status(0, true), 1),
            (PINYIN, status(0x401, false), 0x401),
            (Layout(0x0404), status(0x400, true), 0x401),
            (JAPANESE, status(0, false), 0x19),
            (Layout(0x0412), status(0, true), 1),
        ] {
            let (_, mode) = on_arrival(keyboard, || Some(old)).unwrap();
            assert_eq!(mode, Mode::Native(want));
        }
        assert!(on_arrival(US, || panic!("unexpected IMM read")).is_none());
        assert!(on_arrival(PINYIN, || Some(status(0x401, true))).is_none());
        assert!(on_arrival(JAPANESE, || None).is_none());
    }

    const US: Layout = Layout(0x0409_0409);
    const DVORAK: Layout = Layout(0xf002_0409);
    const PINYIN: Layout = Layout(0x0804_0804);
    const JAPANESE: Layout = Layout(0xe001_0411);

    #[test]
    fn a_closed_ime_does_not_confirm_native_input_just_because_the_bit_is_set() {
        for ime in [Ime::Chinese, Ime::Korean] {
            let closed = apply_mode(
                ime,
                Mode::Native(1),
                |cmd, _| Some(u32::from(cmd == GET_MODE)),
                || {},
            );
            assert!(closed.is_err());
        }
    }

    #[test]
    fn non_cjk_skips_imm_and_a_closed_japanese_ime_can_lack_conversion_data() {
        for keyboard in [US, Layout(0x0407_0407), Layout(0x0419_0419)] {
            assert!(read_state(keyboard, |_| panic!("unexpected IMM read")).is_none());
        }
        let closed = read_state(JAPANESE, |cmd| (cmd == GET_OPEN).then_some(0));
        assert_eq!(
            Switch::Internal.decide(JAPANESE, closed, false),
            Ok(Action::Set(Mode::Native(0x19)))
        );
        assert!(read_state(PINYIN, |_| None).is_none());
        assert!(read_state(JAPANESE, |_| None).is_none());
    }

    #[test]
    fn layout_restore_sets_the_native_bit_without_erasing_other_flags() {
        let layouts = Switch::Layouts(Layouts::for_cycle(vec![US, PINYIN]).unwrap());
        let punctuation = Some(status(0x400, true));
        assert_eq!(
            layouts.decide(PINYIN, punctuation, false),
            Ok(Action::Set(Mode::Native(0x401)))
        );
        assert_eq!(
            Switch::Internal.decide(PINYIN, punctuation, false),
            Ok(Action::Set(Mode::Native(1)))
        );
    }

    fn copy_layouts(buffer: &mut [WinHkl], layouts: &[Layout]) -> i32 {
        for (slot, layout) in buffer.iter_mut().zip(layouts) {
            *slot = WinHkl(layout.0 as _);
        }
        layouts.len().min(buffer.len()) as i32
    }

    fn snapshot(layouts: &[Layout]) -> Vec<Layout> {
        read_layouts(|buffer| match buffer {
            None => layouts.len() as i32,
            Some(out) => copy_layouts(out, layouts),
        })
        .unwrap()
    }

    #[test]
    fn additions_and_removals_between_count_and_copy_are_handled() {
        let mut counts = [1, 3].into_iter();
        let list = read_layouts(|buffer| match buffer {
            None => counts.next().unwrap(),
            Some(out) => copy_layouts(out, &[US, PINYIN, JAPANESE]),
        })
        .unwrap();
        assert_eq!(list, [US, PINYIN, JAPANESE]);
        let shrunk = read_layouts(|buffer| match buffer {
            None => 3,
            Some(out) => {
                copy_layouts(out, &[PINYIN, US]);
                1 // Only the first slot belongs to this snapshot.
            }
        })
        .unwrap();
        assert_eq!(shrunk, [PINYIN]);
        assert_eq!(Layouts::for_cycle(shrunk).unwrap_err(), TOO_FEW);
    }

    #[test]
    fn enumerating_filters_invalid_and_duplicate_handles_in_windows_order() {
        let list = snapshot(&[Layout(0), US, DVORAK, US, Layout(usize::MAX), PINYIN]);
        assert_eq!(list, [US, DVORAK, PINYIN]);
        assert_eq!(snapshot(&[PINYIN, PINYIN]), [PINYIN]);
    }

    #[test]
    fn invalid_counts_and_failed_copies_never_become_layouts() {
        for count in [-1, 0, i32::MAX] {
            assert!(
                read_layouts(|buffer| {
                    assert!(buffer.is_none());
                    count
                })
                .is_err()
            );
        }
        for copied in [-1, 0, 3] {
            assert!(read_layouts(|buffer| if buffer.is_none() { 1 } else { copied }).is_err());
        }
    }

    #[test]
    fn continuously_growing_list_stops_after_three_snapshots() {
        let mut copies = 0;
        let result = read_layouts(|buffer| match buffer {
            None => 1,
            Some(out) => {
                copies += 1;
                copy_layouts(out, &[US, JAPANESE])
            }
        });
        assert!(result.is_err());
        assert_eq!(copies, 3);
    }

    #[test]
    fn delayed_ime_state_is_rechecked_but_never_accepted_on_timeout() {
        let mut reads = 0;
        let mut writes = Vec::new();
        let result = apply_mode(
            Ime::Japanese,
            Mode::Native(0x19),
            |cmd, value| match cmd {
                GET_MODE => {
                    reads += 1;
                    Some(if reads == 1 { 3 } else { 0x19 })
                }
                GET_OPEN => Some(1),
                _ => {
                    writes.push((cmd, value));
                    Some(0)
                }
            },
            || {},
        );
        assert_eq!(result, Ok(()));
        assert_eq!(reads, 2);
        assert_eq!(writes, [(SET_OPEN, 1), (SET_MODE, 0x19)]);
        let mut waits = 0;
        let stuck = apply_mode(
            Ime::Japanese,
            Mode::Native(0x19),
            |cmd, _| Some(if cmd == GET_MODE { 0x19 } else { 0 }),
            || waits += 1,
        );
        assert!(stuck.is_err());
        assert_eq!(waits, 3);
        assert!(apply_mode(Ime::Korean, Mode::Native(1), |_, _| None, || panic!()).is_err());
    }

    #[test]
    fn pinyin_and_japanese_requests_are_confirmed_by_readback() {
        let mut sent = Vec::new();
        let mut waits = 0;
        let result = apply_mode(
            Ime::Chinese,
            Mode::English,
            |cmd, value| {
                sent.push((cmd, value));
                Some(if cmd == GET_MODE { 0x400 } else { 1 })
            },
            || waits += 1,
        );
        assert_eq!(result, Ok(()));
        assert_eq!(waits, 1);
        assert_eq!(sent, [(SET_MODE, 0), (GET_MODE, 0)]);

        let mut sent = Vec::new();
        let result = apply_mode(
            Ime::Japanese,
            Mode::Close,
            |cmd, value| {
                sent.push((cmd, value));
                Some(0)
            },
            || {},
        );
        assert_eq!(result, Ok(()));
        assert_eq!(sent, [(SET_OPEN, 0), (GET_OPEN, 0)]);
    }

    #[test]
    fn legacy_console_uses_english_submode_only_for_a_chinese_english_pair() {
        let pair = Switch::Layouts(Layouts::for_cycle(vec![US, PINYIN]).unwrap());
        let native = Some(status(0x401, true));
        assert_eq!(
            pair.decide(PINYIN, native, true),
            Ok(Action::Set(Mode::Close))
        );
        assert_eq!(
            pair.decide(PINYIN, Some(status(0, false)), true),
            Ok(Action::Set(Mode::Native(1)))
        );
        let other = Switch::Layouts(Layouts::for_cycle(vec![Layout(0x0407_0407), PINYIN]).unwrap());
        assert_eq!(
            other.decide(PINYIN, native, true),
            Ok(Action::Layout(Layout(0x0407_0407)))
        );
    }

    #[test]
    fn layout_mode_restores_cjk_before_cycling_and_reloads_each_press() {
        let two = Switch::prepare(Method::KeyboardLayouts, || Ok(vec![US, PINYIN])).unwrap();
        let three =
            Switch::prepare(Method::KeyboardLayouts, || Ok(vec![US, PINYIN, JAPANESE])).unwrap();
        let native = Some(status(0x401, true));
        assert_eq!(two.decide(PINYIN, native, false), Ok(Action::Layout(US)));
        assert_eq!(
            three.decide(PINYIN, native, false),
            Ok(Action::Layout(JAPANESE))
        );
        assert_eq!(
            three.decide(PINYIN, native, true),
            Ok(Action::Layout(JAPANESE))
        );
        assert_eq!(
            three.decide(PINYIN, None, false),
            Ok(Action::Layout(JAPANESE))
        );
        assert_eq!(
            three.decide(JAPANESE, Some(status(0x10, false)), false),
            Ok(Action::Set(Mode::Native(0x19)))
        );
        for (old, expected) in [(status(0, true), 1), (status(0x401, false), 0x401)] {
            assert_eq!(
                two.decide(PINYIN, Some(old), false),
                Ok(Action::Set(Mode::Native(expected)))
            );
        }
        assert!(matches!(
            Switch::prepare(Method::KeyboardLayouts, || Ok(vec![PINYIN])),
            Err(TOO_FEW)
        ));
    }

    #[test]
    fn internal_mode_never_enumerates_or_switches_layouts() {
        let internal = Switch::prepare(Method::ImeNativeMode, || {
            panic!("must work with just Pinyin")
        })
        .unwrap();
        for (mode, expected) in [
            (0x401, Mode::English),
            (0x400, Mode::Native(1)),
            (1, Mode::English),
            (0, Mode::Native(1)),
        ] {
            assert_eq!(
                internal.decide(PINYIN, Some(status(mode, true)), false),
                Ok(Action::Set(expected))
            );
        }
        assert_eq!(internal.decide(US, None, false), Err(UNSUPPORTED));
        assert_eq!(internal.decide(PINYIN, None, false), Err(NO_IMM));
    }

    #[test]
    fn japanese_open_status_and_kana_preferences_are_both_significant() {
        let ja = JAPANESE.ime().unwrap();
        assert_eq!(ja.toggle_mode(status(0x19, true)), Ok(Mode::Close));
        assert_eq!(ja.toggle_mode(status(0x19, false)), Ok(Mode::Native(0x19)));
        assert_eq!(ja.toggle_mode(status(0x10, true)), Ok(Mode::Native(0x19)));
        assert_eq!(ja.toggle_mode(status(0, false)), Ok(Mode::Native(0x19)));
        assert_eq!(ja.toggle_mode(status(0x0b, false)), Ok(Mode::Native(0x0b)));
        assert_eq!(ja.toggle_mode(status(0x03, false)), Ok(Mode::Native(0x0b)));
        assert!(
            ja.toggle_mode(ImeState {
                mode: 0x19,
                open: None
            })
            .is_err()
        );
    }

    #[test]
    fn internal_switch_reopens_a_closed_ime_even_with_a_stale_native_bit() {
        for layout in [PINYIN, Layout(0x0404), Layout(0x0412)] {
            let state = status(0x401, false);
            let result = Switch::Internal.decide(layout, Some(state), false);
            assert_eq!(result, Ok(Action::Set(Mode::Native(1))));
            let Ok(Action::Set(mode)) = result else {
                unreachable!()
            };
            let mut writes = Vec::new();
            apply_mode(
                layout.ime().unwrap(),
                mode,
                |cmd, value| {
                    if matches!(cmd, SET_OPEN | SET_MODE) {
                        writes.push((cmd, value));
                    }
                    Some(1)
                },
                || {},
            )
            .unwrap();
            assert_eq!(writes, [(SET_OPEN, 1), (SET_MODE, 1)]);
            for open in [None, Some(true)] {
                assert_eq!(
                    Switch::Internal.decide(layout, Some(ImeState { mode: 0x401, open }), false),
                    Ok(Action::Set(Mode::English))
                );
            }
        }
    }

    #[test]
    fn pinyin_and_other_cjk_switch_inside_the_existing_layout() {
        for lang in [0x0804, 0x0404, 0x0c04, 0x1404, 0x1004, 0x0412] {
            let keyboard = Layout(lang);
            let ime = keyboard.ime().unwrap();
            assert_eq!(ime.toggle_mode(status(0x401, true)), Ok(Mode::English));
            assert_eq!(ime.toggle_mode(status(0x400, true)), Ok(Mode::Native(1)));
            assert_eq!(ime.toggle_mode(status(0, false)), Ok(Mode::Native(1)));
        }
        assert!(US.ime().is_none());
        assert!(Layout(0x0407).ime().is_none());
    }

    fn status(mode: u32, open: bool) -> ImeState {
        ImeState {
            mode,
            open: Some(open),
        }
    }

    #[test]
    fn unknown_handles_and_language_aliases_do_not_hide_an_unchanged_keyboard() {
        let list = Layouts::for_cycle(snapshot(&[US, PINYIN, US, JAPANESE, Layout(0)])).unwrap();
        assert_eq!(list.next(US), PINYIN);
        assert_eq!(list.next(PINYIN), JAPANESE);
        assert_eq!(list.next(JAPANESE), US);
        assert_eq!(list.next(Layout(0xdead_beef)), US);
        let alias = Layout(0xe008_0804);
        assert_eq!(list.next(alias), JAPANESE);
        assert!(list.reached(US, PINYIN, alias));
        assert!(!list.reached(alias, PINYIN, alias));
        let two_us = Layouts::for_cycle(vec![US, DVORAK, JAPANESE]).unwrap();
        assert!(!two_us.reached(JAPANESE, US, DVORAK));
        assert_eq!(two_us.next(DVORAK), JAPANESE);
        assert_eq!(
            Layouts::for_cycle(snapshot(&[PINYIN, PINYIN])).unwrap_err(),
            TOO_FEW
        );
        assert_eq!(Layouts::for_cycle(vec![]).unwrap_err(), TOO_FEW);
    }

    #[test]
    fn layouts_follow_windows_order_and_require_a_real_change() {
        for pair in [
            [US, PINYIN],
            [US, JAPANESE],
            [Layout(0x0407_0407), Layout(0x0419_0419)],
            [US, DVORAK],
        ] {
            let [a, b] = pair;
            let list = Layouts::for_cycle(snapshot(&[a, b, a])).unwrap();
            assert_eq!(list.next(a), b);
            assert_eq!(list.next(b), a);
            assert!(!list.reached(a, b, a));
            assert!(list.reached(a, b, b));
        }
    }
}
