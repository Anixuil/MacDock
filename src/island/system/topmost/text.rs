use crate::i18n::Lang;

pub(crate) fn translation(s: &str, lang: Lang) -> Option<&'static str> {
    let (zh, id) = match s {
        "Highlight pinned window borders" => ("高亮置顶窗口边框", "Sorot tepi jendela tersemat"),
        "Play a sound when pinning or unpinning" => (
            "置顶或取消置顶时播放提示音",
            "Putar suara saat menyematkan atau melepas sematan",
        ),
        "Excluded apps" => ("已排除的应用", "Aplikasi yang dikecualikan"),
        "Exclude this app" => ("排除此应用", "Kecualikan aplikasi ini"),
        "Allow pinning" => ("允许置顶", "Izinkan penyematan"),
        "This app is excluded from pinning." => (
            "此应用已排除，无法置顶。",
            "Aplikasi ini dikecualikan dari penyematan.",
        ),
        "Windows has not removed this pin yet. Try again." => (
            "Windows 尚未取消此窗口的置顶，请再试一次。",
            "Windows belum melepas sematan ini. Coba lagi.",
        ),
        "This window is already on top. WinDock will leave it unchanged." => (
            "窗口已由其他程序置顶，WinDock 不会更改。",
            "Jendela ini sudah selalu di atas. WinDock akan membiarkannya.",
        ),
        "Only the executable name is saved. Apps with the same name share this rule." => (
            "只保存程序文件名，所有同名程序共用这条规则。",
            "Hanya nama berkas program yang disimpan. Aturan ini berlaku untuk semua program bernama sama.",
        ),
        "Exclude this app and remove its WinDock pins?" => (
            "要排除此应用，并取消 WinDock 对它的置顶吗？",
            "Kecualikan aplikasi ini dan lepas semua sematan WinDock pada aplikasi ini?",
        ),
        "Return to a visible window before pinning." => (
            "请先退出全屏或还原窗口，再尝试置顶。",
            "Keluar dari layar penuh atau pulihkan jendela sebelum menyematkannya.",
        ),
        "Border hidden while minimized, maximized or full screen." => (
            "窗口最小化、最大化或全屏时暂时隐藏边框。",
            "Tepi disembunyikan saat jendela diminimalkan, dimaksimalkan, atau dalam layar penuh.",
        ),
        "This app controls its own border. Its settings are unchanged." => (
            "此应用使用自定义边框，已保留原样。",
            "Aplikasi ini mengatur tepinya sendiri. Pengaturannya tidak diubah.",
        ),
        "Windows does not expose an editable border for this window." => (
            "Windows 未提供此窗口可安全修改的边框。",
            "Windows tidak menyediakan tepi yang dapat diubah dengan aman untuk jendela ini.",
        ),
        "Could not restore the border. WinDock will retry." => (
            "暂时无法还原边框，WinDock 将重试。",
            "Tepi belum dapat dipulihkan. WinDock akan mencoba lagi.",
        ),
        "Remove an excluded app before adding another." => (
            "请先移除一项排除规则，再添加应用。",
            "Hapus satu pengecualian sebelum menambahkan aplikasi lain.",
        ),
        _ => return None,
    };
    match lang {
        Lang::ZhCn => Some(zh),
        Lang::Id => Some(id),
        Lang::En => None,
    }
}
