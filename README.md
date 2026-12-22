# LangTap

用 `CapsLock` 在 Windows 10/11 上像 macOS 一样切换中英文：**短按切换中英文，长按开启大写锁定**。Rust + Slint 设置窗口，单文件约 **9 MiB**，常驻系统托盘，无需安装。

[![Release](https://img.shields.io/github/v/release/Makefishr/LangTap?style=flat-square)](https://github.com/Makefishr/LangTap/releases/latest)
![Platform](https://img.shields.io/badge/platform-Windows%2010%2F11%20x64-0078D6?style=flat-square)
![Rust](https://img.shields.io/badge/Rust-Slint%20%2B%20Win32-DEA584?style=flat-square)
[![License](https://img.shields.io/github/license/Makefishr/LangTap?style=flat-square)](LICENSE)

[下载最新版](https://github.com/Makefishr/LangTap/releases/latest) · [更新记录](https://github.com/Makefishr/LangTap/releases) · [从旧版升级](#从旧版升级)

## 特性一览

- **单文件运行**。程序内嵌设置界面和图标。打开设置时才创建窗口，关闭后继续在托盘运行。
- **macOS 风格手感**：短按 `CapsLock` 切换中英文。按住满 1.0 秒（默认）即开启大写锁定，看到指示灯亮起就可以松手。再按一次关闭大写。
- **双模式切换**：支持「切换键盘输入法（美式英文 ↔ 微软拼音）」和「仅切换微软拼音内部中/英文状态」。
- **浅色与深色主题**。设置窗口跟随 Windows 外观，支持高分屏（Per-Monitor V2）。Windows 11 上启用 Mica，Windows 10 使用纯色背景。Explorer 重启后自动恢复托盘图标。
- **管理员窗口兼容 & 登录免 UAC**：可在管理员 CMD / Terminal 等提权窗口中正常切换，开启管理员自启后登录时静默拉起、不弹 UAC。
- **系统快捷键可逆管理**：自动备份并可关闭 Windows 默认的 `Ctrl+Shift` / `Alt+Shift` 语言切换，关闭选项即可无损恢复原值。
- **零遥测**：不联网、不收集按键文本、不读取剪贴板或窗口标题。

## 快速开始

1. 前往 [Releases](https://github.com/Makefishr/LangTap/releases/latest) 下载 `LangTap.exe`，放到准备长期存放的文件夹（如需开启管理员自启，请先阅读[管理员模式与开机自启](#管理员模式与开机自启)中的目录安全要求）。
2. 双击运行。默认切换方式需要 Windows 已添加 **英文键盘** 和 **微软拼音**。
3. 短按 `CapsLock` 测试中英文切换。
4. **双击托盘图标**或右键点击「设置…」，按需调整后点击「保存」；退出程序在托盘右键菜单中操作。

> [!NOTE]
> 首次运行默认会关闭 Windows 的 `Ctrl+Shift` / `Alt+Shift` 语言切换快捷键，并拦截 `Ctrl+Space`。如果编辑器需要 `Ctrl+Space` 代码补全，或想保留系统默认切换快捷键，在设置窗口取消勾选对应选项即可。

## 按键操作

| 操作 | 效果 |
| --- | --- |
| 短按 `CapsLock` | 按所选方式切换中英文 |
| 按住 `CapsLock` 达到设定时长 | 立即开启大写锁定并点亮指示灯，继续按住或松手都不会再次触发 |
| 大写锁定时再按 `CapsLock` | 关闭大写锁定 |

程序运行时始终拦截 `Win+Space`。常规 Shift 组合键完全不受影响（如 `Shift+1`、`Ctrl+Shift+T`、`Ctrl+Shift+Esc`）；`Ctrl+Shift+Space` 与 `Ctrl+Alt+Space` 始终放行。

## 两种切换方式

- **切换键盘输入法（默认）**：在英文键盘（`00000409`）和微软拼音（`00000804`）之间切换。使用前需在 Windows 中已添加这两种键盘。
- **仅切换微软拼音的中 / 英文模式**：始终停留在微软拼音键盘，直接通过 Windows IMM 接口切换内部中/英文状态，不发送 `Shift`。

> [!TIP]
> 第二种方式依赖目标输入框对 IMM 兼容接口的支持，使用前需先切换到微软拼音。部分现代应用、UWP 或特定浏览器输入框可能不响应；如遇切换无效，改回「切换键盘输入法」即可。

## 设置说明

双击托盘图标或从右键菜单选择「设置…」。滚动中间区域可查看「运行与启动」。再次打开会恢复已有窗口并保留编辑内容。用 `Tab` 切换焦点，方向键微调时长，`Ctrl+S` 保存，`Esc` 取消。关闭窗口前，如有未保存的更改，程序会先请你确认。

| 选项 | 默认值 | 说明 |
| --- | --- | --- |
| 输入法切换方式 | 切换键盘输入法 | 在上述两种切换方式之间二选一 |
| 长按触发 | 1.0 秒 | 可在 0.2–2.0 秒之间调节，每格 0.1 秒。保存后从下一次按下 `CapsLock` 起生效 |
| 关闭系统切换快捷键 | 开启 | 关闭 Windows 的 `Ctrl+Shift` / `Alt+Shift` 切换；取消勾选后恢复原系统设置 |
| 拦截 `Ctrl+Space` | 开启 | 关闭后可在 IDE / 编辑器中正常使用 `Ctrl+Space` 补全代码 |
| 以管理员身份运行 | 关闭 | 用于在管理员权限运行的应用中切换输入法 |
| 开机自动启动 | 关闭 | 登录当前 Windows 用户后自动启动，显示在任务管理器的「启动应用」中 |

- **系统快捷键恢复**：语言切换快捷键属于 Windows 系统设置，退出 LangTap 后仍会保留。首次修改前程序会自动备份原值至 `%LOCALAPPDATA%\LangTap\language_hotkeys_backup.json`，恢复完成前请保留该备份文件。若系统提示尚未立即生效，注销后重新登录即可；备份丢失时可到 Windows「高级键盘设置」中手动重新指定。
- **保存反馈**：保存时若某项系统操作未生效，窗口会明确提示具体原因，请按提示处理后重新保存。

## 管理员模式与开机自启

### 管理员模式

仅在管理员权限运行的 CMD、Windows Terminal、编辑器或其他提权窗口中无法切换输入法时，再勾选「以管理员身份运行」。设置窗口右上角会实时显示当前实际运行模式（`普通模式` / `管理员模式`）。

- 首次开启时会请求 UAC 授权；取消或启动失败时，程序自动保留普通模式继续运行。
- 取消勾选管理员模式后，当前管理员实例会继续运行，下次启动起改用普通模式。
- 管理员模式仅作用于当前交互桌面，不适用于登录界面、锁屏界面或 UAC 安全桌面。

### 开机自启

勾选「开机时自动运行」并保存后，可在 Windows 任务管理器的「启动应用」中看到 **LangTap**。

- **普通模式**：通过当前用户 `Run` 启动项以普通权限启动。
- **管理员模式**：配置时按需请求一次 UAC，创建一个当前用户的按需计划任务；之后每次登录自动以管理员权限静默启动，**不弹 UAC**。若计划任务无法运行，本次会降级以普通模式继续。
- **尊重任务管理器开关**：在任务管理器中禁用后，下次登录不会启动；再次打开 LangTap 设置时该项会显示为未勾选，保存其他设置也不会擅自重新启用。需要恢复时，在设置中重新勾选保存，或在任务管理器中手动启用即可。
- **更换路径**：自启登记的是当前 `LangTap.exe` 所在路径。移动文件位置后，请从新路径运行并重新保存自启。关闭自启会一并清理启动项与计划任务（移除管理员任务时可能请求 UAC）。

> [!WARNING]
> **开启管理员自启前，请将 `LangTap.exe` 放到普通权限程序无法改写的目录**（例如 `C:\Program Files\LangTap`），并确认未额外授予普通用户写权限。若放在桌面、下载等当前用户可写目录，同一账户下的其他普通程序可能替换该文件并借自启任务获得管理员权限。

## 从旧版升级

`v3.0.0` 起项目由 **Mac-style IME Switcher（`MacStyleIME.exe`）** 更名为 **LangTap（`LangTap.exe`）**，并使用独立的数据目录 `%LOCALAPPDATA%\LangTap` 与自启项 `LangTap`。

1. 先在旧版设置中关闭开机自启（或运行 `MacStyleIME.exe --uninstall`），再从托盘菜单退出旧版。
2. 如旧版曾关闭过系统语言切换快捷键，可先在旧版取消该选项恢复系统设置，或将 `%LOCALAPPDATA%\MacStyleIME` 下的 `settings.json` 与 `language_hotkeys_backup.json` 复制到 `%LOCALAPPDATA%\LangTap`。
3. 运行新版 `LangTap.exe`，按需重新确认设置即可。

## 常见问题

- **管理员窗口里不能切换**：打开设置查看右上角运行模式，开启[管理员模式](#管理员模式)并完成授权。
- **微软拼音内部切换无效**：先确认当前已切到微软拼音；若该输入框不支持 IMM 控制，改用「切换键盘输入法」。
- **登录后没有自动运行**：先检查任务管理器「启动应用」是否禁用了 LangTap，再从 `LangTap.exe` 所在目录运行并重新保存自启。
- **长时间使用后 `CapsLock` 失效**：程序会每 60 秒自动重装键盘钩子尝试恢复；若仍失效，请从托盘退出重启，并检查[诊断日志](#数据与隐私)。

## 数据与隐私

诊断日志 `langtap.log` 默认写在 `LangTap.exe` 所在目录。移动程序后，从新位置运行即可。若该目录无法写入，日志会回退到 `%LOCALAPPDATA%\LangTap`。在设置窗口点击「打开日志」可直达最近一次成功写入的目录。

日志达到 1 MiB 时，程序会写完当前这条记录，再将文件改名为 `langtap.log.1`，替换上一次备份。轮转成功后会清理同目录下旧版遗留的 `langtap.log.2`，只保留一份备份。AppData 中的历史日志不会自动迁移。

以下文件仍保存在 `%LOCALAPPDATA%\LangTap`：

- `settings.json` — 用户偏好设置（原子写入，文件损坏时保留原文件并提示路径，不会静默覆盖）
- `language_hotkeys_backup.json` — 修改系统语言切换快捷键前的原始注册表备份

隐私承诺：
- 无遥测、无联网、无自动更新。
- 键盘钩子仅处理切换所需的按键事件，不记录键入内容、剪贴板或窗口标题。
- 诊断日志仅包含启停状态、切换结果、报错信息与本地路径；提交 Issue 前请按需对日志中的用户名或路径打码。

## 命令行

```text
LangTap.exe              运行并驻留系统托盘
LangTap.exe --install    按已保存的管理员模式添加当前用户开机自启
LangTap.exe --uninstall  移除当前用户开机自启与计划任务
LangTap.exe --help       显示帮助信息
```

`--install` / `--uninstall` 涉及管理员计划任务时会按需请求 UAC。登录自启和提权交接使用的内部参数由程序自动管理，无需手动传入。

## 从源码构建

### 环境要求

- Windows 10/11 x64
- Rust 稳定版（`x86_64-pc-windows-msvc` 工具链，1.95 或更新版本）
- Visual Studio Build Tools（MSVC x64/x86 工具集与 Windows SDK）

### 编译发布版

在仓库根目录执行：

```bat
build.bat
```

脚本按 `Cargo.lock` 锁定依赖编译，并通过 `.cargo/config.toml` 静态链接 CRT。`build.rs` 编译设置界面，使用设置页的 `ui/icons/globe.svg` 自动生成 EXE、托盘和窗口共用的多尺寸图标，并嵌入版本信息、消息窗口与 Per-Monitor V2 DPI 清单。最终将 `LangTap.exe` 输出到仓库根目录（若当前正在运行请先退出）。

### 开发与测试

[设置窗口与托盘接入说明](docs/settings-window.md) 包含打开入口、窗口复用、保存路径和预览方法。

```powershell
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
```

常规单元测试使用内存模拟自启、提权与系统快捷键，在临时目录验证配置读写，不会读写本机注册表或连接任务计划服务。

<details>
<summary>集成测试与手工验收清单（点击展开）</summary>

按需单独运行的只读 / 交互桌面测试：

```powershell
# 只读查询当前用户的启动项与计划任务
cargo test --locked scheduler_read_only -- --ignored

# 在带资源管理器的交互桌面上测试托盘与钩子生命周期（测试钩子放行所有按键）
cargo test --locked tray_and_hook_lifecycle -- --ignored

# 使用独立草稿验证设置窗口，模拟键盘、点击、主题与保存，不写入真实设置
cargo test --locked settings_interaction -- --ignored --test-threads=1

# 只读核对已登记的管理员自启命令与计划任务 XML
$env:LANGTAP_EXISTING_EXE = "C:\Program Files\LangTap\LangTap.exe"
cargo test --locked verify_existing_installation -- --ignored
```

手工验收建议在测试账户中核对以下场景：

- 短按 `CapsLock` 切换中英文。分别设置 0.2、1.0、2.0 秒，确认按满对应时长时指示灯在松手前亮起，继续按住和松手时大写保持开启，再按一次关闭。分别在普通编辑器、系统对话框与旧版控制台中验证。
- 微软拼音内部中英文来回切换，确认 `Ctrl+Shift+Space` 仍可用。
- 关闭系统快捷键后再恢复，核对注册表原值及备份文件；模拟重载失败时保留备份。
- 分别取消、允许 UAC 请求，确认托盘与单实例交接；在任务管理器禁用启动项后保存其他设置，确认自启保持禁用。
- 注销重新登录，分别验证普通模式与管理员模式的登录自启和正常退出。

</details>

## License

[MIT](LICENSE)

[![Made with Slint](https://raw.githubusercontent.com/slint-ui/slint/master/logo/MadeWithSlint-logo-whitebg.png)](https://slint.dev/)

设置界面使用 [Slint](https://slint.dev/)，参见 [Slint 桌面应用许可](https://github.com/slint-ui/slint/blob/master/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md)。
