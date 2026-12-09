//! Real contact avatars for Google Chat aligned with Web & `GPUI/src/avatars.rs`.
//!
//! Prefers an explicit Chat photo URL (`avatar_url`) or falls back to coalesced batched lookups
//! against `Mailstream::avatars`, caching each lowercased address in a fine-grained signal and
//! rendering the warm Material circular monogram when no photo is available.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use nsh_core::prelude::*;

use mailstream_nsh_core::design::{Colors, avatar_circle};
use mailstream_nsh_core::engine::{self, Avatar};
use mailstream_nsh_core::store;

const BATCH: usize = 50;
const FIRST_RETRY: Duration = Duration::from_secs(10);
const LAST_RETRY: Duration = Duration::from_secs(600);

enum PhotoState {
    Pending { failures: u32 },
    Known,
    Failed { retry: Instant, failures: u32 },
}

struct AvatarCacheInner {
    signals: HashMap<String, Signal<Option<String>>>,
    states: HashMap<String, PhotoState>,
    queue: Vec<String>,
    asking: bool,
}

#[derive(Clone)]
struct ChatAvatarCache(Rc<RefCell<AvatarCacheInner>>);

impl Default for ChatAvatarCache {
    fn default() -> Self {
        Self(Rc::new(RefCell::new(AvatarCacheInner {
            signals: HashMap::new(),
            states: HashMap::new(),
            queue: Vec::new(),
            asking: false,
        })))
    }
}

fn cache() -> ChatAvatarCache {
    global::<ChatAvatarCache>().get_untracked()
}

fn lookup_or_queue(email: &str) -> Option<Signal<Option<String>>> {
    let key = email.trim().to_ascii_lowercase();
    if key.is_empty() || !key.contains('@') {
        return None;
    }

    let c = cache();
    let mut inner = c.0.borrow_mut();
    let sig = *inner
        .signals
        .entry(key.clone())
        .or_insert_with(|| store::store().root_owner.run(|| signal(None)));

    let should_queue = match inner.states.get(&key) {
        Some(PhotoState::Known | PhotoState::Pending { .. }) => false,
        Some(PhotoState::Failed { retry, .. }) => Instant::now() >= *retry,
        None => true,
    };

    if should_queue {
        let failures = match inner.states.get(&key) {
            Some(PhotoState::Failed { failures, .. }) => *failures,
            _ => 0,
        };
        inner
            .states
            .insert(key.clone(), PhotoState::Pending { failures });
        inner.queue.push(key);
        if !inner.asking {
            inner.asking = true;
            drop(inner);
            store::spawn_app(run_avatar_batches());
            return Some(sig);
        }
    }

    Some(sig)
}

async fn run_avatar_batches() {
    // Coalesce addresses rendered during the same frame before issuing one FFI batch call.
    timer(Duration::from_millis(8)).await;

    loop {
        let batch_emails = {
            let c = cache();
            let mut inner = c.0.borrow_mut();
            if inner.queue.is_empty() {
                inner.asking = false;
                return;
            }
            let start = inner.queue.len().saturating_sub(BATCH);
            inner.queue.split_off(start)
        };

        match engine::engine()
            .avatars(batch_emails.clone(), Vec::new())
            .await
        {
            Ok(mut map) => {
                let c = cache();
                let mut inner = c.0.borrow_mut();
                for email in batch_emails {
                    let url = map.remove(&email).flatten();
                    inner.states.insert(email.clone(), PhotoState::Known);
                    if let Some(sig) = inner.signals.get(&email).copied()
                        && sig.get_untracked() != url
                    {
                        sig.set(url);
                    }
                }
            }
            Err(_) => {
                let now = Instant::now();
                let c = cache();
                let mut inner = c.0.borrow_mut();
                for email in batch_emails {
                    let failures = match inner.states.get(&email) {
                        Some(PhotoState::Pending { failures }) => failures + 1,
                        _ => 1,
                    };
                    let pause = FIRST_RETRY
                        .saturating_mul(1 << (failures - 1).min(6))
                        .min(LAST_RETRY);
                    inner.states.insert(
                        email,
                        PhotoState::Failed {
                            retry: now + pause,
                            failures,
                        },
                    );
                }
            }
        }
    }
}

/// Renders a circular Chat avatar matching Google Chat Web / GPUI:
/// real photo when `direct_url` or engine avatar cache provides one, else warm Material monogram.
pub fn chat_avatar(
    email: &str,
    direct_url: Option<&str>,
    avatar: &Avatar,
    fallback_title: &str,
    size_pt: f32,
) -> View {
    let initials = if !avatar.initial.is_empty() {
        avatar.initial.clone()
    } else {
        fallback_title
            .chars()
            .next()
            .unwrap_or('?')
            .to_uppercase()
            .to_string()
    };
    let slot = avatar.slot;
    let direct = direct_url
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(str::to_owned);
    let photo_sig = if direct.is_none() {
        lookup_or_queue(email)
    } else {
        None
    };

    let failed = signal(false);

    view()
        .w(px(size_pt))
        .h(px(size_pt))
        .rounded_full()
        .overflow_hidden()
        .flex_shrink_0()
        .child(dynamic(move || {
            let src = if failed.get() {
                None
            } else {
                direct
                    .clone()
                    .or_else(|| photo_sig.and_then(|sig| sig.get()))
            };

            if let Some(uri) = src {
                let path = uri.strip_prefix("file://").unwrap_or(&uri).to_owned();
                view()
                    .w(px(size_pt))
                    .h(px(size_pt))
                    .relative()
                    .child(avatar_circle(initials.clone(), slot, size_pt))
                    .child(
                        image(path)
                            .absolute()
                            .inset_0()
                            .w(px(size_pt))
                            .h(px(size_pt))
                            .rounded_full()
                            .object_fit(ResizeMode::Cover)
                            .on_error(move |_: &str| failed.set(true)),
                    )
                    .into_element()
            } else {
                avatar_circle(initials.clone(), slot, size_pt).into_element()
            }
        }))
}

/// Compact overlapping face stack for folded thread reply summaries (MS-329).
pub fn thread_face_stack(faces: &[(String, Option<String>, Avatar)]) -> View {
    let mut row = view().flex_row().items_center();
    for (index, (email, url, av)) in faces.iter().enumerate() {
        row = row.child(
            view()
                .when(index > 0, |v| v.ml(px(-5.0)))
                .rounded_full()
                .border(px(1.5))
                .border_color(Colors::background())
                .child(chat_avatar(email, url.as_deref(), av, "?", 20.0)),
        );
    }
    row
}
