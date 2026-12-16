//! What other programs show: their windows, Finder's window of our folder, the drag pasteboard.

use std::ffi::c_void;

use objc2::{
    rc::Retained,
    runtime::{AnyObject, NSObject},
};
use objc2_app_kit::{NSPasteboard, NSPasteboardNameDrag, NSRunningApplication, NSWorkspace};
use objc2_core_foundation::{CFRetained, CGPoint, CGRect, CGSize};
use objc2_core_graphics::{CGWindowListCopyWindowInfo, CGWindowListOption};
use objc2_foundation::{NSArray, NSDictionary, NSNumber, NSString, NSURL, ns_string};

#[link(name = "ApplicationServices", kind = "framework")]
extern "C" {
    fn AXUIElementCreateApplication(pid: i32) -> *mut AnyObject;
    fn AXUIElementSetMessagingTimeout(element: *const AnyObject, seconds: f32) -> i32;
    fn AXUIElementCopyAttributeValue(
        element: *const AnyObject,
        attribute: *const NSString,
        value: *mut *mut AnyObject,
    ) -> i32;
    fn AXValueGetValue(value: *const AnyObject, kind: u32, out: *mut c_void) -> u8;
}
const AX_POINT: u32 = 1;
const AX_SIZE: u32 = 2;

#[derive(Clone, Debug)]
pub struct Window {
    pub number: i64,
    pub pid: i64,
    pub owner: String,
    /// below 0: the desktop and its icons
    pub layer: i64,
}

/// All windows on the screen. Needs no permission, as titles are not asked for.
pub fn windows() -> Vec<Window> {
    let Some(list) = CGWindowListCopyWindowInfo(CGWindowListOption::OptionOnScreenOnly, 0) else {
        return Vec::new();
    };
    // SAFETY: an array of dictionaries with strings as keys; CFArray and NSArray are the same.
    let list: Retained<NSArray<NSDictionary<NSString, NSObject>>> =
        unsafe { Retained::from_raw(CFRetained::into_raw(list).as_ptr().cast()) }
            .expect("not null");
    list.iter()
        .map(|window| {
            let number = |key| {
                window
                    .objectForKey(key)
                    .and_then(|value| value.downcast::<NSNumber>().ok())
                    .map_or(0, |value| value.as_i64())
            };
            Window {
                number: number(ns_string!("kCGWindowNumber")),
                pid: number(ns_string!("kCGWindowOwnerPID")),
                layer: number(ns_string!("kCGWindowLayer")),
                owner: window
                    .objectForKey(ns_string!("kCGWindowOwnerName"))
                    .and_then(|value| value.downcast::<NSString>().ok())
                    .map_or("?".into(), |value| value.to_string()),
            }
        })
        .collect()
}

pub fn finder_pid() -> Option<i32> {
    NSRunningApplication::runningApplicationsWithBundleIdentifier(ns_string!("com.apple.finder"))
        .firstObject()
        .map(|app| app.processIdentifier())
}

pub fn front_program() -> String {
    NSWorkspace::sharedWorkspace()
        .frontmostApplication()
        .and_then(|app| app.localizedName())
        .map_or("?".into(), |name| name.to_string())
}

fn attribute(element: &AnyObject, name: &NSString) -> Option<Retained<AnyObject>> {
    let mut value = std::ptr::null_mut();
    // SAFETY: on success the value is ours to release.
    unsafe {
        match AXUIElementCopyAttributeValue(element, name, &mut value) {
            0 => Retained::from_raw(value),
            _ => None,
        }
    }
}

/// Where Finder shows the folder with this name. Asks Finder itself, so the time this takes
/// also says whether Finder answers.
pub fn finder_window(title: &str) -> Option<CGRect> {
    // SAFETY: a new reference that we own.
    let finder = unsafe { Retained::from_raw(AXUIElementCreateApplication(finder_pid()?)) }?;
    // SAFETY: a valid element.
    unsafe { AXUIElementSetMessagingTimeout(&*finder, 2.) };
    let windows = attribute(&finder, ns_string!("AXWindows"))?
        .downcast::<NSArray>()
        .ok()?;
    let window = windows.iter().find(|window| {
        attribute(window, ns_string!("AXTitle"))
            .and_then(|value| value.downcast::<NSString>().ok())
            .is_some_and(|name| name.to_string().contains(title))
    })?;
    let (mut origin, mut size) = (CGPoint::ZERO, CGSize::ZERO);
    let position = attribute(&window, ns_string!("AXPosition"))?;
    let extent = attribute(&window, ns_string!("AXSize"))?;
    // SAFETY: the kinds belong to the types of the two variables.
    let ok = unsafe {
        AXValueGetValue(&*position, AX_POINT, (&raw mut origin).cast()) != 0
            && AXValueGetValue(&*extent, AX_SIZE, (&raw mut size).cast()) != 0
    };
    ok.then(|| CGRect::new(origin, size))
}

// --- the drag pasteboard ---

fn drag_pasteboard() -> Retained<NSPasteboard> {
    // SAFETY: a constant of the system.
    NSPasteboard::pasteboardWithName(unsafe { NSPasteboardNameDrag })
}

pub fn drag_count() -> isize {
    drag_pasteboard().changeCount()
}

/// 0 default, 1 ask, 2 always allow, 3 always deny
pub fn drag_access() -> isize {
    drag_pasteboard().accessBehavior().0
}

pub struct Dragged {
    /// one line for each file, promise or other thing
    pub items: Vec<String>,
    pub types: Vec<String>,
    pub files: usize,
    pub promises: usize,
}

/// What is being dragged: names and types only. The files are not touched, and a promised
/// file's contents are not asked for.
pub fn dragged() -> Dragged {
    let mut result = Dragged {
        items: Vec::new(),
        types: Vec::new(),
        files: 0,
        promises: 0,
    };
    for item in drag_pasteboard().pasteboardItems().iter().flatten() {
        let types: Vec<_> = item.types().iter().map(|kind| kind.to_string()).collect();
        let text = |kind: &str| {
            item.stringForType(&NSString::from_str(kind))
                .map(|text| text.to_string())
        };
        if let Some(url) = text("public.file-url") {
            result.files += 1;
            result.items.push(describe(&url));
        } else if types.iter().any(|kind| kind.contains("promised-file")) {
            result.promises += 1;
            result.items.push(format!(
                "promised file, type {}, name {}",
                text("com.apple.pasteboard.promised-file-content-type").unwrap_or("?".into()),
                text("com.apple.pasteboard.promised-suggested-file-name")
                    .or_else(|| text("com.apple.pasteboard.promised-file-name"))
                    .unwrap_or("not told".into()),
            ));
        } else {
            result.items.push("not a file".into());
        }
        for kind in types {
            if !result.types.contains(&kind) {
                result.types.push(kind);
            }
        }
    }
    result
}

fn describe(url: &str) -> String {
    let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) else {
        return "file with an unreadable address".into();
    };
    let reference = url.isFileReferenceURL();
    let path = url.filePathURL().unwrap_or(url);
    let name = path
        .lastPathComponent()
        .map_or("?".into(), |name| name.to_string());
    let kind = if path.hasDirectoryPath() {
        "folder"
    } else {
        "file"
    };
    let reference = if reference { " (by reference)" } else { "" };
    format!("{kind} {name:?}{reference}")
}
