//! Active-application context detection.
//!
//! Returns a short string describing the currently focused application/window
//! (e.g. "Visual Studio Code – main.rs") that is injected into Whisper's
//! `initial_prompt` to bias decoding toward domain-relevant vocabulary.
//!
//! Platform coverage:
//!   Windows → GetForegroundWindow + GetWindowTextW (Win32, zero deps)
//!   macOS   → AXFocusedApplication + kAXTitleAttribute (Accessibility API)
//!   Linux   → xdotool (X11 / XWayland); None when xdotool is missing or on pure Wayland

/// Return the title of the currently focused window, or `None` if it cannot
/// be determined (unsupported platform, permission denied, empty title).
pub fn get_active_context() -> Option<String> {
    #[cfg(target_os = "windows")]
    return windows_context();

    #[cfg(target_os = "macos")]
    return macos_context();

    #[cfg(target_os = "linux")]
    return linux_context();

    #[cfg(not(any(target_os = "windows", target_os = "macos", target_os = "linux")))]
    return None;
}

// ── Windows ──────────────────────────────────────────────────────────────────

#[cfg(target_os = "windows")]
fn windows_context() -> Option<String> {
    use std::ffi::{c_void, OsString};
    use std::os::windows::ffi::OsStringExt;

    extern "system" {
        fn GetForegroundWindow() -> *mut c_void;
        fn GetWindowTextW(hwnd: *mut c_void, lp_string: *mut u16, n_max_count: i32) -> i32;
    }

    unsafe {
        let hwnd = GetForegroundWindow();
        if hwnd.is_null() {
            return None;
        }

        let mut buf = vec![0u16; 256];
        let len = GetWindowTextW(hwnd, buf.as_mut_ptr(), 256);
        if len <= 0 {
            return None;
        }

        OsString::from_wide(&buf[..len as usize])
            .into_string()
            .ok()
            .filter(|s| !s.trim().is_empty())
    }
}

// ── macOS ─────────────────────────────────────────────────────────────────────

#[cfg(target_os = "macos")]
fn macos_context() -> Option<String> {
    use accessibility_sys::AXUIElementCreateSystemWide;
    use core_foundation::base::{CFType, TCFType};

    unsafe {
        // Get the system-wide accessibility element
        let system = AXUIElementCreateSystemWide();
        if system.is_null() {
            return None;
        }
        let system = CFType::wrap_under_create_rule(system as _);
        // Get the frontmost application element, then its title (the app name)
        let app = ax_copy(&system, "AXFocusedApplication")?;
        let title = owned_cf_string(ax_copy(&app, "AXTitle")?)?;
        if title.trim().is_empty() {
            None
        } else {
            Some(title)
        }
    }
}

/// How long one Accessibility query waits for the target app (the default is
/// about 6 s). These run on the main thread: a busy app must not freeze ours.
#[cfg(target_os = "macos")]
const AX_TIMEOUT_SECS: f32 = 0.2;

/// Copies `attr` of `element` with the short timeout set on `element` first.
#[cfg(target_os = "macos")]
unsafe fn ax_copy(element: &core_foundation::base::CFType, attr: &str) -> Option<core_foundation::base::CFType> {
    use accessibility_sys::{kAXErrorSuccess, AXUIElementCopyAttributeValue, AXUIElementSetMessagingTimeout};
    use core_foundation::{
        base::{CFType, TCFType},
        string::CFString,
    };
    AXUIElementSetMessagingTimeout(element.as_CFTypeRef() as _, AX_TIMEOUT_SECS);
    let key = CFString::new(attr);
    let mut out = std::ptr::null();
    (AXUIElementCopyAttributeValue(element.as_CFTypeRef() as _, key.as_concrete_TypeRef(), &mut out) == kAXErrorSuccess
        && !out.is_null())
    .then(|| CFType::wrap_under_create_rule(out))
}

/// The text of `value` when it really is a CFString. An app can answer AXTitle
/// with any type; reading another type as a string would crash.
#[cfg(target_os = "macos")]
fn owned_cf_string(value: core_foundation::base::CFType) -> Option<String> {
    value
        .downcast_into::<core_foundation::string::CFString>()
        .map(|s| s.to_string())
}

// ── Linux ─────────────────────────────────────────────────────────────────────

#[cfg(target_os = "linux")]
fn linux_context() -> Option<String> {
    // Try xdotool if available (X11 / XWayland)
    if let Ok(output) = std::process::Command::new("xdotool")
        .args(["getactivewindow", "getwindowname"])
        .output()
    {
        if output.status.success() {
            let title = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if !title.is_empty() {
                return Some(title);
            }
        }
    }
    None
}

// ── Domain & Vocabulary Prompt Assembler ──────────────────────────────────────

/// Extracts technical/domain keywords based on the focused application or window title.
pub fn infer_domain_keywords(window_title: &str) -> Vec<&'static str> {
    let lower = window_title.to_lowercase();
    let tokens: Vec<_> = lower.split(|c: char| !c.is_alphanumeric()).collect();
    let has = |names: &[&str]| {
        names.iter().any(|name| {
            if name.contains(' ') {
                lower.contains(name)
            } else {
                tokens.contains(name)
            }
        })
    };

    // Code editors & IDEs
    if has(&[
        "visual studio code",
        "vs code",
        "vscode",
        "cursor",
        "sublime",
        "xcode",
        "intellij",
        "pycharm",
        "webstorm",
        "rustrover",
        "nvim",
        "terminal",
        "iterm",
        "iterm2",
    ]) {
        return vec![
            "function", "async", "await", "commit", "merge", "repo", "branch", "debug",
        ];
    }

    // Meeting & communication apps
    if has(&["slack", "discord", "teams", "zoom", "meet"]) {
        return vec!["agenda", "action item", "sync", "timeline", "standup"];
    }

    // Medical / Clinical software
    // "Epic" alone also identifies a games launcher.
    if has(&["epic hyperspace", "cerner", "ehr", "clinical"]) {
        return vec!["patient", "dosage", "diagnosis", "symptoms", "prescription"];
    }

    // Legal / Contract tools
    if has(&["docusign", "contract", "clio", "legal"]) {
        return vec!["clause", "agreement", "party", "jurisdiction", "indemnity"];
    }

    Vec::new()
}

/// Builds an optimized `initial_prompt` string for Whisper's autoregressive decoder.
///
/// Combines user-specified custom vocabulary terms with active window context and
/// domain keywords while staying within Whisper's prompt window limit (<250 characters).
///
/// `active_window` is the focused window's title, or None to leave it out. It is
/// passed in rather than looked up here because on macOS the lookup must run on
/// the main thread (see `active_window_title`).
pub fn build_dynamic_prompt(custom_vocab: &[String], active_window: Option<&str>) -> Option<String> {
    let mut parts: Vec<String> = Vec::new();

    // 1. User custom vocabulary has the highest priority
    let valid_vocab: Vec<&str> = custom_vocab
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect();

    if !valid_vocab.is_empty() {
        parts.push(valid_vocab.join(", "));
    }

    // 2. Active window context & domain keywords (if enabled)
    {
        if let Some(ctx) = active_window {
            let clean_ctx = ctx.trim();
            if !clean_ctx.is_empty() {
                // Shorten window title if too long
                let short_ctx = crate::app::utils::truncate_utf8_with_ellipsis(clean_ctx, 60);
                parts.push(format!("Active: {}", short_ctx));

                let domain_kw = infer_domain_keywords(clean_ctx);
                if !domain_kw.is_empty() {
                    parts.push(domain_kw.join(", "));
                }
            }
        }
    }

    if parts.is_empty() {
        return None;
    }

    let joined = parts.join(". ");
    // Cap at 250 characters so prompt tokens leave maximum space for Whisper audio transcript
    let prompt = crate::app::utils::truncate_utf8_with_ellipsis(&joined, 250);

    Some(prompt)
}

/// Reads `custom_vocabulary` (array of strings) and `context_bias_enabled` (bool)
/// from the application's persisted `settings.json`.
pub fn load_custom_vocabulary_from_settings() -> (Vec<String>, bool) {
    // The store's settings.json (not next to the models folder, which can be
    // moved to another drive in Settings → Storage).
    let Some(settings_path) = crate::app::settings_file::settings_path() else {
        return (Vec::new(), true);
    };

    if !settings_path.is_file() {
        return (Vec::new(), true);
    }

    let Ok(content) = std::fs::read_to_string(&settings_path) else {
        return (Vec::new(), true);
    };

    let Some(json) = crate::app::settings_file::parse_settings(&content) else {
        return (Vec::new(), true);
    };

    let vocab: Vec<String> = json
        .get("custom_vocabulary")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|item| item.as_str().map(|s| s.trim().to_string()))
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default();

    let enabled = json
        .get("context_bias_enabled")
        .and_then(|v| v.as_bool())
        .unwrap_or(true);

    (vocab, enabled)
}

/// Maps an app name / window title to the category FlowScribe v3 was trained
/// on. The slice is walked in order, so a terminal title wins over a code
/// editor when both could match, and the first hit is the category.
const APP_CATEGORIES: &[(&[&str], &str)] = &[
    (
        &[
            "terminal",
            "iterm",
            "iterm2",
            "warp",
            "ghostty",
            "powershell",
            "command prompt",
            "cmd.exe",
            "alacritty",
            "kitty",
            "wezterm",
            "konsole",
            "bash",
            "zsh",
        ],
        "terminal",
    ),
    (
        &[
            "visual studio",
            "vs code",
            "vscode",
            "xcode",
            "cursor",
            "zed",
            "intellij",
            "pycharm",
            "webstorm",
            "android studio",
            "sublime",
            "neovim",
            "vim",
            "github",
            "gitlab",
            ".rs",
            ".ts",
            ".py",
            ".js",
            ".go",
        ],
        "code_editor",
    ),
    (
        &[
            "chatgpt",
            "claude",
            "gemini",
            "perplexity",
            "copilot",
            "grok",
            "deepseek",
        ],
        "ai_prompt",
    ),
    (
        &[
            "mail",
            "outlook",
            "gmail",
            "thunderbird",
            "spark",
            "superhuman",
            "proton",
        ],
        "email",
    ),
    (
        &[
            "slack",
            "teams",
            "discord",
            "messages",
            "whatsapp",
            "telegram",
            "signal",
            "messenger",
            "imessage",
            "google chat",
            "wechat",
        ],
        "chat",
    ),
    (
        &[
            "calendar",
            "reminders",
            "todoist",
            "things",
            "ticktick",
            "asana",
            "trello",
            "linear",
            "jira",
        ],
        "calendar_task",
    ),
    (
        &[
            "notes", "obsidian", "notion", "bear", "evernote", "onenote", "logseq", "craft",
        ],
        "notes",
    ),
    (
        &[
            "word",
            "pages",
            "google docs",
            "docs.google",
            "libreoffice",
            "writer",
            "scrivener",
            "overleaf",
        ],
        "document",
    ),
    (&["google search", "bing", "duckduckgo", "new tab", "search"], "search"),
];

pub fn app_category_for(title: &str) -> &'static str {
    let t = title.to_lowercase();
    let tokens: std::collections::HashSet<&str> = t
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    // Single words match whole words ("zed" not in "authorized"); phrases and
    // file extensions match as substrings.
    let has = |words: &[&str]| {
        words.iter().any(|w| {
            if w.contains(' ') || w.starts_with('.') {
                t.contains(w)
            } else {
                tokens.contains(w)
            }
        })
    };
    APP_CATEGORIES
        .iter()
        .find(|(words, _)| has(words))
        .map(|(_, category)| *category)
        .unwrap_or("generic")
}

/// Category of the app the user is dictating into right now.
pub fn active_app_category(app: &tauri::AppHandle) -> &'static str {
    let title = on_main_thread(app, || {
        let title = get_active_context().unwrap_or_default();
        // The app name alone can't tell Gmail from Slack in a browser.
        #[cfg(target_os = "macos")]
        let title = match macos_focused_window_title() {
            Some(window) => format!("{title} {window}"),
            None => title,
        };
        title
    })
    .unwrap_or_default();
    app_category_for(&title)
}

/// Title of the focused window, for the Whisper prompt. Safe to call from any
/// thread except the main thread (on macOS it waits for the main thread).
pub fn active_window_title(app: &tauri::AppHandle) -> Option<String> {
    on_main_thread(app, get_active_context).flatten()
}

/// Stands for the window in front: the same app and title give the same key.
/// None when either can't be read. Same threads as `active_window_title`.
pub fn front_window_key(app: &tauri::AppHandle) -> Option<String> {
    on_main_thread(app, || {
        let context = get_active_context()?;
        #[cfg(target_os = "macos")]
        let context = format!("{context}\n{}", macos_focused_window_title()?);
        Some(window_key(&context))
    })
    .flatten()
}

/// A hash: the window's title itself never leaves the backend.
fn window_key(context: &str) -> String {
    use std::hash::{BuildHasher, RandomState};
    static KEYS: std::sync::LazyLock<RandomState> = std::sync::LazyLock::new(RandomState::new);
    format!("{:016x}", KEYS.hash_one(context))
}

/// How long a worker waits for the main thread to answer an Accessibility query.
const MAIN_THREAD_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(500);

/// Runs `f` on the main thread and waits for its result. The macOS
/// Accessibility API (AXUIElement…) must be called from the main thread; the
/// dictation final pass and `correct_text` run on worker threads. Elsewhere the
/// lookups are thread-safe and `f` runs directly. None if the main thread does
/// not answer within `MAIN_THREAD_TIMEOUT` (never call this from the main thread
/// on macOS: it would wait for itself until the timeout).
pub(crate) fn on_main_thread<T: Send + 'static>(
    app: &tauri::AppHandle,
    f: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    #[cfg(target_os = "macos")]
    {
        run_via(
            |job| app.run_on_main_thread(job).map_err(|e| e.to_string()),
            f,
            MAIN_THREAD_TIMEOUT,
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (app, MAIN_THREAD_TIMEOUT);
        Some(f())
    }
}

/// Hands `f` to `dispatch` (which runs it somewhere else) and waits up to
/// `timeout` for the result.
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn run_via<T: Send + 'static>(
    dispatch: impl FnOnce(Box<dyn FnOnce() + Send>) -> Result<(), String>,
    f: impl FnOnce() -> T + Send + 'static,
    timeout: std::time::Duration,
) -> Option<T> {
    let (tx, rx) = std::sync::mpsc::channel();
    dispatch(Box::new(move || {
        let _ = tx.send(f());
    }))
    .ok()?;
    rx.recv_timeout(timeout).ok()
}

#[cfg(target_os = "macos")]
fn macos_focused_window_title() -> Option<String> {
    use accessibility_sys::AXUIElementCreateSystemWide;
    use core_foundation::base::{CFType, TCFType};

    unsafe {
        let system = AXUIElementCreateSystemWide();
        if system.is_null() {
            return None;
        }
        let system = CFType::wrap_under_create_rule(system as _);
        let app = ax_copy(&system, "AXFocusedApplication")?;
        let window = ax_copy(&app, "AXFocusedWindow")?;
        let title = owned_cf_string(ax_copy(&window, "AXTitle")?)?;
        (!title.trim().is_empty()).then_some(title)
    }
}

/// Tauri command to inspect current active window and preview the assembled decoder prompt.
#[tauri::command]
pub fn get_active_context_preview(
    custom_vocab: Vec<String>,
    include_window: bool,
) -> Result<serde_json::Value, String> {
    // Sync command: Tauri runs it on the main thread, where AX calls are allowed.
    let active_window = get_active_context();
    #[cfg(target_os = "macos")]
    let active_window = if include_window {
        match (active_window, macos_focused_window_title()) {
            (Some(app), Some(window)) => Some(format!("{app} {window}")),
            (app, _) => app,
        }
    } else {
        active_window
    };
    let prompt = build_dynamic_prompt(&custom_vocab, active_window.as_deref().filter(|_| include_window));

    Ok(serde_json::json!({
        "active_window": active_window,
        "assembled_prompt": prompt,
        "custom_vocab_count": custom_vocab.len(),
    }))
}
/// Post-processes speech transcript to ensure exact casing and spelling for all configured
/// custom vocabulary words (e.g. "taurscribe" -> "Taurscribe", "usecallback" -> "useCallback").
pub fn apply_custom_vocabulary_casing(text: &str, custom_vocab: &[String]) -> String {
    if custom_vocab.is_empty() || text.is_empty() {
        return text.to_string();
    }

    let mut result = text.to_string();
    for term in custom_vocab {
        let clean_term = term.trim();
        if clean_term.is_empty() {
            continue;
        }
        // "liability" has no spelling of its own to keep, so a sentence may
        // still start with it. "useCallback" stays as written anywhere.
        let ordinary = !clean_term.chars().any(char::is_uppercase);
        result = replace_whole_word_ci(&result, clean_term, clean_term, ordinary);
    }
    result
}

/// Case-insensitive whole-word replacement. `\b` only works when the term starts
/// and ends with a word character, so "C++" or ".NET" never matched; instead
/// each match is kept only when the characters around it are not word characters.
/// An apostrophe and more letters make one word too ("don't" holds no "don"),
/// except a possessive "'s".
/// The replacement is inserted literally (a `$` in a term is not a group reference).
/// `keep_sentence_capital`: a capital that starts a sentence stays.
fn replace_whole_word_ci(text: &str, term: &str, replacement: &str, keep_sentence_capital: bool) -> String {
    let Ok(re) = regex::Regex::new(&format!("(?i){}", regex::escape(term))) else {
        return text.to_string();
    };
    let is_word = |c: char| c.is_alphanumeric() || c == '_';
    let contracted = |rest: &str| {
        rest.strip_prefix(['\'', '’']).is_some_and(|tail| {
            let letters: String = tail.chars().take_while(|c| c.is_alphabetic()).collect();
            !letters.is_empty() && !letters.eq_ignore_ascii_case("s")
        })
    };
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for m in re.find_iter(text) {
        let before = text[..m.start()].chars().next_back();
        let after = text[m.end()..].chars().next();
        if before.is_some_and(is_word) || after.is_some_and(is_word) || contracted(&text[m.end()..]) {
            continue;
        }
        out.push_str(&text[last..m.start()]);
        let starts_sentence = || {
            let before = text[..m.start()]
                .trim_end_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '“' | '‘' | '('));
            before.is_empty()
                || before.ends_with(['.', '!', '?', ':', '…'])
                || text[before.len()..m.start()].contains('\n')
        };
        let capital = keep_sentence_capital && m.as_str().starts_with(char::is_uppercase) && starts_sentence();
        let mut letters = replacement.chars();
        match letters.next().filter(|_| capital) {
            Some(first) => {
                out.extend(first.to_uppercase());
                out.push_str(letters.as_str());
            }
            None => out.push_str(replacement),
        }
        last = m.end();
    }
    out.push_str(&text[last..]);
    out
}

/// Focused destination window in Quartz global coordinates (top-left origin).
/// Called on the main thread before showing the non-activating overlay.
#[cfg(target_os = "macos")]
pub(crate) fn focused_window_bounds() -> Option<(f64, f64, f64, f64)> {
    use accessibility_sys::AXUIElementCreateSystemWide;
    use core_foundation::base::{CFType, TCFType};
    use core_graphics::geometry::{CGPoint, CGSize};
    unsafe {
        let system = AXUIElementCreateSystemWide();
        if system.is_null() {
            return None;
        }
        let system = CFType::wrap_under_create_rule(system as _);
        // ax_copy puts the short timeout on system, app and window alike, so a
        // hung foreground app can't stall the main thread for seconds.
        let app = ax_copy(&system, "AXFocusedApplication")?;
        let window = ax_copy(&app, "AXFocusedWindow")?;
        let position = ax_copy(&window, "AXPosition")?;
        let size = ax_copy(&window, "AXSize")?;
        let point: CGPoint = ax_value(&position, accessibility_sys::kAXValueTypeCGPoint)?;
        let dimensions: CGSize = ax_value(&size, accessibility_sys::kAXValueTypeCGSize)?;
        (dimensions.width > 0.0 && dimensions.height > 0.0).then_some((
            point.x,
            point.y,
            dimensions.width,
            dimensions.height,
        ))
    }
}

/// Reads an AXValue of `kind` out of `value`, or None when `value` isn't an
/// AXValue at all (an app can answer AXPosition/AXSize with any CF type, and
/// AXValueGetType on a CFString or CFNull reads the wrong object layout).
/// `T` must be the plain C struct `kind` names (CGPoint for CGPoint, ...).
#[cfg(target_os = "macos")]
pub(crate) fn ax_value<T: Default>(
    value: &core_foundation::base::CFType,
    kind: accessibility_sys::AXValueType,
) -> Option<T> {
    use accessibility_sys::{AXValueGetType, AXValueGetTypeID, AXValueGetValue};
    use core_foundation::base::{CFGetTypeID, TCFType};
    unsafe {
        let raw = value.as_CFTypeRef();
        if raw.is_null() || CFGetTypeID(raw) != AXValueGetTypeID() || AXValueGetType(raw as _) != kind {
            return None;
        }
        let mut out = T::default();
        AXValueGetValue(raw as _, kind, &mut out as *mut T as _).then_some(out)
    }
}

#[cfg(test)]
mod context_tests {
    use super::*;

    #[test]
    fn test_apply_custom_vocabulary_casing() {
        let vocab = vec!["Taurscribe".to_string(), "useCallback".to_string()];
        let raw = "Welcome to taurscribe, make sure you use USECALLBACK here.";
        let cleaned = apply_custom_vocabulary_casing(raw, &vocab);
        assert_eq!(cleaned, "Welcome to Taurscribe, make sure you use useCallback here.");

        // An ordinary word in the dictionary doesn't take a sentence's capital away.
        let vocab = vec!["liability".to_string(), "élan".to_string(), "useCallback".to_string()];
        assert_eq!(
            apply_custom_vocabulary_casing(
                "Liability is limited. LIABILITY ends. The Liability clause. Élan!\nLiability",
                &vocab
            ),
            "Liability is limited. Liability ends. The liability clause. Élan!\nLiability"
        );
        assert_eq!(
            apply_custom_vocabulary_casing("Usecallback works.", &vocab),
            "useCallback works."
        );
    }

    #[test]
    fn a_dictionary_name_does_not_capitalise_contractions() {
        let casing = |text: &str, term: &str| apply_custom_vocabulary_casing(text, &[term.to_string()]);
        for (said, term, want) in [
            ("i don't think don is coming", "Don", "i don't think Don is coming"),
            ("we won't know until won calls", "Won", "we won't know until Won calls"),
            ("i can’t reach can today", "Can", "i can’t reach Can today"),
        ] {
            assert_eq!(casing(said, term), want);
        }
        // A possessive is still the name, as are quotes and a particle before it.
        assert_eq!(casing("that is don's car", "Don"), "that is Don's car");
        assert_eq!(casing("ask don’s team", "Don"), "ask Don’s team");
        assert_eq!(casing("say 'don' twice", "Don"), "say 'Don' twice");
        assert_eq!(casing("d'artagnan and o'brien", "Artagnan"), "d'Artagnan and o'brien");
        assert_eq!(casing("ask o'brien", "O'Brien"), "ask O'Brien");
    }

    #[test]
    fn vocabulary_casing_handles_symbols_and_dollar_signs() {
        let vocab = vec![
            "C++".to_string(),
            ".NET".to_string(),
            "$HOME".to_string(),
            "Node.js".to_string(),
        ];
        let raw = "we use c++ and .net, set $home, then run node.js";
        assert_eq!(
            apply_custom_vocabulary_casing(raw, &vocab),
            "we use C++ and .NET, set $HOME, then run Node.js"
        );
    }

    #[test]
    fn vocabulary_casing_only_matches_whole_words() {
        let vocab = vec!["Rust".to_string(), "C".to_string()];
        assert_eq!(
            apply_custom_vocabulary_casing("trust rust, crusty", &vocab),
            "trust Rust, crusty"
        );
        assert_eq!(apply_custom_vocabulary_casing("abc c++ c", &vocab), "abc C++ C");
        assert_eq!(
            apply_custom_vocabulary_casing("rust_lang rustacean", &vocab),
            "rust_lang rustacean"
        );
    }

    #[test]
    fn vocabulary_casing_handles_unicode_and_blank_terms() {
        let vocab = vec!["  ".to_string(), "Zoë".to_string(), "Café".to_string()];
        assert_eq!(
            apply_custom_vocabulary_casing("ask zoë at the café", &vocab),
            "ask Zoë at the Café"
        );
        assert_eq!(apply_custom_vocabulary_casing("zoëy", &vocab), "zoëy");
        assert_eq!(apply_custom_vocabulary_casing("", &vocab), "");
        assert_eq!(apply_custom_vocabulary_casing("same", &[]), "same");
    }

    #[test]
    fn prompt_includes_the_given_window_and_its_domain_words() {
        let vocab = vec!["Tauri".to_string()];
        let p = build_dynamic_prompt(&vocab, Some("  Visual Studio Code - main.rs  ")).unwrap();
        assert_eq!(
            p,
            "Tauri. Active: Visual Studio Code - main.rs. function, async, await, commit, merge, repo, branch, debug"
        );
        let only_window = build_dynamic_prompt(&[], Some("Finder")).unwrap();
        assert_eq!(only_window, "Active: Finder");
        assert!(build_dynamic_prompt(&[], Some("   ")).is_none());
    }

    #[test]
    fn main_thread_helper_returns_the_result_or_times_out() {
        use std::time::Duration;
        // Dispatcher that runs the job on another thread, like run_on_main_thread.
        let spawn = |job: Box<dyn FnOnce() + Send>| {
            std::thread::spawn(job);
            Ok(())
        };
        assert_eq!(run_via(spawn, || 41 + 1, Duration::from_secs(2)), Some(42));
        // A main thread that never runs the job must not hang the caller.
        let never = |job: Box<dyn FnOnce() + Send>| {
            std::mem::forget(job);
            Ok(())
        };
        let t = std::time::Instant::now();
        assert_eq!(run_via(never, || 1, Duration::from_millis(50)), None);
        assert!(t.elapsed() < Duration::from_secs(1));
        // Dispatch failure (e.g. app shutting down).
        assert_eq!(run_via(|_| Err("closed".into()), || 1, Duration::from_secs(1)), None);
    }

    #[test]
    fn prompt_skips_blank_vocab_and_joins_terms() {
        let vocab = vec![" Tauri ".to_string(), "".to_string(), "Rust".to_string()];
        assert_eq!(build_dynamic_prompt(&vocab, None).as_deref(), Some("Tauri, Rust"));
        assert!(build_dynamic_prompt(&["   ".to_string()], None).is_none());
    }

    #[test]
    fn prompt_truncation_keeps_utf8_valid() {
        let vocab: Vec<String> = (0..80).map(|i| format!("Café{i}🙂")).collect();
        let prompt = build_dynamic_prompt(&vocab, None).unwrap();
        assert!(prompt.len() <= 250 && prompt.ends_with("..."));
    }

    #[test]
    fn app_categories_cover_each_bucket() {
        assert_eq!(app_category_for("Microsoft Outlook"), "email");
        assert_eq!(app_category_for("Notion – Roadmap"), "notes");
        assert_eq!(app_category_for("Linear"), "calendar_task");
        assert_eq!(app_category_for("Microsoft Word - Report.docx"), "document");
        assert_eq!(app_category_for("DuckDuckGo"), "search");
        assert_eq!(app_category_for("Claude"), "ai_prompt");
        assert_eq!(app_category_for("zsh — 80x24"), "terminal");
        assert_eq!(app_category_for("lib.rs - taurscribe"), "code_editor");
        assert_eq!(app_category_for(""), "generic");
        // Whole-word matching: "things" in a sentence is still a word, but "Mailbox" is not "mail".
        assert_eq!(app_category_for("Mailbox Pro"), "generic");
    }

    #[test]
    fn domain_keywords_for_other_domains() {
        assert!(infer_domain_keywords("Epic Hyperspace - Clinical").contains(&"patient"));
        assert!(infer_domain_keywords("DocuSign Envelope").contains(&"clause"));
        assert!(infer_domain_keywords("Finder").is_empty());
    }

    #[test]
    fn unrelated_window_titles_do_not_add_domain_prompt_words() {
        for title in [
            "Epic Games Launcher",
            "Barcode Generator - Google Chrome",
            "Zip code lookup - Safari",
            "Steam - Teamspeak settings",
            "Reggae playlist - Spotify",
        ] {
            assert!(infer_domain_keywords(title).is_empty(), "{title}");
        }
    }

    #[test]
    fn words_inside_longer_words_do_not_pick_an_app_category() {
        // "code" in Barcode/Zip code, "teams" in Teamspeak, "epic" in Epic Games:
        // none is a code editor, chat app or medical record system.
        for title in [
            "Epic Games Launcher",
            "Barcode Generator",
            "Zip code lookup",
            "Teamspeak 3",
            "Reggae playlist - Spotify",
        ] {
            assert_eq!(app_category_for(title), "generic", "{title}");
        }
        // The real apps those words come from still match.
        assert_eq!(app_category_for("Microsoft Teams"), "chat");
        assert_eq!(app_category_for("Visual Studio Code"), "code_editor");
    }

    #[test]
    fn test_app_category_for() {
        assert_eq!(app_category_for("Slack"), "chat");
        assert_eq!(
            app_category_for("Google Chrome Inbox (3) - jane@acme.com - Gmail"),
            "email"
        );
        assert_eq!(app_category_for("Code main.rs — taurscribe"), "code_editor");
        assert_eq!(app_category_for("iTerm2"), "terminal");
        assert_eq!(app_category_for("Safari ChatGPT"), "ai_prompt");
        assert_eq!(app_category_for("Finder"), "generic");
        assert_eq!(app_category_for("Passwords"), "generic");
        assert_eq!(app_category_for("Request authorized"), "generic");
    }

    #[test]
    fn test_domain_inference_code_editor() {
        let kw = infer_domain_keywords("Visual Studio Code - main.rs");
        assert!(kw.contains(&"async"));
        assert!(kw.contains(&"commit"));
    }

    #[test]
    fn test_domain_inference_meeting() {
        let kw = infer_domain_keywords("Slack | #general | Taurscribe");
        assert!(kw.contains(&"agenda"));
        assert!(kw.contains(&"sync"));
    }

    #[test]
    fn test_build_dynamic_prompt_with_vocab() {
        let vocab = vec!["Taurscribe".to_string(), "Montalais".to_string()];
        let prompt = build_dynamic_prompt(&vocab, None).unwrap();
        assert!(prompt.contains("Taurscribe"));
        assert!(prompt.contains("Montalais"));
    }

    #[test]
    fn test_build_dynamic_prompt_empty() {
        let vocab: Vec<String> = Vec::new();
        assert!(build_dynamic_prompt(&vocab, None).is_none());
    }

    #[test]
    fn test_prompt_length_capping() {
        let long_vocab: Vec<String> = (0..50).map(|i| format!("SuperLongTechnicalWord_{i}")).collect();
        let prompt = build_dynamic_prompt(&long_vocab, None).unwrap();
        assert!(prompt.len() <= 250);
        assert!(prompt.ends_with("..."));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn ax_title_that_is_not_a_string_is_ignored() {
        use core_foundation::{base::TCFType, number::CFNumber, string::CFString};
        assert_eq!(
            owned_cf_string(CFString::new("Notes").as_CFType()).as_deref(),
            Some("Notes")
        );
        assert_eq!(owned_cf_string(CFNumber::from(42i32).as_CFType()), None);
    }
}
