// Generated from brand.toml at the repository root: do not edit; edit brand.toml (the maintainers regenerate this file).
// The product's names for Bun tooling (no TOML read at run time).

export const BRAND = {
  "display_name": "VanSpeak",
  "short_name": "VanSpeak",
  "slug": "vanspeak",
  "summary": "Dictation for every app: speak, and the text is typed where you are writing",
  "domain": "vanjobber.com",
  "company": "1489258 B.C. LTD.",
  "github_org": "peaink",
  "github_repo": "peaink",
  "homepage": "https://github.com/peaink/peaink",
  "tag_prefix": "v"
} as const;

export const IDENTITY = {
  "rdns": "com.vanjobber.dictation",
  "name": "dictation",
  "env_prefix": "DICTATION_",
  "dbus_object": "/com/vanjobber/dictation",
  "dbus_interface": "com.vanjobber.dictation1",
  "gnome_uuid": "dictation@vanjobber.com",
  "winget_id": "Vanjobber.Dictation",
  "vendor_rdns": "com.vanjobber"
} as const;

export const BRAND_TEXT = {
  "mic_usage": "VanSpeak records a dictation while you double-tap Left Option, sends it to your ChatGPT account's dictation service, and types the text where you are working.",
  "desktop_comment": "Double tap Alt to dictate into any app (VanSpeak for Linux)",
  "task_description": "VanSpeak for Windows",
  "automation_usage": "VanSpeak types your dictation through System Events when a remote screen cannot take typed text."
} as const;
