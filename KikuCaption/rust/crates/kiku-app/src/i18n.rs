//! Tray and a few shell strings. The pages themselves live in `ui/src/i18n.ts` and use the same keys.

pub fn tray(lang: &str, key: &str) -> String {
    let table: &[(&str, &str, &str, &str)] = &[
        ("Tray.Show", "打开主窗口", "Open main window", "メインウィンドウを開く"),
        ("Tray.Overlay", "显示字幕浮窗", "Show captions", "字幕を表示"),
        ("Tray.HideOverlay", "隐藏字幕浮窗", "Hide captions", "字幕を隠す"),
        ("Tray.ClickThrough", "鼠标穿透", "Click-through", "マウス透過"),
        ("Tray.Start", "开始会话", "Start session", "セッション開始"),
        ("Tray.Stop", "停止会话", "Stop session", "セッション停止"),
        ("Tray.Exit", "退出", "Exit", "終了"),
        ("Tray.Voice.Idle", "按键同传：待命", "Interpreter: ready", "押して通訳：待機中"),
        ("Tray.Voice.Recording", "按键同传：录音中", "Interpreter: recording", "押して通訳：録音中"),
        ("Tray.Voice.Translating", "按键同传：翻译中", "Interpreter: translating", "押して通訳：翻訳中"),
        ("Tray.Voice.Playing", "按键同传：播放中", "Interpreter: playing", "押して通訳：再生中"),
    ];
    let index = match lang {
        "en-US" => 2,
        "ja-JP" => 3,
        _ => 1,
    };
    table.iter().find(|row| row.0 == key).map(|row| [row.1, row.2, row.3][index - 1].to_string()).unwrap_or_else(|| key.to_string())
}
