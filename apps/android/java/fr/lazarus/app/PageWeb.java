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
 * Page de connexion à un réseau, par-dessus l'appli. Elle part sans aucun cookie et n'en laisse aucun : seul le code Rust
 * garde ce dont il a besoin. L'adresse du site reste visible, pour savoir à qui on donne son mot de passe.
 */
final class PageWeb {
    private final Activity activite;
    private Dialog boite;
    private WebView page;
    private TextView site;
    private volatile boolean fermee = true;
    volatile String adresse = "";

    PageWeb(Activity a) {
        activite = a;
    }

    void ouvrir(String url) {
        fermee = false;
        adresse = "";
        activite.runOnUiThread(() -> {
            try {
                // Les cookies partent d'abord : la page ne doit pas retrouver une connexion précédente.
                CookieManager.getInstance().removeAllCookies(x -> construire(url));
            } catch (RuntimeException e) {
                // Android sans WebView, ou WebView en cours de mise à jour.
                fermee = true;
            }
        });
    }

    private void construire(String url) {
        if (fermee || activite.isFinishing()) return;
        detruire();
        float d = activite.getResources().getDisplayMetrics().density;
        int m = (int) (8 * d);
        site = new TextView(activite);
        site.setTextColor(Color.WHITE);
        site.setSingleLine(true);
        site.setPadding(m, 0, m, 0);
        Button annuler = new Button(activite, null, android.R.attr.borderlessButtonStyle);
        annuler.setText("Annuler");
        annuler.setAllCaps(false);
        annuler.setTextColor(Color.WHITE);
        annuler.setOnClickListener(v -> fermer());
        LinearLayout barre = new LinearLayout(activite);
        barre.setGravity(Gravity.CENTER_VERTICAL);
        barre.setBackgroundColor(0xFF22282D);
        barre.setPadding(m, 0, m, 0);
        barre.addView(site, new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1));
        barre.addView(annuler, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT, (int) (48 * d)));

        page = new WebView(activite);
        WebSettings r = page.getSettings();
        r.setJavaScriptEnabled(true);
        r.setDomStorageEnabled(true);
        r.setAllowFileAccess(false);
        r.setAllowContentAccess(false);
        r.setCacheMode(WebSettings.LOAD_NO_CACHE);
        // Google refuse parfois de connecter une page intégrée : elle se présente comme le Chrome dont elle a le moteur.
        r.setUserAgentString(r.getUserAgentString().replace("; wv", "").replaceFirst("Version/\\S+ ", ""));
        page.setWebViewClient(new SuiviPage(this));

        LinearLayout tout = new LinearLayout(activite);
        tout.setOrientation(LinearLayout.VERTICAL);
        tout.setBackgroundColor(0xFF22282D);
        tout.addView(barre);
        tout.addView(page, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1));
        boite = new Dialog(activite, android.R.style.Theme_Material_NoActionBar);
        boite.setContentView(tout);
        boite.getWindow().setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_ADJUST_RESIZE);
        boite.setOnKeyListener((x, code, e) -> {
            if (code != KeyEvent.KEYCODE_BACK || page == null || !page.canGoBack()) return false;
            if (e.getAction() == KeyEvent.ACTION_UP) page.goBack();
            return true;
        });
        boite.setOnDismissListener(x -> fermer());
        boite.show();
        page.loadUrl(url);
    }

    void montrer(String u) {
        if (site == null) return;
        String hote = u == null ? null : Uri.parse(u).getHost();
        site.setText(hote == null ? "" : hote);
    }

    boolean fermee() {
        return fermee;
    }

    String adresse() {
        return adresse;
    }

    String cookies(String url) {
        String c = fermee ? null : CookieManager.getInstance().getCookie(url);
        return c == null ? "" : c;
    }

    /** Résultat en JSON, ou `null` si la page ne répond pas. À ne pas appeler depuis le fil de l'interface. */
    String evaluer(String js) {
        CountDownLatch fini = new CountDownLatch(1);
        String[] r = new String[1];
        activite.runOnUiThread(() -> {
            if (page == null) fini.countDown();
            else page.evaluateJavascript(js, v -> {
                r[0] = v;
                fini.countDown();
            });
        });
        try {
            return fini.await(10, TimeUnit.SECONDS) ? r[0] : null;
        } catch (InterruptedException e) {
            return null;
        }
    }

    void fermer() {
        activite.runOnUiThread(() -> {
            if (fermee) return;
            fermee = true;
            detruire();
            CookieManager.getInstance().removeAllCookies(null);
            WebStorage.getInstance().deleteAllData();
        });
    }

    private void detruire() {
        Dialog b = boite;
        WebView p = page;
        boite = null;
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

/** Hors de `PageWeb` : le d8 des outils 34 échoue sur les classes internes compilées par un JDK récent. */
final class SuiviPage extends WebViewClient {
    private final PageWeb hote;

    SuiviPage(PageWeb h) {
        hote = h;
    }

    @Override
    public boolean shouldOverrideUrlLoading(WebView v, WebResourceRequest q) {
        // Ni application externe ni adresse non chiffrée depuis cette page.
        return !"https".equals(q.getUrl().getScheme());
    }

    @Override
    public void onPageStarted(WebView v, String u, Bitmap i) {
        // Pas encore l'adresse d'une page prête.
        hote.adresse = "";
        hote.montrer(u);
    }

    @Override
    public void onPageFinished(WebView v, String u) {
        hote.adresse = u;
        hote.montrer(u);
    }
}
