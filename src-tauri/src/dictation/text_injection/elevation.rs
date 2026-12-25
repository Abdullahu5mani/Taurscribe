//! Windows: is the window in front running as administrator while Taurscribe
//! is not? Windows drops keystrokes sent up to such a window and still reports
//! them as sent, so a paste there has to be refused beforehand.
use std::ffi::c_void;

type Handle = *mut c_void;

#[link(name = "user32")]
extern "system" {
    fn GetWindowThreadProcessId(window: Handle, process_id: *mut u32) -> u32;
}
#[link(name = "kernel32")]
extern "system" {
    fn OpenProcess(access: u32, inherit: i32, process_id: u32) -> Handle;
    fn GetCurrentProcess() -> Handle;
    fn CloseHandle(handle: Handle) -> i32;
    fn GetLastError() -> u32;
}
#[link(name = "advapi32")]
extern "system" {
    fn OpenProcessToken(process: Handle, access: u32, token: *mut Handle) -> i32;
    fn GetTokenInformation(token: Handle, class: i32, info: *mut c_void, size: u32, needed: *mut u32) -> i32;
    fn GetSidSubAuthorityCount(sid: *mut c_void) -> *mut u8;
    fn GetSidSubAuthority(sid: *mut c_void, index: u32) -> *mut u32;
}

const PROCESS_QUERY_LIMITED_INFORMATION: u32 = 0x1000;
const TOKEN_QUERY: u32 = 0x0008;
const TOKEN_INTEGRITY_LEVEL: i32 = 25;
const ERROR_ACCESS_DENIED: u32 = 5;

/// The integrity level of a process (0x2000 for a normal app, 0x3000 for one
/// run as administrator), or the Windows error.
unsafe fn integrity_level(process: Handle) -> Result<u32, u32> {
    let mut token: Handle = std::ptr::null_mut();
    if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
        return Err(GetLastError());
    }
    // A TOKEN_MANDATORY_LABEL (a pointer to a SID, then the SID); u64s keep it aligned.
    let mut label = [0u64; 16];
    let mut needed = 0;
    let read = GetTokenInformation(
        token,
        TOKEN_INTEGRITY_LEVEL,
        label.as_mut_ptr().cast(),
        std::mem::size_of_val(&label) as u32,
        &mut needed,
    );
    let error = GetLastError();
    CloseHandle(token);
    if read == 0 {
        return Err(error);
    }
    let sid = label[0] as *mut c_void;
    let count = *GetSidSubAuthorityCount(sid) as u32;
    Ok(*GetSidSubAuthority(sid, count.saturating_sub(1)))
}

/// Whether `window` belongs to a process Windows keeps our keystrokes from.
/// False when that can't be told.
pub(super) fn refuses_our_keys(window: *mut c_void) -> bool {
    unsafe {
        let mut process_id = 0;
        GetWindowThreadProcessId(window, &mut process_id);
        let Ok(ours) = integrity_level(GetCurrentProcess()) else {
            return false;
        };
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, process_id);
        if process.is_null() {
            return false;
        }
        let theirs = integrity_level(process);
        CloseHandle(process);
        match theirs {
            Ok(level) => level > ours,
            // A normal app may not read an administrator's token.
            Err(error) => error == ERROR_ACCESS_DENIED,
        }
    }
}
