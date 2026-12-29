//! What a paste does to the clipboard: save every item and format on it, put
//! the transcript there marked so clipboard managers and the system clipboard
//! history leave it out, and later put the saved content back exactly.
//!
//! The restore is kept in one place (`PENDING`) so whichever comes first, the
//! paste's own restore or the app's exit cleanup, puts the clipboard back.
//! A crash in between leaves the transcript, but marked as transient.

use std::sync::{Mutex, MutexGuard};

/// Past this the snapshot isn't kept: the transcript stays on the clipboard
/// rather than a partial restore replacing what the user copied.
const MAX_SNAPSHOT_BYTES: usize = 100 * 1024 * 1024;

/// Counts the bytes a snapshot keeps against `MAX_SNAPSHOT_BYTES`.
#[derive(Default)]
struct Budget {
    used: usize,
}

impl Budget {
    /// Takes `bytes` more; false once they would pass the cap.
    fn take(&mut self, bytes: usize) -> bool {
        match self.used.checked_add(bytes) {
            Some(total) if total <= MAX_SNAPSHOT_BYTES => {
                self.used = total;
                true
            }
            _ => false,
        }
    }
}

#[derive(Clone)]
enum Snapshot {
    /// Nothing was on the clipboard: it is cleared again after the paste.
    Empty,
    Saved(platform::Saved),
    /// Too large, or nothing in it could be read: the transcript is left.
    Unrestorable(&'static str),
}

/// How our writes are labelled for other apps.
#[derive(Clone, Copy)]
struct Marks {
    /// Mark the content for clipboard managers and monitors to skip. Off for
    /// remote desktop clients: they send the clipboard to the remote computer
    /// by monitoring it, and one that honours the marks would never send it.
    hide_from_monitors: bool,
}

impl Marks {
    fn for_paste(remote_client: bool) -> Self {
        Self {
            hide_from_monitors: !remote_client,
        }
    }
}

/// What a paste wrote, to tell later whether anyone replaced it.
struct Written {
    token: platform::Token,
    text: String,
    remote_client: bool,
}

struct Pending {
    snapshot: Snapshot,
    written: Written,
    marks: Marks,
    /// The last clipboard change looked at by `follow_user_copy`.
    seen: platform::Token,
}

/// The restore still owed for the paste in progress.
static PENDING: Mutex<Option<Pending>> = Mutex::new(None);

fn pending() -> MutexGuard<'static, Option<Pending>> {
    PENDING.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether the saved clipboard goes back: only while the clipboard still holds
/// the paste's write. A remote desktop client may write the transcript back
/// after syncing it (a new change count with the same text); for a remote
/// paste the same text still counts as ours.
fn should_restore(unchanged: bool, remote_client: bool, holds_our_text: impl FnOnce() -> bool) -> bool {
    unchanged || (remote_client && holds_our_text())
}

/// Saves the clipboard, then puts `text` on it, marked as transient. Call with
/// the clipboard lock held.
pub(super) fn write_transcript(text: &str, remote_client: bool) -> Result<(), String> {
    stop_echo_watch();
    let marks = Marks::for_paste(remote_client);
    // A copy landing between the save and the write is saved again.
    for _ in 0..WRITE_TRIES {
        let before = platform::token();
        let mut snapshot = platform::take();
        if matches!(snapshot, Snapshot::Empty) {
            // macOS: an app that is copying empties the clipboard, then fills it.
            std::thread::sleep(COPY_TIME);
            snapshot = platform::take();
        }
        let token = match platform::write_text(text, marks, &before) {
            Ok(Some(token)) => token,
            Ok(None) => continue,
            Err(e) => {
                // The write may have emptied the clipboard before it failed.
                put_back(snapshot, marks, &platform::token());
                return Err(e);
            }
        };
        if let Snapshot::Unrestorable(why) = &snapshot {
            log::info!("[INSERT] The previous clipboard can't be restored after this paste: {why}");
        }
        *pending() = Some(Pending {
            snapshot,
            written: Written {
                token,
                text: text.to_owned(),
                remote_client,
            },
            marks,
            seen: token,
        });
        return Ok(());
    }
    Err("the clipboard kept changing".into())
}

/// How often a paste saves the clipboard again because it changed meanwhile.
const WRITE_TRIES: usize = 5;
/// How long an app may take between emptying the clipboard and filling it.
const COPY_TIME: std::time::Duration = std::time::Duration::from_millis(20);

/// What the user copied, when the clipboard holds something other than `text`.
/// None too when it couldn't be read, changed again while it was, or is empty:
/// an app may have only just started copying.
fn user_copy(text: &str, now: &platform::Token) -> Option<Snapshot> {
    let ours = match arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
        Ok(current) => same_text(&current, text),
        Err(arboard::Error::ContentNotAvailable) => false,
        Err(_) => return None,
    };
    if ours {
        return None;
    }
    let copy = platform::take();
    (platform::is_now(now) && !matches!(copy, Snapshot::Empty)).then_some(copy)
}

/// While a remote paste waits to restore: something the user copies becomes
/// what goes back, in case the remote computer's copy of the transcript then
/// lands on top of it. Call with the clipboard lock held.
pub(super) fn follow_user_copy() {
    let mut pending = pending();
    let Some(owed) = pending.as_mut() else { return };
    if platform::is_now(&owed.seen) {
        return;
    }
    let now = platform::token();
    if let Some(copy) = user_copy(&owed.written.text, &now) {
        owed.snapshot = copy;
        owed.seen = now;
    }
}

/// Puts back what the last paste saved, unless something newer was copied
/// since. Runs once per paste; later calls do nothing. Call with the clipboard
/// lock held. True when the saved clipboard went back.
pub(super) fn restore_pending() -> bool {
    let Some(Pending {
        snapshot,
        written,
        marks,
        ..
    }) = pending().take()
    else {
        return false;
    };
    let now = platform::token();
    let unchanged = platform::unchanged_since(&written.token, &written.text);
    if should_restore(unchanged, written.remote_client, || platform::holds_text(&written.text)) {
        // A remote desktop client may copy the transcript back from the
        // remote computer a few seconds later; watch for that and undo it.
        let echo = (written.remote_client && !matches!(snapshot, Snapshot::Unrestorable(_)))
            .then(|| (snapshot.clone(), written.text.clone()));
        if put_back(snapshot, marks, &now) {
            log::info!("[INSERT] Put the previous clipboard back");
            if let Some((snapshot, text)) = echo {
                watch_for_echo(snapshot, text, marks);
            }
            return true;
        }
        false
    } else {
        log::info!("[INSERT] The clipboard changed after the paste; leaving the newer content");
        false
    }
}

/// Whether the clipboard still holds the paste's transcript. Another app
/// reading it at that moment is not a change: that read is tried again.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
pub(super) fn holds_transcript() -> bool {
    let pending = pending();
    let Some(Pending { written, .. }) = pending.as_ref() else {
        return false;
    };
    if platform::unchanged_since(&written.token, &written.text) {
        return true;
    }
    for _ in 0..10 {
        match arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
            Ok(current) => return same_text(&current, &written.text),
            Err(arboard::Error::ContentNotAvailable) => return false,
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(20)),
        }
    }
    false
}

/// Drops the pending restore: newer content is on the clipboard.
pub(super) fn forget_pending() {
    pending().take();
}

/// Writes the saved clipboard back; true when it did. Anything copied since
/// `now` stays: getting hold of the clipboard can take a moment.
fn put_back(snapshot: Snapshot, marks: Marks, now: &platform::Token) -> bool {
    let result = match snapshot {
        Snapshot::Empty => platform::clear(now),
        Snapshot::Saved(saved) => platform::restore(saved, marks, now),
        Snapshot::Unrestorable(_) => return false,
    };
    match &result {
        Ok(true) => {}
        Ok(false) => log::info!("[INSERT] Something was copied just now; leaving it"),
        Err(e) => log::warn!("[INSERT] Couldn't restore the previous clipboard: {e}"),
    }
    result == Ok(true)
}

/// How long after the restore a remote client's copy of the transcript is undone.
const ECHO_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);
const ECHO_POLL: std::time::Duration = std::time::Duration::from_millis(100);
/// Raised by every paste, so a newer paste ends an older paste's watch.
static ECHO_WATCH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

pub(super) fn stop_echo_watch() {
    ECHO_WATCH.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
}

#[derive(Debug, PartialEq, Eq)]
enum EchoStep {
    Wait,
    /// The transcript came back: put the saved clipboard back again.
    Restore,
    /// Something else was copied: it is the user's, and what goes back from now on.
    Follow,
}

fn echo_step(changed: bool, holds_transcript: impl FnOnce() -> bool) -> EchoStep {
    if !changed {
        EchoStep::Wait
    } else if holds_transcript() {
        EchoStep::Restore
    } else {
        EchoStep::Follow
    }
}

/// The same words, whatever line endings or trailing newline the round trip
/// through the remote computer gave them.
fn same_text(a: &str, b: &str) -> bool {
    let tidy = |s: &str| s.replace("\r\n", "\n").trim_end().to_owned();
    tidy(a) == tidy(b)
}

/// For `ECHO_WINDOW` after the restore, puts the saved clipboard back again
/// whenever the transcript reappears on it (the remote computer's clipboard
/// synced back), and stops at the next paste. Something the user copies
/// meanwhile replaces the saved clipboard.
fn watch_for_echo(mut snapshot: Snapshot, text: String, marks: Marks) {
    use std::sync::atomic::Ordering;
    let generation = ECHO_WATCH.load(Ordering::SeqCst);
    let mut token = platform::token();
    let spawned = std::thread::Builder::new()
        .name("clipboard-echo".into())
        .spawn(move || {
            let until = std::time::Instant::now() + ECHO_WINDOW;
            while std::time::Instant::now() < until {
                std::thread::sleep(ECHO_POLL);
                let _guard = super::clipboard_lock();
                if ECHO_WATCH.load(Ordering::SeqCst) != generation {
                    return;
                }
                let changed = !platform::unchanged_since(&token, &text);
                let now = platform::token();
                let holds_transcript = || {
                    arboard::Clipboard::new()
                        .and_then(|mut c| c.get_text())
                        .is_ok_and(|current| same_text(&current, &text))
                };
                match echo_step(changed, holds_transcript) {
                    EchoStep::Wait => {}
                    // Linux can't tell a new copy from the one just put back.
                    EchoStep::Follow if cfg!(not(any(target_os = "macos", target_os = "windows"))) => return,
                    EchoStep::Follow => match user_copy(&text, &now) {
                        Some(Snapshot::Unrestorable(_)) => return,
                        Some(copy) => {
                            snapshot = copy;
                            token = now;
                        }
                        None => {}
                    },
                    EchoStep::Restore => {
                        log::info!(
                            "[INSERT] The remote desktop copied the transcript back; putting your clipboard back again"
                        );
                        if put_back(snapshot.clone(), marks, &now) {
                            token = platform::token();
                        } else if platform::is_now(&now) {
                            return;
                        }
                    }
                }
            }
        });
    if let Err(e) = spawned {
        log::warn!("[INSERT] Couldn't watch the clipboard after the paste: {e}");
    }
}

// ---------------------------------------------------------------------------
// macOS: every NSPasteboardItem with the data of all its types.
// ---------------------------------------------------------------------------

#[cfg(target_os = "macos")]
mod platform {
    use super::{Budget, Marks, Snapshot};
    use objc2::rc::{autoreleasepool, Retained};
    use objc2::runtime::ProtocolObject;
    use objc2_app_kit::{NSPasteboard, NSPasteboardItem, NSPasteboardTypeString, NSPasteboardWriting};
    use objc2_foundation::{NSArray, NSData, NSString};

    /// http://nspasteboard.org: Maccy, Raycast, Alfred, Paste, Pastebot and
    /// others skip pasteboard content carrying any of these types.
    pub(super) const HIDDEN_TYPES: [&str; 3] = [
        "org.nspasteboard.TransientType",
        "org.nspasteboard.ConcealedType",
        "org.nspasteboard.AutoGeneratedType",
    ];

    /// Each item's types with their data, in pasteboard order.
    #[derive(Clone)]
    pub(super) struct Saved {
        items: Vec<Vec<(String, Vec<u8>)>>,
    }

    /// The pasteboard's change count: every write by any app raises it.
    pub(super) type Token = isize;

    // Each call drains its own pool: these run on Tokio workers and up to 100
    // times on the clipboard-echo thread, none of which has a pool.
    pub(super) fn token() -> Token {
        autoreleasepool(|_| NSPasteboard::generalPasteboard().changeCount())
    }

    /// Nothing was copied since `token`.
    pub(super) fn is_now(token: &Token) -> bool {
        self::token() == *token
    }

    pub(super) fn unchanged_since(token: &Token, _text: &str) -> bool {
        autoreleasepool(|_| NSPasteboard::generalPasteboard().changeCount() == *token)
    }

    pub(super) fn holds_text(text: &str) -> bool {
        autoreleasepool(|_| {
            NSPasteboard::generalPasteboard()
                .stringForType(unsafe { NSPasteboardTypeString })
                .is_some_and(|current| current.to_string() == text)
        })
    }

    pub(super) fn take() -> Snapshot {
        autoreleasepool(|_| {
            let pasteboard = NSPasteboard::generalPasteboard();
            let Some(items) = pasteboard.pasteboardItems() else {
                return Snapshot::Unrestorable("the pasteboard couldn't be read");
            };
            if items.count() == 0 {
                return Snapshot::Empty;
            }
            let mut budget = Budget::default();
            let mut saved = Vec::new();
            for item in items.iter() {
                let mut kept = Vec::new();
                for kind in item.types().iter() {
                    // Promised data is produced here, by the app that copied it.
                    let Some(data) = item.dataForType(&kind) else {
                        continue;
                    };
                    if !budget.take(data.len()) {
                        return Snapshot::Unrestorable("it is larger than 100 MB");
                    }
                    kept.push((kind.to_string(), data.to_vec()));
                }
                if !kept.is_empty() {
                    saved.push(kept);
                }
            }
            if saved.is_empty() {
                Snapshot::Unrestorable("none of its data could be read")
            } else {
                Snapshot::Saved(Saved { items: saved })
            }
        })
    }

    /// The change it made, or None (nothing written) when `now` has passed.
    pub(super) fn write_text(text: &str, marks: Marks, now: &Token) -> Result<Option<Token>, String> {
        autoreleasepool(|_| {
            let item = NSPasteboardItem::new();
            if !item.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString }) {
                return Err("the transcript couldn't be put on a pasteboard item".into());
            }
            mark(&item, marks);
            write_items(vec![item], now)
        })
    }

    pub(super) fn restore(saved: Saved, marks: Marks, now: &Token) -> Result<bool, String> {
        autoreleasepool(|_| {
            let items = saved
                .items
                .into_iter()
                .map(|types| {
                    let item = NSPasteboardItem::new();
                    for (kind, data) in types {
                        item.setData_forType(&NSData::from_vec(data), &NSString::from_str(&kind));
                    }
                    mark(&item, marks);
                    item
                })
                .collect();
            write_items(items, now).map(|written| written.is_some())
        })
    }

    pub(super) fn clear(now: &Token) -> Result<bool, String> {
        autoreleasepool(|_| write_items(Vec::new(), now)).map(|written| written.is_some())
    }

    /// Adds the hidden types the item doesn't carry already: restored content
    /// keeps its own (a password manager's Concealed type stays as it was).
    fn mark(item: &NSPasteboardItem, marks: Marks) {
        if !marks.hide_from_monitors {
            return;
        }
        let present: Vec<String> = item.types().iter().map(|kind| kind.to_string()).collect();
        let empty = NSData::with_bytes(&[]);
        for kind in HIDDEN_TYPES {
            if !present.iter().any(|p| p == kind) {
                item.setData_forType(&empty, &NSString::from_str(kind));
            }
        }
    }

    /// Copies that landed between a check and the write right after it.
    #[cfg(test)]
    pub(super) static COLLISIONS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

    fn write_items(items: Vec<Retained<NSPasteboardItem>>, now: &Token) -> Result<Option<Token>, String> {
        let pasteboard = NSPasteboard::generalPasteboard();
        if pasteboard.changeCount() != *now {
            return Ok(None);
        }
        // The count of this very change: a copy right after it has a later one.
        let count = pasteboard.clearContents();
        if count != *now + 1 {
            // macOS can't lock the clipboard, so a copy landing in the fraction
            // of a millisecond since the check above can't be saved.
            log::warn!("[INSERT] Something copied at the same instant as the paste was lost");
            #[cfg(test)]
            COLLISIONS.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let written = Some(count);
        if items.is_empty() {
            return Ok(written);
        }
        let objects: Vec<Retained<ProtocolObject<dyn NSPasteboardWriting>>> =
            items.into_iter().map(ProtocolObject::from_retained).collect();
        if pasteboard.writeObjects(&NSArray::from_retained_slice(&objects)) {
            Ok(written)
        } else {
            Err("the pasteboard refused the write".into())
        }
    }
}

// ---------------------------------------------------------------------------
// Windows: every clipboard format, by its global memory or metafile bits.
// ---------------------------------------------------------------------------

/// How a clipboard format's data is held, and so how it is copied.
#[cfg_attr(not(target_os = "windows"), allow(dead_code))]
mod windows_formats {
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum Kind {
        /// An HGLOBAL: its bytes are copied.
        Global,
        /// CF_ENHMETAFILE: copied with GetEnhMetaFileBits.
        EnhMetafile,
        /// A GDI or owner-managed handle, or a format Windows synthesizes
        /// from one that is kept: left out.
        Skip,
    }

    pub(super) const CF_UNICODETEXT: u32 = 13;
    pub(super) const CF_ENHMETAFILE: u32 = 14;

    pub(super) fn kind(format: u32) -> Kind {
        match format {
            // CF_BITMAP (Windows synthesizes it from CF_DIB/CF_DIBV5, which are
            // listed and kept), CF_METAFILEPICT (holds an HMETAFILE; synthesized
            // from CF_ENHMETAFILE), CF_PALETTE.
            2 | 3 | 9 => Kind::Skip,
            CF_ENHMETAFILE => Kind::EnhMetafile,
            // CF_OWNERDISPLAY and the CF_DSP* formats: drawn by their owner.
            0x80..=0x8F => Kind::Skip,
            // CF_PRIVATEFIRST..LAST: the owner frees them; they may be anything.
            0x200..=0x2FF => Kind::Skip,
            // CF_GDIOBJFIRST..LAST: GDI object handles.
            0x300..=0x3FF => Kind::Skip,
            // Standard memory formats and every registered format (0xC000+).
            _ => Kind::Global,
        }
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use super::windows_formats::{kind, Kind, CF_ENHMETAFILE, CF_UNICODETEXT};
    use super::{Budget, Marks, Snapshot};
    use std::ffi::c_void;

    type Handle = *mut c_void;

    #[link(name = "user32")]
    extern "system" {
        fn OpenClipboard(owner: Handle) -> i32;
        fn CloseClipboard() -> i32;
        fn EmptyClipboard() -> i32;
        fn CountClipboardFormats() -> i32;
        fn EnumClipboardFormats(format: u32) -> u32;
        fn GetClipboardData(format: u32) -> Handle;
        fn SetClipboardData(format: u32, data: Handle) -> Handle;
        fn RegisterClipboardFormatW(name: *const u16) -> u32;
        fn GetClipboardOwner() -> Handle;
        fn IsHungAppWindow(window: Handle) -> i32;
        fn CreateWindowExW(
            ex_style: u32,
            class: *const u16,
            name: *const u16,
            style: u32,
            x: i32,
            y: i32,
            width: i32,
            height: i32,
            parent: Handle,
            menu: Handle,
            instance: Handle,
            param: Handle,
        ) -> Handle;
        fn DestroyWindow(window: Handle) -> i32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GlobalAlloc(flags: u32, bytes: usize) -> Handle;
        fn GlobalLock(memory: Handle) -> *mut c_void;
        fn GlobalUnlock(memory: Handle) -> i32;
        fn GlobalSize(memory: Handle) -> usize;
        fn GlobalFree(memory: Handle) -> Handle;
    }
    #[link(name = "gdi32")]
    extern "system" {
        fn GetEnhMetaFileBits(metafile: Handle, size: u32, data: *mut u8) -> u32;
        fn SetEnhMetaFileBits(size: u32, data: *const u8) -> Handle;
        fn DeleteEnhMetaFile(metafile: Handle) -> i32;
    }

    const GMEM_MOVEABLE: u32 = 0x0002;

    /// Registered formats Windows and clipboard managers read as "leave this
    /// out", each set to a DWORD 0. The first two cover Win+V history and the
    /// cloud clipboard; the last tells every clipboard monitor (Ditto and
    /// others) to ignore the content.
    const HISTORY_FORMATS: [&str; 2] = ["CanIncludeInClipboardHistory", "CanUploadToCloudClipboard"];
    const MONITOR_FORMAT: &str = "ExcludeClipboardContentFromMonitorProcessing";

    #[derive(Clone)]
    enum Data {
        Global(Vec<u8>),
        EnhMetafile(Vec<u8>),
    }

    /// Each format's data, in the order the clipboard listed them.
    #[derive(Clone)]
    pub(super) struct Saved {
        formats: Vec<(u32, Data)>,
    }

    /// The parent of a window that only ever gets messages: nothing on screen.
    const HWND_MESSAGE: Handle = -3isize as Handle;

    /// The clipboard sequence number: every write by any app raises it.
    pub(super) type Token = u32;

    pub(super) fn token() -> Token {
        super::super::clipboard_revision()
    }

    /// Nothing was copied since `token`.
    pub(super) fn is_now(token: &Token) -> bool {
        super::super::clipboard_revision() == *token
    }

    pub(super) fn unchanged_since(token: &Token, _text: &str) -> bool {
        super::super::clipboard_revision() == *token
    }

    pub(super) fn holds_text(text: &str) -> bool {
        arboard::Clipboard::new()
            .and_then(|mut c| c.get_text())
            .is_ok_and(|current| current == text)
    }

    /// The clipboard, open until dropped, in the name of a window of our own:
    /// Windows lets everyone who opens it without one in at the same time.
    struct Open {
        window: Handle,
    }

    impl Open {
        fn new() -> Result<Self, String> {
            let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
            let none = std::ptr::null_mut();
            let window = unsafe {
                CreateWindowExW(
                    0,
                    class.as_ptr(),
                    std::ptr::null(),
                    0,
                    0,
                    0,
                    0,
                    0,
                    HWND_MESSAGE,
                    none,
                    none,
                    none,
                )
            };
            // Another app may hold it for a moment (clipboard managers read
            // every change).
            for _ in 0..20 {
                if unsafe { OpenClipboard(window) } != 0 {
                    return Ok(Open { window });
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
            unsafe { DestroyWindow(window) };
            Err("another app has the clipboard open".into())
        }
    }

    impl Drop for Open {
        fn drop(&mut self) {
            unsafe {
                CloseClipboard();
                DestroyWindow(self.window);
            }
        }
    }

    pub(super) fn take() -> Snapshot {
        // Reading a delayed-rendered format waits for its owner to render it;
        // an owner that has stopped responding would hang the paste.
        let owner = unsafe { GetClipboardOwner() };
        if !owner.is_null() && unsafe { IsHungAppWindow(owner) } != 0 {
            return Snapshot::Unrestorable("the app that copied it isn't responding");
        }
        let Ok(_open) = Open::new() else {
            return Snapshot::Unrestorable("another app has the clipboard open");
        };
        if unsafe { CountClipboardFormats() } == 0 {
            return Snapshot::Empty;
        }
        let mut budget = Budget::default();
        let mut formats = Vec::new();
        let mut format = 0;
        loop {
            format = unsafe { EnumClipboardFormats(format) };
            if format == 0 {
                break;
            }
            let data = match kind(format) {
                Kind::Skip => continue,
                Kind::Global => read_global(format, &mut budget),
                Kind::EnhMetafile => read_enh_metafile(&mut budget),
            };
            match data {
                Ok(Some(data)) => formats.push((format, data)),
                Ok(None) => {}
                Err(()) => return Snapshot::Unrestorable("it is larger than 100 MB"),
            }
        }
        if formats.is_empty() {
            Snapshot::Unrestorable("none of its formats could be read")
        } else {
            Snapshot::Saved(Saved { formats })
        }
    }

    /// Err when over the size cap; None when the format has no readable data.
    fn read_global(format: u32, budget: &mut Budget) -> Result<Option<Data>, ()> {
        unsafe {
            let handle = GetClipboardData(format);
            if handle.is_null() {
                return Ok(None);
            }
            let size = GlobalSize(handle);
            if size == 0 {
                return Ok(None);
            }
            if !budget.take(size) {
                return Err(());
            }
            let pointer = GlobalLock(handle) as *const u8;
            if pointer.is_null() {
                return Ok(None);
            }
            let bytes = std::slice::from_raw_parts(pointer, size).to_vec();
            GlobalUnlock(handle);
            Ok(Some(Data::Global(bytes)))
        }
    }

    fn read_enh_metafile(budget: &mut Budget) -> Result<Option<Data>, ()> {
        unsafe {
            let handle = GetClipboardData(CF_ENHMETAFILE);
            if handle.is_null() {
                return Ok(None);
            }
            let size = GetEnhMetaFileBits(handle, 0, std::ptr::null_mut());
            if size == 0 {
                return Ok(None);
            }
            if !budget.take(size as usize) {
                return Err(());
            }
            let mut bits = vec![0u8; size as usize];
            if GetEnhMetaFileBits(handle, size, bits.as_mut_ptr()) != size {
                return Ok(None);
            }
            Ok(Some(Data::EnhMetafile(bits)))
        }
    }

    /// The change it made, or None when something was copied since `now` or
    /// right after the write.
    pub(super) fn write_text(text: &str, marks: Marks, now: &Token) -> Result<Option<Token>, String> {
        let open = Open::new()?;
        // Checked with the clipboard held: the copy may be what held it.
        if !is_now(now) {
            return Ok(None);
        }
        unsafe { EmptyClipboard() };
        let utf16: Vec<u8> = text
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(u16::to_ne_bytes)
            .collect();
        if !set_global(CF_UNICODETEXT, &utf16) {
            return Err("Windows refused the transcript".into());
        }
        mark(marks);
        drop(open);
        let written = token();
        // A copy between the two lines above would pass for the transcript.
        match arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
            Ok(current) if !super::same_text(&current, text) => Ok(None),
            Err(arboard::Error::ContentNotAvailable) => Ok(None),
            _ => Ok(Some(written)),
        }
    }

    pub(super) fn restore(saved: Saved, marks: Marks, now: &Token) -> Result<bool, String> {
        let _open = Open::new()?;
        if !is_now(now) {
            return Ok(false);
        }
        unsafe { EmptyClipboard() };
        let mut failed = 0;
        for (format, data) in &saved.formats {
            let ok = match data {
                Data::Global(bytes) => set_global(*format, bytes),
                Data::EnhMetafile(bits) => set_enh_metafile(bits),
            };
            failed += usize::from(!ok);
        }
        mark(marks);
        if failed > 0 {
            log::warn!(
                "[INSERT] {failed} of {} clipboard formats couldn't be restored",
                saved.formats.len()
            );
        }
        Ok(true)
    }

    pub(super) fn clear(now: &Token) -> Result<bool, String> {
        let _open = Open::new()?;
        if !is_now(now) {
            return Ok(false);
        }
        unsafe { EmptyClipboard() };
        Ok(true)
    }

    /// A test's stand-in for another app: takes the clipboard, spends `hold`
    /// putting its content together, then writes it.
    #[cfg(test)]
    pub(super) fn copy_slowly(text: &str, hold: std::time::Duration) {
        let _open = loop {
            if let Ok(open) = Open::new() {
                break open;
            }
        };
        std::thread::sleep(hold);
        unsafe { EmptyClipboard() };
        let utf16: Vec<u8> = text
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(u16::to_ne_bytes)
            .collect();
        assert!(
            set_global(CF_UNICODETEXT, &utf16),
            "{}",
            std::io::Error::last_os_error()
        );
    }

    /// Hides the content on the clipboard from history, the cloud clipboard
    /// and (unless a remote client has to see it) clipboard monitors. Restored
    /// content gets the same marks: it is in the history from when it was copied.
    fn mark(marks: Marks) {
        let zero = 0u32.to_ne_bytes();
        let monitor = marks.hide_from_monitors.then_some(MONITOR_FORMAT);
        for name in HISTORY_FORMATS.into_iter().chain(monitor) {
            let format = register(name);
            if format != 0 {
                set_global(format, &zero);
            }
        }
    }

    fn register(name: &str) -> u32 {
        let wide: Vec<u16> = name.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe { RegisterClipboardFormatW(wide.as_ptr()) }
    }

    /// Copies `bytes` into a new global block and hands it to the clipboard,
    /// which owns it from then on. The clipboard must be open.
    fn set_global(format: u32, bytes: &[u8]) -> bool {
        unsafe {
            let handle = GlobalAlloc(GMEM_MOVEABLE, bytes.len().max(1));
            if handle.is_null() {
                return false;
            }
            let pointer = GlobalLock(handle) as *mut u8;
            if pointer.is_null() {
                GlobalFree(handle);
                return false;
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), pointer, bytes.len());
            GlobalUnlock(handle);
            if SetClipboardData(format, handle).is_null() {
                GlobalFree(handle);
                return false;
            }
            true
        }
    }

    fn set_enh_metafile(bits: &[u8]) -> bool {
        unsafe {
            let handle = SetEnhMetaFileBits(bits.len() as u32, bits.as_ptr());
            if handle.is_null() {
                return false;
            }
            if SetClipboardData(CF_ENHMETAFILE, handle).is_null() {
                DeleteEnhMetaFile(handle);
                return false;
            }
            true
        }
    }
}

// ---------------------------------------------------------------------------
// Linux and other systems: best effort through arboard (text, HTML, image,
// file list). An X11/Wayland selection can offer more targets than these.
// ---------------------------------------------------------------------------

/// Which saved content goes back: arboard sets one kind per write (HTML
/// carries its text alternative). Files, then an image (a browser's "Copy
/// Image" also offers HTML), then HTML with its text, then text.
#[cfg_attr(any(target_os = "macos", target_os = "windows"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Primary {
    Files,
    Image,
    Html,
    Text,
}

#[cfg_attr(any(target_os = "macos", target_os = "windows"), allow(dead_code))]
fn primary(files: bool, image: bool, html: bool, text: bool) -> Option<Primary> {
    if files {
        Some(Primary::Files)
    } else if image {
        Some(Primary::Image)
    } else if html {
        Some(Primary::Html)
    } else if text {
        Some(Primary::Text)
    } else {
        None
    }
}

/// What kinds the clipboard offers, to tell our transcript from a newer copy.
#[cfg_attr(any(target_os = "macos", target_os = "windows"), allow(dead_code))]
struct Shape {
    text: Option<String>,
    other_kinds: bool,
}

#[cfg_attr(any(target_os = "macos", target_os = "windows"), allow(dead_code))]
impl Shape {
    /// Just our text: a newer copy of the same text with HTML or an image
    /// alongside (a browser selection) is someone else's.
    fn is_just(&self, text: &str) -> bool {
        !self.other_kinds && self.text.as_deref() == Some(text)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
mod platform {
    use super::{primary, Budget, Marks, Primary, Shape, Snapshot};
    use arboard::{Clipboard, Error, ImageData};
    use std::borrow::Cow;
    use std::path::PathBuf;

    #[derive(Clone)]
    pub(super) struct Saved {
        text: Option<String>,
        html: Option<String>,
        image: Option<ImageData<'static>>,
        files: Vec<PathBuf>,
    }

    /// No change counter: the content itself is compared.
    pub(super) type Token = ();

    pub(super) fn token() -> Token {}

    /// Changes can't be told apart without a counter.
    pub(super) fn is_now(_token: &Token) -> bool {
        true
    }

    /// Every read and write goes through the one handle kept for the life of
    /// the app: dropping the last handle stops serving the clipboard on X11.
    fn with<R>(f: impl FnOnce(&mut Clipboard) -> Result<R, Error>) -> Result<R, String> {
        crate::dictation::text_injection::with_persistent_clipboard(f).map_err(|e| match e {
            crate::dictation::text_injection::PersistentClipboardError::Init(e)
            | crate::dictation::text_injection::PersistentClipboardError::Op(e) => e.to_string(),
        })
    }

    pub(super) fn unchanged_since(_token: &Token, text: &str) -> bool {
        with(|c| Ok(shape(c).is_just(text))).unwrap_or(false)
    }

    pub(super) fn holds_text(text: &str) -> bool {
        with(|c| c.get_text()).is_ok_and(|current| current == text)
    }

    fn shape(c: &mut Clipboard) -> Shape {
        let text = c.get_text().ok();
        let other_kinds =
            c.get().html().is_ok() || c.get().file_list().is_ok_and(|files| !files.is_empty()) || c.get_image().is_ok();
        Shape { text, other_kinds }
    }

    /// Some(value) when present; None when absent, noting a failed read.
    fn read<T>(result: Result<T, Error>, unreadable: &mut bool) -> Option<T> {
        match result {
            Ok(value) => Some(value),
            Err(Error::ContentNotAvailable) => None,
            Err(_) => {
                *unreadable = true;
                None
            }
        }
    }

    pub(super) fn take() -> Snapshot {
        let mut unreadable = false;
        let Ok((text, html, files, image)) = with(|c| {
            Ok((
                read(c.get_text(), &mut unreadable),
                read(c.get().html(), &mut unreadable),
                read(c.get().file_list(), &mut unreadable).unwrap_or_default(),
                read(c.get_image(), &mut unreadable),
            ))
        }) else {
            return Snapshot::Unrestorable("the clipboard isn't available");
        };
        if text.is_none() && html.is_none() && files.is_empty() && image.is_none() {
            // Empty only when every read said so: a failed read must not get
            // the user's clipboard cleared.
            return if unreadable {
                Snapshot::Unrestorable("it couldn't be read")
            } else {
                Snapshot::Empty
            };
        }
        let mut budget = Budget::default();
        let size = text.as_ref().map_or(0, String::len)
            + html.as_ref().map_or(0, String::len)
            + image.as_ref().map_or(0, |i| i.bytes.len());
        if !budget.take(size) {
            return Snapshot::Unrestorable("it is larger than 100 MB");
        }
        Snapshot::Saved(Saved {
            text,
            html,
            image,
            files,
        })
    }

    fn set(c: &mut Clipboard, marks: Marks) -> arboard::Set<'_> {
        let set = c.set();
        #[cfg(target_os = "linux")]
        if marks.hide_from_monitors {
            // KDE's x-kde-passwordManagerHint = secret: Klipper and others skip it.
            use arboard::SetExtLinux;
            return set.exclude_from_history();
        }
        #[cfg(not(target_os = "linux"))]
        let _ = marks;
        set
    }

    pub(super) fn write_text(text: &str, marks: Marks, _now: &Token) -> Result<Option<Token>, String> {
        with(|c| set(c, marks).text(text)).map(Some)
    }

    pub(super) fn restore(saved: Saved, marks: Marks, _now: &Token) -> Result<bool, String> {
        let which = primary(
            !saved.files.is_empty(),
            saved.image.is_some(),
            saved.html.is_some(),
            saved.text.is_some(),
        );
        with(|c| match (which, saved) {
            (Some(Primary::Files), Saved { files, .. }) => set(c, marks).file_list(&files),
            (Some(Primary::Image), Saved { image: Some(image), .. }) => set(c, marks).image(ImageData {
                width: image.width,
                height: image.height,
                bytes: Cow::Borrowed(&image.bytes),
            }),
            (
                Some(Primary::Html),
                Saved {
                    html: Some(html), text, ..
                },
            ) => set(c, marks).html(html, text),
            (Some(Primary::Text), Saved { text: Some(text), .. }) => set(c, marks).text(text),
            _ => Ok(()),
        })
        .map(|()| true)
    }

    pub(super) fn clear(_now: &Token) -> Result<bool, String> {
        with(|c| c.clear()).map(|()| true)
    }
}

#[cfg(test)]
mod echo_tests {
    use super::{echo_step, EchoStep};

    #[test]
    fn the_transcript_coming_back_is_undone_and_anything_else_is_kept() {
        assert_eq!(echo_step(false, || unreachable!()), EchoStep::Wait);
        assert_eq!(echo_step(true, || true), EchoStep::Restore);
        assert_eq!(echo_step(true, || false), EchoStep::Follow);
    }

    #[test]
    fn a_transcript_back_from_windows_still_counts_as_the_transcript() {
        assert!(super::same_text("first line\r\nsecond\r\n", "first line\nsecond"));
        assert!(!super::same_text("something you copied", "first line\nsecond"));
    }
}

#[cfg(test)]
mod tests {
    use super::windows_formats::{kind, Kind};
    use super::*;

    #[test]
    fn the_size_cap_stops_at_100_mb() {
        let mut budget = Budget::default();
        assert!(budget.take(60 * 1024 * 1024));
        assert!(budget.take(40 * 1024 * 1024), "exactly 100 MB fits");
        assert!(!budget.take(1), "one byte more doesn't");
        let mut budget = Budget::default();
        assert!(!budget.take(usize::MAX), "no overflow");
        assert!(budget.take(0));
    }

    #[test]
    fn restore_only_while_the_clipboard_holds_the_paste() {
        let never = || -> bool { panic!("text compared for an unchanged clipboard") };
        assert!(should_restore(true, false, never));
        assert!(should_restore(true, true, never));
        // A newer copy, even of the same text, is the user's.
        assert!(!should_restore(false, false, || true));
        // A remote client's write-back of our own text isn't.
        assert!(should_restore(false, true, || true));
        assert!(!should_restore(false, true, || false));
    }

    #[test]
    fn remote_clients_see_the_transcript() {
        assert!(Marks::for_paste(false).hide_from_monitors);
        assert!(!Marks::for_paste(true).hide_from_monitors);
    }

    #[test]
    fn windows_handle_formats_are_left_out() {
        for format in [2, 3, 9, 0x80, 0x82, 0x83, 0x8E, 0x200, 0x2FF, 0x300, 0x3FF] {
            assert_eq!(kind(format), Kind::Skip, "{format:#x}");
        }
        // CF_TEXT, CF_DIB, CF_UNICODETEXT, CF_HDROP, CF_LOCALE, CF_DIBV5, and
        // registered formats such as "HTML Format" or "Rich Text Format".
        for format in [1, 8, 13, 15, 16, 17, 0xC000, 0xC1A5, 0xFFFF] {
            assert_eq!(kind(format), Kind::Global, "{format:#x}");
        }
        assert_eq!(kind(14), Kind::EnhMetafile);
    }

    #[test]
    fn linux_restores_the_richest_kind() {
        assert_eq!(primary(true, false, false, true), Some(Primary::Files));
        assert_eq!(primary(false, true, true, false), Some(Primary::Image));
        assert_eq!(primary(false, false, true, true), Some(Primary::Html));
        assert_eq!(primary(false, false, false, true), Some(Primary::Text));
        assert_eq!(primary(false, false, false, false), None);
    }

    #[test]
    fn a_newer_rich_copy_of_the_same_text_is_not_ours() {
        let ours = Shape {
            text: Some("hello".into()),
            other_kinds: false,
        };
        assert!(ours.is_just("hello"));
        assert!(!ours.is_just("hello world"));
        let browser_copy = Shape {
            text: Some("hello".into()),
            other_kinds: true,
        };
        assert!(!browser_copy.is_just("hello"));
        let image = Shape {
            text: None,
            other_kinds: true,
        };
        assert!(!image.is_just("hello"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn transcripts_carry_every_nspasteboard_marker() {
        assert_eq!(
            platform::HIDDEN_TYPES,
            [
                "org.nspasteboard.TransientType",
                "org.nspasteboard.ConcealedType",
                "org.nspasteboard.AutoGeneratedType",
            ]
        );
    }

    /// "Copy Last Transcript" right after a Jump paste puts the transcript on
    /// the clipboard, exactly what the echo watch undoes.
    /// Writes to the real clipboard: run by hand with `--ignored`.
    #[test]
    #[ignore = "uses the system clipboard"]
    fn a_copy_from_taurscribe_after_a_remote_paste_stays() {
        let lock = || {
            crate::dictation::text_injection::CLIPBOARD_LOCK
                .lock()
                .unwrap_or_else(|e| e.into_inner())
        };
        let mut c = arboard::Clipboard::new().unwrap();
        for after_the_restore in [true, false] {
            {
                let _guard = lock();
                c.set_text("before").unwrap();
                write_transcript("the transcript", true).unwrap();
                assert!(holds_transcript());
                if after_the_restore {
                    assert!(restore_pending());
                }
            }
            crate::dictation::text_injection::copy_text("the transcript".into()).unwrap();
            {
                let _guard = lock();
                assert!(!restore_pending(), "nothing is owed any more");
            }
            std::thread::sleep(ECHO_POLL * 5);
            assert_eq!(c.get_text().unwrap(), "the transcript");
        }
        // Without a copy, the same text coming back is still undone.
        {
            let _guard = lock();
            c.set_text("before").unwrap();
            write_transcript("the transcript", true).unwrap();
            assert!(restore_pending());
            c.set_text("the transcript").unwrap();
        }
        std::thread::sleep(ECHO_POLL * 5);
        assert_eq!(c.get_text().unwrap(), "before");
        stop_echo_watch();
    }

    /// One test's turn on the clipboard they all share. None unless nobody's
    /// clipboard is in use: only GitHub's machines and the test VMs.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    fn clipboard_turn() -> Option<MutexGuard<'static, ()>> {
        static TURN: Mutex<()> = Mutex::new(());
        ["GITHUB_ACTIONS", "TAURSCRIBE_CLIPBOARD_TESTS"]
            .iter()
            .any(|name| std::env::var_os(name).is_some())
            .then(|| TURN.lock().unwrap_or_else(|e| e.into_inner()))
    }

    /// A second program that copies when told to, as another app does. (Two
    /// threads of one program can hold the Windows clipboard at the same time.)
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    struct OtherApp {
        program: std::process::Child,
        answers: std::io::BufReader<std::process::ChildStdout>,
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    impl OtherApp {
        fn start() -> Self {
            use std::process::{Command, Stdio};
            let (_, module) = module_path!().split_once("::").unwrap();
            let mut program = Command::new(std::env::current_exe().unwrap())
                .args([&format!("{module}::other_app"), "--exact", "--ignored", "--nocapture"])
                .env("TAURSCRIBE_OTHER_APP", "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let answers = std::io::BufReader::new(program.stdout.take().unwrap());
            Self { program, answers }
        }

        /// Copies `text` after `delay_us`. Windows: holds the clipboard open
        /// for `hold_ms` first, as an app busy putting its content together does.
        fn begin_copy(&mut self, text: &str, delay_us: u64, hold_ms: u64) {
            use std::io::Write;
            let order = format!("{delay_us}\t{hold_ms}\t{text}\n");
            self.program
                .stdin
                .as_mut()
                .unwrap()
                .write_all(order.as_bytes())
                .unwrap();
        }

        fn copied(&mut self) {
            use std::io::BufRead;
            let mut line = String::new();
            while !line.contains("copied!") {
                line.clear();
                assert_ne!(self.answers.read_line(&mut line).unwrap(), 0, "the other app is gone");
            }
        }

        fn copy(&mut self, text: &str) {
            self.begin_copy(text, 0, 0);
            self.copied();
        }
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    impl Drop for OtherApp {
        fn drop(&mut self) {
            drop(self.program.stdin.take());
            let _ = self.program.wait();
        }
    }

    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    #[ignore = "started by OtherApp"]
    fn other_app() {
        if std::env::var_os("TAURSCRIBE_OTHER_APP").is_none() {
            return;
        }
        for order in std::io::stdin().lines() {
            let order = order.unwrap();
            let mut parts = order.splitn(3, '\t');
            let mut number = || parts.next().unwrap().parse::<u64>().unwrap();
            std::thread::sleep(std::time::Duration::from_micros(number()));
            let hold = std::time::Duration::from_millis(number());
            let text = parts.next().unwrap();
            #[cfg(target_os = "windows")]
            platform::copy_slowly(text, hold);
            #[cfg(target_os = "macos")]
            {
                std::thread::sleep(hold);
                // Fails when Taurscribe empties the clipboard in the middle of
                // it; the test then finds the copy missing.
                let _ = arboard::Clipboard::new().unwrap().set_text(text);
            }
            println!("copied!");
        }
    }

    /// A copy made at any moment around a paste is what ends up on the clipboard.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn a_copy_at_any_moment_of_a_paste_is_kept() {
        use std::time::Duration;
        let Some(_turn) = clipboard_turn() else { return };
        let lock = || super::super::clipboard_lock();
        let mut other_app = OtherApp::start();
        let mut lost = Vec::new();
        for round in 0..200u64 {
            let remote = round % 2 == 1;
            let copied = format!("copied {round}");
            other_app.copy("before");
            // From before the transcript is written to after the restore.
            other_app.begin_copy(&copied, round * 200, round % 4 * 5);
            {
                let _guard = lock();
                write_transcript("the transcript", remote).unwrap();
            }
            std::thread::sleep(Duration::from_millis(20));
            {
                let _guard = lock();
                restore_pending();
            }
            other_app.copied();
            stop_echo_watch();
            let now = arboard::Clipboard::new().unwrap().get_text().unwrap_or_default();
            if now != copied {
                lost.push((round, now));
            }
        }
        #[cfg(target_os = "windows")]
        let unavoidable = 0;
        #[cfg(target_os = "macos")]
        let unavoidable = platform::COLLISIONS.load(std::sync::atomic::Ordering::SeqCst);
        println!("{} of 200 copies lost, {unavoidable} unavoidable", lost.len());
        assert!(lost.len() <= unavoidable, "{unavoidable} unavoidable, lost: {lost:?}");
    }

    /// The remote computer sends the transcript back on top of what the user
    /// just copied: the copy returns, not what was there before the dictation.
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    #[test]
    fn a_copy_buried_by_the_remote_computer_comes_back() {
        let Some(_turn) = clipboard_turn() else { return };
        let lock = || super::super::clipboard_lock();
        let text = || arboard::Clipboard::new().unwrap().get_text().unwrap();
        let mut other_app = OtherApp::start();
        let paste = |other_app: &mut OtherApp| {
            other_app.copy("before");
            let _guard = lock();
            write_transcript("the transcript", true).unwrap();
        };
        // While the paste still waits to restore.
        paste(&mut other_app);
        other_app.copy("copied");
        {
            let _guard = lock();
            follow_user_copy();
        }
        other_app.copy("the transcript ");
        {
            let _guard = lock();
            follow_user_copy();
        }
        other_app.copy("the transcript");
        {
            let _guard = lock();
            assert!(restore_pending());
        }
        assert_eq!(text(), "copied");
        stop_echo_watch();
        // After the restore.
        paste(&mut other_app);
        {
            let _guard = lock();
            assert!(restore_pending());
        }
        other_app.copy("copied later");
        std::thread::sleep(ECHO_POLL * 5);
        other_app.copy("the transcript");
        std::thread::sleep(ECHO_POLL * 5);
        assert_eq!(text(), "copied later");
        stop_echo_watch();
    }

    /// Writes to the real clipboard: run by hand with `--ignored`.
    #[test]
    #[ignore = "uses the system clipboard"]
    fn the_previous_clipboard_comes_back_exactly() {
        let _guard = crate::dictation::text_injection::CLIPBOARD_LOCK
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let mut c = arboard::Clipboard::new().unwrap();
        c.set_html("<b>bold</b>", Some("bold")).unwrap();
        write_transcript("the transcript", false).unwrap();
        assert_eq!(c.get_text().unwrap(), "the transcript");
        restore_pending();
        assert_eq!(c.get_text().unwrap(), "bold");
        assert!(c.get().html().unwrap().contains("<b>bold</b>"));

        c.clear().unwrap();
        write_transcript("the transcript", false).unwrap();
        restore_pending();
        assert!(c.get_text().is_err(), "an empty clipboard stays empty");

        c.set_text("before").unwrap();
        write_transcript("the transcript", false).unwrap();
        c.set_text("the transcript").unwrap();
        restore_pending();
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        assert_eq!(c.get_text().unwrap(), "before", "Linux compares content only");
        #[cfg(any(target_os = "macos", target_os = "windows"))]
        assert_eq!(c.get_text().unwrap(), "the transcript", "a newer copy wins");
    }
}
