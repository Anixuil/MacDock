# WinDock 灵动岛验收记录 / Dynamic Island verification

[中文使用指南](dynamic-island.zh-CN.md) · [English guide](dynamic-island.md) · [Fly Island v3.7.1](https://github.com/flyl1u/fly-island/tree/v3.7.1)

## 单行胶囊 / Compact capsule

[原位伸缩演示 / In-place expansion](island-preview/capsule-demo.gif) · [状态预览 / States](island-preview/capsule-states.png) · [全局通知设置 / Global preview settings](island-preview/capsule-settings.png)

2026 年 12 月 28 日在 Windows 11 26H2（26300.10251，系统缩放 200%）上验证。使用隐藏的 Win32 窗口和合成数据检查时钟展开、通知悬停、撤回预览权限和收起消息。离屏检查覆盖 100%、125%、150% 和 200% 缩放及深浅两种主题。演示使用原生渲染代码生成 270 帧，固定时钟便于比较位置。

Verified on Windows 11 26H2 (26300.10251, 200% system scaling) on December 28, 2026. A hidden Win32 window and synthetic messages exercised the clock, hover preview, permission revocation and dismissal. Offscreen checks covered both themes at 100%, 125%, 150% and 200% scaling. The native renderer produced 270 frames with a fixed clock for comparison.

单行胶囊相关的 88 项定向测试通过，覆盖消息计时和权限、点击目标、键盘重排、时钟格式、低电量判断和动效切换。未接入真实邮箱或个人通知。

All 88 targeted tests passed, covering notification timing and permissions, click targets, keyboard reordering, time formats, low battery detection and transitions. The checks used no personal notifications or live email accounts.

## 早期动效与液态玻璃 / Earlier motion and Liquid Glass

[原速 11.5 秒 / Normal speed](island-preview/motion.mp4) · [0.4 倍速 / Slow motion](island-preview/motion-slow.mp4) · [28 页与 12 类内容核对表 / Page and control checks](island-motion-routes.md)

![原生音乐面板与顶栏胶囊 / Native player and menu bar capsule](island-preview/motion-player.png)

演示使用 Rust 原生绘制路径、合成曲目、虚构提醒和内存中的壁纸。画布为 1560 × 720，模拟缩放为 125%。两段静音视频都使用相同的 690 帧，原速每秒 60 帧，慢放每秒 24 帧。固定时钟用于观察动作顺序，无法反映桌面实际帧率。

The demo uses the native Rust renderer with a sample track, fictional alerts and an in-memory background at 1560 × 720 and 125% scale. Both silent clips contain the same 690 frames at 60 and 24 fps. Their fixed clock shows the sequence of motion. It does not measure display refresh.

| 原速时间 / Seconds | 观察内容 / What to check |
| --- | --- |
| 0–3 | 胶囊按下，封面与曲名移入面板，收起途中重开，再收回顶栏。Press the capsule, follow the artwork and title, reverse the close and return to the bar. |
| 3–6.5 | 空闲短线展开，工具格图标和标题移入页头，返回后恢复原焦点。The idle line expands. The Music tile moves to the header and regains focus on return. |
| 6.5–8.1 | 审批优先，未读数与播放波形仍可见。An approval takes priority while the unread count and playback indicator remain visible. |
| 8.1–11.5 | 开关和指针光反馈、浅色磨砂与深色液态玻璃切换。Check switch feedback, pointer light and the transition between light frosted glass and dark Liquid Glass. |

### 验收边界 / Scope

在 Windows 11 家庭中文版 10.0.26300 上运行。主屏为 3120 × 2080、192 DPI、120 Hz。以合成数据检查 100%、125%、150%、200% 的布局。使用隐藏窗口提交图层，不打开真实播放器、不审批请求、不接触个人剪贴板，也不替换运行中的程序。实机仍需核对显卡合成、实时窗口背景、跨物理屏幕、前台焦点和输入法候选框。

Tests ran on Windows 11 Home build 26300 with a 3120 × 2080 primary display at 192 DPI and 120 Hz. Layout fixtures covered 100%, 125%, 150% and 200%. Hidden windows submitted the layers. The checks left the installed application, live media, clipboard and approval requests untouched. Physical scanout, live backdrops, monitor changes, foreground focus and IME placement still need live verification.

### 定向验证 / Focused checks

2026 年 12 月 27 日，Windows x64 GNU 调试版与 MSVC 优化版分别通过相同的 **357 项**定向检查，逐项核对了测试名。包括 311 项灵动岛模块及面板检查、23 项窗口与合成检查、22 项关联回归、1 项使用独立临时配置的升级与保存测试。下面的压力、计时与视频导出另计。

The GNU debug and MSVC optimized x64 test binaries passed the same **357 checks** on 27 December 2026. This includes 311 island and panel checks, 23 window and compositing checks, 22 related regressions and one isolated settings migration test. Stress, timing and video export ran separately.

预热后用三种材质各做 100 次中途反向，交替测试主面板和独立窗口，共创建并销毁 600 个隐藏窗口。GDI 对象 0 → 0，USER 对象 2 → 2，进程句柄 254 → 254，线程 9 → 9。进程私有内存净增 304 KiB，含分配器缓存。60、120、144 Hz 的固定时钟在五个共同时刻得到相同位置，三次模拟静置 60 秒均无新增重绘。

After warmup, 100 reversals per material covered three materials and alternated the main and detached panels. All 600 hidden windows were destroyed. GDI objects stayed at 0, USER objects at 2, process handles at 254 and threads at 9. Private bytes increased by 304 KiB including allocator caches. The 60, 120 and 144 Hz clocks agreed at five common times. Each simulated 60-second idle interval produced zero additional paints.

### 隐藏窗口计时 / Hidden window timings

MSVC 优化版使用 200% 缩放、1044 × 910 像素的音乐面板和预先生成的液态玻璃背景。每轮每档各预热两次，再测 30 次展开，三轮改变顺序。每档共 90 次，按 Windows 成功接收画面的实际返回时刻统计。首帧从启动展开到首次非透明提交，包含一次计划等待。仅统计同一次展开内部的间隔。

The optimized MSVC test used a 1044 × 910 music panel at 200% with a prepared Liquid Glass background. Each rate had two warmups and 30 timed openings per round. Three rounds rotated the rate order. Times are in milliseconds, measured when Windows accepted a nontransparent frame. First submission includes one scheduled wait. Gaps never span separate openings.

| 目标 Hz / Target | 间隔数 / Gaps | 缓存首帧 P95 / Cached first | 间隔 P50 / Gap | P95 | P99 | 超过 1.5 帧 / Over 1.5 periods |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 60 | 2156 | 19.406 | 16.653 | 18.335 | 20.926 | 11 (0.51%) |
| 120 | 4399 | 11.014 | 8.300 | 9.972 | 11.078 | 16 (0.36%) |
| 144 | 5160 | 9.422 | 6.916 | 9.244 | 12.799 | 127 (2.46%) |

目标周期 T 为 1000 除以目标频率，单位为毫秒。建议目标为缓存首帧 P95 ≤ 2T、连续提交间隔 P95 ≤ 1.25T、P99 ≤ 2T、长于 1.5T 的间隔占比 ≤ 1%。60 和 120 Hz 的合并样本达到这四项目标。144 Hz 的间隔 P95 和长间隔占比超标。测试绕开真实 DWM 同步、活动服务和桌面采集，不能由此推断系统全程帧率。

For a period T of 1000 divided by the target Hz, the suggested limits are 2T for the first cached submission at P95, 1.25T and 2T for gap P95 and P99, and at most 1% of gaps above 1.5T. The pooled 60 and 120 Hz runs met those limits. The 144 Hz result exceeded the P95 gap and long-interval targets. These runs exclude DWM synchronization, live services and screen capture.

**新窗口首帧。** 在 120 Hz 目标下单独测量等待玻璃期间的初始底色。三个进程从创建面板到首个非透明提交分别为 61.57、61.12、73.36 毫秒。预热后每次重新创建窗口，三轮 P95 为 50.87、37.80、48.08 毫秒，超过 2T。此路径不启动后台采集。计时用例同步生成整张模拟壁纸和折射底图时，冷开需要 129.91–233.23 毫秒。正常使用时底图由后台准备。

**Fresh windows.** With the initial tint visible while glass was pending, the first submission in three fresh processes at a 120 Hz target took 61.57, 61.12 and 73.36 ms. Creating a new window each time after warmup took 50.87, 37.80 and 48.08 ms at P95, above 2T. This test omits background capture. The separate synchronous wallpaper and glass fixture took 129.91–233.23 ms on cold opening. The application prepares the optical background asynchronously.

<details>
<summary>三轮明细 / Three rounds of measurements</summary>

CPU 为测量时段的系统总负载。唤醒延后、合成、窗口提交和提交间隔四列均为 P95 毫秒数。跳过时隙记录因过期而未绘制的计划采样点，长间隔记录实际相邻提交的时间差，两者单独统计。

CPU is total system load over each run. Wake lateness, composition, submission and gaps are P95 values in milliseconds. Skipped slots count expired deadlines. Long intervals count actual gaps between successful submissions.

| 轮 / Run | Hz | CPU | 间隔数 / Gaps | 唤醒延后 / Late | 合成 / Paint | 提交 / Submit | 间隔 / Gap | 超过 1.5T / Long | 跳过 / Skipped |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 1 | 60 | 25.2% | 720 | 0.577 | 2.513 | 0.924 | 18.051 | 1 (0.14%) | 0 |
| 1 | 120 | 22.8% | 1467 | 0.554 | 2.877 | 1.072 | 10.053 | 5 (0.34%) | 3 |
| 1 | 144 | 28.0% | 1692 | 0.556 | 4.315 | 1.494 | 10.010 | 70 (4.14%) | 78 |
| 2 | 60 | 24.6% | 716 | 0.605 | 2.967 | 1.025 | 18.895 | 8 (1.12%) | 4 |
| 2 | 120 | 23.3% | 1467 | 0.578 | 2.568 | 0.986 | 9.830 | 5 (0.34%) | 3 |
| 2 | 144 | 26.6% | 1730 | 0.572 | 3.371 | 1.298 | 9.051 | 36 (2.08%) | 40 |
| 3 | 60 | 25.7% | 720 | 0.626 | 3.056 | 1.036 | 18.354 | 2 (0.28%) | 0 |
| 3 | 120 | 22.6% | 1465 | 0.564 | 2.592 | 1.076 | 9.979 | 6 (0.41%) | 5 |
| 3 | 144 | 23.8% | 1738 | 0.570 | 3.035 | 1.212 | 8.778 | 21 (1.21%) | 32 |

</details>

### 动效实现与复验 / Implementation and reproduction

| 范围 / Area | 源码 / Source |
| --- | --- |
| 统一时钟与中途反向 / Clock and reversals | [主循环 / Main loop](../src/main.rs) · [阻尼与时长 / Springs](../src/island/motion.rs) · [窗口交接 / Handoff](../src/island/presentation.rs) |
| 顶栏与曲目 / Capsule and track | [菜单栏 / Menu bar](../src/menubar.rs) · [胶囊 / Strip](../src/island/strip.rs) · [跨窗图文 / Artwork and title](../src/island/shared.rs) |
| 面板与控件 / Panel and controls | [窗口 / Windows](../src/flyout.rs) · [玻璃合成 / Glass](../src/flyout/island_fx.rs) · [面板 / Panel](../src/fly_island.rs) · [工具导航 / Navigation](../src/fly_island/handoff.rs) |
| 状态与权限 / State and permissions | [输入 / Input](../src/island/host.rs) · [向导 / Setup](../src/island/runtime.rs) · [审批 / Approvals](../src/island/agents.rs) · [外观 / Appearance](../src/island/theme.rs) |

以下用例均需显式选择。使用单独的 PowerShell 会话，每次选中一个方法。测试窗口保持隐藏。生成的图片使用独立目录，启用视频导出时另需约 3.1 GB 的临时空间。

These opt-in methods run individually in a fresh PowerShell session. The windows stay hidden. Preview images use a unique directory. Exporting raw video requires about 3.1 GB of temporary storage.

~~~powershell
$env:WINDOCK_ISLAND_PREVIEW = '1'
$env:WINDOCK_ISLAND_VIDEO = '1'
cargo +stable-x86_64-pc-windows-msvc test --release --locked --target x86_64-pc-windows-msvc --bin macdock flyout::island_fx::tests::preview::native_motion_sequence -- --ignored --exact --nocapture --test-threads=1
~~~

| 专项 / Focus | 测试方法 / Method | 启用项 / Opt-in |
| --- | --- | --- |
| [资源与反向 / Resources](../src/flyout/island_fx/tests/lifecycle.rs) | `flyout::island_fx::tests::lifecycle::stress_hidden_windows_and_compare_fixed_clock_cadence` | `WINDOCK_ISLAND_STRESS=1` |
| [初始底色 / First tinted frame](../src/flyout/island_fx/tests/cadence.rs) | `flyout::island_fx::tests::cadence::first_submit_while_the_material_is_pending` | `WINDOCK_ISLAND_CADENCE=1` |
| [提交间隔 / Submission intervals](../src/flyout/island_fx/tests/cadence.rs) | `flyout::island_fx::tests::cadence::timed_hidden_music_openings` | `WINDOCK_ISLAND_CADENCE=1`, `WINDOCK_ISLAND_HZ=60` / `120` / `144` |

添加 `WINDOCK_ISLAND_CADENCE_RAW=1` 可输出预热后的匿名记录。选择同一次运行中以编号开头的 `island_panel_` 行交给[统计工具](../scripts/island_motion_report.rs)，参数为 `--synthetic` 和本次的目标频率。工具只从标准输入接收样本。

Set `WINDOCK_ISLAND_CADENCE_RAW=1` for anonymous samples after warmup. Pass the numbered `island_panel_` rows from one run to the [report utility](../scripts/island_motion_report.rs) on standard input with `--synthetic` and the requested rate.

## 初版功能验证

2026 年 12 月 27 日本地验证，Windows 11 家庭中文版 10.0.26300，系统 DPI 为 192（200%）。预览使用 WinDock 原生绘制代码、随项目提供的字体和模拟数据。没有截取个人桌面，也没有启动第二个桌面外壳。

![顶部菜单栏和展开面板的原生离屏预览](island-preview/menu-and-island.png)

[3120 × 60 空闲顶栏](island-preview/idle.png) · [3120 × 60 活动顶栏](island-preview/activity.png) · [首页工具](island-preview/all-tools.png) · [首启向导](island-preview/appearance.png) · [音乐](island-preview/music.png) · [审批](island-preview/approval-layout.png) · [本机电量](island-preview/battery.png)

### 定向测试

| 验证项 | 实测结果 |
| --- | --- |
| Windows x64 GNU 和 MSVC | 两套工具链分别通过相同的 275 项测试。每套共 247 项灵动岛常规测试、3 项单独运行的环境测试、24 项关联回归和 1 项控制中心离屏渲染测试。 |
| 顶栏、鼠标与键盘 | 模拟 100%、125%、150%、200% 缩放及不同应用菜单。3120 像素宽时中心为 x=1560，位置误差不超过 1 像素。隐藏 Win32 窗口接收真实窗口消息，悬停不展开，完整点击只触发一次。 |
| 窗口和输入 | 连续创建并销毁 100 个隐藏面板，测试进程的 GDI 和 USER 计数均未增加。验证了中文和表情字符、多行编辑、组合输入保护、屏幕移除后的几何重算、可访问性节点以及 OLE 内存拖放。 |
| 首次启动、升级和迁移 | 使用独立的临时配置验证跳过、重新配置、与原 Dock 交错保存、锁冲突后重试。偏好导入不自动授予数据访问权，剪贴板历史另行确认。 |
| 音乐、消息与 AI | 以合成会话验证多播放器选择、同名曲目、只读时间线、拖动时切歌、LRC 和 TTML 解析。用隔离的 Windows 命名管道核对单次拒绝。覆盖过期审批、撤权、通知历史暂停和 Telegram 目标复核。 |
| 工作工具与邮件 | 验证月历选日、待办排序和计时、Markdown 冲突保留、剪贴板恢复、导入限额、翻译结果过期、邮件协议解析、草稿核对和离线移除凭据。使用本地构造的数据。 |
| OCR 与文件编码 | Windows OCR 从内存图片识别出 `Test 12345`。Windows Media Foundation 用合成画面及数字静音生成并回读 60 帧 MP4，裁剪后回读 30 帧，GIF 为 10 帧、1 秒。 |
| 设备和窗口 | 验证 24 小时采样、断档、供电切换、未知电量、手柄档位、提醒延后、排除规则及窗口所有权。验证写入等待、主动退出取消和迟到结果的处理。 |
| 可选应用包 | 另有 2 项独立清单测试。Windows SDK 检查了桌面清单和匹配的外部位置包，默认构建未带测试身份。测试没有签名或注册应用包。 |

### 实机复验条件

| 场景 | 尚需验证的结果 |
| --- | --- |
| 已安装的 WinDock | 用隔离测试配置启动和退出，检查任务栏恢复、全屏、前台焦点、中文输入法候选框位置、多屏混合 DPI、睡眠恢复及长时间资源占用。 |
| AI 和消息客户端 | 用可撤销的测试授权核对 Codex 与 Claude Code 的真实钩子，以及不同版本的微信、QQ、钉钉、飞书、企业微信和 Telegram。Windows 通知需具备对应的应用包声明和用户许可。 |
| 账户与联网功能 | 在提供商支持的测试账户上验证邮箱收发、服务额度、在线翻译与城市天气。WorkBuddy、Kimi Code 等能否显示余额或额度取决于能合法获取的数据。 |
| 媒体与设备 | 在真实播放器中验证切歌与拖动。歌词使用本地时间文本。用实际显示器、音频输入输出、蓝牙和无线设备验证采集、切换、读数及低电提醒。用测试介质核对文件拖放和弹出。 |

## Initial feature verification

The checks ran locally on 27 December 2026 on Windows 11 Home, build 26300, at 192 DPI (200%). The previews use native rendering and synthetic content. No personal desktop was captured. The installed Dock was left running as before.

The same **275 focused tests** passed on both x64 GNU and MSVC. This includes 247 regular island tests, three opt-in tests for setup persistence, OCR and media encoding, 24 related regressions, and a separate Control Center rendering check. Two additional tests covered the optional package manifests. No full application build, repository-wide lint or unfiltered test run was performed.

| Area | What the checks established | What still needs a live installation |
| --- | --- | --- |
| Menu bar and panel | Centered at x=1560 on a 3120-pixel bar. Tested simulated scaling from 100% through 200%, real messages to hidden windows, keyboard input, accessibility and 100 open/close cycles with no GDI or USER handle growth. | Foreground restoration, taskbar recovery, IME candidate placement, mixed physical monitors and long-running performance. |
| Setup and tools | Isolated configuration survived skip, setup, interleaved Dock saves and retry after a file lock. Covered permission boundaries, task dates, timers, Markdown conflicts, clipboard restore and in-memory OLE drops. | Explorer drag and drop, actual removable media, and upgrades using a separate test installation. |
| Accounts, messages and media | Synthetic data covered the approval pipe, expiry, revocation, notice retention, Telegram target validation, mailbox handling, translation, player selection and local LRC/TTML timing. | Authorized clients, account quotas, signed notification capability, actual inboxes, weather, translation services and player-specific controls. |
| System functions | In-memory Windows OCR recognized `Test 12345`. Synthetic frames and silence produced a 60-frame MP4, a 30-frame trim and a 10-frame, one-second GIF. Battery gaps, warning delivery and pin ownership were checked using fixtures. | Desktop capture, microphone and loopback input, audio output switching, third-party window behavior and individual wireless device models. |

## 来源与依赖 / Sources and dependencies

功能对照采用 [Fly Island v3.7.1 的扩展目录](https://github.com/flyl1u/fly-island/blob/v3.7.1/src/features/plugins/native/catalog.ts)和[独立包清单](https://github.com/flyl1u/fly-island/blob/v3.7.1/plugins/market-packages.json)，另含[快捷网址](https://github.com/flyl1u/fly-island/blob/bdcd16b618bb3d6f865d76d01f2cb3d4606cf7af/src/features/plugins/native/catalog.ts#L75)。本地程序继续使用 WinDock 原有的 Win32 消息循环和绘图接口。原独立包按功能内置，程序不加载其可执行文件。上游项目的许可见 [Fly Island LICENSE](https://github.com/flyl1u/fly-island/blob/v3.7.1/LICENSE)。

The native implementation uses the existing WinDock frame loop and renderer. The five previously separate packages are integrated as features. WinDock does not execute the upstream plugin binaries. The table records the declared licenses of the relevant direct dependencies from the locked crate manifests. See [Cargo.toml](../Cargo.toml) for enabled features and [Cargo.lock](../Cargo.lock) for resolved dependencies.

| 用途 / Purpose | 依赖 / Crates | 声明许可 / Declared license |
| --- | --- | --- |
| Windows API | [windows and windows-core 0.58.0](https://github.com/microsoft/windows-rs) | MIT OR Apache-2.0 |
| 绘制 / Rendering | [tiny-skia 0.11.4](https://github.com/RazrFalcon/tiny-skia) | BSD-3-Clause |
| 配置 / Preferences | [serde 1.0.229](https://github.com/serde-rs/serde), [serde_json 1.0.154](https://github.com/serde-rs/json) | MIT OR Apache-2.0 |
| 压缩数据 / Compressed data | [ruzstd 0.8.3](https://github.com/KillingSpark/zstd-rs) | MIT |
| 动图 / GIF export | [gif 0.14.2](https://github.com/image-rs/image-gif) | MIT OR Apache-2.0 |
| 链接和邮件 / URLs and mail | [url 2.5.9](https://github.com/servo/rust-url), [html5ever 0.40.1](https://github.com/servo/html5ever), [imap-proto 0.17.0](https://github.com/djc/imap-proto), [native-tls 0.2.18](https://github.com/rust-native-tls/rust-native-tls) | MIT OR Apache-2.0 |
| MIME | [mailparse 0.16.1](https://github.com/staktrace/mailparse) | 0BSD |
| SMTP | [lettre 0.11.26](https://github.com/lettre/lettre) | MIT |
| 构建清单 / Build manifest | [embed-manifest 1.5.1](https://codeberg.org/carey/embed-manifest) | MIT |

## 复验命令 / Focused checks

使用已有的 Windows GNU 构建环境。下列命令只选择灵动岛和明确列出的环境测试。原生测试只处理独立临时配置和合成输入。

These commands use the project's Windows GNU toolchain and select only the island and its three opt-in checks. The opt-in flag is scoped to the test process environment and restored afterward.

```powershell
cargo +stable-x86_64-pc-windows-gnu test --locked --target x86_64-pc-windows-gnu --bin macdock island:: -- --test-threads=1
$previous = $env:WINDOCK_ISLAND_NATIVE
try {
    $env:WINDOCK_ISLAND_NATIVE = '1'
    foreach ($method in @(
        'island::settings::tests::first_launch_upgrade_and_concurrent_dock_saves_preserve_existing_preferences'
        'island::system::ocr::tests::native_ocr_reads_synthetic_memory_bitmap'
        'island::system::media::native_tests::synthetic_mp4_decodes_and_exports_trimmed_mp4_and_gif'
    )) {
        cargo +stable-x86_64-pc-windows-gnu test --locked --target x86_64-pc-windows-gnu --bin macdock $method -- --ignored --exact --nocapture
        if ($LASTEXITCODE -ne 0) { throw "Failed $method" }
    }
} finally {
    $env:WINDOCK_ISLAND_NATIVE = $previous
}
```
