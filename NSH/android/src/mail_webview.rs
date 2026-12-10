//! Android native `"mail-webview"` component registered via `nsh-platform-android`'s public
//! `components!` / `NativeComponent` API.
//!
//! Hosts `dev.mailstream.nsh.MailWebView` without patching or modifying `nsh-platform-android`.

use serde_json::Value as JsonValue;

/// Component name referenced from `NSH/crates/reader` via `nsh_core::prelude::native("mail-webview")`.
#[cfg_attr(not(target_os = "android"), allow(dead_code))]
pub const COMPONENT_NAME: &str = "mail-webview";

/// Decoded `"doc"` prop sent atomically from `NSH/crates/reader`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct DocProp {
    html: String,
    script: String,
}

impl DocProp {
    fn from_json(value: &JsonValue) -> Option<Self> {
        let obj = value.as_object()?;
        let html = obj.get("html")?.as_str()?.to_owned();
        let script = obj
            .get("script")
            .and_then(JsonValue::as_str)
            .unwrap_or("")
            .to_owned();
        Some(Self { html, script })
    }
}

fn eval_script_from_args(args: &JsonValue) -> Option<&str> {
    args.as_str()
        .or_else(|| args.get("script").and_then(JsonValue::as_str))
        .filter(|s| !s.is_empty())
}

#[cfg(target_os = "android")]
mod android {
    use std::collections::HashMap;
    use std::rc::Rc;
    use std::sync::atomic::{AtomicI64, Ordering};
    use std::sync::{LazyLock, Mutex};

    use nsh::jni::JNIEnv;
    use nsh::jni::objects::{GlobalRef, JClass, JObject, JObjectArray, JString, JValue};
    use nsh::jni::sys::jlong;
    use nsh::{ComponentContext, Components, NativeComponent};
    use serde_json::Value as JsonValue;

    use super::{COMPONENT_NAME, DocProp, eval_script_from_args};

    static NEXT_HANDLE: AtomicI64 = AtomicI64::new(1);
    static INSTANCES: LazyLock<Mutex<HashMap<i64, ComponentContext>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));

    struct MailWebViewComponent {
        handle: i64,
        view: GlobalRef,
        last_doc: Option<DocProp>,
    }

    impl MailWebViewComponent {
        fn create(ctx: ComponentContext) -> Box<dyn NativeComponent> {
            let handle = NEXT_HANDLE.fetch_add(1, Ordering::Relaxed);
            INSTANCES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .insert(handle, ctx.clone());

            let view = ctx
                .with_env(|env| {
                    let android_ctx = ctx.android_context().as_obj();
                    let obj = env.new_object(
                        "dev/mailstream/nsh/MailWebView",
                        "(Landroid/content/Context;J)V",
                        &[JValue::Object(android_ctx), JValue::Long(handle)],
                    )?;
                    env.new_global_ref(obj)
                })
                .unwrap_or_else(|err| {
                    log::error!("mail-webview: failed to construct MailWebView: {err}");
                    INSTANCES
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .remove(&handle);
                    // Fallback empty View so the component box never crashes on creation error.
                    ctx.with_env(|env| {
                        let android_ctx = ctx.android_context().as_obj();
                        let fallback = env.new_object(
                            "android/view/View",
                            "(Landroid/content/Context;)V",
                            &[JValue::Object(android_ctx)],
                        )?;
                        env.new_global_ref(fallback)
                    })
                    .expect("android.view.View fallback")
                });

            Box::new(Self {
                handle,
                view,
                last_doc: None,
            })
        }
    }

    impl NativeComponent for MailWebViewComponent {
        fn view(&self) -> &GlobalRef {
            &self.view
        }

        fn set_prop(&mut self, env: &mut JNIEnv<'_>, name: &str, value: Option<&JsonValue>) {
            if name != "doc" {
                return;
            }
            let Some(doc) = value.and_then(DocProp::from_json) else {
                return;
            };
            if self.last_doc.as_ref() == Some(&doc) {
                return;
            }
            let res = (|| -> nsh::jni::errors::Result<()> {
                let jhtml = env.new_string(&doc.html)?;
                let jscript = env.new_string(&doc.script)?;
                env.call_method(
                    self.view.as_obj(),
                    "setContent",
                    "(Ljava/lang/String;Ljava/lang/String;)V",
                    &[JValue::Object(&jhtml), JValue::Object(&jscript)],
                )?;
                Ok(())
            })();
            match res {
                Ok(()) => self.last_doc = Some(doc),
                Err(err) => log::warn!("mail-webview: setContent failed: {err}"),
            }
        }

        fn command(&mut self, env: &mut JNIEnv<'_>, name: &str, args: &JsonValue) {
            if name != "eval" {
                return;
            }
            let Some(script) = eval_script_from_args(args) else {
                return;
            };
            let res = (|| -> nsh::jni::errors::Result<()> {
                let jscript = env.new_string(script)?;
                env.call_method(
                    self.view.as_obj(),
                    "evaluateJs",
                    "(Ljava/lang/String;)V",
                    &[JValue::Object(&jscript)],
                )?;
                Ok(())
            })();
            if let Err(err) = res {
                log::warn!("mail-webview: evaluateJs failed: {err}");
            }
        }

        fn destroy(&mut self, env: &mut JNIEnv<'_>) {
            INSTANCES
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&self.handle);
            let _ = env.call_method(self.view.as_obj(), "destroy", "()V", &[]);
        }
    }

    pub fn register(components: &Components) {
        components.register(COMPONENT_NAME, Rc::new(MailWebViewComponent::create));
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_mailstream_nsh_MailWebView_nativeOnMessage(
        mut env: JNIEnv<'_>,
        _class: JClass<'_>,
        handle: jlong,
        data: JString<'_>,
    ) {
        if handle == 0 || data.is_null() {
            return;
        }
        let Ok(text) = env.get_string(&data).map(String::from) else {
            return;
        };
        let ctx = INSTANCES
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&handle)
            .cloned();
        if let Some(ctx) = ctx {
            ctx.emit("message", JsonValue::String(text));
        }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_dev_mailstream_nsh_MailWebView_nativeServeInlinePart<'local>(
        mut env: JNIEnv<'local>,
        _class: JClass<'local>,
        url: JString<'local>,
    ) -> JObjectArray<'local> {
        if url.is_null() {
            return JObjectArray::from(JObject::null());
        }
        let Ok(url_str) = env.get_string(&url).map(String::from) else {
            return JObjectArray::from(JObject::null());
        };
        let Some((bytes, mime)) = mailstream::served_inline_part(&url_str) else {
            return JObjectArray::from(JObject::null());
        };
        let result = (|| -> nsh::jni::errors::Result<JObjectArray<'local>> {
            let arr = env.new_object_array(2, "java/lang/Object", JObject::null())?;
            let jmime = env.new_string(mime)?;
            let jbytes = env.byte_array_from_slice(&bytes)?;
            env.set_object_array_element(&arr, 0, &jmime)?;
            env.set_object_array_element(&arr, 1, &jbytes)?;
            Ok(arr)
        })();
        match result {
            Ok(arr) => arr,
            Err(err) => {
                log::warn!("mail-webview: nativeServeInlinePart JNI failed: {err}");
                JObjectArray::from(JObject::null())
            }
        }
    }
}

#[cfg(target_os = "android")]
pub use android::register;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn doc_prop_parses_html_and_optional_script() {
        let full = DocProp::from_json(&json!({
            "html": "<p>Hello</p>",
            "script": "window.__msPostState();"
        }))
        .expect("parses full doc prop");
        assert_eq!(full.html, "<p>Hello</p>");
        assert_eq!(full.script, "window.__msPostState();");

        let minimal = DocProp::from_json(&json!({ "html": "<p>Only HTML</p>" }))
            .expect("parses doc prop without script");
        assert_eq!(minimal.html, "<p>Only HTML</p>");
        assert_eq!(minimal.script, "");

        assert!(DocProp::from_json(&json!({ "script": "only" })).is_none());
        assert!(DocProp::from_json(&json!("plain string")).is_none());
    }

    #[test]
    fn eval_script_accepts_string_or_object_payload() {
        assert_eq!(
            eval_script_from_args(&json!("window.mailstreamFold(true)")),
            Some("window.mailstreamFold(true)")
        );
        assert_eq!(
            eval_script_from_args(&json!({ "script": "window.mailstreamFold(false)" })),
            Some("window.mailstreamFold(false)")
        );
        assert_eq!(eval_script_from_args(&json!("")), None);
        assert_eq!(eval_script_from_args(&json!(null)), None);
    }
}
