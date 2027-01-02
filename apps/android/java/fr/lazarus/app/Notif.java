package fr.lazarus.app;

import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.graphics.Bitmap;
import android.graphics.BitmapFactory;

/** Shows a notification asked for by the Rust code (receiver not exported). */
public class Notif extends BroadcastReceiver {
    private static final String CHANNEL = "messages";

    @Override
    public void onReceive(Context c, Intent i) {
        String title = i.getStringExtra("titre");
        String text = i.getStringExtra("texte");
        if (title == null || text == null) return;
        // On screen, the call bar is enough, and the notification would cover “Answer”.
        if (Fenetre.in_front && i.getBooleanExtra("sonne", false)) return;
        NotificationManager nm = c.getSystemService(NotificationManager.class);
        nm.createNotificationChannel(new NotificationChannel(CHANNEL, "Messages", NotificationManager.IMPORTANCE_HIGH));
        Intent open = c.getPackageManager().getLaunchIntentForPackage(c.getPackageName());
        // One notification per conversation: the next one replaces it, and tapping it leads back to the right
        // place.
        String conv = i.getStringExtra("conv");
        int number = (conv == null ? title : conv).hashCode();
        open.putExtra(Fenetre.CONV, conv);
        String path = i.getStringExtra("image");
        Bitmap face = path == null || path.isEmpty() ? null : BitmapFactory.decodeFile(path);
        PendingIntent pi = PendingIntent.getActivity(c, number, open, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
        nm.notify(number, new Notification.Builder(c, CHANNEL)
                .setSmallIcon(R.drawable.ic_notif)
                .setContentTitle(title)
                .setContentText(text)
                .setStyle(new Notification.BigTextStyle().bigText(text))
                .setLargeIcon(face)
                .setVisibility(Notification.VISIBILITY_PRIVATE)
                .setContentIntent(pi)
                .setAutoCancel(true)
                .build());
    }
}
