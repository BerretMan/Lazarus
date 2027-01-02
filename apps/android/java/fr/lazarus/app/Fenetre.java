package fr.lazarus.app;

import android.Manifest;
import android.app.Activity;
import android.app.NativeActivity;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;
import android.graphics.ImageDecoder;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Process;
import android.provider.MediaStore;
import android.util.Log;
import android.view.View;
import android.view.WindowInsets;
import android.widget.FrameLayout;
import java.io.File;
import java.io.FileOutputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;

/**
 * The app's window. `NativeActivity` alone gives the keyboard no text field and can't open the gallery: both
 * go through here, the rest is drawn by the Rust code. The class keeps its French name (“Window”): launchers
 * remember it, and a rename would remove the icon people placed on their home screen.
 */
public class Fenetre extends NativeActivity {
    private static final int CHOICE = 11;
    private static final int MIC = 12;
    /** Same as `medias::MAX_SENDING`. */
    private static final long MAX = 100L * 1024 * 1024;

    static {
        // The same library as NativeActivity's: it carries the native methods below.
        System.loadLibrary("lazarus_android");
    }

    static native void typedText(int epoch, String text, int beginning, int end);

    static native void validate();

    /** The margins changed, it has to be redrawn. */
    static native void wake();

    /** File copied to the cache, or `null` with the reason (`null` too if nothing is chosen). */
    static native void picked(String path, String error);

    /** Image given by the keyboard: file copied to the cache, or `null` with the reason. */
    static native void got(String path, String error);

    /** Link request read in a QR code. */
    static native void prompt(String text);

    /** Notification tapped: its conversation. */
    static native void touched(String conv);

    static final String CONV = "conv";

    /** Answer to the request to use the microphone. */
    static native void mic(boolean allowed);

    private interface Answer {
        void tell(String path, String error);
    }

    private Field field;
    private final WebPage web = new WebPage(this);
    /** Bottom of the window while the keyboard slides, -1 otherwise. */
    volatile int bottomMoving = -1;
    /** A call needs the microphone. */
    private boolean call;
    /** The app is on screen. */
    static volatile boolean in_front;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        field = new Field(this);
        addContentView(field, new FrameLayout.LayoutParams(1, 1));
        View root_dir = getWindow().getDecorView();
        root_dir.setOnApplyWindowInsetsListener((v, i) -> {
            wake();
            return v.onApplyWindowInsets(i);
        });
        if (Build.VERSION.SDK_INT >= 30) Dragging.follow_up(this, root_dir);
        open(getIntent());
    }

    @Override
    protected void onResume() {
        super.onResume();
        in_front = true;
    }

    @Override
    protected void onPause() {
        in_front = false;
        super.onPause();
    }

    @Override
    protected void onNewIntent(Intent i) {
        super.onNewIntent(i);
        open(i);
    }

    private static void open(Intent i) {
        String t = i != null && Intent.ACTION_VIEW.equals(i.getAction()) ? i.getDataString() : null;
        if (t != null && t.length() < 4096) prompt(t);
        String c = i != null ? i.getStringExtra(CONV) : null;
        if (c != null && c.length() < 1024) touched(c);
    }

    /**
     * Android sometimes creates the window again (system theme, language…). winit's event loop never gets out
     * of it: waiting for it would freeze the app on its start screen. So we end the process: it opens again
     * normally.
     */
    @Override
    protected void onDestroy() {
        Process.killProcess(Process.myPid());
    }

    // Called by the Rust code, from its own thread.

    /** System margins in pixels: top, right, bottom, left. */
    public int[] margins() {
        WindowInsets i = getWindow().getDecorView().getRootWindowInsets();
        if (i == null) return null;
        int bottom = bottomMoving;
        return new int[] {i.getSystemWindowInsetTop(), i.getSystemWindowInsetRight(),
                bottom >= 0 ? bottom : i.getSystemWindowInsetBottom(), i.getSystemWindowInsetLeft()};
    }

    public void write(int epoch, String text, int beginning, int end, int kind, boolean show) {
        runOnUiThread(() -> field.put_down(epoch, text, beginning, end, kind, show));
    }

    public void showKeyboard() {
        runOnUiThread(() -> field.show());
    }

    public void hideKeyboard() {
        runOnUiThread(() -> field.hide());
    }

    /** Stays active for as long as it takes to copy this code into another app; `null`: it is over. */
    public void keep(String code) {
        runOnUiThread(() -> {
            Intent i = new Intent(this, Guard.class);
            try {
                if (code == null) stopService(i);
                else startForegroundService(i.putExtra("code", code));
            } catch (RuntimeException e) {
                // Android refuses from the background: the code stays shown in the app.
                Log.w("lazarus", "link: app not kept active");
            }
        });
    }

    public void webOpen(String url) {
        web.open(url);
    }

    public boolean webClosed() {
        return web.closed();
    }

    public String webAddress() {
        return web.address();
    }

    public String webCookies(String url) {
        return web.cookies(url);
    }

    public String webEvaluate(String js) {
        return web.evaluate(js);
    }

    public void webClose() {
        web.close();
    }

    /** `null` if the Keystore refuses. */
    public String seal(String plain) {
        try {
            return Vault.seal(plain);
        } catch (java.security.GeneralSecurityException | IOException | RuntimeException e) {
            Log.w("lazarus", "vault: encryption refused, " + e.getClass().getSimpleName());
            return null;
        }
    }

    public String unseal(String sealed) {
        try {
            return Vault.open(sealed);
        } catch (java.security.GeneralSecurityException | IOException | RuntimeException e) {
            Log.w("lazarus", "vault: reading refused, " + e.getClass().getSimpleName());
            return null;
        }
    }

    /**
     * True if the microphone is already allowed; otherwise asks for it, and the answer comes through `mic`.
     */
    public boolean askMic() {
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) return true;
        runOnUiThread(() -> requestPermissions(new String[] {Manifest.permission.RECORD_AUDIO}, MIC));
        return false;
    }

    @Override
    public void onRequestPermissionsResult(int prompt, String[] names, int[] answers) {
        super.onRequestPermissionsResult(prompt, names, answers);
        // Read again rather than deduced: an interrupted request comes back without an answer.
        if (prompt != MIC) return;
        mic(checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED);
        // At the first call, the service was waiting for this agreement to start.
        if (call) keepMic(true);
    }

    /** A call starts or ends. */
    public void keepMic(boolean yes) {
        runOnUiThread(() -> {
            call = yes;
            Intent i = new Intent(this, Line.class);
            try {
                if (!yes) stopService(i);
                else if (checkSelfPermission(Manifest.permission.RECORD_AUDIO) == PackageManager.PERMISSION_GRANTED) startForegroundService(i);
            } catch (RuntimeException e) {
                Log.w("lazarus", "call: app not kept active");
            }
        });
    }

    /** 0: images; 1: images and videos; 2: any file. */
    public void pick(int what_part) {
        boolean videos = what_part == 1;
        runOnUiThread(() -> {
            Intent i;
            if (what_part == 2) {
                i = new Intent(Intent.ACTION_GET_CONTENT).addCategory(Intent.CATEGORY_OPENABLE).setType("*/*");
            } else if (Build.VERSION.SDK_INT >= 33) {
                // System picker: no permission to ask for, the app only receives the chosen file.
                i = new Intent(MediaStore.ACTION_PICK_IMAGES);
                if (!videos) i.setType("image/*");
            } else {
                i = new Intent(Intent.ACTION_GET_CONTENT).addCategory(Intent.CATEGORY_OPENABLE).setType(videos ? "*/*" : "image/*");
                if (videos) i.putExtra(Intent.EXTRA_MIME_TYPES, new String[] {"image/*", "video/*"});
            }
            try {
                startActivityForResult(i, CHOICE);
            } catch (RuntimeException e) {
                picked(null, what_part == 2 ? "No file manager on this device." : "No gallery on this device.");
            }
        });
    }

    @Override
    protected void onActivityResult(int prompt, int outcome, Intent data) {
        super.onActivityResult(prompt, outcome, data);
        if (prompt != CHOICE) return;
        Uri u = outcome == Activity.RESULT_OK && data != null ? data.getData() : null;
        if (u == null) {
            picked(null, null);
            return;
        }
        new Thread(() -> take(u, Fenetre::picked)).start();
    }

    /** `end`: gives the access to the file back to the keyboard. */
    void receive(Uri u, Runnable end) {
        new Thread(() -> {
            take(u, Fenetre::got);
            end.run();
        }).start();
    }

    private void take(Uri u, Answer r) {
        File f = null;
        try {
            f = File.createTempFile("choix", null, getCacheDir());
            copy_it(u, f);
            r.tell(f.getPath(), null);
        } catch (IOException | RuntimeException e) {
            if (f != null) f.delete();
            r.tell(null, e instanceof TooBig ? "The file is too big: 100 MB at most." : "The file can't be read.");
        }
    }

    private static final class TooBig extends IOException {}

    private void copy_it(Uri u, File f) throws IOException {
        String type = getContentResolver().getType(u);
        // Format of the photos of many phones, which neither the app nor the networks can read.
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
                if (total > MAX) throw new TooBig();
                s.write(t, 0, n);
            }
        }
    }
}
