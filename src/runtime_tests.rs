//! Exercise the settings and handoff paths without the registry, COM or UAC.
use super::*;
use data::Method;

#[derive(Default)]
struct Fake {
    disk: Settings,
    elevated: bool,
    blocked: bool,
    run: bool,
    task: bool,
    hook: Option<Settings>,
    hotkeys: Option<Hotkeys>,
    resets: usize,
    writes: usize,
    fail_save: bool,
    fail_hotkeys: bool,
    fail_scheduler: bool,
    fail_approval: bool,
}

impl Runtime for Fake {
    fn elevated(&self) -> bool {
        self.elevated
    }
    fn load(&self) -> io::Result<Settings> {
        Ok(self.disk.clone())
    }
    fn save(&mut self, settings: &Settings) -> io::Result<()> {
        if self.fail_save {
            return Err(io::Error::other("disk full"));
        }
        self.disk = settings.clone();
        Ok(())
    }
    fn configure_hook(&mut self, settings: &Settings) {
        self.hook = Some(settings.clone());
    }
    fn hotkeys(&mut self, action: Hotkeys) -> io::Result<()> {
        if self.fail_hotkeys {
            return Err(io::Error::other("backup missing"));
        }
        self.hotkeys = Some(action);
        Ok(())
    }
    fn registered(&self) -> io::Result<bool> {
        Ok(self.run || self.task)
    }
    fn reset_approval(&mut self) -> io::Result<()> {
        if self.fail_approval {
            return Err(io::Error::other("approval denied"));
        }
        self.resets += 1;
        self.blocked = false;
        Ok(())
    }
    fn reconcile(&mut self, enabled: bool, administrator: bool) -> io::Result<Registration> {
        if self.fail_scheduler {
            return Err(io::Error::other("scheduler offline"));
        }
        let task = enabled && administrator;
        if (self.run, self.task) == (enabled, task) {
            return Ok(Registration::Ready);
        }
        if !self.elevated && (task || self.task) {
            return Ok(Registration::NeedsElevation);
        }
        self.writes += 1;
        self.task = task;
        self.run = enabled;
        Ok(if enabled {
            Registration::Ready
        } else {
            Registration::Removed
        })
    }
}

fn preferences(enabled: bool, admin: bool) -> Settings {
    Settings {
        autostart: Some(enabled),
        run_as_administrator: admin,
        disable_system_hotkeys: false,
        legacy: Some(data::ImeSettings {
            block_ctrl_space: false,
            switching_method: Method::ImeNativeMode,
            ..Default::default()
        }),
        ..Default::default()
    }
}
fn save(changed: bool) -> ApplyMode {
    ApplyMode::Save {
        autostart_changed: changed,
        restore_hotkeys: false,
    }
}

#[test]
fn only_requested_restores_require_a_backup_and_the_requirement_ends_on_success() {
    let mut rt = Fake {
        fail_hotkeys: true,
        ..Fake::default()
    };
    let s = preferences(false, false);
    let restore = || ApplyMode::Save {
        autostart_changed: false,
        restore_hotkeys: true,
    };
    let failed = apply(&mut rt, s.clone(), restore()).unwrap();
    assert!(failed.retry.restore_hotkeys && !failed.warnings.is_empty());
    rt.fail_hotkeys = false;
    rt.fail_scheduler = true;
    let partial = apply(&mut rt, s.clone(), restore()).unwrap();
    assert_eq!(rt.hotkeys, Some(Hotkeys::Restore));
    assert!(!partial.retry.restore_hotkeys && !partial.warnings.is_empty());
    rt.fail_scheduler = false;
    assert_eq!(apply(&mut rt, s, save(false)).unwrap(), Applied::default());
    assert_eq!(rt.hotkeys, Some(Hotkeys::RestoreIfPresent));
}

#[test]
fn retry_only_replays_a_failed_approval_for_the_same_startup_intent() {
    for enabled in [true, false] {
        let s = preferences(enabled, false);
        let mut rt = Fake {
            fail_approval: true,
            run: !enabled,
            blocked: true,
            ..Fake::default()
        };
        let failure = apply(&mut rt, s.clone(), save(true)).unwrap();
        assert!(!failure.warnings.is_empty() && rt.blocked);
        assert!(!failure.retry.approval_required(Some(!enabled)));
        assert!(!failure.retry.approval_required(None));
        rt.fail_approval = false;
        let retry = save(failure.retry.approval_required(s.autostart));
        let ok = apply(&mut rt, s.clone(), retry).unwrap();
        assert_eq!(ok, Applied::default());
        assert!(!rt.blocked && rt.run == enabled);
        assert_eq!(rt.resets, 1);
        assert!(!ok.retry.approval_required(Some(enabled)));
    }
}

#[test]
fn a_scheduler_retry_does_not_clear_a_new_task_manager_override() {
    let mut rt = Fake {
        fail_scheduler: true,
        blocked: true,
        ..Fake::default()
    };
    let s = preferences(true, false);
    let first = apply(&mut rt, s.clone(), save(true)).unwrap();
    assert!(!first.warnings.is_empty());
    assert!(!rt.blocked);
    rt.blocked = true;
    rt.fail_scheduler = false;
    let retry = save(first.retry.approval_required(s.autostart));
    let _ = apply(&mut rt, s, retry).unwrap();
    assert!(rt.run && rt.blocked);
    assert_eq!(rt.resets, 1);
}

#[test]
fn failed_save_precedes_all_system_changes() {
    let mut rt = Fake {
        fail_save: true,
        blocked: true,
        ..Fake::default()
    };
    assert!(apply(&mut rt, preferences(true, true), save(true)).is_err());
    assert_eq!(rt.disk, Settings::default());
    assert!(rt.hook.is_none() && rt.hotkeys.is_none());
    assert!(rt.blocked && !rt.run && !rt.task);
    assert_eq!((rt.resets, rt.writes), (0, 0));
}

#[test]
fn unrelated_save_and_role_repairs_keep_windows_disabled() {
    let mut rt = Fake {
        run: true,
        blocked: true,
        elevated: true,
        ..Fake::default()
    };
    for admin in [false, true, false] {
        let s = preferences(true, admin);
        let Applied {
            elevate, warnings, ..
        } = apply(&mut rt, s.clone(), save(false)).unwrap();
        assert!(!elevate && warnings.is_empty());
        assert!(rt.blocked && rt.run);
        assert_eq!(rt.task, admin);
        assert_eq!(rt.disk, s);
        assert_eq!(rt.hook, Some(s));
    }
    assert_eq!((rt.resets, rt.writes), (0, 2));
}

#[test]
fn unrelated_save_does_not_clear_an_override_with_stale_registration() {
    let mut rt = Fake {
        run: true,
        blocked: true,
        ..Fake::default()
    };
    apply(&mut rt, preferences(false, false), save(false)).unwrap();
    assert!(rt.blocked && !rt.run);
    assert_eq!(rt.resets, 0);
}

#[test]
fn explicit_disable_clears_orphaned_approval_without_run_or_task() {
    let mut rt = Fake {
        blocked: true,
        ..Fake::default()
    };
    let disabled = preferences(false, false);
    apply(&mut rt, disabled.clone(), save(false)).unwrap();
    assert!(rt.blocked);
    assert_eq!(
        apply(&mut rt, disabled, save(true)).unwrap(),
        Applied::default()
    );
    assert!(!rt.blocked);
    assert_eq!((rt.resets, rt.writes), (1, 0));
}

#[test]
fn explicit_reenable_survives_admin_handoff_once() {
    let mut rt = Fake {
        run: true,
        blocked: true,
        ..Fake::default()
    };
    let s = preferences(true, true);
    assert_eq!(
        apply(&mut rt, s.clone(), save(true)).unwrap(),
        Applied {
            elevate: true,
            ..Default::default()
        }
    );
    assert!(!rt.blocked && !rt.task);
    assert_eq!(rt.resets, 1);
    rt.elevated = true;
    let saved = rt.disk.clone();
    assert_eq!(
        apply(&mut rt, saved, ApplyMode::Startup).unwrap(),
        Applied::default()
    );
    assert!(rt.task && rt.run && !rt.blocked);
    assert_eq!((rt.resets, rt.writes), (1, 1));
}

#[test]
fn explicit_reenable_even_if_run_command_already_matches() {
    let mut rt = Fake {
        run: true,
        blocked: true,
        ..Fake::default()
    };
    assert_eq!(
        apply(&mut rt, preferences(true, false), save(true)).unwrap(),
        Applied::default()
    );
    assert!(!rt.blocked);
    assert_eq!((rt.resets, rt.writes), (1, 0));
}

#[test]
fn legacy_migration_uses_registered_intent_not_effective_state() {
    let mut rt = Fake {
        run: true,
        blocked: true,
        ..Fake::default()
    };
    apply(&mut rt, Settings::default(), ApplyMode::Startup).unwrap();
    assert_eq!(rt.disk.autostart, Some(true));
    assert!(rt.blocked && rt.run);
    assert_eq!((rt.resets, rt.writes), (0, 0));
}

#[test]
fn failed_migration_does_not_rewrite_startup() {
    let mut rt = Fake {
        task: true,
        blocked: true,
        fail_save: true,
        ..Fake::default()
    };
    let Applied {
        elevate, warnings, ..
    } = apply(&mut rt, Settings::default(), ApplyMode::Startup).unwrap();
    assert!(!elevate && warnings[0].contains("迁移失败"));
    assert_eq!(rt.disk.autostart, None);
    assert_eq!(rt.hotkeys, Some(Hotkeys::Disable));
    assert!(rt.task && rt.blocked);
}

#[test]
fn deleting_highest_task_requires_admin_even_when_admin_option_off() {
    let mut rt = Fake {
        run: true,
        task: true,
        ..Fake::default()
    };
    let s = preferences(false, false);
    assert_eq!(
        apply(&mut rt, s.clone(), save(true)).unwrap(),
        Applied {
            elevate: true,
            ..Default::default()
        }
    );
    assert!(rt.task && rt.run);
    rt.elevated = true;
    assert_eq!(
        apply(&mut rt, s.clone(), ApplyMode::Startup).unwrap(),
        Applied::default()
    );
    assert!(!rt.task && !rt.run);
}

#[test]
fn logon_never_prompts_or_rolls_back_and_matching_task_is_left_alone() {
    let s = preferences(true, true);
    let mut rt = Fake {
        disk: s.clone(),
        run: true,
        ..Fake::default()
    };
    let Applied {
        elevate, warnings, ..
    } = apply(&mut rt, s.clone(), ApplyMode::Startup).unwrap();
    assert!(!elevate && warnings[0].contains("管理员权限"));
    assert_eq!(rt.disk, s);
    rt.task = true;
    assert_eq!(
        apply(&mut rt, s.clone(), ApplyMode::Startup).unwrap(),
        Applied::default()
    );
    assert_eq!(rt.writes, 0);
}

#[test]
fn independent_failures_keep_successful_changes_and_elevation_request() {
    let mut rt = Fake {
        fail_hotkeys: true,
        ..Fake::default()
    };
    let s = preferences(true, false);
    let warnings = apply(&mut rt, s.clone(), save(true)).unwrap().warnings;
    assert!(warnings[0].contains("backup missing") && rt.run);
    assert_eq!(rt.hook, Some(s));
    rt.fail_scheduler = true;
    rt.fail_hotkeys = false;
    let admin = preferences(true, true);
    let Applied {
        elevate, warnings, ..
    } = apply(&mut rt, admin.clone(), save(false)).unwrap();
    assert!(elevate && warnings[0].contains("scheduler offline"));
    assert_eq!(rt.disk, admin);
    assert_eq!(rt.hotkeys, Some(Hotkeys::RestoreIfPresent));
}

#[test]
fn cancelled_uac_reloads_latest_options_and_resumes_standard_startup() {
    for enabled in [true, false] {
        let mut rt = Fake {
            run: !enabled,
            ..Fake::default()
        };
        let s = preferences(enabled, true);
        assert!(apply(&mut rt, s.clone(), save(true)).unwrap().elevate);
        // The restored process must not use the stale pre-dialog snapshot.
        rt.disk.legacy.as_mut().unwrap().block_ctrl_space = true;
        let expected = Settings {
            run_as_administrator: false,
            ..rt.disk.clone()
        };
        let mut notices = vec![];
        let resumed = rollback_elevation(
            &mut rt,
            io::Error::other("已取消管理员权限请求"),
            &mut notices,
        )
        .unwrap();
        assert!(notices[0].contains("取消"));
        assert_eq!(rt.disk, expected);
        assert_eq!(resumed, expected);
        assert_eq!(
            apply(&mut rt, resumed, ApplyMode::Startup).unwrap(),
            Applied::default()
        );
        assert_eq!(rt.run, enabled);
        assert!(!rt.task);
        assert_eq!(rt.hook, Some(expected));
    }
}

#[test]
fn rollback_save_failure_still_resumes_standard_mode() {
    let mut rt = Fake {
        disk: preferences(true, true),
        fail_save: true,
        ..Fake::default()
    };
    let mut notices = vec![];
    let resumed = rollback_elevation(&mut rt, io::Error::other("timeout"), &mut notices).unwrap();
    assert!(notices.iter().any(|n| n.contains("回滚")));
    assert!(rt.disk.run_as_administrator);
    assert_eq!(resumed, preferences(true, false));
}

#[test]
fn cli_parsing_accepts_case_insensitive_public_flags() {
    assert_eq!(
        parse_cli(&[]).unwrap(),
        CliCommand::Desktop {
            login: false,
            task: false,
            ready: None,
        }
    );
    assert_eq!(
        parse_cli(&["--autostart"]).unwrap(),
        CliCommand::Desktop {
            login: true,
            task: false,
            ready: None,
        }
    );
    assert_eq!(
        parse_cli(&["--autostart-task"]).unwrap(),
        CliCommand::Desktop {
            login: true,
            task: true,
            ready: None,
        }
    );
    assert_eq!(
        parse_cli(&["--elevated-restart", "evt"]).unwrap(),
        CliCommand::Desktop {
            login: false,
            task: false,
            ready: Some("evt"),
        }
    );
    for arg in ["--install", "--INSTALL", "--Install"] {
        assert_eq!(
            parse_cli(&[arg]).unwrap(),
            CliCommand::Manage {
                enabled: true,
                child: false,
            }
        );
        assert_eq!(
            parse_cli(&[arg, "--elevated-cli-child"]).unwrap(),
            CliCommand::Manage {
                enabled: true,
                child: true,
            }
        );
    }
    for arg in ["--uninstall", "--UNINSTALL"] {
        assert_eq!(
            parse_cli(&[arg]).unwrap(),
            CliCommand::Manage {
                enabled: false,
                child: false,
            }
        );
    }
    for arg in ["-h", "-H", "--help", "--HELP"] {
        assert_eq!(parse_cli(&[arg]).unwrap(), CliCommand::Help);
    }
    assert!(parse_cli(&["--unknown"]).is_err());
    assert!(parse_cli(&["--install", "--extra"]).is_err());
}

#[test]
fn version_metadata_matches_cargo_package_version() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
    let version = env!("CARGO_PKG_VERSION");
    let numeric = version.split('-').next().unwrap();
    let comma = format!("{},0", numeric.replace('.', ","));
    let dotted = format!("{numeric}.0");

    let rc = std::fs::read_to_string(root.join("res/app.rc")).unwrap();
    assert!(rc.contains(&format!("FILEVERSION {comma}")));
    assert!(rc.contains(&format!("PRODUCTVERSION {comma}")));
    assert!(rc.contains(&format!(r#"VALUE "FileVersion", "{version}""#)));
    assert!(rc.contains(&format!(r#"VALUE "ProductVersion", "{version}""#)));

    let manifest = std::fs::read_to_string(root.join("res/app.manifest")).unwrap();
    assert!(manifest.contains(&format!(r#"version="{dotted}""#)));
}
