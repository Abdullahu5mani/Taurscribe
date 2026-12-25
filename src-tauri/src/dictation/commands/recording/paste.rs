//! Pasting a finished dictation, which only a fresh grant allows.

use super::*;

/// Largest text `type_text` pastes. A long dictation is tens of KB; anything
/// near this is not a dictation.
pub(crate) const MAX_TYPE_TEXT_BYTES: usize = 512 * 1024;
/// How long a finished dictation's paste grant stays usable (it waits behind
/// earlier pastes and the text cleanup first).
pub(crate) const PASTE_GRANT_TTL: std::time::Duration = std::time::Duration::from_secs(10 * 60);
/// Grants kept at most; older ones are dropped first.
pub(crate) const MAX_PASTE_GRANTS: usize = 32;

/// One-time paste grants, one per finished dictation that has text: a paste
/// keystroke into whatever app is in front is only sent for a dictation that
/// just finished, not whenever a page script asks.
pub(super) static PASTE_GRANTS: Mutex<VecDeque<(String, std::time::Instant)>> = Mutex::new(VecDeque::new());

/// Adds a grant to `grants` and returns its token.
pub(crate) fn mint_paste_grant_in(
    grants: &mut VecDeque<(String, std::time::Instant)>,
    now: std::time::Instant,
) -> String {
    let token = format!("{:032x}", rand::random::<u128>());
    grants.push_back((token.clone(), now));
    while grants.len() > MAX_PASTE_GRANTS {
        grants.pop_front();
    }
    token
}

/// Uses up a live grant: the one named by `token`, or (callers that don't
/// pass one yet) the oldest. False when there is none.
pub(crate) fn redeem_paste_grant_in(
    grants: &mut VecDeque<(String, std::time::Instant)>,
    token: Option<&str>,
    now: std::time::Instant,
) -> bool {
    grants.retain(|(_, minted)| now.saturating_duration_since(*minted) < PASTE_GRANT_TTL);
    match token {
        Some(token) => match grants.iter().position(|(grant, _)| grant == token) {
            Some(index) => grants.remove(index).is_some(),
            None => false,
        },
        None => grants.pop_front().is_some(),
    }
}

/// A grant for one paste of a dictation that just finished.
pub(crate) fn mint_paste_grant() -> String {
    mint_paste_grant_in(&mut PASTE_GRANTS.lock_or_recover(), std::time::Instant::now())
}

/// Why `type_text` refuses a request (error code, message), or None to go
/// ahead. `redeem` runs last, so a refused request never uses up a grant.
pub(crate) fn type_text_refusal(
    from_main_window: bool,
    too_long: bool,
    redeem: impl FnOnce() -> bool,
) -> Option<(&'static str, &'static str)> {
    if !from_main_window {
        return Some(("paste_refused", "Only the main window can paste"));
    }
    if too_long {
        return Some(("paste_refused", "The text is too long to paste"));
    }
    if !redeem() {
        return Some(("paste_refused", "No finished dictation is waiting to be pasted"));
    }
    None
}

/// COMMAND: Insert text into the focused application.
/// macOS:         AXUIElement (kAXSelectedTextAttribute) — inserts at cursor, no clipboard touch
///                → fallback: clipboard + Cmd+V
/// Windows/Linux: clipboard save → set text → Ctrl+V → restore clipboard
/// Returns Err with a short error code on failure so the frontend can show
/// a "couldn't paste" indicator without silently dropping the transcript.
///
/// Only the main window may call it, with at most `MAX_TYPE_TEXT_BYTES`, and
/// each call uses up one paste grant from a finished dictation (`paste_token`
/// from `stop_recording`, or the oldest grant when the caller passes none).
/// With `only_into` (`target_window` from `stop_recording`) it types only while
/// that window is still in front: a call that started meanwhile gets nothing.
#[tauri::command]
pub async fn type_text(
    window: tauri::WebviewWindow,
    app: AppHandle,
    text: String,
    paste_token: Option<String>,
    only_into: Option<String>,
) -> Result<CommandResult<()>, String> {
    if text.trim().is_empty() || text.trim() == "[silence]" {
        return Ok(CommandResult::ok(()));
    }
    // The overlay (or any other window) can't paste, nor send a novel.
    let from_main_window = window.label() == "main";
    let too_long = text.len() > MAX_TYPE_TEXT_BYTES;
    if let Some((code, message)) = type_text_refusal(from_main_window, too_long, || {
        redeem_paste_grant_in(
            &mut PASTE_GRANTS.lock_or_recover(),
            paste_token.as_deref(),
            std::time::Instant::now(),
        )
    }) {
        log::warn!("[INSERT] Paste refused ({code}): {message}");
        return Ok(CommandResult::err(code, message));
    }
    let text_to_type = text.trim().to_string();
    // Answer as soon as the paste keystroke is out: the clipboard restore that
    // follows takes 300 ms (2.5 s for remote desktops), and the overlay should
    // say "Pasted" when the text lands, not when the clipboard is tidied up.
    let (pasted_tx, mut pasted_rx) = tokio::sync::oneshot::channel::<()>();
    let pasted_tx = std::sync::Mutex::new(Some(pasted_tx));
    let mut task = tauri::async_runtime::spawn_blocking(move || {
        if only_into.is_some_and(|window| crate::dictation::context::front_window_key(&app).as_ref() != Some(&window)) {
            return Err("window_changed".into());
        }
        let on_pasted = || {
            if let Some(tx) = pasted_tx.lock().unwrap_or_else(|e| e.into_inner()).take() {
                let _ = tx.send(());
            }
        };
        let result = crate::dictation::text_injection::insert_text(&app, &text_to_type, &on_pasted);
        if crate::dictation::text_injection::take_clipboard_restored() {
            crate::app::overlay::clipboard_restored(&app);
        }
        result
    });
    let finished = tokio::select! {
        signal = &mut pasted_rx => match signal {
            Ok(()) => return Ok(CommandResult::ok(())),
            Err(_) => (&mut task).await,
        },
        finished = &mut task => finished,
    };
    finished
        .map(|result| match result {
            Ok(()) => CommandResult::ok(()),
            Err(message) => {
                let code = match message.as_str() {
                    "secure_input" => "paste_blocked_secure_input",
                    "console" => "paste_blocked_console",
                    "elevated" => "paste_blocked_elevated",
                    "window_changed" => "paste_window_changed",
                    _ => "paste_failed",
                };
                // The frontend's own notice isn't in the log file; this is
                // what explains a failed paste afterwards.
                #[cfg(target_os = "windows")]
                let target = crate::dictation::text_injection::foreground_executable()
                    .map(|path| path.rsplit(['\\', '/']).next().unwrap_or_default().to_string())
                    .unwrap_or_else(|| "unknown app".into());
                #[cfg(not(target_os = "windows"))]
                let target = "the app in front";
                log::warn!("[INSERT] Paste into {target} failed ({code}): {message}");
                CommandResult::err(code, message)
            }
        })
        .map_err(|e| format!("thread_panic:{e:?}"))
}

/// Whether a paste is still holding the transcript on the clipboard; the
/// overlay stays up until the user's clipboard is back.
#[tauri::command]
pub fn clipboard_restore_pending() -> bool {
    crate::dictation::text_injection::clipboard_restore_pending()
}
