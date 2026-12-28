use crate::i18n::Lang;

pub(crate) fn translation(s: &str, lang: Lang) -> Option<&'static str> {
    let (zh, id) = match s {
        "WeChat" => ("微信", "WeChat"),
        "DingTalk" => ("钉钉", "DingTalk"),
        "Feishu" => ("飞书", "Feishu"),
        "WeCom" => ("企业微信", "WeCom"),
        "Other applications" => ("其他应用", "Aplikasi lain"),
        "Notifications" => ("通知", "Pemberitahuan"),
        "New notification" => ("有新提醒", "Pemberitahuan baru"),
        "{} unread notifications" => ("{} 条未读通知", "{} pemberitahuan belum dibaca"),
        "{} notifications" => ("{} 条通知", "{} pemberitahuan"),
        "{} seconds" => ("{} 秒", "{} detik"),
        "{} ago" => ("{}前", "{} lalu"),
        "Now" => ("刚刚", "Baru saja"),
        "Settings" => ("设置", "Pengaturan"),
        "Search" => ("搜索", "Cari"),
        "Mark seen" => ("标为已看", "Tandai dilihat"),
        "Dismiss all" => ("全部忽略", "Abaikan semua"),
        "Dismiss notification" => ("忽略这条通知", "Abaikan pemberitahuan"),
        "Several windows match. Choose the app window manually." => ("找到多个匹配窗口，请手动选择应用窗口。", "Ada beberapa jendela yang cocok. Pilih jendela aplikasi secara manual."),
        "Could not open the app. Try again." => ("无法打开应用，请重试。", "Aplikasi tidak dapat dibuka. Coba lagi."),
        "All" => ("全部", "Semua"),
        "Unread" => ("未读", "Belum dibaca"),
        "Filtered" => ("已过滤", "Disaring"),
        "Search notifications" => ("搜索通知", "Cari pemberitahuan"),
        "Clear search" => ("清空搜索", "Hapus pencarian"),
        "Back to all applications" => ("返回所有应用", "Kembali ke semua aplikasi"),
        "Back to notifications" => ("返回通知列表", "Kembali ke pemberitahuan"),
        "No notifications here yet" => ("暂无通知", "Belum ada pemberitahuan"),
        "No matching notifications" => ("没有匹配的通知", "Tidak ada pemberitahuan yang cocok"),
        "Notification no longer available" => ("此通知已不可用", "Pemberitahuan tidak tersedia lagi"),
        "Opening the original app…" => ("正在打开原应用…", "Membuka aplikasi asal…"),
        "Open app" => ("打开应用", "Buka aplikasi"),
        "Open public chat" => ("打开公开会话", "Buka obrolan publik"),
        "Open this public chat in Telegram?" => ("在 Telegram 中打开这个公开会话？", "Buka obrolan publik ini di Telegram?"),
        "Check the username from the notification title. The sender is unverified. No message will be sent." => (
            "请核对通知标题中的用户名。发送者身份未经验证。不会发送消息。",
            "Periksa nama pengguna dari judul pemberitahuan. Identitas pengirim belum diverifikasi. Tidak ada pesan yang akan dikirim.",
        ),
        "No complete public username is available. Open Telegram to find this conversation." => (
            "没有可用的完整公开用户名。请打开 Telegram 查找会话。",
            "Nama pengguna publik lengkap tidak tersedia. Buka Telegram untuk menemukan percakapan ini.",
        ),
        "Could not open the public chat. Open Telegram instead." => (
            "无法打开公开会话，请打开 Telegram 查找。",
            "Obrolan publik tidak dapat dibuka. Buka Telegram untuk mencarinya.",
        ),
        "Remove from island" => ("从灵动岛移除", "Hapus dari pulau"),
        "Rules for this app" => ("此应用的规则", "Aturan untuk aplikasi ini"),
        "The source window is no longer available" => {
            ("找不到原应用窗口", "Jendela asal tidak tersedia lagi")
        }
        "Open the original app from its tray icon" => (
            "请从系统托盘打开原应用",
            "Buka aplikasi asal dari ikon baki sistem",
        ),
        "This app requested attention. Open it to read the message." => (
            "此应用有新提醒，请打开应用查看消息。",
            "Aplikasi ini meminta perhatian. Buka untuk membaca pesan.",
        ),
        "Message content is unavailable. Only new notifications can include text." => (
            "此通知没有可显示的正文。开启预览后仅新通知会包含正文。",
            "Isi pesan tidak tersedia. Hanya pemberitahuan baru yang dapat memuat teks.",
        ),
        "Windows notifications" => ("Windows 通知", "Pemberitahuan Windows"),
        "Connect Windows to receive new notifications here." => (
            "连接 Windows 后即可在这里接收新通知。",
            "Hubungkan Windows untuk menerima pemberitahuan baru di sini.",
        ),
        "Waiting for Windows permission…" => ("等待 Windows 授权…", "Menunggu izin Windows…"),
        "Connecting to Windows notifications…" => {
            ("正在连接 Windows 通知…", "Menghubungkan pemberitahuan Windows…")
        }
        "Connected. Only new notifications are shown." => (
            "已连接，仅显示新通知。",
            "Terhubung. Hanya pemberitahuan baru yang ditampilkan.",
        ),
        "Windows has not granted access. Review notification access in Windows Settings." => (
            "尚未获得 Windows 授权，请在 Windows 设置中检查通知访问权限。",
            "Izin belum diberikan. Tinjau akses pemberitahuan di Pengaturan Windows.",
        ),
        "Notification access needs a supported Windows installation and app identity." => (
            "当前安装方式可能缺少 Windows 通知访问所需的应用包标识。",
            "Akses pemberitahuan memerlukan instalasi Windows dan identitas aplikasi yang didukung.",
        ),
        "Windows notifications are temporarily unavailable. Try again." => (
            "暂时无法读取 Windows 通知，请重试。",
            "Pemberitahuan Windows tidak tersedia sementara. Coba lagi.",
        ),
        "Choose Windows notification access or app activity alerts in Features and access." => (
            "请在“功能与权限”中选择 Windows 通知访问或应用提醒。",
            "Pilih akses pemberitahuan Windows atau pemberitahuan aktivitas di Fitur dan izin.",
        ),
        "Features and access" => ("功能与权限", "Fitur dan izin"),
        "Request access" => ("请求授权", "Minta izin"),
        "Windows Settings" => ("Windows 设置", "Pengaturan Windows"),
        "Disconnect" => ("断开连接", "Putuskan"),
        "Refresh" => ("刷新", "Segarkan"),
        "Retry" => ("重试", "Coba lagi"),
        "Back" => ("返回", "Kembali"),
        "Cancel" => ("取消", "Batal"),
        "Save" => ("保存", "Simpan"),
        "App rules" => ("应用规则", "Aturan aplikasi"),
        "Choose apps, keywords and alert sounds" => (
            "选择应用、关键词和通知声音",
            "Pilih aplikasi, kata kunci, dan suara",
        ),
        "Message previews are allowed for selected apps." => (
            "已允许预览所选应用的消息。",
            "Pratinjau pesan diizinkan untuk aplikasi terpilih.",
        ),
        "Previews are hidden. Keyword filters need message access." => (
            "正文已隐藏。使用关键词过滤需开启消息预览。",
            "Pratinjau disembunyikan. Filter kata kunci memerlukan akses pesan.",
        ),
        "Activity alerts" => ("应用提醒", "Pemberitahuan aktivitas"),
        "Choose messaging apps" => ("选择消息应用", "Pilih aplikasi pesan"),
        "Taskbar flashes show the app name only." => (
            "任务栏闪烁时仅提示应用名称。",
            "Saat bilah tugas berkedip, hanya nama aplikasi yang ditampilkan.",
        ),
        "Notification sound" => ("通知声音", "Suara pemberitahuan"),
        "Capsule preview" => ("胶囊预览方式", "Pratinjau kapsul"),
        "On hover" => ("悬停预览", "Saat disorot"),
        "Immediately" => ("直接预览", "Langsung"),
        "Icon and count" => ("仅图标和数量", "Ikon dan jumlah"),
        "Notifications and mail share this setting. Existing permissions still apply." => (
            "通知和邮件共用此设置，摘要只显示已授权的内容。",
            "Pengaturan ini berlaku untuk pemberitahuan dan email sesuai izin yang ada.",
        ),
        "Preview duration" => ("预览时长", "Durasi pratinjau"),
        "Local notification history" => ("本地通知历史", "Riwayat pemberitahuan lokal"),
        "Up to 200 Windows notifications are encrypted on this computer. Chat alerts stay in memory." => (
            "本机最多加密保存 200 条 Windows 通知，聊天应用提醒仅保留在内存中。",
            "Hingga 200 pemberitahuan Windows disimpan terenkripsi. Pemberitahuan obrolan hanya di memori.",
        ),
        "History is paused. You can clear previously saved notifications below." => (
            "已暂停保存历史，可在下方清除之前保存的通知。",
            "Riwayat dijeda. Anda dapat menghapus pemberitahuan yang tersimpan di bawah.",
        ),
        "Could not access saved notifications. Existing history was kept." => (
            "无法访问已保存的通知，原有记录已保留。",
            "Gagal mengakses pemberitahuan tersimpan. Riwayat lama dipertahankan.",
        ),
        "Local notifications cleared" => ("已清除本地通知", "Pemberitahuan lokal dihapus"),
        "Could not clear saved notifications" => {
            ("无法清除已保存的通知", "Gagal menghapus pemberitahuan tersimpan")
        }
        "Clearing history…" => ("正在清除历史…", "Menghapus riwayat…"),
        "Clear local notifications" => ("清除本地通知", "Hapus pemberitahuan lokal"),
        "Clear local notifications and saved history? Windows and the original apps are unchanged." => (
            "清除本地通知和已保存的历史？Windows 和原应用中的消息不受影响。",
            "Hapus pemberitahuan lokal dan riwayat tersimpan? Windows dan aplikasi asal tidak berubah.",
        ),
        "Clear filtered notifications" => ("清除已过滤通知", "Hapus pemberitahuan tersaring"),
        "Remove all filtered notifications from WinDock?" => (
            "从 WinDock 移除所有已过滤的通知？",
            "Hapus semua pemberitahuan tersaring dari WinDock?",
        ),
        "Apps appear here after they send a Windows notification." => (
            "应用发送 Windows 通知后会出现在这里。",
            "Aplikasi akan muncul setelah mengirim pemberitahuan Windows.",
        ),
        "Find an app" => ("查找应用", "Cari aplikasi"),
        "Receiving" => ("接收中", "Aktif"),
        "Not receiving" => ("已停用", "Nonaktif"),
        "Receive notifications" => ("接收通知", "Terima pemberitahuan"),
        "Message access" => ("消息访问", "Akses pesan"),
        "Enable message previews to use keyword filters." => (
            "开启消息预览后可按关键词过滤。",
            "Aktifkan pratinjau pesan untuk memfilter kata kunci.",
        ),
        "Only show matches" => ("仅显示匹配项", "Hanya tampilkan yang cocok"),
        "Mute matches" => ("过滤匹配项", "Bisukan yang cocok"),
        "No keywords" => ("未设置关键词", "Tanpa kata kunci"),
        "Reset rule" => ("重置规则", "Atur ulang"),
        "Enter one keyword per line. Muted matches take precedence." => (
            "每行一个关键词。优先过滤命中静音规则的通知。",
            "Satu kata kunci per baris. Aturan bisukan didahulukan.",
        ),
        _ => return None,
    };
    match lang {
        Lang::ZhCn => Some(zh),
        Lang::Id => Some(id),
        _ => None,
    }
}
