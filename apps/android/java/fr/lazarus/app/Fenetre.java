package fr.lazarus.app;

import android.app.Activity;
import android.app.NativeActivity;
import android.content.Intent;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.ImageDecoder;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Process;
import android.provider.MediaStore;
import android.view.View;
import android.view.WindowInsets;
import android.widget.FrameLayout;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;

/**
 * Fenêtre de l'appli. `NativeActivity` seule ne donne au clavier aucun champ de texte et ne sait pas ouvrir la galerie :
 * les deux passent par ici, le reste est dessiné par le code Rust.
 */
public class Fenetre extends NativeActivity {
    private static final int CHOIX = 11;
    /** Comme `medias::MAX_ENVOI`. */
    private static final long MAX = 100L * 1024 * 1024;

    static {
        // La même bibliothèque que celle de NativeActivity : elle porte les méthodes natives ci-dessous.
        System.loadLibrary("lazarus_android");
    }

    static native void saisi(int epoque, String texte, int debut, int fin);

    static native void valider();

    /** Les marges ont changé, il faut redessiner. */
    static native void reveil();

    /** Fichier copié dans le cache, ou `null` avec la raison (`null` aussi si rien n'est choisi). */
    static native void choisi(String chemin, String erreur);

    /** Image donnée par le clavier : fichier copié dans le cache, ou `null` avec la raison. */
    static native void recu(String chemin, String erreur);

    private interface Reponse {
        void dire(String chemin, String erreur);
    }

    private Champ champ;
    /** Bas de la fenêtre pendant que le clavier glisse, -1 sinon. */
    volatile int basEnMouvement = -1;

    @Override
    protected void onCreate(Bundle etat) {
        super.onCreate(etat);
        champ = new Champ(this);
        addContentView(champ, new FrameLayout.LayoutParams(1, 1));
        View racine = getWindow().getDecorView();
        racine.setOnApplyWindowInsetsListener((v, i) -> {
            reveil();
            return v.onApplyWindowInsets(i);
        });
        if (Build.VERSION.SDK_INT >= 30) Glissement.suivre(this, racine);
    }

    /**
     * Android recrée parfois la fenêtre (thème du système, langue…). La boucle d'événements de winit n'en sort jamais :
     * l'attendre figerait l'appli sur son écran de démarrage. On termine donc le processus : elle se rouvre normalement.
     */
    @Override
    protected void onDestroy() {
        Process.killProcess(Process.myPid());
    }

    // Appelées par le code Rust, depuis son propre fil.

    /** Marges du système en pixels : haut, droite, bas, gauche. */
    public int[] marges() {
        WindowInsets i = getWindow().getDecorView().getRootWindowInsets();
        if (i == null) return null;
        int bas = basEnMouvement;
        return new int[] {i.getSystemWindowInsetTop(), i.getSystemWindowInsetRight(),
                bas >= 0 ? bas : i.getSystemWindowInsetBottom(), i.getSystemWindowInsetLeft()};
    }

    public void ecrire(int epoque, String texte, int debut, int fin, int genre, boolean montrer) {
        runOnUiThread(() -> champ.poser(epoque, texte, debut, fin, genre, montrer));
    }

    public void montrerClavier() {
        runOnUiThread(() -> champ.montrer());
    }

    public void cacherClavier() {
        runOnUiThread(() -> champ.cacher());
    }

    public void choisir(boolean videos) {
        runOnUiThread(() -> {
            Intent i;
            if (Build.VERSION.SDK_INT >= 33) {
                // Sélecteur du système : aucune permission à demander, l'appli ne reçoit que le fichier choisi.
                i = new Intent(MediaStore.ACTION_PICK_IMAGES);
                if (!videos) i.setType("image/*");
            } else {
                i = new Intent(Intent.ACTION_GET_CONTENT).addCategory(Intent.CATEGORY_OPENABLE).setType(videos ? "*/*" : "image/*");
                if (videos) i.putExtra(Intent.EXTRA_MIME_TYPES, new String[] {"image/*", "video/*"});
            }
            try {
                startActivityForResult(i, CHOIX);
            } catch (RuntimeException e) {
                choisi(null, "Aucune galerie sur cet appareil.");
            }
        });
    }

    @Override
    protected void onActivityResult(int demande, int resultat, Intent donnees) {
        super.onActivityResult(demande, resultat, donnees);
        if (demande != CHOIX) return;
        Uri u = resultat == Activity.RESULT_OK && donnees != null ? donnees.getData() : null;
        if (u == null) {
            choisi(null, null);
            return;
        }
        new Thread(() -> prendre(u, Fenetre::choisi)).start();
    }

    /** `fin` : rend au clavier l'accès au fichier. */
    void recevoir(Uri u, Runnable fin) {
        new Thread(() -> {
            prendre(u, Fenetre::recu);
            fin.run();
        }).start();
    }

    private void prendre(Uri u, Reponse r) {
        File f = null;
        try {
            f = File.createTempFile("choix", null, getCacheDir());
            copier(u, f);
            r.dire(f.getPath(), null);
        } catch (IOException | RuntimeException e) {
            if (f != null) f.delete();
            r.dire(null, e instanceof TropGros ? "Fichier trop gros : 100 Mo au plus." : "Fichier illisible.");
        }
    }

    private static final class TropGros extends IOException {}

    private void copier(Uri u, File f) throws IOException {
        String type = getContentResolver().getType(u);
        // Format des photos de bien des téléphones, que ni l'appli ni les réseaux ne lisent.
        if (type != null && (type.startsWith("image/hei") || type.equals("image/avif"))) {
            Bitmap b;
            if (Build.VERSION.SDK_INT >= 28) {
                b = ImageDecoder.decodeBitmap(ImageDecoder.createSource(getContentResolver(), u),
                        (d, infos, s) -> d.setAllocator(ImageDecoder.ALLOCATOR_SOFTWARE));
            } else {
                try (InputStream e = getContentResolver().openInputStream(u)) {
                    b = BitmapFactory.decodeStream(e);
                }
            }
            if (b == null) throw new IOException();
            try (OutputStream s = new FileOutputStream(f)) {
                b.compress(Bitmap.CompressFormat.JPEG, 92, s);
            }
            return;
        }
        try (InputStream e = getContentResolver().openInputStream(u); OutputStream s = new FileOutputStream(f)) {
            if (e == null) throw new IOException();
            byte[] t = new byte[1 << 16];
            long total = 0;
            for (int n; (n = e.read(t)) > 0; ) {
                total += n;
                if (total > MAX) throw new TropGros();
                s.write(t, 0, n);
            }
        }
    }
}
