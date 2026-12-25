//! Reads a browser's visible call pages over UI Automation. What the pages say
//! is judged in `meeting_pages.rs`.

#[cfg(test)]
pub(super) use super::pages::seed_rooms;
pub(super) use super::pages::{active_call, forget, state};
use super::pages::{read_page, Observed, Page};
use super::platforms::page_key;
use std::collections::HashMap;
use windows::core::{Interface, BSTR, VARIANT};
use windows::Win32::Foundation::{BOOL, HWND, LPARAM, TRUE};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomation2, IUIAutomationElement, TreeScope_Descendants, UIA_ButtonControlTypeId,
    UIA_ControlTypePropertyId, UIA_DocumentControlTypeId, UIA_NamePropertyId, UIA_TextControlTypeId,
    UIA_ValueValuePropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GetWindowThreadProcessId, IsWindowVisible};

/// COM for the calling thread, given back when the read ends.
struct Com(bool);

impl Com {
    fn start() -> Self {
        // A thread already set up another way can still be used, not uninitialized.
        Self(unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok())
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() };
        }
    }
}

pub(super) fn observe(pid: u32) -> Observed {
    let _com = Com::start();
    let mut seen = Observed::default();
    let mut pages = HashMap::new();
    if let Err(error) = read_windows(pid, &mut pages) {
        log::debug!("[MEETING] Couldn't read the browser's pages: {error}");
    }
    seen.rooms = pages.into_iter().map(|(id, page)| read_page(pid, id, page)).collect();
    seen
}

fn read_windows(pid: u32, pages: &mut HashMap<String, Page>) -> windows::core::Result<()> {
    let automation: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER) }?;
    // A browser that stops responding must not stall detection.
    if let Ok(automation) = automation.cast::<IUIAutomation2>() {
        unsafe {
            automation.SetConnectionTimeout(1000)?;
            automation.SetTransactionTimeout(1000)?;
        }
    }
    for window in windows_of(pid) {
        // One window that can't be read says nothing about the others.
        if let Err(error) = read_window(&automation, window, pages) {
            log::debug!("[MEETING] Couldn't read a browser window: {error}");
        }
    }
    Ok(())
}

fn read_window(
    automation: &IUIAutomation,
    window: HWND,
    pages: &mut HashMap<String, Page>,
) -> windows::core::Result<()> {
    unsafe {
        let of_type = |kind: i32| automation.CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(kind));
        let root = automation.ElementFromHandle(window)?;
        let documents = root.FindAll(TreeScope_Descendants, &of_type(UIA_DocumentControlTypeId.0)?)?;
        let controls =
            automation.CreateOrCondition(&of_type(UIA_ButtonControlTypeId.0)?, &of_type(UIA_TextControlTypeId.0)?)?;
        // Names and kinds come with the search, not one call per element.
        let wanted = automation.CreateCacheRequest()?;
        wanted.AddProperty(UIA_NamePropertyId)?;
        wanted.AddProperty(UIA_ControlTypePropertyId)?;
        for index in 0..documents.Length()? {
            let document = documents.GetElement(index)?;
            let url = text_property(&document);
            // Other pages and their potentially similar buttons are irrelevant.
            let Some(key) = page_key(&url) else { continue };
            let page = pages.entry(key).or_default();
            if page.url.is_empty() {
                page.title = document.CurrentName().map(|name| name.to_string()).unwrap_or_default();
                page.url = url;
            }
            let found = document.FindAllBuildCache(TreeScope_Descendants, &controls, &wanted)?;
            for index in 0..found.Length()? {
                let element = found.GetElement(index)?;
                let name = element.CachedName().map(|name| name.to_string()).unwrap_or_default();
                if name.is_empty() || name.len() >= 300 {
                    continue;
                }
                if element.CachedControlType()? == UIA_ButtonControlTypeId {
                    page.labels.push(name);
                } else {
                    page.texts.push(name);
                }
            }
        }
    }
    Ok(())
}

/// A document's address, which browsers give as its value.
fn text_property(element: &IUIAutomationElement) -> String {
    unsafe { element.GetCurrentPropertyValue(UIA_ValueValuePropertyId) }
        .ok()
        .and_then(|value| BSTR::try_from(&value).ok())
        .map(|text| text.to_string())
        .unwrap_or_default()
}

/// The visible top-level windows of a process.
fn windows_of(pid: u32) -> Vec<HWND> {
    unsafe extern "system" fn collect(window: HWND, param: LPARAM) -> BOOL {
        let (pid, windows) = unsafe { &mut *(param.0 as *mut (u32, Vec<HWND>)) };
        let mut owner = 0;
        unsafe { GetWindowThreadProcessId(window, Some(&mut owner)) };
        if owner == *pid && unsafe { IsWindowVisible(window) }.as_bool() {
            windows.push(window);
        }
        TRUE
    }
    let mut found = (pid, Vec::new());
    let _ = unsafe { EnumWindows(Some(collect), LPARAM(&mut found as *mut _ as isize)) };
    found.1
}
