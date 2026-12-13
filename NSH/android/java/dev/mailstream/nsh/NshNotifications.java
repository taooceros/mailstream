package dev.mailstream.nsh;

import android.Manifest;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.os.Build;

/**
 * Native Android notification bridge for Mailstream NSH (foreground live notifications +
 * background FCM wakes, MS-508).
 *
 * Uses pure Android Framework APIs (minSdk 26 / targetSdk 35) with IMPORTANCE_HIGH Heads-up
 * channels for OTP codes, mail, and Google Chat, tap-to-open PendingIntent routed into NSH's
 * AppActivity, and background BroadcastReceiver actions ("复制验证码", "Mark Read", "Archive").
 */
public final class NshNotifications {
    public static final String CHANNEL_OTP = "otp";
    public static final String CHANNEL_MAIL = "mail";
    public static final String CHANNEL_CHAT = "chat";
    public static final String CHANNEL_DEFAULT = "default";

    /** NSH's own notification extra consumed by {@code com.longbridge.nsh.Notifications#handleIntent}. */
    static final String NSH_NOTIFICATION_EXTRA = "com.longbridge.nsh.NOTIFICATION";

    public static final String EXTRA_NOTIFICATION_TAG = "dev.mailstream.nsh.EXTRA_NOTIFICATION_TAG";
    public static final String EXTRA_NOTIFY_KEY = "dev.mailstream.nsh.EXTRA_NOTIFY_KEY";
    public static final String EXTRA_NOTIFICATION_ID = "dev.mailstream.nsh.EXTRA_NOTIFICATION_ID";
    public static final String EXTRA_NOTIFICATION_ACTION = "dev.mailstream.nsh.EXTRA_NOTIFICATION_ACTION";
    public static final String EXTRA_OTP_CODE = "dev.mailstream.nsh.EXTRA_OTP_CODE";

    public static final String ACTION_COPY_OTP = "copy_otp";
    public static final String ACTION_MARK_READ = "mark_read";
    public static final String ACTION_ARCHIVE = "archive";

    public static final String LABEL_COPY_OTP = "复制验证码";
    public static final String LABEL_MARK_READ = "Mark Read";
    public static final String LABEL_ARCHIVE = "Archive";

    private static final String GROUP_OTP = "dev.mailstream.nsh.GROUP_OTP";
    private static final String GROUP_MAIL = "dev.mailstream.nsh.GROUP_MAIL";
    private static final String GROUP_CHAT = "dev.mailstream.nsh.GROUP_CHAT";

    private NshNotifications() {}

    public static void ensureChannels(final Context context) {
        if (context == null || Build.VERSION.SDK_INT < Build.VERSION_CODES.O) {
            return;
        }
        NotificationManager nm =
            (NotificationManager) context.getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm == null) {
            return;
        }

        NotificationChannel otp = new NotificationChannel(
            CHANNEL_OTP,
            "Verification codes",
            NotificationManager.IMPORTANCE_HIGH
        );
        otp.setDescription("Instant one-time verification code alerts");
        otp.setShowBadge(true);
        nm.createNotificationChannel(otp);

        NotificationChannel mail = new NotificationChannel(
            CHANNEL_MAIL,
            "Mail",
            NotificationManager.IMPORTANCE_HIGH
        );
        mail.setDescription("New incoming email notifications");
        mail.setShowBadge(true);
        nm.createNotificationChannel(mail);

        NotificationChannel chat = new NotificationChannel(
            CHANNEL_CHAT,
            "Google Chat",
            NotificationManager.IMPORTANCE_HIGH
        );
        chat.setDescription("New Google Chat messages");
        chat.setShowBadge(true);
        nm.createNotificationChannel(chat);

        NotificationChannel def = new NotificationChannel(
            CHANNEL_DEFAULT,
            "General",
            NotificationManager.IMPORTANCE_DEFAULT
        );
        def.setDescription("General Mailstream notifications");
        nm.createNotificationChannel(def);
    }

    private static boolean hasPostPermission(final Context context) {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
            return true;
        }
        return context.checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
            == PackageManager.PERMISSION_GRANTED;
    }

    public static int notificationIdForKey(final String key) {
        int h = key != null ? key.hashCode() : 1;
        return h == 0 ? 1 : h;
    }

    /**
     * Posts a local Android notification from either a live foreground NSH session (via JNI) or a
     * background {@link MailstreamMessagingService} FCM wake.
     */
    public static boolean showNotification(
        final Context context,
        final String tag,
        final String dedupId,
        final String channelId,
        final String title,
        final String body,
        final String otpCode
    ) {
        if (context == null || !hasPostPermission(context)) {
            return false;
        }
        final Context appCtx = context.getApplicationContext();
        ensureChannels(appCtx);
        NotificationManager nm =
            (NotificationManager) appCtx.getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm == null) {
            return false;
        }

        final String safeTag = (tag != null && !tag.isEmpty()) ? tag : "default";
        final String trimmedOtp = otpCode != null ? otpCode.trim() : "";
        final boolean hasOtp = !trimmedOtp.isEmpty();
        final String safeChannel = hasOtp ? CHANNEL_OTP : resolveChannel(channelId, safeTag);
        final boolean isMail = hasOtp || CHANNEL_MAIL.equals(safeChannel) || safeTag.startsWith("mail:");

        // Use per-message dedupId for OTP banners so a resent code in the same thread always pops
        // a fresh Heads-up notification; keep tag-based grouping for regular mail/chat.
        final String notifyKey = (hasOtp && dedupId != null && !dedupId.isEmpty()) ? dedupId : safeTag;
        final int notifId = notificationIdForKey(notifyKey);

        Intent openIntent = appCtx.getPackageManager().getLaunchIntentForPackage(appCtx.getPackageName());
        if (openIntent == null) {
            openIntent = new Intent();
            openIntent.setClassName(appCtx.getPackageName(), "com.longbridge.nsh.AppActivity");
        }
        openIntent.setAction("dev.mailstream.nsh.OPEN_NOTIFICATION." + notifId);
        openIntent.addFlags(
            Intent.FLAG_ACTIVITY_NEW_TASK
                | Intent.FLAG_ACTIVITY_SINGLE_TOP
                | Intent.FLAG_ACTIVITY_CLEAR_TOP
        );
        openIntent.putExtra(NSH_NOTIFICATION_EXTRA, safeTag);
        openIntent.putExtra(EXTRA_NOTIFICATION_TAG, safeTag);
        PendingIntent contentIntent = PendingIntent.getActivity(
            appCtx,
            notifId,
            openIntent,
            PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE
        );

        Notification.Builder builder = Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
            ? new Notification.Builder(appCtx, safeChannel)
            : new Notification.Builder(appCtx);

        builder
            .setSmallIcon(R.drawable.ic_stat_mailstream)
            .setContentTitle(title != null ? title : "Mailstream")
            .setContentText(body != null ? body : "")
            .setStyle(new Notification.BigTextStyle().bigText(body != null ? body : ""))
            .setAutoCancel(true)
            .setShowWhen(true)
            .setContentIntent(contentIntent)
            .setCategory(
                CHANNEL_CHAT.equals(safeChannel)
                    ? Notification.CATEGORY_MESSAGE
                    : Notification.CATEGORY_EMAIL
            )
            .setGroup(
                hasOtp
                    ? GROUP_OTP
                    : (CHANNEL_CHAT.equals(safeChannel) ? GROUP_CHAT : GROUP_MAIL)
            );

        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.O) {
            builder.setPriority(Notification.PRIORITY_HIGH);
        }

        int actionIdx = 0;
        if (hasOtp) {
            addAction(
                appCtx,
                builder,
                safeTag,
                notifyKey,
                notifId,
                actionIdx++,
                ACTION_COPY_OTP,
                LABEL_COPY_OTP,
                trimmedOtp
            );
        }
        if (isMail) {
            addAction(
                appCtx,
                builder,
                safeTag,
                notifyKey,
                notifId,
                actionIdx++,
                ACTION_MARK_READ,
                LABEL_MARK_READ,
                null
            );
            addAction(
                appCtx,
                builder,
                safeTag,
                notifyKey,
                notifId,
                actionIdx,
                ACTION_ARCHIVE,
                LABEL_ARCHIVE,
                null
            );
        }

        nm.notify(notifyKey, notifId, builder.build());
        return true;
    }

    private static void addAction(
        final Context appCtx,
        final Notification.Builder builder,
        final String tag,
        final String notifyKey,
        final int notifId,
        final int actionIndex,
        final String actionId,
        final String label,
        final String otpCode
    ) {
        Intent actionIntent = new Intent(appCtx, NshNotificationActionReceiver.class);
        actionIntent.setAction("dev.mailstream.nsh.NOTIFICATION_ACTION." + actionId + "." + notifId);
        actionIntent.putExtra(EXTRA_NOTIFICATION_TAG, tag);
        actionIntent.putExtra(EXTRA_NOTIFY_KEY, notifyKey);
        actionIntent.putExtra(EXTRA_NOTIFICATION_ID, notifId);
        actionIntent.putExtra(EXTRA_NOTIFICATION_ACTION, actionId);
        if (otpCode != null && !otpCode.isEmpty()) {
            actionIntent.putExtra(EXTRA_OTP_CODE, otpCode);
        }
        PendingIntent pi = PendingIntent.getBroadcast(
            appCtx,
            notifId * 31 + actionIndex,
            actionIntent,
            PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE
        );
        Notification.Action action = new Notification.Action.Builder(null, label, pi).build();
        builder.addAction(action);
    }

    public static void dismissFromContext(final Context context, final String notifyKey, final int notifId) {
        if (context == null || notifyKey == null || notifyKey.isEmpty()) {
            return;
        }
        NotificationManager nm =
            (NotificationManager) context.getSystemService(Context.NOTIFICATION_SERVICE);
        if (nm != null) {
            nm.cancel(notifyKey, notifId != 0 ? notifId : notificationIdForKey(notifyKey));
        }
    }

    private static String resolveChannel(final String channelId, final String tag) {
        if (CHANNEL_OTP.equals(channelId)
            || CHANNEL_MAIL.equals(channelId)
            || CHANNEL_CHAT.equals(channelId)
            || CHANNEL_DEFAULT.equals(channelId)) {
            return channelId;
        }
        if (tag.startsWith("chat:")) {
            return CHANNEL_CHAT;
        }
        if (tag.startsWith("mail:")) {
            return CHANNEL_MAIL;
        }
        return CHANNEL_DEFAULT;
    }
}
