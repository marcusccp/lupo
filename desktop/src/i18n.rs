//! The app's text in each language. English is the key, so the code still reads normally:
//! `t("paste link")` gives that text in the current language.

use std::{
    collections::HashMap,
    fmt::Display,
    hash::{BuildHasherDefault, Hasher},
    sync::{
        LazyLock,
        atomic::{AtomicUsize, Ordering},
    },
};

/// Each language's own name, in the column order of TEXT.
pub const LANGUAGES: [&str; 7] = ["english", "español", "tiếng việt", "日本語", "deutsch", "中文", "русский"];

static CURRENT: AtomicUsize = AtomicUsize::new(0);

pub fn set(language: &str) {
    CURRENT.store(LANGUAGES.iter().position(|l| *l == language).unwrap_or(0), Ordering::Relaxed);
}

/// The text in the current language. Anything not in the table (video titles, yt-dlp's own
/// error lines, names like "chrome" or "mp4") comes back unchanged.
pub fn t(english: &str) -> &str {
    lookup(CURRENT.load(Ordering::Relaxed), english)
}

/// `t`, then each `{}` is filled with the next argument.
pub fn tf(english: &str, args: &[&dyn Display]) -> String {
    fill(t(english), args)
}

struct FnvHasher(u64);

impl Default for FnvHasher {
    fn default() -> Self {
        Self(0xcbf29ce484222325)
    }
}

impl Hasher for FnvHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 ^= u64::from(b);
            self.0 = self.0.wrapping_mul(0x100000001b3);
        }
    }
}

fn lookup(language: usize, english: &str) -> &str {
    static INDEX: LazyLock<HashMap<&'static str, usize, BuildHasherDefault<FnvHasher>>> =
        LazyLock::new(|| {
            let mut map = HashMap::with_capacity_and_hasher(TEXT.len(), BuildHasherDefault::default());
            for (ix, row) in TEXT.iter().enumerate() {
                map.insert(row[0], ix);
            }
            map
        });
    INDEX.get(english).map_or(english, |&ix| TEXT[ix][language])
}

fn fill(text: &str, args: &[&dyn Display]) -> String {
    let mut parts = text.split("{}");
    let mut out = parts.next().unwrap_or_default().to_string();
    for (i, part) in parts.enumerate() {
        out += &args.get(i).map_or(String::new(), |a| a.to_string());
        out += part;
    }
    out
}

/// english, español, tiếng việt, 日本語, deutsch, 中文, русский
const TEXT: &[[&str; 7]] = &[
    // toolbar and title bar
    ["paste link", "pegar enlace", "dán liên kết", "リンクを貼り付け", "Link einfügen", "粘贴链接", "вставить ссылку"],
    ["smart mode: paste link downloads right away with these settings, no dialog", "modo inteligente: pegar enlace descarga al instante con estos ajustes, sin ventana", "chế độ thông minh: dán liên kết là tải ngay với thiết lập này, không hỏi lại", "スマートモード：リンクを貼り付けると、この設定ですぐにダウンロードします", "Smart-Modus: Link einfügen lädt sofort mit diesen Einstellungen, ohne Dialog", "智能模式：粘贴链接后按当前设置直接下载，不弹出对话框", "умный режим: вставка ссылки сразу начинает загрузку с этими настройками"],
    ["download", "descargar", "tải", "ダウンロード", "Download", "下载", "скачать"],
    ["quality", "calidad", "chất lượng", "画質", "Qualität", "画质", "качество"],
    ["format", "formato", "định dạng", "形式", "Format", "格式", "формат"],
    ["save to", "guardar en", "lưu vào", "保存先", "Speichern in", "保存到", "в папку"],
    ["save here", "guardar aquí", "lưu vào đây", "ここに保存", "Hier speichern", "保存到这里", "сохранять сюда"],
    ["video", "video", "video", "動画", "Video", "视频", "видео"],
    ["audio", "audio", "âm thanh", "音声", "Audio", "音频", "аудио"],
    ["best", "mejor", "tốt nhất", "最高", "Beste", "最佳", "лучшее"],
    ["original", "original", "gốc", "オリジナル", "Original", "原始", "оригинал"],
    ["back to downloads", "volver a las descargas", "quay lại trang tải", "ダウンロードに戻る", "Zurück zu den Downloads", "返回下载列表", "назад к загрузкам"],
    ["settings", "ajustes", "cài đặt", "設定", "Einstellungen", "设置", "настройки"],
    // list
    ["all", "todo", "tất cả", "すべて", "Alle", "全部", "все"],
    ["playlists", "listas", "danh sách phát", "再生リスト", "Playlists", "播放列表", "плейлисты"],
    ["sort", "orden", "sắp xếp", "並び順", "Sortieren", "排序", "порядок"],
    ["newest", "recientes", "mới nhất", "新しい順", "Neueste", "最新", "новые"],
    ["oldest", "antiguos", "cũ nhất", "古い順", "Älteste", "最早", "старые"],
    ["title", "título", "tiêu đề", "タイトル", "Titel", "标题", "название"],
    ["size", "tamaño", "dung lượng", "サイズ", "Größe", "大小", "размер"],
    ["search", "buscar", "tìm kiếm", "検索", "Suchen", "搜索", "поиск"],
    ["{} item", "{} elemento", "{} mục", "{}件", "{} Eintrag", "{} 项", "всего: {}"],
    ["{} items", "{} elementos", "{} mục", "{}件", "{} Einträge", "{} 项", "всего: {}"],
    ["copy a link, then press paste link", "copia un enlace y pulsa pegar enlace", "sao chép liên kết rồi nhấn dán liên kết", "リンクをコピーして「リンクを貼り付け」を押してください", "Link kopieren und dann „Link einfügen“ drücken", "复制链接，然后点“粘贴链接”", "скопируйте ссылку и нажмите «вставить ссылку»"],
    ["nothing matches the search", "nada coincide con la búsqueda", "không có mục nào khớp", "一致する項目はありません", "Keine Treffer", "没有匹配的内容", "ничего не найдено"],
    ["paste a playlist link to download all of its videos", "pega el enlace de una lista para descargar todos sus videos", "dán liên kết danh sách phát để tải toàn bộ video", "再生リストのリンクを貼り付けると、すべての動画をダウンロードします", "Playlist-Link einfügen, um alle Videos zu laden", "粘贴播放列表链接即可下载其中全部视频", "вставьте ссылку на плейлист, чтобы скачать все видео"],
    // rows
    ["getting dependencies ready (first start takes a minute)…", "preparando las dependencias (el primer inicio tarda un minuto)…", "đang chuẩn bị thành phần cần thiết (lần đầu mất khoảng một phút)…", "必要なファイルを準備中（初回は1分ほどかかります）…", "Abhängigkeiten werden vorbereitet (der erste Start dauert eine Minute)…", "正在准备组件（首次启动约需一分钟）…", "готовим компоненты (первый запуск занимает около минуты)…"],
    ["waiting for a free slot", "esperando turno", "đang chờ đến lượt", "空きを待っています", "Wartet auf einen freien Platz", "等待空闲位置", "ждёт своей очереди"],
    ["starting…", "iniciando…", "đang bắt đầu…", "開始中…", "Startet…", "正在开始…", "запуск…"],
    ["{} of {}", "{} de {}", "{} / {}", "{} / {}", "{} von {}", "{} / {}", "{} из {}"],
    ["{}h {}m left", "quedan {} h {} min", "còn {} giờ {} phút", "残り{}時間{}分", "noch {} Std. {} Min.", "剩余 {} 小时 {} 分钟", "осталось {} ч {} мин"],
    ["{} min left", "quedan {} min", "còn {} phút", "残り{}分", "noch {} Min.", "剩余 {} 分钟", "осталось {} мин"],
    ["{}s left", "quedan {} s", "còn {} giây", "残り{}秒", "noch {} Sek.", "剩余 {} 秒", "осталось {} с"],
    ["file was moved or deleted", "el archivo se movió o se eliminó", "tệp đã bị chuyển đi hoặc xóa", "ファイルは移動または削除されました", "Datei wurde verschoben oder gelöscht", "文件已被移动或删除", "файл перемещён или удалён"],
    ["stopped", "detenido", "đã dừng", "停止しました", "Angehalten", "已停止", "остановлено"],
    ["paused", "en pausa", "đã tạm dừng", "一時停止中", "Pausiert", "已暂停", "на паузе"],
    ["stop", "detener", "dừng", "停止", "Stopp", "停止", "стоп"],
    ["open", "abrir", "mở", "開く", "Öffnen", "打开", "открыть"],
    ["try again", "reintentar", "thử lại", "再試行", "Erneut", "重试", "повторить"],
    ["resume", "reanudar", "tiếp tục", "再開", "Fortsetzen", "继续", "продолжить"],
    ["pause", "pausar", "tạm dừng", "一時停止", "Pause", "暂停", "пауза"],
    ["cancel", "cancelar", "hủy", "キャンセル", "Abbrechen", "取消", "отмена"],
    ["stop and save", "detener y guardar", "dừng và lưu", "停止して保存", "Stoppen und speichern", "停止并保存", "остановить и сохранить"],
    ["remove from list", "quitar de la lista", "xóa khỏi danh sách", "一覧から削除", "Aus Liste entfernen", "从列表中移除", "убрать из списка"],
    ["downloaded", "descargado", "đã tải xong", "ダウンロード完了", "Heruntergeladen", "下载完成", "скачано"],
    ["copy a video link first, then press paste link", "copia primero un enlace y luego pulsa pegar enlace", "hãy sao chép liên kết trước, rồi nhấn dán liên kết", "先に動画のリンクをコピーしてから「リンクを貼り付け」を押してください", "Kopiere zuerst einen Link und drücke dann „Link einfügen“", "请先复制视频链接，再点“粘贴链接”", "сначала скопируйте ссылку, затем нажмите «вставить ссылку»"],
    ["reading the playlist…", "leyendo la lista…", "đang đọc danh sách phát…", "再生リストを読み込み中…", "Playlist wird gelesen…", "正在读取播放列表…", "читаем плейлист…"],
    // tasks card
    ["tasks", "tareas", "tác vụ", "タスク", "Aufgaben", "任务", "задачи"],
    ["setting up lupo", "preparando lupo", "đang cài đặt lupo", "lupo をセットアップ中", "Lupo wird eingerichtet", "正在设置 lupo", "настраиваем lupo"],
    ["updating lupo", "actualizando lupo", "đang cập nhật lupo", "lupo を更新中", "Lupo wird aktualisiert", "正在更新 lupo", "обновляем lupo"],
    ["updating dependencies", "actualizando dependencias", "đang cập nhật thành phần", "必要なファイルを更新中", "Abhängigkeiten werden aktualisiert", "正在更新组件", "обновляем компоненты"],
    ["couldn't get the dependencies", "no se pudieron obtener las dependencias", "không tải được thành phần cần thiết", "必要なファイルを取得できませんでした", "Abhängigkeiten konnten nicht geladen werden", "无法获取所需组件", "не удалось получить зависимости"],
    ["couldn't update lupo", "no se pudo actualizar lupo", "không cập nhật được lupo", "lupo を更新できませんでした", "Lupo konnte nicht aktualisiert werden", "无法更新 lupo", "не удалось обновить lupo"],
    ["a new lupo is out", "hay un lupo nuevo", "đã có bản lupo mới", "新しい lupo があります", "Neue Lupo-Version verfügbar", "lupo 有新版本", "вышла новая версия lupo"],
    ["version {}: update it the way you installed it", "versión {}: actualízalo como lo instalaste", "phiên bản {}: cập nhật theo cách bạn đã cài", "バージョン {}：インストールした方法で更新してください", "Version {}: so aktualisieren, wie du sie installiert hast", "版本 {}：请按安装时的方式更新", "версия {}: обновите так же, как устанавливали"],
    ["completed! you may now use lupo!", "¡completado! ya puedes usar lupo", "hoàn tất! bạn có thể dùng lupo ngay!", "完了！lupo を使えるようになりました！", "Abgeschlossen! Du kannst Lupo jetzt benutzen!", "已完成！现在可以使用 lupo 了！", "готово! теперь можно пользоваться lupo!"],
    ["downloading {}", "descargando {}", "đang tải {}", "{} をダウンロード中", "{} wird geladen", "正在下载 {}", "загружаем {}"],
    ["downloading dependencies{}", "descargando dependencias{}", "đang tải thành phần cần thiết{}", "必要なファイルをダウンロード中{}", "Abhängigkeiten werden geladen{}", "正在下载组件{}", "загружаем компоненты{}"],
    ["installing dependencies{}", "instalando dependencias{}", "đang cài thành phần cần thiết{}", "必要なファイルをインストール中{}", "Abhängigkeiten werden installiert{}", "正在安装组件{}", "устанавливаем компоненты{}"],
    ["checking files", "comprobando archivos", "đang kiểm tra tệp", "ファイルを確認中", "Dateien werden geprüft", "正在检查文件", "проверяем файлы"],
    ["ready!", "¡listo!", "xong rồi!", "準備完了！", "Fertig!", "准备就绪！", "готово!"],
    // errors
    ["couldn't download {}", "no se pudo descargar {}", "không tải được {}", "{} をダウンロードできませんでした", "{} konnte nicht geladen werden", "无法下载 {}", "не удалось скачать {}"],
    ["couldn't unpack {}", "no se pudo descomprimir {}", "không giải nén được {}", "{} を展開できませんでした", "{} konnte nicht entpackt werden", "无法解压 {}", "не удалось распаковать {}"],
    ["{} not in the download", "{} no está en la descarga", "{} không có trong tệp tải về", "{} がダウンロードに含まれていません", "{} fehlt im Download", "下载内容中缺少 {}", "{} нет в загрузке"],
    ["no app folder", "no hay carpeta de la aplicación", "không có thư mục ứng dụng", "アプリのフォルダがありません", "Kein App-Ordner", "找不到应用文件夹", "нет папки приложения"],
    ["couldn't unpack the update", "no se pudo descomprimir la actualización", "không giải nén được bản cập nhật", "更新ファイルを展開できませんでした", "Update konnte nicht entpackt werden", "无法解压更新", "не удалось распаковать обновление"],
    ["the downloaded update doesn't run", "la actualización descargada no funciona", "bản cập nhật tải về không chạy được", "ダウンロードした更新を起動できません", "Das geladene Update startet nicht", "下载的更新无法运行", "загруженное обновление не запускается"],
    ["download failed", "la descarga falló", "tải thất bại", "ダウンロードに失敗しました", "Download fehlgeschlagen", "下载失败", "ошибка загрузки"],
    ["this video needs a sign-in. pick your browser in settings → advanced → sign-in cookies", "este video requiere iniciar sesión. elige tu navegador en ajustes → avanzado → cookies de sesión", "video này cần đăng nhập. chọn trình duyệt trong cài đặt → nâng cao → cookie đăng nhập", "この動画はログインが必要です。設定 → 詳細 → ログイン Cookie でブラウザを選んでください", "Für dieses Video ist eine Anmeldung nötig. Wähle deinen Browser unter Einstellungen → Erweitert → Anmelde-Cookies", "此视频需要登录。请在 设置 → 高级 → 登录 Cookie 中选择浏览器", "для этого видео нужен вход. выберите браузер: настройки → дополнительно → cookie для входа"],
    ["this site isn't supported", "este sitio no es compatible", "trang này chưa được hỗ trợ", "このサイトには対応していません", "Diese Seite wird nicht unterstützt", "不支持此网站", "этот сайт не поддерживается"],
    ["this video is private", "este video es privado", "video này ở chế độ riêng tư", "この動画は非公開です", "Dieses Video ist privat", "这是私密视频", "это приватное видео"],
    ["couldn't start the downloader. check your internet connection and restart lupo", "no se pudo iniciar el descargador. revisa tu conexión y reinicia lupo", "không khởi động được trình tải. kiểm tra mạng rồi mở lại lupo", "ダウンローダーを起動できません。接続を確認して lupo を再起動してください", "Der Downloader startet nicht. Internetverbindung prüfen und Lupo neu starten", "无法启动下载器。请检查网络连接并重启 lupo", "не удалось запустить загрузчик. проверьте интернет и перезапустите lupo"],
    ["check your internet connection and restart lupo", "revisa tu conexión a internet y reinicia lupo", "kiểm tra kết nối mạng rồi mở lại lupo", "インターネット接続を確認して lupo を再起動してください", "Prüfe deine Internetverbindung und starte Lupo neu", "请检查网络连接并重启 lupo", "проверьте интернет и перезапустите lupo"],
    ["no link copied", "no hay ningún enlace copiado", "chưa sao chép liên kết", "リンクがコピーされていません", "Kein Link kopiert", "还没有复制链接", "ссылка не скопирована"],
    // download dialog
    ["download playlist: {} of {}", "descargar lista: {} de {}", "tải danh sách phát: {}/{}", "再生リストをダウンロード：{}/{}", "Playlist laden: {} von {}", "下载播放列表：{}/{}", "скачать плейлист: {} из {}"],
    ["download audio", "descargar audio", "tải âm thanh", "音声をダウンロード", "Audio herunterladen", "下载音频", "скачать аудио"],
    ["download video", "descargar video", "tải video", "動画をダウンロード", "Video herunterladen", "下载视频", "скачать видео"],
    ["reading the link…", "leyendo el enlace…", "đang đọc liên kết…", "リンクを読み込み中…", "Link wird gelesen…", "正在读取链接…", "читаем ссылку…"],
    ["{} videos", "{} videos", "{} video", "{}本の動画", "{} Videos", "{} 个视频", "видео: {}"],
    ["select all", "seleccionar todo", "chọn tất cả", "すべて選択", "Alle auswählen", "全选", "выбрать все"],
    ["keeps the original audio stream, no conversion.", "conserva el audio original, sin convertir.", "giữ nguyên âm thanh gốc, không chuyển đổi.", "元の音声をそのまま保存します（変換なし）。", "Behält die originale Tonspur, ohne Umwandlung.", "保留原始音频，不做转换。", "сохраняет исходную дорожку без перекодирования."],
    ["converted to {} at {} kbps. the bitrate is in settings → downloads.", "se convierte a {} a {} kbps. la tasa se cambia en ajustes → descargas.", "chuyển sang {} ở {} kbps. đổi bitrate trong cài đặt → tải xuống.", "{} に {} kbps で変換します。ビットレートは 設定 → ダウンロード で変更できます。", "Wird in {} mit {} kbps umgewandelt. Die Bitrate steht unter Einstellungen → Downloads.", "转换为 {}（{} kbps）。比特率可在 设置 → 下载 中修改。", "преобразуется в {} с {} кбит/с. битрейт: настройки → загрузки."],
    ["this site lists no qualities; the best one is downloaded.", "este sitio no indica calidades; se descarga la mejor.", "trang này không liệt kê chất lượng; sẽ tải bản tốt nhất.", "このサイトは画質の一覧がないため、最高画質をダウンロードします。", "Diese Seite nennt keine Qualitäten; die beste wird geladen.", "该网站未列出画质，将下载最佳画质。", "сайт не показывает качества; скачивается лучшее."],
    ["download {} item", "descargar {} elemento", "tải {} mục", "{}件をダウンロード", "{} Eintrag laden", "下载 {} 项", "скачать: {}"],
    ["download {} items", "descargar {} elementos", "tải {} mục", "{}件をダウンロード", "{} Einträge laden", "下载 {} 项", "скачать: {}"],
    // settings: sections and choices
    ["general", "general", "chung", "一般", "Allgemein", "常规", "общие"],
    ["appearance", "apariencia", "giao diện", "外観", "Darstellung", "外观", "оформление"],
    ["downloads", "descargas", "tải xuống", "ダウンロード", "Downloads", "下载", "загрузки"],
    ["metadata", "metadatos", "siêu dữ liệu", "メタデータ", "Metadaten", "元数据", "метаданные"],
    ["advanced", "avanzado", "nâng cao", "詳細", "Erweitert", "高级", "ещё"],
    ["saving", "guardado", "lưu tệp", "保存", "Speichern", "文件保存", "сохранение"],
    ["naming & app", "nombres y aplicación", "tên tệp và ứng dụng", "ファイル名とアプリ", "Dateinamen und App", "命名与应用", "имена файлов и приложение"],
    ["theme & interface", "tema e interfaz", "chủ đề và giao diện", "テーマと表示", "Design und Oberfläche", "主题与界面", "тема и интерфейс"],
    ["interface", "interfaz", "hiển thị", "画面表示", "Oberfläche", "界面", "интерфейс"],
    ["light themes", "temas claros", "chủ đề sáng", "ライトテーマ", "Helle Designs", "浅色主题", "светлые темы"],
    ["dark themes", "temas oscuros", "chủ đề tối", "ダークテーマ", "Dunkle Designs", "深色主题", "тёмные темы"],
    ["file info", "información del archivo", "thông tin tệp", "ファイル情報", "Dateiinfo", "文件信息", "сведения о файле"],
    ["network & storage", "red y almacenamiento", "mạng và lưu trữ", "ネットワークとストレージ", "Netzwerk und Speicher", "网络与存储", "сеть и хранилище"],
    ["accounts & system", "cuentas y sistema", "tài khoản và hệ thống", "アカウントとシステム", "Konten und System", "账号与系统", "аккаунты и система"],
    ["auto", "auto", "tự động", "自動", "Auto", "自动", "авто"],
    ["light", "claro", "sáng", "ライト", "Hell", "浅色", "светлая"],
    ["dark", "oscuro", "tối", "ダーク", "Dunkel", "深色", "тёмная"],
    ["uploader - title", "autor - título", "người đăng - tiêu đề", "投稿者 - タイトル", "Uploader - Titel", "上传者 - 标题", "автор - название"],
    ["date - title", "fecha - título", "ngày - tiêu đề", "日付 - タイトル", "Datum - Titel", "日期 - 标题", "дата - название"],
    ["title [id]", "título [id]", "tiêu đề [id]", "タイトル [id]", "Titel [ID]", "标题 [id]", "название [id]"],
    ["nothing", "nada", "không làm gì", "何もしない", "Nichts", "无操作", "ничего"],
    ["show in folder", "mostrar en la carpeta", "mở thư mục chứa", "フォルダで表示", "Im Ordner zeigen", "在文件夹中显示", "показать в папке"],
    ["no limit", "sin límite", "không giới hạn", "制限なし", "Unbegrenzt", "不限速", "без ограничения"],
    ["download time", "hora de descarga", "lúc tải xuống", "ダウンロード日時", "Downloadzeit", "下载时间", "время загрузки"],
    ["upload date", "fecha de publicación", "ngày đăng", "投稿日", "Uploaddatum", "发布日期", "дата публикации"],
    ["keep", "conservar", "giữ nguyên", "残す", "Behalten", "保留", "оставить"],
    ["mark as chapters", "marcar como capítulos", "đánh dấu thành chương", "チャプターにする", "Als Kapitel markieren", "标记为章节", "отметить главами"],
    ["remove", "eliminar", "cắt bỏ", "削除する", "Entfernen", "移除", "вырезать"],
    ["none", "ninguno", "không", "なし", "Keine", "无", "нет"],
    // settings: fields
    ["theme", "tema", "giao diện", "テーマ", "Design", "主题", "тема"],
    ["auto follows your computer's light or dark mode.", "auto sigue el modo claro u oscuro de tu equipo.", "tự động theo chế độ sáng/tối của máy.", "「自動」はパソコンのライト／ダーク設定に合わせます。", "„Auto“ folgt dem hellen oder dunklen Modus deines Computers.", "“自动”跟随电脑的浅色或深色模式。", "«авто» повторяет светлый или тёмный режим системы."],
    ["language", "idioma", "ngôn ngữ", "言語", "Sprache", "语言", "язык"],
    ["the app's language. video titles stay as the site wrote them.", "el idioma de la app. los títulos de los videos no se traducen.", "ngôn ngữ của ứng dụng. tiêu đề video giữ nguyên như trên trang.", "アプリの表示言語です。動画のタイトルはサイトのままです。", "Sprache der App. Videotitel bleiben so, wie die Seite sie schreibt.", "应用界面语言。视频标题保持网站原文。", "язык приложения. названия видео остаются как на сайте."],
    ["file name", "nombre del archivo", "tên tệp", "ファイル名", "Dateiname", "文件名", "имя файла"],
    ["when a download finishes", "al terminar una descarga", "khi tải xong", "ダウンロード完了時", "Nach einem Download", "下载完成后", "после загрузки"],
    ["show in folder opens the file's folder with the file selected.", "«mostrar en la carpeta» abre la carpeta con el archivo seleccionado.", "“mở thư mục chứa” sẽ mở thư mục và chọn sẵn tệp.", "「フォルダで表示」は、ファイルを選択した状態でフォルダを開きます。", "„Im Ordner zeigen“ öffnet den Ordner mit ausgewählter Datei.", "“在文件夹中显示”会打开文件夹并选中该文件。", "«показать в папке» открывает папку с выделенным файлом."],
    ["download folder", "carpeta de descargas", "thư mục tải xuống", "保存フォルダ", "Download-Ordner", "下载文件夹", "папка загрузок"],
    ["browse", "elegir", "chọn", "参照", "Wählen", "浏览", "выбрать"],
    ["put each playlist in its own folder", "poner cada lista en su propia carpeta", "mỗi danh sách phát một thư mục riêng", "再生リストごとにフォルダを分ける", "Jede Playlist in eigenen Ordner", "每个播放列表单独建文件夹", "каждый плейлист в свою папку"],
    ["notify me when a download finishes", "avisarme al terminar una descarga", "thông báo khi tải xong", "ダウンロード完了を通知する", "Benachrichtigen, wenn ein Download fertig ist", "下载完成时通知我", "уведомлять о завершении загрузки"],
    ["video codec", "códec de video", "codec video", "動画コーデック", "Videocodec", "视频编码", "видеокодек"],
    [
        "auto picks the best available codec. h264 offers broad compatibility. if your preferred codec is unavailable, lupo uses another.",
        "el modo automático elige el mejor códec disponible. h264 ofrece amplia compatibilidad. si tu códec preferido no está disponible, lupo usa otro.",
        "chế độ tự động chọn codec tốt nhất hiện có. h264 tương thích với nhiều thiết bị. nếu không có codec ưu tiên, lupo sẽ dùng codec khác.",
        "「自動」は利用できる最適なコーデックを選びます。H.264 は幅広い機器に対応しています。指定したコーデックがない場合、Lupo は別のものを使います。",
        "„Auto“ wählt den besten verfügbaren Codec. H.264 ist mit vielen Geräten kompatibel. Ist dein bevorzugter Codec nicht verfügbar, wählt Lupo einen anderen.",
        "“自动”会选择最佳可用编码。H.264 兼容性广。如果首选编码不可用，Lupo 会改用其他编码。",
        "режим «авто» выбирает лучший доступный кодек. H.264 поддерживается многими устройствами. если выбранный кодек недоступен, Lupo использует другой.",
    ],
    ["subtitles", "subtítulos", "phụ đề", "字幕", "Untertitel", "字幕", "субтитры"],
    ["lossless", "sin pérdida", "lossless", "ロスレス", "Verlustfrei", "无损", "без потерь"],
    ["already downloading", "ya se está descargando", "đang tải rồi", "ダウンロード中です", "Wird bereits geladen", "已在下载", "уже загружается"],
    ["converted to {}, lossless.", "se convierte a {}, sin pérdida.", "chuyển sang {}, lossless.", "{} に変換（ロスレス）。", "Wird in {} umgewandelt, verlustfrei.", "转换为 {}，无损。", "конвертируется в {}, без потерь."],
    ["saves only the subtitles, as an .srt file. the language is in settings → downloads.", "guarda solo los subtítulos, como archivo .srt. el idioma está en ajustes → descargas.", "chỉ lưu phụ đề, dạng tệp .srt. ngôn ngữ chọn ở cài đặt → tải xuống.", "字幕だけを .srt ファイルで保存します。言語は 設定 → ダウンロード で選べます。", "Speichert nur die Untertitel als .srt-Datei. Die Sprache steht unter Einstellungen → Downloads.", "只保存字幕，为 .srt 文件。语言在 设置 → 下载 中选择。", "сохраняет только субтитры в файл .srt. язык выбирается в настройки → загрузки."],
    ["a gif is 480 px wide at most, without sound.", "un gif mide como máximo 480 px de ancho, sin sonido.", "gif rộng tối đa 480 px, không có tiếng.", "GIF は最大幅 480 px、音声なしです。", "Ein GIF ist höchstens 480 px breit, ohne Ton.", "GIF 最宽 480 像素，没有声音。", "gif шириной не больше 480 px, без звука."],
    ["couldn't save the file in the download folder", "no se pudo guardar el archivo en la carpeta de descargas", "không lưu được tệp vào thư mục tải xuống", "ダウンロード先に保存できませんでした", "Datei konnte nicht im Download-Ordner gespeichert werden", "无法将文件保存到下载文件夹", "не удалось сохранить файл в папку загрузок"],
    ["couldn't convert the file", "no se pudo convertir el archivo", "không chuyển đổi được tệp", "ファイルを変換できませんでした", "Datei konnte nicht umgewandelt werden", "无法转换文件", "не удалось конвертировать файл"],
    ["this video has no subtitles in that language", "este video no tiene subtítulos en ese idioma", "video này không có phụ đề ngôn ngữ đó", "この動画にはその言語の字幕がありません", "Dieses Video hat keine Untertitel in dieser Sprache", "此视频没有该语言的字幕", "у этого видео нет субтитров на этом языке"],
    ["{} downloading", "{} descargando", "đang tải {}", "{} 件ダウンロード中", "{} werden geladen", "{} 个正在下载", "загружается: {}"],
    ["all paused", "todo en pausa", "đã tạm dừng tất cả", "すべて一時停止中", "Alles pausiert", "全部已暂停", "всё на паузе"],
    ["embeds the uploader's subtitles in this language, if the video has them.", "incrusta los subtítulos del autor en este idioma, si el video los tiene.", "nhúng phụ đề của người đăng bằng ngôn ngữ này, nếu video có.", "投稿者の字幕がこの言語であれば、動画に埋め込みます。", "Bettet die Untertitel des Uploaders in dieser Sprache ein, falls vorhanden.", "如果视频有该语言的上传者字幕，将嵌入文件。", "встраивает субтитры автора на этом языке, если они есть."],
    ["sponsor segments", "segmentos patrocinados", "đoạn tài trợ", "スポンサー部分", "Sponsor-Segmente", "赞助片段", "спонсорские вставки"],
    ["youtube only. paid promotions, self-promotion and subscribe reminders, from the community sponsorblock list.", "solo youtube. promociones pagadas, autopromoción y recordatorios de suscripción, según la lista comunitaria sponsorblock.", "chỉ youtube. quảng cáo trả tiền, tự quảng bá và lời nhắc đăng ký, theo danh sách cộng đồng sponsorblock.", "youtube のみ。有料プロモーションや自己宣伝、登録のお願いを、sponsorblock の共有リストで判定します。", "Nur YouTube. Bezahlte Werbung, Eigenwerbung und Abo-Erinnerungen laut der Community-Liste SponsorBlock.", "仅限 youtube。依据社区的 sponsorblock 列表识别付费推广、自我宣传和订阅提醒。", "только youtube. платная реклама, самореклама и просьбы подписаться по списку sponsorblock."],
    ["audio bitrate", "tasa de bits de audio", "bitrate âm thanh", "音声ビットレート", "Audio-Bitrate", "音频比特率", "битрейт аудио"],
    ["used when converting to mp3, m4a or opus. a higher bitrate can't add detail the source doesn't have.", "se usa al convertir a mp3, m4a u opus. una tasa más alta no añade detalle que el original no tenga.", "dùng khi chuyển sang mp3, m4a hoặc opus. bitrate cao hơn không thêm được chi tiết mà bản gốc không có.", "mp3・m4a・opus への変換時に使います。ビットレートを上げても元にない情報は増えません。", "Gilt beim Umwandeln in mp3, m4a oder opus. Eine höhere Bitrate fügt nichts hinzu, was die Quelle nicht hat.", "转换为 mp3、m4a 或 opus 时使用。提高比特率无法增加原始音频没有的细节。", "для конвертации в mp3, m4a или opus. высокий битрейт не добавит того, чего нет в источнике."],
    ["loudness", "volumen", "độ to", "音量", "Lautheit", "响度", "громкость"],
    ["brings every track to the loudness streaming apps use (-14 LUFS).", "ajusta cada pista al volumen de las apps de streaming (-14 LUFS).", "đưa mọi bản về độ to của các ứng dụng nghe nhạc (-14 LUFS).", "すべての曲を配信アプリの音量（-14 LUFS）にそろえます。", "Bringt jede Spur auf die Lautheit der Streaming-Apps (-14 LUFS).", "将每条音轨调整到流媒体应用的响度（-14 LUFS）。", "выравнивает громкость как в стримингах (-14 LUFS)."],
    ["sound", "sonido", "âm thanh", "音声", "Ton", "声音", "звук"],
    ["mute videos", "videos sin sonido", "tắt tiếng video", "動画を無音にする", "Videos ohne Ton", "视频静音", "видео без звука"],
    [
        "videos are saved without their sound track. audio downloads aren't affected.",
        "los videos se guardan sin su pista de sonido. las descargas de audio no cambian.",
        "video được lưu không có âm thanh. tải âm thanh không bị ảnh hưởng.",
        "動画は音声トラックなしで保存されます。音声のダウンロードはそのままです。",
        "Videos werden ohne Tonspur gespeichert. Audio-Downloads sind nicht betroffen.",
        "视频保存时不带音轨。音频下载不受影响。",
        "видео сохраняются без звуковой дорожки. загрузка аудио не меняется.",
    ],
    ["even out loudness", "igualar el volumen", "cân bằng âm lượng", "音量をそろえる", "Lautstärke angleichen", "统一响度", "выровнять громкость"],
    ["embed in the file", "incrustar en el archivo", "nhúng vào tệp", "ファイルに埋め込む", "In Datei einbetten", "嵌入到文件", "встроить в файл"],
    ["cover art is skipped for webm and wav files, and chapters for wav files, because those formats can't hold them.", "la portada se omite en webm y wav, y los capítulos en wav, porque esos formatos no los admiten.", "bỏ ảnh bìa với webm và wav, bỏ chương với wav, vì các định dạng này không chứa được.", "webm と wav はカバー画像、wav はチャプターに対応していないため省略します。", "Cover entfällt bei webm und wav, Kapitel bei wav, weil diese Formate sie nicht speichern können.", "webm 和 wav 不嵌入封面，wav 不嵌入章节，因为这些格式不支持。", "обложка не добавляется в webm и wav, главы в wav: эти форматы их не поддерживают."],
    ["title, uploader and date", "título, autor y fecha", "tiêu đề, người đăng và ngày", "タイトル・投稿者・日付", "Titel, Uploader und Datum", "标题、上传者和日期", "название, автор и дата"],
    ["thumbnail as cover art", "miniatura como portada", "ảnh thu nhỏ làm ảnh bìa", "サムネイルをカバー画像に", "Vorschaubild als Cover", "缩略图作为封面", "превью как обложка"],
    ["chapters", "capítulos", "chương", "チャプター", "Kapitel", "章节", "главы"],
    ["file date", "fecha del archivo", "ngày của tệp", "ファイルの日付", "Dateidatum", "文件日期", "дата файла"],
    ["the date your file browser shows for the file.", "la fecha que muestra tu explorador de archivos.", "ngày mà trình quản lý tệp hiển thị.", "ファイル管理ソフトに表示される日付です。", "Das Datum, das dein Dateimanager anzeigt.", "文件管理器中显示的日期。", "дата, которую показывает проводник."],
    ["also save", "guardar también", "lưu thêm", "追加で保存", "Auch speichern", "同时保存", "также сохранять"],
    ["the thumbnail as a .jpg next to the file", "la miniatura como .jpg junto al archivo", "ảnh thu nhỏ dạng .jpg cạnh tệp", "サムネイルを .jpg で同じ場所に保存", "Vorschaubild als .jpg neben der Datei", "在文件旁保存 .jpg 缩略图", "превью в .jpg рядом с файлом"],
    ["downloads at once", "descargas simultáneas", "số lượt tải cùng lúc", "同時ダウンロード数", "Gleichzeitige Downloads", "同时下载数", "загрузок одновременно"],
    ["more at once can be faster, but youtube may block your connection for a while if you go too high.", "más a la vez puede ir más rápido, pero youtube podría bloquear tu conexión un rato si abusas.", "tải nhiều cùng lúc có thể nhanh hơn, nhưng youtube có thể chặn mạng của bạn một lúc nếu quá nhiều.", "増やすと速くなることがありますが、多すぎると youtube に一時的にブロックされる場合があります。", "Mehr gleichzeitig kann schneller sein, aber bei zu vielen sperrt YouTube deine Verbindung evtl. eine Zeit lang.", "同时下载越多可能越快，但过多时 youtube 可能暂时封锁你的连接。", "несколько сразу может быть быстрее, но при большом числе youtube может на время заблокировать вас."],
    ["sign-in cookies", "cookies de sesión", "cookie đăng nhập", "ログイン Cookie", "Anmelde-Cookies", "登录 Cookie", "cookie для входа"],
    ["uses your browser's logged-in cookies, so private, age-restricted and members-only videos work. they never leave this computer.", "usa las cookies de tu navegador para videos privados, con restricción de edad o de miembros. nunca salen de este equipo.", "dùng cookie đăng nhập của trình duyệt để tải video riêng tư, giới hạn độ tuổi hoặc dành cho hội viên. cookie không rời khỏi máy này.", "ブラウザのログイン Cookie を使い、非公開・年齢制限・メンバー限定の動画に対応します。Cookie はこのパソコンの外に出ません。", "Nutzt die Anmeldung deines Browsers für private, altersbeschränkte und Mitglieder-Videos. Die Cookies verlassen diesen Computer nie.", "使用浏览器的登录 Cookie，可下载私密、年龄限制和会员专享视频。Cookie 不会离开本机。", "берёт cookie вашего браузера для приватных, возрастных и спонсорских видео. они не покидают этот компьютер."],
    ["speed limit", "límite de velocidad", "giới hạn tốc độ", "速度制限", "Tempolimit", "限速", "лимит скорости"],
    ["per download. leaves room for everything else on your connection.", "por descarga. deja ancho de banda para todo lo demás.", "cho mỗi lượt tải. chừa băng thông cho việc khác.", "ダウンロードごとの上限です。他の通信の余裕を残せます。", "Pro Download. Lässt Bandbreite für alles andere.", "按每个下载计算，为其他网络活动留出带宽。", "на каждую загрузку. оставляет канал для остального."],
    ["parts at once", "partes simultáneas", "số phần tải cùng lúc", "同時に取得する分割数", "Teile gleichzeitig", "并发分片数", "частей одновременно"],
    ["for sites that send video in small parts. more parts can make those downloads faster.", "para sitios que envían el video en trozos. más partes pueden acelerar esas descargas.", "cho trang gửi video thành nhiều phần nhỏ. tải nhiều phần cùng lúc có thể nhanh hơn.", "動画を細かく分けて配信するサイト向けです。増やすと速くなることがあります。", "Für Seiten, die Videos in kleinen Teilen senden. Mehr Teile können schneller sein.", "适用于分片传输视频的网站，增加并发数可能更快。", "для сайтов, отдающих видео частями. больше частей может быть быстрее."],
    ["connection", "conexión", "kết nối", "接続", "Verbindung", "网络连接", "соединение"],
    ["if youtube blocks your downloads, try forcing ipv4 or ipv6.", "si youtube bloquea tus descargas, prueba a forzar ipv4 o ipv6.", "nếu youtube chặn tải, thử ép dùng ipv4 hoặc ipv6.", "youtube にブロックされる場合は、ipv4 か ipv6 に固定してみてください。", "Wenn YouTube blockiert, erzwinge testweise IPv4 oder IPv6.", "如果 youtube 阻止下载，可尝试强制使用 ipv4 或 ipv6。", "если youtube блокирует загрузки, попробуйте только ipv4 или ipv6."],
    ["system", "sistema", "hệ thống", "システム", "System", "系统", "система"],
    ["sites change often, so old dependencies stop working. turn this off only if an update broke something.", "los sitios cambian a menudo y las dependencias antiguas dejan de funcionar. desactívalo solo si una actualización rompió algo.", "các trang thay đổi liên tục nên bản cũ sẽ hỏng. chỉ tắt khi bản cập nhật gây lỗi.", "サイトは頻繁に変わるため、古いままだと動かなくなります。更新で問題が起きた場合のみオフにしてください。", "Seiten ändern sich oft, alte Versionen funktionieren dann nicht mehr. Nur ausschalten, wenn ein Update etwas kaputt gemacht hat.", "网站经常变动，旧版组件会失效。仅当更新导致问题时才关闭。", "сайты часто меняются, и старые компоненты перестают работать. выключайте, только если обновление что-то сломало."],
    ["keep the computer awake while downloading", "no suspender el equipo mientras descarga", "không cho máy ngủ khi đang tải", "ダウンロード中はスリープしない", "Computer beim Laden wach halten", "下载时阻止电脑休眠", "не давать компьютеру засыпать при загрузке"],
    ["update lupo and its dependencies on start", "actualizar lupo y sus dependencias al iniciar", "cập nhật lupo và thành phần khi mở", "起動時に lupo と必要なファイルを更新する", "Lupo und Abhängigkeiten beim Start aktualisieren", "启动时更新 lupo 和组件", "обновлять lupo и компоненты при запуске"],
    ["reset to default", "restablecer", "khôi phục mặc định", "初期設定に戻す", "Zurücksetzen", "恢复默认", "сбросить"],
    ["changes save automatically", "los cambios se guardan solos", "thay đổi được tự động lưu", "変更は自動保存されます", "Änderungen werden automatisch gespeichert", "更改自动保存", "изменения сохраняются сами"],
    // existing files, galleries and the speed graph
    ["when file exists", "si el archivo ya existe", "khi tệp đã tồn tại", "同名ファイルがある場合", "Wenn die Datei existiert", "文件已存在时", "если файл уже есть"],
    ["what happens when the folder already has a file with the same name.", "qué pasa cuando la carpeta ya tiene un archivo con el mismo nombre.", "xử lý khi thư mục đã có tệp trùng tên.", "フォルダに同じ名前のファイルがあるときの動作です。", "Was passiert, wenn der Ordner schon eine Datei mit diesem Namen hat.", "文件夹中已有同名文件时的处理方式。", "что делать, если в папке уже есть файл с таким именем."],
    ["replace", "reemplazar", "ghi đè", "上書き", "Ersetzen", "覆盖", "заменить"],
    ["keep both", "conservar ambos", "giữ cả hai", "両方残す", "Beide behalten", "两个都保留", "сохранить оба"],
    ["max gallery items", "máximo de fotos por galería", "số ảnh tối đa mỗi bộ", "ギャラリーの最大枚数", "Max. Bilder pro Galerie", "图集最多张数", "лимит фото в галерее"],
    ["the most pictures lupo reads from one gallery link.", "el máximo de fotos que lupo lee de un enlace de galería.", "số ảnh nhiều nhất lupo đọc từ một liên kết bộ ảnh.", "lupo が1つのギャラリーリンクから読み込む写真の上限です。", "So viele Fotos liest Lupo höchstens aus einem Galerie-Link.", "lupo 从一个图集链接中最多读取的图片数。", "сколько фото lupo берёт из одной ссылки на галерею, не больше."],
    ["image format", "formato de imagen", "định dạng ảnh", "画像の形式", "Bildformat", "图片格式", "формат картинок"],
    ["used when saving pictures or galleries. original keeps the format the site sent.", "se usa al guardar fotos o galerías. original mantiene el formato que envió el sitio.", "dùng khi lưu ảnh hoặc bộ ảnh. gốc giữ nguyên định dạng trang web gửi.", "写真やギャラリーを保存するときに使います。オリジナルはサイトが送った形式のままです。", "Gilt beim Speichern von Bildern und Galerien. Original behält das Format, das die Seite geschickt hat.", "保存图片或图集时使用。原始格式保留网站发送的格式。", "для сохранения картинок и галерей. «оригинал» оставляет формат, который прислал сайт."],
    ["show the speed graph while downloading", "mostrar el gráfico de velocidad al descargar", "hiện biểu đồ tốc độ khi đang tải", "ダウンロード中に速度グラフを表示", "Tempokurve beim Laden zeigen", "下载时显示速度曲线", "показывать график скорости при загрузке"],
    // pictures, files and duplicates
    ["image", "imagen", "hình ảnh", "画像", "Bild", "图片", "картинка"],
    ["file", "archivo", "tệp", "ファイル", "Datei", "文件", "файл"],
    ["images", "imágenes", "hình ảnh", "画像", "Bilder", "图片", "картинки"],
    ["paste an image or gallery link to save its pictures", "pega el enlace de una imagen o galería para guardar sus fotos", "dán liên kết ảnh hoặc bộ ảnh để lưu hình", "画像やギャラリーのリンクを貼り付けると、写真を保存します", "Bild- oder Galerie-Link einfügen, um die Fotos zu speichern", "粘贴图片或图集链接即可保存其中的图片", "вставьте ссылку на картинку или галерею, чтобы сохранить фото"],
    ["download image", "descargar imagen", "tải ảnh", "画像をダウンロード", "Bild herunterladen", "下载图片", "скачать картинку"],
    ["download file", "descargar archivo", "tải tệp", "ファイルをダウンロード", "Datei herunterladen", "下载文件", "скачать файл"],
    ["download gallery: {} of {}", "descargar galería: {} de {}", "tải bộ ảnh: {}/{}", "ギャラリーをダウンロード：{}/{}", "Galerie laden: {} von {}", "下载图集：{}/{}", "скачать галерею: {} из {}"],
    ["{} images", "{} imágenes", "{} ảnh", "{}枚の画像", "{} Bilder", "{} 张图片", "картинок: {}"],
    ["already downloaded", "ya descargado", "đã tải trước đó", "ダウンロード済み", "Bereits heruntergeladen", "已下载过", "уже скачано"],
    ["duplicates", "duplicados", "trùng lặp", "重複", "Duplikate", "重复文件", "дубликаты"],
    ["skipping remembers each link you download. saving space keeps one copy on disk of identical files, so editing one changes them all.", "al omitir, se recuerda cada enlace descargado. para ahorrar espacio, los archivos idénticos comparten una copia en disco: editar uno cambia todos.", "bỏ qua sẽ ghi nhớ mỗi liên kết đã tải. tiết kiệm dung lượng giữ một bản trên đĩa cho các tệp giống nhau, nên sửa một tệp là sửa tất cả.", "スキップはダウンロードしたリンクを記録します。容量の節約では同じ内容のファイルが1つのコピーを共有するため、1つを編集するとすべて変わります。", "Beim Überspringen wird jeder geladene Link gemerkt. Platz sparen hält identische Dateien nur einmal auf der Platte: eine zu ändern ändert alle.", "跳过功能会记住下载过的每个链接。节省空间功能让内容相同的文件在磁盘上只存一份，因此修改一个会同时改变全部。", "пропуск запоминает каждую скачанную ссылку. экономия места хранит одинаковые файлы одной копией: изменив один, вы измените все."],
    ["skip links already downloaded", "omitir enlaces ya descargados", "bỏ qua liên kết đã tải", "ダウンロード済みのリンクをスキップ", "Bereits geladene Links überspringen", "跳过已下载的链接", "пропускать уже скачанные ссылки"],
    ["save space on identical files", "ahorrar espacio con archivos idénticos", "tiết kiệm dung lượng cho tệp trùng", "同じファイルの容量を節約", "Platz bei identischen Dateien sparen", "相同文件节省空间", "экономить место на одинаковых файлах"],
    ["connectors", "conectores", "trình kết nối", "コネクタ", "Connectors", "连接器", "коннекторы"],
    ["refresh", "actualizar", "làm mới", "再読み込み", "Neu laden", "刷新", "обновить"],
    ["add a .json file here to teach lupo another site. only add files you trust.", "añade aquí un archivo .json para enseñar a lupo otro sitio. añade solo archivos de confianza.", "thêm tệp .json vào đây để lupo hỗ trợ thêm trang. chỉ thêm tệp bạn tin cậy.", "ここに .json ファイルを追加すると、lupo が別のサイトに対応します。信頼できるファイルだけを追加してください。", "Lege hier eine .json-Datei ab, damit Lupo eine weitere Seite lernt. Nur vertrauenswürdige Dateien hinzufügen.", "在此添加 .json 文件可让 lupo 支持其他网站。只添加你信任的文件。", "добавьте сюда файл .json, чтобы lupo научился новому сайту. добавляйте только файлы, которым доверяете."],
    ["open folder", "abrir carpeta", "mở thư mục", "フォルダを開く", "Ordner öffnen", "打开文件夹", "открыть папку"],
    ["couldn't open the folder", "no se pudo abrir la carpeta", "không mở được thư mục", "フォルダを開けませんでした", "Ordner konnte nicht geöffnet werden", "无法打开文件夹", "не удалось открыть папку"],
    // errors from lupo's own engines
    ["link returned a web page instead of a file", "el enlace devolvió una página web en vez de un archivo", "liên kết trả về trang web thay vì tệp", "リンク先はファイルではなく Web ページでした", "Der Link liefert eine Webseite statt einer Datei", "链接返回的是网页而不是文件", "по ссылке открылась веб-страница, а не файл"],
    ["no photos found", "no se encontraron fotos", "không tìm thấy ảnh nào", "写真が見つかりません", "Keine Fotos gefunden", "未找到图片", "фото не найдены"],
    ["the site refused the download", "el sitio rechazó la descarga", "trang web đã từ chối tải xuống", "サイトがダウンロードを拒否しました", "Die Seite hat den Download abgelehnt", "网站拒绝了下载", "сайт отклонил загрузку"],
    ["couldn't reach the site. check your internet connection", "no se pudo acceder al sitio. revisa tu conexión a internet", "không kết nối được trang web. kiểm tra kết nối mạng", "サイトに接続できません。インターネット接続を確認してください", "Seite nicht erreichbar. Prüfe deine Internetverbindung", "无法连接网站。请检查网络连接", "сайт недоступен. проверьте подключение к интернету"],
    ["this stream can't be downloaded", "esta transmisión no se puede descargar", "không tải được luồng này", "このストリームはダウンロードできません", "Dieser Stream kann nicht geladen werden", "无法下载此视频流", "этот поток скачать нельзя"],
    // browser sign-in
    ["this link needs a sign-in", "este enlace requiere iniciar sesión", "liên kết này cần đăng nhập", "このリンクはログインが必要です", "Für diesen Link ist eine Anmeldung nötig", "此链接需要登录", "для этой ссылки нужен вход"],
    ["sign in in browser", "iniciar sesión en el navegador", "đăng nhập bằng trình duyệt", "ブラウザでログイン", "Im Browser anmelden", "在浏览器中登录", "войти через браузер"],
    ["waiting for browser sign-in…", "esperando el inicio de sesión en el navegador…", "đang chờ đăng nhập trên trình duyệt…", "ブラウザでのログインを待っています…", "Warten auf die Anmeldung im Browser…", "正在等待浏览器登录…", "ждём входа в браузере…"],
    ["play the video in that window, or close it once you're signed in.", "reproduce el video en esa ventana, o ciérrala cuando hayas iniciado sesión.", "phát video trong cửa sổ đó, hoặc đóng lại sau khi đã đăng nhập.", "そのウィンドウで動画を再生するか、ログインしたら閉じてください。", "Spiele das Video in dem Fenster ab oder schließe es nach der Anmeldung.", "在该窗口中播放视频，或登录后关闭窗口。", "включите видео в этом окне или закройте его после входа."],
    ["close the browser window once you're signed in.", "cierra la ventana del navegador cuando hayas iniciado sesión.", "đăng nhập xong thì đóng cửa sổ trình duyệt.", "ログインしたらブラウザのウィンドウを閉じてください。", "Schließe das Browserfenster nach der Anmeldung.", "登录后请关闭浏览器窗口。", "после входа закройте окно браузера."],
    ["sign in", "iniciar sesión", "đăng nhập", "ログイン", "Anmelden", "登录", "войти"],
    ["sign out", "cerrar sesión", "đăng xuất", "ログアウト", "Abmelden", "退出登录", "выйти"],
    ["signed in", "sesión iniciada", "đã đăng nhập", "ログイン済み", "Angemeldet", "已登录", "вход выполнен"],
    ["no sign-in was saved", "no se guardó ninguna sesión", "chưa lưu được đăng nhập nào", "ログイン情報は保存されませんでした", "Keine Anmeldung gespeichert", "未保存任何登录信息", "вход не сохранён"],
    ["couldn't sign in", "no se pudo iniciar sesión", "không đăng nhập được", "ログインできませんでした", "Anmeldung fehlgeschlagen", "无法登录", "не удалось войти"],
    ["couldn't sign out", "no se pudo cerrar sesión", "không đăng xuất được", "ログアウトできませんでした", "Abmeldung fehlgeschlagen", "无法退出登录", "не удалось выйти"],
    // background
    ["background", "fondo", "hình nền", "背景", "Hintergrund", "背景", "фон"],
    ["choose an image, animated gif or webp, or a looping video.", "elige una imagen, un GIF o WebP animado, o un vídeo en bucle.", "chọn ảnh tĩnh, ảnh GIF hoặc WebP động, hoặc video lặp.", "画像、アニメーション GIF／WebP、ループ動画を選べます。", "Wähle ein Bild, ein animiertes GIF oder WebP oder ein Video in Dauerschleife.", "选择静态图片、GIF 或 WebP 动图，或循环视频。", "выберите изображение, анимацию GIF или WebP либо зацикленное видео."],
    ["animated", "animación", "ảnh động", "アニメーション", "Animiert", "动图", "анимация"],
    ["looping video", "vídeo en bucle", "video lặp", "ループ動画", "Video in Dauerschleife", "循环视频", "зацикленное видео"],
    ["dim level", "atenuación", "độ mờ nền", "背景の暗さ", "Dimmung", "背景遮罩强度", "затемнение"],
    ["choose", "elegir", "chọn", "選択", "Wählen", "选择", "выбрать"],
    ["choose background", "elegir fondo", "chọn hình nền", "背景を選択", "Hintergrund wählen", "选择背景", "выбрать фон"],
    ["remove background", "quitar fondo", "xóa hình nền", "背景を削除", "Hintergrund entfernen", "移除背景", "убрать фон"],
    ["that file isn't a supported image, gif or video", "el formato de imagen, GIF o vídeo de ese archivo no es compatible", "định dạng hình ảnh, GIF hoặc video của tệp này không được hỗ trợ", "このファイルの画像、GIF、動画形式には対応していません", "Das Bild-, GIF- oder Videoformat dieser Datei wird nicht unterstützt", "不支持此文件的图片、GIF 或视频格式", "формат изображения, GIF или видео в этом файле не поддерживается"],
    ["subtle", "tenue", "mờ nhạt", "ごく薄く", "Dezent", "淡", "едва видно"],
    ["medium", "medio", "vừa", "ふつう", "Mittel", "中", "средне"],
    ["strong", "marcado", "rõ", "濃いめ", "Kräftig", "较清晰", "заметно"],
    ["clear", "nítido", "rõ nhất", "くっきり", "Klar", "最清晰", "ярко"],
    // theme names
    ["catppuccin mocha", "catppuccin mocha", "catppuccin mocha", "catppuccin mocha", "Catppuccin Mocha", "catppuccin mocha", "catppuccin mocha"],
    ["nord", "nord", "nord", "nord", "Nord", "nord", "nord"],
    ["gruvbox dark", "gruvbox oscuro", "gruvbox tối", "gruvbox ダーク", "Gruvbox Dunkel", "gruvbox 深色", "gruvbox тёмная"],
    ["tokyo night", "tokyo night", "tokyo night", "tokyo night", "Tokyo Night", "tokyo night", "tokyo night"],
    ["dracula", "dracula", "dracula", "dracula", "Dracula", "dracula", "dracula"],
    ["catppuccin latte", "catppuccin latte", "catppuccin latte", "catppuccin latte", "Catppuccin Latte", "catppuccin latte", "catppuccin latte"],
    ["gruvbox light", "gruvbox claro", "gruvbox sáng", "gruvbox ライト", "Gruvbox Hell", "gruvbox 浅色", "gruvbox светлая"],
    ["solarized light", "solarized claro", "solarized sáng", "solarized ライト", "Solarized Hell", "solarized 浅色", "solarized светлая"],
    ["cool kid", "cool kid", "cool kid", "cool kid", "Cool Kid", "cool kid", "cool kid"],
    ["elysian fields", "elysian fields", "elysian fields", "elysian fields", "Elysian Fields", "elysian fields", "elysian fields"],
    ["freeman", "freeman", "freeman", "freeman", "Freeman", "freeman", "freeman"],
    ["silver screen", "silver screen", "silver screen", "silver screen", "Silver Screen", "silver screen", "silver screen"],
    ["noir reel", "noir reel", "noir reel", "noir reel", "Noir Reel", "noir reel", "noir reel"],
    ["frosted glass", "frosted glass", "frosted glass", "frosted glass", "Frosted Glass", "frosted glass", "frosted glass"],
    ["matinee paper", "matinee paper", "matinee paper", "matinee paper", "Matinee Paper", "matinee paper", "matinee paper"],
    ["novo cine", "novo cine", "novo cine", "novo cine", "Novo Cine", "novo cine", "novo cine"],
    ["kyoto", "kyoto", "kyoto", "kyoto", "Kyoto", "kyoto", "kyoto"],
    ["afterhours neon", "afterhours neon", "afterhours neon", "afterhours neon", "Afterhours Neon", "afterhours neon", "afterhours neon"],
    ["seven", "seven", "seven", "seven", "Seven", "seven", "seven"],
    ["unikoi", "unikoi", "unikoi", "unikoi", "Unikoi", "unikoi", "unikoi"],
    ["abyssal tide", "abyssal tide", "abyssal tide", "abyssal tide", "Abyssal Tide", "abyssal tide", "abyssal tide"],
    ["monokai embers", "monokai embers", "monokai embers", "monokai embers", "Monokai Embers", "monokai embers", "monokai embers"],
    ["solarized dusk", "solarized dusk", "solarized dusk", "solarized dusk", "Solarized Dusk", "solarized dusk", "solarized dusk"],
    ["obsidian pro", "obsidian pro", "obsidian pro", "obsidian pro", "Obsidian Pro", "obsidian pro", "obsidian pro"],
    ["octo midnight", "octo midnight", "octo midnight", "octo midnight", "Octo Midnight", "octo midnight", "octo midnight"],
    ["carbon matte", "carbon matte", "carbon matte", "carbon matte", "Carbon Matte", "carbon matte", "carbon matte"],
    ["cobalt vault", "cobalt vault", "cobalt vault", "cobalt vault", "Cobalt Vault", "cobalt vault", "cobalt vault"],
    ["ayu mirage", "ayu mirage", "ayu mirage", "ayu mirage", "Ayu Mirage", "ayu mirage", "ayu mirage"],
    // what's new
    ["what's new?", "¿qué hay de nuevo?", "có gì mới?", "新機能", "Was ist neu?", "更新内容", "что нового?"],
    ["version {}", "versión {}", "phiên bản {}", "バージョン {}", "Version {}", "版本 {}", "версия {}"],
    ["older versions", "versiones anteriores", "các phiên bản cũ", "過去のバージョン", "Ältere Versionen", "历史版本", "прошлые версии"],
    ["close", "cerrar", "đóng", "閉じる", "Schließen", "关闭", "закрыть"],
    // first-run tour
    ["skip", "omitir", "bỏ qua", "スキップ", "Überspringen", "跳过", "пропустить"],
    ["back", "atrás", "quay lại", "戻る", "Zurück", "上一步", "назад"],
    ["next", "siguiente", "tiếp", "次へ", "Weiter", "下一步", "далее"],
    ["done", "listo", "xong", "完了", "Fertig", "完成", "готово"],
    ["paste a link", "pega un enlace", "dán liên kết", "リンクを貼り付ける", "Link einfügen", "粘贴链接", "вставьте ссылку"],
    ["copy a video, audio, image, gallery, playlist or file link, then press paste link (cmd+v or ctrl+v).", "copia un enlace de video, audio, imagen, galería, lista o archivo y pulsa pegar enlace (cmd+v o ctrl+v).", "sao chép liên kết video, âm thanh, ảnh, bộ ảnh, danh sách phát hoặc tệp, rồi nhấn dán liên kết (cmd+v hoặc ctrl+v).", "動画・音声・画像・ギャラリー・再生リスト・ファイルのリンクをコピーして「リンクを貼り付け」を押します（cmd+v または ctrl+v）。", "Kopiere einen Link zu Video, Audio, Bild, Galerie, Playlist oder Datei und drücke „Link einfügen“ (cmd+v oder ctrl+v).", "复制视频、音频、图片、图集、播放列表或文件的链接，然后点“粘贴链接”（cmd+v 或 ctrl+v）。", "скопируйте ссылку на видео, аудио, картинку, галерею, плейлист или файл и нажмите «вставить ссылку» (cmd+v или ctrl+v)."],
    ["smart mode", "modo inteligente", "chế độ thông minh", "スマートモード", "Smart-Modus", "智能模式", "умный режим"],
    ["on: paste link downloads right away with the toolbar choices. off: you pick quality, format or pictures first.", "activado: pegar enlace descarga al instante con las opciones de la barra. desactivado: antes eliges calidad, formato o fotos.", "bật: dán liên kết là tải ngay theo lựa chọn trên thanh công cụ. tắt: bạn chọn chất lượng, định dạng hoặc ảnh trước.", "オン：ツールバーの設定ですぐにダウンロードします。オフ：先に画質・形式・写真を選びます。", "An: „Link einfügen“ lädt sofort mit der Auswahl in der Leiste. Aus: Du wählst vorher Qualität, Format oder Fotos.", "开启：按工具栏的选择直接下载。关闭：先选择画质、格式或图片。", "включён: загрузка начинается сразу с выбором на панели. выключен: сначала выбираете качество, формат или фото."],
    ["pickers and folder", "selectores y carpeta", "lựa chọn và thư mục", "選択メニューと保存先", "Auswahl und Ordner", "选项与文件夹", "параметры и папка"],
    ["switch between video and audio, choose the quality and format, and set where files are saved.", "cambia entre video y audio, elige calidad y formato y dónde se guardan los archivos.", "chuyển giữa video và âm thanh, chọn chất lượng, định dạng và nơi lưu tệp.", "動画と音声を切り替え、画質と形式、保存先を選びます。", "Wechsle zwischen Video und Audio, wähle Qualität, Format und den Speicherort.", "在视频和音频之间切换，选择画质、格式和保存位置。", "переключайте видео и аудио, выбирайте качество, формат и папку для файлов."],
    ["your downloads", "tus descargas", "các lượt tải", "ダウンロード一覧", "Deine Downloads", "下载列表", "ваши загрузки"],
    ["filter by all, video, audio, images or playlists, search and sort. pause, resume or open each file from its row.", "filtra por todo, video, audio, imágenes o listas, busca y ordena. pausa, reanuda o abre cada archivo desde su fila.", "lọc theo tất cả, video, âm thanh, hình ảnh hoặc danh sách phát, tìm kiếm và sắp xếp. tạm dừng, tiếp tục hoặc mở tệp ngay trên dòng.", "すべて・動画・音声・画像・再生リストで絞り込み、検索や並べ替えもできます。各行から一時停止・再開・ファイルを開く操作ができます。", "Filtere nach Alle, Video, Audio, Bildern oder Playlists, suche und sortiere. Pausieren, fortsetzen oder öffnen direkt in der Zeile.", "按全部、视频、音频、图片或播放列表筛选，可搜索和排序。在每一行暂停、继续或打开文件。", "фильтр: все, видео, аудио, картинки или плейлисты, поиск и сортировка. пауза, продолжение и открытие файла прямо в строке."],
    ["themes, duplicate skipping, sign-in cookies and the connectors folder live here. the version at the bottom shows what's new.", "aquí están los temas, omitir duplicados, las cookies de sesión y la carpeta de conectores. la versión de abajo muestra las novedades.", "giao diện, bỏ qua trùng lặp, cookie đăng nhập và thư mục trình kết nối nằm ở đây. bấm số phiên bản ở dưới để xem có gì mới.", "テーマ、重複スキップ、ログイン Cookie、コネクタのフォルダはここにあります。下部のバージョンから新機能を確認できます。", "Hier findest du Designs, das Überspringen von Duplikaten, Anmelde-Cookies und den Connector-Ordner. Die Version unten zeigt, was neu ist.", "主题、跳过重复、登录 Cookie 和连接器文件夹都在这里。点底部的版本号查看更新内容。", "здесь темы, пропуск дубликатов, cookie для входа и папка коннекторов. номер версии внизу показывает, что нового."],
];

#[cfg(test)]
pub(crate) fn has(english: &str) -> bool {
    TEXT.iter().any(|row| row[0] == english)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::cases;

    #[test]
    fn rows_are_complete() {
        let mut keys = std::collections::HashSet::new();
        for row in TEXT {
            assert!(keys.insert(row[0]), "{:?} is in the table twice", row[0]);
            for (language, text) in LANGUAGES.iter().zip(row) {
                assert!(!text.is_empty(), "{language} is missing for {:?}", row[0]);
                assert_eq!(text.matches("{}").count(), row[0].matches("{}").count(), "{language}: {:?} -> {text:?}", row[0]);
            }
        }
    }

    /// Every `t("...")` and `tf("...")` in the code has a row, so no screen is left half English.
    #[test]
    fn every_string_in_the_code_has_a_row() {
        let sources = [
            include_str!("main.rs"),
            include_str!("dialog.rs"),
            include_str!("settings.rs"),
            include_str!("tools.rs"),
            include_str!("update.rs"),
            include_str!("themes.rs"),
            include_str!("changelog.rs"),
            include_str!("tour.rs"),
        ];
        let mut found = 0;
        for source in sources {
            for call in ["t(\"", "tf(\""] {
                for (at, _) in source.match_indices(call) {
                    // Not the end of a longer name, such as get(" or split("
                    if source[..at].chars().next_back().is_some_and(|c| c.is_alphanumeric() || c == '_') {
                        continue;
                    }
                    let mut key = String::new();
                    let mut chars = source[at + call.len()..].chars();
                    while let Some(c) = chars.next() {
                        match c {
                            '"' => break,
                            '\\' => key.push(if chars.next() == Some('n') { '\n' } else { '"' }),
                            c => key.push(c),
                        }
                    }
                    assert!(TEXT.iter().any(|row| row[0] == key), "no translation for {key:?}");
                    found += 1;
                }
            }
        }
        assert!(found > 80, "only found {found} calls; is the scan still right?");
    }

    /// Choices are shown through `t`, so the ones made of words need rows.
    #[test]
    fn choices_and_errors_have_rows() {
        let words = crate::settings::translated_choices().into_iter().chain(crate::translated_choices());
        let errors = ["", "ERROR: Sign in to confirm", "ERROR: Unsupported URL", "ERROR: [x] 1: Private video"].map(crate::download::friendly);
        for key in words.chain(errors.iter().map(String::as_str)).chain([crate::download::MISSING, crate::download::CONVERT_FAILED, crate::download::SAVE_FAILED, crate::download::NO_SUBTITLES]).chain(crate::download::NATIVE_ERRORS) {
            assert!(TEXT.iter().any(|row| row[0] == key), "no translation for {key:?}");
        }
    }

    #[test]
    fn filling_and_fallback() {
        assert_eq!(fill("{} of {}", &[&1, &2]), "1 of 2");
        assert_eq!(lookup(4, "download {} items"), "{} Einträge laden");
        cases(2000, |rng| {
            let text = rng.string(20);
            let language = rng.below(LANGUAGES.len());
            if !TEXT.iter().any(|row| row[0] == text) {
                assert_eq!(lookup(language, &text), text);
            }
            fill(&text, &[&rng.string(5)]);
        });
    }
}
