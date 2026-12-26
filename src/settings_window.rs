//! Slint owns the settings surface. All persistence still goes through the application's
//! existing validation, startup reconciliation and keyboard hook configuration.
use crate::{
    data::{self, Method, Settings},
    registry, session, startup, ui, wide,
};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use slint::{
    CloseRequestResponse, ComponentHandle, Timer, TimerMode,
    winit_030::{
        WinitWindowAccessor,
        winit::{platform::windows::WindowExtWindows, window::Window},
    },
};
use std::{
    cell::{Cell, RefCell},
    io,
    ptr::{null, null_mut},
    time::Duration,
};
use windows_sys::Win32::{
    Foundation::HWND,
    Graphics::{Dwm::*, Gdi::*},
    UI::{Shell::ShellExecuteW, WindowsAndMessaging::*},
};
use winreg::types::FromRegValue;

slint::include_modules!();

thread_local! {
    // The sole strong reference while open. Event handlers only keep weak references.
    static ACTIVE: RefCell<Option<SettingsWindow>> = const { RefCell::new(None) };
    // A saved preference can still have a pending Windows operation. Keep it
    // independent of unsaved edits, including when the window is reopened.
    static RETRY: Cell<Option<crate::Retry>> = const { Cell::new(None) };
}

pub fn remember_result(result: &crate::Applied) {
    RETRY.set((!result.warnings.is_empty()).then_some(result.retry));
}

#[derive(Clone)]
struct Loaded {
    settings: Settings,
    blocked: bool,
}

const METHODS: [ToggleKey; 6] = [
    ToggleKey::Recommended,
    ToggleKey::LeftShift,
    ToggleKey::RightShift,
    ToggleKey::LeftCtrl,
    ToggleKey::RightCtrl,
    ToggleKey::CtrlSpace,
];

fn options(v: &Preferences) -> ImeSettings {
    ImeSettings {
        switching_method: if v.native_mode {
            Method::ImeNativeMode
        } else {
            Method::KeyboardLayouts
        },
        long_press_ms: v.duration.clamp(2, 20) as u32 * 100,
        block_ctrl_space: v.block_space,
        block_win_space: v.block_win_space,
        toggle_key: METHODS
            .get(v.key_method as usize)
            .copied()
            .unwrap_or_default(),
        secondary: (!v.secondary.is_empty()).then(|| v.secondary.to_string()),
        allow_unknown_composition: v.key_method != 0 && v.allow_unknown,
    }
}

impl Loaded {
    fn view(&self, p: &ImeSettings) -> Preferences {
        let s = &self.settings;
        Preferences {
            native_mode: p.switching_method == Method::ImeNativeMode,
            duration: (p.long_press_ms / 100) as i32,
            hotkeys: s.disable_system_hotkeys,
            block_space: p.block_ctrl_space,
            block_win_space: p.block_win_space,
            admin: s.run_as_administrator,
            startup: s.autostart == Some(true) && !self.blocked,
            key_method: METHODS.iter().position(|m| *m == p.toggle_key).unwrap_or(0) as i32,
            secondary: p.secondary.as_deref().unwrap_or_default().into(),
            allow_unknown: p.allow_unknown_composition,
        }
    }
}

use crate::{
    data::{ImeSettings, ToggleKey},
    ime::{
        self,
        catalog::{ImeProfile, list_installed_imes},
    },
};
use std::{collections::BTreeMap, rc::Rc};

fn validate_profile(p: &ImeProfile, config: &ImeSettings, list: &[ImeProfile]) -> io::Result<()> {
    let reason = match config.switching_method {
        Method::KeyboardLayouts => match &config.secondary {
            Some(id) if *id == p.id => "请选择不同的输入法 B。",
            Some(id) if !list.iter().any(|other| other.id == *id) => {
                "配对的输入法 B 已不可用，请重新选择或改用「循环全部」。"
            }
            _ => return Ok(()),
        },
        Method::ImeNativeMode if !p.supports_mode() => "此键盘不支持输入模式切换。",
        Method::ImeNativeMode
            if p.customizable()
                && config.toggle_key != ToggleKey::Recommended
                && !config.allow_unknown_composition =>
        {
            "请开启「允许在外部应用模拟按键」，或改用「推荐方式」。"
        }
        _ => return Ok(()),
    };
    Err(io::Error::other(format!("「{}」{reason}", p.name)))
}

struct Editor {
    base: Loaded,
    selected: Option<String>,
    profiles: Vec<ImeProfile>,
    // Only unsaved changes to non-visible profiles. The visible one lives in Slint.
    drafts: BTreeMap<String, ImeSettings>,
    first: Option<String>,
}

impl Editor {
    fn new(base: Loaded, profiles: Vec<ImeProfile>) -> Self {
        // A single profile may have appeared since startup. The on-disk baseline
        // must stay unbound until the selection has been saved and applied.
        let mut selected = base.settings.selected_ime.clone();
        let mut first = None;
        if selected.is_none()
            && base.settings.ime_profiles.is_empty()
            && let [only] = profiles.as_slice()
        {
            selected = Some(only.id.clone());
            if base.settings.legacy.is_some() {
                first = selected.clone();
            }
        }
        Self {
            base,
            profiles,
            selected,
            drafts: BTreeMap::new(),
            first,
        }
    }

    fn current(&self) -> Option<&ImeProfile> {
        self.profiles
            .iter()
            .find(|p| Some(&p.id) == self.selected.as_ref())
    }
    fn original(&self) -> ImeSettings {
        let Some(id) = &self.selected else {
            return self.base.settings.active();
        };
        if let Some(p) = self.base.settings.ime_profiles.get(id) {
            return p.clone();
        }
        let legacy = self
            .base
            .settings
            .legacy
            .clone()
            .filter(|_| self.first.as_ref() == Some(id));
        ImeSettings::initial(
            legacy,
            self.current().is_some_and(ImeProfile::supports_mode),
        )
    }
    fn switch(&mut self, id: &str, previous: &Preferences) -> Option<Preferences> {
        if !self.profiles.iter().any(|p| p.id == id) || self.selected.as_deref() == Some(id) {
            return None;
        }
        let unbound = self
            .selected
            .is_none()
            .then(|| self.base.view(&self.original()));
        if let Some(old) = self.selected.clone() {
            let change = options(previous);
            if change != self.original() {
                self.drafts.insert(old, change);
            }
        } else if self.base.settings.ime_profiles.is_empty() && self.base.settings.legacy.is_some()
        {
            self.first = Some(id.to_owned());
        }
        self.selected = Some(id.to_owned());
        let item = self.drafts.remove(id).unwrap_or_else(|| self.original());
        let mut next = self.base.view(&item);
        // Only carry over controls edited before the first choice. In particular
        // an untouched layout card must not override the default for a CJK IME.
        if let Some(before) = unbound {
            if previous.duration != before.duration {
                next.duration = previous.duration;
            }
            if previous.block_space != before.block_space {
                next.block_space = previous.block_space;
            }
            if previous.block_win_space != before.block_win_space {
                next.block_win_space = previous.block_win_space;
            }
            if previous.native_mode != before.native_mode {
                next.native_mode = previous.native_mode;
            }
        }
        next.hotkeys = previous.hotkeys;
        next.admin = previous.admin;
        next.startup = previous.startup;
        Some(next)
    }
    fn edited(&self, draft: &Preferences) -> io::Result<(Settings, bool)> {
        let mut s = self.base.settings.clone();
        s.disable_system_hotkeys = draft.hotkeys;
        s.run_as_administrator = draft.admin;
        let explicit = draft.startup != (s.autostart == Some(true) && !self.base.blocked);
        if explicit {
            s.autostart = Some(draft.startup);
        }
        let config = options(draft);
        // Do not bind a profile or consume legacy preferences for a global-only
        // change, even if the previous input method is no longer installed.
        if (explicit || s != self.base.settings)
            && self.selected == s.selected_ime
            && self.drafts.is_empty()
            && config == self.original()
        {
            return Ok((s, explicit));
        }
        let p = self
            .current()
            .ok_or_else(|| io::Error::other("请先选择可用的输入法配置"))?;
        validate_profile(p, &config, &self.profiles)?;
        for item in &self.profiles {
            if let Some(opts) = self.drafts.get(&item.id) {
                validate_profile(item, opts, &self.profiles)?;
            }
        }
        // Preserve a migrated profile even if the first save is made from another one.
        if let Some(owner) = &self.first {
            let native = self
                .profiles
                .iter()
                .find(|p| p.id == *owner)
                .is_some_and(ImeProfile::supports_mode);
            s.select(owner, native);
        }
        s.ime_profiles.extend(self.drafts.clone());
        s.ime_profiles.insert(p.id.clone(), config);
        s.selected_ime = Some(p.id.clone());
        s.legacy = None;
        Ok((s, explicit))
    }
    fn display(&self, v: &SettingsWindow, draft: Option<Preferences>) {
        let original = self.base.view(&self.original());
        let draft = draft.unwrap_or_else(|| original.clone());
        let primary = self.current();
        let selected = self
            .profiles
            .iter()
            .position(|p| Some(&p.id) == self.selected.as_ref());
        v.set_profile_index(selected.map_or(-1, |i| i as i32));
        v.set_profile_missing(self.selected.is_some() && primary.is_none());
        v.set_customizable(primary.is_some_and(ImeProfile::customizable));
        v.set_can_toggle(primary.is_some_and(ImeProfile::supports_mode));
        v.set_profiles(slint::ModelRc::new(slint::VecModel::from(choices(
            &self.profiles,
            None,
        ))));
        let pairs = choices(&self.profiles, self.selected.as_deref().or(Some("")));
        v.set_partner_index(
            pairs
                .iter()
                .position(|x| x.id == draft.secondary)
                .map_or(-1, |i| i as i32),
        );
        v.set_partners(slint::ModelRc::new(slint::VecModel::from(pairs)));
        let methods = [
            "推荐方式",
            "左 Shift",
            "右 Shift",
            "左 Ctrl",
            "右 Ctrl",
            "Ctrl + Space",
        ]
        .iter()
        .enumerate()
        .map(|(i, name)| ImeChoice {
            id: i.to_string().into(),
            title: (*name).into(),
            offset: i as i32 * 38,
            ..Default::default()
        })
        .collect::<Vec<_>>();
        v.set_methods(slint::ModelRc::new(slint::VecModel::from(methods)));
        v.set_other_dirty(
            self.selected != self.base.settings.selected_ime || !self.drafts.is_empty(),
        );
        v.invoke_load_values(original);
        v.invoke_edit_values(draft);
    }
}

fn choices(profiles: &[ImeProfile], exclude: Option<&str>) -> Vec<ImeChoice> {
    let mut rows = vec![];
    let mut y = 0;
    if exclude.is_some() {
        rows.push(ImeChoice {
            title: "循环全部（默认）".into(),
            ..Default::default()
        });
        y += 38;
    }
    let mut previous = String::new();
    for p in profiles.iter().filter(|p| Some(p.id.as_str()) != exclude) {
        let (_, tag, group) = p.group();
        let heading = if group != previous {
            previous = group.clone();
            y += 27;
            group
        } else {
            String::new()
        };
        rows.push(ImeChoice {
            id: p.id.as_str().into(),
            title: p.name.as_str().into(),
            tag: tag.into(),
            group: heading.into(),
            origin: if p.system { "系统" } else { "第三方" }.into(),
            offset: y,
            missing: false,
        });
        y += 38;
    }
    rows
}

fn load() -> io::Result<Loaded> {
    let mut settings = Settings::read()?;
    if settings.autostart.is_none() {
        settings.autostart = Some(startup::Startup::connect()?.registered()?);
    }
    let blocked = settings.autostart == Some(true) && startup::disabled()?;
    Ok(Loaded { settings, blocked })
}

fn is_admin() -> bool {
    session::admin()
}

fn open_log_folder() -> io::Result<()> {
    let dir = data::log_dir()?;
    let path = wide(&dir.to_string_lossy());
    let result = unsafe {
        ShellExecuteW(
            null_mut(),
            windows_sys::core::w!("open"),
            path.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        )
    };
    if result as usize <= 32 {
        return Err(io::Error::other("无法打开日志文件夹"));
    }
    Ok(())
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

fn hwnd(window: &Window) -> Option<HWND> {
    match window.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(win) => Some(win.hwnd.get() as HWND),
        _ => None,
    }
}

fn appearance(view: &SettingsWindow, dark: bool) {
    let theme = view.global::<Theme>();
    theme.set_dark(dark);
    view.window().with_winit_window(|win| {
        let Some(h) = hwnd(win) else { return };
        win.set_undecorated_shadow(true);
        let material = window_vibrancy::apply_mica(win, Some(dark));
        theme.set_mica(material.is_ok());
        unsafe {
            let corner = DWMWCP_ROUND;
            if DwmSetWindowAttribute(
                h,
                DWMWA_WINDOW_CORNER_PREFERENCE as u32,
                (&corner as *const i32).cast(),
                size_of::<i32>() as u32,
            ) < 0
            {
                // Win10 has no DWM corner preference. Windows owns a successful region.
                let size = win.inner_size();
                let diameter = (18. * win.scale_factor()).round() as i32;
                let region = CreateRoundRectRgn(
                    0,
                    0,
                    size.width as i32 + 1,
                    size.height as i32 + 1,
                    diameter,
                    diameter,
                );
                if !region.is_null() && SetWindowRgn(h, region, 1) == 0 {
                    DeleteObject(region);
                }
            }
            SendMessageW(
                h,
                WM_SETICON,
                ICON_SMALL as usize,
                ui::small_icon() as isize,
            );
            SendMessageW(h, WM_SETICON, ICON_BIG as usize, ui::large_icon() as isize);
        }
    });
}

fn current() -> Option<SettingsWindow> {
    ACTIVE.with_borrow(|v| v.as_ref().map(ComponentHandle::clone_strong))
}

pub fn theme_changed() {
    if let Some(view) = current() {
        appearance(&view, system_dark());
    }
}

pub fn hide() {
    let view = ACTIVE.take();
    if let Some(view) = view {
        let _ = view.hide();
    }
}

fn activate(view: &SettingsWindow) {
    view.window().set_minimized(false);
    view.window().with_winit_window(|win| {
        win.focus_window();
        if let Some(h) = hwnd(win) {
            unsafe {
                if IsIconic(h) != 0 {
                    ShowWindow(h, SW_RESTORE);
                }
                SetForegroundWindow(h);
            }
        }
    });
}

pub fn request_exit() {
    if let Some(view) = current() {
        activate(&view);
        view.invoke_request_close(true);
    } else {
        ui::quit(false);
    }
}

fn merge_external_autostart(
    settings: &mut Settings,
    base: &Settings,
    mut latest: Settings,
    explicit: bool,
) -> io::Result<()> {
    // CLI install/uninstall owns only autostart. Other external changes cannot
    // be merged safely without resolving conflicts between individual drafts.
    let autostart = latest.autostart;
    latest.autostart = base.autostart;
    if latest != *base {
        return Err(io::Error::other(
            "配置文件已在其他地方修改。请重新打开设置后再编辑，原文件未被覆盖。",
        ));
    }
    if !explicit {
        settings.autostart = autostart;
    }
    Ok(())
}

fn save(
    view: &SettingsWindow,
    editor: &RefCell<Editor>,
    timer: &Timer,
    apply: impl FnOnce(&mut Settings, bool, bool) -> io::Result<crate::Applied>,
) -> io::Result<crate::Applied> {
    let old = editor.borrow().base.clone();
    let (mut settings, explicit) = if view.get_retry() && !view.get_dirty() {
        (old.settings.clone(), false)
    } else {
        editor.borrow().edited(&view.get_draft())?
    };
    if !view.get_retry() && !explicit && settings == old.settings {
        return Ok(crate::Applied::default());
    }
    let restore = !settings.disable_system_hotkeys
        && (old.settings.disable_system_hotkeys || RETRY.get().is_some_and(|r| r.restore_hotkeys));
    let outcome = apply(&mut settings, explicit, restore)?;
    let blocked = if explicit || view.get_retry() || settings.autostart != old.settings.autostart {
        settings.autostart == Some(true) && startup::disabled().unwrap_or(old.blocked)
    } else {
        old.blocked
    };
    let admin = settings.run_as_administrator;
    {
        let mut e = editor.borrow_mut();
        e.base = Loaded { settings, blocked };
        e.drafts.clear();
        e.first = None;
    }
    view.set_blocked(blocked);
    editor.borrow().display(view, None);
    remember_result(&outcome);
    view.set_retry(RETRY.get().is_some());
    if outcome.elevate || view.get_retry() {
        view.set_saved(false);
        return Ok(outcome);
    }
    if view.get_elevated() && old.settings.run_as_administrator && !admin {
        ui::notify("下次启动将使用普通模式。");
    }
    view.set_saved(true);
    let weak = view.as_weak();
    timer.start(TimerMode::SingleShot, Duration::from_secs(2), move || {
        if let Some(view) = weak.upgrade() {
            view.set_saved(false);
        }
    });
    Ok(outcome)
}

fn create(
    loaded: Loaded,
    profiles: Vec<ImeProfile>,
    elevated: bool,
    dark: bool,
) -> io::Result<SettingsWindow> {
    let view = SettingsWindow::new().map_err(|e| io::Error::other(e.to_string()))?;
    view.global::<Theme>().set_dark(dark);
    view.global::<Theme>().set_keyboard(false);
    view.set_version(env!("CARGO_PKG_VERSION").into());
    view.set_elevated(elevated);
    view.set_retry(RETRY.get().is_some());
    view.set_blocked(loaded.blocked);
    let base = Rc::new(RefCell::new(Editor::new(loaded, profiles)));
    base.borrow().display(&view, None);
    bind_profiles(&view, base.clone());

    // A Slint window can exist before winit creates the HWND. Wait for the
    // first frame and reapply the Win10 region on a monitor/DPI transition.
    let weak = view.as_weak();
    let mut scale = 0.;
    view.window().on_winit_window_event(move |window, event| {
        use slint::winit_030::{EventResult, winit::event::WindowEvent};
        if matches!(event, WindowEvent::RedrawRequested)
            && scale != window.scale_factor()
            && let Some(v) = weak.upgrade()
        {
            scale = window.scale_factor();
            appearance(&v, v.global::<Theme>().get_dark());
        }
        EventResult::Propagate
    });

    let weak = view.as_weak();
    view.on_minimize(move || {
        if let Some(v) = weak.upgrade() {
            v.window().set_minimized(true);
        }
    });
    let weak = view.as_weak();
    view.on_drag(move || {
        if let Some(v) = weak.upgrade() {
            v.window().with_winit_window(|win| {
                let _ = win.drag_window();
            });
        }
    });
    let weak = view.as_weak();
    view.on_open_logs(move || {
        if let Some(v) = weak.upgrade() {
            match open_log_folder() {
                Ok(()) => v.set_failure("".into()),
                Err(err) => v.set_failure(format!("打开日志失败，{err}").into()),
            }
        }
    });
    let weak = view.as_weak();
    let feedback = Timer::default();
    view.on_commit(move || {
        if let Some(v) = weak.upgrade() {
            v.set_busy(true);
            let globals = base.borrow().base.settings.clone();
            let result = save(&v, &base, &feedback, |s, explicit, restore| {
                let _guard = session::Instance::settings_write()?;
                merge_external_autostart(s, &globals, load()?.settings, explicit)?;
                if !v.get_retry()
                    && !explicit
                    && globals.disable_system_hotkeys == s.disable_system_hotkeys
                    && globals.run_as_administrator == s.run_as_administrator
                    && (!s.run_as_administrator || v.get_elevated())
                {
                    s.save()?;
                    crate::hook::configure_with(s, &base.borrow().profiles);
                    Ok(crate::Applied::default())
                } else {
                    let retry_approval = RETRY
                        .get()
                        .is_some_and(|r| r.approval_required(s.autostart));
                    crate::save_settings(s.clone(), explicit || retry_approval, restore)
                }
            });
            match result {
                Ok(outcome) => {
                    if !outcome.warnings.is_empty() {
                        ui::warning(
                            "已保存，部分设置尚未生效。\n".to_owned()
                                + &outcome.warnings.join("\n"),
                        );
                    }
                    if outcome.elevate {
                        ui::quit(true);
                    }
                }
                Err(e) => v.set_failure(format!("保存失败，{e}").into()),
            }
            v.set_busy(false);
        }
    });
    view.on_dismiss(|exit| {
        hide();
        if exit {
            ui::quit(false);
        }
    });
    let weak = view.as_weak();
    view.window().on_close_requested(move || {
        if let Some(v) = weak.upgrade() {
            v.invoke_request_close(false);
        }
        CloseRequestResponse::KeepWindowShown
    });
    Ok(view)
}

fn bind_profiles(view: &SettingsWindow, editor: Rc<RefCell<Editor>>) {
    let weak = view.as_weak();
    let ctx = editor.clone();
    view.on_select_profile(move |id| {
        if let Some(v) = weak.upgrade() {
            let next = ctx.borrow_mut().switch(&id, &v.get_draft());
            if let Some(next) = next {
                ctx.borrow().display(&v, Some(next));
            }
        }
    });
    let weak = view.as_weak();
    let ctx = editor.clone();
    view.on_refresh_profiles(move || {
        let Some(v) = weak.upgrade() else { return };
        if v.get_refreshing() {
            return;
        }
        v.set_refreshing(true);
        let weak = v.as_weak();
        let editor = ctx.clone();
        Timer::single_shot(Duration::from_millis(380), move || {
            let Some(v) = weak.upgrade() else { return };
            v.set_refreshing(false);
            match list_installed_imes() {
                Ok(items) => {
                    let form = v.get_draft();
                    editor.borrow_mut().profiles = items;
                    editor.borrow().display(&v, Some(form));
                    let ed = editor.borrow();
                    crate::hook::configure_with(&ed.base.settings, &ed.profiles);
                }
                Err(e) => v.set_failure(format!("未能刷新输入法列表，{e}").into()),
            }
        });
    });
    let weak = view.as_weak();
    view.on_add_language(move || {
        let result = unsafe {
            ShellExecuteW(
                null_mut(),
                windows_sys::core::w!("open"),
                windows_sys::core::w!("ms-settings:regionlanguage"),
                null(),
                null(),
                SW_SHOWNORMAL,
            )
        };
        if (result as usize) <= 32
            && let Some(v) = weak.upgrade()
        {
            v.set_failure("无法打开 Windows 语言设置".into());
        }
    });
    let weak = view.as_weak();
    view.on_test_switch(move || {
        let Some(v) = weak.upgrade() else { return };
        if v.get_testing()
            || v.get_key_blocked()
            || !v.get_customizable()
            || !v.get_draft().native_mode
        {
            return;
        }
        let Some(profile) = editor.borrow().current().cloned() else {
            return;
        };
        let binding = ime::Binding::for_test(profile, options(&v.get_draft()));
        v.set_testing(true);
        v.set_test_status("".into());
        v.window().set_minimized(true);
        let weak = v.as_weak();
        Timer::single_shot(Duration::from_millis(1500), move || {
            let Some(v) = weak.upgrade() else { return };
            if !v.window().is_minimized() {
                v.set_testing(false);
                v.set_test_ok(false);
                v.set_test_status("已取消测试".into());
                return;
            }
            let weak = v.as_weak();
            let spawn = std::thread::Builder::new()
                .name("IME test".into())
                .spawn(move || {
                    let _apt = startup::Apartment::init().ok();
                    let result = ime::Request::test(binding);
                    let _ = weak.upgrade_in_event_loop(move |v| {
                        v.set_testing(false);
                        v.set_test_ok(result.is_ok());
                        v.set_test_status(
                            match result {
                                Ok(s) => format!("✓ {s}"),
                                Err(s) => s.to_owned(),
                            }
                            .into(),
                        );
                        activate(&v);
                    });
                });
            if spawn.is_err() {
                v.set_testing(false);
                v.set_failure("无法启动测试。".into());
                activate(&v);
            }
        });
    });
}

pub fn tray_profiles() -> (Vec<ImeProfile>, Option<String>) {
    let list = list_installed_imes().unwrap_or_default();
    let selected = Settings::read().ok().and_then(|s| s.selected_ime);
    (list, selected)
}

fn tray_selection<'a>(
    mut s: Settings,
    id: &str,
    list: &'a [ImeProfile],
) -> io::Result<(Settings, &'a str)> {
    let selected = list
        .iter()
        .find(|p| p.id == id)
        .ok_or_else(|| io::Error::other("所选输入法已不可用。"))?;
    s.select(id, selected.supports_mode());
    validate_profile(selected, &s.active(), list)?;
    Ok((s, &selected.name))
}

pub fn select_from_tray(id: &str) -> io::Result<()> {
    let window = current();
    if let Some(v) = &window
        && (v.get_dirty() || v.get_busy() || v.get_testing())
    {
        activate(v);
        v.set_failure("请先保存或取消当前修改，再从托盘切换配置。".into());
        return Ok(());
    }
    let list = list_installed_imes().map_err(io::Error::other)?;
    let guard = session::Instance::settings_write()?;
    let (s, name) = tray_selection(Settings::read()?, id, &list)?;
    // Selecting an existing profile must not reconcile global hotkeys, UAC or startup.
    s.save()?;
    drop(guard);
    crate::hook::configure_with(&s, &list);
    if window.is_some() {
        hide();
        open()?;
    }
    ui::notify(&format!("已选用「{name}」的配置"));
    Ok(())
}

pub fn open() -> io::Result<()> {
    if let Some(view) = current() {
        activate(&view);
        return Ok(());
    }
    let dark = system_dark();
    let list = list_installed_imes();
    let error = list
        .as_ref()
        .err()
        .map(|e| format!("无法读取输入法列表，仍可修改全局设置。{e}"));
    let view = create(load()?, list.unwrap_or_default(), is_admin(), dark)?;
    if let Some(error) = error {
        view.set_failure(error.into());
    }
    view.show().map_err(|e| io::Error::other(e.to_string()))?;
    activate(&view);
    ACTIVE.set(Some(view));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    fn sample() -> Vec<ImeProfile> {
        vec![
            ImeProfile {
                id: "tip:pinyin".into(),
                name: "微软拼音".into(),
                lang: 0x0804,
                kind: ime::catalog::Kind::Tip(Default::default(), Default::default()),
                provider: ime::Provider::MicrosoftPinyin,
                system: true,
            },
            ImeProfile {
                id: "tip:sogou".into(),
                name: "搜狗拼音输入法".into(),
                lang: 0x0804,
                kind: ime::catalog::Kind::Tip(Default::default(), Default::default()),
                provider: ime::Provider::Sogou,
                system: false,
            },
        ]
    }
    use slint::LogicalPosition;
    use slint::platform::{Key, PointerEventButton, WindowEvent};

    #[test]
    fn tray_rejects_a_missing_partner_before_a_profile_can_be_committed() {
        let list = sample();
        let mut s = Settings::default();
        s.select("tip:pinyin", false);
        s.ime_profiles.get_mut("tip:pinyin").unwrap().secondary = Some("tip:sogou".into());
        s.select("tip:sogou", true);
        assert!(tray_selection(s.clone(), "tip:pinyin", &list[..1]).is_err());
        let (valid, _) = tray_selection(s.clone(), "tip:pinyin", &list).unwrap();
        assert_eq!(valid.selected_ime.as_deref(), Some("tip:pinyin"));
        s.ime_profiles
            .get_mut("tip:pinyin")
            .unwrap()
            .switching_method = Method::ImeNativeMode;
        assert!(tray_selection(s, "tip:pinyin", &list[..1]).is_ok());
    }

    #[test]
    fn switching_drafts_cannot_bypass_pair_validation() {
        let mut profiles = sample();
        let mut other = profiles[0].clone();
        other.id = "tip:removed".into();
        profiles.push(other);
        let mut settings = Settings::default();
        settings.select("tip:pinyin", false);
        let mut editor = Editor::new(
            Loaded {
                settings,
                blocked: false,
            },
            profiles,
        );
        let mut draft = editor.base.view(&editor.original());
        draft.secondary = "tip:removed".into();
        let other = editor.switch("tip:sogou", &draft).unwrap();
        editor.profiles.pop();
        assert!(
            editor
                .edited(&other)
                .unwrap_err()
                .to_string()
                .contains("微软拼音")
        );
    }

    #[test]
    fn first_profile_keeps_unbound_edits_and_its_own_default_mode() {
        let loaded = Loaded {
            settings: Settings::default(),
            blocked: false,
        };
        let mut e = Editor::new(loaded, sample());
        let mut draft = e.base.view(&e.original());
        draft.duration = 6;
        draft.block_space = false;
        draft.block_win_space = false;
        draft.hotkeys = false;
        let a = e.switch("tip:pinyin", &draft).unwrap();
        assert_eq!(a.duration, 6);
        assert!(a.native_mode && !a.block_space && !a.block_win_space && !a.hotkeys);
        let b = e.switch("tip:sogou", &a).unwrap();
        let (saved, _) = e.edited(&b).unwrap();
        assert_eq!(saved.ime_profiles["tip:pinyin"].long_press_ms, 600);
        assert_eq!(saved.active().long_press_ms, 1000);
        assert!(b.block_space && b.block_win_space && !b.hotkeys);
    }

    #[test]
    fn single_remaining_profile_is_a_real_change_until_saved() {
        let settings = Settings {
            legacy: Some(ImeSettings {
                long_press_ms: 800,
                ..Default::default()
            }),
            ..Settings::default()
        };
        let e = Editor::new(
            Loaded {
                settings: settings.clone(),
                blocked: false,
            },
            sample()[..1].to_vec(),
        );
        assert_eq!(e.base.settings, settings);
        assert_eq!(e.selected.as_deref(), Some("tip:pinyin"));
        let (saved, _) = e.edited(&e.base.view(&e.original())).unwrap();
        assert_ne!(saved, e.base.settings);
        assert_eq!(saved.active().long_press_ms, 800);
        assert_eq!(saved.active().switching_method, Method::KeyboardLayouts);
    }

    #[test]
    fn global_changes_work_without_a_usable_profile_but_do_not_discard_local_edits() {
        let legacy = Settings {
            legacy: Some(ImeSettings {
                long_press_ms: 800,
                ..Default::default()
            }),
            autostart: Some(true),
            ..Default::default()
        };
        let mut missing = legacy.clone();
        missing.select("tip:removed", true);
        for settings in [legacy.clone(), missing] {
            for list in [sample(), Vec::new()] {
                let e = Editor::new(
                    Loaded {
                        settings: settings.clone(),
                        blocked: false,
                    },
                    list,
                );
                let mut draft = e.base.view(&e.original());
                draft.hotkeys = false;
                draft.startup = false;
                let (saved, explicit) = e.edited(&draft).unwrap();
                assert!(explicit);
                assert_eq!(
                    saved,
                    Settings {
                        disable_system_hotkeys: false,
                        autostart: Some(false),
                        ..settings.clone()
                    }
                );
                draft.duration = 12;
                assert!(e.edited(&draft).is_err());
            }
        }
    }

    #[test]
    fn duration_edit_does_not_undo_a_cli_install_or_uninstall() {
        for enabled in [false, true] {
            let mut settings = Settings {
                autostart: Some(enabled),
                ..Default::default()
            };
            settings.select("tip:pinyin", true);
            let e = Editor::new(
                Loaded {
                    settings: settings.clone(),
                    blocked: false,
                },
                sample(),
            );
            let mut draft = e.base.view(&e.original());
            draft.duration = 6;
            let (mut edited, explicit) = e.edited(&draft).unwrap();
            let latest = Settings {
                autostart: Some(!enabled),
                ..settings.clone()
            };
            merge_external_autostart(&mut edited, &settings, latest, explicit).unwrap();
            assert_eq!(edited.autostart, Some(!enabled));
            assert_eq!(edited.active().long_press_ms, 600);
            let mut conflict = settings.clone();
            conflict.select("tip:sogou", true);
            assert!(merge_external_autostart(&mut edited, &settings, conflict, explicit).is_err());
        }
    }

    #[test]
    fn settings_preserve_disabled_startup_and_every_duration() {
        for blocked in [false, true] {
            for startup in [None, Some(false), Some(true)] {
                for long_press_ms in (200..=2000).step_by(100) {
                    let mut settings = Settings {
                        legacy: Some(ImeSettings {
                            long_press_ms,
                            ..Default::default()
                        }),
                        autostart: startup,
                        ..Default::default()
                    };
                    settings.select("tip:pinyin", false);
                    let loaded = Loaded {
                        settings: settings.clone(),
                        blocked,
                    };
                    let mut edit = loaded.view(&settings.active());
                    let editor = Editor::new(loaded, sample());
                    assert_eq!(edit.startup, startup == Some(true) && !blocked);
                    assert_eq!(editor.edited(&edit).unwrap(), (settings, false));
                    edit.native_mode = true;
                    assert_eq!(editor.edited(&edit).unwrap().0.autostart, startup);
                    edit.startup = !edit.startup;
                    let expected = Some(edit.startup);
                    let (s, explicit) = editor.edited(&edit).unwrap();
                    assert!(explicit);
                    assert_eq!(s.autostart, expected);
                    assert_eq!(s.active().switching_method, Method::ImeNativeMode);
                }
            }
        }
    }

    #[test]
    fn drafts_switch_without_leaking_profile_or_global_values() {
        let mut s = Settings::default();
        s.select("tip:pinyin", true);
        let mut e = Editor::new(
            Loaded {
                settings: s.clone(),
                blocked: false,
            },
            sample(),
        );
        let mut a = e.base.view(&s.active());
        a.duration = 8;
        a.hotkeys = false;
        a.block_space = false;
        let mut b = e.switch("tip:sogou", &a).unwrap();
        assert!(b.block_space && b.native_mode && !b.hotkeys);
        assert_eq!(b.duration, 10);
        b.key_method = 2;
        assert!(
            e.edited(&b)
                .unwrap_err()
                .to_string()
                .contains("允许在外部应用模拟按键")
        );
        b.allow_unknown = true;
        b.block_win_space = false;
        b.duration = 15;
        let a2 = e.switch("tip:pinyin", &b).unwrap();
        assert_eq!(a, a2);
        let (saved, explicit) = e.edited(&a2).unwrap();
        assert!(!explicit && !saved.disable_system_hotkeys);
        assert_eq!(saved.active().long_press_ms, 800);
        assert!(saved.active().block_win_space);
        let other = &saved.ime_profiles["tip:sogou"];
        assert_eq!(other.toggle_key, ToggleKey::RightShift);
        assert!(other.allow_unknown_composition);
        assert!(!saved.active().allow_unknown_composition);
        assert_eq!(other.long_press_ms, 1500);
        assert!(!other.block_win_space);
        assert_eq!(s.active().long_press_ms, 1000);
    }

    #[test]
    fn removed_profile_is_never_silently_replaced_and_comes_back() {
        let mut settings = Settings::default();
        settings.select("tip:sogou", true);
        settings
            .ime_profiles
            .get_mut("tip:sogou")
            .unwrap()
            .long_press_ms = 1600;
        let mut list = sample();
        let old = list.pop().unwrap();
        let mut e = Editor::new(
            Loaded {
                settings,
                blocked: false,
            },
            list,
        );
        assert!(e.current().is_none());
        let before = e.base.view(&e.original());
        assert!(e.edited(&before).is_err());
        e.profiles.push(old);
        assert_eq!(e.current().unwrap().id, "tip:sogou");
        assert_eq!(e.original().long_press_ms, 1600);
    }

    #[test]
    #[ignore = "Slint event loop, isolated settings and simulated system results"]
    fn retry_after_system_warning() {
        let settings = Settings {
            autostart: Some(false),
            ..Default::default()
        };
        let editor = Rc::new(RefCell::new(Editor::new(
            Loaded {
                settings,
                blocked: false,
            },
            sample(),
        )));
        let v = SettingsWindow::new().unwrap();
        editor.borrow().display(&v, None);
        let mut draft = v.get_draft();
        draft.hotkeys = false;
        v.invoke_edit_values(draft);
        let attempts = Rc::new(RefCell::new(Vec::new()));
        let seen = attempts.clone();
        let timer = Timer::default();
        let weak = v.as_weak();
        v.on_commit(move || {
            let v = weak.upgrade().unwrap();
            save(&v, &editor, &timer, |s, explicit, restore| {
                assert!(!explicit && !s.disable_system_hotkeys);
                let mut seen = seen.borrow_mut();
                seen.push(restore);
                Ok(match seen.len() {
                    1 => crate::Applied {
                        retry: crate::Retry {
                            restore_hotkeys: true,
                            ..Default::default()
                        },
                        warnings: vec!["missing backup".into()],
                        ..Default::default()
                    },
                    2 => crate::Applied {
                        warnings: vec!["scheduler offline".into()],
                        ..Default::default()
                    },
                    _ => crate::Applied::default(),
                })
            })
            .unwrap();
        });
        v.show().unwrap();
        pump();
        click(&v, 494., 705.);
        assert!(!v.get_dirty());
        assert!(!v.get_saved() && v.get_retry());
        ctrl_s(&v);
        assert_eq!(*attempts.borrow(), [true, true]);
        assert!(!v.get_saved());
        click(&v, 494., 705.);
        assert!(v.get_saved() && !v.get_retry());
        ctrl_s(&v);
        assert_eq!(*attempts.borrow(), [true, true, false]);
        v.hide().unwrap();
    }

    #[test]
    #[ignore = "isolated profile picker and sample data; no system state changes"]
    fn profile_picker_interaction() {
        let mut profiles = sample();
        for (name, lang, system) in [
            ("微信输入法", 0x0804, false),
            ("小狼毫 Rime", 0x0804, false),
            ("Microsoft IME", 0x0411, true),
            ("微软韩语", 0x0412, true),
            ("美式键盘", 0x0409, true),
        ] {
            let mut p = profiles[0].clone();
            p.lang = lang;
            p.name = name.to_owned();
            p.id = format!("test-{lang}-{name}");
            p.system = system;
            if lang == 0x409 {
                p.kind = ime::catalog::Kind::Keyboard(0x04090409);
            }
            profiles.push(p);
        }
        let mut settings = Settings::default();
        settings.select("tip:pinyin", true);
        let base = Loaded {
            settings,
            blocked: false,
        };
        let single = create(base.clone(), vec![profiles[0].clone()], true, false).unwrap();
        single.show().unwrap();
        pump();
        snapshot(&single, "single");
        assert!(single.get_draft().native_mode);
        assert_eq!(single.get_profile_index(), 0);
        single.hide().unwrap();
        let v = create(base, profiles, true, false).unwrap();
        v.on_dismiss(|_| {});
        v.on_commit(|| panic!("unexpected real save"));
        v.show().unwrap();
        pump();
        assert!(!v.get_dirty());
        click(&v, 464., 88.);
        pump();
        snapshot(&v, "picker");
        press(&v, Key::DownArrow);
        press(&v, Key::Return);
        pump();
        snapshot(&v, "sogou");
        assert_eq!(v.get_profile_index(), 1);
        assert!(v.get_dirty() && v.get_customizable());
        click(&v, 376., 372.);
        pump();
        press(&v, Key::DownArrow);
        press(&v, Key::Return);
        pump();
        snapshot(&v, "manual-key");
        assert_eq!(v.get_draft().key_method, 1);
        assert!(v.get_key_blocked());
        v.invoke_test_switch();
        assert!(!v.get_testing());
        click(&v, 493., 458.);
        assert!(!v.get_key_blocked());
        click(&v, 376., 372.);
        pump();
        press(&v, Key::DownArrow);
        press(&v, Key::Return);
        pump();
        assert_eq!(v.get_draft().key_method, 2);
        assert!(v.get_draft().allow_unknown);
        snapshot(&v, "manual-ready");
        v.invoke_select_profile("tip:pinyin".into());
        pump();
        assert_eq!(v.get_draft().key_method, 0);
        assert!(v.get_dirty());
        v.invoke_select_profile("tip:sogou".into());
        pump();
        assert_eq!(v.get_draft().key_method, 2);
        assert!(v.get_draft().allow_unknown);
        click(&v, 100., 228.);
        pump();
        click(&v, 170., 291.);
        pump();
        snapshot(&v, "pair-options");
        press(&v, Key::DownArrow);
        press(&v, Key::Return);
        pump();
        assert_eq!(v.get_draft().secondary, "tip:pinyin");
        snapshot(&v, "pair");
        click(&v, 460., 88.);
        pump();
        press(&v, Key::Escape);
        pump();
        assert!(!v.get_confirming());
        assert_eq!(v.get_profile_index(), 1);
        v.hide().unwrap();
    }

    fn pump() {
        Timer::single_shot(Duration::from_millis(300), || {
            slint::quit_event_loop().unwrap()
        });
        slint::run_event_loop_until_quit().unwrap();
    }

    fn snapshot(view: &SettingsWindow, name: &str) {
        if let Some(folder) = std::env::var_os("LANGTAP_UI_PREVIEW") {
            let buf = view.window().take_snapshot().unwrap();
            let path = std::path::PathBuf::from(folder).join(format!("{name}.png"));
            image::save_buffer(
                path,
                buf.as_bytes(),
                buf.width(),
                buf.height(),
                image::ColorType::Rgba8,
            )
            .unwrap();
        }
    }

    fn click(v: &SettingsWindow, x: f32, y: f32) {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        v.window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        v.window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        v.window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        v.window().dispatch_event(WindowEvent::PointerExited);
    }

    fn press(v: &SettingsWindow, key: Key) {
        v.window()
            .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        v.window()
            .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
    }

    fn ctrl_s(v: &SettingsWindow) {
        for event in [
            WindowEvent::KeyPressed {
                text: Key::Control.into(),
            },
            WindowEvent::KeyPressed { text: "s".into() },
            WindowEvent::KeyReleased { text: "s".into() },
            WindowEvent::KeyReleased {
                text: Key::Control.into(),
            },
        ] {
            v.window().dispatch_event(event);
        }
    }

    #[test]
    #[ignore = "requires a desktop. Uses an isolated draft and never calls the real save handler"]
    fn settings_interaction() {
        let loaded = Loaded {
            settings: Settings {
                autostart: Some(true),
                run_as_administrator: true,
                disable_system_hotkeys: false,
                ..Default::default()
            },
            blocked: false,
        };
        let mut loaded = loaded;
        loaded.settings.select("tip:pinyin", false);
        let v = create(loaded.clone(), sample(), true, false).unwrap();
        let saves = std::rc::Rc::new(Cell::new(0));
        let count = saves.clone();
        v.on_commit(move || count.set(count.get() + 1));
        v.on_open_logs(|| {});
        v.on_dismiss(|_| {});
        v.show().unwrap();
        pump();
        println!(
            "size={:?}, scale={}, mica={}",
            v.window().size(),
            v.window().scale_factor(),
            v.global::<Theme>().get_mica()
        );
        let size = v.window().size().to_logical(v.window().scale_factor());
        assert!((size.width - 560.).abs() < 1. && (size.height - 740.).abs() < 1.);
        snapshot(&v, "light");
        assert!(!v.get_dirty());
        let native = v.window().with_winit_window(hwnd).flatten().unwrap();
        if v.global::<Theme>().get_mica() {
            let mut material: i32 = 0;
            let result = unsafe {
                DwmGetWindowAttribute(
                    native,
                    DWMWA_SYSTEMBACKDROP_TYPE as u32,
                    (&mut material as *mut i32).cast(),
                    size_of::<i32>() as u32,
                )
            };
            // Older Win11 versions use the legacy Mica attribute.
            if result == 0 {
                assert_eq!(material, DWMSBT_MAINWINDOW);
            }
        }
        ctrl_s(&v);
        assert_eq!(saves.get(), 0);
        click(&v, 411., 242.);
        assert!(v.get_draft().native_mode && v.get_dirty());
        ACTIVE.set(Some(v.clone_strong()));
        click(&v, 490., 15.);
        pump();
        assert_ne!(unsafe { IsIconic(native) }, 0);
        open().unwrap();
        pump();
        assert_eq!(unsafe { IsIconic(native) }, 0);
        assert_eq!(
            current()
                .unwrap()
                .window()
                .with_winit_window(hwnd)
                .flatten(),
            Some(native)
        );
        assert!(current().unwrap().get_draft().native_mode);
        ctrl_s(&v);
        assert_eq!(saves.get(), 1);
        click(&v, 425., 370.);
        assert_eq!(v.get_draft().duration, 20);
        press(&v, Key::Home);
        assert_eq!(v.get_draft().duration, 2);
        press(&v, Key::RightArrow);
        assert_eq!(v.get_draft().duration, 3);
        click(&v, 306., 370.);
        assert_eq!(v.get_draft().duration, 10);
        click(&v, 496., 538.);
        assert!(v.get_draft().hotkeys);
        appearance(&v, true);
        pump();
        snapshot(&v, "dark");
        press(&v, Key::Tab);
        press(&v, Key::Return);
        assert!(!v.get_draft().block_space);
        assert!(v.get_draft().block_win_space);
        press(&v, Key::Tab);
        press(&v, Key::Return);
        assert!(!v.get_draft().block_win_space);
        press(&v, Key::Tab);
        pump();
        snapshot(&v, "focus");
        assert!(v.global::<Theme>().get_keyboard());
        press(&v, Key::Return);
        assert!(!v.get_draft().admin);
        press(&v, Key::Return);
        assert!(v.get_draft().admin);
        press(&v, Key::End);
        pump();
        snapshot(&v, "dark-bottom");
        press(&v, Key::Escape);
        assert!(v.get_confirming() && !v.get_restart());
        pump();
        snapshot(&v, "confirm");
        press(&v, Key::Escape);
        assert!(!v.get_confirming() && v.get_dirty());
        v.set_elevated(false);
        ctrl_s(&v);
        assert!(v.get_confirming() && v.get_restart());
        pump();
        snapshot(&v, "admin-confirm");
        assert_eq!(saves.get(), 1);
        // On an inactive test desktop the event pump can deliver FocusOut.
        // Model window activation before sending the synthetic Tab/Enter pair.
        if unsafe { GetForegroundWindow() } != native {
            v.window()
                .dispatch_event(WindowEvent::WindowActiveChanged(true));
        }
        press(&v, Key::Tab);
        press(&v, Key::Return);
        assert_eq!(saves.get(), 2);
        assert!(!v.get_confirming());
        v.set_elevated(true);
        let base = RefCell::new(Editor::new(loaded, sample()));
        let t = Timer::default();
        assert!(save(&v, &base, &t, |_, _, _| Err(io::Error::other("disk full"))).is_err());
        assert!(v.get_dirty());
        save(&v, &base, &t, |s, explicit, _| {
            assert_eq!(s.active().switching_method, Method::ImeNativeMode);
            assert!(!explicit);
            assert!(!s.active().block_win_space && !s.active().block_ctrl_space);
            Ok(crate::Applied::default())
        })
        .unwrap();
        assert!(v.get_saved() && !v.get_dirty());
        pump();
        snapshot(&v, "saved");
        Timer::single_shot(Duration::from_millis(1850), || {
            slint::quit_event_loop().unwrap()
        });
        slint::run_event_loop_until_quit().unwrap();
        assert!(!v.get_saved());
        v.on_dismiss(|_| hide());
        click(&v, 490., 576.);
        assert!(v.get_dirty());
        click(&v, 538., 17.);
        assert!(v.get_confirming());
        click(&v, 280., 412.);
        assert!(!v.get_confirming() && v.get_dirty());
        click(&v, 538., 17.);
        click(&v, 390., 412.);
        assert!(current().is_none());
    }
}
