//! What a composer chip carries, and a comment riding in a chip's reference.
use gpui::SharedString;
use std::path::PathBuf;

/// A chip in the composer: a file, folder, symbol or snippet.
#[derive(Clone, Debug, PartialEq)]
pub struct FileMention {
    pub label: String,
    /// What the agent receives in the mention's place: a path, or a snippet.
    pub sent: String,
    /// A one-line reference kept in the transcript's chip.
    pub reference: String,
    /// The icon drawn in the chip, by kind of file.
    pub icon: SharedString,
    /// A picture to show while the chip is hovered: an image file, or a
    /// page annotation's screenshot.
    pub image: Option<PathBuf>,
}

/// A comment on part of the transcript or on lines of code: what it's about,
/// what was said, and, for the transcript, where the part is, so it stays
/// marked after the message goes. It rides in its chip's reference, which the
/// transcript keeps, so nothing else has to remember it.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Comment {
    /// The quoted text, or the lines' reference (`Sprite.swift:44–47`).
    pub about: String,
    pub text: String,
    /// The quoted span's ends in the thread's transcript.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub span: Option<(crate::select::Point2, crate::select::Point2)>,
}

const COMMENT: &str = "comment:";
/// The longest quote a comment keeps, for its hover card.
pub const ABOUT: usize = 400;

impl Comment {
    /// As a chip's reference. Escaped so a Markdown link target, which turns
    /// backslashes, entities and angle brackets into something else, keeps it whole.
    pub fn reference(&self) -> String {
        let json = serde_json::to_string(self).unwrap_or_default();
        let mut out = String::from(COMMENT);
        for b in json.bytes() {
            if b.is_ascii_alphanumeric() || b" -_.,:;!?'\"(){}=+*/#@$^~|".contains(&b) {
                out.push(b as char);
            } else {
                out.push_str(&format!("%{b:02X}"));
            }
        }
        out
    }

    /// The comment a chip's reference holds, if it's a comment's.
    pub fn from_reference(reference: &str) -> Option<Self> {
        let rest = reference.strip_prefix(COMMENT)?.as_bytes();
        let mut bytes = Vec::with_capacity(rest.len());
        let mut i = 0;
        while i < rest.len() {
            if rest[i] == b'%' && i + 2 < rest.len() {
                let hex = std::str::from_utf8(&rest[i + 1..i + 3]).ok()?;
                bytes.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            } else {
                bytes.push(rest[i]);
                i += 1;
            }
        }
        serde_json::from_slice(&bytes).ok()
    }
}


/// A transcript chip's icon, with the picture it previews after a `#` when it
/// has one: `icon#/path/to/shot.png`. What would end the link or the icon is
/// escaped, so any path comes back whole.
pub fn chip_icon(icon: &str, image: Option<&std::path::Path>) -> String {
    let Some(image) = image else { return icon.to_string() };
    let mut out = format!("{icon}#");
    for c in image.to_string_lossy().chars() {
        match c {
            '%' | '|' | '#' | '<' | '>' | '\\' | '&' | '\n' => out.push_str(&format!("%{:02X}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// A transcript chip's icon and picture, from what [`chip_icon`] wrote.
pub fn read_chip_icon(segment: &str) -> (&str, Option<PathBuf>) {
    let Some((icon, image)) = segment.split_once('#') else { return (segment, None) };
    let (raw, mut bytes, mut i) = (image.as_bytes(), Vec::with_capacity(image.len()), 0);
    while i < raw.len() {
        let hex = (raw[i] == b'%').then(|| raw.get(i + 1..i + 3)).flatten().and_then(|h| u8::from_str_radix(std::str::from_utf8(h).ok()?, 16).ok());
        match hex {
            Some(b) => {
                bytes.push(b);
                i += 3;
            }
            None => {
                bytes.push(raw[i]);
                i += 1;
            }
        }
    }
    let path = PathBuf::from(String::from_utf8_lossy(&bytes).into_owned());
    (icon, (!path.as_os_str().is_empty()).then_some(path))
}

#[cfg(test)]
mod chip_icon_tests {
    #[test]
    fn a_chip_keeps_its_picture() {
        let path = std::path::Path::new("/tmp/a b|c#d%e&f.png");
        let written = super::chip_icon("app-icons/image.svg", Some(path));
        assert!(!written[written.find('#').unwrap() + 1..].contains(['|', '#', '<', '>']));
        assert_eq!(super::read_chip_icon(&written), ("app-icons/image.svg", Some(path.to_path_buf())));
        assert_eq!(super::read_chip_icon("app-icons/file.svg"), ("app-icons/file.svg", None));
    }
}
