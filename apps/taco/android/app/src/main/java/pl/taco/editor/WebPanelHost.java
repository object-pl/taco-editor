package pl.taco.editor;

import android.app.Activity;
import android.content.Intent;
import android.net.Uri;
import android.os.Message;
import android.view.Gravity;
import android.view.View;
import android.view.ViewGroup;
import android.webkit.CookieManager;
import android.webkit.WebChromeClient;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebStorage;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.FrameLayout;

/**
 * Isolated, ephemeral {@link WebView} child attached to {@link MainActivity}'s window decor view
 * for Taco's {@code Panel::Web} ({@code docs/agent-present.md} §2).
 *
 * Security boundaries:
 * - Only {@code http://} and {@code https://} URLs are accepted on initial load and every redirect.
 * - Cookies are disabled and cleared on open/close; cache is disabled; web storage is wiped on close.
 * - No JavaScript bridge ({@code addJavascriptInterface}) is ever registered.
 * - Autoplay requires a user gesture ({@code setMediaPlaybackRequiresUserGesture(true)}).
 * - Popups ({@code window.open} / {@code target="_blank"}) are blocked and reported back to Rust so
 *   the panel can offer "Open in external browser".
 */
final class WebPanelHost {
    private WebView webView;
    private int lastX = -1;
    private int lastY = -1;
    private int lastW = -1;
    private int lastH = -1;
    private boolean lastVisible = false;

    static native void reportEvent(String kind, String payload);

    private static boolean isHttpOrHttps(Uri uri) {
        if (uri == null) return false;
        String scheme = uri.getScheme();
        return "http".equalsIgnoreCase(scheme) || "https".equalsIgnoreCase(scheme);
    }

    private static boolean isHttpOrHttpsString(String url) {
        if (url == null) return false;
        return isHttpOrHttps(Uri.parse(url));
    }

    void navigate(Activity activity, String url) {
        if (!isHttpOrHttpsString(url)) {
            reportEvent("blocked", url == null ? "" : url);
            return;
        }
        activity.runOnUiThread(() -> {
            WebView wv = ensureWebView(activity);
            wv.loadUrl(url);
        });
    }

    void back(Activity activity) {
        activity.runOnUiThread(() -> {
            if (webView != null && webView.canGoBack()) {
                webView.goBack();
            }
        });
    }

    void reload(Activity activity) {
        activity.runOnUiThread(() -> {
            if (webView != null) {
                webView.reload();
            }
        });
    }

    void sync(Activity activity, int x, int y, int w, int h, boolean visible) {
        activity.runOnUiThread(() -> {
            if (webView == null) {
                lastX = x;
                lastY = y;
                lastW = w;
                lastH = h;
                lastVisible = visible;
                return;
            }
            if (x != lastX || y != lastY || w != lastW || h != lastH) {
                lastX = x;
                lastY = y;
                lastW = w;
                lastH = h;
                FrameLayout.LayoutParams lp = new FrameLayout.LayoutParams(
                        Math.max(1, w), Math.max(1, h), Gravity.TOP | Gravity.START);
                lp.leftMargin = Math.max(0, x);
                lp.topMargin = Math.max(0, y);
                webView.setLayoutParams(lp);
            }
            if (visible != lastVisible) {
                lastVisible = visible;
                webView.setVisibility(visible && w > 0 && h > 0 ? View.VISIBLE : View.GONE);
            }
        });
    }

    void close(Activity activity) {
        activity.runOnUiThread(() -> {
            if (webView == null) return;
            WebView wv = webView;
            webView = null;
            lastVisible = false;
            lastX = lastY = lastW = lastH = -1;
            try {
                wv.stopLoading();
                wv.loadUrl("about:blank");
                wv.clearHistory();
                wv.clearCache(true);
                wv.clearFormData();
                CookieManager cm = CookieManager.getInstance();
                cm.removeAllCookies(null);
                cm.flush();
                WebStorage.getInstance().deleteAllData();
                ViewGroup parent = (ViewGroup) wv.getParent();
                if (parent != null) {
                    parent.removeView(wv);
                }
                wv.destroy();
            } catch (RuntimeException e) {
                reportEvent("error", "close failed: " + e.getMessage());
            }
        });
    }

    static void openExternal(Activity activity, String url) {
        if (!isHttpOrHttpsString(url)) {
            reportEvent("blocked", url == null ? "" : url);
            return;
        }
        activity.runOnUiThread(() -> {
            try {
                Intent intent = new Intent(Intent.ACTION_VIEW, Uri.parse(url));
                intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                activity.startActivity(intent);
            } catch (RuntimeException e) {
                reportEvent("error", "external browser failed: " + e.getMessage());
            }
        });
    }

    private WebView ensureWebView(Activity activity) {
        if (webView != null) {
            return webView;
        }
        CookieManager cm = CookieManager.getInstance();
        cm.setAcceptCookie(false);
        cm.removeAllCookies(null);

        WebView wv = new WebView(activity);
        cm.setAcceptThirdPartyCookies(wv, false);

        WebSettings settings = wv.getSettings();
        settings.setJavaScriptEnabled(true);
        settings.setDomStorageEnabled(true);
        settings.setDatabaseEnabled(false);
        settings.setCacheMode(WebSettings.LOAD_NO_CACHE);
        settings.setSaveFormData(false);
        settings.setAllowFileAccess(false);
        settings.setAllowContentAccess(false);
        settings.setAllowFileAccessFromFileURLs(false);
        settings.setAllowUniversalAccessFromFileURLs(false);
        settings.setMediaPlaybackRequiresUserGesture(true);
        settings.setSupportMultipleWindows(true);
        settings.setJavaScriptCanOpenWindowsAutomatically(false);

        wv.setWebViewClient(new WebViewClient() {
            @Override
            public boolean shouldOverrideUrlLoading(WebView view, WebResourceRequest request) {
                Uri uri = request.getUrl();
                if (isHttpOrHttps(uri)) {
                    reportEvent("url", uri.toString());
                    return false;
                }
                reportEvent("blocked", uri == null ? "" : uri.toString());
                return true;
            }

            @Override
            public void doUpdateVisitedHistory(WebView view, String url, boolean isReload) {
                if (isHttpOrHttpsString(url)) {
                    reportEvent("url", url);
                }
            }
        });

        wv.setWebChromeClient(new WebChromeClient() {
            @Override
            public boolean onCreateWindow(WebView view, boolean isDialog, boolean isUserGesture, Message resultMsg) {
                WebView.HitTestResult hit = view.getHitTestResult();
                String extra = hit != null ? hit.getExtra() : null;
                if (isHttpOrHttpsString(extra)) {
                    reportEvent("popup", extra);
                } else {
                    String current = view.getUrl();
                    if (isHttpOrHttpsString(current)) {
                        reportEvent("popup", current);
                    }
                }
                return false;
            }
        });

        int w = Math.max(1, lastW);
        int h = Math.max(1, lastH);
        FrameLayout.LayoutParams lp = new FrameLayout.LayoutParams(w, h, Gravity.TOP | Gravity.START);
        lp.leftMargin = Math.max(0, lastX);
        lp.topMargin = Math.max(0, lastY);
        wv.setVisibility(lastVisible && lastW > 0 && lastH > 0 ? View.VISIBLE : View.GONE);

        ViewGroup decor = (ViewGroup) activity.getWindow().getDecorView();
        decor.addView(wv, lp);
        webView = wv;
        return wv;
    }
}
