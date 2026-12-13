//! macOS, Android & desktop system notification bridge for Mailstream NSH, aligned with
//! `GPUI/src/notifications.rs`.
//!
//! Subscribes to the engine's `on_new_mail` and `on_new_chat` live push streams, applies the
//! shared `notifications.*` settings and persistent deduplication (`notified.json`) via the
//! engine, delivers native OS notifications (including macOS `TimeSensitive` OTP banners with
//! a non-activating "复制验证码" `UNNotificationAction` and Android `IMPORTANCE_HIGH` channels via
//! platform hooks), keeps the Dock unread badge in sync, and activates the main window and
//! navigates directly to the target conversation or chat space when a notification body is
//! clicked.

use std::cell::RefCell;
use std::sync::{LazyLock, Mutex};

use nsh_core::element::desktop::WindowRef;
use nsh_core::notifications::{Notification, NotificationPermission};
use nsh_core::prelude::*;
use tokio::sync::mpsc::{UnboundedReceiver, UnboundedSender, unbounded_channel};

use crate::engine::{self, MailboxRole, NewChat, NewMail, NotificationItem};
use crate::store::{self, Section};

/// macOS `UNNotificationCategory` identifier for one-time verification code banners.
pub const OTP_CATEGORY_ID: &str = "dev.mailstream.otp";
/// Action identifier for copying an OTP code directly to the clipboard without focusing the app.
pub const COPY_OTP_ACTION_ID: &str = "dev.mailstream.action.copy_otp";
/// Action button title displayed on OTP notifications.
pub const COPY_OTP_ACTION_TITLE: &str = "复制验证码";

#[cfg(any(target_os = "macos", test))]
const DEFAULT_ACTION_ID: &str = "com.apple.UNNotificationDefaultActionIdentifier";

#[derive(Default)]
struct ExternalPressQueue {
    pending: Vec<String>,
    sender: Option<UnboundedSender<String>>,
}

impl ExternalPressQueue {
    fn push(&mut self, tag: String) {
        if let Some(tx) = &self.sender {
            if tx.send(tag.clone()).is_ok() {
                return;
            }
            self.sender = None;
        }
        self.pending.push(tag);
    }

    fn attach(&mut self) -> (Vec<String>, UnboundedReceiver<String>) {
        let (tx, rx) = unbounded_channel();
        self.sender = Some(tx);
        let pending = std::mem::take(&mut self.pending);
        (pending, rx)
    }
}

static EXTERNAL_PRESSES: LazyLock<Mutex<ExternalPressQueue>> =
    LazyLock::new(|| Mutex::new(ExternalPressQueue::default()));
static PLATFORM_PRESENTER: LazyLock<Mutex<Option<fn(&NotificationItem) -> bool>>> =
    LazyLock::new(|| Mutex::new(None));

fn external_presses() -> &'static Mutex<ExternalPressQueue> {
    &EXTERNAL_PRESSES
}

/// Enqueues a notification body tap (`mail:<conversation_id>` or `chat:<account>\n<space>`) from a
/// native platform delegate (e.g., macOS custom `UNUserNotificationCenterDelegate` or Android
/// foreign intent fallback). Safe to call from any thread, including before [`start`] runs.
pub fn enqueue_notification_press(tag: String) {
    if tag.trim().is_empty() {
        return;
    }
    if let Ok(mut queue) = external_presses().lock() {
        queue.push(tag);
    }
}

/// Registers a platform-specific notification presenter (used by Android NSH to post notifications
/// through `NshNotifications` with `IMPORTANCE_HIGH` channels and quick-action buttons).
pub fn set_platform_presenter(presenter: fn(&NotificationItem) -> bool) {
    if let Ok(mut guard) = PLATFORM_PRESENTER.lock() {
        *guard = Some(presenter);
    }
}

fn try_platform_presenter(item: &NotificationItem) -> bool {
    let presenter = PLATFORM_PRESENTER.lock().ok().and_then(|guard| *guard);
    presenter.is_some_and(|f| f(item))
}

/// Installs Mailstream's custom macOS `UNUserNotificationCenterDelegate` and registers the OTP
/// notification category (`dev.mailstream.otp` with non-activating "复制验证码" action).
///
/// Must be called on the main thread before `nsh_platform_macos::run_app` enables
/// `nsh-platform-apple`'s default delegate; `nsh-platform-apple::notifications::install()` checks
/// `center.delegate` and preserves an already-installed delegate.
#[cfg(target_os = "macos")]
pub fn install_macos_delegate() {
    macos::install_delegate();
}

/// Classified user interaction from macOS `UNUserNotificationCenterDelegate`.
#[cfg(any(target_os = "macos", test))]
#[derive(Clone, Debug, PartialEq, Eq)]
enum MacOsNotificationAction {
    CopyOtp(String),
    OpenRoute(String),
    Ignore,
}

#[cfg(any(target_os = "macos", test))]
fn classify_macos_response(
    action_id: &str,
    request_id: &str,
    tag_override: Option<&str>,
    otp_code: Option<&str>,
) -> MacOsNotificationAction {
    if action_id == COPY_OTP_ACTION_ID {
        if let Some(code) = otp_code.map(str::trim).filter(|c| !c.is_empty()) {
            return MacOsNotificationAction::CopyOtp(code.to_owned());
        }
        return MacOsNotificationAction::Ignore;
    }
    if action_id == DEFAULT_ACTION_ID {
        let tag = tag_override
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .unwrap_or(request_id);
        if !tag.is_empty() {
            return MacOsNotificationAction::OpenRoute(tag.to_owned());
        }
    }
    MacOsNotificationAction::Ignore
}
#[derive(Clone)]
struct NotificationState {
    started: Signal<bool>,
    permission: Signal<NotificationPermission>,
    main_window: Signal<Option<WindowRef>>,
}

impl Default for NotificationState {
    fn default() -> Self {
        Self {
            started: signal(false),
            permission: signal(NotificationPermission::Default),
            main_window: signal(None),
        }
    }
}

fn state() -> NotificationState {
    global::<NotificationState>().get_untracked()
}

/// Attaches the primary user [`WindowRef`] so notification clicks can bring the window forward
/// and check whether it is already active.
pub fn attach_window(win: WindowRef) {
    state().main_window.set(Some(win));
}

/// Current OS notification permission as a reactive signal (for Settings → Notifications).
pub fn permission() -> NotificationPermission {
    state().permission.get()
}

/// Queries the current OS notification permission without prompting the user.
pub fn refresh_permission() {
    store::spawn_app(async move {
        let perm = notification_permission().await;
        state().permission.set(perm);
    });
}

/// Explicitly asks macOS / the OS for notification permission and updates the Settings indicator.
pub fn request_permission() {
    store::spawn_app(async move {
        let perm = request_notification_permission().await;
        state().permission.set(perm);
    });
}

enum Incoming {
    Mail(NewMail),
    Chat(NewChat),
}

fn is_shots_mode() -> bool {
    #[cfg(any(feature = "seed", test))]
    {
        mailstream_engine::shots::running()
    }
    #[cfg(not(any(feature = "seed", test)))]
    {
        false
    }
}

fn main_window_focused() -> bool {
    state()
        .main_window
        .with_untracked(|w| w.as_ref().and_then(WindowRef::state).is_some_and(|st| st.focused))
}

fn activate_main_window() {
    if let Some(win) = state().main_window.get_untracked() {
        win.show();
        win.focus();
    }
}

/// Starts OS notification delivery, press routing, and Dock badge synchronization (idempotent per
/// NSH surface).
pub fn start() {
    let ns = state();
    if ns.started.get_untracked() {
        return;
    }
    ns.started.set(true);

    refresh_permission();

    // Listen for clicks on delivered OS notifications (including launches triggered by a press).
    store::spawn_app(async move {
        loop {
            let pressed_id = next_notification_press().await;
            if pressed_id.is_empty() {
                break;
            }
            handle_notification_press(&pressed_id);
        }
    });

    // Drain and listen for clicks forwarded by native platform delegates (macOS custom
    // UNUserNotificationCenterDelegate / Android foreign intent fallback).
    let (pending, mut ext_rx) = external_presses()
        .lock()
        .expect("external press queue lock")
        .attach();
    store::spawn_app(async move {
        for tag in pending {
            handle_notification_press(&tag);
        }
        while let Some(tag) = ext_rx.recv().await {
            handle_notification_press(&tag);
        }
    });

    if is_shots_mode() {
        return;
    }

    // Keep the macOS Dock badge synchronized with the unified Inbox unread count.
    let s = store::store();
    let owner = s.root_owner;
    owner.run(|| {
        let last_badge = RefCell::new(None::<u32>);
        effect(move || {
            let unread = store::unified_badge(MailboxRole::Inbox);
            let mut prev = last_badge.borrow_mut();
            if *prev != Some(unread) {
                *prev = Some(unread);
                set_badge(unread);
            }
        });
    });

    // Subscribe to engine new-mail and new-chat streams.
    let (tx, mut rx) = unbounded_channel::<Incoming>();
    let tx_mail = tx.clone();
    engine::engine().on_new_mail(move |mail| {
        let _ = tx_mail.send(Incoming::Mail(mail));
    });
    engine::engine().on_new_chat(move |chat| {
        let _ = tx.send(Incoming::Chat(chat));
    });

    store::spawn_app(async move {
        while let Some(incoming) = rx.recv().await {
            handle_incoming(incoming).await;
        }
    });
}

async fn ensure_permission() -> bool {
    let current = notification_permission().await;
    state().permission.set(current);
    match current {
        NotificationPermission::Granted => true,
        NotificationPermission::Default => {
            let asked = request_notification_permission().await;
            state().permission.set(asked);
            asked == NotificationPermission::Granted
        }
        NotificationPermission::Denied | NotificationPermission::Unavailable => false,
    }
}

async fn handle_incoming(incoming: Incoming) {
    let eng = engine::engine();
    let window_active = main_window_focused();
    let s = store::store();

    match incoming {
        Incoming::Mail(mail) => {
            let Some(item) = eng.format_mail_notification(&mail) else {
                return;
            };
            let viewing = window_active
                && s.section.get_untracked() == Section::Mail
                && s.selected_id.get_untracked().as_deref() == Some(mail.conversation_id.as_str());
            if viewing {
                // Record as seen so a later background wake never re-notifies it.
                let _ = eng.claim_notification(&item.dedup_id);
                return;
            }
            if !eng.claim_notification(&item.dedup_id) {
                return;
            }
            if !ensure_permission().await {
                return;
            }
            deliver_notification(item).await;
        }
        Incoming::Chat(chat) => {
            let Some(item) = eng.format_chat_notification(&chat) else {
                return;
            };
            let viewing = window_active
                && s.section.get_untracked() == Section::Chat
                && s.active_chat
                    .with_untracked(|active| active.as_ref() == Some(&(chat.account.clone(), chat.space.clone())));
            if viewing {
                let _ = eng.claim_notification(&item.dedup_id);
                return;
            }
            if !eng.claim_notification(&item.dedup_id) {
                return;
            }
            if !ensure_permission().await {
                return;
            }
            deliver_notification(item).await;
        }
    }
}

async fn deliver_notification(item: NotificationItem) {
    if try_platform_presenter(&item) {
        return;
    }
    #[cfg(target_os = "macos")]
    if let Some(code) = item
        .otp_code
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    {
        if macos::post_otp_notification(&item, code) {
            return;
        }
    }
    let _ = show_notification(Notification::new(item.tag, item.title, item.body)).await;
}

/// Parsed destination from an engine notification tag (`mail:<id>` or `chat:<account>\n<space>`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotificationRoute {
    Mail { conversation_id: String },
    Chat { account: String, space: String },
}

impl NotificationRoute {
    pub fn parse(tag: &str) -> Option<Self> {
        if let Some(conv_id) = tag.strip_prefix("mail:") {
            if conv_id.is_empty() {
                return None;
            }
            return Some(Self::Mail {
                conversation_id: conv_id.to_owned(),
            });
        }
        if let Some(rest) = tag.strip_prefix("chat:")
            && let Some((account, space)) = rest.split_once('\n')
            && !account.is_empty()
            && !space.is_empty()
        {
            return Some(Self::Chat {
                account: account.to_owned(),
                space: space.to_owned(),
            });
        }
        None
    }
}

/// Parses a notification tag (`mail:<conversation_id>` or `chat:<account>\n<space>`), activates
/// the main window, and navigates directly to the corresponding conversation or chat space.
///
/// Returns `true` when the tag matched a known Mailstream notification route.
pub fn handle_notification_press(tag: &str) -> bool {
    let Some(route) = NotificationRoute::parse(tag) else {
        return false;
    };
    activate_main_window();
    match route {
        NotificationRoute::Mail { conversation_id } => {
            store::open_notification_mail(conversation_id);
        }
        NotificationRoute::Chat { account, space } => {
            store::open_notification_chat(account, space);
        }
    }
    true
}

#[cfg(target_os = "macos")]
mod macos {
    use std::cell::RefCell;
    use std::ffi::CStr;
    use std::sync::LazyLock;

    use block2::{DynBlock, RcBlock};
    use dispatch2::DispatchQueue;
    use nsh_platform_macos::objc2::{
        AnyThread, MainThreadMarker, define_class, msg_send,
        rc::Retained,
        runtime::{AnyClass, AnyObject, NSObject, NSObjectProtocol},
        sel,
    };
    use nsh_platform_macos::objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
    use nsh_platform_macos::objc2_foundation::{NSArray, NSBundle, NSDictionary, NSError, NSNumber, NSString};

    use super::{
        COPY_OTP_ACTION_ID, COPY_OTP_ACTION_TITLE, MacOsNotificationAction, OTP_CATEGORY_ID,
        classify_macos_response, enqueue_notification_press,
    };
    use crate::engine::NotificationItem;

    /// `UNNotificationPresentationOptions`: Badge (1) | Sound (2) | List (8) | Banner (16).
    const PRESENTATION_ALL: usize = 1 | 2 | 8 | 16;
    /// `UNNotificationInterruptionLevelTimeSensitive` (macOS 12+).
    const INTERRUPTION_LEVEL_TIME_SENSITIVE: usize = 2;
    /// `UNNotificationActionOptions`: none (stays in background without activating the app).
    const ACTION_OPTIONS_BACKGROUND: usize = 0;
    /// `UNNotificationCategoryOptions`: none.
    const CATEGORY_OPTIONS_NONE: usize = 0;

    /// Marker NSH uses so `close_all` continues to recognize Mailstream notifications.
    const USER_INFO_NSH_MARKER: &str = "nsh";
    const USER_INFO_TAG: &str = "mailstreamTag";
    const USER_INFO_OTP_CODE: &str = "otpCode";

    thread_local! {
        /// Retains the delegate because `UNUserNotificationCenter.delegate` is weak.
        static DELEGATE: RefCell<Option<Retained<MailstreamNotificationDelegate>>> =
            const { RefCell::new(None) };
    }

    static FRAMEWORK_LOADED: LazyLock<bool> = LazyLock::new(|| {
        let path: &CStr =
            c"/System/Library/Frameworks/UserNotifications.framework/UserNotifications";
        // SAFETY: loads the macOS system UserNotifications framework once for the process.
        !unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_LAZY) }.is_null()
    });

    fn framework_loaded() -> bool {
        *FRAMEWORK_LOADED
    }

    fn center() -> Option<Retained<AnyObject>> {
        if !framework_loaded() || NSBundle::mainBundle().bundleIdentifier().is_none() {
            return None;
        }
        let class = AnyClass::get(c"UNUserNotificationCenter")?;
        // SAFETY: safe once the process has a bundle identifier and the framework is loaded.
        Some(unsafe { msg_send![class, currentNotificationCenter] })
    }

    pub(super) fn user_info_string(info: &NSDictionary, key: &str) -> Option<String> {
        let ns_key = NSString::from_str(key);
        // SAFETY: documented NSDictionary lookup by NSString key.
        let val: Option<Retained<AnyObject>> = unsafe { msg_send![info, objectForKey: &*ns_key] };
        val.and_then(|obj| obj.downcast_ref::<NSString>().map(ToString::to_string))
    }

    pub(super) fn write_pasteboard(board: &NSPasteboard, text: &str) -> bool {
        board.clearContents();
        // SAFETY: `NSPasteboardTypeString` is an immutable AppKit constant.
        board.setString_forType(&NSString::from_str(text), unsafe { NSPasteboardTypeString })
    }

    fn copy_otp_to_general_pasteboard(code: String) {
        let copy = move || {
            let ok = write_pasteboard(&NSPasteboard::generalPasteboard(), &code);
            if !ok {
                log::warn!("notifications: failed to write OTP code to macOS general pasteboard");
            }
        };
        if MainThreadMarker::new().is_some() {
            copy();
        } else {
            DispatchQueue::main().exec_sync(copy);
        }
    }

    fn register_categories(center: &AnyObject) {
        let (Some(action_cls), Some(category_cls), Some(set_cls)) = (
            AnyClass::get(c"UNNotificationAction"),
            AnyClass::get(c"UNNotificationCategory"),
            AnyClass::get(c"NSSet"),
        ) else {
            return;
        };
        // SAFETY: documented UserNotifications / Foundation factory methods with non-activating
        // `ACTION_OPTIONS_BACKGROUND` (0) so clicking "复制验证码" never focuses Mailstream.
        unsafe {
            let action: Retained<AnyObject> = msg_send![
                action_cls,
                actionWithIdentifier: &*NSString::from_str(COPY_OTP_ACTION_ID),
                title: &*NSString::from_str(COPY_OTP_ACTION_TITLE),
                options: ACTION_OPTIONS_BACKGROUND
            ];
            let actions = NSArray::from_retained_slice(&[action]);
            let empty_intents = NSArray::<NSString>::new();
            let category: Retained<AnyObject> = msg_send![
                category_cls,
                categoryWithIdentifier: &*NSString::from_str(OTP_CATEGORY_ID),
                actions: &*actions,
                intentIdentifiers: &*empty_intents,
                options: CATEGORY_OPTIONS_NONE
            ];
            let categories: Retained<AnyObject> = msg_send![set_cls, setWithObject: &*category];
            let () = msg_send![center, setNotificationCategories: &*categories];
        }
    }

    define_class!(
        #[unsafe(super(NSObject))]
        #[name = "MailstreamNotificationDelegate"]
        struct MailstreamNotificationDelegate;

        unsafe impl NSObjectProtocol for MailstreamNotificationDelegate {}

        impl MailstreamNotificationDelegate {
            #[unsafe(method(userNotificationCenter:willPresentNotification:withCompletionHandler:))]
            fn will_present(
                &self,
                _center: &AnyObject,
                _notification: &AnyObject,
                done: &DynBlock<dyn Fn(usize)>,
            ) {
                done.call((PRESENTATION_ALL,));
            }

            #[unsafe(method(userNotificationCenter:didReceiveNotificationResponse:withCompletionHandler:))]
            fn did_receive(
                &self,
                _center: &AnyObject,
                response: &AnyObject,
                done: &DynBlock<dyn Fn()>,
            ) {
                // SAFETY: documented properties of UNNotificationResponse / UNNotification /
                // UNNotificationRequest / UNNotificationContent.
                let (action_id, request_id, tag_override, otp_code) = unsafe {
                    let action: Retained<NSString> = msg_send![response, actionIdentifier];
                    let notification: Retained<AnyObject> = msg_send![response, notification];
                    let request: Retained<AnyObject> = msg_send![&*notification, request];
                    let req_id: Retained<NSString> = msg_send![&*request, identifier];
                    let content: Retained<AnyObject> = msg_send![&*request, content];
                    let info: Option<Retained<NSDictionary>> = msg_send![&*content, userInfo];
                    let tag_override = info.as_deref().and_then(|d| user_info_string(d, USER_INFO_TAG));
                    let otp_code = info.as_deref().and_then(|d| user_info_string(d, USER_INFO_OTP_CODE));
                    (action.to_string(), req_id.to_string(), tag_override, otp_code)
                };

                match classify_macos_response(
                    &action_id,
                    &request_id,
                    tag_override.as_deref(),
                    otp_code.as_deref(),
                ) {
                    MacOsNotificationAction::CopyOtp(code) => {
                        copy_otp_to_general_pasteboard(code);
                    }
                    MacOsNotificationAction::OpenRoute(tag) => {
                        enqueue_notification_press(tag);
                    }
                    MacOsNotificationAction::Ignore => {}
                }
                done.call(());
            }
        }
    );

    pub fn install_delegate() {
        let Some(center) = center() else {
            return;
        };
        register_categories(&center);
        DELEGATE.with(|slot| {
            let mut guard = slot.borrow_mut();
            if guard.is_none() {
                // SAFETY: `MailstreamNotificationDelegate` inherits `NSObject` and implements the
                // optional `UNUserNotificationCenterDelegate` methods.
                let delegate: Retained<MailstreamNotificationDelegate> =
                    unsafe { msg_send![MailstreamNotificationDelegate::alloc(), init] };
                let () = unsafe { msg_send![&*center, setDelegate: &*delegate] };
                *guard = Some(delegate);
            }
        });
    }

    pub fn post_otp_notification(item: &NotificationItem, otp_code: &str) -> bool {
        let Some(center) = center() else {
            return false;
        };
        let (Some(content_cls), Some(request_cls), Some(sound_cls)) = (
            AnyClass::get(c"UNMutableNotificationContent"),
            AnyClass::get(c"UNNotificationRequest"),
            AnyClass::get(c"UNNotificationSound"),
        ) else {
            return false;
        };
        register_categories(&center);

        let request_id = if item.dedup_id.is_empty() {
            item.tag.as_str()
        } else {
            item.dedup_id.as_str()
        };

        // SAFETY: documented UserNotifications classes, selectors, and property types.
        unsafe {
            let content: Retained<AnyObject> = msg_send![content_cls, new];
            let () = msg_send![&*content, setTitle: &*NSString::from_str(&item.title)];
            let () = msg_send![&*content, setBody: &*NSString::from_str(&item.body)];
            let () = msg_send![&*content, setCategoryIdentifier: &*NSString::from_str(OTP_CATEGORY_ID)];
            let () = msg_send![&*content, setThreadIdentifier: &*NSString::from_str(&item.tag)];

            let sound: Retained<AnyObject> = msg_send![sound_cls, defaultSound];
            let () = msg_send![&*content, setSound: &*sound];

            let has_level: bool =
                msg_send![&*content, respondsToSelector: sel!(setInterruptionLevel:)];
            if has_level {
                let () = msg_send![&*content, setInterruptionLevel: INTERRUPTION_LEVEL_TIME_SENSITIVE];
            }
            let has_relevance: bool =
                msg_send![&*content, respondsToSelector: sel!(setRelevanceScore:)];
            if has_relevance {
                let () = msg_send![&*content, setRelevanceScore: 1.0_f64];
            }

            let key_nsh = NSString::from_str(USER_INFO_NSH_MARKER);
            let key_tag = NSString::from_str(USER_INFO_TAG);
            let key_otp = NSString::from_str(USER_INFO_OTP_CODE);
            let val_nsh = NSNumber::new_bool(true);
            let val_tag = NSString::from_str(&item.tag);
            let val_otp = NSString::from_str(otp_code);
            let info = NSDictionary::<NSString, AnyObject>::from_slices(
                &[&*key_nsh, &*key_tag, &*key_otp],
                &[val_nsh.as_ref(), val_tag.as_ref(), val_otp.as_ref()],
            );
            let () = msg_send![&*content, setUserInfo: &*info];

            let trigger: Option<&AnyObject> = None;
            let request: Retained<AnyObject> = msg_send![
                request_cls,
                requestWithIdentifier: &*NSString::from_str(request_id),
                content: &*content,
                trigger: trigger
            ];
            let done = RcBlock::new(|error: *mut NSError| {
                if let Some(error) = error.as_ref() {
                    log::warn!(
                        "notifications: failed to post macOS OTP notification: {}",
                        error.localizedDescription()
                    );
                }
            });
            let () = msg_send![
                &*center,
                addNotificationRequest: &*request,
                withCompletionHandler: &*done
            ];
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_mail_and_chat_notification_tags() {
        assert_eq!(
            NotificationRoute::parse("mail:c-design-42"),
            Some(NotificationRoute::Mail {
                conversation_id: "c-design-42".to_owned()
            })
        );
        assert_eq!(
            NotificationRoute::parse("chat:sam@example.com\nspaces/nsh-design"),
            Some(NotificationRoute::Chat {
                account: "sam@example.com".to_owned(),
                space: "spaces/nsh-design".to_owned()
            })
        );
        assert_eq!(NotificationRoute::parse("mail:"), None);
        assert_eq!(NotificationRoute::parse("chat:sam@example.com"), None);
        assert_eq!(NotificationRoute::parse("chat:\nspaces/a"), None);
        assert_eq!(NotificationRoute::parse("unknown:123"), None);
    }

    #[test]
    fn classifies_macos_otp_copy_default_body_and_dismiss_actions() {
        // Clicking "复制验证码" copies the OTP code without opening or focusing the main window.
        assert_eq!(
            classify_macos_response(
                COPY_OTP_ACTION_ID,
                "mail:me@gmail.com:m-1",
                Some("mail:conv-otp"),
                Some(" 482910 "),
            ),
            MacOsNotificationAction::CopyOtp("482910".to_owned())
        );
        // Copy action with missing/blank code is ignored safely.
        assert_eq!(
            classify_macos_response(COPY_OTP_ACTION_ID, "mail:conv-otp", None, Some("   ")),
            MacOsNotificationAction::Ignore
        );
        // Clicking notification body uses mailstreamTag override when request id is dedup_id.
        assert_eq!(
            classify_macos_response(
                DEFAULT_ACTION_ID,
                "mail:me@gmail.com:m-1",
                Some("mail:conv-otp"),
                Some("482910"),
            ),
            MacOsNotificationAction::OpenRoute("mail:conv-otp".to_owned())
        );
        // Regular NSH notification body press falls back to request identifier.
        assert_eq!(
            classify_macos_response(DEFAULT_ACTION_ID, "mail:conv-regular", None, None),
            MacOsNotificationAction::OpenRoute("mail:conv-regular".to_owned())
        );
        // Dismissing or unknown actions neither copy nor open the window.
        assert_eq!(
            classify_macos_response(
                "com.apple.UNNotificationDismissActionIdentifier",
                "mail:conv-otp",
                Some("mail:conv-otp"),
                Some("482910"),
            ),
            MacOsNotificationAction::Ignore
        );
    }

    #[test]
    fn external_press_queue_buffers_until_attached() {
        let mut queue = ExternalPressQueue::default();
        queue.push("mail:first".to_owned());
        queue.push("chat:me@x.com\nspaces/a".to_owned());
        let (pending, mut rx) = queue.attach();
        assert_eq!(pending, vec!["mail:first", "chat:me@x.com\nspaces/a"]);
        queue.push("mail:second".to_owned());
        assert_eq!(rx.try_recv().ok().as_deref(), Some("mail:second"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_pasteboard_and_user_info_helpers_round_trip() {
        use nsh_platform_macos::objc2::runtime::AnyObject;
        use nsh_platform_macos::objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
        use nsh_platform_macos::objc2_foundation::{NSDictionary, NSNumber, NSString};

        let board = NSPasteboard::pasteboardWithUniqueName();
        assert!(macos::write_pasteboard(&board, "482910"));
        // SAFETY: `NSPasteboardTypeString` is an immutable AppKit constant.
        let read_back = board.stringForType(unsafe { NSPasteboardTypeString });
        assert_eq!(read_back.map(|s| s.to_string()).as_deref(), Some("482910"));

        let key_nsh = NSString::from_str("nsh");
        let key_tag = NSString::from_str("mailstreamTag");
        let key_otp = NSString::from_str("otpCode");
        let val_nsh = NSNumber::new_bool(true);
        let val_tag = NSString::from_str("mail:conv-otp");
        let val_otp = NSString::from_str("482910");
        let info = NSDictionary::<NSString, AnyObject>::from_slices(
            &[&*key_nsh, &*key_tag, &*key_otp],
            &[val_nsh.as_ref(), val_tag.as_ref(), val_otp.as_ref()],
        );
        let raw: &NSDictionary = unsafe { &*(&*info as *const _ as *const NSDictionary) };
        assert_eq!(macos::user_info_string(raw, "mailstreamTag").as_deref(), Some("mail:conv-otp"));
        assert_eq!(macos::user_info_string(raw, "otpCode").as_deref(), Some("482910"));
        assert_eq!(macos::user_info_string(raw, "nsh"), None);
    }
}
