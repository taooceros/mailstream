package dev.mailstream.nsh;

import android.app.Activity;
import android.app.Application;
import android.content.Context;
import android.os.Bundle;
import android.util.Log;

import java.util.Collections;
import java.util.Set;
import java.util.concurrent.ConcurrentHashMap;
import java.util.concurrent.atomic.AtomicBoolean;

/**
 * Bridges Android Activity foreground/background lifecycle transitions directly into the Rust
 * engine's {@code Engine::set_foreground} so IMAP IDLE, Push WebSocket, and polling pause cleanly
 * when the app leaves the foreground and resume immediately on return (MS-508).
 */
public final class MailstreamLifecycle {
    private static final String TAG = "MailstreamLifecycle";
    private static final AtomicBoolean INSTALLED = new AtomicBoolean(false);
    private static final Set<Integer> STARTED_ACTIVITIES =
        Collections.newSetFromMap(new ConcurrentHashMap<>());

    private MailstreamLifecycle() {}

    private static native void nativeSetForeground(boolean foreground);

    public static void install(final Context context) {
        if (context == null || !INSTALLED.compareAndSet(false, true)) {
            return;
        }
        Context appCtx = context.getApplicationContext();
        if (!(appCtx instanceof Application)) {
            INSTALLED.set(false);
            return;
        }
        ((Application) appCtx).registerActivityLifecycleCallbacks(
            new Application.ActivityLifecycleCallbacks() {
                @Override
                public void onActivityCreated(final Activity activity, final Bundle savedInstanceState) {}

                @Override
                public void onActivityStarted(final Activity activity) {
                    boolean wasEmpty = STARTED_ACTIVITIES.isEmpty();
                    STARTED_ACTIVITIES.add(System.identityHashCode(activity));
                    if (wasEmpty) {
                        reportForeground(true);
                    }
                }

                @Override
                public void onActivityResumed(final Activity activity) {
                    if (STARTED_ACTIVITIES.add(System.identityHashCode(activity))
                        && STARTED_ACTIVITIES.size() == 1) {
                        reportForeground(true);
                    }
                }

                @Override
                public void onActivityPaused(final Activity activity) {}

                @Override
                public void onActivityStopped(final Activity activity) {
                    STARTED_ACTIVITIES.remove(System.identityHashCode(activity));
                    if (!activity.isChangingConfigurations() && STARTED_ACTIVITIES.isEmpty()) {
                        reportForeground(false);
                    }
                }

                @Override
                public void onActivitySaveInstanceState(final Activity activity, final Bundle outState) {}

                @Override
                public void onActivityDestroyed(final Activity activity) {
                    STARTED_ACTIVITIES.remove(System.identityHashCode(activity));
                }
            }
        );
    }

    private static void reportForeground(final boolean foreground) {
        try {
            nativeSetForeground(foreground);
        } catch (Throwable t) {
            Log.w(TAG, "nativeSetForeground(" + foreground + ") failed", t);
        }
    }
}
