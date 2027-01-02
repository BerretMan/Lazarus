package fr.lazarus.app;

import android.annotation.TargetApi;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowInsetsAnimation;
import java.util.List;

/**
 * Follows the keyboard while it goes up or down, so that the interface slides with it. Kept apart: Android 11
 * and later.
 */
@TargetApi(30)
final class Dragging extends WindowInsetsAnimation.Callback {
    private final Fenetre f;

    private Dragging(Fenetre f) {
        super(DISPATCH_MODE_CONTINUE_ON_SUBTREE);
        this.f = f;
    }

    static void follow_up(Fenetre f, View root_dir) {
        root_dir.setWindowInsetsAnimationCallback(new Dragging(f));
    }

    @Override
    public WindowInsets onProgress(WindowInsets i, List<WindowInsetsAnimation> l) {
        for (WindowInsetsAnimation a : l) {
            if ((a.getTypeMask() & WindowInsets.Type.ime()) != 0) {
                f.bottomMoving = i.getInsets(WindowInsets.Type.ime() | WindowInsets.Type.systemBars()).bottom;
                Fenetre.wake();
            }
        }
        return i;
    }

    @Override
    public void onEnd(WindowInsetsAnimation a) {
        if ((a.getTypeMask() & WindowInsets.Type.ime()) != 0) {
            f.bottomMoving = -1;
            Fenetre.wake();
        }
    }
}
