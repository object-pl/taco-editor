package pl.taco.editor;

import com.google.androidgamesdk.GameActivity;

/** Hosts the Rust library `libtaco_editor.so`, which exports `android_main`. */
public class MainActivity extends GameActivity {
    static {
        System.loadLibrary("taco_editor");
    }

    // The updates (crates/taco-platform-android/src/update.rs). The Rust side calls these through JNI on the activity
    // object, because a class that is looked up by name from a native thread is found in the system's class loader
    // and not in the app's; the work is in UpdateInstaller.

    /** Whether the person has allowed Taco to install packages. */
    public boolean updateCanInstall() {
        return UpdateInstaller.permitted(this);
    }

    /** Opens the system's screen for that permission. */
    public void updateOpenSettings() {
        UpdateInstaller.openSettings(this);
    }

    /** Whether the active network is a metered one. */
    public boolean updateMetered() {
        return UpdateInstaller.metered(this);
    }

    /** Hands the APK at this path to the system's installer. The answers go to UpdateReceiver.report. */
    public void updateInstall(String path) {
        UpdateInstaller.install(this, path);
    }

    // The embedded Web panel (crates/taco-platform-android/src/webview.rs).
    private final WebPanelHost webPanel = new WebPanelHost();

    public void webNavigate(String url) {
        webPanel.navigate(this, url);
    }

    public void webBack() {
        webPanel.back(this);
    }

    public void webReload() {
        webPanel.reload(this);
    }

    public void webClose() {
        webPanel.close(this);
    }

    public void webSync(int x, int y, int w, int h, boolean visible) {
        webPanel.sync(this, x, y, w, h, visible);
    }

    public void webOpenExternal(String url) {
        WebPanelHost.openExternal(this, url);
    }
}
