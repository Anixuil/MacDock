use crate::i18n::Lang;

pub(crate) fn translation(s: &str, lang: Lang) -> Option<&'static str> {
    let (zh, id) = match s {
        "Import island preferences" => ("导入灵动岛偏好", "Impor preferensi pulau"),
        "Include these global shortcuts? A conflict will cancel the import." => (
            "是否一并使用以下全局快捷键？如有冲突，将取消本次导入。",
            "Sertakan pintasan global ini? Konflik akan membatalkan impor.",
        ),
        "Also merge these tasks, notes and local file references?" => (
            "同时合并以下待办、每日笔记和本地文件引用吗？",
            "Gabungkan juga tugas, catatan dan rujukan berkas lokal berikut?",
        ),
        "Existing items are kept. Files are not copied or opened. Clipboard history is excluded." => (
            "保留已有项目。不会复制或打开文件，也不会导入剪贴板历史。",
            "Item lama dipertahankan. Berkas tidak disalin atau dibuka. Riwayat papan klip dikecualikan.",
        ),
        "There are no compatible changes to apply." => (
            "没有可应用的兼容变更。",
            "Tidak ada perubahan kompatibel untuk diterapkan.",
        ),
        "Restore the previous island preferences?" => (
            "恢复上一次导入前的灵动岛偏好？",
            "Pulihkan preferensi pulau sebelum impor terakhir?",
        ),
        "Apply the following island preferences?" => (
            "应用以下灵动岛偏好变更？",
            "Terapkan perubahan preferensi pulau berikut?",
        ),
        "Undo restores preferences only. Merged items remain." => (
            "撤销导入只恢复偏好设置，已合并的项目会保留。",
            "Pembatalan hanya mengembalikan preferensi. Item yang digabungkan dipertahankan.",
        ),
        "Skipped incompatible items" => ("已跳过不兼容项目", "Item tidak kompatibel dilewati"),
        "Accounts, approvals, permissions, notifications and clipboard history stay unchanged." => (
            "账号、审批、权限、通知和剪贴板历史均保持不变。",
            "Akun, persetujuan, izin, notifikasi, dan riwayat papan klip tidak berubah.",
        ),
        "File references" => ("文件引用", "Rujukan berkas"),
        "Daily notes" => ("每日笔记", "Catatan harian"),
        "Maximum width" => ("最大宽度", "Lebar maksimum"),
        "Idle appearance" => ("空闲外观", "Tampilan siaga"),
        "Short line" => ("短线", "Garis pendek"),
        "Capsule" => ("胶囊", "Kapsul"),
        "Hidden" => ("隐藏", "Tersembunyi"),
        "Activity order" => ("活动顺序", "Urutan aktivitas"),
        "Accent color" => ("强调色", "Warna aksen"),
        "Low battery threshold" => ("低电量阈值", "Ambang baterai lemah"),
        "Open island" => ("打开灵动岛", "Buka pulau"),
        "Previous track" => ("上一首", "Lagu sebelumnya"),
        "Next track" => ("下一首", "Lagu berikutnya"),
        "Shortcut" => ("快捷键", "Pintasan"),
        "Not assigned" => ("未分配", "Belum ditetapkan"),
        "Default" => ("默认", "Bawaan"),
        "On" => ("开启", "Aktif"),
        "Off" => ("关闭", "Nonaktif"),
        "Home tool order" => ("首页工具顺序", "Urutan alat beranda"),
        "Keep detached windows on top" => ("独立窗口置顶", "Jendela terpisah selalu di atas"),
        "Detached window width" => ("独立窗口宽度", "Lebar jendela terpisah"),
        "Use preset order" => ("沿用预设顺序", "Ikuti urutan bawaan"),
        _ => return None,
    };
    match lang {
        Lang::En => None,
        Lang::ZhCn => Some(zh),
        Lang::Id => Some(id),
    }
}
