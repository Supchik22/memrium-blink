package ua.memrium.blink;

import android.Manifest;
import android.app.Activity;
import android.content.ContentResolver;
import android.content.ContentValues;
import android.content.Intent;
import android.content.SharedPreferences;
import android.content.pm.PackageManager;
import android.database.Cursor;
import android.graphics.Bitmap;
import android.graphics.Canvas;
import android.graphics.ImageFormat;
import android.graphics.Outline;
import android.graphics.Paint;
import android.graphics.Rect;
import android.graphics.drawable.GradientDrawable;
import android.hardware.camera2.CameraAccessException;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CameraMetadata;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.params.MeteringRectangle;
import android.hardware.camera2.params.OutputConfiguration;
import android.hardware.camera2.params.SessionConfiguration;
import android.hardware.camera2.params.StreamConfigurationMap;
import android.media.AudioManager;
import android.media.ExifInterface;
import android.media.Image;
import android.media.ImageReader;
import android.media.MediaActionSound;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Environment;
import android.os.Handler;
import android.os.HandlerThread;
import android.os.Looper;
import android.provider.MediaStore;
import android.util.Log;
import android.util.Range;
import android.util.Rational;
import android.util.Size;
import android.view.Gravity;
import android.view.HapticFeedbackConstants;
import android.view.MotionEvent;
import android.view.OrientationEventListener;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.View;
import android.view.ViewConfiguration;
import android.view.ViewOutlineProvider;
import android.view.Window;
import android.view.WindowInsets;
import android.view.animation.DecelerateInterpolator;
import android.view.animation.OvershootInterpolator;
import android.widget.FrameLayout;
import android.widget.ImageView;
import android.widget.TextView;
import java.io.File;
import java.io.FileOutputStream;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.nio.file.Files;
import java.text.SimpleDateFormat;
import java.util.Arrays;
import java.util.Date;
import java.util.List;
import java.util.Locale;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.Executor;

/**
 * Memrium Blink on the phone, first step: a quick, quiet camera. The camera draws the viewfinder straight into a
 * SurfaceView (no copy through the app, no frame of delay); the controls are a few Views over it, still until touched.
 * A shot is one frame, encoded by the phone's own hardware as HEIC (JPEG where it cannot), with the colours the
 * viewfinder showed. Back and front camera, a mirror switch for selfies, brightness, focus by touch.
 */
public class BlinkActivity extends Activity {
    private static final String TAG = "Blink";
    private static final int ASK = 1;

    /** One shot on its way from the shutter to the gallery. */
    private static final class Shot {
        long time;
        boolean front, mirror;
        int format;
    }

    private CameraManager cams;
    private HandlerThread thread;
    private Handler bg;
    private Executor onBg;
    private final Handler ui = new Handler(Looper.getMainLooper());
    private SharedPreferences prefs;
    private float density;

    private FrameLayout root, viewBox;
    private SurfaceView view;
    private View flash, focusRing;
    private ImageView thumb, switchButton, mirrorButton, sunButton;
    private Shutter shutter;
    private Slider slider;
    private TextView note;

    // what the camera thread works with
    private CameraDevice device;
    private CameraCaptureSession session;
    private ImageReader still;
    private CaptureRequest.Builder preview;
    private String backId, frontId;
    private volatile boolean front;
    private CameraCharacteristics chars;
    private Size previewSize, stillSize;
    private int stillFormat;
    private boolean heicFailed;
    private int surfaceW, surfaceH;
    private boolean surfaceReady, opening;
    private MeteringRectangle[] regions;
    private final ConcurrentLinkedQueue<Shot> pending = new ConcurrentLinkedQueue<>();

    /** How the phone is held: 0 upright, 90 its left side up, 180, 270 (OrientationEventListener's terms). */
    private volatile int held;
    private float iconTurn;
    private OrientationEventListener turn;
    /** Brightness, in steps of the camera's exposure compensation. */
    private volatile int exposure;
    private Uri lastShot;
    private String lastMime;
    private MediaActionSound sound;

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        density = getResources().getDisplayMetrics().density;
        prefs = getSharedPreferences("blink", MODE_PRIVATE);
        front = prefs.getBoolean("front", false);
        cams = getSystemService(CameraManager.class);
        sound = new MediaActionSound();
        sound.load(MediaActionSound.SHUTTER_CLICK);
        Window w = getWindow();
        // the window reaches under the bars; place() keeps the controls clear of them
        w.setDecorFitsSystemWindows(false);
        build();
        findCameras();
        turn = new OrientationEventListener(this) {
            @Override
            public void onOrientationChanged(int deg) {
                if (deg == ORIENTATION_UNKNOWN) return;
                int now = ((deg + 45) / 90 * 90) % 360;
                if (now != held) {
                    held = now;
                    turnIcons();
                }
            }
        };
        showLatest();
    }

    // ---- the screen ----

    private int dp(float v) {
        return Math.round(v * density);
    }

    private void build() {
        root = new FrameLayout(this);
        root.setBackgroundColor(0xFF000000);
        int sw = getResources().getDisplayMetrics().widthPixels;

        viewBox = new FrameLayout(this);
        view = new SurfaceView(this);
        viewBox.addView(view, new FrameLayout.LayoutParams(-1, -1));
        flash = new View(this);
        flash.setBackgroundColor(0xFF000000);
        flash.setAlpha(0f);
        viewBox.addView(flash, new FrameLayout.LayoutParams(-1, -1));
        focusRing = new Ring();
        focusRing.setAlpha(0f);
        viewBox.addView(focusRing, new FrameLayout.LayoutParams(dp(72), dp(72)));
        // the picture is 4:3, as the sensor sees it, the full width of the phone
        FrameLayout.LayoutParams vl = new FrameLayout.LayoutParams(sw, sw * 4 / 3, Gravity.TOP);
        root.addView(viewBox, vl);
        viewBox.setOutlineProvider(new ViewOutlineProvider() {
            @Override
            public void getOutline(View v, Outline o) {
                o.setRoundRect(0, 0, v.getWidth(), v.getHeight(), dp(18));
            }
        });
        viewBox.setClipToOutline(true);
        viewBox.setOnTouchListener(new Touch());

        mirrorButton = button("mirror", "Mirror the selfie", v -> toggleMirror());
        sunButton = button("sun", "Brightness", v -> toggleSlider());
        root.addView(sunButton, new FrameLayout.LayoutParams(dp(48), dp(48), Gravity.TOP | Gravity.END));
        root.addView(mirrorButton, new FrameLayout.LayoutParams(dp(48), dp(48), Gravity.TOP | Gravity.START));

        slider = new Slider();
        slider.setAlpha(0f);
        slider.setVisibility(View.GONE);
        root.addView(slider, new FrameLayout.LayoutParams(-1, dp(56), Gravity.TOP));

        note = new TextView(this);
        note.setTextColor(0xFFFFFFFF);
        note.setTextSize(14);
        note.setGravity(Gravity.CENTER);
        note.setPadding(dp(16), dp(8), dp(16), dp(8));
        note.setBackground(plate(0x99000000, 18));
        note.setVisibility(View.GONE);
        root.addView(note, new FrameLayout.LayoutParams(-2, -2, Gravity.TOP | Gravity.CENTER_HORIZONTAL));

        thumb = new ImageView(this);
        thumb.setScaleType(ImageView.ScaleType.CENTER_CROP);
        thumb.setBackground(plate(0xFF1C1D21, 14));
        thumb.setOutlineProvider(new ViewOutlineProvider() {
            @Override
            public void getOutline(View v, Outline o) {
                o.setRoundRect(0, 0, v.getWidth(), v.getHeight(), dp(14));
            }
        });
        thumb.setClipToOutline(true);
        thumb.setContentDescription("The last photo");
        thumb.setOnClickListener(v -> openLast());
        root.addView(thumb, new FrameLayout.LayoutParams(dp(54), dp(54), Gravity.BOTTOM | Gravity.START));

        shutter = new Shutter();
        shutter.setContentDescription("Take a photo");
        shutter.setOnClickListener(v -> shoot());
        root.addView(shutter, new FrameLayout.LayoutParams(dp(78), dp(78), Gravity.BOTTOM | Gravity.CENTER_HORIZONTAL));

        switchButton = button("switch", "The other camera", v -> switchCamera());
        switchButton.setBackground(plate(0x33FFFFFF, 27));
        root.addView(switchButton, new FrameLayout.LayoutParams(dp(54), dp(54), Gravity.BOTTOM | Gravity.END));

        // everything keeps clear of the status bar and the gesture bar
        root.setOnApplyWindowInsetsListener((v, insets) -> {
            android.graphics.Insets bars = insets.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
            place(bars.top, bars.bottom);
            return WindowInsets.CONSUMED;
        });
        setContentView(root);

        view.getHolder().addCallback(new SurfaceHolder.Callback() {
            @Override
            public void surfaceCreated(SurfaceHolder h) {
            }

            @Override
            public void surfaceChanged(SurfaceHolder h, int format, int width, int height) {
                surfaceW = width;
                surfaceH = height;
                surfaceReady = true;
                maybeOpen();
            }

            @Override
            public void surfaceDestroyed(SurfaceHolder h) {
                surfaceReady = false;
                closeCamera();
            }
        });
    }

    /** Lays the parts out under the status bar (`top`) and above the gesture bar (`bottom`). */
    private void place(int top, int bottom) {
        int sw = root.getWidth() > 0 ? root.getWidth() : getResources().getDisplayMetrics().widthPixels;
        int sh = root.getHeight() > 0 ? root.getHeight() : getResources().getDisplayMetrics().heightPixels;
        int bar = dp(56);
        int vh = sw * 4 / 3;
        // the picture just under the top bar; the controls in the middle of what is left below it
        int vt = top + bar;
        if (vt + vh > sh - bottom - dp(110)) vt = Math.max(top, sh - bottom - dp(110) - vh);
        margins(viewBox, 0, vt, 0, 0);
        margins(mirrorButton, dp(12), top + dp(4), 0, 0);
        margins(sunButton, 0, top + dp(4), dp(12), 0);
        margins(slider, 0, vt + vh - dp(68), 0, 0);
        margins(note, 0, vt + dp(16), 0, 0);
        int below = sh - bottom - (vt + vh);
        int row = Math.max(dp(16), (below - dp(78)) / 2);
        margins(shutter, 0, 0, 0, bottom + row);
        margins(thumb, dp(32), 0, 0, bottom + row + dp(12));
        margins(switchButton, 0, 0, dp(32), bottom + row + dp(12));
    }

    private static void margins(View v, int l, int t, int r, int b) {
        FrameLayout.LayoutParams lp = (FrameLayout.LayoutParams) v.getLayoutParams();
        lp.setMargins(l, t, r, b);
        v.setLayoutParams(lp);
    }

    private GradientDrawable plate(int color, float radius) {
        GradientDrawable d = new GradientDrawable();
        d.setColor(color);
        d.setCornerRadius(dp(radius));
        return d;
    }

    private ImageView button(String glyph, String says, View.OnClickListener on) {
        ImageView b = new ImageView(this);
        b.setImageDrawable(new Glyph(glyph, 0xFFFFFFFF, dp(24)));
        b.setScaleType(ImageView.ScaleType.CENTER);
        b.setContentDescription(says);
        b.setOnClickListener(on);
        return b;
    }

    private int accent() {
        return Build.VERSION.SDK_INT >= 31 ? getColor(android.R.color.system_accent1_200) : 0xFFFFD54A;
    }

    private void say(String text) {
        note.setText(text);
        note.setVisibility(View.VISIBLE);
        note.animate().cancel();
        note.setAlpha(0f);
        note.animate().alpha(1f).setDuration(160).start();
        ui.removeCallbacks(hideNote);
        ui.postDelayed(hideNote, 2200);
    }

    private final Runnable hideNote = () -> note.animate().alpha(0f).setDuration(240).withEndAction(() -> note.setVisibility(View.GONE)).start();

    /** The icons turn to stay upright however the phone is held; the screen itself never turns. */
    private void turnIcons() {
        float want = -held;
        // the short way round
        float d = ((want - iconTurn) % 360 + 540) % 360 - 180;
        iconTurn += d;
        for (View v : new View[]{thumb, switchButton, mirrorButton, sunButton}) {
            v.animate().rotation(iconTurn).setDuration(280).setInterpolator(new DecelerateInterpolator(2f)).start();
        }
    }

    private void markMirror() {
        boolean on = prefs.getBoolean("mirror", true);
        mirrorButton.setVisibility(front ? View.VISIBLE : View.INVISIBLE);
        mirrorButton.setImageDrawable(new Glyph("mirror", on ? accent() : 0xFFFFFFFF, dp(24)));
        // the camera shows the front picture mirrored; unmirroring is ours to do
        viewBox.setScaleX(front && !on ? -1f : 1f);
    }

    // ---- the camera ----

    private void findCameras() {
        try {
            for (String id : cams.getCameraIdList()) {
                Integer facing = cams.getCameraCharacteristics(id).get(CameraCharacteristics.LENS_FACING);
                if (facing == null) continue;
                if (facing == CameraMetadata.LENS_FACING_BACK && backId == null) backId = id;
                if (facing == CameraMetadata.LENS_FACING_FRONT && frontId == null) frontId = id;
            }
        } catch (CameraAccessException e) {
            Log.w(TAG, "no cameras", e);
        }
        if (frontId == null) front = false;
        if (backId == null && frontId != null) front = true;
        switchButton.setVisibility(backId != null && frontId != null ? View.VISIBLE : View.INVISIBLE);
    }

    /** Picks the sizes of the camera chosen and readies the viewfinder for them; the camera opens once it is. */
    private void choose() {
        String id = front ? frontId : backId;
        if (id == null) return;
        try {
            chars = cams.getCameraCharacteristics(id);
        } catch (CameraAccessException e) {
            say("The camera cannot be opened");
            return;
        }
        StreamConfigurationMap map = chars.get(CameraCharacteristics.SCALER_STREAM_CONFIGURATION_MAP);
        previewSize = fourThree(map.getOutputSizes(SurfaceHolder.class), 1440 * 1080);
        boolean mirrored = front && prefs.getBoolean("mirror", true);
        Size[] heic = heicFailed || mirrored ? null : map.getOutputSizes(ImageFormat.HEIC);
        if (heic != null && heic.length > 0) {
            stillFormat = ImageFormat.HEIC;
            stillSize = fourThree(heic, Integer.MAX_VALUE);
        } else {
            // a mirrored selfie is saved as a JPEG: only its EXIF can say "mirrored" without encoding it again
            stillFormat = ImageFormat.JPEG;
            stillSize = fourThree(map.getOutputSizes(ImageFormat.JPEG), Integer.MAX_VALUE);
        }
        Log.i(TAG, "camera " + id + " preview " + previewSize + " still " + stillSize + (stillFormat == ImageFormat.HEIC ? " HEIC" : " JPEG"));
        markMirror();
        Range<Integer> ev = chars.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE);
        slider.setRange(ev, chars.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP));
        exposure = 0;
        slider.setValue(0);
        regions = null;
        view.getHolder().setFixedSize(previewSize.getWidth(), previewSize.getHeight());
        if (surfaceReady && surfaceW == previewSize.getWidth() && surfaceH == previewSize.getHeight()) maybeOpen();
    }

    /** The largest 4:3 size, no more than `most` pixels; the largest of any shape when none is 4:3. */
    private static Size fourThree(Size[] sizes, int most) {
        Size best = null, any = null;
        for (Size s : sizes) {
            long px = (long) s.getWidth() * s.getHeight();
            if (px > most) continue;
            if (any == null || px > (long) any.getWidth() * any.getHeight()) any = s;
            if (Math.abs(s.getWidth() * 3 - s.getHeight() * 4) <= 8 && (best == null || px > (long) best.getWidth() * best.getHeight())) best = s;
        }
        if (best != null) return best;
        return any != null ? any : sizes[0];
    }

    private boolean mayUseCamera() {
        return checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED;
    }

    private void maybeOpen() {
        if (bg == null || !surfaceReady || !mayUseCamera() || previewSize == null) return;
        if (surfaceW != previewSize.getWidth() || surfaceH != previewSize.getHeight()) return;
        final String id = front ? frontId : backId;
        bg.post(() -> {
            if (device != null || opening) return;
            opening = true;
            try {
                cams.openCamera(id, onBg, new CameraDevice.StateCallback() {
                    @Override
                    public void onOpened(CameraDevice d) {
                        opening = false;
                        device = d;
                        startSession();
                    }

                    @Override
                    public void onDisconnected(CameraDevice d) {
                        opening = false;
                        d.close();
                        if (device == d) device = null;
                    }

                    @Override
                    public void onError(CameraDevice d, int error) {
                        opening = false;
                        d.close();
                        if (device == d) device = null;
                        ui.post(() -> say("The camera is busy or failed (" + error + ")"));
                    }
                });
            } catch (CameraAccessException | SecurityException e) {
                opening = false;
                ui.post(() -> say("The camera cannot be opened"));
            }
        });
    }

    private void startSession() {
        CameraDevice d = device;
        if (d == null) return;
        Surface surface = view.getHolder().getSurface();
        still = ImageReader.newInstance(stillSize.getWidth(), stillSize.getHeight(), stillFormat, 3);
        still.setOnImageAvailableListener(this::arrived, bg);
        List<OutputConfiguration> outs = Arrays.asList(new OutputConfiguration(surface), new OutputConfiguration(still.getSurface()));
        SessionConfiguration config = new SessionConfiguration(SessionConfiguration.SESSION_REGULAR, outs, onBg,
                new CameraCaptureSession.StateCallback() {
                    @Override
                    public void onConfigured(CameraCaptureSession s) {
                        session = s;
                        repeat();
                        ui.post(() -> shutter.setEnabled(true));
                    }

                    @Override
                    public void onConfigureFailed(CameraCaptureSession s) {
                        if (stillFormat == ImageFormat.HEIC) {
                            // HEIC is offered but this pair of streams is not: JPEG it is
                            Log.w(TAG, "HEIC session refused; JPEG instead");
                            heicFailed = true;
                            ui.post(() -> {
                                closeCamera();
                                choose();
                                maybeOpen();
                            });
                        } else {
                            ui.post(() -> say("The camera refused the viewfinder"));
                        }
                    }
                });
        try {
            d.createCaptureSession(config);
        } catch (CameraAccessException e) {
            Log.w(TAG, "session", e);
        }
    }

    /** The viewfinder's request: everything automatic, nothing added to the colours. */
    private void repeat() {
        CameraCaptureSession s = session;
        if (s == null || device == null) return;
        try {
            preview = device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
            preview.addTarget(view.getHolder().getSurface());
            dress(preview);
            s.setRepeatingRequest(preview.build(), null, bg);
        } catch (CameraAccessException | IllegalStateException e) {
            Log.w(TAG, "repeat", e);
        }
    }

    private void dress(CaptureRequest.Builder b) {
        b.set(CaptureRequest.CONTROL_MODE, CameraMetadata.CONTROL_MODE_AUTO);
        b.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_ON);
        b.set(CaptureRequest.CONTROL_AWB_MODE, CameraMetadata.CONTROL_AWB_MODE_AUTO);
        b.set(CaptureRequest.CONTROL_AE_EXPOSURE_COMPENSATION, exposure);
        int[] af = chars.get(CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES);
        boolean focuses = af != null && contains(af, CameraMetadata.CONTROL_AF_MODE_CONTINUOUS_PICTURE);
        if (regions != null && af != null && contains(af, CameraMetadata.CONTROL_AF_MODE_AUTO)) {
            b.set(CaptureRequest.CONTROL_AF_MODE, CameraMetadata.CONTROL_AF_MODE_AUTO);
        } else if (focuses) {
            b.set(CaptureRequest.CONTROL_AF_MODE, CameraMetadata.CONTROL_AF_MODE_CONTINUOUS_PICTURE);
        }
        if (regions != null) {
            Integer af1 = chars.get(CameraCharacteristics.CONTROL_MAX_REGIONS_AF);
            Integer ae1 = chars.get(CameraCharacteristics.CONTROL_MAX_REGIONS_AE);
            if (af1 != null && af1 > 0) b.set(CaptureRequest.CONTROL_AF_REGIONS, regions);
            if (ae1 != null && ae1 > 0) b.set(CaptureRequest.CONTROL_AE_REGIONS, regions);
        }
    }

    private static boolean contains(int[] all, int one) {
        for (int a : all) if (a == one) return true;
        return false;
    }

    private void closeCamera() {
        ui.post(() -> shutter.setEnabled(false));
        Runnable close = () -> {
            if (session != null) {
                try {
                    session.close();
                } catch (IllegalStateException ignored) {
                }
                session = null;
            }
            if (device != null) {
                device.close();
                device = null;
            }
            if (still != null) {
                still.close();
                still = null;
            }
        };
        if (bg != null) bg.post(close);
        else close.run();
    }

    private void switchCamera() {
        if (backId == null || frontId == null) return;
        front = !front;
        prefs.edit().putBoolean("front", front).apply();
        // a short turn of the picture while the other camera opens
        viewBox.animate().cancel();
        viewBox.setAlpha(0.35f);
        viewBox.animate().alpha(1f).setStartDelay(220).setDuration(260).start();
        switchButton.animate().rotationBy(180).setDuration(320).setInterpolator(new DecelerateInterpolator(2f)).start();
        closeCamera();
        choose();
    }

    private void toggleMirror() {
        boolean on = !prefs.getBoolean("mirror", true);
        prefs.edit().putBoolean("mirror", on).apply();
        say(on ? "Selfies saved as the viewfinder shows them" : "Selfies saved as others see you");
        // the format may change with it (a mirrored selfie is a JPEG)
        closeCamera();
        choose();
    }

    // ---- focus and brightness ----

    /** A tap focuses and meters there; an upward swipe shows the brightness slider, a downward one hides it. */
    private final class Touch implements View.OnTouchListener {
        private float x0, y0;

        @Override
        public boolean onTouch(View v, MotionEvent e) {
            switch (e.getActionMasked()) {
                case MotionEvent.ACTION_DOWN:
                    x0 = e.getX();
                    y0 = e.getY();
                    return true;
                case MotionEvent.ACTION_UP: {
                    float dx = e.getX() - x0, dy = e.getY() - y0;
                    int slop = ViewConfiguration.get(BlinkActivity.this).getScaledTouchSlop();
                    if (Math.abs(dy) > dp(48) && Math.abs(dy) > Math.abs(dx)) {
                        showSlider(dy < 0);
                    } else if (Math.hypot(dx, dy) < slop) {
                        focusAt(e.getX(), e.getY());
                    }
                    return true;
                }
                default:
                    return true;
            }
        }
    }

    private void focusAt(float x, float y) {
        if (chars == null) return;
        // the ring where the finger was (in the box's own, possibly mirrored, coordinates)
        focusRing.setTranslationX(x - focusRing.getWidth() / 2f);
        focusRing.setTranslationY(y - focusRing.getHeight() / 2f);
        focusRing.animate().cancel();
        focusRing.setAlpha(1f);
        focusRing.setScaleX(1.5f);
        focusRing.setScaleY(1.5f);
        focusRing.animate().scaleX(1f).scaleY(1f).setDuration(260).setInterpolator(new OvershootInterpolator(2f))
                .withEndAction(() -> focusRing.animate().alpha(0f).setStartDelay(900).setDuration(300).start()).start();
        // from the screen to the sensor: undo the mirror of the front picture, then the turn of the sensor
        float u = x / viewBox.getWidth(), v = y / viewBox.getHeight();
        if (front) u = 1 - u;
        Integer so = chars.get(CameraCharacteristics.SENSOR_ORIENTATION);
        int steps = ((so == null ? 90 : so) / 90) % 4;
        for (int i = 0; i < steps; i++) {
            float nu = v, nv = 1 - u;
            u = nu;
            v = nv;
        }
        Rect area = chars.get(CameraCharacteristics.SENSOR_INFO_ACTIVE_ARRAY_SIZE);
        if (area == null) return;
        int half = Math.min(area.width(), area.height()) / 12;
        int cx = area.left + Math.round(u * area.width()), cy = area.top + Math.round(v * area.height());
        Rect r = new Rect(Math.max(area.left, cx - half), Math.max(area.top, cy - half),
                Math.min(area.right - 1, cx + half), Math.min(area.bottom - 1, cy + half));
        final MeteringRectangle[] at = {new MeteringRectangle(r, MeteringRectangle.METERING_WEIGHT_MAX - 1)};
        bg.post(() -> {
            regions = at;
            CameraCaptureSession s = session;
            if (s == null || device == null) return;
            repeat();
            try {
                CaptureRequest.Builder once = device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
                once.addTarget(view.getHolder().getSurface());
                dress(once);
                once.set(CaptureRequest.CONTROL_AF_TRIGGER, CameraMetadata.CONTROL_AF_TRIGGER_START);
                s.capture(once.build(), null, bg);
            } catch (CameraAccessException | IllegalStateException e) {
                Log.w(TAG, "focus", e);
            }
        });
        // after a while the camera looks after focus by itself again
        ui.removeCallbacks(refocus);
        ui.postDelayed(refocus, 6000);
    }

    private final Runnable refocus = () -> {
        if (bg == null) return;
        bg.post(() -> {
            if (regions == null) return;
            regions = null;
            CameraCaptureSession s = session;
            if (s == null || device == null) return;
            try {
                CaptureRequest.Builder once = device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
                once.addTarget(view.getHolder().getSurface());
                dress(once);
                once.set(CaptureRequest.CONTROL_AF_TRIGGER, CameraMetadata.CONTROL_AF_TRIGGER_CANCEL);
                s.capture(once.build(), null, bg);
            } catch (CameraAccessException | IllegalStateException e) {
                Log.w(TAG, "refocus", e);
            }
            repeat();
        });
    };

    private void toggleSlider() {
        showSlider(slider.getVisibility() != View.VISIBLE);
    }

    private void showSlider(boolean on) {
        slider.animate().cancel();
        if (on) {
            slider.setVisibility(View.VISIBLE);
            slider.setTranslationY(dp(12));
            slider.animate().alpha(1f).translationY(0).setDuration(220).setInterpolator(new DecelerateInterpolator(2f)).start();
        } else if (slider.getVisibility() == View.VISIBLE) {
            slider.animate().alpha(0f).translationY(dp(12)).setDuration(180).withEndAction(() -> slider.setVisibility(View.GONE)).start();
        }
        sunButton.setImageDrawable(new Glyph("sun", on || exposure != 0 ? accent() : 0xFFFFFFFF, dp(24)));
    }

    private void setExposure(int steps) {
        if (steps == exposure) return;
        exposure = steps;
        if (bg != null) bg.post(this::repeat);
    }

    // ---- the shot ----

    private void shoot() {
        CameraCaptureSession s = session;
        CameraDevice d = device;
        if (s == null || d == null || still == null) return;
        shutter.press();
        shutter.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP);
        AudioManager audio = getSystemService(AudioManager.class);
        boolean must = Build.VERSION.SDK_INT >= 33 && MediaActionSound.mustPlayShutterSound();
        if (must || audio.getRingerMode() == AudioManager.RINGER_MODE_NORMAL) {
            sound.play(MediaActionSound.SHUTTER_CLICK);
        }
        flash.animate().cancel();
        flash.setAlpha(0.7f);
        flash.animate().alpha(0f).setDuration(220).start();
        Shot shot = new Shot();
        shot.time = System.currentTimeMillis();
        shot.front = front;
        shot.mirror = front && prefs.getBoolean("mirror", true);
        shot.format = stillFormat;
        final int turnOfFile = fileTurn();
        bg.post(() -> {
            try {
                CaptureRequest.Builder b = d.createCaptureRequest(CameraDevice.TEMPLATE_STILL_CAPTURE);
                b.addTarget(still.getSurface());
                dress(b);
                b.set(CaptureRequest.JPEG_ORIENTATION, turnOfFile);
                b.set(CaptureRequest.JPEG_QUALITY, (byte) 92);
                pending.add(shot);
                s.capture(b.build(), null, bg);
            } catch (CameraAccessException | IllegalStateException e) {
                pending.remove(shot);
                ui.post(() -> say("The photo was not taken"));
            }
        });
    }

    /** How far the file must be turned to stand upright, from how the sensor sits and how the phone is held. */
    private int fileTurn() {
        Integer so = chars.get(CameraCharacteristics.SENSOR_ORIENTATION);
        int sensor = so == null ? 90 : so;
        int h = held;
        if (front) h = -h;
        return (sensor + h + 360) % 360;
    }

    /** A finished picture from the camera: into DCIM/Blink, then into the corner as the newest photo. */
    private void arrived(ImageReader reader) {
        Image img = reader.acquireNextImage();
        if (img == null) return;
        Shot shot = pending.poll();
        byte[] bytes;
        try {
            ByteBuffer buf = img.getPlanes()[0].getBuffer();
            bytes = new byte[buf.remaining()];
            buf.get(bytes);
        } finally {
            img.close();
        }
        if (shot == null) {
            shot = new Shot();
            shot.time = System.currentTimeMillis();
            shot.format = reader.getImageFormat();
        }
        try {
            if (shot.mirror && shot.format == ImageFormat.JPEG) bytes = mirrored(bytes);
            Uri uri = save(bytes, shot);
            Bitmap small = getContentResolver().loadThumbnail(uri, new Size(dp(54) * 2, dp(54) * 2), null);
            String mime = shot.format == ImageFormat.HEIC ? "image/heic" : "image/jpeg";
            ui.post(() -> showThumb(uri, mime, small));
        } catch (Exception e) {
            Log.w(TAG, "save", e);
            ui.post(() -> say("The photo could not be saved"));
        }
    }

    /** The same JPEG, its EXIF saying "show me mirrored" (nothing is encoded again). */
    private byte[] mirrored(byte[] jpeg) throws Exception {
        File tmp = File.createTempFile("selfie", ".jpg", getCacheDir());
        try {
            try (OutputStream o = new FileOutputStream(tmp)) {
                o.write(jpeg);
            }
            ExifInterface exif = new ExifInterface(tmp);
            int was = exif.getAttributeInt(ExifInterface.TAG_ORIENTATION, ExifInterface.ORIENTATION_NORMAL);
            int now;
            switch (was) {
                case ExifInterface.ORIENTATION_FLIP_HORIZONTAL: now = ExifInterface.ORIENTATION_NORMAL; break;
                case ExifInterface.ORIENTATION_ROTATE_180: now = ExifInterface.ORIENTATION_FLIP_VERTICAL; break;
                case ExifInterface.ORIENTATION_FLIP_VERTICAL: now = ExifInterface.ORIENTATION_ROTATE_180; break;
                case ExifInterface.ORIENTATION_TRANSPOSE: now = ExifInterface.ORIENTATION_ROTATE_270; break;
                case ExifInterface.ORIENTATION_ROTATE_270: now = ExifInterface.ORIENTATION_TRANSPOSE; break;
                case ExifInterface.ORIENTATION_TRANSVERSE: now = ExifInterface.ORIENTATION_ROTATE_90; break;
                case ExifInterface.ORIENTATION_ROTATE_90: now = ExifInterface.ORIENTATION_TRANSVERSE; break;
                default: now = ExifInterface.ORIENTATION_FLIP_HORIZONTAL; break;
            }
            exif.setAttribute(ExifInterface.TAG_ORIENTATION, Integer.toString(now));
            exif.saveAttributes();
            return Files.readAllBytes(tmp.toPath());
        } finally {
            tmp.delete();
        }
    }

    private Uri save(byte[] bytes, Shot shot) throws Exception {
        boolean heic = shot.format == ImageFormat.HEIC;
        String name = "IMG_" + new SimpleDateFormat("yyyyMMdd_HHmmss_SSS", Locale.ROOT).format(new Date(shot.time)) + (heic ? ".heic" : ".jpg");
        ContentResolver r = getContentResolver();
        ContentValues v = new ContentValues();
        v.put(MediaStore.MediaColumns.DISPLAY_NAME, name);
        v.put(MediaStore.MediaColumns.MIME_TYPE, heic ? "image/heic" : "image/jpeg");
        v.put(MediaStore.MediaColumns.RELATIVE_PATH, Environment.DIRECTORY_DCIM + "/Blink");
        v.put(MediaStore.Images.ImageColumns.DATE_TAKEN, shot.time);
        v.put(MediaStore.MediaColumns.IS_PENDING, 1);
        Uri uri = r.insert(MediaStore.Images.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY), v);
        if (uri == null) throw new IllegalStateException("no place for the photo");
        try (OutputStream o = r.openOutputStream(uri)) {
            o.write(bytes);
        }
        v.clear();
        v.put(MediaStore.MediaColumns.IS_PENDING, 0);
        r.update(uri, v, null, null);
        return uri;
    }

    private void showThumb(Uri uri, String mime, Bitmap small) {
        lastShot = uri;
        lastMime = mime;
        if (small == null) return;
        thumb.setImageBitmap(small);
        thumb.setScaleX(0.6f);
        thumb.setScaleY(0.6f);
        thumb.animate().scaleX(1f).scaleY(1f).setDuration(320).setInterpolator(new OvershootInterpolator(2.2f)).start();
    }

    /** The newest photo Blink took, for the corner, from before this start. */
    private void showLatest() {
        new Thread(() -> {
            String[] cols = {MediaStore.MediaColumns._ID, MediaStore.MediaColumns.MIME_TYPE};
            Uri all = MediaStore.Images.Media.getContentUri(MediaStore.VOLUME_EXTERNAL_PRIMARY);
            try (Cursor c = getContentResolver().query(all, cols, MediaStore.MediaColumns.RELATIVE_PATH + " LIKE ?",
                    new String[]{Environment.DIRECTORY_DCIM + "/Blink%"}, MediaStore.MediaColumns.DATE_ADDED + " DESC")) {
                if (c == null || !c.moveToFirst()) return;
                Uri uri = Uri.withAppendedPath(all, Long.toString(c.getLong(0)));
                String mime = c.getString(1);
                Bitmap small = getContentResolver().loadThumbnail(uri, new Size(dp(54) * 2, dp(54) * 2), null);
                ui.post(() -> {
                    if (lastShot == null) showThumb(uri, mime, small);
                });
            } catch (Exception e) {
                Log.w(TAG, "latest", e);
            }
        }, "latest").start();
    }

    private void openLast() {
        if (lastShot == null) return;
        Intent i = new Intent(Intent.ACTION_VIEW);
        i.setDataAndType(lastShot, lastMime == null ? "image/*" : lastMime);
        i.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION);
        try {
            startActivity(i);
        } catch (Exception e) {
            say("No program shows photos");
        }
    }

    // ---- life ----

    @Override
    protected void onResume() {
        super.onResume();
        thread = new HandlerThread("camera");
        thread.start();
        bg = new Handler(thread.getLooper());
        onBg = bg::post;
        turn.enable();
        if (!mayUseCamera()) {
            requestPermissions(new String[]{Manifest.permission.CAMERA}, ASK);
        } else {
            choose();
            maybeOpen();
        }
    }

    @Override
    protected void onPause() {
        turn.disable();
        closeCamera();
        HandlerThread t = thread;
        if (t != null) {
            t.quitSafely();
            try {
                t.join(800);
            } catch (InterruptedException ignored) {
            }
        }
        thread = null;
        bg = null;
        super.onPause();
    }

    @Override
    protected void onDestroy() {
        sound.release();
        super.onDestroy();
    }

    @Override
    public void onRequestPermissionsResult(int code, String[] what, int[] granted) {
        if (code != ASK) return;
        if (granted.length > 0 && granted[0] == PackageManager.PERMISSION_GRANTED) {
            choose();
            maybeOpen();
        } else {
            say("Blink needs the camera to take photos");
        }
    }

    // ---- the controls ----

    /** The shutter: a white disc in a white ring; it gives under the finger. */
    private final class Shutter extends View {
        private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);

        Shutter() {
            super(BlinkActivity.this);
            setEnabled(false);
        }

        void press() {
            animate().cancel();
            animate().scaleX(0.86f).scaleY(0.86f).setDuration(70)
                    .withEndAction(() -> animate().scaleX(1f).scaleY(1f).setDuration(260).setInterpolator(new OvershootInterpolator(3f)).start())
                    .start();
        }

        @Override
        public void setEnabled(boolean on) {
            super.setEnabled(on);
            setAlpha(on ? 1f : 0.5f);
        }

        @Override
        protected void onDraw(Canvas c) {
            float r = Math.min(getWidth(), getHeight()) / 2f, cx = getWidth() / 2f, cy = getHeight() / 2f;
            paint.setColor(0xFFFFFFFF);
            paint.setStyle(Paint.Style.STROKE);
            paint.setStrokeWidth(dp(4));
            c.drawCircle(cx, cy, r - dp(2), paint);
            paint.setStyle(Paint.Style.FILL);
            c.drawCircle(cx, cy, r - dp(8), paint);
        }
    }

    /** Where the camera focuses: a thin ring that settles. */
    private final class Ring extends View {
        private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);

        Ring() {
            super(BlinkActivity.this);
            paint.setStyle(Paint.Style.STROKE);
            paint.setStrokeWidth(dp(1.6f));
            paint.setColor(0xFFFFD54A);
        }

        @Override
        protected void onDraw(Canvas c) {
            c.drawCircle(getWidth() / 2f, getHeight() / 2f, getWidth() / 2f - dp(2), paint);
        }
    }

    /** Brightness: a line with a sun on it, its middle the camera's own choice; a tap on the number goes back to it. */
    private final class Slider extends View {
        private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
        private int lo = -2, hi = 2, value;
        private float step = 1;
        private final Glyph sun;

        Slider() {
            super(BlinkActivity.this);
            sun = new Glyph("sun", 0xFF000000, dp(18));
            setBackground(plate(0x66000000, 22));
        }

        void setRange(Range<Integer> r, Rational s) {
            if (r != null) {
                lo = r.getLower();
                hi = r.getUpper();
            }
            step = s == null ? 1 : s.floatValue();
            invalidate();
        }

        void setValue(int v) {
            value = v;
            invalidate();
        }

        private float left() {
            return dp(64);
        }

        private float right() {
            return getWidth() - dp(24);
        }

        @Override
        public boolean onTouchEvent(MotionEvent e) {
            if (hi <= lo) return false;
            if (e.getActionMasked() == MotionEvent.ACTION_UP && e.getX() < left() - dp(8)) {
                // the number: back to the camera's own brightness
                setValue(0);
                setExposure(0);
                showSlider(true);
                return true;
            }
            if (e.getX() < left() - dp(8)) return true;
            getParent().requestDisallowInterceptTouchEvent(true);
            float part = Math.max(0, Math.min(1, (e.getX() - left()) / (right() - left())));
            int v = Math.round(lo + part * (hi - lo));
            if (v != value) {
                setValue(v);
                setExposure(v);
                if (v == 0) performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK);
            }
            return true;
        }

        @Override
        protected void onDraw(Canvas c) {
            float cy = getHeight() / 2f, l = left(), r = right();
            paint.setColor(0xFFFFFFFF);
            paint.setTextSize(dp(14));
            paint.setTextAlign(Paint.Align.CENTER);
            float ev = value * step;
            String label = value == 0 ? "0" : String.format(Locale.ROOT, "%+.1f", ev);
            c.drawText(label, dp(36), cy + dp(5), paint);
            paint.setStrokeWidth(dp(2));
            paint.setStrokeCap(Paint.Cap.ROUND);
            paint.setAlpha(110);
            c.drawLine(l, cy, r, cy, paint);
            float mid = hi > lo ? l + (r - l) * (0 - lo) / (float) (hi - lo) : l;
            paint.setAlpha(255);
            c.drawLine(mid, cy - dp(6), mid, cy + dp(6), paint);
            float kx = hi > lo ? l + (r - l) * (value - lo) / (float) (hi - lo) : l;
            c.drawCircle(kx, cy, dp(13), paint);
            int g = dp(9);
            sun.setBounds(Math.round(kx) - g, Math.round(cy) - g, Math.round(kx) + g, Math.round(cy) + g);
            sun.draw(c);
        }
    }
}
