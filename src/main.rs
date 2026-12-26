#![cfg_attr(not(test), windows_subsystem = "windows")]

mod data;
mod hook;
mod ime;
mod registry;
#[cfg(test)]
mod runtime_tests;
mod session;
mod settings_window;
mod startup;
mod ui;

use data::{Settings, log};
use registry::Hotkeys;
use session::{Instance, admin};
use startup::{Apartment, Startup};
use std::{io, process::ExitCode};
use windows_sys::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole};

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

enum ApplyMode {
    Startup,
    Save {
        autostart_changed: bool,
        restore_hotkeys: bool,
    },
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Retry {
    restore_hotkeys: bool,
    approval_for: Option<bool>,
}
impl Retry {
    fn approval_required(self, autostart: Option<bool>) -> bool {
        self.approval_for.is_some() && self.approval_for == autostart
    }
}

#[derive(Default, Debug, PartialEq, Eq)]
struct Applied {
    elevate: bool,
    warnings: Vec<String>,
    retry: Retry,
}

enum Registration {
    Ready,
    Removed,
    NeedsElevation,
}

trait Runtime {
    fn elevated(&self) -> bool;
    fn load(&self) -> io::Result<Settings>;
    fn save(&mut self, settings: &Settings) -> io::Result<()>;
    fn configure_hook(&mut self, settings: &Settings);
    fn hotkeys(&mut self, action: Hotkeys) -> io::Result<()>;
    fn registered(&self) -> io::Result<bool>;
    fn reset_approval(&mut self) -> io::Result<()>;
    fn reconcile(&mut self, enabled: bool, administrator: bool) -> io::Result<Registration>;
}

struct WindowsRuntime;
impl Runtime for WindowsRuntime {
    fn elevated(&self) -> bool {
        admin()
    }
    fn load(&self) -> io::Result<Settings> {
        Settings::read()
    }
    fn save(&mut self, settings: &Settings) -> io::Result<()> {
        settings.save()
    }
    fn configure_hook(&mut self, settings: &Settings) {
        hook::configure(settings)
    }
    fn hotkeys(&mut self, action: Hotkeys) -> io::Result<()> {
        registry::apply_hotkeys(action)
    }
    fn registered(&self) -> io::Result<bool> {
        Startup::connect()?.registered()
    }
    fn reset_approval(&mut self) -> io::Result<()> {
        startup::reset()
    }
    fn reconcile(&mut self, enabled: bool, administrator: bool) -> io::Result<Registration> {
        let startup = Startup::connect()?;
        if startup.needs_elevation(enabled, administrator)? {
            return Ok(Registration::NeedsElevation);
        }
        let changed = startup.apply(enabled, administrator)?;
        Ok(if changed && !enabled {
            Registration::Removed
        } else {
            Registration::Ready
        })
    }
}

fn apply(runtime: &mut impl Runtime, mut s: Settings, mode: ApplyMode) -> io::Result<Applied> {
    let mut warnings = Vec::new();
    let interactive = matches!(mode, ApplyMode::Save { .. });
    let (explicit, restore_hotkeys) = match mode {
        ApplyMode::Startup => (false, false),
        ApplyMode::Save {
            autostart_changed,
            restore_hotkeys,
        } => (autostart_changed, restore_hotkeys),
    };
    if interactive {
        // A failed save must leave the running hook and Windows settings alone.
        runtime.save(&s)?;
    } else if s.autostart.is_none() {
        // Migrate the registered intent, even if Startup Apps currently masks it.
        match runtime.registered() {
            Ok(registered) => {
                s.autostart = Some(registered);
                if let Err(e) = runtime.save(&s) {
                    s.autostart = None;
                    warnings.push(format!("自启偏好迁移失败：{e}"));
                }
            }
            Err(e) => warnings.push(format!("读取登录自启失败：{e}")),
        }
    }
    runtime.configure_hook(&s);
    let action = if s.disable_system_hotkeys {
        Hotkeys::Disable
    } else if restore_hotkeys {
        Hotkeys::Restore
    } else {
        Hotkeys::RestoreIfPresent
    };
    let mut retry = Retry::default();
    if let Err(e) = runtime.hotkeys(action) {
        retry.restore_hotkeys = action != Hotkeys::Disable;
        warnings.push(format!("系统快捷键未能完整应用：{e}"));
    }
    let mut elevate = interactive && s.run_as_administrator && !runtime.elevated();
    let startup_result = (|| -> io::Result<()> {
        let Some(enabled) = s.autostart else {
            return Ok(());
        };
        if enabled && explicit {
            // Consume the explicit re-enable before a possible handoff. The new
            // instance only sees persisted preferences, not the UI baseline.
            runtime
                .reset_approval()
                .inspect_err(|_| retry.approval_for = Some(true))?;
        }
        let registration = runtime
            .reconcile(enabled, s.run_as_administrator)
            .inspect_err(|_| {
                if !enabled && explicit {
                    retry.approval_for = Some(false);
                }
            })?;
        let cleanup = match registration {
            // The Run value and task may already be gone, leaving only StartupApproved.
            Registration::Ready => !enabled && explicit,
            // Clean up after an explicit uninstall, including deferred elevated repairs.
            Registration::Removed => !interactive || explicit,
            Registration::NeedsElevation => {
                if interactive {
                    elevate = true;
                } else {
                    warnings.push("更新启动任务需要管理员权限，请在设置中重新保存。".into())
                }
                false
            }
        };
        if cleanup {
            runtime
                .reset_approval()
                .inspect_err(|_| retry.approval_for = Some(false))?;
        }
        Ok(())
    })();
    if let Err(e) = startup_result {
        warnings.push(format!("登录自启未能确认：{e}"))
    }
    for msg in &warnings {
        log(msg);
    }
    Ok(Applied {
        elevate,
        warnings,
        retry,
    })
}

fn save_settings(
    s: Settings,
    autostart_changed: bool,
    restore_hotkeys: bool,
) -> io::Result<Applied> {
    apply(
        &mut WindowsRuntime,
        s,
        ApplyMode::Save {
            autostart_changed,
            restore_hotkeys,
        },
    )
}

// Called only after a failed interactive handoff, once we own the mutex again.
fn rollback_elevation(
    runtime: &mut impl Runtime,
    error: io::Error,
    notices: &mut Vec<String>,
) -> io::Result<Settings> {
    notices.push(format!("{error}。继续以普通模式运行。"));
    let mut latest = runtime.load()?;
    if latest.run_as_administrator {
        latest.run_as_administrator = false;
        if let Err(e) = runtime.save(&latest) {
            notices.push(format!("回滚管理员偏好失败：{e}"));
        }
    }
    Ok(latest)
}

fn manage(enabled: bool, child: bool) -> io::Result<()> {
    if child && !admin() {
        return Err(io::Error::other("缺少管理员权限"));
    }
    let guard = Instance::settings_write()?;
    let mut s = Settings::read()?;
    let startup = Startup::connect()?;
    if startup.needs_elevation(enabled, s.run_as_administrator)? {
        drop(guard);
        return session::elevated_cli(enabled);
    }
    startup.apply(enabled, s.run_as_administrator)?;
    startup::reset()?;
    s.autostart = Some(enabled);
    s.save()
}

fn desktop(login: bool, task: bool, mut ready: Option<&str>) -> io::Result<()> {
    if let Some(name) = ready
        && (!admin() || !session::valid_event(name))
    {
        return Err(io::Error::other("无效的管理员重启请求"));
    }
    let mut notices = Vec::new();
    let want_admin = Settings::read()?.run_as_administrator;
    if login && !task && want_admin && !admin() {
        match Startup::connect().and_then(|st| st.start_task()) {
            Ok(()) => return Ok(()),
            Err(e) => notices.push(format!("管理员自启失败，本次以普通模式运行。{e}")),
        }
    }
    let Some(mut instance) = Instance::acquire(if ready.is_some() { 30000 } else { 0 })? else {
        return Ok(());
    };
    if !login && !admin() && want_admin {
        match session::handoff(instance) {
            Ok(()) => return Ok(()),
            Err(e) => notices.push(format!("管理员模式启动失败，本次以普通模式运行。{e}")),
        }
        let Some(retry) = Instance::acquire(5000)? else {
            return Ok(());
        };
        instance = retry;
    }
    let mut handoff_error = None;
    loop {
        // An install/uninstall may have completed while UAC or the previous
        // instance was pending. Read again under the same lock used by the CLI.
        let guard = Instance::settings_write()?;
        let mut s = match handoff_error.take() {
            Some(error) => rollback_elevation(&mut WindowsRuntime, error, &mut notices)?,
            None => Settings::read()?,
        };
        if s.selected_ime.is_none()
            && s.ime_profiles.is_empty()
            && let Ok(list) = ime::catalog::list_installed_imes()
        {
            if let [only] = list.as_slice() {
                s.select(&only.id, only.supports_mode());
                if let Err(err) = s.save() {
                    notices.push(format!("输入法配置迁移失败，当前仅在内存中生效。{err}"));
                }
            } else if list.len() > 1 {
                notices.push("请在设置或托盘菜单中手动选择输入法配置。".to_owned());
            }
        }
        log(format!(
            "LangTap {} started, elevated={}",
            env!("CARGO_PKG_VERSION"),
            admin()
        ));
        let applied = apply(&mut WindowsRuntime, s, ApplyMode::Startup)?;
        drop(guard);
        settings_window::remember_result(&applied);
        notices.extend(applied.warnings);
        if !ui::run(&notices, ready.take())? {
            log("LangTap stopped");
            return Ok(());
        }
        notices.clear();
        let Err(error) = session::handoff(instance) else {
            return Ok(());
        };
        let Some(retry) = Instance::acquire(5000)? else {
            return Ok(());
        };
        instance = retry;
        handoff_error = Some(error);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CliCommand<'a> {
    Desktop {
        login: bool,
        task: bool,
        ready: Option<&'a str>,
    },
    Manage {
        enabled: bool,
        child: bool,
    },
    Help,
}

fn parse_cli<'a>(args: &[&'a str]) -> io::Result<CliCommand<'a>> {
    match args {
        [] => Ok(CliCommand::Desktop {
            login: false,
            task: false,
            ready: None,
        }),
        ["--autostart"] => Ok(CliCommand::Desktop {
            login: true,
            task: false,
            ready: None,
        }),
        ["--autostart-task"] => Ok(CliCommand::Desktop {
            login: true,
            task: true,
            ready: None,
        }),
        ["--elevated-restart", name] => Ok(CliCommand::Desktop {
            login: false,
            task: false,
            ready: Some(name),
        }),
        [cmd] if cmd.eq_ignore_ascii_case("--install") => Ok(CliCommand::Manage {
            enabled: true,
            child: false,
        }),
        [cmd, "--elevated-cli-child"] if cmd.eq_ignore_ascii_case("--install") => {
            Ok(CliCommand::Manage {
                enabled: true,
                child: true,
            })
        }
        [cmd] if cmd.eq_ignore_ascii_case("--uninstall") => Ok(CliCommand::Manage {
            enabled: false,
            child: false,
        }),
        [cmd, "--elevated-cli-child"] if cmd.eq_ignore_ascii_case("--uninstall") => {
            Ok(CliCommand::Manage {
                enabled: false,
                child: true,
            })
        }
        [cmd] if cmd.eq_ignore_ascii_case("-h") || cmd.eq_ignore_ascii_case("--help") => {
            Ok(CliCommand::Help)
        }
        _ => Err(io::Error::other(
            "用法：LangTap.exe [--install | --uninstall | --help]",
        )),
    }
}

fn run(args: &[&str]) -> io::Result<()> {
    let _apt = Apartment::init()?;
    match parse_cli(args)? {
        CliCommand::Desktop { login, task, ready } => desktop(login, task, ready),
        CliCommand::Manage { enabled, child } => {
            manage(enabled, child)?;
            if !child {
                println!(
                    "{}",
                    if enabled {
                        "已添加登录自启。"
                    } else {
                        "已移除登录自启，正在运行的实例不受影响。"
                    }
                )
            }
            Ok(())
        }
        CliCommand::Help => {
            println!(
                "LangTap {}\n  --install    添加当前用户登录自启\n  --uninstall  移除登录自启\n  --help       显示帮助",
                env!("CARGO_PKG_VERSION")
            );
            Ok(())
        }
    }
}

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let args: Vec<_> = args.iter().map(String::as_str).collect();
    let silent = matches!(
        args.as_slice(),
        ["--elevated-restart", _] | [_, "--elevated-cli-child"]
    );
    if !args.is_empty() && !silent {
        unsafe {
            AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            log(format!("启动失败：{e}"));
            if !silent {
                eprintln!("{e}");
                let show_dialog = args.is_empty()
                    || matches!(
                        args.as_slice(),
                        [cmd]
                            if cmd.eq_ignore_ascii_case("--install")
                                || cmd.eq_ignore_ascii_case("--uninstall")
                    );
                if show_dialog {
                    ui::error(&e.to_string())
                }
            }
            ExitCode::FAILURE
        }
    }
}
