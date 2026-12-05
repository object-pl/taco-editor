package pl.taco.editor;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageInstaller;
import android.os.Build;

/**
 * The answers of the system's package installer to an update that {@link UpdateInstaller} handed
 * over. The first answer is nearly always "the person has to confirm": the receiver shows the
 * system's dialog, and that dialog is where the person says yes or no.
 *
 * The native method is in the app's library (apps/taco/src/android_update.rs). Its text is
 * `InstallOutcome::from_report` of taco-platform: "confirming", "permission", "cancelled" or
 * "error:<why>".
 */
public class UpdateReceiver extends BroadcastReceiver {
    static {
        System.loadLibrary("taco_editor");
    }

    static native void report(String answer);

    @Override
    @SuppressWarnings("deprecation")
    public void onReceive(Context context, Intent intent) {
        int status = intent.getIntExtra(PackageInstaller.EXTRA_STATUS, PackageInstaller.STATUS_FAILURE);
        String message = intent.getStringExtra(PackageInstaller.EXTRA_STATUS_MESSAGE);
        switch (status) {
            case PackageInstaller.STATUS_PENDING_USER_ACTION: {
                Intent confirm = Build.VERSION.SDK_INT >= 33
                        ? intent.getParcelableExtra(Intent.EXTRA_INTENT, Intent.class)
                        : (Intent) intent.getParcelableExtra(Intent.EXTRA_INTENT);
                if (confirm == null) {
                    report("error:the system gave no confirmation to show");
                    return;
                }
                confirm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                context.startActivity(confirm);
                report("confirming");
                break;
            }
            case PackageInstaller.STATUS_SUCCESS:
                // The app is replaced; nobody is left to tell.
                break;
            case PackageInstaller.STATUS_FAILURE_ABORTED:
                report("cancelled");
                break;
            default:
                report("error:" + (message == null || message.isEmpty() ? "code " + status : message));
        }
    }
}
