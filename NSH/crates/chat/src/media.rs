//! Chat media & attachment rendering: inline uploaded images with lightbox preview,
//! video player/poster preview cards, and clickable file/Drive attachment tiles.

use std::path::PathBuf;

use nsh_core::prelude::*;

use mailstream_nsh_core::design::{Colors, adaptive, format_bytes, icon, icon_button, icons, popover_shadow};
use mailstream_nsh_core::engine::{self, ChatAttachment};
use mailstream_nsh_core::store;
use crate::state::{FileDownloadState, PendingAttachment, chat_state};

const ICON_PLAY: &str = include_str!("../../../../GPUI/assets/icons/play_arrow_fill.svg");
const ICON_VIDEO: &str = include_str!("../../../../GPUI/assets/icons/videocam_fill.svg");
const ICON_OPEN_NEW: &str = include_str!("../../../../GPUI/assets/icons/open_in_new.svg");
const ICON_FULL: &str = include_str!("../../../../GPUI/assets/icons/open_in_full.svg");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachmentKind {
    Image,
    Video,
    Audio,
    Pdf,
    Document,
    Drive,
    File,
}

impl AttachmentKind {
    pub fn of(name: &str, content_type: &str, url: Option<&str>) -> (Self, String) {
        let mime = content_type.to_ascii_lowercase();
        let ext = name
            .rsplit_once('.')
            .map(|(_, e)| e.to_ascii_lowercase())
            .unwrap_or_default();
        let is_drive = url.is_some_and(|u| {
            u.contains("drive.google.com") || u.contains("docs.google.com")
        });

        if mime.starts_with("image/")
            || matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp")
        {
            (Self::Image, "Image".to_owned())
        } else if mime.starts_with("video/") || matches!(ext.as_str(), "mp4" | "mov" | "webm" | "m4v")
        {
            (Self::Video, "Video".to_owned())
        } else if mime.starts_with("audio/") || matches!(ext.as_str(), "mp3" | "wav" | "m4a" | "ogg")
        {
            (Self::Audio, "Audio".to_owned())
        } else if mime == "application/pdf" || ext == "pdf" {
            (Self::Pdf, "PDF".to_owned())
        } else if is_drive {
            (Self::Drive, "Google Drive".to_owned())
        } else if matches!(
            ext.as_str(),
            "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "pages" | "numbers" | "key"
        ) {
            (Self::Document, ext.to_ascii_uppercase())
        } else if ext.is_empty() {
            (Self::File, "File".to_owned())
        } else {
            (Self::File, ext.to_ascii_uppercase())
        }
    }

    pub fn colors(self) -> (u32, u32) {
        match self {
            Self::Image => (0xFFAF52DE, 0xFFBF5AF2),
            Self::Video => (0xFFFF2D55, 0xFFFF375F),
            Self::Audio => (0xFFFF9500, 0xFFFF9F0A),
            Self::Pdf => (0xFFFF3B30, 0xFFFF453A),
            Self::Document | Self::Drive => (0xFF007AFF, 0xFF0A84FF),
            Self::File => (0xFF8E8E93, 0xFF98989D),
        }
    }

    pub fn tint_bg(self) -> AdaptiveColor {
        let (l, d) = self.colors();
        adaptive(
            (l & 0x00FF_FFFF) | 0x2400_0000,
            (d & 0x00FF_FFFF) | 0x2E00_0000,
        )
    }

    pub fn fg(self) -> AdaptiveColor {
        let (l, d) = self.colors();
        adaptive(l, d)
    }
}

/// Ensures an uploaded Chat attachment is downloaded into the engine cache; if `open` is true,
/// launches it in the system default app once ready.
pub fn fetch_attachment(
    account: String,
    resource: String,
    name: String,
    open_after: bool,
) {
    let cs = chat_state();
    let key = (account.clone(), resource.clone());
    let current = cs.files.with_untracked(|map| map.get(&key).cloned());
    match current {
        Some(FileDownloadState::Ready(path)) => {
            if open_after {
                open_local_path(path);
            }
            return;
        }
        Some(FileDownloadState::Loading) => {
            if open_after {
                cs.open_when_ready.update(|set| {
                    set.insert(key);
                });
            }
            return;
        }
        Some(FileDownloadState::Failed(_)) if !open_after => return,
        Some(FileDownloadState::Failed(_)) | None => {}
    }

    cs.files.update(|map| {
        map.insert(key.clone(), FileDownloadState::Loading);
    });
    if open_after {
        cs.open_when_ready.update(|set| {
            set.insert(key.clone());
        });
    }

    store::spawn_app(async move {
        let res = engine::engine()
            .chat_attachment(account, resource, name)
            .await;
        let state = match res {
            Ok(path) => FileDownloadState::Ready(PathBuf::from(path)),
            Err(err) => FileDownloadState::Failed(err.to_string()),
        };
        let mut should_open = false;
        chat_state().open_when_ready.update(|set| {
            should_open = set.remove(&key);
        });
        if should_open
            && let FileDownloadState::Ready(path) = &state
        {
            open_local_path(path.clone());
        }
        chat_state().files.update(|map| {
            map.insert(key, state);
        });
    });
}

fn open_local_path(path: PathBuf) {
    store::spawn_app(async move {
        if let Err(err) = open_path(path).await {
            store::show_toast(format!("Could not open file: {err}"), None, true);
        }
    });
}

fn open_external_url(url: String) {
    store::spawn_app(async move {
        if !open_url(url).await {
            store::show_toast("Could not open link", None, true);
        }
    });
}

/// Renders one Chat attachment: inline image, video preview/player, or file tile.
pub fn render_chat_attachment(
    account: &str,
    msg_id: &str,
    index: usize,
    att: &ChatAttachment,
) -> View {
    let (kind, label) = AttachmentKind::of(
        &att.name,
        att.content_type.as_deref().unwrap_or_default(),
        att.url.as_deref(),
    );

    if kind == AttachmentKind::Image
        && let Some(resource) = &att.resource
    {
        fetch_attachment(
            account.to_owned(),
            resource.clone(),
            att.name.clone(),
            false,
        );
        return render_inline_image(account.to_owned(), resource.clone(), att.clone(), msg_id, index);
    }

    if kind == AttachmentKind::Video && att.resource.is_some() {
        return render_video_card(account.to_owned(), att.clone(), msg_id, index);
    }

    render_file_tile(account.to_owned(), att.clone(), kind, label, msg_id, index)
}

/// Renders a local attachment card for an optimistic/pending outgoing message.
pub fn render_local_attachment(att: &PendingAttachment) -> View {
    let (kind, label) = AttachmentKind::of(&att.name, &att.mime, None);
    let path_str = att.path.to_string_lossy().into_owned();
    let path_open = att.path.clone();
    let name_lightbox = att.name.clone();
    let path_lightbox = att.path.clone();

    if kind == AttachmentKind::Image && att.path.exists() {
        return view()
            .w(px(260.0))
            .max_w(relative(1.0))
            .h(px(160.0))
            .rounded(px(10.0))
            .overflow_hidden()
            .border_1()
            .border_color(Colors::line())
            .bg(Colors::fill())
            .cursor(Cursor::Pointer)
            .on_press(move || {
                chat_state()
                    .lightbox_image
                    .set(Some((name_lightbox.clone(), path_lightbox.clone())));
            })
            .child(
                image(path_str)
                    .w(relative(1.0))
                    .h(px(160.0))
                    .object_fit(ResizeMode::Cover),
            );
    }

    let detail = format!("{} · {label}", format_bytes(att.size as i64));
    view()
        .min_w(px(0.0))
        .max_w(relative(1.0))
        .px(px(10.0))
        .py(px(8.0))
        .rounded(px(10.0))
        .bg(Colors::fill())
        .border_1()
        .border_color(Colors::line())
        .flex_row()
        .items_center()
        .gap(px(10.0))
        .cursor(Cursor::Pointer)
        .hover(|st| st.bg(Colors::hover()))
        .on_press(move || open_local_path(path_open.clone()))
        .child(
            view()
                .w(px(32.0))
                .h(px(32.0))
                .rounded(px(7.0))
                .bg(kind.tint_bg())
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .child(icon(icons::ATTACH, 16.0, kind.fg())),
        )
        .child(
            view()
                .flex_1()
                .min_w(px(0.0))
                .gap(px(1.5))
                .child(
                    text(att.name.clone())
                        .text_size(px(12.5))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(Colors::text())
                        .number_of_lines(1),
                )
                .child(
                    text(detail)
                        .text_size(px(11.0))
                        .text_color(Colors::muted())
                        .number_of_lines(1),
                ),
        )
}

fn render_inline_image(
    account: String,
    resource: String,
    att: ChatAttachment,
    msg_id: &str,
    index: usize,
) -> View {
    let cs = chat_state();
    let key = (account.clone(), resource.clone());
    let tid = format!("chat-image-{msg_id}-{index}");
    let msg_id_owned = msg_id.to_owned();

    view().child(dynamic(move || {
        let state = cs.files.with(|map| map.get(&key).cloned());
        match state {
            Some(FileDownloadState::Ready(path)) if path.exists() => {
                let path_str = path.to_string_lossy().into_owned();
                let name_lb = att.name.clone();
                let path_lb = path.clone();
                let path_ext = path.clone();

                view()
                    .w(px(320.0))
                    .max_w(relative(1.0))
                    .rounded(px(10.0))
                    .overflow_hidden()
                    .border_1()
                    .border_color(Colors::line())
                    .bg(Colors::fill())
                    .relative()
                    .cursor(Cursor::Pointer)
                    .test_id(&tid)
                    .on_press(move || {
                        chat_state()
                            .lightbox_image
                            .set(Some((name_lb.clone(), path_lb.clone())));
                    })
                    .child(
                        image(path_str)
                            .w(relative(1.0))
                            .h(px(192.0))
                            .object_fit(ResizeMode::Cover),
                    )
                    .child(
                        view()
                            .px(px(10.0))
                            .py(px(6.0))
                            .flex_row()
                            .items_center()
                            .justify_between()
                            .gap(px(8.0))
                            .bg(Colors::fill())
                            .child(
                                text(att.name.clone())
                                    .flex_1()
                                    .min_w(px(0.0))
                                    .text_size(px(11.5))
                                    .text_color(Colors::muted())
                                    .number_of_lines(1),
                            )
                            .child(
                                view()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(5.0))
                                    .cursor(Cursor::Pointer)
                                    .hover(|st| st.bg(Colors::hover()))
                                    .on_press(move || open_local_path(path_ext.clone()))
                                    .child(icon(ICON_OPEN_NEW, 13.0, Colors::muted())),
                            ),
                    )
                    .into_element()
            }
            Some(FileDownloadState::Failed(_) | FileDownloadState::Ready(_)) => render_file_tile(
                account.clone(),
                att.clone(),
                AttachmentKind::Image,
                "Image".to_owned(),
                &msg_id_owned,
                index,
            )
            .into_element(),
            None | Some(FileDownloadState::Loading) => view()
                .w(px(240.0))
                .max_w(relative(1.0))
                .h(px(150.0))
                .rounded(px(10.0))
                .bg(Colors::fill())
                .border_1()
                .border_color(Colors::line())
                .items_center()
                .justify_center()
                .gap(px(6.0))
                .test_id(&tid)
                .child(
                    text("Loading image…")
                        .text_size(px(12.0))
                        .text_color(Colors::muted()),
                )
                .into_element(),
        }
    }))
}

fn render_video_card(
    account: String,
    att: ChatAttachment,
    msg_id: &str,
    index: usize,
) -> View {
    let cs = chat_state();
    let resource = att.resource.clone().unwrap_or_default();
    let key = (account.clone(), resource.clone());
    let playing = signal(false);
    let tid = format!("chat-video-{msg_id}-{index}");

    view().child(dynamic(move || {
        let state = cs.files.with(|map| map.get(&key).cloned());
        let is_playing = playing.get();

        if is_playing
            && let Some(FileDownloadState::Ready(path)) = &state
            && path.exists()
        {
            let uri = format!("file://{}", path.to_string_lossy());
            let path_ext = path.clone();
            return view()
                .w(px(320.0))
                .max_w(relative(1.0))
                .rounded(px(10.0))
                .overflow_hidden()
                .border_1()
                .border_color(Colors::line())
                .bg(Colors::fill())
                .test_id(&tid)
                .child(
                    video(uri)
                        .w(relative(1.0))
                        .h(px(180.0))
                        .controls(true)
                        .paused(false),
                )
                .child(
                    view()
                        .px(px(10.0))
                        .py(px(6.0))
                        .flex_row()
                        .items_center()
                        .justify_between()
                        .gap(px(8.0))
                        .child(
                            text(att.name.clone())
                                .flex_1()
                                .min_w(px(0.0))
                                .text_size(px(11.5))
                                .text_color(Colors::muted())
                                .number_of_lines(1),
                        )
                        .child(
                            view()
                                .px(px(7.0))
                                .py(px(2.5))
                                .rounded(px(6.0))
                                .cursor(Cursor::Pointer)
                                .hover(|st| st.bg(Colors::hover()))
                                .on_press(move || open_local_path(path_ext.clone()))
                                .child(
                                    text("Open")
                                        .text_size(px(11.5))
                                        .font_weight(FontWeight::MEDIUM)
                                        .text_color(Colors::accent()),
                                ),
                        ),
                )
                .into_element();
        }

        let subtitle = match &state {
            Some(FileDownloadState::Loading) => "Loading video…".to_owned(),
            Some(FileDownloadState::Failed(err)) => format!("Could not load video: {err}"),
            Some(FileDownloadState::Ready(_)) => "Video · Click to play".to_owned(),
            None => "Video · Click to preview".to_owned(),
        };
        let is_err = matches!(state, Some(FileDownloadState::Failed(_)));

        let acc_click = account.clone();
        let res_click = resource.clone();
        let name_click = att.name.clone();

        view()
            .w(px(320.0))
            .rounded(px(10.0))
            .overflow_hidden()
            .border_1()
            .border_color(Colors::line())
            .bg(Colors::fill())
            .cursor(Cursor::Pointer)
            .test_id(&tid)
            .hover(|st| st.opacity(0.95))
            .on_press(move || {
                playing.set(true);
                fetch_attachment(
                    acc_click.clone(),
                    res_click.clone(),
                    name_click.clone(),
                    false,
                );
            })
            .child(
                view()
                    .w(px(320.0))
                    .h(px(148.0))
                    .bg(adaptive(0xFF2B2420, 0xFF14110E))
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .child(
                        view()
                            .w(px(46.0))
                            .h(px(46.0))
                            .rounded_full()
                            .bg(adaptive(0xCCFFFFFF, 0xD92A2420))
                            .items_center()
                            .justify_center()
                            .child(icon(ICON_PLAY, 24.0, Colors::accent())),
                    )
                    .child(
                        view()
                            .flex_row()
                            .items_center()
                            .gap(px(5.0))
                            .px(px(8.0))
                            .py(px(3.0))
                            .rounded(px(6.0))
                            .bg(adaptive(0x40000000, 0x66000000))
                            .child(icon(ICON_VIDEO, 12.0, Colors::on_accent()))
                            .child(
                                text("Video")
                                    .text_size(px(11.0))
                                    .font_weight(FontWeight::MEDIUM)
                                    .text_color(Colors::on_accent()),
                            ),
                    ),
            )
            .child(
                view()
                    .px(px(10.0))
                    .py(px(7.0))
                    .gap(px(1.5))
                    .child(
                        text(att.name.clone())
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(Colors::text())
                            .number_of_lines(1),
                    )
                    .child(
                        text(subtitle)
                            .text_size(px(11.0))
                            .text_color(if is_err { Colors::danger() } else { Colors::muted() })
                            .number_of_lines(1),
                    ),
            )
            .into_element()
    }))
}

fn render_file_tile(
    account: String,
    att: ChatAttachment,
    kind: AttachmentKind,
    label: String,
    msg_id: &str,
    index: usize,
) -> View {
    let cs = chat_state();
    let opens = att.resource.is_some() || att.url.is_some();
    let key = att
        .resource
        .as_ref()
        .map(|r| (account.clone(), r.clone()));
    let tid = format!("chat-file-{msg_id}-{index}");

    view().child(dynamic(move || {
        let file_state = key
            .as_ref()
            .and_then(|k| cs.files.with(|map| map.get(k).cloned()));
        let waiting = key
            .as_ref()
            .is_some_and(|k| cs.open_when_ready.with(|set| set.contains(k)));

        let (detail, is_err) = match file_state {
            Some(FileDownloadState::Failed(err)) => (format!("Could not download: {err}"), true),
            _ if waiting => ("Downloading…".to_owned(), false),
            _ => (label.clone(), false),
        };

        let acc_click = account.clone();
        let att_click = att.clone();
        let ext = att
            .name
            .rsplit_once('.')
            .map(|(_, e)| e.chars().take(4).collect::<String>().to_ascii_uppercase())
            .filter(|e| !e.is_empty());

        view()
            .min_w(px(200.0))
            .max_w(px(300.0))
            .px(px(11.0))
            .py(px(9.0))
            .rounded(px(10.0))
            .bg(Colors::fill())
            .border_1()
            .border_color(Colors::line())
            .flex_row()
            .items_center()
            .gap(px(10.0))
            .when(!opens, |v| v.opacity(0.6))
            .when(opens, |v| {
                v.cursor(Cursor::Pointer)
                    .hover(|st| st.bg(Colors::hover()))
                    .on_press(move || {
                        if let Some(res) = &att_click.resource {
                            fetch_attachment(
                                acc_click.clone(),
                                res.clone(),
                                att_click.name.clone(),
                                true,
                            );
                        } else if let Some(url) = &att_click.url {
                            open_external_url(url.clone());
                        }
                    })
            })
            .test_id(&tid)
            .child(
                view()
                    .w(px(34.0))
                    .h(px(34.0))
                    .rounded(px(7.0))
                    .bg(kind.tint_bg())
                    .items_center()
                    .justify_center()
                    .flex_shrink_0()
                    .child(match ext {
                        Some(badge) => text(badge)
                            .text_size(px(10.0))
                            .font_weight(FontWeight::BOLD)
                            .text_color(kind.fg())
                            .number_of_lines(1)
                            .into_element(),
                        None => icon(icons::ATTACH, 16.0, kind.fg()).into_element(),
                    }),
            )
            .child(
                view()
                    .flex_1()
                    .min_w(px(0.0))
                    .gap(px(1.5))
                    .child(
                        text(att.name.clone())
                            .text_size(px(12.5))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(Colors::text())
                            .number_of_lines(1),
                    )
                    .child(
                        text(detail)
                            .text_size(px(11.0))
                            .text_color(if is_err { Colors::danger() } else { Colors::muted() })
                            .number_of_lines(1),
                    ),
            )
            .when(opens, |v| v.child(icon(ICON_OPEN_NEW, 14.0, Colors::muted())))
            .into_element()
    }))
}

/// Fullscreen-style inline image lightbox overlay when clicking a Chat image attachment.
pub fn image_lightbox_overlay() -> impl IntoElement {
    let cs = chat_state();
    dynamic(move || {
        let (title, path) = cs.lightbox_image.get()?;
        let path_str = path.to_string_lossy().into_owned();
        let path_open = path.clone();

        Some(
            view()
                .absolute()
                .inset_0()
                .bg(Colors::scrim())
                .items_center()
                .justify_center()
                .p(px(28.0))
                .test_id("chat-image-lightbox")
                .on_press(|| chat_state().lightbox_image.set(None))
                .child(
                    view()
                        .max_w(px(760.0))
                        .max_h(px(620.0))
                        .rounded(px(14.0))
                        .bg(Colors::background())
                        .border_1()
                        .border_color(Colors::card_border())
                        .shadow(popover_shadow())
                        .overflow_hidden()
                        .on_press(|| {})
                        .child(
                            view()
                                .h(px(44.0))
                                .px(px(14.0))
                                .flex_row()
                                .items_center()
                                .justify_between()
                                .gap(px(10.0))
                                .border_b_1()
                                .border_color(Colors::line())
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(8.0))
                                        .flex_1()
                                        .min_w(px(0.0))
                                        .child(icon(ICON_FULL, 15.0, Colors::muted()))
                                        .child(
                                            text(title)
                                                .flex_1()
                                                .min_w(px(0.0))
                                                .text_size(px(13.5))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(Colors::text())
                                                .number_of_lines(1),
                                        ),
                                )
                                .child(
                                    view()
                                        .flex_row()
                                        .items_center()
                                        .gap(px(6.0))
                                        .child(icon_button(
                                            ICON_OPEN_NEW,
                                            15.0,
                                            Colors::glyph(),
                                            "Open in default app",
                                            move || open_local_path(path_open.clone()),
                                        ))
                                        .child(icon_button(
                                            icons::CLOSE,
                                            15.0,
                                            Colors::glyph(),
                                            "Close preview",
                                            || chat_state().lightbox_image.set(None),
                                        )),
                                ),
                        )
                        .child(
                            view()
                                .p(px(12.0))
                                .items_center()
                                .justify_center()
                                .bg(Colors::tray())
                                .child(
                                    image(path_str)
                                        .w(px(640.0))
                                        .h(px(440.0))
                                        .object_fit(ResizeMode::Contain),
                                ),
                        ),
                )
                .into_element(),
        )
    })
}
