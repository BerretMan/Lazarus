package fr.lazarus.app;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Intent;
import android.os.Build;
import android.os.IBinder;

/**
 * Garde l'appli active pendant que l'utilisateur recopie un code dans WhatsApp, ou touche un emoji dans Google Messages : mise en pause, elle perdrait la
 * connexion, et le code avec. La notification montre ce code.
 */
public class Garde extends Service {
    private static final String CANAL = "liaison";
    private static final int ID = 1;

    @Override
    public int onStartCommand(Intent i, int drapeaux, int id) {
        String code = i == null ? null : i.getStringExtra("code");
        if (code == null) {
            stopSelf();
            return START_NOT_STICKY;
        }
        // WhatsApp donne des lettres et des chiffres, Google Messages un emoji.
        boolean emoji = code.charAt(0) > 127;
        NotificationManager nm = getSystemService(NotificationManager.class);
        nm.createNotificationChannel(new NotificationChannel(CANAL, "Liaison d'un compte", NotificationManager.IMPORTANCE_LOW));
        Intent ouvrir = new Intent(this, Fenetre.class).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP);
        Notification.Builder b = new Notification.Builder(this, CANAL)
                .setSmallIcon(R.drawable.ic_notif)
                .setContentTitle(emoji ? "Touchez cet emoji : " + code
                        : "Code à taper : " + (code.length() == 8 ? code.substring(0, 4) + " " + code.substring(4) : code))
                .setContentText(emoji ? "Dans Google Messages" : "Dans WhatsApp, Appareils connectés")
                .setVisibility(Notification.VISIBILITY_PRIVATE)
                .setContentIntent(PendingIntent.getActivity(this, 1, ouvrir, PendingIntent.FLAG_IMMUTABLE))
                .setOngoing(true);
        // Sinon Android attend dix secondes avant de l'afficher.
        if (Build.VERSION.SDK_INT >= 31) b.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE);
        startForeground(ID, b.build());
        return START_NOT_STICKY;
    }

    /** Android 14 : ne pas s'arrêter ici ferait planter l'appli. */
    @Override
    public void onTimeout(int id) {
        stopSelf();
    }

    @Override
    public IBinder onBind(Intent i) {
        return null;
    }
}
