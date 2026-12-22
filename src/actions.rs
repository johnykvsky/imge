//! Every user command, and the keyboard shortcuts that trigger them.

use eframe::egui::{Event, InputState, Key, Modifiers};
use std::path::PathBuf;

use crate::image_engine::JpegLosslessOp;

/// The primary shortcut modifier: Cmd on macOS, Ctrl elsewhere.
#[cfg(target_os = "macos")]
pub const MOD_KEY_LABEL: &str = "Cmd";
#[cfg(not(target_os = "macos"))]
pub const MOD_KEY_LABEL: &str = "Ctrl";

/// Fullscreen shortcut label: macOS uses F11 for Show Desktop, so it also
/// gets the system-standard Cmd+Ctrl+F.
#[cfg(target_os = "macos")]
pub const FULLSCREEN_LABEL: &str = "F11 / Cmd+Ctrl+F";
#[cfg(not(target_os = "macos"))]
pub const FULLSCREEN_LABEL: &str = "F11";

/// True for the platform's fullscreen chord besides F11 (Cmd+Ctrl+F on macOS).
fn is_fullscreen_chord(modifiers: &Modifiers) -> bool {
    cfg!(target_os = "macos") && is_command(modifiers) && modifiers.ctrl
}

/// True when the platform's primary shortcut modifier is held
/// (Command on macOS, Control on Linux/Windows).
pub fn is_command(modifiers: &Modifiers) -> bool {
    #[cfg(target_os = "macos")]
    {
        modifiers.command || modifiers.mac_cmd
    }
    #[cfg(not(target_os = "macos"))]
    {
        modifiers.ctrl
    }
}

/// A user command. Menus, toolbar, shortcuts and drag & drop all go through these.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Open,
    Load(PathBuf),
    Paste,
    Copy,
    Save,
    SaveAs,
    Undo,
    Redo,
    Resize,
    Crop,
    ClearSelection,
    RotateCw,
    RotateCcw,
    FlipH,
    FlipV,
    Lossless(JpegLosslessOp),
    LosslessDialog,
    Info,
    ZoomIn,
    ZoomOut,
    Zoom100,
    ZoomFit,
    TogglePreload,
    ToggleFullscreen,
    Next,
    Prev,
    /// Clear the selection, else leave fullscreen, else quit.
    Escape,
    Quit,
}

impl Action {
    /// True if running this action throws away the image currently being edited.
    pub fn discards_image(&self) -> bool {
        matches!(
            self,
            Action::Open
                | Action::Load(_)
                | Action::Paste
                | Action::Next
                | Action::Prev
                | Action::Quit
        )
    }
}

/// Detects copy and paste.
///
/// egui-winit swallows the Ctrl+C / Ctrl+V key presses. Copy arrives as `Event::Copy`.
/// Paste arrives as `Event::Paste` or `Event::PasteImage` if egui can read the clipboard;
/// otherwise (such as for an empty text) the key release is all we get. `text_pasted` remembers across frames that
/// the press was already handled, so the release does not paste a second time.
fn clipboard_actions(events: &[Event], text_pasted: &mut bool) -> Vec<Action> {
    let mut actions = Vec::new();
    for event in events {
        match event {
            Event::Copy
            | Event::Key {
                key: Key::Copy,
                pressed: true,
                ..
            } => {
                actions.push(Action::Copy);
            }
            Event::Paste(_) | Event::PasteImage(_) => {
                *text_pasted = true;
                actions.push(Action::Paste);
            }
            Event::Key {
                key: Key::Paste,
                pressed: true,
                ..
            } => actions.push(Action::Paste),
            Event::Key {
                key: key @ (Key::V | Key::Insert),
                pressed: false,
                modifiers,
                ..
            } => {
                let is_paste_chord = match key {
                    Key::V => is_command(modifiers),
                    _ => modifiers.shift,
                };
                if !std::mem::take(text_pasted) && is_paste_chord {
                    actions.push(Action::Paste);
                }
            }
            _ => {}
        }
    }
    actions
}

/// Translates this frame's keyboard input into actions.
pub fn from_input(i: &InputState, text_pasted: &mut bool) -> Vec<Action> {
    let mut actions = clipboard_actions(&i.events, text_pasted);
    let cmd = is_command(&i.modifiers);
    let (shift, alt) = (i.modifiers.shift, i.modifiers.alt);
    // On macOS Ctrl is not the shortcut modifier, but Ctrl+letter should
    // still not trigger the single-key image commands.
    let plain = !cmd && !alt && !i.modifiers.ctrl;
    let key = |k| i.key_pressed(k);

    let bindings = [
        (cmd && key(Key::Q), Action::Quit),
        (key(Key::Escape), Action::Escape),
        (
            key(Key::F11) || (is_fullscreen_chord(&i.modifiers) && key(Key::F)),
            Action::ToggleFullscreen,
        ),
        (cmd && key(Key::O), Action::Open),
        (cmd && !shift && key(Key::S), Action::Save),
        (cmd && shift && key(Key::S), Action::SaveAs),
        (cmd && key(Key::R), Action::Resize),
        (cmd && !shift && key(Key::Z), Action::Undo),
        (cmd && ((shift && key(Key::Z)) || key(Key::Y)), Action::Redo),
        (plain && key(Key::R), Action::RotateCw),
        (plain && key(Key::L), Action::RotateCcw),
        (plain && key(Key::H), Action::FlipH),
        (plain && key(Key::V), Action::FlipV),
        (key(Key::Enter), Action::Crop),
        (key(Key::Num1) || (cmd && key(Key::Num0)), Action::Zoom100),
        (!cmd && !i.modifiers.ctrl && key(Key::F), Action::ZoomFit),
        (key(Key::Plus) || key(Key::Equals), Action::ZoomIn),
        (key(Key::Minus), Action::ZoomOut),
        (key(Key::ArrowRight) || key(Key::Space), Action::Next),
        (key(Key::ArrowLeft) || key(Key::Backspace), Action::Prev),
        (plain && key(Key::I), Action::Info),
        (plain && shift && key(Key::J), Action::LosslessDialog),
    ];
    actions.extend(
        bindings
            .into_iter()
            .filter_map(|(hit, action)| hit.then_some(action)),
    );
    actions
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cmd_mods() -> Modifiers {
        #[cfg(target_os = "macos")]
        {
            Modifiers::MAC_CMD
        }
        #[cfg(not(target_os = "macos"))]
        {
            Modifiers::CTRL
        }
    }

    fn release(key: Key, modifiers: Modifiers) -> Event {
        Event::Key {
            key,
            physical_key: None,
            pressed: false,
            repeat: false,
            modifiers,
        }
    }

    #[test]
    fn copy_fires_once() {
        let mut flag = false;
        let events = [Event::Copy, release(Key::C, cmd_mods())];
        assert_eq!(clipboard_actions(&events, &mut flag), [Action::Copy]);
    }

    #[test]
    fn text_paste_fires_once_across_frames() {
        let mut flag = false;
        let press = [Event::Paste("file:///a.png".into())];
        assert_eq!(clipboard_actions(&press, &mut flag), [Action::Paste]);
        assert!(clipboard_actions(&[release(Key::V, cmd_mods())], &mut flag).is_empty());
    }

    #[test]
    fn image_paste_event_fires_once() {
        let mut flag = false;
        let image = std::sync::Arc::new(eframe::egui::ColorImage::example());
        let events = [Event::PasteImage(image), release(Key::V, cmd_mods())];
        assert_eq!(clipboard_actions(&events, &mut flag), [Action::Paste]);
    }

    #[test]
    fn image_paste_fires_on_release_every_time() {
        let mut flag = false;
        for _ in 0..2 {
            let events = [release(Key::V, cmd_mods())];
            assert_eq!(clipboard_actions(&events, &mut flag), [Action::Paste]);
        }
    }

    #[test]
    fn releasing_plain_v_does_not_paste() {
        let mut flag = false;
        assert!(clipboard_actions(&[release(Key::V, Modifiers::NONE)], &mut flag).is_empty());
    }

    #[test]
    fn command_modifier_matches_platform() {
        assert!(is_command(&cmd_mods()));
        assert!(!is_command(&Modifiers::NONE));
        assert!(!is_command(&Modifiers::ALT));
        // Ctrl is not the shortcut modifier on macOS (Cmd is), and vice versa.
        #[cfg(target_os = "macos")]
        assert!(!is_command(&Modifiers::CTRL));
        #[cfg(not(target_os = "macos"))]
        assert!(!is_command(&Modifiers::MAC_CMD));
    }
}
