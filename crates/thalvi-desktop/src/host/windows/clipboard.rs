//! Windows clipboard formats for private text and file copies.

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use ::windows::Win32::System::Ole::CF_HDROP;

use super::{CF_UNICODETEXT, Clip, Data, Format};

pub(super) const MARKS: [&str; 3] = [
    "ExcludeClipboardContentFromMonitorProcessing",
    "CanIncludeInClipboardHistory",
    "CanUploadToCloudClipboard",
];

/// Put the markers first so a refused marker stops the write before the content.
fn marked(format: u32, bytes: Vec<u8>) -> Vec<Clip> {
    MARKS
        .map(|name| Clip {
            format: Format::Mark(name),
            data: Data::Bytes(0u32.to_le_bytes().to_vec()),
        })
        .into_iter()
        .chain([Clip {
            format: Format::Id(format),
            data: Data::Bytes(bytes),
        }])
        .collect()
}

pub(super) fn dictation(text: &str) -> Vec<Clip> {
    // Windows text uses CRLF line breaks, and some programs show a lone LF as one line.
    let text = text.replace("\r\n", "\n").replace('\n', "\r\n");
    let utf16 = text
        .encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect();
    marked(CF_UNICODETEXT, utf16)
}

pub(super) fn file(path: &Path) -> Vec<Clip> {
    // DROPFILES: byte offset, x, y, fNC, fWide. The UTF-16 file list ends with a second NUL.
    let header = [20_u32, 0, 0, 0, 1];
    let names = path.as_os_str().encode_wide().chain([0, 0]);
    let bytes = header
        .into_iter()
        .flat_map(u32::to_le_bytes)
        .chain(names.flat_map(u16::to_le_bytes))
        .collect();
    marked(CF_HDROP.0.into(), bytes)
}
