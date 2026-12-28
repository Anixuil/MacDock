# 灵动岛页面与动效核对表 / Island motion checklist

[中文指南](dynamic-island.zh-CN.md) · [English guide](dynamic-island.md) · [验收记录 / Verification](dynamic-island-validation.md)

[页面枚举 / Page](../src/island/api.rs#L19) 共 28 页，包括首页、20 个工具和 7 个设置及辅助页。[内容枚举 / Row](../src/island/api.rs#L87) 共 12 类。下表链接指向已通过的定向测试。离屏测试使用合成内容和内存中的设置，未连接个人数据源。

The linked checks passed with synthetic data, in-memory preferences or hidden windows. The 28 pages comprise Home, 20 tools and 7 settings or support pages. Twelve row types appear across the fixtures. A successful navigation check covers the page transition only. The second table identifies separate feature checks.

## 通用交互 / Shared interaction checks

| 操作 / Action | 已核对行为 / Verified behavior | 测试 / Evidence |
| --- | --- | --- |
| 逐页进入 / Enter each page | 28 页可停稳，命中框尺寸有效，控件数量匹配。All pages settle with valid hit rectangles and matching control counts. | [页面与控件 / Pages and controls](../src/fly_island/motion_tests.rs#L417) |
| 中途返回并重开 / Reverse and reopen | 20 个工具从首页进入，另 7 页从首页或设置进入。返回时检查滚动锚点，工具焦点回到原格，旧点击和辅助功能命令失效，结束后无待执行动效。Checks cover scroll anchors, tile focus, stale mouse and accessibility input, and animation completion. | [工具 / Tools](../src/fly_island/route_tests.rs#L176) · [设置与辅助 / Settings and support](../src/fly_island/route_tests.rs#L184) |
| 顶栏与弹层 / Strip and panel | 悬停反向从现有位置和速度继续，按压不缩小点击区。隐藏窗口快速重开时原窗口不再接收操作。Hover reversal keeps position and speed. Presses preserve the hit area. Reopening disarms the old window. | [反向 / Reversal](../src/island/strip/motion_tests.rs#L79) · [按压 / Press](../src/island/strip/motion_tests.rs#L102) · [重开 / Reopen](../src/flyout/island_fx/tests.rs#L180) |
| 标题与文本 / Text | `Heading`、`Text`、`Verbatim` 的页面覆盖包含标题、普通段落和保留空白的原文。切换阅读内容后清理旧排版。Fixtures include headings, paragraphs and literal text. Old text ranges clear when the reader changes. | [覆盖 / Coverage](../src/fly_island/motion_tests.rs#L417) · [原文 / Text ranges](../src/fly_island/motion_tests.rs#L340) |
| 控件 / Controls | `Item`、`Toggle`、`Buttons` 检查移动锚点、开关重复绘制和审批换卡。Rows retain anchors, repeated paints preserve switch motion, and replacement requests reject old actions. | [列表 / List](../src/fly_island/motion_tests.rs#L216) · [开关 / Switch](../src/fly_island/motion_tests.rs#L194) · [按钮 / Buttons](../src/fly_island.rs#L1770) |
| 音乐与图像 / Media | `NowPlaying`、`Timeline`、`Image` 检查封面交接、只读进度、单次跳转与圆角图像透明度。Checks cover artwork handoff, read-only timelines, single submission on seek and image opacity. | [封面 / Artwork](../src/flyout/island_fx/tests.rs#L108) · [进度 / Seek](../src/fly_island.rs#L1724) · [图像 / Images](../src/fly_island/raster_tests.rs#L140) |
| 读数 / Readouts | `BatteryHistory` 保留采样缺口，`Progress` 跟随进度，`Quotas` 覆盖合成额度行的渲染和命中。Battery gaps remain visible. Progress follows changes. Sample quota rows are rendered and hit-tested. | [电量 / Battery](../src/fly_island/battery.rs#L181) · [进度 / Progress](../src/fly_island/motion_tests.rs#L153) · [额度 / Quotas](../src/fly_island/motion_tests.rs#L417) |
| 材质与辅助偏好 / Material and accessibility | 玻璃先合成，整体透明度只应用一次。减少动态效果和高对比度直接落位。Glass blends before content. Overall opacity applies once. Reduced motion and high contrast settle immediately. | [玻璃 / Glass](../src/flyout/island_fx/composite.rs#L669) · [偏好 / Preferences](../src/island/strip/motion_tests.rs#L124) · [明暗切换 / Theme contrast](../src/island/strip/surface.rs#L321) |
| 点击位置 / Hit testing | 底部尚不可见的行不接受点击，辅助功能边界同步裁切。用户点到刚出现的提醒时，进入新提醒。Faded rows stay out of pointer and accessibility bounds. A new alert takes over the capsule click. | [淡出边界 / Fade threshold](../src/flyout/island_fx/tests.rs#L256) · [新提醒 / New alert](../src/island/presentation.rs#L578) |
| 内容交接 / Content handoff | 曲名离开后才显示播放状态。切入审批页时可见性判定包含正文淡入，收起时抹去请求内容。The track title clears the status label. Approval visibility includes page entry. Closing clears request details. | [顶栏 / Strip](../src/island/strip/motion_tests.rs#L313) · [进入 / Entry](../src/fly_island/motion_tests.rs#L503) · [退出 / Exit](../src/flyout/island_fx/tests.rs#L357) |
| 背景更新 / Background updates | 尺寸变化先复用无字背景。晚到的旧请求不能覆盖当前材质。A resize reuses the text-free background. A stale response cannot replace the current material. | [尺寸 / Resize](../src/flyout/island_fx/tests.rs#L226) · [迟到结果 / Stale response](../src/flyout/island_fx/material.rs#L216) |

## 页面专项 / Feature checks by page

页面名沿用 Rust 枚举。每个链接只支持相邻的检查项。Page names match the Rust enum. Each link covers the behavior it names.

| 页面 / Pages | 已通过的专项检查 / Focused evidence | 仍需实机核对 / Live check still needed |
| --- | --- | --- |
| `Home` | [工具格与活动卡区分 / Tile and activity identity](../src/fly_island/motion_tests.rs#L168) · [排序后焦点 / Focus after reordering](../src/fly_island.rs#L1686) | 多显示器与实际焦点切换 / Physical monitors and app focus |
| `Settings` · `Wizard` | [跳过后设置入口 / Settings after skip](../src/island/settings.rs#L876) · [全屏保留草稿 / Full-screen draft](../src/island/runtime.rs#L597) · [手动重开返回路径 / Manual setup return](../src/island/runtime.rs#L622) | 实际升级与全屏切换 / Installed upgrade and full-screen changes |
| `Appearance` · `Permissions` | [材质选择与独立半透明 / Material and translucency](../src/island/settings.rs#L742) · [撤权不恢复子权限 / Revocation of dependent access](../src/island/settings.rs#L911) | 系统主题与权限弹窗 / Windows themes and consent prompts |
| `Shortcuts` · `Diagnostics` · `Search` | [旧热键消息失效 / Stale hotkeys](../src/island/shortcuts.rs#L255) · [诊断脱敏 / Redaction](../src/island/diagnostics.rs#L115) · [搜索不授权 / Search grants no access](../src/island/settings.rs#L919) | 实际热键冲突及输入法 / Shortcut conflicts and IME input |
| `Music` | [切歌后旧控件失效 / Stale track commands](../src/island/media.rs#L461) · [裁切与歌词降级 / Cropped titles and lyrics](../src/island/strip/motion_tests.rs#L220) · [撤权清旧文本 / Clear revoked text](../src/island/strip/motion_tests.rs#L258) | 真实播放器、曲库及拖动 / Live players, library and seeking |
| `Agents` · `Approvals` · `Quotas` | [取消来源请求 / Source cancellation](../src/island/agents.rs#L655) · [审批时限与防误触 / Approval deadline and arming](../src/island/agents.rs#L767) · [余额单位 / Balance units](../src/island/agents/quota.rs#L583) | 客户端钩子、账号额度 / Client hooks and account quotas |
| `Notifications` · `Mail` | [关闭正文预览 / Preview revocation](../src/island/notifications.rs#L610) · [跳转复核 / Handoff validation](../src/island/notifications/telegram.rs#L429) · [核对发信草稿 / Draft confirmation](../src/island/mail.rs#L699) | 通知授权、聊天客户端与测试邮箱 / Consent, messaging clients and test mailboxes |
| `Translate` · `Notes` | [迟到译文 / Late translations](../src/island/translate.rs#L885) · [并发编辑与空文件 / Concurrent edits and empty files](../src/island/tools/markdown.rs#L679) | 联网服务与外部编辑器 / Online services and external editors |
| `Calendar` · `Tasks` | [日历所选日期 / Calendar selection](../src/island/calendar.rs#L629) · [待办跨页排序 / Task ordering across pages](../src/island/tools/agenda.rs#L1095) | 真实跨日使用与睡眠恢复 / Overnight use and wake |
| `Weather` · `Countdown` · `Focus` | [预报缺值 / Missing forecast data](../src/island/calendar/weather.rs#L625) · [午休计时 / Lunch interval](../src/island/calendar/schedule.rs#L285) · [护眼延期 / Break deferral](../src/island/system.rs#L912) | 在线天气与多屏休息提示 / Live weather and multi-monitor reminders |
| `Shelf` · `Clipboard` · `Links` | [内存拖放 / In-memory drag and drop](../src/island/tools/transfer.rs#L430) · [历史恢复授权 / History restore consent](../src/island/tools/recover.rs#L484) · [网址校验 / URL validation](../src/island/tools/organizer.rs#L606) | 资源管理器拖放、系统剪贴板、浏览器启动 / Explorer drops, system clipboard and browser launch |
| `Capture` · `Devices` | [标注撤销 / Undo markup](../src/island/system/image.rs#L472) · [裁剪范围 / Trim range](../src/island/system/media.rs#L634) · [低电提醒条件 / Battery alerts](../src/island/system/devices.rs#L850) | 真实桌面、音频和无线硬件 / Desktop, audio and wireless hardware |
| `Storage` · `Topmost` | [重命名重试 / Rename retry](../src/island/system/storage.rs#L986) · [窗口归属 / Window ownership](../src/island/system/topmost/native.rs#L250) · [边框恢复 / Border restoration](../src/island/system/topmost/border.rs#L88) | 移动盘和第三方窗口 / Removable drives and third-party windows |
