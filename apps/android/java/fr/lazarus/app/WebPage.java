package fr.lazarus.app;

import android.app.Activity;
import android.app.Dialog;
import android.graphics.Bitmap;
import android.graphics.Color;
import android.net.Uri;
import android.view.Gravity;
import android.view.KeyEvent;
import android.view.ViewGroup;
import android.view.WindowManager;
import android.webkit.CookieManager;
import android.webkit.WebResourceRequest;
import android.webkit.WebSettings;
import android.webkit.WebStorage;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.TextView;
import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * Sign-in page of a network, on top of the app. It starts without any cookie and leaves none: only the Rust
 * code keeps what it needs. The site's address stays visible, so that people know who they give their
 * password to.
 */
final class WebPage {
    private final Activity activity;
    private Dialog mailbox;
    private WebView page;
    private TextView site;
    private volatile boolean closed = true;
    volatile String address = "";

    WebPage(Activity a) {
        activity = a;
    }

    void open(String url) {
        closed = false;
        address = "";
        activity.runOnUiThread(() -> {
            try {
                // Cookies go first: the page must not find an earlier connection.
                CookieManager.getInstance().removeAllCookies(x -> build(url));
            } catch (RuntimeException e) {
                // Android without WebView, or WebView being updated.
                closed = true;
            }
        });
    }

    private void build(String url) {
        if (closed || activity.isFinishing()) return;
        destroy();
        float d = activity.getResources().getDisplayMetrics().density;
        int m = (int) (8 * d);
        site = new TextView(activity);
        site.setTextColor(Color.WHITE);
        site.setSingleLine(true);
        site.setPadding(m, 0, m, 0);
        Button cancel = new Button(activity, null, android.R.attr.borderlessButtonStyle);
        cancel.setText("Cancel");
        cancel.setAllCaps(false);
        cancel.setTextColor(Color.WHITE);
        cancel.setOnClickListener(v -> close());
        LinearLayout bar = new LinearLayout(activity);
        bar.setGravity(Gravity.CENTER_VERTICAL);
        bar.setBackgroundColor(0xFF22282D);
        bar.setPadding(m, 0, m, 0);
        bar.addView(site, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        bar.addView(cancel, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, (int) (48 * d)));

        page = new WebView(activity);
        WebSettings r = page.getSettings();
        r.setJavaScriptEnabled(true);
        r.setDomStorageEnabled(true);
        r.setAllowFileAccess(false);
        r.setAllowContentAccess(false);
        r.setCacheMode(WebSettings.LOAD_NO_CACHE);
        // Google sometimes refuses to sign in an embedded page: it presents itself as the Chrome whose engine
        // it has.
        r.setUserAgentString(r.getUserAgentString().replace("; wv", "").replaceFirst("Version/\\S+ ", ""));
        page.setWebViewClient(new PageTracking(this));

        LinearLayout everything = new LinearLayout(activity);
        everything.setOrientation(LinearLayout.VERTICAL);
        everything.setBackgroundColor(0xFF22282D);
        everything.addView(bar);
        everything.addView(page, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1));
        mailbox = new Dialog(activity, android.R.style.Theme_Material_NoActionBar);
        mailbox.setContentView(everything);
        mailbox.getWindow().setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE);
        mailbox.setOnKeyListener((x, code, e) -> {
            if (code != KeyEvent.KEYCODE_BACK || page == null || !page.canGoBack()) return false;
            if (e.getAction() == KeyEvent.ACTION_UP) page.goBack();
            return true;
        });
        mailbox.setOnDismissListener(x -> close());
        mailbox.show();
        page.loadUrl(url);
    }

    void show(String u) {
        if (site == null) return;
        String host = u == null ? null : Uri.parse(u).getHost();
        site.setText(host == null ? "" : host);
    }

    boolean closed() {
        return closed;
    }

    String address() {
        return address;
    }

    String cookies(String url) {
        String c = closed ? null : CookieManager.getInstance().getCookie(url);
        return c == null ? "" : c;
    }

    /** Result in JSON, or `null` if the page doesn't answer. Not to be called from the interface thread. */
    String evaluate(String js) {
        CountDownLatch finished = new CountDownLatch(1);
        String[] r = new String[1];
        activity.runOnUiThread(() -> {
            if (page == null) finished.countDown();
            else page.evaluateJavascript(js, v -> {
                r[0] = v;
                finished.countDown();
            });
        });
        try {
            return finished.await(10, TimeUnit.SECONDS) ? r[0] : null;
        } catch (InterruptedException e) {
            return null;
        }
    }

    void close() {
        activity.runOnUiThread(() -> {
            if (closed) return;
            closed = true;
            destroy();
            CookieManager.getInstance().removeAllCookies(null);
            WebStorage.getInstance().deleteAllData();
        });
    }

    private void destroy() {
        Dialog b = mailbox;
        WebView p = page;
        mailbox = null;
        page = null;
        site = null;
        if (b != null) {
            b.setOnDismissListener(null);
            b.dismiss();
        }
        if (p != null) {
            p.stopLoading();
            p.clearCache(true);
            ViewGroup v = (ViewGroup) p.getParent();
            if (v != null) v.removeView(p);
            p.destroy();
        }
    }
}

/** Outside `WebPage`: d8 from the 34 tools fails on inner classes compiled by a recent JDK. */
final class PageTracking extends WebViewClient {
    private final WebPage host;

    PageTracking(WebPage h) {
        host = h;
    }

    @Override
    public boolean shouldOverrideUrlLoading(WebView v, WebResourceRequest q) {
        // No external app nor unencrypted address from this page.
        return !"https".equals(q.getUrl().getScheme());
    }

    @Override
    public void onPageStarted(WebView v, String u, Bitmap i) {
        // Not yet the address of a page that is ready.
        host.address = "";
        host.show(u);
    }

    @Override
    public void onPageFinished(WebView v, String u) {
        host.address = u;
        host.show(u);
    }
}
