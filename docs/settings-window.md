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
| 两张模式卡 | `switching_method`，循环切换键盘布局或切换当前输入法的本地语言与英文模式 |
| 时长 2 到 20 | `long_press_ms`，每格 100 毫秒，默认 1000 毫秒 |
| 三个快捷键开关 | `disable_system_hotkeys`、`block_ctrl_space` 和 `block_win_space` |
| 运行权限开关 | `run_as_administrator`，徽章单独展示当前实际权限 |
| 开机启动开关 | `autostart` 以及任务管理器的禁用状态 |

「切换输入模式」对应 `Method::ImeNativeMode`。它读取 `microsoft_pinyin_mode` 和 `ime_native_mode`，写入时保留旧字段值 `microsoft_pinyin_mode`，便于旧版读取。未设置 `block_win_space` 时沿用旧版的拦截行为。两个空格快捷键可以分别配置。

布局模式在键盘消息线程处理短按时读取完整的 HKL 列表。内部模式跳过枚举，因此只有一个微软拼音布局也能正常切换。IME 工作线程负责串行处理请求和回读状态。

## 手动档案

`src/ime/catalog.rs` 用 TSF 枚举已启用的键盘服务和普通键盘，再按 HKL 补充旧式输入法。TIP 以语言、CLSID 和配置 GUID 组成标识，同一布局下的服务分别保存。系统可解析的键盘优先使用语言和 KLID。枚举时过滤手写等非键盘服务以及 TIP 的重复布局。

输入法列表、配对和布局循环共用 `src/ime.rs` 的 `loaded_layouts`。它按系统顺序保留完整且有效的 HKL，去除重复项。读取期间如果列表填满了预留空间，就重新查询，总共最多尝试三次。只有循环切换要求至少两个不同的 HKL。即使读取 HKL 失败，设置窗口仍会显示 TSF 返回的输入法。

`Settings.selected_ime` 指定当前档案，`ime_profiles` 保存各自的切换方式、B 目标、切换键、组字保护、时长和两项空格键拦截。其余全局选项由所有档案共享。旧配置在首次绑定时迁移。只有一个可用输入法时首次启动直接绑定，多项时等待手动选择。找不到已保存的标识时保留原档案并提示重新选择。

`Editor` 切换前保存当前草稿，分开比较选中项、可见的设置值及其他档案的草稿。首次选档前修改的时长和空格键拦截会带入首个档案。只改全局设置时，无需先绑定档案，也不会消耗旧版待迁移的设置。保存时一起提交，取消时一起放弃。托盘和设置窗口对配对目标使用相同的校验。若输入法 B 已不可用，托盘保留原来的选择。当前输入法只用于短按执行前的身份校验和明确指定的 A/B 切换，不触发自动选择。

`ui/ime_dropdown.slint` 是独立的浮动弹层。`src/ime/keys.rs` 只在用户明确指定按键时工作，对于外部输入框，无法确认组字状态时默认跳过。设置页会在测试前提示用户开启该档案的模拟按键权限，或改用推荐方式。切换不同自定义按键时保留同一档案的选择，改回推荐方式时关闭模拟。

A/B 配对和循环切换共用 `Target::restore_native`。在 Windows 的按窗口模式下，通过前台 HKL 和已启用的配置判断，无法唯一确定时取消操作。此模式下不会使用桌面范围的 `TF_IPPMF_FORSESSION` 激活。

`src/ime/vendor.rs` 处理搜狗拼音、微信输入法和小狼毫。搜狗优先修改本地输入标志，微信优先请求打开或关闭。小狼毫使用[服务窗口的命令处理接口](https://github.com/rime/weasel/blob/master/WeaselIPCServer/WeaselServerImpl.cpp)和[ASCII 命令编号](https://github.com/rime/weasel/blob/master/include/resource.h)，只联系当前桌面的服务。切换前后会核对输入框、布局和活动服务。读回确认前不会报告成功。

设置窗口和命令行写入前共用当前用户的互斥锁。保存时重新读取配置，用户未调整自启开关时沿用最新自启值，检测到其他外部修改时保留草稿并提示重新打开。任务管理器禁用自启时，保存其他选项会保持原有登记意图。

配置落盘后更新比较基准。若系统操作仍有错误，保留再次保存的入口，窗口重开后仍可重试。只有全部生效后才显示两秒成功反馈。明确请求恢复快捷键时必须存在原始备份。正常启动时若未接管快捷键且无备份，程序不改动系统值。

## 文件与外观

- `build.rs` 使用 `slint-build` 编译 `ui/SettingsWindow.slint`。界面文件和 SVG 随程序编译，无需把资源目录复制到用户电脑。
- 应用图标统一使用 `ui/icons/globe.svg`。设置页、标题栏和窗口通过 `Theme.brand` 使用原图。构建脚本将同一份 SVG 渲染为 16 至 256 像素的多尺寸 `app.ico`，写入 Cargo 的 `OUT_DIR`。EXE、托盘和 Windows 窗口均使用资源 101。
- `ui/Theme.slint` 集中定义主题。`Hero`、`ModeCard`、`Card`、`Toggle`、`Slider`、`Keycap`、`Button`、`Hit` 分别组织视觉组件与焦点行为。
- 窗口固定为 560 × 740 逻辑像素。Win11 首次绘制后通过 `window-vibrancy` 请求 Mica。系统不支持时使用纯色背景。跨屏缩放时重新应用窗口外观。
- 长按提示显示实际触发键 `CapsLock`。保存新时长后，下一次按下生效。
- 「打开日志」通过 `data::log_dir()` 打开最近一次成功写入的目录。程序优先将 `langtap.log` 写在 EXE 旁，写入失败时回退到 `%LOCALAPPDATA%\LangTap`。日志满 1 MiB 后轮转，只保留 `langtap.log.1` 一份备份。

## 验证

在项目根目录用 PowerShell 分别运行以下命令。带 `--ignored` 的桌面测试要分开执行，让各自的事件循环独立运行。托盘测试还需要正在运行的资源管理器。

```powershell
cargo fmt --all -- --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked -- --test-threads=1
cargo test --locked tray_and_hook_lifecycle -- --ignored --test-threads=1
cargo test --locked settings_interaction -- --ignored --test-threads=1
cargo test --locked profile_picker_interaction -- --ignored --test-threads=1
cargo test --locked retry_after_system_warning -- --ignored --test-threads=1
```

如需保存渲染图，在运行 `settings_interaction` 或 `profile_picker_interaction` 前将 `LANGTAP_UI_PREVIEW` 设为已存在的输出目录。测试使用独立草稿和模拟保存回调，预览中的模式、开关及徽章是测试数据。Slint 快照只含窗口客户区，系统绘制的外部阴影、窗口圆角和桌面背景不在图内。
