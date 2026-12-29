# Using Dynamic Island in the MacDock menu bar

[简体中文](dynamic-island.zh-CN.md) · [Verification](dynamic-island-validation.md) · [Back to the README](../README.md)

Click the island in the middle of the menu bar to see **all unread notifications**. When it’s idle, hover to check the temperature or click the short line or weather icon to open the **Current weather** card. If you haven’t set up weather yet, the panel shows how to enable it and choose a location.

Click outside the panel to collapse it. The app icon and unread count stay visible until you handle the notifications. Clicking the island no longer pins the clock. Select **···** to open the tools list.

Icons appear when the computer disconnects from the network or its battery runs low. They disappear when the condition clears. An unknown or limited connection does not trigger a disconnect warning. The battery icon follows your reminder settings and threshold in **Devices**. It stays hidden on external power or when there is no battery.

![Unread notifications and current weather using sample data in dark mode at 150% display scaling](island-preview/unread-weather.png)

## First setup

1. The wizard appears when the menu bar is visible on the first normal launch after installation or upgrade. You can also open the top-left menu and choose **Dock Settings… → Menu Bar → Island settings**. If there is no menu bar, run `macdock.exe --settings` from the program folder, turn on **Menu bar** and restart the Dock.
2. The setup wizard lets you preview the appearance, choose features and review access. Try selecting just **Playback controls**, then click **Enable island**. Windows notification access, email accounts and AI hooks have separate connection steps.
3. Play a song in an app that supports Windows media controls. Use the playback button in the capsule to pause or resume. Click the track title to open the player. Turn on **Keep paused media visible** if you want the track to stay in the capsule while paused.

Choose **Skip** to discard changes made in the wizard and keep your previous settings. On first setup, skipping leaves the island off and dismisses the startup prompt. To return later, choose **Island settings → Run setup again**. Existing connections stay active while you repeat setup. The new choices take effect when you finish.

## Check the weather on the island

1. In **Island settings → Appearance → When idle**, select **Line**.
2. In **Island settings → Features and access**, turn on **Online weather**.
3. Open **··· → World clock and weather**. Choose **Use current location** or enter a city, then turn on **Show weather on the island**.

Hover over the line or move keyboard focus to the island to see the weather icon and temperature. The capsule also shows the conditions when there’s room. The icon reflects day or night at the selected location.

Move the pointer or keyboard focus away to return the idle capsule to a line. Unread notifications take priority over weather.

[Weather capsules with sample data at 200% scaling](island-preview/weather-strip.png) · [Day, night, rain and snow cards with sample data at 125% scaling](island-preview/weather-panels.png)

Click the capsule to see the location, current temperature, today’s high and low, feels-like temperature, humidity, wind speed and precipitation. Choose **Forecast and settings** for the 15-day forecast, location settings and world clocks.

Once you’ve selected a location, the capsule displays `--°C` until a reading is available. If a refresh fails, the card shows the last reading for that location with a note that it’s from an earlier update. Select **Retry** to check again.

## Open and organize tools

Select **···** to see all tools, open settings or search. Right-click **Mail** to move it to the first position, or drag any tool to a new position. Choosing a preset under **Island settings → Appearance → Tool order** replaces your custom order. Press `Esc` to close the list. It stays closed the next time you expand the capsule.

Select the magnifying glass in the tools list or in Island settings, or press `Ctrl+F` with the main panel focused. Type a tool name or a settings keyword. Selecting a result opens the corresponding page and leaves permission switches unchanged. This shortcut is unavailable in the wizard, separate windows and text fields.

## Opening the panel and using the keyboard

| Action | Result |
| --- | --- |
| Click the notification icon or preview | Open all unread notifications, regardless of your last filter, search or app group. Opening the list keeps them unread. |
| Click the idle island | Show the current weather or weather setup. |
| Click an activity | Open its details. Live approvals take priority. A mail alert opens the message in **Mail**. |
| Select **···** | Open the tools list. Press `Esc` to close it. |
| Right-click the capsule | Open Island settings. **Appearance** controls the idle state, width, colors, panel material, motion and tool order. |
| Scroll on the capsule | Cycle through tools. |
| Press `Tab`, `Shift+Tab` or the arrow keys in the panel | Move between controls. Use `Enter` or Space to activate the focused control. |
| Press `Shift` and an arrow key with a tool focused in the list | Left and Right move it one position. Up and Down move it to the same column in the adjacent row, when that position exists. |
| Press `Enter` in a text field | Save a single line. Use `Ctrl+Enter` for multiline text and `Esc` to cancel editing. |
| Click outside | Collapse the main panel. Unread reminders stay visible. By default, the idle island returns to a short line. A separate window can stay open. |
| Press `Esc` | Back out of a tool’s details, filters or settings, then go back one page. At the top level, close the panel. |

Assign shortcuts in **Island settings → Keyboard shortcuts**. Leave a field empty to remove its binding. If a combination is taken, try another. Before choosing **Hidden** for the idle state, consider assigning a shortcut to **Open tools**.

While music plays, the capsule shows the track title or synced lyrics. Unread notifications can take the place of the track until you handle them. Running tasks in Codex and other AI tools stay in the session list. If enabled, an alert for a session awaiting input or finishing a task can also briefly replace the track. If an activity opens a tool directly, select **···** near the top right of the panel to see the other tools.

Under **Island settings → Appearance → Panel behavior**, you can turn off wheel switching, enable **Open tools first when clicking an activity**, or close the tools list and player five seconds after the pointer leaves. Automatic collapse leaves approvals, setup and separate windows alone. Turning off playback controls releases transport shortcuts and keeps the saved key combinations.

In Clipboard or Translate, choose **Open in a separate window**. Drag the title bar to move the window. Use the pin to toggle **Always on top** and **Change window width** to cycle through three sizes. The two tools share the last position, width and pin setting.

Open **Island settings → Island diagnostics** to check the version, display scale, menu bar entry, number of registered shortcuts and Windows package identity status. **Copy status** puts only those five lines on the clipboard. The report excludes messages, accounts, paths and key combinations. WinDock does not send it automatically.

## Panel motion and Liquid Glass

**Opening and closing.** The capsule expands and contracts horizontally in the menu bar. When the menus need more room, the capsule shortens its text, moves aside or temporarily hides. The tools list and activity details open below it.

**Music.** By default, clicking the track title opens the player. The artwork and title move into the player card and return to the capsule when you close it. Progress updates leave the card in place.

Changing tracks ends the previous transition. Hidden or unavailable artwork stays out of the transition. A truncated title or a line of lyrics does not move into the title position.

**Tools.** When you open a tool, its name moves into the page header. Going back restores focus to that tool and brings it into view. If the tool is offscreen, the menu bar is hidden or space is limited, the panel can switch directly to its final layout.

**Setup and permissions.** When a full-screen app temporarily hides the menu bar, setup keeps your selections and resumes at the same step when the bar returns. Turning off synced lyrics, artwork or previews removes that content from the transition immediately.

Right-click the capsule and open **Island settings → Appearance**.

| Option | How it works |
| --- | --- |
| Capsule appearance | **Automatic** follows the Windows app color mode. Choose **Dark** or **Light** to set it independently. |
| Panel material | The default, **Follow WinDock**, uses the Liquid Glass effect from Control Center. You can choose **Classic**, **Frosted** or **Liquid Glass** manually. Upgrading keeps an explicit choice. |
| Translucent capsule | This switch defaults to off for Classic and on for the other materials. Turn it off for stronger contrast in the menu bar while keeping the panel material. |
| Reduce island motion | Turn this on to go straight to the final state. WinDock’s global **Reduce motion** setting also applies. Windows high contrast uses system colors and a solid background and disables transitions. |

## AI sessions and approvals

Turn on **Read local AI sessions** under **Features and access**. By default, WinDock reads local activity from Claude Code, Codex, DeepSeek Harness and WorkBuddy. Under **AI sessions → Sources**, choose the tools to monitor, the alerts you want and whether to show session titles in the menu bar. The list covers the last two hours. Clicking a session tries to return to the conversation or application. You may need to select it yourself if several windows match or the client has no direct link.

- **A waiting status alone cannot authorize an action.** Approval buttons appear only for a live request from Claude Code or Codex. Handle other pending items in the original tool. Marking a session seen stops the reminder. Archiving hides that turn.
- **Ordinary alerts** appear for about five seconds and leave keyboard focus in the current app. A background session can trigger an alert after about three seconds of waiting or six seconds in the completed state. Failures can trigger an immediate alert. Ordinary alerts leave the current page alone while you have the panel open manually, are typing, have the session in the foreground or are using Do Not Disturb.
- **To connect approvals**, switch on **Enable approval connections** in **Features and access**. Under **AI sessions → Approvals**, choose **Install or repair** for the tool, confirm and restart it. In Codex, review and trust the new hooks with `/hooks`. [Cloud-orchestrated Codex sessions](https://learn.chatgpt.com/docs/hooks#hooks-with-cloud-orchestration) do not run these local command hooks. [Claude Code permission policies](https://code.claude.com/docs/en/hooks#permissionrequest) can also affect delivery.
- **Live approvals** take priority over ordinary alerts. Background requests can open a card automatically. The island waits while you edit text in the panel. Requests appear one at a time. Each new card ignores decisions for about half a second. Review the tool and action before allowing, denying or returning to the original tool. Longer requests require confirmation of the full action before approval. Pressing `Esc` closes the card and leaves the request pending in the capsule.
- **Each request has a 120-second limit** starting when it enters the queue. Opening, closing and page transitions never extend that limit. Buttons stay in place as the countdown updates. An action on an old card cannot apply to a new request. The original tool takes over when the limit expires, full-screen Do Not Disturb is active, the menu bar is unavailable or WinDock exits. If the session is already in the foreground, respond in the original tool.
- **Approval shortcuts** require **Keyboard shortcuts → Approval shortcuts while focused**. With the card focused, use `Ctrl+Shift+Y` to allow once, `Ctrl+Shift+N` to deny or `Ctrl+Shift+T` to return to the tool. An automatic card leaves keyboard focus in the app where you were typing.
- **Claude Code questions** let you select or type answers. Complete every question and click **Submit answers**. Of the three approval shortcuts, only `Ctrl+Shift+T` applies to questions. Allow and Deny cannot submit answers.

**Usage and quotas** combines available provider information with existing usage statistics. **AI usage in the menu bar** is a separate Dock setting. DeepSeek, Z Code, MiniMax and compatible New API relays support a key you enter for balance checks. Verify the destination hostname in the confirmation prompt. Local sessions and online credits are independent for services such as WorkBuddy. Check the original service when a balance is unavailable.

## Notifications and mail

The icon identifies the app that sent the **latest unread notification**. The number covers **all apps** in the island’s unread list. When you handle the latest item, the icon switches to the next most recent unread source. The current app keeps keyboard focus when a notification arrives. Windows banners follow your system settings.

If a notification arrives while you’re checking the weather, click its icon to open the unread list. When an approval or recording appears alongside an unread icon, click the icon for notifications or the activity title for its controls. The icon and count take priority when space is tight.

| Unread notifications | What stays in the menu bar |
| --- | --- |
| Two from QQ, followed by one from WeChat | WeChat icon and `3` |
| Two from QQ, followed by a WeChat taskbar flash with no known count | WeChat icon and `2+` |
| Only a WeChat taskbar flash | WeChat icon and a dot |

**Click a notification in the list** to view it. The island marks only that item as seen. Opening a group leaves its notifications unread. Choosing **Open app** from the item keeps the app’s other reminders intact, even if the window comes to the foreground.

WinDock can restore a minimized window or recall WeChat from the tray. If several WeChat accounts match, choose the intended one in the tray. Opening a particular conversation depends on the app.

**Open or switch to the app yourself** to clear that app’s existing reminders in the island. WinDock keeps reminders from other apps, new arrivals and items it can’t reliably match to the active app or account. These changes affect only the island. Windows Notification Center and the original app manage their own read status.

Choose [Notifications → Settings → Capsule preview](island-preview/capsule-settings.png) to set one mode for both notifications and mail. The change takes effect immediately and persists across restarts. Content permissions, app rules and history settings stay unchanged.

| Preview mode | What appears when a message arrives |
| --- | --- |
| On hover (default) | The source and count appear first. A permitted one-line summary appears after about 150 ms of hovering, or immediately on keyboard focus. |
| Immediately | A one-line summary appears as soon as the message arrives if permitted. |
| Icon and count | Only the app icon and count appear. Hovering or focusing keeps the text hidden. |

A hidden or auto-hidden Dock stays out of the way. If the Dock is visible and **Notification badges** is on, the icon shows a static number or dot. A dot means the app requested attention. The number comes from the window title or Windows notifications and may differ from the unread count in the app.

**Windows notifications** require two steps. Enable **Windows notification access** in **Features and access**, then choose **Notifications → Request access** and respond to Windows. Existing notifications are skipped when the listener connects.

Under **Notifications → Settings**, select QQ, Telegram and other apps. **App rules** lists apps after they send a Windows notification. Set keywords and sounds there. Keyword filters require **Show message previews**. **Save notification history** controls local retention separately.

**WeChat, DingTalk, Feishu and WeCom** have separate activity alerts. A taskbar flash identifies the app. Repeated flashes don’t tell WinDock the number of messages. For sender and message previews, turn on **Show message previews** in **Features and access** and enable **Receive notifications** for that app under **Notifications → Settings → App rules**. The capsule can show only the title and text the app sends to Windows. Some portable installations lack the [app declaration or permission required by the Windows listener](https://learn.microsoft.com/en-us/windows/apps/develop/notifications/app-notifications/notification-listener). Separate activity alerts can still work.

- **Preview duration** controls only how long a notification summary can appear. The default is five seconds. Choose **Notifications → Settings → Preview duration** to set it from 3 to 30 seconds. Hover to pause the timer. Moving away resumes it. When the preview ends, the unread icon and count or dot remain.
- **Dismiss all** in **Notifications** applies to the current filter, search and app group, including matching items in collapsed groups. For example, open the WeChat group first to dismiss only its alerts. Dismissing leaves saved history, Windows notifications, Dock badges and the original app’s unread status unchanged. Notification previews have no **×** button.

Opening a Telegram notification marks just that item as seen in the island. With message previews enabled, **Open public chat** appears when the original notification title is exactly a public `@username`. Review the username first. After confirmation, WinDock checks the notification and permission again before requesting the [Telegram public username link](https://core.telegram.org/api/links#public-username-links). Otherwise use **Open app**. WinDock never infers a conversation from the message body.

**Mail** requires IMAP and an app authorization code from your provider. Enable email accounts, then open **Mail → Add account**. You can connect up to five accounts. Incoming mail defaults to IMAP over TLS on port 993. Outgoing mail uses SMTP over TLS on port 465. Providers that require a web-only sign-in may be incompatible.

Turn on **Preview sender and subject** on the mail accounts page to allow these details in the capsule. Mail previews last five seconds. Click a mail alert to open that message in **Mail** or click **×** to dismiss the alert. Either action leaves the message’s read status unchanged. You choose when to save an attachment, load a remote image, mark mail read or send a message. Loading a remote image contacts the image server.

You can write and reply in plain text. Choose **Review and send** to check the recipients, CC, subject and each page of the body. Sending requires **Send entire message** and confirmation. Use webmail to forward mail, send attachments or download attachments over 25 MiB. Unsent drafts stay in memory until you quit. If delivery is uncertain, check webmail before sending again to avoid duplicates.

## Other tools

| Tool | How to use it |
| --- | --- |
| Now playing | Switch players and show artwork. Progress is read-only when the player does not allow seeking. Browser media has its own switch. Enable **Show synced lyrics** to display the current line in the capsule. |
| Synced lyrics | A manually selected LRC or TTML file takes priority until the track changes. Otherwise, WinDock looks for a matching file in your Music folder. If no local lyrics are available, WinDock automatically sends the song title and artist to [LRCLIB](https://lrclib.net/) while music plays. It checks duration locally and skips online searches for browsers and videos. If no timed lyrics match, the capsule shows the track title. Local files can be up to 512 KiB. Choose **Reload lyrics** after editing a file or adjust the offset in milliseconds. |
| Tasks and notes | Pick a date in Calendar and open **To-do list** to schedule a task, reminder or countdown. Pick a folder and enable **Export daily tasks and notes** to save Markdown files. Reading edits back from files in WinDock format requires a separate switch. WinDock does not overwrite a missing or empty synced file automatically. Finish any external edits before confirming **Restore local day** under **Markdown sync**. |
| File shelf | Drop in a file or folder to keep its path. Removing a reference leaves the original in place. Dragging out copies by default. Select items and confirm **Move on next drag** to request a move of the originals on the next drag. Check the result in the destination app. |
| Clipboard | Enable text history separately from images and file paths. Search, favorite, annotate or clear saved items. Pausing recording keeps existing items. |
| Translate | Enable **Online translation**. Typing, getting a selection or importing text from the clipboard or a screenshot only fills the source field. Check the service and click **Translate** to send the text. If you select Google without a Google Cloud key, choose **Open Google Translate** and confirm. The text may remain in browser history. |
| Capture | Select a region to annotate, pin, recognize text or record. [Windows OCR](https://learn.microsoft.com/en-us/uwp/api/windows.media.ocr) runs locally and depends on package identity and available languages. Use **Apply to screenshot** to put a translation back on the original screenshot while it is still open for editing. Choose system audio and microphone separately. Protected content may be unavailable. |
| Devices and external storage | **Choose devices** manages visibility and low battery alerts separately. Controllers with discrete levels show those levels. XInput preferences follow the connection slot. **Keep 24 hours of computer battery history** records only time, charge and power source after you opt in. The chart shows gaps in sampling. Turning this switch off prompts to clear the history. Wait for Windows to confirm ejection before unplugging. Deleting files from removable drives can bypass the Recycle Bin. |
| World clock and weather | Choose a location, check the forecast or add up to five time zones. [Open-Meteo](https://open-meteo.com/) receives city searches and forecast coordinates. Automatic refresh uses your Windows location rounded to two decimal places. Select **Stop using location** to turn it off. |
| Calendar and workday countdown | Under **Calendar**, enable **Calendar marks** to select mainland China holidays and adjusted working days for **2025–2027**. Manually marked working days and days off take priority. Mark dates in other years yourself. You can also adjust your work schedule, lunch break and payday. |
| Eye care | Defer or end a break. Even when reminders appear on every monitor, your Windows account stays unlocked. |
| Quick links and Always on top | Links open in your default browser. Focus the target app before opening **Always on top**. Up to 128 exclusions match executable filenames, so apps with the same filename share a rule. Border highlights and sounds default to off. Existing custom borders are preserved. When quitting, the island requests removal of its own pins only. Windows may reject a change. |

## Quitting during a recording or file operation

Choosing **Quit Dock** stops an active recording. WinDock waits for the encoder to finish and for file operations already in progress in External storage to end. Let the save finish and wait for Windows to confirm ejection before unplugging a drive.

WinDock also waits for active writes to tasks, notes, clipboard history, notification history and local account settings. Confirmed operations to send mail, mark messages as read or save attachments continue. Cancelling a quit does not undo submitted actions. If you missed a delivery result when quitting, check with your provider before resending.

To cancel a quit you started, click **Saving… Click to stay open** in the menu bar while saving is in progress. If the menu bar is hidden or too narrow, a separate **Keep WinDock open** button appears after about 750 ms. It also appears if saving takes 8 seconds. With that button focused, `Enter` or `Esc` also cancels quitting.

Keeping WinDock open leaves the recording stopped and completed file changes in effect. You cannot cancel a system-initiated exit here.

## Data, disabling features and revoking access

Open `%APPDATA%\MacDock-Preview-V2\config.json` to find preferences in the `Island` section. Tool data lives in the `island` subfolder of that configuration directory.

- `island\organizer.json` contains tasks, notes, links and file paths. Exported Markdown and preference backups are also readable files. Keep private configuration folders out of public issue reports.
- Windows protects clipboard history, mailbox credentials, translation keys, manually connected AI keys and optional general notification history for the current user. Up to 200 general Windows notifications can be saved. Chat alerts stay in memory.
- **Pausing and clearing are separate actions.** Turn off a source under **Features and access** to stop new reads. Use the clipboard or notification settings to clear saved items. Clearing local notifications leaves the original apps and Windows unchanged. To revoke notification permission, choose **Notifications → Settings → Disconnect**, then withdraw permission in Windows Settings.
- **Recheck related switches when reconnecting.** Turning off AI sessions also disables approvals and their shortcuts. Turning off Windows notification access disables previews and history. Turning off clipboard history disables image and file recording.
- **Before uninstalling or resetting**, choose **Remove hooks** under **Approvals**, disconnect accounts in Mail and Usage, and remove translation keys in service settings. Revoke keys with their provider if you want to invalidate them. Resetting island preferences keeps saved files and notes.

When you disable a source or revoke preview access, its previous content stops appearing in transitions. When Mail or Translate is switched off, use **Manage saved mailboxes offline** or **Manage saved translation keys offline** in that tool to confirm removal of each local credential. Messages received while saving notification history was paused stay out of later saves.

Installing or removing hooks updates `hooks.json` in the current Codex profile or `settings.json` in the Claude Code profile. The default folders are `%USERPROFILE%\.codex` and `%USERPROFILE%\.claude`. Existing files are backed up alongside the originals as `hooks.json.windock-backup` or `settings.json.windock-backup`. Treat these backups as private because they can contain sensitive settings from the original file.

## Backup and migration

Choose **Island settings → Backup and migration → Export…** to save the appearance, tool order, shortcuts, separate window width and pin setting. This includes preferences such as full-screen Do Not Disturb, eye break intervals and the low battery threshold. Exports exclude window positions, accounts, permissions, sessions, mail, notifications, the capsule preview mode and clipboard history. Back up tasks and notes separately.

**Import…** accepts a local JSON file up to 4 MiB. Choose WinDock preferences or a compatible [Fly Island v3.7.1 configuration backup](https://github.com/flyl1u/fly-island/blob/v3.7.1/docs/config-transfer.md). A WinDock import includes saved shortcuts in the preference preview. For Fly Island backups, you can choose whether to include compatible global shortcuts and whether to merge available tasks, daily notes and local file references. Review the changes before confirming.

New WinDock backups preserve the color mode, material choice and capsule translucency setting. If the capsule followed the panel material at export time, importing restores that behavior and replaces any local override. Older partial backups leave omitted preferences alone. Review the preview to see whether the capsule will become translucent.

The merge keeps existing items. It skips duplicate tasks and paths, preserves notes on dates you already have and moves overdue unfinished tasks to today. Referenced files stay unopened and in place.

After confirmation, WinDock checks the shortcuts and writes `WinDock-Island-before-import.json` in its configuration directory. A shortcut conflict or failure to create this recovery point cancels the import. **Undo preference import** restores only the preferences. Merged items remain. If preferences were applied but the tool data could not be merged, check that the relevant tools are enabled before retrying.

If a tool reports that another program changed its file, choose **Show recovery copy** to inspect your unsaved changes before choosing **Load external version**. This copy is separate from the recovery point used for preference imports.

## Restoring Fly Island clipboard history

The preference import above skips clipboard history. To restore it separately, select **one local Fly Island 3.7.1 format 1 JSON backup** containing clipboard history. Network locations, cloud placeholders and redirected paths are unsupported. The original backup can contain private content.

1. Open **Clipboard → Options → Restore Fly Island history**. If clipboard recording is off, choose **Clipboard → View saved items → Restore Fly Island history**. You can restore text without turning on recording. Recording pauses during review.
2. The default is text only. To include eligible images and file lists, first enable **Keep clipboard history** and **Include images and files** in **Features and access**, then select **Include eligible images and files this time** for this restore.
3. Click **Choose backup** and confirm reading the selected file. WinDock reads the file and scans its JSON structure. Unless you selected the extra option, it skips image and file list entries without decoding, importing or displaying their contents.
4. Check the counts for new, duplicate and skipped entries. The preview omits clipboard contents. Choose **Review and add** and confirm again to save the new entries in local history, encrypted for your Windows account. Existing entries, favorites and remarks are preserved. Restoring leaves your settings, permissions and the Windows clipboard unchanged.

If the review expires after 3 minutes or you change clipboard permissions or capacity, start again and reselect the backup. You can cancel before the second confirmation without adding entries.

| Limit | What to check |
| --- | --- |
| Backup | Up to 256 MiB and 500 source entries. Each text entry can contain up to 1 MiB of UTF-8 text. Remarks can contain up to 80 characters. |
| Images | Only embedded static PNGs up to 10 MiB each, with at most 16,384 pixels per side and 33,554,432 pixels in total per image. |
| File lists | Up to 100 local paths per list. Lists containing network or executable references are skipped. Restoring a path leaves the file unopened and in place. |
| Merged history | Up to 48 MiB and the entry limit set under **Capacity**. The default is 75 entries, adjustable from 5 to 500. If the merge would exceed either limit, WinDock adds nothing and keeps your existing history. |

## Optional Windows package identity

The default build stays portable. The Windows [notification listener](https://learn.microsoft.com/en-us/windows/apps/develop/notifications/app-notifications/notification-listener) requires a capability in the package manifest and user consent. If Island diagnostics reports no package identity, supported desktop clients can still provide taskbar flash alerts independently. Repeating a consent request cannot add a missing capability.

Release maintainers can use Microsoft’s [packaging with external location](https://learn.microsoft.com/en-us/windows/apps/desktop/modernize/grant-identity-to-nonpackaged-apps) workflow.

1. For the intended release build process only, set `WINDOCK_ISLAND_PUBLISHER` to the signing certificate’s full public Subject. Never pass a private key, password or certificate file. The build embeds the matching identity in `macdock.exe` and reports the `OUT_DIR/island-identity` directory.
2. Pack that directory with MakeAppx from the Windows SDK. The manifest declares [userNotificationListener](https://learn.microsoft.com/en-us/uwp/schemas/appxpackage/uapmanifestschema/element-uap3-capability). The executable stays in the external installation folder. Sign with a trusted publisher identity, verify both artifacts in the release process and associate the package with the actual directory during installation. The build script does not sign, register or request OS permissions.
3. Launch the registered version from its installation folder. Verify the identity in diagnostics before requesting notification access. Recheck it after updates and unregister it during uninstall. Keep unsigned test packages out of distribution.

## Implementation and credits

WinDock draws and manages the island in Rust using native Windows APIs. It runs with `macdock.exe`. No separate Fly Island installation, Tauri, Node.js or WebView2 frontend is required. The tools are built in and do not load Fly Island plugin executables. Thanks to [Fly Island v3.7.1](https://github.com/flyl1u/fly-island/tree/v3.7.1) for the interaction design reference and its public [plugin specifications](https://github.com/flyl1u/fly-island/blob/v3.7.1/docs/plugins/specification.md).
