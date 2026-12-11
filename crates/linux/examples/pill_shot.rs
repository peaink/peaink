//! The pill's views drawn to image files, with no X server: `cargo run -p dictation-linux --example
//! pill_shot -- OUT_DIR`. Each view goes through the pill's own layout and drawing
//! (`pill::layout_view`, `pill::render_view`, the same fonts), so the files are what the pill shows
//! on a Linux desktop; written as PNG. Used for the polish styles' screenshots
//! (2026-11-29) and the input's own line (`linux-recording-input-*`, the same day).

#[cfg(target_os = "linux")]
fn main() {
    use dictation_linux::draw::Fonts;
    use dictation_linux::pill::{layout_view, render_view_hot, Hot, View};
    let out = std::path::PathBuf::from(std::env::args().nth(1).unwrap_or_else(|| ".".into()));
    std::fs::create_dir_all(&out).expect("output folder");
    let mut fonts = Fonts::load();
    let levels: Vec<f32> = (0..16).map(|i| ((i as f32 * 0.9).sin().abs() * 0.8) + 0.1).collect();
    let lv = || levels.clone();
    let names = ["结构化", "简洁", "聊天消息", "邮件", "要点", "给 AI 的指令"];
    let chips = |lit: usize| -> Vec<(String, bool)> {
        let mut v: Vec<(String, bool)> = names.iter().enumerate().map(|(i, n)| (format!("{} {n}", i + 1), i == lit)).collect();
        v.push(("0 原话".into(), lit == 6));
        v
    };
    let hint = "Alt+1–9 选择 · Alt+0 原话 · Alt+← → 切换".to_string();
    let views = [
        ("linux-recording-structured", View::Recording { levels: levels.clone(), seconds: 12, input: "USB 麦克风".into(), name: dictation_core::brand::DISPLAY_NAME.into(), engine: "语音服务".into(), blink_dim: false, chips: chips(0), stop: "双击左Alt → 结构化 · 双击右Alt → 原话".into(), hint: hint.clone() }),
        ("linux-recording-email", View::Recording { levels: levels.clone(), seconds: 31, input: "USB 麦克风".into(), name: dictation_core::brand::DISPLAY_NAME.into(), engine: "语音服务".into(), blink_dim: false, chips: chips(3), stop: "双击左Alt → 邮件 · 双击右Alt → 原话".into(), hint: hint.clone() }),
        ("linux-recording-raw", View::Recording { levels: lv(), seconds: 47, input: "USB 麦克风".into(), name: dictation_core::brand::DISPLAY_NAME.into(), engine: "语音服务".into(), blink_dim: false, chips: chips(6), stop: "双击左Alt → 原话 · 双击右Alt → 原话".into(), hint: hint.clone() }),
        ("linux-recording-input-macbook", View::Recording { levels: lv(), seconds: 8, input: "MacBook Pro Microphone".into(), name: dictation_core::brand::DISPLAY_NAME.into(), engine: "语音服务".into(), blink_dim: false, chips: chips(0), stop: "双击左Alt → 结构化 · 双击右Alt → 原话".into(), hint: hint.clone() }),
        ("linux-recording-input-blackhole", View::Recording { levels: lv(), seconds: 8, input: "BlackHole 2ch".into(), name: dictation_core::brand::DISPLAY_NAME.into(), engine: "语音服务".into(), blink_dim: false, chips: chips(0), stop: "双击左Alt → 结构化 · 双击右Alt → 原话".into(), hint: hint.clone() }),
        ("linux-recording-input-airpods", View::Recording { levels: lv(), seconds: 8, input: "Alice's AirPods Pro (2nd generation)".into(), name: dictation_core::brand::DISPLAY_NAME.into(), engine: "语音服务".into(), blink_dim: false, chips: chips(0), stop: "双击左Alt → 结构化 · 双击右Alt → 原话".into(), hint: hint.clone() }),
        ("linux-recording-input-wrapped", View::Recording { levels: lv(), seconds: 8, input: "Alice's AirPods Pro (2nd generation) through the Bluetooth hands-free audio gateway profile 2, aggregated with the studio interface".into(), name: dictation_core::brand::DISPLAY_NAME.into(), engine: "语音服务".into(), blink_dim: false, chips: chips(0), stop: "双击左Alt → 结构化 · 双击右Alt → 原话".into(), hint: hint.clone() }),
    ];
    let mut views = views.to_vec();
    let hint = "回车 = 保存 · Esc = 取消 · 中文名：复制后 Ctrl+V 粘贴".to_string();
    for (tag, name) in [("default", dictation_core::brand::DISPLAY_NAME), ("cjk", "小明的语音输入"), ("emoji", "Talk 🎙️"), ("long", "我的超级语音输入法 Pro Max 2026 版本号很长很长")] {
        views.push((Box::leak(format!("linux-idle-{tag}").into_boxed_str()), View::Idle { name: name.into(), chip: "结构化".into() }));
        views.push((Box::leak(format!("linux-recording-name-{tag}").into_boxed_str()), View::Recording { levels: levels.clone(), seconds: 12, name: name.into(), engine: "语音服务".into(), input: "USB 麦克风".into(), blink_dim: false, chips: chips(0), stop: "双击左Alt → 结构化 · 双击右Alt → 原话".into(), hint: "Alt+1–9 选择 · Alt+0 原话 · Alt+← → 切换".into() }));
    }
    views.push(("linux-rename-selected", View::Rename { text: dictation_core::brand::DISPLAY_NAME.into(), before: dictation_core::brand::DISPLAY_NAME.into(), all: true, placeholder: format!("留空 = {}", dictation_core::brand::DISPLAY_NAME), hint: hint.clone() }));
    views.push(("linux-rename-typing", View::Rename { text: "Sam Sample".into(), before: "Sam".into(), all: false, placeholder: format!("留空 = {}", dictation_core::brand::DISPLAY_NAME), hint: hint.clone() }));
    views.push(("linux-rename-empty", View::Rename { text: String::new(), before: String::new(), all: false, placeholder: format!("留空 = {}", dictation_core::brand::DISPLAY_NAME), hint }));
    let mut all: Vec<(String, View, Hot)> = views.iter().map(|(n, v)| (n.to_string(), v.clone(), Hot::None)).collect();
    all.push(("linux-idle-hover-name".into(), View::Idle { name: dictation_core::brand::DISPLAY_NAME.into(), chip: "结构化".into() }, Hot::Name));
    all.push(("linux-idle-hover-chip".into(), View::Idle { name: dictation_core::brand::DISPLAY_NAME.into(), chip: "结构化".into() }, Hot::Chip));
    for (name, v, hot) in all {
        let (w, h) = layout_view(&v, &mut fonts);
        let (w, h) = (w.ceil() as usize, h.ceil() as usize);
        let cv = render_view_hot(&v, hot, w, h, &mut fonts);
        let f = out.join(format!("{name}.png"));
        std::fs::write(&f, cv.png()).expect("write");
        println!("{} {w}x{h}", f.display());
    }
}

#[cfg(not(target_os = "linux"))]
fn main() {
    eprintln!("pill_shot draws with the Linux pill's code: run it on Linux");
}
