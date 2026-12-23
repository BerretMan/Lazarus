package fr.lazarus.app;

import android.app.NativeActivity;
import android.os.Process;

/**
 * Android recrée parfois la fenêtre (thème du système, langue…). La boucle d'événements de winit n'en sort jamais :
 * l'attendre figerait l'appli sur son écran de démarrage. On termine donc le processus : elle se rouvre normalement.
 */
public class Fenetre extends NativeActivity {
    @Override
    protected void onDestroy() {
        Process.killProcess(Process.myPid());
    }
}
