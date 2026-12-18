//! Handles files sent to the app by macOS/Linux LaunchServices (Finder
//! double-click, "Open With", `open -a imge.app file.jpg`).
//!
//! macOS delivers these as Apple Events (`kAEOpenDocuments`) instead of
//! command-line arguments. `egui`/`winit` do not surface that event, so we
//! register a small handler through `NSAppleEventManager` and queue the paths
//! for the next frame.
//!
//! AppKit installs its own `odoc` handler while the app launches, replacing any
//! handler registered earlier. Apple's guidance is to register in
//! `applicationWillFinishLaunching:`, after AppKit's handlers and before the
//! launch documents are dispatched. winit owns the app delegate, so we observe
//! `NSApplicationWillFinishLaunchingNotification` instead.

use std::path::PathBuf;
use std::sync::{Mutex, OnceLock};

use eframe::egui;
use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject};
use objc2::{ClassType, define_class, msg_send, sel};
use objc2_foundation::{
    NSAppleEventDescriptor, NSAppleEventManager, NSNotificationCenter, NSString,
};

static PENDING: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());
static REPAINT_CTX: OnceLock<Mutex<Option<egui::Context>>> = OnceLock::new();

define_class!(
    #[unsafe(super(NSObject))]
    #[name = "ImgeOpenFileHandler"]
    struct OpenFileHandler;

    impl OpenFileHandler {
        #[unsafe(method(handleOpenDocuments:withReplyEvent:))]
        fn handle_open_documents(
            &self,
            event: &NSAppleEventDescriptor,
            _reply: &NSAppleEventDescriptor,
        ) {
            handle_open_event(event);
        }

        #[unsafe(method(applicationWillFinishLaunching:))]
        fn application_will_finish_launching(&self, _notification: &AnyObject) {
            register_apple_event_handler(self);
        }
    }
);

const K_CORE_EVENT_CLASS: u32 = u32::from_be_bytes(*b"aevt");
const K_AE_OPEN_DOCUMENTS: u32 = u32::from_be_bytes(*b"odoc");
const KEY_DIRECT_OBJECT: u32 = u32::from_be_bytes(*b"----");

fn push_paths(paths: Vec<PathBuf>) {
    if paths.is_empty() {
        return;
    }
    if let Ok(mut pending) = PENDING.lock() {
        pending.extend(paths);
    }
    if let Some(ctx) = REPAINT_CTX
        .get()
        .and_then(|m| m.lock().ok())
        .and_then(|g| g.clone())
    {
        ctx.request_repaint();
    }
}

fn path_from_descriptor(desc: &NSAppleEventDescriptor) -> Option<PathBuf> {
    if let Some(url) = desc.fileURLValue()
        && let Some(path) = url.path()
    {
        return Some(PathBuf::from(path.to_string()));
    }
    if let Some(text) = desc.stringValue() {
        let text = text.to_string();
        if let Some(rest) = text.strip_prefix("file://") {
            let rest = rest.strip_prefix("localhost").unwrap_or(rest);
            return Some(crate::paths::parse_image_path(&format!("file://{rest}")));
        }
        if !text.is_empty() {
            return Some(PathBuf::from(text));
        }
    }
    None
}

fn handle_open_event(event: &NSAppleEventDescriptor) {
    let Some(list): Option<Retained<NSAppleEventDescriptor>> =
        (unsafe { msg_send![event, paramDescriptorForKeyword: KEY_DIRECT_OBJECT] })
    else {
        return;
    };

    let count = list.numberOfItems();
    let mut paths = Vec::new();
    if count > 0 {
        // AppleEvent lists are 1-indexed.
        for index in 1..=count {
            if let Some(item) = list.descriptorAtIndex(index)
                && let Some(path) = path_from_descriptor(&item)
            {
                paths.push(path);
            }
        }
    } else if let Some(path) = path_from_descriptor(&list) {
        paths.push(path);
    }
    push_paths(paths);
}

fn register_apple_event_handler(handler: &OpenFileHandler) {
    let manager = NSAppleEventManager::sharedAppleEventManager();
    let selector = sel!(handleOpenDocuments:withReplyEvent:);
    unsafe {
        let _: () = msg_send![
            &*manager,
            setEventHandler: handler,
            andSelector: selector,
            forEventClass: K_CORE_EVENT_CLASS,
            andEventID: K_AE_OPEN_DOCUMENTS
        ];
    }
}

/// Arranges for the Apple Event handler to be registered while the app
/// launches. Call once at startup, before running the event loop.
pub fn install() {
    let handler: Retained<OpenFileHandler> = unsafe { msg_send![OpenFileHandler::class(), new] };
    // The constant's value is its own name; AppKit is not linked as a crate here.
    let name = NSString::from_str("NSApplicationWillFinishLaunchingNotification");
    let center = NSNotificationCenter::defaultCenter();
    unsafe {
        let _: () = msg_send![
            &*center,
            addObserver: &*handler,
            selector: sel!(applicationWillFinishLaunching:),
            name: &*name,
            object: std::ptr::null::<AnyObject>()
        ];
    }
    // Neither the notification center nor the Apple Event manager retains the
    // handler; keep it alive for the app's lifetime.
    std::mem::forget(handler);
}

/// Stores the egui context so a file opened while running repaints the window.
pub fn set_context(ctx: egui::Context) {
    let _ = REPAINT_CTX.set(Mutex::new(Some(ctx)));
}

/// Returns and clears any files opened from Finder since the last call.
pub fn take_pending() -> Vec<PathBuf> {
    PENDING
        .lock()
        .map(|mut pending| std::mem::take(&mut *pending))
        .unwrap_or_default()
}
