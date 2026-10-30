//! macOS: the icon of the app a meeting is captured from (Chrome, Zoom, Slack…),
//! with a status dot, for the menu-bar tray icon.
//!
//! The icon comes from the app bundle's `.icns` (decoded in process, cached per
//! app), so no third-party logos ship with Taurscribe.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use tauri::image::Image;

use super::status::{draw_dot, Dot};

const PX: u32 = 44; // @2x menu-bar size

static CACHE: Mutex<Option<HashMap<(PathBuf, Dot), Image<'static>>>> = Mutex::new(None);

/// The meeting app's icon with a status dot, or None when the app or its icon
/// can't be found (the caller then uses a generic call icon).
pub fn meeting_app_icon(app_name: Option<&str>, pid: Option<u32>, dot: Dot) -> Option<Image<'static>> {
    let bundle = bundle_for(pid, app_name)?;
    let mut guard = CACHE.lock().ok()?;
    let cache = guard.get_or_insert_with(HashMap::new);
    if let Some(img) = cache.get(&(bundle.clone(), dot)) {
        return Some(img.clone());
    }
    let img = compose(&icon_png(&bundle)?, dot)?;
    cache.insert((bundle, dot), img.clone());
    Some(img)
}

/// Display name of the app bundle behind a meeting (e.g. "Google Chrome").
pub fn app_display_name(app_name: Option<&str>, pid: Option<u32>) -> Option<String> {
    bundle_for(pid, app_name)?
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
}

fn bundle_for(pid: Option<u32>, app_name: Option<&str>) -> Option<PathBuf> {
    if let Some(pid) = pid {
        let mut sys = sysinfo::System::new();
        let spid = sysinfo::Pid::from_u32(pid);
        sys.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[spid]), true);
        if let Some(exe) = sys.process(spid).and_then(|p| p.exe()) {
            let bundle = crate::audio_dual_channel::app_bundle_path(exe);
            if bundle.extension().is_some_and(|e| e == "app") {
                return Some(bundle);
            }
        }
    }
    let name = app_name?.trim();
    if name.is_empty() {
        return None;
    }
    let home = dirs::home_dir().unwrap_or_default();
    [
        PathBuf::from("/Applications"),
        PathBuf::from("/System/Applications"),
        home.join("Applications"),
    ]
    .into_iter()
    .map(|dir| dir.join(format!("{name}.app")))
    .find(|p| p.exists())
}

/// PNG bytes of the bundle's icon at PX×PX.
fn icon_png(bundle: &Path) -> Option<Vec<u8>> {
    let plist = bundle.join("Contents/Info.plist");
    let out = std::process::Command::new("/usr/libexec/PlistBuddy")
        .args(["-c", "Print :CFBundleIconFile"])
        .arg(&plist)
        .output()
        .ok()?;
    let mut name = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if name.is_empty() {
        return None;
    }
    if !name.ends_with(".icns") {
        name.push_str(".icns");
    }
    let icns = bundle.join("Contents/Resources").join(name);
    image_png(&std::fs::read(icns).ok()?)
}

/// ImageIO runs inside Taurscribe. Do not invoke GUI-capable conversion helpers
/// on meeting status changes: they can register another application with the Dock.
fn image_png(bytes: &[u8]) -> Option<Vec<u8>> {
    use core_foundation::{
        base::{CFType, CFTypeRef, TCFType},
        boolean::CFBoolean,
        data::{CFData, CFDataCreateMutable},
        dictionary::{CFDictionary, CFDictionaryRef},
        number::CFNumber,
        string::{CFString, CFStringRef},
    };
    use std::{ffi::c_void, ptr};
    #[link(name = "ImageIO", kind = "framework")]
    extern "C" {
        fn CGImageSourceCreateWithData(data: *const c_void, options: CFDictionaryRef) -> CFTypeRef;
        fn CGImageSourceCreateThumbnailAtIndex(source: CFTypeRef, index: usize, options: CFDictionaryRef) -> CFTypeRef;
        fn CGImageDestinationCreateWithData(
            data: *mut c_void,
            kind: CFStringRef,
            count: usize,
            options: CFDictionaryRef,
        ) -> CFTypeRef;
        fn CGImageDestinationAddImage(dest: CFTypeRef, image: CFTypeRef, properties: CFDictionaryRef);
        fn CGImageDestinationFinalize(dest: CFTypeRef) -> bool;
        static kCGImageSourceCreateThumbnailFromImageAlways: CFStringRef;
        static kCGImageSourceThumbnailMaxPixelSize: CFStringRef;
    }
    unsafe {
        let data = CFData::from_buffer(bytes);
        let raw = CGImageSourceCreateWithData(data.as_CFTypeRef(), ptr::null());
        if raw.is_null() {
            return None;
        }
        let source = CFType::wrap_under_create_rule(raw);
        let options = CFDictionary::from_CFType_pairs(&[
            (
                CFString::wrap_under_get_rule(kCGImageSourceCreateThumbnailFromImageAlways),
                CFBoolean::true_value().as_CFType(),
            ),
            (
                CFString::wrap_under_get_rule(kCGImageSourceThumbnailMaxPixelSize),
                CFNumber::from(PX as i32).as_CFType(),
            ),
        ]);
        let raw = CGImageSourceCreateThumbnailAtIndex(source.as_CFTypeRef(), 0, options.as_concrete_TypeRef());
        if raw.is_null() {
            return None;
        }
        let image = CFType::wrap_under_create_rule(raw);
        let raw = CFDataCreateMutable(ptr::null(), 0);
        if raw.is_null() {
            return None;
        }
        let output = CFData::wrap_under_create_rule(raw as _);
        let raw = CGImageDestinationCreateWithData(
            raw as _,
            CFString::new("public.png").as_concrete_TypeRef(),
            1,
            ptr::null(),
        );
        if raw.is_null() {
            return None;
        }
        let dest = CFType::wrap_under_create_rule(raw);
        CGImageDestinationAddImage(dest.as_CFTypeRef(), image.as_CFTypeRef(), ptr::null());
        if !CGImageDestinationFinalize(dest.as_CFTypeRef()) {
            return None;
        }
        Some(output.bytes().to_vec())
    }
}

/// Decodes the icon and draws the status dot on it.
fn compose(png: &[u8], dot: Dot) -> Option<Image<'static>> {
    let img = Image::from_bytes(png).ok()?;
    let (w, h) = (img.width(), img.height());
    let mut rgba = img.rgba().to_vec();
    draw_dot(&mut rgba, w, h, dot);
    Some(Image::new_owned(rgba, w, h))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn native_icon_conversion_preserves_transparency_and_size() {
        let source = include_bytes!("../../icons/icon.icns");
        let png = image_png(source).expect("native ICNS decoding");
        let image = Image::from_bytes(&png).unwrap();
        assert_eq!((image.width(), image.height()), (PX, PX));
        assert!(image.rgba().chunks_exact(4).any(|p| p[3] == 0));
        assert!(image.rgba().chunks_exact(4).any(|p| p[3] != 0));
        assert!(compose(&png, Dot::Red).is_some());
        assert!(image_png(b"not an image").is_none());
    }
}
