//! Windows input profiles. A TSF text service and its substitute keyboard are
//! one menu item, but two text services sharing that keyboard are distinct.
use super::{
    Layout,
    profile::{self, Provider},
};
use windows::{
    Win32::{
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        UI::{Input::KeyboardAndMouse::HKL as WinHkl, TextServices::*},
    },
    core::{GUID, Interface},
};
use windows_sys::Win32::{
    Globalization::LCIDToLocaleName,
    UI::{
        Input::{
            Ime::{ImmGetDescriptionW, ImmIsIME},
            KeyboardAndMouse::HKL,
        },
        WindowsAndMessaging::{SPI_GETTHREADLOCALINPUTSETTINGS, SystemParametersInfoW},
    },
};
use winreg::{RegKey, enums::HKEY_LOCAL_MACHINE};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Tip(GUID, GUID),
    Keyboard(usize),
    Legacy(usize),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImeProfile {
    pub id: String,
    pub name: String,
    pub lang: u16,
    pub kind: Kind,
    pub provider: Provider,
    pub system: bool,
}

impl ImeProfile {
    pub fn supports_mode(&self) -> bool {
        !matches!(self.kind, Kind::Keyboard(_)) && Layout(self.lang as usize).ime().is_some()
    }
    pub fn customizable(&self) -> bool {
        self.supports_mode() && self.provider.specialized()
    }
    pub fn group(&self) -> (u8, String, String) {
        let (order, tag, title) = match self.lang {
            0x0404 | 0x0c04 | 0x1404 => (1, "繁", "中文（繁体）"),
            n if n & 0x3ff == 4 => (0, "中", "中文（简体）"),
            n if n & 0x3ff == 0x11 => (2, "日", "日语"),
            n if n & 0x3ff == 0x12 => (3, "韩", "韩语"),
            n if n & 0x3ff == 9 => (4, "EN", "英语"),
            n => {
                let mut buf = [0; 85];
                let len =
                    unsafe { LCIDToLocaleName(n as u32, buf.as_mut_ptr(), buf.len() as i32, 0) };
                let tag = if len > 1 {
                    String::from_utf16_lossy(&buf[..len as usize - 1])
                        .split('-')
                        .next()
                        .unwrap_or("…")
                        .to_ascii_uppercase()
                } else {
                    "…".to_string()
                };
                return (5, tag.clone(), tag);
            }
        };
        (order, tag.to_owned(), title.to_owned())
    }

    fn activate_tip(&self) -> bool {
        let Kind::Tip(clsid, guid) = self.kind else {
            return false;
        };
        let Ok(manager) = manager() else { return false };
        // A successful HRESULT may just queue activation for a later language
        // change. The caller must verify both GUIDs after the request.
        unsafe {
            manager
                .ActivateProfile(
                    TF_PROFILETYPE_INPUTPROCESSOR,
                    self.lang,
                    &clsid,
                    &guid,
                    WinHkl::default(),
                    TF_IPPMF_FORSESSION | TF_IPPMF_DONTCARECURRENTINPUTLANGUAGE,
                )
                .is_ok()
        }
    }
}

pub(super) const AMBIGUOUS: &str = "无法确认前台窗口的输入法，请用 Windows 语言菜单手动切换。";

// GetActiveProfile cannot be addressed to a foreign thread. In per-window
// mode use the foreground HKL and only accept an unambiguous enabled profile.
// Keep the snapshot for one operation, never across presses or Settings changes.
pub(super) enum Scope {
    Session,
    PerWindow(Vec<ImeProfile>),
}

impl Scope {
    pub(super) fn current() -> Self {
        let mut local = 0i32;
        let known = unsafe {
            SystemParametersInfoW(
                SPI_GETTHREADLOCALINPUTSETTINGS,
                0,
                (&mut local as *mut i32).cast(),
                0,
            )
        };
        if known != 0 && local == 0 {
            Self::Session
        } else {
            Self::PerWindow(list_installed_imes().unwrap_or_default())
        }
    }

    // Resolve the actual HKL independently of the selected profile's language.
    // A different selected language is not evidence that this HKL is unique.
    fn window_profile(&self, layout: Layout) -> Result<Option<&ImeProfile>, &'static str> {
        let Self::PerWindow(list) = self else {
            return Ok(None);
        };
        let mut possible = list.iter().filter(|candidate| {
            candidate.lang == layout.lang()
                && match candidate.kind {
                    Kind::Tip(..) => true,
                    Kind::Legacy(h) | Kind::Keyboard(h) => h == layout.0,
                }
        });
        let one = possible.next().ok_or(AMBIGUOUS)?;
        if possible.next().is_some() {
            return Err(AMBIGUOUS);
        }
        Ok(Some(one))
    }

    pub(super) fn active(&self, p: &ImeProfile, layout: Layout) -> Result<bool, &'static str> {
        if let Some(current) = self.window_profile(layout)? {
            return Ok(current.lang == p.lang && current.kind == p.kind);
        }
        if p.lang != layout.lang() {
            return Ok(false);
        }
        Ok(match p.kind {
            Kind::Tip(clsid, guid) => active_tip(p.lang) == Some((clsid, guid)),
            Kind::Legacy(h) => h == layout.0,
            Kind::Keyboard(h) => h == layout.0 && active_tip(p.lang).is_none(),
        })
    }

    pub(super) fn request_layout(
        &self,
        to: Layout,
        post: impl FnOnce(usize) -> bool,
    ) -> Result<(), &'static str> {
        self.window_profile(to)?;
        post(to.0)
            .then_some(())
            .ok_or("无法发送键盘布局切换请求，请检查目标窗口权限")
    }

    // Never activate a session-wide profile when Windows isolates application windows.
    pub(super) fn request_session_tip(&self, p: &ImeProfile) -> bool {
        matches!(self, Self::Session) && p.activate_tip()
    }

    pub(super) fn bridge(
        &self,
        p: &ImeProfile,
        handles: &[Layout],
    ) -> Result<Option<usize>, &'static str> {
        let hkl = match p.kind {
            Kind::Tip(..) => {
                let mut matches = handles.iter().filter(|h| h.lang() == p.lang);
                let first = matches.next().map(|h| h.0);
                if matches!(self, Self::PerWindow(_))
                    && (first.is_none() || matches.next().is_some())
                {
                    return Err(AMBIGUOUS);
                }
                first
            }
            Kind::Keyboard(h) | Kind::Legacy(h) => {
                if !handles.contains(&Layout(h)) {
                    return Err(super::MISSING);
                }
                Some(h)
            }
        };
        if matches!(self, Self::PerWindow(_))
            && let Some(h) = hkl
            && !self.active(p, Layout(h))?
        {
            return Err(AMBIGUOUS);
        }
        Ok(hkl)
    }
}

fn manager() -> windows::core::Result<ITfInputProcessorProfileMgr> {
    unsafe { CoCreateInstance(&CLSID_TF_InputProcessorProfiles, None, CLSCTX_INPROC_SERVER) }
}

fn active_tip(lang: u16) -> Option<(GUID, GUID)> {
    let mut current = TF_INPUTPROCESSORPROFILE::default();
    unsafe {
        manager()
            .ok()?
            .GetActiveProfile(&GUID_TFCAT_TIP_KEYBOARD, &mut current)
            .ok()?;
    }
    (current.dwProfileType == TF_PROFILETYPE_INPUTPROCESSOR && current.langid == lang)
        .then_some((current.clsid, current.guidProfile))
}

fn is_keyboard_tip(p: &TF_INPUTPROCESSORPROFILE) -> bool {
    p.dwProfileType == TF_PROFILETYPE_INPUTPROCESSOR
        && p.dwFlags & TF_IPP_FLAG_ENABLED != 0
        && p.catid == GUID_TFCAT_TIP_KEYBOARD
        && p.langid != 0
}

fn tip(p: &TF_INPUTPROCESSORPROFILE, mut name: String) -> ImeProfile {
    let provider = profile::classify(p.clsid, &name);
    if name.trim().is_empty() {
        name = provider
            .label()
            .map(str::to_owned)
            .unwrap_or_else(|| format!("输入法 {:08X}", p.guidProfile.data1));
    }
    let system = provider == Provider::MicrosoftPinyin
        || name.contains("微软")
        || name.contains("微軟")
        || name.to_ascii_lowercase().contains("microsoft");
    ImeProfile {
        id: format!(
            "tip:{:04x}:{:032x}:{:032x}",
            p.langid,
            p.clsid.to_u128(),
            p.guidProfile.to_u128()
        ),
        lang: p.langid,
        kind: Kind::Tip(p.clsid, p.guidProfile),
        name,
        provider,
        system,
    }
}

fn keyboard_name(hkl: u32) -> (String, String) {
    let hi = hkl >> 16;
    let mut klid = if hi >= 0xe000 {
        format!("{hkl:08X}")
    } else {
        format!("{:08X}", if hi == 0 { hkl } else { hi })
    };
    let mut title = None;
    if let Ok(keys) = RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SYSTEM\CurrentControlSet\Control\Keyboard Layouts")
    {
        // For variant layouts (e.g. Dvorak), the device word encodes 'Layout Id'.
        if hi & 0xf000 == 0xf000 {
            let wanted = hi & 0xfff;
            for name in keys.enum_keys().flatten() {
                let Ok(key) = keys.open_subkey(&name) else {
                    continue;
                };
                if key
                    .get_value::<String, _>("Layout Id")
                    .ok()
                    .and_then(|s| u32::from_str_radix(&s, 16).ok())
                    == Some(wanted)
                {
                    klid = name;
                    break;
                }
            }
        }
        title = keys
            .open_subkey(&klid)
            .ok()
            .and_then(|k| k.get_value::<String, _>("Layout Text").ok());
    }
    let name = title.unwrap_or_else(|| format!("键盘 {klid}"));
    (klid.to_ascii_lowercase(), name)
}

fn add_keyboard(
    list: &mut Vec<ImeProfile>,
    handle: usize,
    from_tsf: bool,
    description: String,
    is_ime: bool,
) {
    if handle == 0
        || list
            .iter()
            .any(|p| matches!(p.kind,Kind::Keyboard(h)|Kind::Legacy(h) if h==handle))
    {
        return;
    }
    let lang = handle as u16;
    let legacy = handle as u32 & 0xf000_0000 == 0xe000_0000;
    let provider = profile::classify(GUID::zeroed(), &description);
    // A modern TIP can expose an IMM alias even with hklSubstitute == NULL.
    // Do not fabricate a second "Chinese keyboard" from that alias.
    if !from_tsf
        && is_ime
        && list.iter().any(|p| {
            p.lang == lang
                && matches!(p.kind, Kind::Tip(..))
                && ((!legacy && description.is_empty())
                    || (!description.is_empty() && p.name == description)
                    || (provider != Provider::Generic && p.provider == provider))
        })
    {
        return;
    }
    let (klid, layout_name) = keyboard_name(handle as u32);
    let described = !description.is_empty();
    let name = if !described { layout_name } else { description };
    // ImmIsIME can report TRUE even for a TSF keyboard such as 0409:00000409.
    // Only treat an explicit keyboard as legacy when it has a real IME handle.
    let kind = if legacy || (!from_tsf && is_ime && described) {
        Kind::Legacy(handle)
    } else {
        Kind::Keyboard(handle)
    };
    let provider = profile::classify(GUID::zeroed(), &name);
    let system = matches!(kind, Kind::Keyboard(_))
        || provider == Provider::MicrosoftPinyin
        || name.contains("微软")
        || name.contains("Microsoft");
    let id = if legacy {
        format!("hkl:{:08x}", handle as u32)
    } else {
        format!("kbd:{lang:04x}:{klid}")
    };
    if !list.iter().any(|p| p.id == id) {
        list.push(ImeProfile {
            id,
            name,
            lang,
            kind,
            provider,
            system,
        });
    }
}

// Called on the application's COM STA (or a temporary STA during refresh).
pub fn list_installed_imes() -> windows::core::Result<Vec<ImeProfile>> {
    let manager = manager()?;
    let descriptions: ITfInputProcessorProfiles = manager.cast()?;
    let profiles = unsafe { manager.EnumProfiles(0) }?;
    let mut list = Vec::new();
    let mut keys = Vec::new();
    let mut substituted = Vec::new();
    loop {
        let mut p = TF_INPUTPROCESSORPROFILE::default();
        let mut fetched = 0;
        unsafe {
            profiles.Next(std::slice::from_mut(&mut p), &mut fetched)?;
        }
        if fetched == 0 {
            break;
        }
        if is_keyboard_tip(&p) {
            let name = unsafe {
                descriptions.GetLanguageProfileDescription(&p.clsid, p.langid, &p.guidProfile)
            }
            .map(|s| s.to_string())
            .unwrap_or_default();
            let t = tip(&p, name);
            if !list.iter().any(|item: &ImeProfile| item.id == t.id) {
                list.push(t);
            }
            if !p.hklSubstitute.0.is_null() {
                substituted.push(p.hklSubstitute.0 as usize);
            }
        } else if p.dwProfileType == TF_PROFILETYPE_KEYBOARDLAYOUT
            && p.dwFlags & TF_IPP_FLAG_ENABLED != 0
        {
            if p.dwFlags & TF_IPP_FLAG_SUBSTITUTEDBYINPUTPROCESSOR != 0 {
                substituted.push(p.hkl.0 as usize);
            } else {
                keys.push(p.hkl.0 as usize);
            }
        }
    }
    let mut add = |h: usize, explicit| {
        if h == 0 || substituted.contains(&h) {
            return;
        }
        let mut text = [0; 256];
        let n =
            unsafe { ImmGetDescriptionW(h as HKL, text.as_mut_ptr(), text.len() as u32) } as usize;
        let description = String::from_utf16_lossy(text.get(..n).unwrap_or_default());
        add_keyboard(&mut list, h, explicit, description, unsafe {
            ImmIsIME(h as HKL) != 0
        });
    };
    for key in keys {
        add(key, true);
    }
    // The IMM list supplements TSF. Keep the enabled TSF profiles on query failure.
    if let Ok(layouts) = super::loaded_layouts() {
        for layout in layouts {
            add(layout.0, false);
        }
    }
    list.sort_by_cached_key(|p| {
        let (n, tag, _) = p.group();
        (n, tag, !p.system, p.name.to_lowercase(), p.id.clone())
    });
    Ok(list)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn per_window_uses_unambiguous_foreground_layouts_only() {
        let hkl = 0x0804_0804;
        let us = 0x0409_0409;
        let mut raw = TF_INPUTPROCESSORPROFILE {
            langid: 0x804,
            ..Default::default()
        };
        let a = tip(&raw, "微软拼音".into());
        raw.guidProfile = GUID::from_u128(3);
        let b = tip(&raw, "搜狗拼音".into());
        let keyboard = ImeProfile {
            lang: 0x409,
            kind: Kind::Keyboard(us),
            ..a.clone()
        };
        let scope = Scope::PerWindow(vec![a.clone(), keyboard.clone()]);
        assert_eq!(scope.active(&a, Layout(hkl)), Ok(true));
        assert_eq!(scope.active(&b, Layout(hkl)), Ok(false));
        assert_eq!(scope.active(&a, Layout(us)), Ok(false));
        assert_eq!(scope.active(&keyboard, Layout(us)), Ok(true));
        let handles = [Layout(us), Layout(hkl)];
        assert_eq!(scope.bridge(&a, &handles), Ok(Some(hkl)));
        assert_eq!(
            scope.bridge(&a, &[Layout(hkl), Layout(0xe1230804)]),
            Err(AMBIGUOUS)
        );
        let mixed = Scope::PerWindow(vec![a.clone(), b.clone(), keyboard.clone()]);
        assert_eq!(mixed.active(&keyboard, Layout(hkl)), Err(AMBIGUOUS));
        assert_eq!(mixed.active(&a, Layout(hkl)), Err(AMBIGUOUS));
        assert_eq!(mixed.active(&b, Layout(hkl)), Err(AMBIGUOUS));
        assert_eq!(mixed.bridge(&b, &handles), Err(AMBIGUOUS));
        assert_eq!(
            mixed.bridge(&keyboard, &[Layout(hkl)]),
            Err(super::super::MISSING)
        );
        assert!(!mixed.request_session_tip(&b));
    }

    #[test]
    fn a_cycle_cannot_post_to_a_shared_per_window_layout() {
        let cn = Layout(0x0804_0804);
        let us = Layout(0x0409_0409);
        let mut raw = TF_INPUTPROCESSORPROFILE {
            langid: cn.lang(),
            ..Default::default()
        };
        let a = tip(&raw, "微软拼音".into());
        raw.guidProfile = GUID::from_u128(3);
        let b = tip(&raw, "搜狗拼音".into());
        let english = ImeProfile {
            lang: us.lang(),
            kind: Kind::Keyboard(us.0),
            ..a.clone()
        };
        let shared = Scope::PerWindow(vec![english.clone(), a.clone(), b]);
        let mut posted = Vec::new();
        let mut send = |h| {
            posted.push(h);
            true
        };
        let result = shared.request_layout(cn, &mut send);
        assert_eq!(result, Err(AMBIGUOUS));
        let single = Scope::PerWindow(vec![english, a]);
        single.request_layout(cn, &mut send).unwrap();
        shared.request_layout(us, &mut send).unwrap();
        Scope::Session.request_layout(cn, &mut send).unwrap();
        assert_eq!(posted, [cn.0, us.0, cn.0]);
    }
    #[test]
    fn only_enabled_keyboard_services_are_eligible() {
        let mut p = TF_INPUTPROCESSORPROFILE {
            langid: 0x804,
            dwProfileType: TF_PROFILETYPE_INPUTPROCESSOR,
            dwFlags: TF_IPP_FLAG_ENABLED,
            ..Default::default()
        };
        assert!(!is_keyboard_tip(&p));
        p.catid = GUID_TFCAT_TIP_KEYBOARD;
        assert!(is_keyboard_tip(&p));
        p.dwFlags = 0;
        assert!(!is_keyboard_tip(&p));
    }
    #[test]
    fn tsf_us_keyboard_stays_a_keyboard_when_imm_reports_true() {
        let mut list = vec![];
        add_keyboard(&mut list, 0x0409_0409, true, String::new(), true);
        assert_eq!(list[0].kind, Kind::Keyboard(0x0409_0409));
        assert!(list[0].system);
        assert!(!list[0].supports_mode());
    }

    #[test]
    fn independent_tips_can_share_one_imm_handle() {
        let mut p = TF_INPUTPROCESSORPROFILE {
            langid: 0x804,
            ..Default::default()
        };
        let a = tip(&p, "微软拼音".into());
        p.guidProfile = GUID::from_u128(1);
        let b = tip(&p, "搜狗拼音".into());
        assert_ne!(a.id, b.id);
        let shared = [Layout(0x08040804)];
        for profile in [&a, &b] {
            assert_eq!(Scope::Session.bridge(profile, &[]), Ok(None));
            assert_eq!(
                Scope::Session.bridge(profile, &shared),
                Ok(Some(shared[0].0))
            );
        }
        let mut list = vec![a, b];
        add_keyboard(&mut list, 0x08040804, false, String::new(), true);
        assert_eq!(list.len(), 2);
    }
    #[test]
    #[ignore = "reads the Windows list without activating a profile"]
    fn installed_profiles() {
        let _apt = crate::startup::Apartment::init().unwrap();
        let list = list_installed_imes().unwrap();
        for entry in &list {
            println!("{} {} {:?}", entry.id, entry.name, entry.kind);
        }
        assert!(!list.is_empty());
    }
}
