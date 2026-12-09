//! Compose attachments: native file chooser (`nsh_core::file_dialog`), drag-and-drop file URIs &
//! promised files, pasted files/images, pill rendering, and validation matching
//! `GPUI/src/compose/attachments.rs`.

use std::fs::OpenOptions;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use chrono::Local;
use nsh_core::file_dialog::OpenDialog;
use nsh_core::prelude::*;

use mailstream_nsh_core::design::{Colors, format_bytes, icon, icons};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachedFile {
    pub path: PathBuf,
    pub name: String,
    pub size: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Attachments {
    files: Vec<AttachedFile>,
}

impl Attachments {
    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn files(&self) -> &[AttachedFile] {
        &self.files
    }

    /// Full filesystem paths in order, as the Mailstream engine takes them.
    pub fn paths(&self) -> Vec<String> {
        self.files
            .iter()
            .map(|f| f.path.to_string_lossy().into_owned())
            .collect()
    }

    /// Adds paths not yet attached; refuses folders or unreadable/missing files with a clear error.
    pub fn add(&mut self, paths: impl IntoIterator<Item = PathBuf>) -> Result<(), String> {
        for path in paths {
            if self.files.iter().any(|file| file.path == path) {
                continue;
            }
            let name = path
                .file_name()
                .map_or_else(|| path.to_string_lossy(), |n| n.to_string_lossy())
                .into_owned();
            match std::fs::metadata(&path) {
                Ok(meta) if meta.is_file() => self.files.push(AttachedFile {
                    path,
                    name,
                    size: meta.len(),
                }),
                Ok(_) => return Err(format!("“{name}” is a folder; attach the files in it.")),
                Err(err) => return Err(format!("Could not attach “{name}”: {err}.")),
            }
        }
        Ok(())
    }

    pub fn remove(&mut self, index: usize) {
        if index < self.files.len() {
            self.files.remove(index);
        }
    }
}

/// Opens the native system file picker for attaching multiple files.
pub async fn pick_files_dialog() -> Result<Option<Vec<PathBuf>>, String> {
    pick_paths(
        OpenDialog::files()
            .multiple(true)
            .title("Attach Files")
            .button_label("Attach"),
    )
    .await
}

/// Decodes `file://` URLs (including percent-encoded characters) into local [`PathBuf`]s.
pub fn paths_from_file_uris(uris: &[String]) -> Vec<PathBuf> {
    uris.iter()
        .filter_map(|uri| decode_file_uri(uri))
        .collect()
}

fn decode_file_uri(uri: &str) -> Option<PathBuf> {
    let trimmed = uri.trim();
    let rest = trimmed
        .strip_prefix("file://localhost")
        .or_else(|| trimmed.strip_prefix("file://"))?;
    let path_str = percent_decode(rest)?;
    if path_str.is_empty() {
        return None;
    }
    Some(PathBuf::from(path_str))
}

fn percent_decode(input: &str) -> Option<String> {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = hex_val(bytes[i + 1])?;
            let lo = hex_val(bytes[i + 2])?;
            out.push((hi << 4) | lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Saves dropped or pasted binary bytes (e.g. clipboard screenshot or promised browser image)
/// into a private user-readable file in the system temporary directory.
pub fn save_temp_file(suggested_name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
    const FAILED: &str = "Could not save the pasted or dropped file.";
    let clean = Path::new(suggested_name)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("attachment.png");
    let (stem, ext) = match clean.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s, format!(".{e}")),
        _ => (clean, String::new()),
    };

    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);

    let stamp = Local::now().format("%Y%m%d-%H%M%S");
    for attempt in 0..100 {
        let suffix = if attempt == 0 {
            String::new()
        } else {
            format!("-{attempt}")
        };
        let path = std::env::temp_dir().join(format!("Mailstream-{stem}-{stamp}{suffix}{ext}"));
        match options.open(&path) {
            Ok(mut file) => {
                if file.write_all(bytes).is_err() {
                    let _ = std::fs::remove_file(&path);
                    return Err(FAILED.to_owned());
                }
                return Ok(path);
            }
            Err(err) if err.kind() == ErrorKind::AlreadyExists => {}
            Err(_) => return Err(FAILED.to_owned()),
        }
    }
    Err(FAILED.to_owned())
}

/// Renders attached files as compact removable pills.
pub fn render_attachment_pills(
    files: &[AttachedFile],
    removable: bool,
    on_remove: impl Fn(usize) + Clone + 'static,
) -> Option<View> {
    if files.is_empty() {
        return None;
    }
    let pills = files.iter().enumerate().map(|(idx, file)| {
        let remove = on_remove.clone();
        let name = file.name.clone();
        let size = format_bytes(file.size as i64);
        view()
            .px(px(9.0))
            .py(px(4.5))
            .rounded(px(999.0))
            .bg(Colors::chip())
            .border_1()
            .border_color(Colors::line())
            .flex_row()
            .items_center()
            .gap(px(5.0))
            .max_w(relative(1.0))
            .test_id(&format!("compose-attachment-{idx}"))
            .child(icon(icons::ATTACH, 13.0, Colors::muted()))
            .child(
                text(format!("{name}  ·  {size}"))
                    .text_size(px(12.0))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(Colors::text())
                    .number_of_lines(1),
            )
            .when(removable, |pill| {
                pill.child(
                    view()
                        .w(px(18.0))
                        .h(px(18.0))
                        .ml(px(2.0))
                        .rounded_full()
                        .items_center()
                        .justify_center()
                        .cursor(Cursor::Pointer)
                        .role(AccessibilityRole::Button)
                        .label(format!("Remove {name}"))
                        .hover(|s| s.bg(Colors::hover()))
                        .on_press(move || remove(idx))
                        .test_id(&format!("compose-attachment-remove-{idx}"))
                        .child(icon(icons::CLOSE, 12.0, Colors::muted())),
                )
            })
    });
    Some(
        view()
            .flex_row()
            .flex_wrap()
            .gap(px(6.0))
            .test_id("compose-attachments")
            .child(pills),
    )
}

/// Full-pane drop target overlay shown while files are dragged over the compose area.
pub fn drop_target_overlay() -> View {
    view()
        .absolute()
        .inset(px(8.0))
        .rounded(px(12.0))
        .border_2()
        .border_color(Colors::accent())
        .bg(Colors::accent_soft())
        .items_center()
        .justify_center()
        .gap(px(10.0))
        .pointer_events(PointerEvents::None)
        .test_id("compose-drop-overlay")
        .child(
            view()
                .px(px(18.0))
                .py(px(12.0))
                .rounded(px(12.0))
                .bg(Colors::accent())
                .flex_row()
                .items_center()
                .gap(px(8.0))
                .child(icon(icons::ATTACH, 20.0, Colors::on_accent()))
                .child(
                    text("Drop files to attach")
                        .text_size(px(14.0))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(Colors::on_accent()),
                ),
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_file_uris_with_spaces_and_ignores_http() {
        let uris = vec![
            "file:///tmp/hello%20world.pdf".to_owned(),
            "file://localhost/tmp/notes.txt".to_owned(),
            "https://example.com/nope.pdf".to_owned(),
        ];
        assert_eq!(
            paths_from_file_uris(&uris),
            vec![
                PathBuf::from("/tmp/hello world.pdf"),
                PathBuf::from("/tmp/notes.txt"),
            ]
        );
    }

    #[test]
    fn attaching_deduplicates_and_refuses_folders_and_missing() {
        let dir = std::env::temp_dir().join(format!("mailstream-nsh-att-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("spec.txt");
        std::fs::write(&file, b"hello nsh").unwrap();

        let mut att = Attachments::default();
        att.add([file.clone(), file.clone()]).unwrap();
        assert_eq!(att.len(), 1);
        assert_eq!(att.paths(), vec![file.to_string_lossy().into_owned()]);
        assert!(att.add([dir.clone()]).is_err());
        assert!(att.add([dir.join("missing.txt")]).is_err());

        att.remove(0);
        assert!(att.is_empty());
        let _ = std::fs::remove_dir_all(dir);
    }
}
