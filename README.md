English | **[简体中文](README.zh-CN.md)** · **[便携版直接下载 (V49.8)](https://github.com/Yuniuy/MacDock/releases/download/v49.8/MacDock-V49.8-Windows-x64.zip)**

# MacDock · macOS-Style Liquid Glass Dock for Windows 11

![Windows 11](https://img.shields.io/badge/Windows-11%20x64-0078D4?logo=windows11&logoColor=white)
![Rust](https://img.shields.io/badge/Rust-Native-CE422B?logo=rust&logoColor=white)
![Direct3D 11](https://img.shields.io/badge/UI-Win32%20%2B%20Direct3D%2011-6E4FB8)
[![Release](https://img.shields.io/github/v/release/Yuniuy/MacDock?label=Release&color=0A84FF)](https://github.com/Yuniuy/MacDock/releases/latest)
[![License: MIT](https://img.shields.io/badge/License-MIT-34C759)](LICENSE)

Sweep your cursor across the dock and icons rise smoothly in a wave. When it snows, sweep across again to brush accumulated snow off the glass rim.

**[Download Windows 11 x64 Portable · V49.8](https://github.com/Yuniuy/MacDock/releases/download/v49.8/MacDock-V49.8-Windows-x64.zip)** · [Release Notes & SHA-256](https://github.com/Yuniuy/MacDock/releases/tag/v49.8) · [Quick Start (EN)](docs/quick-start.en.txt) · [中文说明](README.zh-CN.md) · [Issues](https://github.com/Yuniuy/MacDock/issues)

Download the ZIP above, right-click and choose **Extract All**, keep the `fonts` folder alongside the executable, and double-click **`macdock.exe`**. GitHub's green **Code** button downloads source code, not the ready-to-run build. To adjust an individual app's icon size or swap its icon image, double-click **`IconTool.exe`** in the extracted folder.

If MacDock makes your Windows 11 desktop nicer, consider giving it a **⭐ Star** in the top-right corner so you can easily find future updates — and feel free to open an [Issue](https://github.com/Yuniuy/MacDock/issues) for bug reports or feature requests.

> On first launch, MacDock hides the Windows taskbar by default. To restore it, open the top-left menu and choose **Quit Dock**. AI usage tracking is off by default. Minimized window snapshots may be cached locally for animations — see [Local Data & Network Access](#local-data--network-access) below.

<p align="center"><img src="docs/cover.png" alt="MacDock — Native Liquid Glass Dock for Windows 11" width="600"></p>

### Windows 11 Smart App Control

Public **v49.8** ships unsigned copies of `macdock.exe`, `IconTool.exe` and both PowerShell tools. Smart App Control may block launch if it cannot establish trust. A SHA-256 match checks the download, not publisher identity. Keep security protections enabled. If blocked, stop and wait for a verified signed build. Note the message, filename, version and hash. For a threat detection, record the name in Protection History without restoring the file. Redact private paths before reporting.

[Code signing policy and diagnostics](docs/code-signing.md) · [Microsoft FAQ](https://support.microsoft.com/en-us/windows/security/threat-malware-protection/smart-app-control-frequently-asked-questions)

## What's new in V49.8

Enable Quick Switcher under Settings → Desktop. Hold a side button, point and release to switch apps. Press Esc to cancel. Quick Switcher and Stage Manager are mutually exclusive.

Dock on either side, drag apps to pin them, import taskbar pins, adjust bottom spacing or hide the Dock when windows maximize. With the menu bar off, try the bottom status area. Windows 10 22H2 x64 device testing is pending.

[Full release notes and installation](docs/release-v49.8.md)

## What's new in V49.7.1

This patch prevents duplicate restore requests that could leave a maximized window at its smaller size. Thanks to @permanlin for [reporting the Chrome issue](https://github.com/Yuniuy/MacDock/issues/2).

Go to **Settings → General → Check for updates**. Optional automatic checks are off by default. When enabled, MacDock checks GitHub for a stable release about a minute after startup and every six hours. Select **View update** to read the notes, then choose **Download**. After the SHA-256 check, select **Install and restart**.

[Release notes and upgrade instructions](docs/release-v49.7.1.md)

## What's new in V49.6

- Open **Settings → Desktop**, turn on **Stage Manager**, then enable **Show recent apps on the left**. The sidebar stays visible when there’s room, retreats to the edge when a window overlaps it, and hides in full screen.
- Select a preview to switch groups. Other previews slide into place with their app icons. The selected window stays minimized until its preview reaches the saved position, avoiding a second copy behind the animation.
- To reduce flicker when switching from the sidebar, Stage Manager briefly holds the last frame of the window area in memory while the app redraws, then fades it out. This frame is never saved to disk.
- Scroll to expand the sidebar on landscape displays. Move away to fold it back, or scroll again mid-transition to resume browsing.
- The redesigned Settings window groups related controls and shows a live Dock preview.

[Full changes and testing](docs/release-v49.6.md)

## V49.4.1 hotfix

**Shut Down…** and **Restart…** now send a native Windows request after confirmation. If the request fails, the dock displays the system error. [Hotfix notes](docs/release-v49.4.1.md)

## What's new in V49.4

- **Music** — Right-click the left media area to select a player for this session. Hover to expand playback controls. The dock, Control Center and music widget share your choice.
- **Fixes** — More consistent glass during focus and wallpaper changes, fewer interruptions to track details, and localized window controls. [Full release notes](docs/release-v49.4.md)

## Origin & Fork Notice

This repository is independently developed and maintained by **Yuniuy** as a fork of [GodrezJr2/MacDock 0.8.4](https://github.com/GodrezJr2/MacDock/tree/22c6498d3637e7d3de081573e7df2db1c25d77f4). Huge thanks to the original author **Jayson Christopher Lim** for open-sourcing MacDock. This fork retains the original copyright notice and remains under the [MIT License](LICENSE).

Key changes focused on everyday Windows 11 usability:

- Refined the Liquid Glass dock rendering, GPU Genie minimize with mid-animation bounce-back, desktop widgets, and interactive rain & snow effects.
- Added automatic icon visual-size balancing based on icon silhouette and transparent padding, plus a standalone icon GUI tool and batch PowerShell script.
- Polished multi-language UI (automatically follows Windows language for English, Simplified Chinese, and Indonesian), improved everyday app compatibility, and added tray recall for minimized WeChat windows.
- Improved multi-monitor dock layout, icon caching, and animation rendering.

**V49.8** is this fork's release label (the underlying Rust crate version remains `0.8.4`). This build targets **Windows 11 x64** using Rust, Win32, and Direct3D 11.

Feedback, bug reports, and contributions are welcome. If you repost or feature this project in a video or article, please link back to [this fork's GitHub repository](https://github.com/Yuniuy/MacDock) so readers can find the matching build.

## Things to Try First

| Feature | How to try |
| --- | --- |
| [Dynamic Island](docs/dynamic-island.md) | Open **Dock Settings… → Menu Bar → Island settings**. Click the island to see all unread notifications or, if there are none, the current weather. Click outside to collapse it. Select **···** for tools or press `Ctrl+F` in the panel to search. Choose how alerts appear under **Notifications → Settings → Capsule preview**. |
| Dynamic Island only | Under **Dock Settings… → Menu Bar → Dynamic Island**, turn on **Dynamic Island only** and restart MacDock. Follow the island setup wizard on first use. The Windows taskbar stays visible, and MacDock skips the Dock, menu bar and other desktop enhancements. To restore your previous preferences, open `macdock.exe` again or run `.\macdock.exe --settings`, turn off the switch and restart MacDock. |
| App switching | Tap `Alt+Tab` to switch without opening the panel. Hold Alt to browse. The highlight speeds up on rapid presses, and releasing Alt selects the last choice. A dark background appears while the blur finishes. |
| Rain & snow on glass | Top-left menu → **Rain & Snow** → **Always snow** or **Always rain**. When set to **Weather sync**, precipitation depends on live weather data. |
| Mid-animation Genie bounce-back | Click the active app's dock icon to minimize it, then click it again mid-animation to reverse and expand immediately. |
| Mission Control | Press `Ctrl + Alt + F3` to pick from live window previews. The Show Desktop button on the right temporarily moves windows aside. |
| Spotlight & unit conversion | Press `Alt + Space` and try typing `12 in to cm` or `32 f to c`. If another app claims the shortcut, click the top-bar magnifier. |
| Desktop widgets | Top-left menu → **Edit Widgets…**. Right-click Weather and leave City blank to follow your Windows location, or enter a fixed city. Weather sync follows the first Weather widget. |
| Media controls | Play audio in any player that supports Windows System Media Transport Controls, then hover the left media area on the dock to pause or skip. NetEase Cloud Music heart toggle uses a global shortcut — see [Quick Start](docs/quick-start.en.txt). |

This release uses unified presets for icon size, magnification scale, and bottom margin to keep appearance settings streamlined.

### Animation and performance

Open **Dock Settings… → General → Animation FPS limit**. **Match display** is the default. You can cap animations at 30, 60, 90, 120, 144, 165 or 240 FPS. For another limit, choose **Custom frame rate…**, enter a positive whole number and press `Enter` to save or `Esc` to cancel. Changes take effect without a restart. A higher cap stays saved when you move to a slower display.

**Adaptive effects** is off by default to keep the full effects. When enabled, it temporarily combines background effect updates during sustained load and restores normal updates when the load drops. **Dock → Reduce motion** still takes priority and keeps your frame rate preference.

## Adjusting an Individual App Icon

By default, MacDock uses each app's native icon and balances its perceived size from its silhouette and transparent padding, so thin-line icons naturally occupy slightly more space than solid squares. If an icon still looks too small or too large:

1. Open **`IconTool.exe`**. The tool follows the Windows display language automatically (Simplified Chinese or English). Pick a pinned app or use **Browse…** to select an EXE or shortcut.
2. Uncheck **Auto balance** to set the icon size from 50% to 100%. To use a custom image, click **Choose PNG…** and select a local PNG up to 2048 × 2048 pixels and 4 MB.
3. Click **Save**, then quit and relaunch MacDock. To undo a change, select the app, click **Reset** and restart MacDock.

Changes apply only inside the dock — Windows Explorer, Launchpad, and Alt+Tab switcher icons remain untouched. Rules match pinned entries first, then full executable paths. For Store apps or duplicate shortcut names, select them directly from the list. Rules and image copies are stored under `%APPDATA%\MacDock-Preview-V2\icon-adjustments` without modifying any app files. Resetting removes the rule while leaving the local PNG copy on disk.

<details>
<summary>Batch icon scripts and rebuilding IconTool</summary>

Open Windows PowerShell 5.1 in the extracted folder or repository root. First list available targets, then replace the sample target with an exact line from the output:

```powershell
.\scripts\Set-DockIcon.ps1 -List
# Resize a single pinned item while keeping its native icon
.\scripts\Set-DockIcon.ps1 -Target 'shell:AppsFolder\Chrome' -Size 90
# Use a custom PNG (0 = auto-balance)
.\scripts\Set-DockIcon.ps1 -Target 'shell:AppsFolder\Chrome' -Image '.\my-icon.png' -Size 0
# Remove the override rule
.\scripts\Set-DockIcon.ps1 -Target 'shell:AppsFolder\Chrome' -Reset
```

The [PowerShell script](scripts/Set-DockIcon.ps1) and [GUI tool](scripts/IconTool.cs) share [icon rules](scripts/IconRules.cs). To rebuild `IconTool.exe`, run `powershell.exe -NoProfile -File .\scripts\Build-IconTool.ps1` from the repository root (uses the .NET Framework 4.x compiler bundled with Windows). If your device policy restricts PowerShell scripts, use `IconTool.exe` from the ZIP directly.

</details>

## Launcher & Main-Window Grouping

**New in V49.2.4** — MacDock inspects process relationships, installation folders, and launch entries to group launchers, sign-in dialogs, and main windows of the same app under a single dock icon. **Recent Apps** also filters out documents, web links, scripts, and common installers.

Right-click a dock icon and choose **Close Current Window…** to close only one window, or choose **Quit** and confirm to close the whole group. Apps can still show save/exit prompts; if a game stops responding, exit from inside the game.

## Acting on Multiple Background Apps in a Row

**New in V49.2.2** — Open the top-bar **Background apps** panel and right-click any tray icon. After picking a menu action, the panel stays open so you can right-click additional icons without reopening it. Left-click an app, click outside the panel, or press `Esc` to dismiss.

## Recalling WeChat from the System Tray

**New in V49.2.1** — Hovering the WeChat icon in the top tray panel now highlights without triggering the unread preview popup that used to steal focus and dismiss the tray; left-click recalls WeChat and right-click opens its menu. Hover behavior for other tray apps is unchanged.

Clicking the WeChat dock icon or choosing **Open** checks existing WeChat windows and tray instances first, attempting to recall the background instance (the first click may briefly open the tray). If multiple instances exist or the tray does not respond automatically, select WeChat from the tray panel. After quitting WeChat completely, clicking the icon launches it normally. `Shift + Click` and middle-click still open a new window.

Window and tray behavior may vary across WeChat versions; detection and tray callbacks were tested with simulated windows and have not been verified against every logged-in WeChat release.

## Quitting & Restoring the Taskbar

- To start manually, leave Start at login off and open a desktop shortcut to `macdock.exe`. MacDock no longer rewrites a missing login path when it starts.
- Quit any other running MacDock version first — versions share the single-instance identifier and user login startup entry, so avoid enabling startup on two builds at once.
- Open the top-left menu and choose **Quit Dock**. If the menu bar is hidden, right-click the empty gap between dock icons to quit.
- If the taskbar stays hidden after an unexpected crash, launch `macdock.exe` once more and quit normally. If it still does not return, make sure MacDock is not running, open PowerShell in the extracted folder, and run `.\macdock.exe --restore`.
- To uninstall, uncheck **Open Dock at Login**, quit MacDock normally, and delete the extracted folder. Personal settings and notes remain in your user profile folder unless you delete them manually.

## Local Data & Network Access

- Optional timing diagnostics are off by default. Start MacDock with `MACDOCK_FRAME_STATS=1` to append switcher and animation timings to `%APPDATA%\MacDock-Preview-V2\frame-stats.log` (up to 2 MiB). Each line contains a session number, phase and elapsed microseconds. The foreground event measures when MacDock observes a window change. Actual keyboard readiness requires a separate test. `MACDOCK_GENIE_STATS=1` adds window animation details to `genie.log`. Omit the variables at the next launch to disable the diagnostics.
- In Dock timing samples, 0 identifies the main Dock and higher numbers identify the secondary Docks. `dock_work` measures processing time, `dock_submit_gap` measures time between changed frames, and `dock_wake_to_submit` measures the first update after waking. `composition_wait` records the shared wait for Windows. Use a display trace to verify the frames actually shown.
- Settings and notes are stored in `%APPDATA%\MacDock-Preview-V2`. Although portable with no installer, it writes configuration data locally.
- Dynamic Island has separate controls for AI sessions, approval hooks, Windows notifications, clipboard history and online services. See the [island guide](docs/dynamic-island.md) for what gets saved, how to revoke access and what an import changes.
- Genie animations may cache minimized window snapshots in `%LOCALAPPDATA%\MacDock-Preview-V2\snaps`. These images can contain private screen contents — never upload this cache directory to a public Issue.
- When restoring one window, Genie may briefly hold the background of the restore area in memory so the app can repaint while the animation runs. This background and the temporary frame requested from the app stay out of the preview cache. Opening a window does not wait for a saved image to load.
- **Show AI Usage** is off by default for new setups (existing Preview users keep their saved setting — please check the menu toggle). When enabled, MacDock reads local session logs from tools such as Claude Code, Codex, and Antigravity; disabling it stops polling. Enabling the separate Claude quota lookup uses your existing local login credentials to query Anthropic's usage endpoint.
- Weather uses Open-Meteo for city searches and forecasts. Current location sends Windows coordinates rounded to two decimal places without saving them to settings. If location is unavailable, check Windows **Settings → Privacy & security → Location** or enter a city. Selecting a web search result opens your default browser. This fork does not connect to the upstream auto-updater.

## Building from Source

Install Rust and `rustup` on Windows 11 x64. The commands below use the Windows GNU toolchain without changing your default toolchain for other projects:

```powershell
rustup toolchain install stable-x86_64-pc-windows-gnu
cargo +stable-x86_64-pc-windows-gnu test --locked --target x86_64-pc-windows-gnu
cargo +stable-x86_64-pc-windows-gnu build --release --locked --target x86_64-pc-windows-gnu
Copy-Item -LiteralPath .\fonts -Destination .\target\x86_64-pc-windows-gnu\release -Recurse -Force
.\target\x86_64-pc-windows-gnu\release\macdock.exe
```

If your GNU toolchain lacks `as.exe` or `dlltool.exe`, prepend the directory containing both tools from the same x64 MinGW-w64 Binutils installation to the build process’s `PATH`. If needed, append `-C dlltool=<full path to dlltool.exe>` to the target’s Rust compiler flags, using the matching executable. Keep existing paths and flags intact.

Dependencies are pinned in `Cargo.lock`. Build on Windows so the Genie HLSL shader is compiled and embedded. Some tests require a live desktop, display, or media player and are skipped by default. Runtime fonts are included in the repository; Python is not required for standard builds.

## Credits & Licenses

Code is licensed under the [MIT License](LICENSE), retaining upstream copyright notices. Bundled fonts follow their respective licenses: [Inter](fonts/Inter-OFL.txt) (along with Plate Display and Plate Text derived via [scripts/make_widget_faces.py](scripts/make_widget_faces.py)) and [Source Han Sans](fonts/SourceHanSans-OFL.txt) are distributed under the SIL Open Font License.

Bug reports and suggestions are welcome in [Issues](https://github.com/Yuniuy/MacDock/issues). When reporting a bug, please include your Windows version, display scaling percentage, and reproduction steps, and redact any personal information from screenshots.

## Support

MacDock is free and open-source. If it makes your desktop nicer and you'd like to buy the author a coffee, feel free to scan below — thank you!

| WeChat Pay | Alipay |
| :---: | :---: |
| <img src="docs/sponsor-wechat.png" alt="WeChat Pay" width="220"> | <img src="docs/sponsor-alipay.jpg" alt="Alipay" width="220"> |
