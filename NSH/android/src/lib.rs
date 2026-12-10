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
    ) -> mailstream_engine::Config {
        let mut config = mailstream_engine::Config::for_this_app();
        config.support_directory = self.support_dir.clone();
        config.cache_directory = self.cache_dir.clone();
        config.keychain_directory = self.support_dir.clone();
        config.control_socket = false;
        config.oauth.open_url = open_url;
        config
    }
}

#[cfg(target_os = "android")]
mod android_runtime {
    use std::mem::ManuallyDrop;
    use std::path::PathBuf;
    use std::sync::{Arc, Once};

    use nsh::jni::objects::{JObject, JString, JValue};

    use super::AndroidPaths;

    static INIT: Once = Once::new();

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

    /// Initializes writable app directories, environment variables, and the shared engine config
    /// once per process before `mailstream_nsh::App` mounts.
    pub(super) fn init() {
        INIT.call_once(|| {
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

            // SAFETY: invoked once on the UI thread before NSH spawns the Rust app or Mailstream
            // starts its engine runtime.
            unsafe {
                for (key, value) in paths.env_pairs() {
                    std::env::set_var(key, value);
                }
            }

            log::info!(
                "mailstream-nsh-android: configured support={} cache={} tmp={}",
                paths.support_dir.display(),
                paths.cache_dir.display(),
                paths.tmp_dir.display(),
            );

            let config = paths.engine_config(Arc::new(open_url_android));
            if mailstream::configure_engine(config).is_err() {
                log::warn!("mailstream-nsh-android: engine already configured");
            }
        });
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

        let config = paths.engine_config(Arc::new(|_| {}));
        assert_eq!(config.support_directory, paths.support_dir);
        assert_eq!(config.cache_directory, paths.cache_dir);
        assert_eq!(config.keychain_directory, paths.support_dir);
        assert!(!config.control_socket);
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
