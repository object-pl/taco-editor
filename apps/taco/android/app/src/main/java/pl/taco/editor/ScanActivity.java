package pl.taco.editor;

import android.Manifest;
import android.app.Activity;
import android.content.Context;
import android.content.pm.PackageManager;
import android.graphics.ImageFormat;
import android.graphics.Matrix;
import android.graphics.RectF;
import android.graphics.SurfaceTexture;
import android.hardware.camera2.CameraAccessException;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.params.StreamConfigurationMap;
import android.media.Image;
import android.media.ImageReader;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.util.Log;
import android.util.Size;
import android.view.Gravity;
import android.view.Surface;
import android.view.TextureView;
import android.view.ViewGroup;
import android.view.WindowManager;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;

import java.nio.ByteBuffer;
import java.util.Arrays;

/**
 * The camera screen of "Join a group": a Camera2 preview, the camera permission asked at run time,
 * and the frames of the preview handed to Rust (`scan`), which reads the QR code. The activity
 * ends with one answer for Rust (`report`): `code:<pairing code>`, `cancelled`, `nocamera`,
 * `denied` or `error:<why>`. Only a Taco pairing code ends it; a QR code of anything else shows a
 * line and the camera keeps looking.
 *
 * Both native methods are in the app's library (apps/taco/src/android_scan.rs).
 */
public class ScanActivity extends Activity {
    static {
        System.loadLibrary("taco_editor");
    }

    /** The frame's Y plane: null without a QR code, "" for a QR code that is not a pairing code. */
    private static native String scan(byte[] luma, int width, int height, int rowStride);

    private static native void report(String answer);

    private static final String TAG = "TacoScan";
    private static final int REQUEST_CAMERA = 1;
    /** Frames are read at most this often, in milliseconds. */
    private static final long FRAME_GAP_MS = 150;
    /** Preview and frames stay within this many pixels. */
    private static final int MAX_PIXELS = 1920 * 1080;
    private static final String HINT =
            "Point the camera at the QR code that \"Pair a device\" shows on the other device.";

    private FrameLayout stage;
    private TextureView view;
    private TextView line;
    private CameraDevice camera;
    private CameraCaptureSession session;
    private ImageReader reader;
    private HandlerThread thread;
    private Handler handler;
    private Size size = new Size(1280, 720);
    private int sensorOrientation = 90;
    private String cameraId;
    private boolean opening;
    private boolean reported;
    private long lastFrame;
    private long frames;
    private byte[] buffer;

    @Override
    protected void onCreate(Bundle state) {
        super.onCreate(state);
        getWindow().addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON);

        LinearLayout root = new LinearLayout(this);
        root.setOrientation(LinearLayout.VERTICAL);
        root.setBackgroundColor(0xFF000000);
        root.setOnApplyWindowInsetsListener((v, insets) -> {
            v.setPadding(insets.getSystemWindowInsetLeft(), insets.getSystemWindowInsetTop(),
                    insets.getSystemWindowInsetRight(), insets.getSystemWindowInsetBottom());
            return insets;
        });

        stage = new FrameLayout(this);
        view = new TextureView(this);
        view.setSurfaceTextureListener(new TextureView.SurfaceTextureListener() {
            @Override
            public void onSurfaceTextureAvailable(SurfaceTexture texture, int w, int h) {
                tryOpen();
            }

            @Override
            public void onSurfaceTextureSizeChanged(SurfaceTexture texture, int w, int h) {
                fitPreview();
            }

            @Override
            public boolean onSurfaceTextureDestroyed(SurfaceTexture texture) {
                return true;
            }

            @Override
            public void onSurfaceTextureUpdated(SurfaceTexture texture) {
            }
        });
        stage.addView(view, new FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT, Gravity.CENTER));
        stage.addOnLayoutChangeListener((v, l, t, r, b, ol, ot, or, ob) -> fitPreview());
        root.addView(stage, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, 0, 1f));

        LinearLayout bar = new LinearLayout(this);
        bar.setOrientation(LinearLayout.VERTICAL);
        bar.setPadding(dp(16), dp(12), dp(16), dp(12));
        line = new TextView(this);
        line.setTextColor(0xFFFFFFFF);
        line.setTextSize(16);
        line.setText(HINT);
        bar.addView(line);
        Button cancel = new Button(this);
        cancel.setText("Cancel");
        cancel.setOnClickListener(v -> finishWith("cancelled"));
        bar.addView(cancel, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.WRAP_CONTENT,
                ViewGroup.LayoutParams.WRAP_CONTENT));
        root.addView(bar, new LinearLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT));
        setContentView(root);

        if (!getPackageManager().hasSystemFeature(PackageManager.FEATURE_CAMERA_ANY) || !pickCamera()) {
            finishWith("nocamera");
            return;
        }
        if (checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(new String[] {Manifest.permission.CAMERA}, REQUEST_CAMERA);
        }
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] permissions, int[] results) {
        if (code != REQUEST_CAMERA) {
            return;
        }
        if (results.length > 0 && results[0] == PackageManager.PERMISSION_GRANTED) {
            tryOpen();
        } else {
            finishWith("denied");
        }
    }

    @Override
    protected void onResume() {
        super.onResume();
        thread = new HandlerThread("taco-scan");
        thread.start();
        handler = new Handler(thread.getLooper());
        tryOpen();
    }

    @Override
    protected void onPause() {
        closeCamera();
        if (thread != null) {
            thread.quitSafely();
            thread = null;
            handler = null;
        }
        super.onPause();
    }

    @Override
    protected void onDestroy() {
        // The system can end the screen without a word (a back swipe, a low-memory kill of the task).
        finishWith("cancelled");
        super.onDestroy();
    }

    @Override
    public void onBackPressed() {
        finishWith("cancelled");
    }

    private int dp(int value) {
        return Math.round(value * getResources().getDisplayMetrics().density);
    }

    private void finishWith(String answer) {
        if (reported) {
            return;
        }
        reported = true;
        report(answer);
        if (!isFinishing()) {
            finish();
        }
    }

    private void say(String text) {
        runOnUiThread(() -> line.setText(text));
    }

    /** Chooses the back camera, or the first one, and the sizes of the preview and the frames. */
    private boolean pickCamera() {
        try {
            CameraManager manager = (CameraManager) getSystemService(Context.CAMERA_SERVICE);
            String chosen = null;
            for (String id : manager.getCameraIdList()) {
                CameraCharacteristics c = manager.getCameraCharacteristics(id);
                Integer facing = c.get(CameraCharacteristics.LENS_FACING);
                if (chosen == null || (facing != null && facing == CameraCharacteristics.LENS_FACING_BACK)) {
                    chosen = id;
                }
            }
            if (chosen == null) {
                return false;
            }
            cameraId = chosen;
            CameraCharacteristics c = manager.getCameraCharacteristics(chosen);
            Integer orientation = c.get(CameraCharacteristics.SENSOR_ORIENTATION);
            sensorOrientation = orientation == null ? 90 : orientation;
            StreamConfigurationMap map = c.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP);
            if (map != null) {
                size = chooseSize(map.getOutputSizes(ImageFormat.YUV_420_888),
                        map.getOutputSizes(SurfaceTexture.class));
            }
            return true;
        } catch (CameraAccessException | RuntimeException e) {
            Log.w(TAG, "camera list failed", e);
            return false;
        }
    }

    /** The largest size within MAX_PIXELS that both the frames and the preview offer. */
    private static Size chooseSize(Size[] frames, Size[] preview) {
        Size best = null;
        if (frames != null) {
            for (Size s : frames) {
                boolean both = preview == null || Arrays.asList(preview).contains(s);
                boolean fits = (long) s.getWidth() * s.getHeight() <= MAX_PIXELS;
                if (both && fits && (best == null
                        || (long) s.getWidth() * s.getHeight() > (long) best.getWidth() * best.getHeight())) {
                    best = s;
                }
            }
        }
        return best != null ? best : new Size(1280, 720);
    }

    private void tryOpen() {
        if (reported || camera != null || opening || cameraId == null || handler == null
                || !view.isAvailable()
                || checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            return;
        }
        opening = true;
        try {
            reader = ImageReader.newInstance(size.getWidth(), size.getHeight(), ImageFormat.YUV_420_888, 2);
            reader.setOnImageAvailableListener(this::onFrame, handler);
            CameraManager manager = (CameraManager) getSystemService(Context.CAMERA_SERVICE);
            manager.openCamera(cameraId, new CameraDevice.StateCallback() {
                @Override
                public void onOpened(CameraDevice device) {
                    opening = false;
                    if (reported || isDestroyed() || handler == null) {
                        device.close();
                        return;
                    }
                    camera = device;
                    startPreview();
                }

                @Override
                public void onDisconnected(CameraDevice device) {
                    opening = false;
                    device.close();
                    camera = null;
                    finishWith("error:the camera was taken by another app");
                }

                @Override
                public void onError(CameraDevice device, int error) {
                    opening = false;
                    device.close();
                    camera = null;
                    finishWith("error:the camera failed (code " + error + ")");
                }
            }, handler);
        } catch (SecurityException e) {
            opening = false;
            finishWith("denied");
        } catch (CameraAccessException | RuntimeException e) {
            opening = false;
            Log.w(TAG, "open failed", e);
            finishWith("error:" + e.getMessage());
        }
    }

    private void startPreview() {
        try {
            SurfaceTexture texture = view.getSurfaceTexture();
            if (texture == null || camera == null) {
                return;
            }
            texture.setDefaultBufferSize(size.getWidth(), size.getHeight());
            Surface preview = new Surface(texture);
            final CaptureRequest.Builder request = camera.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
            request.addTarget(preview);
            request.addTarget(reader.getSurface());
            request.set(CaptureRequest.CONTROL_AF_MODE, CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE);
            camera.createCaptureSession(Arrays.asList(preview, reader.getSurface()),
                    new CameraCaptureSession.StateCallback() {
                        @Override
                        public void onConfigured(CameraCaptureSession configured) {
                            if (camera == null) {
                                return;
                            }
                            session = configured;
                            try {
                                configured.setRepeatingRequest(request.build(), null, handler);
                                Log.i(TAG, "preview running at " + size);
                            } catch (CameraAccessException | IllegalStateException e) {
                                finishWith("error:" + e.getMessage());
                            }
                        }

                        @Override
                        public void onConfigureFailed(CameraCaptureSession failed) {
                            finishWith("error:the camera could not show a preview");
                        }
                    }, handler);
            runOnUiThread(this::fitPreview);
        } catch (CameraAccessException | RuntimeException e) {
            Log.w(TAG, "preview failed", e);
            finishWith("error:" + e.getMessage());
        }
    }

    private void closeCamera() {
        if (session != null) {
            session.close();
            session = null;
        }
        if (camera != null) {
            camera.close();
            camera = null;
        }
        if (reader != null) {
            reader.close();
            reader = null;
        }
        opening = false;
    }

    /** A frame of the preview, on the camera thread: its Y plane goes to Rust. */
    private void onFrame(ImageReader r) {
        Image image = null;
        try {
            image = r.acquireLatestImage();
            if (image == null) {
                return;
            }
            frames++;
            long now = System.currentTimeMillis();
            if (reported || now - lastFrame < FRAME_GAP_MS) {
                return;
            }
            lastFrame = now;
            Image.Plane plane = image.getPlanes()[0];
            ByteBuffer y = plane.getBuffer();
            int length = y.remaining();
            if (buffer == null || buffer.length != length) {
                buffer = new byte[length];
            }
            y.get(buffer, 0, length);
            String found = scan(buffer, image.getWidth(), image.getHeight(), plane.getRowStride());
            if (found == null) {
                return;
            }
            if (found.isEmpty()) {
                say("That QR code is not a Taco pairing code. " + HINT);
            } else {
                Log.i(TAG, "pairing code read after " + frames + " frames");
                finishWith("code:" + found);
            }
        } catch (RuntimeException e) {
            Log.w(TAG, "frame failed", e);
        } finally {
            if (image != null) {
                image.close();
            }
        }
    }

    /**
     * Sizes the preview to the shape of the camera's picture, as it shows on this display, and
     * turns it for the display's rotation. The buffer is stretched over the view, so a view of
     * another shape would squeeze it.
     */
    private void fitPreview() {
        int sw = stage.getWidth();
        int sh = stage.getHeight();
        if (sw == 0 || sh == 0) {
            return;
        }
        int rotation = getWindowManager().getDefaultDisplay().getRotation();
        int degrees = rotation * 90;
        int relative = (sensorOrientation - degrees + 360) % 360;
        boolean turned = relative == 90 || relative == 270;
        float picture = turned ? (float) size.getHeight() / size.getWidth() : (float) size.getWidth() / size.getHeight();
        int vw = sw;
        int vh = Math.round(sw / picture);
        if (vh > sh) {
            vh = sh;
            vw = Math.round(sh * picture);
        }
        FrameLayout.LayoutParams params = (FrameLayout.LayoutParams) view.getLayoutParams();
        if (params.width != vw || params.height != vh) {
            params.width = vw;
            params.height = vh;
            view.setLayoutParams(params);
        }
        Matrix m = new Matrix();
        if (rotation == Surface.ROTATION_90 || rotation == Surface.ROTATION_270) {
            RectF viewRect = new RectF(0, 0, vw, vh);
            RectF bufferRect = new RectF(0, 0, size.getHeight(), size.getWidth());
            float cx = viewRect.centerX();
            float cy = viewRect.centerY();
            bufferRect.offset(cx - bufferRect.centerX(), cy - bufferRect.centerY());
            m.setRectToRect(viewRect, bufferRect, Matrix.ScaleToFit.FILL);
            float scale = Math.max((float) vh / size.getHeight(), (float) vw / size.getWidth());
            m.postScale(scale, scale, cx, cy);
            m.postRotate(90 * (rotation - 2), cx, cy);
        } else if (rotation == Surface.ROTATION_180) {
            m.postRotate(180, vw / 2f, vh / 2f);
        }
        view.setTransform(m);
    }
}
