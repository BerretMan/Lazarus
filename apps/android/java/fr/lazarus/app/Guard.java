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
 * Keeps the app active while the user copies a code into WhatsApp, or taps an emoji in Google Messages:
 * paused, it would lose the connection, and the code with it. The notification shows that code.
 */
public class Guard extends Service {
    private static final String CHANNEL = "liaison";
    private static final int ID = 1;

    @Override
    public int onStartCommand(Intent i, int flags, int id) {
        String code = i == null ? null : i.getStringExtra("code");
        if (code == null) {
            stopSelf();
            return START_NOT_STICKY;
        }
        // WhatsApp gives letters and digits, Google Messages an emoji.
        boolean emoji = code.charAt(0) > 127;
        NotificationManager nm = getSystemService(NotificationManager.class);
        nm.createNotificationChannel(new NotificationChannel(CHANNEL, "Linking an account", NotificationManager.IMPORTANCE_LOW));
        Intent open = new Intent(this, Fenetre.class).addFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP);
        Notification.Builder b = new Notification.Builder(this, CHANNEL)
                .setSmallIcon(R.drawable.ic_notif)
                .setContentTitle(emoji ? "Tap this emoji: " + code
                        : "Code to enter: " + (code.length() == 8 ? code.substring(0, 4) + " " + code.substring(4) : code))
                .setContentText(emoji ? "In Google Messages" : "In WhatsApp, Linked devices")
                .setVisibility(Notification.VISIBILITY_PRIVATE)
                .setContentIntent(PendingIntent.getActivity(this, 1, open, PendingIntent.FLAG_IMMUTABLE))
                .setOngoing(true);
        // Otherwise Android waits ten seconds before showing it.
        if (Build.VERSION.SDK_INT >= 31) b.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE);
        startForeground(ID, b.build());
        return START_NOT_STICKY;
    }

    /** Android 14: not stopping here would crash the app. */
    @Override
    public void onTimeout(int id) {
        stopSelf();
    }

    @Override
    public IBinder onBind(Intent i) {
        return null;
    }
}
