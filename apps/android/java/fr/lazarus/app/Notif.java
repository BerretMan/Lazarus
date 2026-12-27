package fr.lazarus.app;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;

/** Affiche une notification demandée par le code Rust (récepteur non exporté). */
public class Notif extends BroadcastReceiver {
    private static final String CANAL = "messages";

    @Override
    public void onReceive(Context c, Intent i) {
        String titre = i.getStringExtra("titre");
        String texte = i.getStringExtra("texte");
        if (titre == null || texte == null) return;
        // À l'écran, la barre d'appel suffit, et la notification recouvrirait « Répondre ».
        if (Fenetre.devant && i.getBooleanExtra("sonne", false)) return;
        NotificationManager nm = c.getSystemService(NotificationManager.class);
        nm.createNotificationChannel(new NotificationChannel(CANAL, "Messages", NotificationManager.IMPORTANCE_HIGH));
        Intent ouvrir = c.getPackageManager().getLaunchIntentForPackage(c.getPackageName());
        PendingIntent pi = PendingIntent.getActivity(c, 0, ouvrir, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        nm.notify(titre.hashCode(), new Notification.Builder(c, CANAL)
                .setSmallIcon(R.drawable.ic_notif)
                .setContentTitle(titre)
                .setContentText(texte)
                .setVisibility(Notification.VISIBILITY_PRIVATE)
                .setContentIntent(pi)
                .setAutoCancel(true)
                .build());
    }
}
