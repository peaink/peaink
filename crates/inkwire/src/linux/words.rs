//! Every word the XFCE seat's person reads, in Chinese, as the Python client had them (`pill.py`, `engine.py`,
//! `api.py`). New messages for what only the Rust build does (the ChatGPT engine, a paste that
//! fails) are written the same way. Where only the person who set the computer up can help, the words say
//! 请联系管理员 ("ask the administrator"), never a person's name.

use dictation_core::dictation::Failure;
use dictation_core::transcriber::{Cause, Error, ErrorKind};

/// Display names of the templates; the list itself comes from `GET /info`.
pub fn template_cn(id: &str) -> Option<&'static str> {
    Some(match id {
        "structured" => "结构化",
        "clean" => "简洁",
        "message" => "聊天消息",
        "email" => "邮件",
        "bullets" => "要点",
        "prompt" => "给 AI 的指令",
        "raw" => "原话",
        _ => return None,
    })
}

pub fn short_label(id: &str) -> String {
    template_cn(id).map(str::to_string).unwrap_or_else(|| id.to_string())
}

/// The Chinese name when there is one, else the server's (a style's name on the pill's chips).
pub fn short_label_or(id: &str, server_name: &str) -> String {
    template_cn(id).map(str::to_string).unwrap_or_else(|| if server_name.is_empty() { id.to_string() } else { server_name.to_string() })
}

/// "结构化（Structured）", the Chinese name with the server's.
pub fn template_label(id: &str, server_name: Option<&str>) -> String {
    match (template_cn(id), server_name.filter(|n| !n.is_empty())) {
        (Some(cn), Some(n)) => format!("{cn}（{n}）"),
        (Some(cn), None) => cn.to_string(),
        (None, Some(n)) => n.to_string(),
        (None, None) => id.to_string(),
    }
}

pub const KEPT_CLIP: &str = "录音已保留：右键 →「重新发送录音」。";
pub const KEPT_RAW: &str = "原话已保留：右键 →「重新处理上一段」再试。";
pub const NOTHING_TO_REDO: &str = "还没有可以重新处理的上一段话。";
/// The notification when the pill cannot start, naming the app by its display name.
pub fn no_pill(name: &str) -> String {
    format!("{name} 的语音输入条启动不了。请联系管理员。")
}

/// The display name's words (2026-11-29; the core's English is `RENAME_HINT` / `RENAME_MENU`).
/// The `cancel` action, in the pill's menu (item 473: while recording, transcribing or polishing).
pub const CANCEL: &str = "取消这段录音";
pub const RENAME_HINT: &str = "点击改名";
/// What a screen reader hears when a recording starts, when it stops, and when the text was typed (item 912; never
/// the text itself).
pub const A11Y_RECORDING: &str = "开始录音";
pub const A11Y_STOPPED: &str = "录音结束";
pub const A11Y_DONE: &str = "已输入";
pub const RENAME_MENU: &str = "改名…";
/// The settings folder's item (the core's English is `folders::MENU`): the folder picker, then a restart.
pub const SETTINGS_FOLDER_MENU: &str = "设置文件夹…";
/// The menu's way to the key-term panel (item 572), beside a click on the key-terms mark.
pub const KEYTERMS_MENU: &str = "关键词…";
/// The local speech engine's window (feature `local-asr`): Chinese for the seat, the core's English beside it, since the
/// window itself is English for now.
#[cfg(feature = "local-asr")]
pub const ENGINE_MENU: &str = "本机语音识别（Speech on this computer）…";
pub const CHIP_HINT: &str = "点击选择下一段的润色风格";
/// The key-terms mark at the idle strip's right end (item 572): a click opens the key-term panel beneath the pill.
pub const TERMS_HINT: &str = "关键词（Key terms）：点击查看、添加、修改";
/// The keys line under the rename field. No input method reaches the field (the pill is never
/// focused, so fcitx/ibus never attach), so a Chinese name is typed elsewhere and pasted.
pub const RENAME_KEYS: &str = "回车 = 保存 · Esc = 取消 · 中文名：复制后 Ctrl+V 粘贴";
/// What an empty rename field shows, dimmed: what saving it empty does.
pub fn rename_placeholder(default: &str) -> String {
    format!("留空 = {default}")
}

pub fn rename_failed(e: &str) -> String {
    format!("名字没改成（{e}）。请联系管理员。")
}

/// The engine, secondary to the name in the recording header.
pub fn engine_label(chatgpt: bool) -> &'static str {
    if chatgpt { "ChatGPT" } else { "语音服务" }
}
pub const DEFAULT_MIC: &str = "默认麦克风";

/// The tray icon's tooltip line under the name (item 184): what the app is doing; a failure's
/// reason, cut to 60 characters.
pub fn tray(state: &str, message: &str) -> String {
    match state {
        "recording" => "录音中".into(),
        "transcribing" => "识别中".into(),
        "polishing" => "润色中".into(),
        "done" => "完成".into(),
        "failed" | "refused" => format!("失败：{}", message.chars().take(60).collect::<String>()),
        _ => "就绪 · 双击 Alt 开始".into(),
    }
}

/// A server's reason for a failed request (the Python `REASONS` and its fallbacks), and
/// whether the recording is worth keeping for a resend.
pub fn api_reason(e: &Error) -> (String, bool) {
    match (e.kind, e.cause) {
        (_, Cause::Http(401)) => ("语音服务的钥匙不对（401）。请联系管理员。".into(), false),
        (_, Cause::Http(503)) => ("语音服务暂时关了，或者服务那边要重新登录（503）。请联系管理员。".into(), true),
        (_, Cause::Http(502)) => ("ChatGPT 那边出错了（502）。请过一会儿再试。".into(), true),
        (_, Cause::Http(413)) => ("录音太长了。请分几段说。".into(), false),
        (_, Cause::Http(404)) => ("语音服务不认识这个请求（404），可能版本太旧。请联系管理员。".into(), true),
        (_, Cause::Http(s)) => (format!("语音服务出错（{s}）。请过一会儿再试。"), true),
        (_, Cause::Timeout) => ("语音服务太久没回答（超时）。请过一会儿再试。".into(), true),
        (_, Cause::Unreachable) => ("连不上语音服务（网络断了，或者 Tailscale 没连上）。".into(), true),
        (_, Cause::Settings) => (format!("读不到语音服务的设置（{}）。请联系管理员。", e.message), false),
        // The meaning of dictation-core's VERY_QUIET: what was measured and what helps, never that someone spoke.
        (_, Cause::VeryQuiet) => ("麦克风声音很小。请靠近麦克风，或者调高麦克风的输入音量。".into(), false),
        (ErrorKind::NothingHeard, _) => ("没听到说话。请靠近麦克风再说一遍。".into(), false),
        (ErrorKind::SignIn, _) => ("ChatGPT 需要重新登录。请联系管理员。".into(), true),
        (ErrorKind::Store, _) => ("读不到这台电脑上的 ChatGPT 登录信息。请联系管理员。".into(), true),
        (ErrorKind::Provider, _) => ("连不上语音服务（网络断了，或者 Tailscale 没连上）。".into(), true),
    }
}

/// The pill's words for a failure of the lifecycle. Transcription failures are worded by the
/// shell (it knows whether the clip was kept), so they arrive here already as Polish/other.
pub fn failure(f: &Failure, keys_hint: &str) -> String {
    match f {
        Failure::Microphone(e) if e.is_empty() => "麦克风打不开。请联系管理员。".into(),
        Failure::Microphone(e) => format!("麦克风打不开（{e}）。请联系管理员。"),
        Failure::Recording(_) => "麦克风打不开。请联系管理员。".into(),
        Failure::TooShort { seconds } => format!("录音太短（{seconds:.1} 秒）。{keys_hint}"),
        Failure::Transcription(e) => api_reason(e).0,
        Failure::Polish(reason) => format!("{reason}{KEPT_RAW}"),
        Failure::Paste(e) => format!("粘贴失败（{e}）。{KEPT_CLIP}"),
    }
}

pub fn refused(api: Option<i64>, min: i64) -> String {
    let api = api.map(|a| a.to_string()).unwrap_or_else(|| "None".into());
    format!("语音服务的版本太旧（api {api}），这个语音输入需要 api {min} 以上。请联系管理员。")
}

pub fn crash(e: &str) -> String {
    format!("程序出错：{e}。请联系管理员。")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_python_words() {
        assert_eq!(template_label("structured", Some("Structured")), "结构化（Structured）");
        assert_eq!(template_label("custom", Some("")), "custom");
        assert_eq!(api_reason(&Error::new(ErrorKind::SignIn, "x").with_cause(Cause::Http(401))), ("语音服务的钥匙不对（401）。请联系管理员。".into(), false));
        assert_eq!(api_reason(&Error::new(ErrorKind::Provider, "x").with_cause(Cause::Http(500))).0, "语音服务出错（500）。请过一会儿再试。");
        assert_eq!(failure(&Failure::TooShort { seconds: 0.31 }, "双击 Alt 开始，说完再双击 Alt。"), "录音太短（0.3 秒）。双击 Alt 开始，说完再双击 Alt。");
        assert_eq!(api_reason(&Error::new(ErrorKind::NothingHeard, "x")), ("没听到说话。请靠近麦克风再说一遍。".into(), false));
        assert_eq!(api_reason(&Error::new(ErrorKind::NothingHeard, "x").with_cause(Cause::VeryQuiet)), ("麦克风声音很小。请靠近麦克风，或者调高麦克风的输入音量。".into(), false));
        assert_eq!(refused(Some(1), 2), "语音服务的版本太旧（api 1），这个语音输入需要 api 2 以上。请联系管理员。");
    }
}
