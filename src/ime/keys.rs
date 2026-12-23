//! Explicit, per-profile alternative to the built-in IME command.
use super::{FOCUS_CHANGED, Layout, NO_IMM, Target, catalog::ImeProfile};
use crate::data::ToggleKey;
use std::{
    mem::size_of,
    ptr::null_mut,
    thread::sleep,
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    System::Threading::GetCurrentThreadId,
    UI::{
        Input::{
            Ime::{GCS_COMPSTR, ImmGetCompositionStringW, ImmGetContext, ImmReleaseContext},
            KeyboardAndMouse::*,
        },
        WindowsAndMessaging::GetWindowThreadProcessId,
    },
};

pub(crate) const MARK: usize = 0x4c54_4150;
pub(crate) const UNKNOWN: &str =
    "未发送按键。请开启「允许在外部应用模拟按键」，或改用「推荐方式」。";
pub(crate) const COMPOSING: &str = "正在组字，本次未切换。";
pub(crate) const HELD: &str = "请先松开其他按键再切换。";
pub(crate) const FAILED: &str = "未确认按键切换成功，请检查输入法自身的切换键。";

fn keys(key: ToggleKey) -> &'static [u16] {
    match key {
        ToggleKey::LeftShift => &[VK_LSHIFT],
        ToggleKey::RightShift => &[VK_RSHIFT],
        ToggleKey::LeftCtrl => &[VK_LCONTROL],
        ToggleKey::RightCtrl => &[VK_RCONTROL],
        ToggleKey::CtrlSpace => &[VK_LCONTROL, VK_SPACE],
        ToggleKey::Recommended => &[],
    }
}
fn event(key: u16, up: bool) -> INPUT {
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: key,
                dwExtraInfo: MARK,
                dwFlags: if up { KEYEVENTF_KEYUP } else { 0 },
                ..Default::default()
            },
        },
    }
}
fn composition(target: &Target) -> Option<bool> {
    unsafe {
        // A foreign thread's HIMC cannot reliably be inspected here. Never read the text.
        if GetWindowThreadProcessId(target.hwnd, null_mut()) != GetCurrentThreadId() {
            return None;
        }
        let imc = ImmGetContext(target.hwnd);
        if imc.is_null() {
            return None;
        }
        let n = ImmGetCompositionStringW(imc, GCS_COMPSTR, null_mut(), 0);
        ImmReleaseContext(target.hwnd, imc);
        (n >= 0).then_some(n > 0)
    }
}

fn permit(composing: Option<bool>, allow_unknown: bool) -> Result<(), &'static str> {
    match composing {
        Some(true) => Err(COMPOSING),
        None if !allow_unknown => Err(UNKNOWN),
        _ => Ok(()),
    }
}

pub(super) fn simulate(
    target: &Target,
    layout: Layout,
    profile: &ImeProfile,
    key: ToggleKey,
    allow_unknown: bool,
) -> Result<(), &'static str> {
    let chord = keys(key);
    if chord.is_empty() || !profile.customizable() {
        return Err(FAILED);
    }
    let valid = || target.matches(layout, Some(profile));
    let start = Instant::now();
    while (8..=254).any(|vk| unsafe { GetAsyncKeyState(vk) < 0 }) {
        if start.elapsed() >= Duration::from_millis(350) {
            return Err(HELD);
        }
        sleep(Duration::from_millis(10));
    }
    if !valid() {
        return Err(FOCUS_CHANGED);
    }
    permit(composition(target), allow_unknown)?;
    let before = target.read_state(layout, profile.provider).ok_or(NO_IMM)?;
    let down: Vec<_> = chord.iter().map(|&key| event(key, false)).collect();
    if !valid() {
        return Err(FOCUS_CHANGED);
    }
    let n =
        unsafe { SendInput(down.len() as u32, down.as_ptr(), size_of::<INPUT>() as i32) } as usize;
    if n == 0 {
        return Err(FAILED);
    }
    sleep(Duration::from_millis(15));
    // Release even after a partial send or a focus change.
    let up: Vec<_> = chord[..n]
        .iter()
        .rev()
        .map(|&key| event(key, true))
        .collect();
    let released = unsafe { SendInput(n as u32, up.as_ptr(), size_of::<INPUT>() as i32) } as usize;
    if released != n {
        unsafe {
            SendInput(
                (n - released) as u32,
                up[released..].as_ptr(),
                size_of::<INPUT>() as i32,
            );
        }
        return Err(FAILED);
    }
    if n != down.len() {
        return Err(FAILED);
    }
    for _ in 0..3 {
        sleep(Duration::from_millis(30));
        if !valid() {
            return Err(FOCUS_CHANGED);
        }
        if target
            .read_state(layout, profile.provider)
            .is_some_and(|s| s.needs_native() != before.needs_native())
        {
            return Ok(());
        }
    }
    Err(FAILED)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_explicit_keys_can_be_simulated_and_grouping_blocks_them() {
        assert!(keys(ToggleKey::Recommended).is_empty());
        assert_eq!(keys(ToggleKey::CtrlSpace), [VK_LCONTROL, VK_SPACE]);
        assert_eq!(permit(None, false), Err(UNKNOWN));
        assert_eq!(permit(Some(true), true), Err(COMPOSING));
        assert!(permit(Some(false), false).is_ok());
        assert!(permit(None, true).is_ok());
        for up in [false, true] {
            let input = event(VK_RSHIFT, up);
            assert_eq!(unsafe { input.Anonymous.ki.dwExtraInfo }, MARK);
        }
    }
}
