package pl.taco.editor;

import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageInstaller;
import android.net.ConnectivityManager;
import android.net.Uri;
import android.provider.Settings;

import java.io.File;
import java.io.FileInputStream;
import java.io.IOException;
import java.io.InputStream;
import java.io.OutputStream;

/**
 * Installs an update of Taco through the system's package installer. The Rust side
 * (crates/taco-platform-android/src/update.rs) has downloaded the APK and checked its SHA-256
 * against the signed feed; this class only hands the file over. Android shows its own
 * confirmation for an app that is not from a store, and that confirmation is the person's
 * consent.
 *
 * The methods are called from {@link MainActivity} (the JNI calls of the Rust side look
 * methods up on the activity object, whose class loader knows the app's classes). The answers
 * go back through {@link UpdateReceiver#report}: "confirming", "permission", "cancelled" or
 * "error:<why>". A successful installation replaces the running app, so it says nothing.
 */
final class UpdateInstaller {
    static final String ACTION = "pl.taco.editor.UPDATE_STATUS";

    private UpdateInstaller() {}

    /** Whether the person has allowed Taco to install packages ("Install unknown apps"). */
    static boolean permitted(Context context) {
        return context.getPackageManager().canRequestPackageInstalls();
    }

    /** Opens the system's screen for that permission, for Taco. */
    static void openSettings(Context context) {
        Intent intent = new Intent(Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                Uri.parse("package:" + context.getPackageName()));
        intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        context.startActivity(intent);
    }

    /** Whether the active network is a metered one (a mobile connection, a hotspot). */
    static boolean metered(Context context) {
        ConnectivityManager manager =
                (ConnectivityManager) context.getSystemService(Context.CONNECTIVITY_SERVICE);
        return manager != null && manager.isActiveNetworkMetered();
    }

    /** Hands the APK at {@code path} to the installer, on a thread of its own: a copy of some tens of MB. */
    static void install(Context context, String path) {
        final Context app = context.getApplicationContext();
        new Thread(() -> {
            try {
                commit(app, new File(path));
            } catch (IOException | RuntimeException e) {
                UpdateReceiver.report("error:" + e.getMessage());
            }
        }, "taco-update-install").start();
    }

    private static void commit(Context context, File file) throws IOException {
        if (!permitted(context)) {
            UpdateReceiver.report("permission");
            return;
        }
        PackageInstaller installer = context.getPackageManager().getPackageInstaller();
        PackageInstaller.SessionParams params =
                new PackageInstaller.SessionParams(PackageInstaller.SessionParams.MODE_FULL_INSTALL);
        params.setAppPackageName(context.getPackageName());
        params.setSize(file.length());
        int id = installer.createSession(params);
        try (PackageInstaller.Session session = installer.openSession(id)) {
            try (InputStream in = new FileInputStream(file);
                 OutputStream out = session.openWrite("taco.apk", 0, file.length())) {
                byte[] buffer = new byte[64 * 1024];
                int n;
                while ((n = in.read(buffer)) > 0) {
                    out.write(buffer, 0, n);
                }
                session.fsync(out);
            }
            // The system adds the status and, for the confirmation, the intent to show, so the
            // PendingIntent is mutable; the intent names the receiver, so nothing else gets it.
            Intent status = new Intent(context, UpdateReceiver.class).setAction(ACTION);
            PendingIntent pending = PendingIntent.getBroadcast(context, id, status,
                    PendingIntent.FLAG_MUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);
            session.commit(pending.getIntentSender());
        } catch (IOException | RuntimeException e) {
            installer.abandonSession(id);
            throw e;
        }
    }
}
