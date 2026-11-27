//! The capture actions a user can trigger from a hotkey, the tray menu or the command line.
//! One source of truth for their names (Title Case, docs/design/Tray.dc.html), Settings
//! descriptions, config fields and commands, so Settings, the tray, hotkey errors and hints
//! never disagree.

use stinkshot_core::config::Hotkeys;

use crate::l10n::tr;
use crate::state::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Action {
    Region,
    Window,
    Fullscreen,
    Scrolling,
    Ocr,
    RepeatLast,
    DelayedRegion,
    SelectedText,
    SelectedParagraph,
    PickColor,
    RecordMp4,
    RecordGif,
    OpenHistory,
}

impl Action {
    /// Menu / Settings order.
    pub const ALL: [Action; 13] = [
        Action::Region,
        Action::Window,
        Action::Fullscreen,
        Action::Scrolling,
        Action::Ocr,
        Action::RepeatLast,
        Action::DelayedRegion,
        Action::SelectedText,
        Action::SelectedParagraph,
        Action::PickColor,
        Action::RecordMp4,
        Action::RecordGif,
        Action::OpenHistory,
    ];

    /// The one display name, used by Settings rows, tray items, hotkey errors and hints.
    pub fn label(self) -> &'static str {
        match self {
            Action::Region => tr!("shell.action.region"),
            Action::Window => tr!("shell.action.window"),
            Action::Fullscreen => tr!("shell.action.fullscreen"),
            Action::Scrolling => tr!("shell.action.scrolling"),
            Action::Ocr => tr!("shell.action.ocr"),
            Action::RepeatLast => tr!("shell.action.repeat_last"),
            Action::DelayedRegion => tr!("shell.action.delayed_region"),
            Action::SelectedText => tr!("shell.action.selected_text"),
            Action::SelectedParagraph => tr!("shell.action.selected_paragraph"),
            Action::PickColor => tr!("shell.action.pick_color"),
            Action::RecordMp4 => tr!("shell.action.record_mp4"),
            Action::RecordGif => tr!("shell.action.record_gif"),
            Action::OpenHistory => tr!("shell.action.open_history"),
        }
    }

    /// Settings helper text (sentence case).
    pub fn description(self) -> &'static str {
        match self {
            Action::Region => tr!("shell.action.region.desc"),
            Action::Window => tr!("shell.action.window.desc"),
            Action::Fullscreen => tr!("shell.action.fullscreen.desc"),
            Action::Scrolling => tr!("shell.action.scrolling.desc"),
            Action::Ocr => tr!("shell.action.ocr.desc"),
            Action::RepeatLast => tr!("shell.action.repeat_last.desc"),
            Action::DelayedRegion => tr!("shell.action.delayed_region.desc"),
            Action::SelectedText => tr!("shell.action.selected_text.desc"),
            Action::SelectedParagraph => tr!("shell.action.selected_paragraph.desc"),
            Action::PickColor => tr!("shell.action.pick_color.desc"),
            Action::RecordMp4 => tr!("shell.action.record_mp4.desc"),
            Action::RecordGif => tr!("shell.action.record_gif.desc"),
            Action::OpenHistory => tr!("shell.action.open_history.desc"),
        }
    }

    /// Stable id for the tray menu item.
    pub fn id(self) -> &'static str {
        match self {
            Action::Region => "region",
            Action::Window => "window",
            Action::Fullscreen => "full",
            Action::Scrolling => "scroll",
            Action::Ocr => "ocr",
            Action::RepeatLast => "repeat",
            Action::DelayedRegion => "delayed_region",
            Action::SelectedText => "selected_text",
            Action::SelectedParagraph => "selected_paragraph",
            Action::PickColor => "pick_color",
            Action::RecordMp4 => "rec_mp4",
            Action::RecordGif => "rec_gif",
            Action::OpenHistory => "open_history",
        }
    }

    pub fn from_id(id: &str) -> Option<Action> {
        Action::ALL.into_iter().find(|a| a.id() == id)
    }

    /// Listed under the tray menu's "More" submenu instead of the top level.
    pub fn in_more_menu(self) -> bool {
        matches!(
            self,
            Action::RepeatLast
                | Action::DelayedRegion
                | Action::SelectedText
                | Action::SelectedParagraph
                | Action::PickColor
        )
    }

    /// Not a capture mode: the tray has its own Open History item, so it is left out of the
    /// capture list there.
    pub fn is_capture(self) -> bool {
        self != Action::OpenHistory
    }

    pub fn is_recording(self) -> bool {
        matches!(self, Action::RecordMp4 | Action::RecordGif)
    }

    pub fn command(self) -> Command {
        match self {
            Action::Region => Command::CaptureRegion,
            Action::Window => Command::CaptureWindow,
            Action::Fullscreen => Command::CaptureFullscreen,
            Action::Scrolling => Command::CaptureScrolling,
            Action::Ocr => Command::OcrRegion,
            Action::RepeatLast => Command::RepeatLastRegion,
            Action::DelayedRegion => Command::CaptureRegionDelayed { secs: None },
            Action::SelectedText => Command::CaptureSelectedText { paragraph: false },
            Action::SelectedParagraph => Command::CaptureSelectedText { paragraph: true },
            Action::PickColor => Command::PickColor,
            Action::RecordMp4 => Command::RecordMp4,
            Action::RecordGif => Command::RecordGif,
            Action::OpenHistory => Command::OpenHistory,
        }
    }

    pub fn hotkey(self, h: &Hotkeys) -> &String {
        match self {
            Action::Region => &h.region,
            Action::Window => &h.window,
            Action::Fullscreen => &h.fullscreen,
            Action::Scrolling => &h.scrolling,
            Action::Ocr => &h.ocr,
            Action::RepeatLast => &h.repeat_last_region,
            Action::DelayedRegion => &h.delayed_region,
            Action::SelectedText => &h.selected_text,
            Action::SelectedParagraph => &h.selected_paragraph,
            Action::PickColor => &h.pick_color,
            Action::RecordMp4 => &h.record_mp4,
            Action::RecordGif => &h.record_gif,
            Action::OpenHistory => &h.open_history,
        }
    }

    pub fn hotkey_mut(self, h: &mut Hotkeys) -> &mut String {
        match self {
            Action::Region => &mut h.region,
            Action::Window => &mut h.window,
            Action::Fullscreen => &mut h.fullscreen,
            Action::Scrolling => &mut h.scrolling,
            Action::Ocr => &mut h.ocr,
            Action::RepeatLast => &mut h.repeat_last_region,
            Action::DelayedRegion => &mut h.delayed_region,
            Action::SelectedText => &mut h.selected_text,
            Action::SelectedParagraph => &mut h.selected_paragraph,
            Action::PickColor => &mut h.pick_color,
            Action::RecordMp4 => &mut h.record_mp4,
            Action::RecordGif => &mut h.record_gif,
            Action::OpenHistory => &mut h.open_history,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_round_trip_and_are_unique() {
        for a in Action::ALL {
            assert_eq!(Action::from_id(a.id()), Some(a));
        }
        assert_eq!(Action::from_id("nope"), None);
        let mut labels: Vec<_> = Action::ALL.iter().map(|a| a.label()).collect();
        labels.sort();
        labels.dedup();
        assert_eq!(labels.len(), Action::ALL.len());
    }

    #[test]
    fn labels_are_title_case() {
        for a in Action::ALL {
            for word in a.label().split(' ') {
                let first = word.trim_start_matches('(').chars().next().unwrap();
                assert!(first.is_uppercase(), "{} in {}", word, a.label());
            }
            assert!(a.description().ends_with('.'));
        }
    }

    #[test]
    fn hotkey_accessors_agree() {
        let mut h = Hotkeys::default();
        for a in Action::ALL {
            *a.hotkey_mut(&mut h) = format!("F{}", a as usize + 1);
        }
        for a in Action::ALL {
            assert_eq!(a.hotkey(&h), &format!("F{}", a as usize + 1));
        }
    }
}
