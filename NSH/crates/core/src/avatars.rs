//! Contact photos backed by the Mailstream engine's avatar cache (`Mailstream::avatars`), modeled
//! on `GPUI/src/avatars.rs`.
//!
//! Addresses drawn in a frame are coalesced into a single batch request (up to 50 at a time, one
//! request in flight). Each lowercased email owns its own root-scoped `Signal<Option<String>>` so
//! arriving photos update only the avatars that matched, without invalidating the whole list.
//! Missing or failed images fall back cleanly to the warm Material initials circle.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

use nsh_core::prelude::*;

use crate::design::avatar_circle;
use crate::engine::{self, Conversation};
use crate::store;

const BATCH: usize = 50;
const FIRST_RETRY: Duration = Duration::from_secs(10);
const LAST_RETRY: Duration = Duration::from_secs(600);

enum PhotoState {
    Pending { failures: u32 },
    Known,
    Failed { retry: Instant, failures: u32 },
}

struct CacheInner {
    signals: HashMap<String, Signal<Option<String>>>,
    states: HashMap<String, PhotoState>,
    queue: Vec<String>,
    asking: bool,
}

#[derive(Clone)]
struct AvatarCache(Rc<RefCell<CacheInner>>);

impl Default for AvatarCache {
    fn default() -> Self {
        Self(Rc::new(RefCell::new(CacheInner {
            signals: HashMap::new(),
            states: HashMap::new(),
            queue: Vec::new(),
            asking: false,
        })))
    }
}

fn cache() -> AvatarCache {
    global::<AvatarCache>().get_untracked()
}

/// Primary email address whose photo represents `conv` (matching `GPUI/src/model.rs`).
pub fn conversation_avatar_email(conv: &Conversation) -> String {
    conv.peers
        .first()
        .or(conv.from.as_ref())
        .map(|addr| addr.email.clone())
        .unwrap_or_default()
}

/// Renders a circular contact avatar: real cached photo when available, else warm initials circle.
pub fn avatar(email: &str, initial: &str, slot: u32, size_pt: f32) -> impl IntoElement {
    avatar_with_url(email, None, initial, slot, size_pt)
}

/// Recycled reactive circular avatar for virtualized list cells: updates monogram color, initial,
/// and optional cached photo in place without destroying or recreating native views on recycle.
pub fn avatar_reactive(
    email: Memo<String>,
    initials: Memo<String>,
    slot: Memo<u32>,
    size_pt: f32,
) -> View {
    let font_size = (size_pt * 0.42).clamp(10.0, 18.0);
    let failed_url: Signal<Option<String>> = signal(None);
    let photo_uri = computed(move || {
        let addr = email.get();
        let uri = lookup_or_queue(&addr).and_then(|sig| sig.get())?;
        if uri.is_empty() || failed_url.with(|f| f.as_deref() == Some(uri.as_str())) {
            None
        } else {
            Some(uri)
        }
    });

    view()
        .w(px(size_pt))
        .h(px(size_pt))
        .rounded_full()
        .overflow_hidden()
        .flex_shrink_0()
        .relative()
        .child(
            view()
                .w(px(size_pt))
                .h(px(size_pt))
                .rounded_full()
                .bg(move || crate::design::avatar_color(slot.get()))
                .items_center()
                .justify_center()
                .flex_shrink_0()
                .child(
                    text(move || {
                        let s = initials.get();
                        if s.is_empty() { "?".to_owned() } else { s }
                    })
                    .text_size(px(font_size))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(crate::design::Colors::on_accent())
                    .number_of_lines(1),
                ),
        )
        .child(dynamic(move || {
            let src = photo_uri.get()?;
            let fail_src = src.clone();
            Some(
                image(src)
                    .absolute()
                    .inset_0()
                    .w(px(size_pt))
                    .h(px(size_pt))
                    .rounded_full()
                    .object_fit(ResizeMode::Cover)
                    .on_error(move |_: &str| failed_url.set(Some(fail_src.clone()))),
            )
        }))
}

/// Renders a circular contact avatar, preferring an explicit `direct_url` (e.g. Google Chat photo)
/// or falling back to the engine's cached avatar for `email`, then the initials circle.
pub fn avatar_with_url(
    email: &str,
    direct_url: Option<&str>,
    initial: &str,
    slot: u32,
    size_pt: f32,
) -> impl IntoElement {
    let direct = direct_url
        .map(str::trim)
        .filter(|u| !u.is_empty())
        .map(str::to_owned);
    let photo_sig = if direct.is_none() {
        lookup_or_queue(email)
    } else {
        None
    };

    let initials = if initial.is_empty() {
        "?".to_owned()
    } else {
        initial.to_owned()
    };
    let failed = signal(false);

    view()
        .w(px(size_pt))
        .h(px(size_pt))
        .rounded_full()
        .overflow_hidden()
        .flex_shrink_0()
        .relative()
        .child(dynamic(move || {
            let uri = if failed.get() {
                None
            } else if let Some(u) = &direct {
                Some(u.clone())
            } else {
                photo_sig.and_then(|s| s.get())
            };

            match uri {
                Some(src) if !src.is_empty() => view()
                    .w(px(size_pt))
                    .h(px(size_pt))
                    .rounded_full()
                    .overflow_hidden()
                    .relative()
                    // Monogram behind the image prevents any blank flash while decoding.
                    .child(avatar_circle(initials.clone(), slot, size_pt))
                    .child(
                        image(src)
                            .absolute()
                            .inset_0()
                            .w(px(size_pt))
                            .h(px(size_pt))
                            .rounded_full()
                            .object_fit(ResizeMode::Cover)
                            .on_error(move |_: &str| failed.set(true)),
                    )
                    .into_element(),
                _ => avatar_circle(initials.clone(), slot, size_pt).into_element(),
            }
        }))
}

fn lookup_or_queue(email: &str) -> Option<Signal<Option<String>>> {
    let key = email.trim().to_ascii_lowercase();
    if key.is_empty() || !key.contains('@') {
        return None;
    }

    let c = cache();
    let mut inner = c.0.borrow_mut();

    let sig = *inner.signals.entry(key.clone()).or_insert_with(|| {
        let owner = store::store().root_owner;
        owner.run(|| signal(None))
    });

    let failures = match inner.states.get(&key) {
        Some(PhotoState::Known) | Some(PhotoState::Pending { .. }) => return Some(sig),
        Some(PhotoState::Failed { retry, failures }) => {
            if Instant::now() < *retry {
                return Some(sig);
            }
            *failures
        }
        None => 0,
    };

    inner.states.insert(key.clone(), PhotoState::Pending { failures });
    inner.queue.push(key);

    if !inner.asking {
        inner.asking = true;
        drop(inner);
        let cache_ref = c.clone();
        store::spawn_app(async move {
            // Coalesce addresses drawn within the current render frame into one engine call.
            timer(Duration::from_millis(8)).await;
            while let Some(batch) = take_next_batch(&cache_ref) {
                let answer = engine::engine().avatars(batch.clone(), Vec::new()).await;
                settle_batch(&cache_ref, batch, answer);
            }
        });
    }

    Some(sig)
}

fn take_next_batch(c: &AvatarCache) -> Option<Vec<String>> {
    let mut inner = c.0.borrow_mut();
    if inner.queue.is_empty() {
        inner.asking = false;
        return None;
    }
    let start = inner.queue.len().saturating_sub(BATCH);
    Some(inner.queue.split_off(start))
}

fn settle_batch(
    c: &AvatarCache,
    emails: Vec<String>,
    answer: Result<HashMap<String, Option<String>>, engine::MailError>,
) {
    let mut inner = c.0.borrow_mut();
    match answer {
        Ok(mut urls) => {
            for email in emails {
                let found = urls
                    .remove(&email)
                    .flatten()
                    .filter(|u| !u.is_empty());
                if let Some(sig) = inner.signals.get(&email).copied() {
                    if sig.get_untracked() != found {
                        sig.set(found);
                    }
                }
                inner.states.insert(email, PhotoState::Known);
            }
        }
        Err(_) => {
            let now = Instant::now();
            for email in emails {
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
