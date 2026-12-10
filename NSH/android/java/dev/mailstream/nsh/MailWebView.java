package dev.mailstream.nsh;

import android.annotation.SuppressLint;
import android.content.Context;
import android.graphics.Bitmap;
import android.graphics.Color;
import android.view.View;
import android.view.ViewGroup;
import android.webkit.JavascriptInterface;
import android.webkit.RenderProcessGoneDetail;
import android.webkit.WebResourceRequest;
import android.webkit.WebResourceResponse;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;
import java.io.ByteArrayInputStream;
import java.util.Objects;

/**
 * Non-scrolling Android {@link WebView} host registered via {@code nsh-platform-android}'s public
 * {@code NativeComponent} API ({@code component("mail-webview")}).
 *
 * <p>Unlike NSH's built-in {@code WebBox}, this host never calls
 * {@code requestDisallowInterceptTouchEvent(true)} on {@code ACTION_DOWN}, blocks Chromium's
 * internal {@code requestDisallowInterceptTouchEvent(true)} calls from escaping this container,
 * disables {@code overScrollBy}/{@code scrollTo}/{@code canScroll*} and overscroll glow, and locks
 * {@code html, body { overflow: hidden !important; }} so the enclosing NSH reader {@code scroll()}
 * owns the single vertical scroll gesture and horizontal swipe-back.
 */
@SuppressLint({"ViewConstructor", "SetJavaScriptEnabled"})
public final class MailWebView extends FrameLayout {
    private static final String NO_SCROLL_JS = "(function () {"
            + " var id = 'ms-no-scroll';"
            + " function apply() {"
            + "   if (!document.documentElement || document.getElementById(id)) return;"
            + "   var s = document.createElement('style');"
            + "   s.id = id;"
            + "   s.textContent = 'html, body { overflow: hidden !important; }';"
            + "   document.documentElement.appendChild(s);"
            + " }"
            + " if (document.documentElement) apply();"
            + " else document.addEventListener('readystatechange', apply, { once: true });"
            + "})();";

    private static final class NonScrollingWebView extends WebView {
        NonScrollingWebView(Context context) {
            super(context);
        }

        @Override
        protected boolean overScrollBy(
                int deltaX, int deltaY, int scrollX, int scrollY,
                int scrollRangeX, int scrollRangeY, int maxOverScrollX, int maxOverScrollY,
                boolean isTouchEvent) {
            return false;
        }

        @Override
        public void scrollTo(int x, int y) {
            if (getScrollX() != 0 || getScrollY() != 0) {
                super.scrollTo(0, 0);
            }
        }

        @Override
        public boolean canScrollVertically(int direction) {
            return false;
        }

        @Override
        public boolean canScrollHorizontally(int direction) {
            return false;
        }
    }

    private final class Bridge {
        @JavascriptInterface
        public void postMessage(String data) {
            if (data == null) return;
            post(() -> {
                if (!disposed && !processGone && nativeHandle != 0) {
                    nativeOnMessage(nativeHandle, data);
                }
            });
        }
    }

    private final class Client extends WebViewClient {
        @Override
        public WebResourceResponse shouldInterceptRequest(WebView view, WebResourceRequest request) {
            if (request == null || request.getUrl() == null) return null;
            String url = request.getUrl().toString();
            if (!url.startsWith("mscid://")) return null;
            Object[] served = nativeServeInlinePart(url);
            if (served != null && served.length == 2
                    && served[0] instanceof String && served[1] instanceof byte[]) {
                String mime = (String) served[0];
                byte[] bytes = (byte[]) served[1];
                return new WebResourceResponse(mime, null, new ByteArrayInputStream(bytes));
            }
            return new WebResourceResponse(
                    "text/plain", "UTF-8", 404, "Not Found", null,
                    new ByteArrayInputStream(new byte[0]));
        }

        @Override
        public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
            if (disposed || processGone) return true;
            if (request != null && request.isForMainFrame() && request.getUrl() != null) {
                String url = request.getUrl().toString();
                if (!url.isEmpty() && !"about:blank".equals(url) && nativeHandle != 0) {
                    post(() -> {
                        if (!disposed && !processGone && nativeHandle != 0) {
                            nativeOnMessage(nativeHandle, "link:" + url);
                        }
                    });
                }
                return true;
            }
            return false;
        }

        @Override
        public void onPageStarted(WebView view, String url, Bitmap favicon) {
            if (disposed || processGone) return;
            view.evaluateJavascript(NO_SCROLL_JS, null);
        }

        @Override
        public void onPageCommitVisible(WebView view, String url) {
            if (disposed || processGone) return;
            view.evaluateJavascript(NO_SCROLL_JS, null);
        }

        @Override
        public void onPageFinished(WebView view, String url) {
            if (disposed || processGone) return;
            view.evaluateJavascript(NO_SCROLL_JS, null);
            if (injectedJs != null && !injectedJs.isEmpty()) {
                view.evaluateJavascript(injectedJs, null);
            }
        }

        @Override
        public boolean onRenderProcessGone(WebView view, RenderProcessGoneDetail detail) {
            if (disposed || processGone || view != web) return true;
            processGone = true;
            removeView(web);
            web.destroy();
            web = null;
            return true;
        }
    }

    private NonScrollingWebView web;
    private long nativeHandle;
    private String lastHtml;
    private String injectedJs;
    private boolean disposed;
    private boolean processGone;

    public MailWebView(Context context, long nativeHandle) {
        super(context);
        this.nativeHandle = nativeHandle;
        setBackgroundColor(Color.TRANSPARENT);
        createWebView(context);
    }

    @SuppressWarnings("deprecation") // setSaveFormData: honored on older Android releases.
    private void createWebView(Context context) {
        try {
            NonScrollingWebView v = new NonScrollingWebView(context);
            v.setBackgroundColor(Color.TRANSPARENT);
            v.setVerticalScrollBarEnabled(false);
            v.setHorizontalScrollBarEnabled(false);
            v.setOverScrollMode(View.OVER_SCROLL_NEVER);
            WebSettings settings = v.getSettings();
            settings.setJavaScriptEnabled(true);
            settings.setDomStorageEnabled(false);
            settings.setCacheMode(WebSettings.LOAD_NO_CACHE);
            settings.setSaveFormData(false);
            settings.setAllowFileAccess(false);
            settings.setAllowContentAccess(false);
            settings.setSupportZoom(false);
            settings.setBuiltInZoomControls(false);
            settings.setDisplayZoomControls(false);
            v.addJavascriptInterface(new Bridge(), "nsh");
            v.setWebViewClient(new Client());
            addView(v, new LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT,
                    ViewGroup.LayoutParams.MATCH_PARENT));
            web = v;
            processGone = false;
        } catch (RuntimeException e) {
            android.util.Log.w("mailstream", "MailWebView unavailable: " + e);
            web = null;
            if (nativeHandle != 0) {
                nativeOnMessage(nativeHandle, "unavailable");
            }
        }
    }

    @Override
    public void requestDisallowInterceptTouchEvent(boolean disallowIntercept) {
        // Never allow Chromium's WebView to block the enclosing reader ScrollBox or swipe-back.
        if (disallowIntercept) return;
        super.requestDisallowInterceptTouchEvent(false);
    }

    public void setContent(String html, String script) {
        if (disposed) return;
        if (web == null || processGone) {
            createWebView(getContext());
        }
        if (web == null) return;
        if (Objects.equals(html, lastHtml) && Objects.equals(script, injectedJs)) {
            return;
        }
        lastHtml = html;
        injectedJs = script;
        web.loadDataWithBaseURL(null, html != null ? html : "", "text/html", "UTF-8", null);
    }

    public void evaluateJs(String script) {
        if (disposed || processGone || web == null || script == null || script.isEmpty()) return;
        web.evaluateJavascript(script, null);
    }

    public void destroy() {
        if (disposed) return;
        disposed = true;
        nativeHandle = 0;
        if (web != null) {
            NonScrollingWebView target = web;
            web = null;
            removeView(target);
            target.removeJavascriptInterface("nsh");
            target.stopLoading();
            target.destroy();
        }
    }

    private static native void nativeOnMessage(long handle, String data);

    private static native Object[] nativeServeInlinePart(String url);
}
