# LangTap 设置窗口与托盘接入

项目已经接好设置窗口，运行 `build.bat` 即可编译。构建脚本会将程序复制到仓库根目录，当前路径的程序正在运行时请先退出。单独测试可以运行 `cargo build --release --locked --target x86_64-pc-windows-msvc`，使用 Cargo 输出目录下的程序。

## 打开窗口

双击托盘图标或从右键菜单选择「设置…」。`src/ui.rs` 管理 Win32 隐藏窗口、托盘图标、菜单和 Explorer 重启恢复。菜单命令和双击共用 `OPEN` 入口。主线程调用一次 `slint::run_event_loop_until_quit()`，由它处理 Slint 和 Win32 消息。

在已经运行的主事件循环中，其他入口也可以复用同一个调用。

```rust
let _ = slint::invoke_from_event_loop(|| {
    if let Err(e) = crate::settings_window::open() {
        crate::ui::warning(format!("无法打开设置。\n{e}"));
    }
});
```

- `settings_window::open()` 先检查 UI 线程上的 `ACTIVE`。已有窗口就恢复并置前，保留草稿和滚动位置。首次打开才读取配置并创建窗口。
- 回调只保存窗口的弱引用。关闭时清空 `ACTIVE` 并隐藏窗口，后续打开会重新读取磁盘。程序级单实例仍由 `session::Instance` 管理。
- 退出托盘调用 `settings_window::request_exit()`，与关闭按钮共用未保存确认。选择继续编辑会取消退出。普通关闭只释放设置窗口，键盘钩子继续运行。
- `ui::quit(true)` 只请求主循环退出并向 `desktop()` 返回提权标志。原来的单实例交接、UAC 和失败回滚仍由 `src/main.rs` 与 `src/session.rs` 负责。

## 保存与状态

`src/settings_window.rs` 复用 `src/data.rs` 中的 `Settings`。适配层的 `load()`、`save()`、`open_log_folder()`、`is_admin()` 分别连接原有配置、自启与快捷键处理、日志目录、当前令牌状态。界面只修改 `Preferences` 草稿。

| 界面值 | 业务值 |
| --- | --- |
| 两张模式卡 | `switching_method`，键盘布局或微软拼音内部中英模式 |
| 时长 2 到 20 | `long_press_ms`，每格 100 毫秒，默认 1000 毫秒 |
| 两个快捷键开关 | `disable_system_hotkeys` 和 `block_ctrl_space` |
| 运行权限开关 | `run_as_administrator`，徽章单独展示当前实际权限 |
| 开机启动开关 | `autostart` 以及任务管理器的禁用状态 |

保存沿用 `crate::save_settings(settings, explicit)`。仅在用户实际改变开机启动开关时传入 `explicit = true`。任务管理器禁用自启时，保存其他选项会保持原有登记意图。保存失败保留草稿，成功后更新比较基准并显示两秒反馈。需要提权时先显示确认，再交给原流程。

## 文件与外观

- `build.rs` 使用 `slint-build` 编译 `ui/SettingsWindow.slint`。界面文件和 SVG 随程序编译，无需把资源目录复制到用户电脑。
- 应用图标统一使用 `ui/icons/globe.svg`。设置页、标题栏和窗口通过 `Theme.brand` 使用原图。构建脚本将同一份 SVG 渲染为 16 至 256 像素的多尺寸 `app.ico`，写入 Cargo 的 `OUT_DIR`。EXE、托盘和 Windows 窗口均使用资源 101。
- `ui/Theme.slint` 集中定义主题。`Hero`、`ModeCard`、`Card`、`Toggle`、`Slider`、`Keycap`、`Button`、`Hit` 分别组织视觉组件与焦点行为。
- 窗口固定为 560 × 740 逻辑像素。Win11 首次绘制后通过 `window-vibrancy` 请求 Mica。系统不支持时使用纯色背景。跨屏缩放时重新应用窗口外观。
- 长按提示显示实际触发键 `CapsLock`。保存新时长后，下一次按下生效。
- 「打开日志」通过 `data::log_dir()` 打开最近一次成功写入的目录。程序优先将 `langtap.log` 写在 EXE 旁，写入失败时回退到 `%LOCALAPPDATA%\LangTap`。日志满 1 MiB 后轮转，只保留 `langtap.log.1` 一份备份。

## 验证

在项目根目录用 PowerShell 分别运行以下命令。后两项需要交互式 Windows 桌面，分开调用可使两项测试各自拥有独立的事件循环。

```powershell
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked -- --test-threads=1
cargo test --locked tray_and_hook_lifecycle -- --ignored --test-threads=1
cargo test --locked settings_interaction -- --ignored --test-threads=1
```

如需保存渲染图，在运行最后一项前将 `LANGTAP_UI_PREVIEW` 设为已存在的输出目录。测试使用独立草稿和模拟保存回调，预览中的模式、开关及徽章是测试数据。Slint 快照只含窗口客户区，系统绘制的外部阴影、窗口圆角和桌面背景不在图内。
