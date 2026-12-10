//! Every user command, and the keyboard shortcuts that trigger them.

use eframe::egui::{Event, InputState, Key};
use std::path::PathBuf;

use crate::image_engine::JpegLosslessOp;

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
/// Paste arrives as `Event::Paste` only if the clipboard holds text; for an image-only
/// clipboard the key release is all we get. `text_pasted` remembers across frames that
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
            Event::Paste(_) => {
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
                    Key::V => modifiers.ctrl || modifiers.command,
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
    let (ctrl, shift, alt) = (i.modifiers.ctrl, i.modifiers.shift, i.modifiers.alt);
    let plain = !ctrl && !alt;
    let key = |k| i.key_pressed(k);

    let bindings = [
        (ctrl && key(Key::Q), Action::Quit),
        (key(Key::Escape), Action::Escape),
        (key(Key::F11), Action::ToggleFullscreen),
        (ctrl && key(Key::O), Action::Open),
        (ctrl && !shift && key(Key::S), Action::Save),
        (ctrl && shift && key(Key::S), Action::SaveAs),
        (ctrl && key(Key::R), Action::Resize),
        (ctrl && !shift && key(Key::Z), Action::Undo),
        (
            ctrl && ((shift && key(Key::Z)) || key(Key::Y)),
            Action::Redo,
        ),
        (plain && key(Key::R), Action::RotateCw),
        (plain && key(Key::L), Action::RotateCcw),
        (plain && key(Key::H), Action::FlipH),
        (plain && key(Key::V), Action::FlipV),
        (key(Key::Enter), Action::Crop),
        (key(Key::Num1) || (ctrl && key(Key::Num0)), Action::Zoom100),
        (!ctrl && key(Key::F), Action::ZoomFit),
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
    use eframe::egui::Modifiers;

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
        let events = [Event::Copy, release(Key::C, Modifiers::CTRL)];
        assert_eq!(clipboard_actions(&events, &mut flag), [Action::Copy]);
    }

    #[test]
    fn text_paste_fires_once_across_frames() {
        let mut flag = false;
        let press = [Event::Paste("file:///a.png".into())];
        assert_eq!(clipboard_actions(&press, &mut flag), [Action::Paste]);
        assert!(clipboard_actions(&[release(Key::V, Modifiers::CTRL)], &mut flag).is_empty());
    }

    #[test]
    fn image_paste_fires_on_release_every_time() {
        let mut flag = false;
        for _ in 0..2 {
            let events = [release(Key::V, Modifiers::CTRL)];
            assert_eq!(clipboard_actions(&events, &mut flag), [Action::Paste]);
        }
    }

    #[test]
    fn releasing_plain_v_does_not_paste() {
        let mut flag = false;
        assert!(clipboard_actions(&[release(Key::V, Modifiers::NONE)], &mut flag).is_empty());
    }
}
