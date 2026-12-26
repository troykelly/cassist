package app.cassist.android;

import android.annotation.SuppressLint;
import android.content.Context;
import android.graphics.ImageFormat;
import android.graphics.Matrix;
import android.graphics.SurfaceTexture;
import android.hardware.camera2.CameraAccessException;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CameraMetadata;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.params.OutputConfiguration;
import android.hardware.camera2.params.SessionConfiguration;
import android.media.Image;
import android.media.ImageReader;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.Looper;
import android.os.SystemClock;
import android.util.Size;
import android.view.Surface;
import android.view.TextureView;
import java.util.List;
import java.util.Objects;
import java.util.function.Consumer;

/**
 * The camera, only from {@link #open} to {@link #close}. Its pictures go to the view and to {@link CodeReader}, stay in
 * memory, and are gone with the next one. Use it on the main thread. <b>Tried on no phone yet.</b>
 */
final class Eye {
    /** Enough for a code of 89 points a side, and little work for the phone. */
    private static final int SIDE = 720;
    /** Between two looks for a code. The picture on the screen moves on meanwhile. */
    private static final long PAUSE_MS = 120;

    private final TextureView view;
    private final Consumer<String> seen;
    private final Runnable failed;
    private final Handler main = new Handler(Looper.getMainLooper());
    private HandlerThread thread;
    private Handler lane;
    private CameraDevice device;
    private ImageReader frames;
    private Surface surface;
    private Size size;
    private int turned;
    /** Of the lane. */
    private final CodeReader reader = new CodeReader();
    private long looked;
    private boolean closed;

    /**
     * @param seen what a code says, on the main thread. The same code can come several times
     * @param failed the camera does not work now. Called once
     */
    Eye(TextureView view, Consumer<String> seen, Runnable failed) {
        this.view = view;
        this.seen = seen;
        this.failed = failed;
    }

    /** The app must have the permission. */
    void open() {
        thread = new HandlerThread("Cassist camera");
        thread.start();
        lane = new Handler(thread.getLooper());
        view.setSurfaceTextureListener(new TextureView.SurfaceTextureListener() {
            @Override public void onSurfaceTextureAvailable(SurfaceTexture texture, int width, int height) { begin(texture); }
            @Override public void onSurfaceTextureSizeChanged(SurfaceTexture texture, int width, int height) { fit(); }
            @Override public boolean onSurfaceTextureDestroyed(SurfaceTexture texture) { return true; }
            @Override public void onSurfaceTextureUpdated(SurfaceTexture texture) { }
        });
        if (view.isAvailable()) begin(view.getSurfaceTexture());
    }

    void close() {
        if (closed) return;
        closed = true;
        view.setSurfaceTextureListener(null);
        // What still comes on the main thread sees closed. It must come: a camera that is only now open must be closed.
        if (device != null) device.close();
        // On the lane, so that no picture is being read any more.
        lane.post(() -> {
            if (frames != null) frames.close();
            if (surface != null) surface.release();
            thread.quitSafely();
        });
    }

    private void fail() {
        if (closed) return;
        close();
        failed.run();
    }

    @SuppressLint("MissingPermission")
    private void begin(SurfaceTexture texture) {
        if (closed || size != null) return;
        var cameras = view.getContext().getSystemService(CameraManager.class);
        try {
            String id = choose(cameras);
            if (id == null) { fail(); return; }
            var facts = cameras.getCameraCharacteristics(id);
            var sizes = Objects.requireNonNull(facts.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP));
            size = size(sizes.getOutputSizes(SurfaceTexture.class));
            turned = Objects.requireNonNullElse(facts.get(CameraCharacteristics.SENSOR_ORIENTATION), 90);
            var small = size(sizes.getOutputSizes(ImageFormat.YUV_420_888));
            texture.setDefaultBufferSize(size.getWidth(), size.getHeight());
            surface = new Surface(texture);
            frames = ImageReader.newInstance(small.getWidth(), small.getHeight(), ImageFormat.YUV_420_888, 2);
            frames.setOnImageAvailableListener(this::look, lane);
            fit();
            var focus = facts.get(CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES);
            cameras.openCamera(id, main::post, new CameraDevice.StateCallback() {
                @Override public void onOpened(CameraDevice opened) {
                    if (closed) { opened.close(); return; }
                    device = opened;
                    start(focus);
                }
                @Override public void onDisconnected(CameraDevice lost) { lost.close(); fail(); }
                @Override public void onError(CameraDevice broken, int error) { broken.close(); fail(); }
            });
        } catch (CameraAccessException | RuntimeException refused) { fail(); }
    }

    /** One at the back, or else any. */
    private static String choose(CameraManager cameras) throws CameraAccessException {
        String any = null;
        for (String id : cameras.getCameraIdList()) {
            var facing = cameras.getCameraCharacteristics(id).get(CameraCharacteristics.LENS_FACING);
            if (facing != null && facing == CameraMetadata.LENS_FACING_BACK) return id;
            if (any == null) any = id;
        }
        return any;
    }

    /** The smallest that is large enough, or the largest. */
    private static Size size(Size[] sizes) {
        Size best = null;
        for (var one : sizes) {
            if (best == null) { best = one; continue; }
            boolean fits = side(one) >= SIDE, fitted = side(best) >= SIDE;
            if (fits != fitted ? fits : fits == area(one) < area(best)) best = one;
        }
        return Objects.requireNonNull(best);
    }

    private static int side(Size size) { return Math.min(size.getWidth(), size.getHeight()); }
    private static long area(Size size) { return (long) size.getWidth() * size.getHeight(); }

    private void start(int[] focus) {
        try {
            var request = device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
            request.addTarget(surface);
            request.addTarget(frames.getSurface());
            if (focus != null) for (int mode : focus)
                if (mode == CameraMetadata.CONTROL_AF_MODE_CONTINUOUS_PICTURE) request.set(CaptureRequest.CONTROL_AF_MODE, mode);
            device.createCaptureSession(new SessionConfiguration(SessionConfiguration.SESSION_REGULAR,
                    List.of(new OutputConfiguration(surface), new OutputConfiguration(frames.getSurface())), main::post,
                    new CameraCaptureSession.StateCallback() {
                        @Override public void onConfigured(CameraCaptureSession session) {
                            if (closed) { session.close(); return; }
                            try { session.setRepeatingRequest(request.build(), null, main); }
                            catch (CameraAccessException | RuntimeException lost) { fail(); }
                        }
                        @Override public void onConfigureFailed(CameraCaptureSession session) { fail(); }
                    }));
        } catch (CameraAccessException | RuntimeException lost) { fail(); }
    }

    private void look(ImageReader from) {
        try (Image image = from.acquireLatestImage()) {
            long now = SystemClock.elapsedRealtime();
            if (image == null || now - looked < PAUSE_MS) return;
            var light = image.getPlanes()[0];
            String text = reader.read(light.getBuffer(), light.getRowStride(), image.getWidth(), image.getHeight());
            looked = SystemClock.elapsedRealtime();
            if (text != null) main.post(() -> { if (!closed) seen.accept(text); });
        } catch (IllegalStateException ending) { return; } // The camera is being closed.
    }

    /** Android turns the picture for the usual way to hold the phone and pulls it to the size of the view. */
    private void fit() {
        if (size == null || view.getWidth() == 0 || view.getHeight() == 0) return;
        int held = 90 * Objects.requireNonNull(view.getDisplay()).getRotation();
        view.setTransform(matrix(view.getWidth(), view.getHeight(), size.getWidth(), size.getHeight(), turned, held));
    }

    /** Fills the view without pulling: what does not fit is cut off on both sides. */
    static Matrix matrix(float width, float height, float pictureWidth, float pictureHeight, int turned, int held) {
        boolean across = turned % 180 != 0, lying = held % 180 != 0;
        float w = across ? pictureHeight : pictureWidth, h = across ? pictureWidth : pictureHeight;
        float all = Math.max(width / (lying ? h : w), height / (lying ? w : h));
        var result = new Matrix();
        result.setScale(all * w / width, all * h / height, width / 2, height / 2);
        result.postRotate(-held, width / 2, height / 2);
        return result;
    }

    /** Whether this device has any camera. */
    static boolean there(Context context) { return context.getPackageManager().hasSystemFeature(android.content.pm.PackageManager.FEATURE_CAMERA_ANY); }
}
