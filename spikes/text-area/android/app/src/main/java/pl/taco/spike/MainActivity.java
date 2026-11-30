package pl.taco.spike;

import com.google.androidgamesdk.GameActivity;

/** Hosts the Rust library `libtaco_spike_text.so`, which exports `android_main`. */
public class MainActivity extends GameActivity {
    static {
        System.loadLibrary("taco_spike_text");
    }
}
