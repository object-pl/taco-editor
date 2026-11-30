package pl.taco.gallery;

import com.google.androidgamesdk.GameActivity;

/** Hosts the Rust library `libtaco_gallery.so`, which exports `android_main`. */
public class MainActivity extends GameActivity {
    static {
        System.loadLibrary("taco_gallery");
    }
}
