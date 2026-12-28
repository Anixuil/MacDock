//! String table used by the shared i18n fallback.
use crate::i18n::Lang;

pub(crate) fn translation(s: &str, lang: Lang) -> Option<&'static str> {
    let (zh, id) = match s {
        "Actual size" => ("原始大小", "Ukuran asli"),
        "Add frame" => ("添加一帧", "Tambah bingkai"),
        "All drives" => ("所有驱动器", "Semua drive"),
        "Arrow" => ("箭头", "Panah"),
        "Audio capture unavailable. Check the selected inputs." => (
            "无法录制音频，请检查选中的输入设备。",
            "Tidak dapat merekam audio. Periksa input yang dipilih.",
        ),
        "Audio controls unavailable" => ("音频控制不可用", "Kontrol audio tidak tersedia"),
        "Audio output" => ("音频输出", "Output audio"),
        "Back" => ("返回", "Kembali"),
        "Batteries" => ("设备电量", "Baterai"),
        "Battery empty" => ("电量耗尽", "Baterai habis"),
        "Medium battery level" => ("电量中等", "Baterai sedang"),
        "Battery full" => ("电量充足", "Baterai penuh"),
        "Battery history unavailable. Refresh to retry." => (
            "本机电量记录不可用，请点击刷新重试。",
            "Riwayat baterai tidak tersedia. Segarkan untuk mencoba lagi.",
        ),
        "Keep 24 hours of computer battery history" => (
            "保留近 24 小时的本机电量记录",
            "Simpan riwayat baterai komputer 24 jam",
        ),
        "Stop recording and clear computer battery history?" => (
            "停止记录并清空本机电量历史？",
            "Berhenti mencatat dan hapus riwayat baterai komputer?",
        ),
        "No computer battery reading available" => {
            ("暂时无法读取本机电池电量", "Data baterai komputer belum tersedia")
        }
        "Choose devices" => ("选择设备", "Pilih perangkat"),
        "Show battery" => ("显示电量", "Tampilkan baterai"),
        "Remind me" => ("低电量提醒", "Ingatkan saya"),
        "Reset choices" => ("重置选择", "Atur ulang pilihan"),
        "Reset all device display and reminder choices?" => (
            "重置所有设备的显示和提醒选项？",
            "Atur ulang tampilan dan pengingat untuk semua perangkat?",
        ),
        "Could not save device choices" => ("无法保存设备选择", "Gagal menyimpan pilihan perangkat"),
        "Enable low battery reminders to choose which devices can alert you." => (
            "开启低电量提醒后，可为每台设备单独设置提醒。",
            "Aktifkan pengingat baterai lemah untuk memilih perangkat yang dapat memberi peringatan.",
        ),
        "Blur" => ("模糊", "Buram"),
        "Break completed" => ("护眼休息结束", "Istirahat selesai"),
        "Break length (seconds)" => ("休息时长（秒）", "Durasi istirahat (detik)"),
        "Break now" => ("立即休息", "Istirahat sekarang"),
        "Cancel" => ("取消", "Batal"),
        "Cancelled" => ("已取消", "Dibatalkan"),
        "Capacity unavailable" => ("容量不可用", "Kapasitas tidak tersedia"),
        "Choose a different file for the clip" => ("请将剪辑保存为其他文件", "Pilih berkas lain untuk klip"),
        "Choose a valid file name" => ("请使用有效的文件名", "Masukkan nama berkas yang valid"),
        "Clip exported" => ("已导出剪辑", "Klip diekspor"),
        "Clip preview · Space to pause" => ("剪辑预览 · 空格暂停", "Pratinjau klip · Spasi untuk jeda"),
        "Close" => ("关闭", "Tutup"),
        "Close a pinned image first" => ("请先关闭一张贴图", "Tutup salah satu gambar sematan"),
        "Close editor" => ("关闭编辑器", "Tutup editor"),
        "Close pinned images" => ("关闭全部贴图", "Tutup semua sematan"),
        "Color" => ("颜色", "Warna"),
        "Computer" => ("本机", "Komputer"),
        "Copy" => ("复制", "Salin"),
        "Copy file" => ("复制文件", "Salin berkas"),
        "Copy text" => ("复制文字", "Salin teks"),
        "Could not encode the recording" => ("录屏编码失败", "Gagal mengodekan rekaman"),
        "Could not export this clip" => ("无法导出剪辑", "Tidak dapat mengekspor klip"),
        "Could not open the tool window" => ("无法打开工具窗口", "Tidak dapat membuka jendela alat"),
        "Could not save the screenshot" => ("截图保存失败", "Gagal menyimpan tangkapan layar"),
        "Could not start the selected tool" => ("无法启动所选工具", "Tidak dapat membuka alat yang dipilih"),
        "Could not update the clipboard" => ("无法更新剪贴板", "Tidak dapat memperbarui papan klip"),
        "Crop a narrower selection for text recognition" => (
            "请缩小选区宽度后再识别文字",
            "Persempit area untuk mengenali teks",
        ),
        "Current output" => ("当前输出", "Output saat ini"),
        "Delete…" => ("删除…", "Hapus…"),
        "Drag to draw · Ctrl+Z undo · Ctrl+C copy · Ctrl+S save" => (
            "拖动标注 · Ctrl+Z 撤销 · Ctrl+C 复制 · Ctrl+S 保存",
            "Seret untuk menggambar · Ctrl+Z urungkan · Ctrl+C salin · Ctrl+S simpan",
        ),
        "Drag to select a recording area · Enter for full screen · Esc to cancel" => (
            "拖动选择录制区域 · Enter 选择全屏 · Esc 取消",
            "Seret area rekaman · Enter untuk layar penuh · Esc batal",
        ),
        "Drag to select an area · Enter for full screen · Esc to cancel" => (
            "拖动选择区域 · Enter 选择全屏 · Esc 取消",
            "Seret area · Enter untuk layar penuh · Esc batal",
        ),
        "Drive connected" => ("驱动器已连接", "Drive terhubung"),
        "Drive disconnected" => ("驱动器已断开", "Drive terputus"),
        "Edit screenshot" => ("编辑截图", "Edit tangkapan layar"),
        "Edit the image in the screenshot window." => (
            "请在截图窗口中编辑图像。",
            "Edit gambar di jendela tangkapan layar.",
        ),
        "Eject requested. Wait for Windows to confirm." => (
            "已请求弹出，请等待 Windows 确认。",
            "Permintaan dikeluarkan. Tunggu konfirmasi Windows.",
        ),
        "Eject this drive?" => ("要弹出这个驱动器吗？", "Keluarkan drive ini?"),
        "Eject…" => ("弹出…", "Keluarkan…"),
        "Ellipse" => ("椭圆", "Elips"),
        "Enable to read connected devices and choose an audio output." => (
            "开启后可读取已连接设备的电量并选择音频输出。",
            "Aktifkan untuk membaca baterai perangkat dan memilih output audio.",
        ),
        "End (seconds)" => ("结束（秒）", "Akhir (detik)"),
        "End break" => ("结束休息", "Akhiri istirahat"),
        "Enter a valid time range" => ("请输入有效的时间范围", "Masukkan rentang waktu yang valid"),
        "Enter a value between" => ("请输入范围内的数值", "Masukkan nilai dalam rentang"),
        "Explorer" => ("资源管理器", "Explorer"),
        "Export clip" => ("导出剪辑", "Ekspor klip"),
        "Export creates a new file and keeps the original." => (
            "剪辑将另存为新文件，保留原始录屏。",
            "Klip disimpan sebagai berkas baru. Rekaman asli tetap ada.",
        ),
        "Exporting clip" => ("正在导出剪辑", "Mengekspor klip"),
        "Eye break" => ("护眼休息", "Istirahat mata"),
        "Eye care reminders" => ("护眼提醒", "Pengingat istirahat mata"),
        "File copied" => ("文件已复制", "Berkas disalin"),
        "Files copied" => ("文件复制完成", "Berkas sudah disalin"),
        "Finish the current capture first" => ("请先结束当前采集", "Selesaikan pengambilan saat ini"),
        "Focus an app window before using this tool." => (
            "请先切换到需要置顶的应用窗口。",
            "Aktifkan dahulu jendela aplikasi yang akan disematkan.",
        ),
        "Folder" => ("文件夹", "Folder"),
        "Frame added" => ("已添加一帧", "Bingkai ditambahkan"),
        "GIF ≤ 15 s" => ("GIF ≤ 15 秒", "GIF ≤ 15 dtk"),
        "Image copied" => ("图片已复制", "Gambar disalin"),
        "In 5 min" => ("5 分钟后", "5 menit lagi"),
        "Insert" => ("插入", "Sisipkan"),
        "Join" => ("拼接", "Gabungkan"),
        "Keep on top" => ("窗口置顶", "Selalu di atas"),
        "Last frame removed" => ("已移除上一帧", "Bingkai terakhir dihapus"),
        "Last saved file" => ("最近保存的文件", "Berkas terakhir disimpan"),
        "Low battery" => ("低电量", "Baterai lemah"),
        "Low battery reminders" => ("低电量提醒", "Pengingat baterai lemah"),
        "MP4 · up to 1920 × 1080 · GIF clips up to 15 seconds" => (
            "MP4 · 最高 1920 × 1080 · GIF 最长 15 秒",
            "MP4 · maks. 1920 × 1080 · GIF hingga 15 detik",
        ),
        "Microphone only" => ("仅麦克风", "Mikrofon saja"),
        "Next" => ("下一页", "Berikutnya"),
        "Next break" => ("距离下次休息", "Istirahat berikutnya"),
        "No audio outputs found" => ("未找到音频输出", "Tidak ada output audio"),
        "No external drives connected" => ("未连接外接存储设备", "Tidak ada drive eksternal"),
        "No reliable overlap. Scroll back a little." => (
            "未找到可靠的重叠区域，请往回滚动一点。",
            "Bagian bertumpuk tidak cocok. Gulir sedikit ke atas.",
        ),
        "No text found in this selection" => ("选区内未识别到文字", "Tidak ada teks di area ini"),
        "No visible files" => ("没有可见文件", "Tidak ada berkas yang terlihat"),
        "No wireless battery data yet" => ("暂无无线设备电量数据", "Data baterai nirkabel belum tersedia"),
        "Notify below" => ("低电量提醒阈值", "Ambang pengingat"),
        "Notify when a drive connects" => ("连接驱动器时提醒", "Beri tahu saat drive terhubung"),
        "Open folder" => ("打开文件夹", "Buka folder"),
        "Paste files" => ("粘贴文件", "Tempel berkas"),
        "Pause" => ("暂停", "Jeda"),
        "Paused" => ("已暂停", "Dijeda"),
        "Pen" => ("画笔", "Pena"),
        "Pin" => ("贴图", "Sematkan"),
        "Pinned screenshot" => ("截图贴图", "Tangkapan tersemat"),
        "Pinned windows" => ("已置顶窗口", "Jendela tersemat"),
        "Pixelate" => ("马赛克", "Pikselasi"),
        "Preview" => ("预览", "Pratinjau"),
        "Preview, trim or export GIF" => ("预览、剪辑或导出 GIF", "Pratinjau, potong, atau ekspor GIF"),
        "Previous" => ("上一页", "Sebelumnya"),
        "Read device battery levels" => ("读取设备电量", "Baca baterai perangkat"),
        "Read text" => ("提取文字", "Baca teks"),
        "Recognized text" => ("识别结果", "Teks dikenali"),
        "Recognizing text" => ("正在识别文字", "Mengenali teks"),
        "Record microphone" => ("录制麦克风", "Rekam mikrofon"),
        "Record system audio" => ("录制系统声音", "Rekam audio sistem"),
        "Recording" => ("正在录屏", "Merekam"),
        "Recording options" => ("录制选项", "Opsi rekaman"),
        "Recording saved" => ("录屏已保存", "Rekaman disimpan"),
        "Rectangle" => ("矩形", "Persegi"),
        "Redo" => ("重做", "Ulangi"),
        "Refresh" => ("刷新", "Segarkan"),
        "Relax your eyes and look into the distance." => {
            ("放松双眼，看看远处。", "Rilekskan mata dan pandang ke kejauhan.")
        }
        "Reminder deferred" => ("已延后提醒", "Pengingat ditunda"),
        "Remove from top" => ("取消置顶", "Lepas sematan"),
        "Removed" => ("已移除", "Dihapus"),
        "Rename" => ("重命名", "Ganti nama"),
        "Renamed" => ("已重命名", "Nama diubah"),
        "Resume" => ("继续", "Lanjutkan"),
        "Save PNG" => ("保存 PNG", "Simpan PNG"),
        "Saving recording…" => ("正在保存录屏…", "Menyimpan rekaman…"),
        "Screen capture" => ("屏幕采集", "Pengambilan layar"),
        "Screen recording" => ("录屏", "Rekam layar"),
        "Screenshot" => ("截图", "Tangkapan layar"),
        "Screenshot saved" => ("截图已保存", "Tangkapan layar disimpan"),
        "Scroll capture" => ("长截图", "Gulir layar"),
        "Scroll down, then add a frame" => ("向下滚动后添加一帧", "Gulir ke bawah, lalu tambahkan bingkai"),
        "Scroll the same window by less than a page." => (
            "在同一窗口向下滚动，保留部分上一屏内容。",
            "Gulir kurang dari satu halaman di jendela yang sama.",
        ),
        "Select a drive and copy up to 256 files" => (
            "请选择驱动器，单次最多复制 256 项",
            "Pilih drive dan salin hingga 256 berkas",
        ),
        "Select a larger recording area" => ("请选择更大的录制区域", "Pilih area rekaman yang lebih besar"),
        "Select an area and start recording in the toolbar." => (
            "请选择区域，然后在工具栏点击开始录制。",
            "Pilih area lalu mulai rekaman dari bilah alat.",
        ),
        "Select an area to annotate, pin, read text or join scrolling frames." => (
            "选区后可标注、贴图、提取文字或拼接长截图。",
            "Pilih area untuk menandai, menyematkan, membaca teks atau menggabungkan tangkapan gulir.",
        ),
        "Select at most 15 seconds for a GIF" => (
            "导出 GIF 请选择不超过 15 秒的片段",
            "Pilih maksimal 15 detik untuk GIF",
        ),
        "Selection exceeds the image size limit" => {
            ("选区超出图片尺寸限制", "Area melebihi batas ukuran gambar")
        }
        "Show file" => ("显示文件", "Lihat berkas"),
        "Show mouse pointer" => ("显示鼠标指针", "Tampilkan penunjuk tetikus"),
        "Show on every display" => ("在所有显示器上提醒", "Tampilkan di semua layar"),
        "Showing up to 2,048 items. Use Explorer for the rest." => (
            "最多显示 2,048 项，其余内容请在资源管理器中查看。",
            "Hingga 2.048 item ditampilkan. Gunakan Explorer untuk sisanya.",
        ),
        "Sound settings" => ("声音设置", "Pengaturan suara"),
        "Start (seconds)" => ("开始（秒）", "Awal (detik)"),
        "Start recording" => ("开始录制", "Mulai merekam"),
        "Stop and save" => ("停止并保存", "Henti dan simpan"),
        "Storage operation failed" => ("存储设备操作失败", "Operasi penyimpanan gagal"),
        "Stroke" => ("粗细", "Ketebalan"),
        "System audio and microphone" => ("系统声音和麦克风", "Audio sistem dan mikrofon"),
        "System audio only" => ("仅系统声音", "Audio sistem saja"),
        "Take regular screen breaks without locking the computer." => (
            "定时休息，电脑不会锁定。",
            "Istirahat berkala tanpa mengunci komputer.",
        ),
        "Text" => ("文字", "Teks"),
        "Text annotation" => ("文字标注", "Anotasi teks"),
        "Text recognition unavailable" => (
            "无法识别文字，请检查系统 OCR 组件和语言包",
            "Pengenalan teks tidak tersedia. Periksa OCR dan paket bahasa.",
        ),
        "The clip editor is already open" => ("剪辑窗口已打开", "Editor klip sudah terbuka"),
        "The display layout changed" => ("显示器布局已变化", "Tata letak layar berubah"),
        "The drive or file changed. Refresh and try again." => (
            "驱动器或文件已变化，请刷新后重试。",
            "Drive atau berkas berubah. Segarkan lalu coba lagi.",
        ),
        "The image has reached its limit. Join it now." => (
            "已达到图片尺寸上限，请先完成拼接。",
            "Gambar mencapai batas. Gabungkan sekarang.",
        ),
        "The recording controls cannot be hidden from capture" => (
            "无法从画面中隐藏录屏控制条",
            "Kontrol rekaman tidak dapat disembunyikan",
        ),
        "The scrolling image is already joined" => ("这张长截图已完成拼接", "Gambar sudah digabungkan"),
        "The window could not be changed" => (
            "无法更改窗口置顶状态",
            "Status sematan jendela tidak dapat diubah",
        ),
        "This area could not be recorded" => ("无法录制这个区域", "Area ini tidak dapat direkam"),
        "This frame has not changed" => ("画面没有变化", "Bingkai tidak berubah"),
        "To shelf" => ("放入中转站", "Ke rak berkas"),
        "Translate" => ("翻译", "Terjemahkan"),
        "Trim recording" => ("剪辑录屏", "Potong rekaman"),
        "Unable to capture this area" => ("无法采集这个区域", "Area ini tidak dapat diambil"),
        "Undo" => ("撤销", "Urungkan"),
        "Undo annotations before scrolling" => {
            ("请先撤销标注再开始拼接", "Urungkan anotasi sebelum menggulir")
        }
        "Unpin all" => ("全部取消置顶", "Lepas semua"),
        "Up" => ("上一级", "Naik"),
        "Use this output" => ("设为当前输出", "Gunakan output ini"),
        "Video only" => ("仅视频", "Video saja"),
        "Video preview unavailable" => ("无法预览视频", "Pratinjau video tidak tersedia"),
        "Volume" => ("音量", "Volume"),
        "Window" => ("窗口", "Jendela"),
        "Window pinned" => ("窗口已置顶", "Jendela disematkan"),
        "Window unavailable" => ("窗口已不可用", "Jendela tidak tersedia"),
        "Window unpinned" => ("已取消窗口置顶", "Sematan jendela dilepas"),
        "Windows Media Foundation is unavailable" => (
            "Windows Media Foundation 不可用",
            "Windows Media Foundation tidak tersedia",
        ),
        "Windows could not eject this drive. Close files and retry." => (
            "Windows 无法弹出此驱动器，请关闭使用中的文件后重试。",
            "Windows gagal mengeluarkan drive. Tutup berkas lalu coba lagi.",
        ),
        "Work interval (minutes)" => ("工作间隔（分钟）", "Selang kerja (menit)"),
        "Working…" => ("处理中…", "Memproses…"),
        "frames" => ("帧", "bingkai"),
        "free" => ("可用", "tersedia"),
        "30 fps instead of 15 fps" => ("以 30 帧录制（默认 15 帧）", "Rekam pada 30 fps (default 15 fps)"),
        "Copy files to this folder?" => ("要将文件复制到此文件夹吗？", "Salin berkas ke folder ini?"),
        "Delete this item? Removable drives may bypass the Recycle Bin." => (
            "确定删除此项目吗？移动设备上的文件可能直接永久删除。",
            "Hapus item ini? Drive lepas-pasang mungkin melewati Keranjang Sampah.",
        ),
        "Return to screenshot" => ("返回截图", "Kembali ke tangkapan"),
        "Click a window or drag · W snap · M magnifier · Enter full screen · Esc cancel" => (
            "点击窗口或拖动选区 · W 吸附 · M 放大镜 · Enter 全屏 · Esc 取消",
            "Klik jendela atau seret · W jepret · M kaca pembesar · Enter layar penuh · Esc batal",
        ),
        "Select recording area" => ("选择录制区域", "Pilih area rekaman"),
        "Select screenshot area" => ("选择截图区域", "Pilih area tangkapan"),
        "Auto scroll" => ("自动滚动", "Gulir otomatis"),
        "Auto scroll stopped" => ("自动滚动已停止", "Gulir otomatis berhenti"),
        "Auto scroll interrupted. Review the last frame." => (
            "自动滚动已中断，请检查最后一帧。",
            "Gulir terputus. Periksa bingkai terakhir.",
        ),
        "Use Add frame when capture exclusion is unavailable" => (
            "当前无法排除工具栏，请手动添加帧。",
            "Kontrol tidak dapat disembunyikan. Tambahkan bingkai manual.",
        ),
        "Keep the original window visible and the selection centre unobstructed." => (
            "请让原窗口保持可见，并移开挡住选区中心的窗口。",
            "Tampilkan jendela awal dan jangan tutupi tengah area.",
        ),
        "Scrolling · click Stop or press Esc" => (
            "正在滚动 · 点击停止或按 Esc",
            "Menggulir · klik Berhenti atau tekan Esc",
        ),
        "Stop" => ("停止", "Berhenti"),
        "Too much text. Select a smaller area." => (
            "文字过多，请缩小选区。",
            "Teks terlalu panjang. Pilih area lebih kecil.",
        ),
        "Text does not fit. Use fewer lines or edit the text." => (
            "文字超出选区，请减少行数或编辑内容。",
            "Teks tidak muat. Kurangi baris atau edit teks.",
        ),
        "Keep the same line count to switch lines." => (
            "请保持行数不变再逐行切换。",
            "Pertahankan jumlah baris agar dapat beralih.",
        ),
        "Previous line" => ("上一行", "Baris sebelumnya"),
        "Next line" => ("下一行", "Baris berikutnya"),
        "All lines" => ("全部文字", "Semua baris"),
        "Line" => ("行", "Baris"),
        "Place on image" => ("放回截图", "Tempel ke gambar"),
        "Click a line to inspect and edit it" => (
            "点击预览中的文字行可定位并编辑",
            "Klik baris untuk memeriksa dan mengedit",
        ),
        "Text action completed" => ("文字处理已完成", "Teks diproses"),
        "Choose a new file name. Existing files are never replaced." => (
            "请另选新文件名，不会覆盖已有文件。",
            "Pilih nama baru. Berkas lama tidak akan diganti.",
        ),
        "Saved separately. Open Last saved file for the new location." => (
            "已另存，请在「最近保存的文件」中查看新位置。",
            "Disimpan terpisah. Lihat lokasi baru di Berkas terakhir disimpan.",
        ),
        "Use the standard Bluetooth LE battery service" => {
            ("补读标准低功耗蓝牙电量", "Gunakan layanan baterai Bluetooth LE")
        }
        "Checking connected BLE devices…" => (
            "正在检查已连接的低功耗蓝牙设备…",
            "Memeriksa perangkat BLE terhubung…",
        ),
        "No BLE levels available. Refresh to check access." => (
            "暂无可读取的蓝牙电量，点击刷新可重新检查权限。",
            "Data BLE belum tersedia. Segarkan untuk memeriksa akses.",
        ),
        "Translation is paused in Do Not Disturb" => (
            "免打扰期间暂停截图翻译",
            "Terjemahan dijeda saat Jangan Ganggu aktif",
        ),
        "Recording interrupted. The completed portion was saved." => (
            "录制已中断，已保存完成的片段。",
            "Rekaman terhenti. Bagian yang selesai telah disimpan.",
        ),
        _ => return None,
    };
    match lang {
        Lang::ZhCn => Some(zh),
        Lang::Id => Some(id),
        Lang::En => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn battery_controls_have_english_chinese_and_indonesian_labels() {
        for label in [
            "Battery history unavailable. Refresh to retry.",
            "Keep 24 hours of computer battery history",
            "Stop recording and clear computer battery history?",
            "No computer battery reading available",
            "Choose devices",
            "Show battery",
            "Remind me",
            "Reset choices",
            "Reset all device display and reminder choices?",
            "Could not save device choices",
            "Enable low battery reminders to choose which devices can alert you.",
            "Low battery",
            "Battery empty",
            "Medium battery level",
            "Battery full",
        ] {
            assert_eq!(translation(label, Lang::En).unwrap_or(label), label);
            for lang in [Lang::ZhCn, Lang::Id] {
                let translated = translation(label, lang).unwrap_or_else(|| panic!("Missing {label}"));
                assert!(!translated.is_empty() && translated != label);
            }
        }
    }
}
