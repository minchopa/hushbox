//! Where the windows were, in `window.toml` of the data folder. It holds only
//! numbers. The list window and the Gmail window are two processes, so each
//! one reads the file again before it writes its own part.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

/// Sizes and positions outside this are a broken file, not a screen.
const MIN_SIDE: i32 = 200;
const MAX_SIDE: i32 = 16_384;
const MAX_OFFSET: i32 = 100_000;

/// One window. The unit is what the system that wrote it uses: Windows screen
/// pixels, or on Linux the logical size of the window's content.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Place {
    /// Top left corner; only where the system lets a program set it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<i32>,
    pub width: i32,
    pub height: i32,
    #[serde(default)]
    pub maximized: bool,
}

impl Place {
    fn is_sane(&self) -> bool {
        let side = |v: i32| (MIN_SIDE..=MAX_SIDE).contains(&v);
        let offset = |v: Option<i32>| v.is_none_or(|v| (-MAX_OFFSET..=MAX_OFFSET).contains(&v));
        side(self.width) && side(self.height) && offset(self.x) && offset(self.y)
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowState {
    /// Width of the mail list left of the preview, in logical pixels.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbox_list_width: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inbox: Option<Place>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gmail: Option<Place>,
}

/// What the file says. A missing or broken file, or a part that cannot be
/// right, is no saved place.
pub fn load(path: &Path) -> WindowState {
    let text = fs::read_to_string(path).unwrap_or_default();
    let mut state: WindowState = toml::from_str(&text).unwrap_or_default();
    state.inbox = state.inbox.filter(Place::is_sane);
    state.gmail = state.gmail.filter(Place::is_sane);
    state.inbox_list_width = state.inbox_list_width.filter(|w| (0..=MAX_SIDE).contains(w));
    state
}

/// Changes what `change` changes and keeps the rest. Nothing is written if
/// nothing differs.
pub fn update(path: &Path, change: impl FnOnce(&mut WindowState)) -> Result<(), String> {
    let before = load(path);
    let mut state = before.clone();
    change(&mut state);
    if state == before {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        crate::paths::ensure_dir_0700(parent).map_err(|e| format!("window state dir: {e}"))?;
    }
    let text = toml::to_string_pretty(&state).map_err(|e| format!("window state encode: {e}"))?;
    // One per process: the two writers never share it.
    let tmp = path.with_extension(format!("toml.tmp{}", std::process::id()));
    let written = fs::write(&tmp, text)
        .and_then(|()| crate::paths::restrict_file_0600(&tmp))
        .and_then(|()| fs::rename(&tmp, path));
    written.map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("window state write: {e}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("hbx-window-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("window.toml")
    }

    fn place() -> Place {
        Place { x: Some(-1200), y: Some(40), width: 1180, height: 760, maximized: false }
    }

    #[test]
    fn each_writer_keeps_the_parts_of_the_other() {
        let path = temp("parts");
        assert_eq!(load(&path), WindowState::default());
        update(&path, |s| s.inbox = Some(place())).unwrap();
        update(&path, |s| s.gmail = Some(Place { x: None, y: None, maximized: true, ..place() })).unwrap();
        update(&path, |s| s.inbox_list_width = Some(400)).unwrap();
        let state = load(&path);
        assert_eq!(state.inbox, Some(place()));
        assert_eq!(state.gmail.unwrap().x, None);
        assert!(state.gmail.unwrap().maximized);
        assert_eq!(state.inbox_list_width, Some(400));
        // Nothing is left beside the file.
        assert_eq!(fs::read_dir(path.parent().unwrap()).unwrap().count(), 1);
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_broken_file_or_an_impossible_value_is_no_saved_place() {
        let path = temp("broken");
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        for text in ["", "[inbox", "inbox = 5", "\u{0}\u{1}"] {
            fs::write(&path, text).unwrap();
            assert_eq!(load(&path), WindowState::default(), "{text:?}");
        }
        fs::write(&path, [0xff_u8, 0xfe]).unwrap();
        assert_eq!(load(&path), WindowState::default());
        for bad in [
            "width = 0\nheight = 700",
            "width = 900\nheight = -5",
            "width = 2147483647\nheight = 700",
            "width = 900\nheight = 700\nx = 2147483647",
            "width = 900\nheight = 700\ny = -2147483648",
        ] {
            fs::write(&path, format!("inbox_list_width = -1\n[inbox]\n{bad}\n[gmail]\nwidth = 900\nheight = 700\n")).unwrap();
            let state = load(&path);
            assert_eq!((state.inbox, state.inbox_list_width), (None, None), "{bad}");
            assert!(state.gmail.is_some());
        }
        // A broken file is replaced by the next save.
        fs::write(&path, "garbage =").unwrap();
        update(&path, |s| s.inbox = Some(place())).unwrap();
        assert_eq!(load(&path).inbox, Some(place()));
        let _ = fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_folder_that_cannot_be_written_is_an_error_not_a_crash() {
        let path = temp("blocked");
        let parent = path.parent().unwrap();
        fs::write(parent, "a file where the folder should be").unwrap();
        assert!(update(&path, |s| s.inbox = Some(place())).is_err());
        fs::remove_file(parent).unwrap();
    }
}
