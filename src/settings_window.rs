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
}

#[derive(Clone, Copy)]
struct Loaded {
    settings: Settings,
    blocked: bool,
}

impl Loaded {
    fn view(self) -> Preferences {
        let s = self.settings;
        Preferences {
            pinyin: s.switching_method == Method::MicrosoftPinyinMode,
            duration: (s.long_press_ms / 100) as i32,
            hotkeys: s.disable_system_hotkeys,
            block_space: s.block_ctrl_space,
            admin: s.run_as_administrator,
            startup: s.autostart == Some(true) && !self.blocked,
        }
    }

    fn edited(self, draft: Preferences) -> (Settings, bool) {
        // A disabled Startup Apps entry looks unchecked, but must keep its registered
        // intent unless the user actually changed the switch.
        let explicit = draft.startup != self.view().startup;
        let settings = Settings {
            switching_method: if draft.pinyin {
                Method::MicrosoftPinyinMode
            } else {
                Method::KeyboardLayouts
            },
            long_press_ms: draft.duration.clamp(2, 20) as u32 * 100,
            block_ctrl_space: draft.block_space,
            disable_system_hotkeys: draft.hotkeys,
            run_as_administrator: draft.admin,
            autostart: if explicit {
                Some(draft.startup)
            } else {
                self.settings.autostart
            },
        };
        (settings, explicit)
    }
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

fn save(
    view: &SettingsWindow,
    base: &Cell<Loaded>,
    timer: &Timer,
    apply: impl FnOnce(Settings, bool) -> io::Result<(bool, Vec<String>)>,
) -> io::Result<()> {
    let old = base.get();
    let (settings, explicit) = old.edited(view.get_draft());
    if !explicit && settings == old.settings {
        return Ok(());
    }
    let (restart, warnings) = apply(settings, explicit)?;
    let blocked = if explicit {
        settings.autostart == Some(true) && startup::disabled().unwrap_or(old.blocked)
    } else {
        old.blocked
    };
    let saved = Loaded { settings, blocked };
    base.set(saved);
    view.set_blocked(blocked);
    view.invoke_load_values(saved.view());
    if !warnings.is_empty() {
        // Preserve the full list even when an elevation handoff will close this view.
        ui::warning("已保存，部分设置尚未生效。\n".to_owned() + &warnings.join("\n"));
    }
    if restart {
        ui::quit(true);
        return Ok(());
    }
    if view.get_elevated() && old.settings.run_as_administrator && !settings.run_as_administrator {
        ui::notify("下次启动将使用普通模式。");
    }
    view.set_saved(true);
    let weak = view.as_weak();
    timer.start(TimerMode::SingleShot, Duration::from_secs(2), move || {
        if let Some(view) = weak.upgrade() {
            view.set_saved(false);
        }
    });
    Ok(())
}

fn create(loaded: Loaded, elevated: bool, dark: bool) -> io::Result<SettingsWindow> {
    let view = SettingsWindow::new().map_err(|e| io::Error::other(e.to_string()))?;
    view.global::<Theme>().set_dark(dark);
    view.global::<Theme>().set_keyboard(false);
    view.set_version(env!("CARGO_PKG_VERSION").into());
    view.set_elevated(elevated);
    view.set_blocked(loaded.blocked);
    view.invoke_load_values(loaded.view());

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
    let base = Cell::new(loaded);
    let feedback = Timer::default();
    view.on_commit(move || {
        if let Some(v) = weak.upgrade() {
            v.set_busy(true);
            if let Err(e) = save(&v, &base, &feedback, crate::save_settings) {
                v.set_failure(format!("保存失败，{e}").into());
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

pub fn open() -> io::Result<()> {
    if let Some(view) = current() {
        activate(&view);
        return Ok(());
    }
    let dark = system_dark();
    let view = create(load()?, is_admin(), dark)?;
    view.show().map_err(|e| io::Error::other(e.to_string()))?;
    activate(&view);
    ACTIVE.set(Some(view));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::LogicalPosition;
    use slint::platform::{Key, PointerEventButton, WindowEvent};

    #[test]
    fn settings_preserve_disabled_startup_and_every_duration() {
        for blocked in [false, true] {
            for startup in [None, Some(false), Some(true)] {
                for long_press_ms in (200..=2000).step_by(100) {
                    let settings = Settings {
                        long_press_ms,
                        autostart: startup,
                        ..Default::default()
                    };
                    let loaded = Loaded { settings, blocked };
                    let mut edit = loaded.view();
                    assert_eq!(edit.startup, startup == Some(true) && !blocked);
                    assert_eq!(loaded.edited(edit.clone()), (settings, false));
                    edit.pinyin = true;
                    assert_eq!(loaded.edited(edit.clone()).0.autostart, startup);
                    edit.startup = !edit.startup;
                    let expected = Some(edit.startup);
                    let (s, explicit) = loaded.edited(edit);
                    assert!(explicit);
                    assert_eq!(s.autostart, expected);
                    assert_eq!(s.switching_method, Method::MicrosoftPinyinMode);
                }
            }
        }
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
        let v = create(loaded, true, false).unwrap();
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
        assert!(v.get_draft().pinyin && v.get_dirty());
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
        assert!(current().unwrap().get_draft().pinyin);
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
        press(&v, Key::Tab);
        press(&v, Key::Return);
        assert_eq!(saves.get(), 2);
        assert!(!v.get_confirming());
        v.set_elevated(true);
        let base = Cell::new(loaded);
        let t = Timer::default();
        assert!(save(&v, &base, &t, |_, _| Err(io::Error::other("disk full"))).is_err());
        assert!(v.get_dirty());
        save(&v, &base, &t, |s, explicit| {
            assert_eq!(s.switching_method, Method::MicrosoftPinyinMode);
            assert!(!explicit);
            Ok((false, vec![]))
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
