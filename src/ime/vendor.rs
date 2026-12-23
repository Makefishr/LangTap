//! Chinese text services with mode semantics different from Microsoft Pinyin.
use super::{IME_CMODE_NATIVE, ImeState, profile::Provider};
use windows_sys::{
    Win32::{
        Foundation::{CloseHandle, HWND},
        System::Threading::{
            OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
        },
        UI::WindowsAndMessaging::{
            FindWindowW, GetWindowThreadProcessId, SMTO_ABORTIFHUNG, SMTO_ERRORONEXIT,
            SendMessageTimeoutW, WM_COMMAND,
        },
    },
    core::w,
};

pub(super) const WEASEL_UNAVAILABLE: &str = "未能连接当前小狼毫服务，请检查小狼毫是否正常运行。";
pub(super) const UNCONFIRMED: &str = "输入法未确认中英文切换，请检查当前输入框是否支持。";

pub(super) fn state(
    provider: Provider,
    conversion: Option<u32>,
    open: Option<bool>,
) -> Option<ImeState> {
    let mode = match (provider, conversion, open) {
        // WeType may report 1 in BOTH languages. A closed keyboard is English.
        (Provider::WeType, _, Some(false)) => 0,
        (Provider::WeType | Provider::Sogou, None, Some(on)) => u32::from(on),
        (Provider::Sogou | Provider::Weasel, Some(mode), Some(false)) => mode & !IME_CMODE_NATIVE,
        (_, mode, _) => mode?,
    };
    Some(ImeState { mode, open })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Command {
    Open(bool),
    Convert(u32),
    WeaselAscii(bool),
}

fn primary(provider: Provider, initial: ImeState, native: bool) -> Command {
    match provider {
        Provider::WeType if initial.open.is_some() => Command::Open(native),
        Provider::Weasel => Command::WeaselAscii(!native),
        // Keep Sogou's punctuation and full-width flags when changing the low bit.
        Provider::Sogou => Command::Convert((initial.mode & !IME_CMODE_NATIVE) | u32::from(native)),
        _ => Command::Convert(u32::from(native)),
    }
}

pub(super) fn apply(
    provider: Provider,
    initial: ImeState,
    native: bool,
    mut send: impl FnMut(Command) -> Result<(), &'static str>,
    mut read: impl FnMut() -> Option<ImeState>,
    mut wait: impl FnMut(),
) -> Result<(), &'static str> {
    let first = primary(provider, initial, native);
    if native && initial.open == Some(false) && !matches!(first, Command::Open(_)) {
        send(Command::Open(true))?;
    }
    let fallback = match (provider, first) {
        (Provider::WeType, Command::Open(_)) => Some(Command::Convert(u32::from(native))),
        (Provider::Sogou, Command::Convert(mode)) if mode != u32::from(native) => {
            Some(Command::Convert(u32::from(native)))
        }
        (Provider::Sogou, _) if !native && initial.open.is_some() => Some(Command::Open(false)),
        (Provider::Sogou, _) if native => Some(Command::Convert(0x401)),
        _ => None,
    };
    // Never synthesize Shift or repeat a toggle. Each command sets an absolute state.
    for command in [Some(first), fallback].into_iter().flatten() {
        send(command)?;
        for _ in 0..3 {
            wait();
            let current = read().ok_or(super::NO_IMM)?;
            if current.needs_native() != native {
                return Ok(());
            }
        }
    }
    Err(UNCONFIRMED)
}

fn weasel_server() -> Option<HWND> {
    // Use the running server in this desktop. Never launch a helper from PATH
    // or a writable registry entry, especially when LangTap is elevated.
    let class = w!("WeaselIPCWindow_1.0");
    unsafe {
        let hwnd = FindWindowW(class, class);
        let mut pid = 0;
        if hwnd.is_null() || GetWindowThreadProcessId(hwnd, &mut pid) == 0 {
            return None;
        }
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if process.is_null() {
            return None;
        }
        let mut path = [0u16; 1024];
        let mut len = path.len() as u32;
        let ok = QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len);
        CloseHandle(process);
        if ok == 0 {
            return None;
        }
        let name = path[..len as usize].rsplit(|&c| c == b'\\' as u16).next()?;
        String::from_utf16_lossy(name)
            .eq_ignore_ascii_case("WeaselServer.exe")
            .then_some(hwnd)
    }
}

pub(super) fn set_weasel_ascii(ascii: bool) -> Result<(), &'static str> {
    send_weasel_command(weasel_server().ok_or(WEASEL_UNAVAILABLE)?, ascii)
}

fn send_weasel_command(server: HWND, ascii: bool) -> Result<(), &'static str> {
    // rime/weasel: include/resource.h and WeaselIPCServer/WeaselServerImpl.cpp
    // OnCommand uses session 0 for the same ASCII actions as /ascii and /nascii.
    const ENABLE_ASCII: usize = 40013;
    const DISABLE_ASCII: usize = 40014;
    let command = if ascii { ENABLE_ASCII } else { DISABLE_ASCII };
    let mut result = 0;
    let sent = unsafe {
        SendMessageTimeoutW(
            server,
            WM_COMMAND,
            command,
            0,
            SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT,
            100,
            &mut result,
        )
    };
    (sent != 0).then_some(()).ok_or(WEASEL_UNAVAILABLE)
}

#[cfg(test)]
mod tests {
    use super::super::{Ime, Mode};
    use super::*;

    #[test]
    fn both_directions_are_verified_against_the_service_specific_readback() {
        for (provider, local, latin) in [
            (Provider::Sogou, (0x409, true), (0x408, true)),
            (Provider::WeType, (1, true), (1, false)),
            (Provider::Weasel, (0x401, true), (0x400, true)),
        ] {
            let sample = |(mode, open)| state(provider, Some(mode), Some(open)).unwrap();
            for (from, to, want_native) in [(local, latin, false), (latin, local, true)] {
                let initial = sample(from);
                let requested = Ime::Chinese.toggle_mode(initial).unwrap();
                assert_eq!(matches!(requested, Mode::Native(_)), want_native);
                let mut commands = Vec::new();
                let result = apply(
                    provider,
                    initial,
                    want_native,
                    |cmd| {
                        commands.push(cmd);
                        Ok(())
                    },
                    || Some(sample(to)),
                    || {},
                );
                assert_eq!(result, Ok(()));
                assert_eq!(commands.len(), 1);
            }
        }
    }

    #[test]
    fn fallback_needs_evidence_and_cancels_when_the_target_changes() {
        let old = ImeState {
            mode: 0x401,
            open: Some(true),
        };
        let mut written = Vec::new();
        let mut replies = [
            old,
            old,
            old,
            ImeState {
                mode: 0,
                open: Some(true),
            },
        ]
        .into_iter();
        let result = apply(
            Provider::Sogou,
            old,
            false,
            |cmd| {
                written.push(cmd);
                Ok(())
            },
            || replies.next(),
            || {},
        );
        assert_eq!(result, Ok(()));
        assert_eq!(written, [Command::Convert(0x400), Command::Convert(0)]);
        let result = apply(
            Provider::Weasel,
            old,
            false,
            |_| Err(super::super::FOCUS_CHANGED),
            || panic!(),
            || panic!(),
        );
        assert_eq!(result, Err(super::super::FOCUS_CHANGED));
        let mut count = 0;
        let result = apply(
            Provider::WeType,
            old,
            false,
            |_| {
                count += 1;
                Ok(())
            },
            || None,
            || {},
        );
        assert!(result.is_err());
        assert_eq!(count, 1);
    }

    #[test]
    fn delayed_changes_do_not_get_a_second_command() {
        let cn = ImeState {
            mode: 0x401,
            open: Some(true),
        };
        let en = ImeState {
            mode: 0,
            open: Some(false),
        };
        for provider in [Provider::WeType, Provider::Sogou, Provider::Weasel] {
            let mut writes = Vec::new();
            let mut reads = [cn, cn, en].into_iter();
            apply(
                provider,
                cn,
                false,
                |cmd| {
                    writes.push(cmd);
                    Ok(())
                },
                || reads.next(),
                || {},
            )
            .unwrap();
            assert_eq!(writes.len(), 1);
        }
    }

    #[test]
    fn an_unchanged_state_gets_at_most_one_fallback_never_a_blind_toggle() {
        let cn = ImeState {
            mode: 0x401,
            open: Some(true),
        };
        let mut wechat = Vec::new();
        assert!(
            apply(
                Provider::WeType,
                cn,
                false,
                |cmd| {
                    wechat.push(cmd);
                    Ok(())
                },
                || Some(cn),
                || {}
            )
            .is_err()
        );
        assert_eq!(wechat, [Command::Open(false), Command::Convert(0)]);
        let mut rime = Vec::new();
        assert!(
            apply(
                Provider::Weasel,
                cn,
                false,
                |cmd| {
                    rime.push(cmd);
                    Ok(())
                },
                || Some(cn),
                || {}
            )
            .is_err()
        );
        assert_eq!(rime, [Command::WeaselAscii(true)]);
    }

    #[test]
    fn each_service_has_its_own_absolute_mode_request() {
        let chinese = ImeState {
            mode: 0x409,
            open: Some(true),
        };
        let english = ImeState {
            mode: 0x408,
            open: Some(true),
        };
        assert_eq!(
            primary(Provider::Sogou, chinese, false),
            Command::Convert(0x408)
        );
        assert_eq!(
            primary(Provider::Sogou, english, true),
            Command::Convert(0x409)
        );
        assert_eq!(
            primary(Provider::WeType, chinese, false),
            Command::Open(false)
        );
        assert_eq!(
            primary(Provider::WeType, english, true),
            Command::Open(true)
        );
        assert_eq!(
            primary(Provider::Weasel, chinese, false),
            Command::WeaselAscii(true)
        );
        assert_eq!(
            primary(Provider::Weasel, english, true),
            Command::WeaselAscii(false)
        );
    }

    #[test]
    fn wechat_can_keep_the_native_bit_while_closed() {
        let wechat = |mode, open| {
            let current = state(Provider::WeType, mode, open).unwrap();
            Ime::Chinese.toggle_mode(current).unwrap()
        };
        assert_eq!(wechat(Some(1), Some(false)), Mode::Native(1));
        assert_eq!(wechat(Some(1), Some(true)), Mode::English);
        assert_eq!(wechat(None, Some(false)), Mode::Native(1));
        assert_eq!(wechat(None, Some(true)), Mode::English);
        assert_eq!(wechat(Some(0x400), None), Mode::Native(1));
        assert!(state(Provider::WeType, None, None).is_none());
    }
}
