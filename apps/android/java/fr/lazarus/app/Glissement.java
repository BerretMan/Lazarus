package fr.lazarus.app;

import android.annotation.TargetApi;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowInsetsAnimation;
import java.util.List;

/** Suit le clavier pendant qu'il monte ou descend, pour que l'interface glisse avec lui. À part : Android 11 et plus. */
@TargetApi(30)
final class Glissement extends WindowInsetsAnimation.Callback {
    private final Fenetre f;

    private Glissement(Fenetre f) {
        super(DISPATCH_MODE_CONTINUE_ON_SUBTREE);
        this.f = f;
    }

    static void suivre(Fenetre f, View racine) {
        racine.setWindowInsetsAnimationCallback(new Glissement(f));
    }

    @Override
    public WindowInsets onProgress(WindowInsets i, List<WindowInsetsAnimation> l) {
        for (WindowInsetsAnimation a : l) {
            if ((a.getTypeMask() & WindowInsets.Type.ime()) != 0) {
                f.basEnMouvement = i.getInsets(WindowInsets.Type.ime() | WindowInsets.Type.systemBars()).bottom;
                Fenetre.reveil();
            }
        }
        return i;
    }

    @Override
    public void onEnd(WindowInsetsAnimation a) {
        if ((a.getTypeMask() & WindowInsets.Type.ime()) != 0) {
            f.basEnMouvement = -1;
            Fenetre.reveil();
        }
    }
}
