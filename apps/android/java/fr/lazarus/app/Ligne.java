package fr.lazarus.app;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.Intent;
import android.content.pm.ServiceInfo;
import android.os.Build;
import android.os.IBinder;
import android.util.Log;

/** Garde le micro et la liaison pendant un appel : sans ce service, Android les coupe dès que l'appli n'est plus à l'écran. */
public class Ligne extends Service {
    private static final String CANAL = "appel";
    private static final int ID = 2;

    @Override
    public int onStartCommand(Intent i, int drapeaux, int id) {
        NotificationManager nm = getSystemService(NotificationManager.class);
        nm.createNotificationChannel(new NotificationChannel(CANAL, "Appel en cours", NotificationManager.IMPORTANCE_LOW));
        Intent ouvrir = new Intent(this, Fenetre.class).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP);
        Notification.Builder b = new Notification.Builder(this, CANAL)
                .setSmallIcon(R.drawable.ic_notif)
                .setContentTitle("Appel en cours")
                .setContentText("Revenir à Lazarus")
                .setVisibility(Notification.VISIBILITY_PRIVATE)
                .setContentIntent(PendingIntent.getActivity(this, 2, ouvrir, PendingIntent.FLAG_IMMUTABLE))
                .setOngoing(true);
        if (Build.VERSION.SDK_INT >= 31) b.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE);
        try {
            if (Build.VERSION.SDK_INT >= 30) startForeground(ID, b.build(), ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE);
            else startForeground(ID, b.build());
        } catch (RuntimeException e) {
            // L'appli vient de quitter l'écran : l'appel continue tant qu'Android le veut bien.
            Log.w("lazarus", "appel : micro non gardé");
            stopSelf();
        }
        return START_NOT_STICKY;
    }

    @Override
    public IBinder onBind(Intent i) {
        return null;
    }
}
