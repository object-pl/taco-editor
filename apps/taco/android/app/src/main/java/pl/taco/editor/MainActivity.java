package pl.taco.editor;

import com.google.androidgamesdk.GameActivity;

/** Hosts the Rust library `libtaco_editor.so`, which exports `android_main`. */
public class MainActivity extends GameActivity {
    static {
        System.loadLibrary("taco_editor");
    }
}
