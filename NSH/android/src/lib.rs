//! Android `libnsh.so` entry point for Mailstream NSH.
//!
//! Configures writable app-private storage (`filesDir` / `cacheDir` / `tmp`), process environment
//! variables (`HOME`, `XDG_*`, `TMPDIR`, `MAILSTREAM_DATA_DIR`, `MAILSTREAM_CACHE_DIR`), and the
//! shared `mailstream_engine::Config` before the NSH root mounts so neither the engine nor iroh
//! Sync Group ever falls back to Android's read-only `/` root filesystem.

use std::path::PathBuf;
use std::sync::Arc;

mod mail_webview;
/// Writable app-private directory layout derived from Android's `Context.getFilesDir()` and
/// `Context.getCacheDir()`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct AndroidPaths {
    home_dir: PathBuf,
    xdg_data_home: PathBuf,
    xdg_cache_home: PathBuf,
    xdg_config_home: PathBuf,
    xdg_state_home: PathBuf,
    support_dir: PathBuf,
    cache_dir: PathBuf,
    tmp_dir: PathBuf,
}

impl AndroidPaths {
    fn from_app_dirs(files_dir: PathBuf, cache_dir: Option<PathBuf>) -> Self {
        let xdg_cache_home = cache_dir
            .filter(|dir| !dir.as_os_str().is_empty())
            .unwrap_or_else(|| files_dir.join("cache"));
        let support_dir = files_dir.join("Mailstream");
        let engine_cache_dir = xdg_cache_home.join("dev.mailstream.Mailstream");
        let tmp_dir = xdg_cache_home.join("tmp");
        Self {
            xdg_config_home: files_dir.join("config"),
            xdg_state_home: files_dir.join("state"),
            home_dir: files_dir.clone(),
            xdg_data_home: files_dir,
            xdg_cache_home,
            support_dir,
            cache_dir: engine_cache_dir,
            tmp_dir,
        }
    }

    fn env_pairs(&self) -> [(&'static str, &PathBuf); 8] {
        [
            ("HOME", &self.home_dir),
            ("XDG_DATA_HOME", &self.xdg_data_home),
            ("XDG_CACHE_HOME", &self.xdg_cache_home),
            ("XDG_CONFIG_HOME", &self.xdg_config_home),
            ("XDG_STATE_HOME", &self.xdg_state_home),
            ("TMPDIR", &self.tmp_dir),
            ("MAILSTREAM_DATA_DIR", &self.support_dir),
            ("MAILSTREAM_CACHE_DIR", &self.cache_dir),
        ]
    }

    fn engine_config(
        &self,
        open_url: Arc<dyn Fn(&str) + Send + Sync>,
        initial_foreground: bool,
    ) -> mailstream_engine::Config {
        let mut config = mailstream_engine::Config::for_this_app();
        config.support_directory = self.support_dir.clone();
        config.cache_directory = self.cache_dir.clone();
        config.keychain_directory = self.support_dir.clone();
        config.control_socket = false;
        config.initial_foreground = initial_foreground;
        config.oauth.open_url = open_url;
        config
    }
}

#[cfg(target_os = "android")]
mod android_runtime {
    use std::mem::ManuallyDrop;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Once, OnceLock};
    use std::time::Duration;

    use nsh::jni::JNIEnv;
    use nsh::jni::objects::{GlobalRef, JClass, JObject, JString, JValue};
    use nsh::jni::sys::jboolean;
    use nsh::notifications::{
        ForeignNotification, ForeignNotificationHandler, set_foreign_handler,
    };

    use super::AndroidPaths;

    static INIT: Once = Once::new();
    static FOREGROUND: AtomicBool = AtomicBool::new(false);
    static ENGINE_CONFIGURED: AtomicBool = AtomicBool::new(false);

    /// Runtime-initialized JNI references cached on the UI thread (where the app's
    /// `PathClassLoader` is active) so background Rust threads never call `FindClass`.
    static APP_CONTEXT: OnceLock<GlobalRef> = OnceLock::new();
    static CLASS_NOTIFICATIONS: OnceLock<GlobalRef> = OnceLock::new();
    static CLASS_FCM: OnceLock<GlobalRef> = OnceLock::new();
    static CLASS_LIFECYCLE: OnceLock<GlobalRef> = OnceLock::new();

    fn query_context_dir(method: &str) -> Option<PathBuf> {
        let raw_ctx = ndk_context::android_context().context();
        if raw_ctx.is_null() {
            return None;
        }
        let path = nsh::with_env(|env| {
            // SAFETY: `ndk_context` holds a global ref to the Android Application Context for the
            // lifetime of the process; `ManuallyDrop` avoids deleting it.
            let ctx = ManuallyDrop::new(unsafe { JObject::from_raw(raw_ctx.cast()) });
            let file = env.call_method(&*ctx, method, "()Ljava/io/File;", &[])?.l()?;
            if file.is_null() {
                return Ok(None);
            }
            let abs = env
                .call_method(&file, "getAbsolutePath", "()Ljava/lang/String;", &[])?
                .l()?;
            if abs.is_null() {
                return Ok(None);
            }
            let abs = JString::from(abs);
            let text: String = env.get_string(&abs)?.into();
            Ok((!text.trim().is_empty()).then(|| PathBuf::from(text)))
        });
        match path {
            Ok(dir) => dir,
            Err(err) => {
                log::warn!("mailstream-nsh-android: Context.{method}() failed: {err}");
                None
            }
        }
    }

    fn open_url_android(url: &str) {
        let url = url.to_owned();
        let result = nsh::with_env(|env| {
            let raw_ctx = ndk_context::android_context().context();
            if raw_ctx.is_null() {
                return Ok(());
            }
            let ctx = ManuallyDrop::new(unsafe { JObject::from_raw(raw_ctx.cast()) });
            let jurl = env.new_string(&url)?;
            let uri = env
                .call_static_method(
                    "android/net/Uri",
                    "parse",
                    "(Ljava/lang/String;)Landroid/net/Uri;",
                    &[JValue::Object(&jurl)],
                )?
                .l()?;
            let action = env.new_string("android.intent.action.VIEW")?;
            let intent = env.new_object(
                "android/content/Intent",
                "(Ljava/lang/String;Landroid/net/Uri;)V",
                &[JValue::Object(&action), JValue::Object(&uri)],
            )?;
            // FLAG_ACTIVITY_NEW_TASK is required when starting an Activity from Application Context.
            const FLAG_ACTIVITY_NEW_TASK: i32 = 0x1000_0000;
            env.call_method(
                &intent,
                "addFlags",
                "(I)Landroid/content/Intent;",
                &[JValue::Int(FLAG_ACTIVITY_NEW_TASK)],
            )?;
            env.call_method(
                &*ctx,
                "startActivity",
                "(Landroid/content/Intent;)V",
                &[JValue::Object(&intent)],
            )?;
            Ok(())
        });
        if let Err(err) = result {
            log::warn!("mailstream-nsh-android: open_url failed: {err}");
        }
    }

    fn ensure_engine_configured(paths: &AndroidPaths, initial_foreground: bool) {
        if ENGINE_CONFIGURED.load(Ordering::Acquire) {
            return;
        }
        for dir in [
            &paths.support_dir,
            &paths.cache_dir,
            &paths.tmp_dir,
            &paths.xdg_config_home,
            &paths.xdg_state_home,
        ] {
            if let Err(err) = std::fs::create_dir_all(dir) {
                log::warn!(
                    "mailstream-nsh-android: failed to create {}: {err}",
                    dir.display()
                );
            }
        }

        // SAFETY: invoked during single-threaded process/engine bootstrap before the engine
        // runtime reads environment variables.
        unsafe {
            for (key, value) in paths.env_pairs() {
                std::env::set_var(key, value);
            }
        }

        log::info!(
            "mailstream-nsh-android: configured support={} cache={} tmp={} initial_foreground={}",
            paths.support_dir.display(),
            paths.cache_dir.display(),
            paths.tmp_dir.display(),
            initial_foreground,
        );

        let config = paths.engine_config(Arc::new(open_url_android), initial_foreground);
        if mailstream::configure_engine(config).is_err() {
            log::debug!("mailstream-nsh-android: engine already configured");
        }
        ENGINE_CONFIGURED.store(true, Ordering::Release);
    }

    fn cache_java_refs_and_bootstrap_services() {
        let raw_ctx = ndk_context::android_context().context();
        if raw_ctx.is_null() {
            return;
        }
        let res = nsh::with_env(|env| {
            let ctx = ManuallyDrop::new(unsafe { JObject::from_raw(raw_ctx.cast()) });
            let ctx_ref = env.new_global_ref(&*ctx)?;
            let _ = APP_CONTEXT.set(ctx_ref);

            if let Ok(cls) = env.find_class("dev/mailstream/nsh/NshNotifications") {
                if let Ok(gref) = env.new_global_ref(&cls) {
                    let _ = CLASS_NOTIFICATIONS.set(gref);
                }
                let _ = env.call_static_method(
                    &cls,
                    "ensureChannels",
                    "(Landroid/content/Context;)V",
                    &[JValue::Object(&*ctx)],
                );
            }
            if let Ok(cls) = env.find_class("dev/mailstream/nsh/MailstreamFcm") {
                if let Ok(gref) = env.new_global_ref(&cls) {
                    let _ = CLASS_FCM.set(gref);
                }
                let _ = env.call_static_method(
                    &cls,
                    "start",
                    "(Landroid/content/Context;)V",
                    &[JValue::Object(&*ctx)],
                );
            }
            if let Ok(cls) = env.find_class("dev/mailstream/nsh/MailstreamLifecycle") {
                if let Ok(gref) = env.new_global_ref(&cls) {
                    let _ = CLASS_LIFECYCLE.set(gref);
                }
                let _ = env.call_static_method(
                    &cls,
                    "install",
                    "(Landroid/content/Context;)V",
                    &[JValue::Object(&*ctx)],
                );
            }
            Ok(())
        });
        if let Err(err) = res {
            log::warn!("mailstream-nsh-android: Java service bootstrap failed: {err}");
        }
    }

    fn present_notification_android(item: &mailstream::NotificationItem) -> bool {
        let (Some(cls), Some(ctx)) = (CLASS_NOTIFICATIONS.get(), APP_CONTEXT.get()) else {
            return false;
        };
        let res = nsh::with_env(|env| {
            let jtag = env.new_string(&item.tag)?;
            let jdedup = env.new_string(&item.dedup_id)?;
            let jchannel = env.new_string(&item.channel)?;
            let jtitle = env.new_string(&item.title)?;
            let jbody = env.new_string(&item.body)?;
            let jotp = env.new_string(item.otp_code.as_deref().unwrap_or(""))?;
            let shown = env
                .call_static_method(
                    <&JClass>::from(cls.as_obj()),
                    "showNotification",
                    "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)Z",
                    &[
                        JValue::Object(ctx.as_obj()),
                        JValue::Object(&jtag),
                        JValue::Object(&jdedup),
                        JValue::Object(&jchannel),
                        JValue::Object(&jtitle),
                        JValue::Object(&jbody),
                        JValue::Object(&jotp),
                    ],
                )?
                .z()?;
            Ok(shown)
        });
        match res {
            Ok(shown) => shown,
            Err(err) => {
                log::warn!("mailstream-nsh-android: NshNotifications.showNotification failed: {err}");
                false
            }
        }
    }

    fn init_fcm_options_via_jni(app_id: &str, api_key: &str, project_id: &str, sender_id: &str) {
        let (Some(cls), Some(ctx)) = (CLASS_FCM.get(), APP_CONTEXT.get()) else {
            return;
        };
        let res = nsh::with_env(|env| {
            let japp = env.new_string(app_id)?;
            let japi = env.new_string(api_key)?;
            let jproj = env.new_string(project_id)?;
            let jsender = env.new_string(sender_id)?;
            env.call_static_method(
                <&JClass>::from(cls.as_obj()),
                "initializeWithOptions",
                "(Landroid/content/Context;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V",
                &[
                    JValue::Object(ctx.as_obj()),
                    JValue::Object(&japp),
                    JValue::Object(&japi),
                    JValue::Object(&jproj),
                    JValue::Object(&jsender),
                ],
            )?;
            Ok(())
        });
        if let Err(err) = res {
            log::warn!("mailstream-nsh-android: MailstreamFcm.initializeWithOptions failed: {err}");
        }
    }

    struct AndroidForeignNotificationHandler;

    impl ForeignNotificationHandler for AndroidForeignNotificationHandler {
        fn pressed(&self, notification: &ForeignNotification) {
            if let Some(tag) = notification
                .extras
                .get("dev.mailstream.nsh.EXTRA_NOTIFICATION_TAG")
                .and_then(|v| v.as_str())
                && !tag.is_empty()
            {
                mailstream_nsh::notifications::enqueue_notification_press(tag.to_owned());
            }
        }
    }

    fn read_jstring(env: &mut JNIEnv<'_>, s: &JString<'_>) -> String {
        if s.is_null() {
            return String::new();
        }
        env.get_string(s).map(String::from).unwrap_or_default()
    }

    fn configure_from_java_dirs(files_dir: String, cache_dir: String) -> bool {
        if files_dir.trim().is_empty() {
            return false;
        }
        let paths = AndroidPaths::from_app_dirs(
            PathBuf::from(files_dir),
            (!cache_dir.trim().is_empty()).then(|| PathBuf::from(cache_dir)),
        );
        ensure_engine_configured(&paths, FOREGROUND.load(Ordering::Acquire));
        true
    }

    /// Initializes writable app directories, environment variables, the shared engine config,
    /// foreground lifecycle bridging, notification presenter, and FCM token sync before
    /// `mailstream_nsh::App` mounts.
    pub(super) fn init() {
        INIT.call_once(|| {
            FOREGROUND.store(true, Ordering::SeqCst);
            let files_dir = query_context_dir("getFilesDir").unwrap_or_else(|| {
                let fallback = mailstream_engine::support_directory();
                fallback
                    .parent()
                    .map(PathBuf::from)
                    .filter(|p| !p.as_os_str().is_empty() && p != std::path::Path::new("/"))
                    .unwrap_or(fallback)
            });
            let cache_dir = query_context_dir("getCacheDir");
            let paths = AndroidPaths::from_app_dirs(files_dir, cache_dir);
            ensure_engine_configured(&paths, true);

            // If this process was previously cold-started in background by an FCM wake, transition
            // the running engine into foreground now that AppActivity is launching.
            let engine = mailstream::Mailstream::new();
            engine.set_foreground(true);

            cache_java_refs_and_bootstrap_services();
            mailstream_nsh::notifications::set_platform_presenter(present_notification_android);
            set_foreign_handler(AndroidForeignNotificationHandler);

            engine.on_fcm_config(|fcm| {
                init_fcm_options_via_jni(&fcm.app_id, &fcm.api_key, &fcm.project_id, &fcm.sender_id);
            });
        });
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_mailstream_nsh_MailstreamLifecycle_nativeSetForeground(
        _env: JNIEnv<'_>,
        _class: JClass<'_>,
        foreground: jboolean,
    ) {
        let fg = foreground != 0;
        FOREGROUND.store(fg, Ordering::SeqCst);
        if ENGINE_CONFIGURED.load(Ordering::Acquire) {
            log::info!("mailstream-nsh-android: engine set_foreground({fg})");
            mailstream::Mailstream::new().set_foreground(fg);
        }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_mailstream_nsh_MailstreamFcm_nativeOnFcmToken(
        mut env: JNIEnv<'_>,
        _class: JClass<'_>,
        files_dir: JString<'_>,
        cache_dir: JString<'_>,
        device_id: JString<'_>,
        token: JString<'_>,
    ) {
        let files = read_jstring(&mut env, &files_dir);
        let cache = read_jstring(&mut env, &cache_dir);
        let device_id = read_jstring(&mut env, &device_id);
        let token = read_jstring(&mut env, &token);
        if device_id.is_empty() || token.is_empty() || !configure_from_java_dirs(files, cache) {
            return;
        }
        log::info!("mailstream-nsh-android: registering FCM token for device={device_id}");
        mailstream::Mailstream::new().set_fcm_device(device_id, token);
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_mailstream_nsh_MailstreamMessagingService_nativeOnPushWake<'local>(
        mut env: JNIEnv<'local>,
        _class: JClass<'local>,
        files_dir: JString<'local>,
        cache_dir: JString<'local>,
        source: JString<'local>,
        account: JString<'local>,
        subscription_id: JString<'local>,
    ) -> JString<'local> {
        let files = read_jstring(&mut env, &files_dir);
        let cache = read_jstring(&mut env, &cache_dir);
        let source = read_jstring(&mut env, &source);
        let account = read_jstring(&mut env, &account);
        let sub_id = read_jstring(&mut env, &subscription_id);
        let json = if configure_from_java_dirs(files, cache) {
            let engine = mailstream::Mailstream::new();
            let items = engine.background_push_wake_blocking(
                if source.is_empty() { "mail".into() } else { source },
                (!account.is_empty()).then_some(account),
                (!sub_id.is_empty()).then_some(sub_id),
                Duration::from_secs(15),
            );
            serde_json::to_string(&items).unwrap_or_else(|_| "[]".into())
        } else {
            "[]".into()
        };
        env.new_string(&json).unwrap_or_else(|_| JString::default())
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_mailstream_nsh_NshNotificationActionReceiver_nativeNotificationAction(
        mut env: JNIEnv<'_>,
        _class: JClass<'_>,
        files_dir: JString<'_>,
        cache_dir: JString<'_>,
        tag: JString<'_>,
        action_id: JString<'_>,
    ) {
        let files = read_jstring(&mut env, &files_dir);
        let cache = read_jstring(&mut env, &cache_dir);
        let tag = read_jstring(&mut env, &tag);
        let action_id = read_jstring(&mut env, &action_id);
        if tag.is_empty() || action_id.is_empty() || !configure_from_java_dirs(files, cache) {
            return;
        }
        if let Err(err) = mailstream::Mailstream::new().run_notification_action_blocking(&tag, &action_id) {
            log::warn!(
                "mailstream-nsh-android: notification action {action_id} failed for {tag}: {err}"
            );
        }
    }
}

#[cfg(target_os = "android")]
nsh::main!({
    android_runtime::init();
    nsh::Root::of::<mailstream_nsh::App>()
});

#[cfg(target_os = "android")]
nsh::components!(mail_webview::register);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_paths_derive_writable_layout_from_files_and_cache_dirs() {
        let paths = AndroidPaths::from_app_dirs(
            PathBuf::from("/data/user/0/dev.mailstream.nsh/files"),
            Some(PathBuf::from("/data/user/0/dev.mailstream.nsh/cache")),
        );
        assert_eq!(
            paths.home_dir,
            PathBuf::from("/data/user/0/dev.mailstream.nsh/files")
        );
        assert_eq!(
            paths.xdg_data_home,
            PathBuf::from("/data/user/0/dev.mailstream.nsh/files")
        );
        assert_eq!(
            paths.xdg_cache_home,
            PathBuf::from("/data/user/0/dev.mailstream.nsh/cache")
        );
        assert_eq!(
            paths.support_dir,
            PathBuf::from("/data/user/0/dev.mailstream.nsh/files/Mailstream")
        );
        assert_eq!(
            paths.cache_dir,
            PathBuf::from("/data/user/0/dev.mailstream.nsh/cache/dev.mailstream.Mailstream")
        );
        assert_eq!(
            paths.tmp_dir,
            PathBuf::from("/data/user/0/dev.mailstream.nsh/cache/tmp")
        );

        let env: std::collections::HashMap<_, _> = paths
            .env_pairs()
            .into_iter()
            .map(|(k, v)| (k, v.clone()))
            .collect();
        assert_eq!(env["HOME"], paths.home_dir);
        assert_eq!(env["XDG_DATA_HOME"], paths.xdg_data_home);
        assert_eq!(env["XDG_CACHE_HOME"], paths.xdg_cache_home);
        assert_eq!(env["XDG_CONFIG_HOME"], paths.xdg_config_home);
        assert_eq!(env["XDG_STATE_HOME"], paths.xdg_state_home);
        assert_eq!(env["TMPDIR"], paths.tmp_dir);
        assert_eq!(env["MAILSTREAM_DATA_DIR"], paths.support_dir);
        assert_eq!(env["MAILSTREAM_CACHE_DIR"], paths.cache_dir);

        let fg_config = paths.engine_config(Arc::new(|_| {}), true);
        assert_eq!(fg_config.support_directory, paths.support_dir);
        assert_eq!(fg_config.cache_directory, paths.cache_dir);
        assert_eq!(fg_config.keychain_directory, paths.support_dir);
        assert!(!fg_config.control_socket);
        assert!(fg_config.initial_foreground);

        let bg_config = paths.engine_config(Arc::new(|_| {}), false);
        assert!(!bg_config.initial_foreground);
    }

    #[test]
    fn android_paths_fall_back_to_files_cache_when_cache_dir_missing() {
        let paths = AndroidPaths::from_app_dirs(
            PathBuf::from("/data/user/0/dev.mailstream.nsh/files"),
            None,
        );
        assert_eq!(
            paths.xdg_cache_home,
            PathBuf::from("/data/user/0/dev.mailstream.nsh/files/cache")
        );
        assert_eq!(
            paths.cache_dir,
            PathBuf::from("/data/user/0/dev.mailstream.nsh/files/cache/dev.mailstream.Mailstream")
        );
        assert_eq!(
            paths.tmp_dir,
            PathBuf::from("/data/user/0/dev.mailstream.nsh/files/cache/tmp")
        );
    }
}
