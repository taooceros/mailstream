package dev.mailstream.nsh;

import android.content.BroadcastReceiver;
import android.content.ClipData;
import android.content.ClipboardManager;
import android.content.Context;
import android.content.Intent;
import android.os.Build;
import android.util.Log;
import android.widget.Toast;

import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;

/**
 * Handles Mailstream NSH notification quick-action buttons without opening an Activity (MS-508):
 * - "复制验证码" (`copy_otp`): writes the verification code straight to {@link ClipboardManager}
 * - "Mark Read" / "Archive": dispatches to the native engine in the background via JNI
 */
public final class NshNotificationActionReceiver extends BroadcastReceiver {
    private static final String TAG = "MailstreamNotifAction";
    private static final ExecutorService EXECUTOR = Executors.newSingleThreadExecutor();

    private static native void nativeNotificationAction(
        String filesDir,
        String cacheDir,
        String tag,
        String actionId
    );

    @Override
    public void onReceive(final Context context, final Intent intent) {
        if (context == null || intent == null) {
            return;
        }
        final String tag = intent.getStringExtra(NshNotifications.EXTRA_NOTIFICATION_TAG);
        final String notifyKey = intent.getStringExtra(NshNotifications.EXTRA_NOTIFY_KEY);
        final int notifId = intent.getIntExtra(NshNotifications.EXTRA_NOTIFICATION_ID, 0);
        final String actionId = intent.getStringExtra(NshNotifications.EXTRA_NOTIFICATION_ACTION);
        if (actionId == null || actionId.isEmpty()) {
            return;
        }

        final String dismissKey = (notifyKey != null && !notifyKey.isEmpty()) ? notifyKey : tag;
        NshNotifications.dismissFromContext(context, dismissKey, notifId);

        if (NshNotifications.ACTION_COPY_OTP.equals(actionId)) {
            final String otpCode = intent.getStringExtra(NshNotifications.EXTRA_OTP_CODE);
            if (otpCode != null && !otpCode.trim().isEmpty()) {
                final String code = otpCode.trim();
                final Context appCtx = context.getApplicationContext();
                ClipboardManager cm =
                    (ClipboardManager) appCtx.getSystemService(Context.CLIPBOARD_SERVICE);
                if (cm != null) {
                    cm.setPrimaryClip(ClipData.newPlainText("Verification code", code));
                }
                if (Build.VERSION.SDK_INT < Build.VERSION_CODES.TIRAMISU) {
                    Toast.makeText(appCtx, "已复制验证码 " + code, Toast.LENGTH_SHORT).show();
                }
            }
            return;
        }

        if (tag == null || tag.isEmpty()) {
            return;
        }
        final Context appCtx = context.getApplicationContext();
        final PendingResult pending = goAsync();
        EXECUTOR.execute(() -> {
            try {
                System.loadLibrary("nsh");
                String filesDir = appCtx.getFilesDir().getAbsolutePath();
                String cacheDir = appCtx.getCacheDir().getAbsolutePath();
                nativeNotificationAction(filesDir, cacheDir, tag, actionId);
            } catch (Throwable t) {
                Log.w(TAG, "Failed to run notification action " + actionId + " for " + tag, t);
            } finally {
                pending.finish();
            }
        });
    }
}
