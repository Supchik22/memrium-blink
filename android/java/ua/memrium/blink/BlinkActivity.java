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
import android.graphics.Typeface;
import android.graphics.YuvImage;
import android.graphics.drawable.GradientDrawable;
import android.hardware.camera2.CameraAccessException;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CameraMetadata;
import android.hardware.camera2.CaptureFailure;
import android.hardware.camera2.CaptureRequest;
import android.hardware.camera2.CaptureResult;
import android.hardware.camera2.TotalCaptureResult;
import android.hardware.camera2.params.ColorSpaceTransform;
import android.hardware.camera2.params.MeteringRectangle;
import android.hardware.camera2.params.OutputConfiguration;
import android.hardware.camera2.params.RggbChannelVector;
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
import android.os.SystemClock;
import android.provider.MediaStore;
import android.util.Log;
import android.util.Range;
import android.util.Rational;
import android.util.Size;
import android.util.SizeF;
import android.view.Gravity;
import android.view.HapticFeedbackConstants;
import android.view.KeyEvent;
import android.view.MotionEvent;
import android.view.OrientationEventListener;
import android.view.ScaleGestureDetector;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.View;
import android.view.ViewConfiguration;
import android.view.ViewOutlineProvider;
import android.view.Window;
import android.view.WindowInsets;
import android.view.WindowManager;
import android.view.animation.DecelerateInterpolator;
import android.view.animation.OvershootInterpolator;
import android.widget.FrameLayout;
import android.widget.ImageView;
import android.widget.LinearLayout;
import android.widget.TextView;
import java.io.File;
import java.io.FileOutputStream;
import java.io.OutputStream;
import java.nio.ByteBuffer;
import java.nio.file.Files;
import java.text.SimpleDateFormat;
import java.io.ByteArrayOutputStream;
import java.io.IOException;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.Date;
import java.util.List;
import java.util.Locale;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.Executor;

/**
 * Memrium Blink on the phone: a quick, quiet camera. The camera draws the viewfinder straight into a SurfaceView (no
 * copy through the app, no frame of delay); the controls are a few Views over it, still until touched. A shot is one
 * frame, encoded by the phone's own hardware as HEIC (JPEG where it cannot), with the colours the viewfinder showed.
 *
 * Over the picture: flash (the lamp at the back, the lit screen at the front), a timer, a grid, the mirror for
 * selfies, and a panel of brightness, warmth and focus. Below it: lenses and zoom (also by pinching). The volume keys
 * take a photo too.
 */
public class BlinkActivity extends Activity {
    private static final String TAG = "Blink";
    private static final int ASK = 1;
    /** The colour of whatever is switched on. */
    private static final int ON = 0xFFFFD54A;
    private static final int[] TIMERS = {0, 3, 10};

    /** One shot on its way from the shutter to the gallery. */
    private static final class Shot {
        long time;
        boolean front, mirror, screenLit, metered, lamp;
        int format, turn;
        // a burst: the core's handle, the frames asked for and what came of them (on the merge thread), the plan
        long burst;
        int w, h, expected, got, lost;
        boolean handed, manual;
        long exposure;
        int iso;
        float gain = 1;
    }

    /** A setting of the panel: brightness, warmth or focus. */
    private static final class Dial {
        final String glyph;
        int lo, hi, home;
        volatile int value;
        float step = 1;

        Dial(String glyph, int lo, int hi, int home) {
            this.glyph = glyph;
            this.lo = lo;
            this.hi = hi;
            this.home = home;
            value = home;
        }
    }

    private final Dial bright = new Dial("sun", -2, 2, 0);
    private final Dial warm = new Dial("warmth", -10, 10, 0);
    /** 0 the camera focuses itself; 1 the nearest it can, 100 far away. */
    private final Dial focus = new Dial("focus", 0, 100, 0);
    private Dial dial = bright;

    private CameraManager cams;
    private HandlerThread thread;
    private Handler bg;
    private Executor onBg;
    private final Handler ui = new Handler(Looper.getMainLooper());
    private SharedPreferences prefs;
    private float density;

    private FrameLayout root, viewBox;
    private SurfaceView view;
    private View blank, focusRing, grid, screenLight;
    private LinearLayout topBar, panel, lensRow;
    private ImageView thumb, switchButton, flashButton, timerButton, gridButton, mirrorButton, sunButton;
    private ImageView[] dialChips;
    private TextView wideChip, oneChip, twoChip, countdown, note;
    private Shutter shutter;
    private Slider slider;

    // what the camera thread works with
    private CameraDevice device;
    private CameraCaptureSession session;
    private ImageReader still;
    private String backId, wideId, frontId;
    private String wideLabel = "0.6";
    private volatile boolean front, wide;
    private CameraCharacteristics chars;
    private Size previewSize, stillSize;
    private int stillFormat;
    private boolean heicFailed;
    private int surfaceW, surfaceH;
    private boolean surfaceReady, opening;
    private volatile MeteringRectangle[] regions;
    private final ConcurrentLinkedQueue<Shot> pending = new ConcurrentLinkedQueue<>();
    private volatile boolean hasFlash, canWarm, canFocus;
    private volatile float minFocus, zoom = 1, zoomLo = 1, zoomHi = 1, startZoom = 1;
    private boolean repeatQueued;
    // the burst path: full-size frames without the camera's own noise reduction and sharpening, merged by the core
    private ImageReader yuv;
    private Size yuvSize;
    private long yuvFrame;
    private boolean yuvFailed, fullFailed, heicOk;
    private HandlerThread mergeThread, developThread;
    private Handler mh, dh;
    private final ConcurrentLinkedQueue<Shot> bursts = new ConcurrentLinkedQueue<>();
    private volatile long lastExposure = 33_000_000L;

    // what the camera last said about the scene
    private volatile Integer lastAe;
    private volatile int lastIso;
    private volatile RggbChannelVector autoGains;
    private volatile ColorSpaceTransform autoTransform;

    // a shot waiting for the camera to measure the light again (with the flash, or the lit screen)
    private int phase, phaseFrames;
    private Shot phaseShot;

    /** 0 off, 1 automatic, 2 always. */
    private int flashMode;
    private int timer;
    private boolean counting;
    private int left;

    /** How the phone is held: 0 upright, 90 its left side up, 180, 270 (OrientationEventListener's terms). */
    private volatile int held;
    private float iconTurn;
    private OrientationEventListener turn;
    private Uri lastShot;
    private String lastMime;
    private MediaActionSound sound;

    @Override
    protected void onCreate(Bundle saved) {
        super.onCreate(saved);
        density = getResources().getDisplayMetrics().density;
        prefs = getSharedPreferences("blink", MODE_PRIVATE);
        front = prefs.getBoolean("front", false);
        flashMode = prefs.getInt("flash", 0);
        timer = prefs.getInt("timer", 0);
        cams = getSystemService(CameraManager.class);
        sound = new MediaActionSound();
        sound.load(MediaActionSound.SHUTTER_CLICK);
        mergeThread = new HandlerThread("merge");
        mergeThread.start();
        mh = new Handler(mergeThread.getLooper());
        developThread = new HandlerThread("develop");
        developThread.start();
        dh = new Handler(developThread.getLooper());
        dh.post(() -> heicOk = Heic.possible());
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
        grid = new Grid();
        grid.setVisibility(prefs.getBoolean("grid", false) ? View.VISIBLE : View.GONE);
        viewBox.addView(grid, new FrameLayout.LayoutParams(-1, -1));
        blank = new View(this);
        blank.setBackgroundColor(0xFF000000);
        blank.setAlpha(0f);
        viewBox.addView(blank, new FrameLayout.LayoutParams(-1, -1));
        focusRing = new Ring();
        focusRing.setAlpha(0f);
        viewBox.addView(focusRing, new FrameLayout.LayoutParams(dp(72), dp(72)));
        // the picture is 4:3, as the sensor sees it, the full width of the phone
        root.addView(viewBox, new FrameLayout.LayoutParams(sw, sw * 4 / 3, Gravity.TOP));
        viewBox.setOutlineProvider(rounded(18));
        viewBox.setClipToOutline(true);
        viewBox.setOnTouchListener(new Touch());

        // the count of the timer, outside the box so a mirrored picture does not mirror it
        countdown = new TextView(this);
        countdown.setTextColor(0xFFFFFFFF);
        countdown.setTextSize(110);
        countdown.setTypeface(Typeface.create("sans-serif-light", Typeface.NORMAL));
        countdown.setGravity(Gravity.CENTER);
        countdown.setShadowLayer(dp(12), 0, 0, 0x66000000);
        countdown.setVisibility(View.GONE);
        root.addView(countdown, new FrameLayout.LayoutParams(sw, sw * 4 / 3, Gravity.TOP));

        // the row along the top: flash, timer, grid, mirror (front camera), the panel
        topBar = new LinearLayout(this);
        topBar.setOrientation(LinearLayout.HORIZONTAL);
        topBar.setPadding(dp(8), 0, dp(8), 0);
        flashButton = button("flash-off", "Flash", v -> cycleFlash());
        timerButton = button("timer-off", "Timer", v -> cycleTimer());
        gridButton = button("grid", "Grid", v -> toggleGrid());
        mirrorButton = button("mirror", "Mirror the selfie", v -> toggleMirror());
        sunButton = button("sun", "Brightness, warmth, focus", v -> togglePanel());
        for (View b : new View[]{flashButton, timerButton, gridButton, mirrorButton, sunButton}) {
            topBar.addView(b, new LinearLayout.LayoutParams(0, dp(48), 1f));
        }
        root.addView(topBar, new FrameLayout.LayoutParams(-1, dp(56), Gravity.TOP));

        // the panel: which setting, then its slider
        panel = new LinearLayout(this);
        panel.setOrientation(LinearLayout.VERTICAL);
        panel.setBackground(plate(0x8C000000, 22));
        panel.setPadding(0, dp(6), 0, dp(2));
        LinearLayout chips = new LinearLayout(this);
        chips.setGravity(Gravity.CENTER);
        Dial[] dials = {bright, warm, focus};
        dialChips = new ImageView[dials.length];
        for (int i = 0; i < dials.length; i++) {
            final Dial d = dials[i];
            ImageView chip = button(d.glyph, d == bright ? "Brightness" : d == warm ? "Warmth" : "Focus", v -> chooseDial(d));
            dialChips[i] = chip;
            chips.addView(chip, new LinearLayout.LayoutParams(dp(56), dp(36)));
        }
        panel.addView(chips, new LinearLayout.LayoutParams(-1, dp(36)));
        slider = new Slider();
        panel.addView(slider, new LinearLayout.LayoutParams(-1, dp(52)));
        panel.setAlpha(0f);
        panel.setVisibility(View.GONE);
        root.addView(panel, new FrameLayout.LayoutParams(-1, -2, Gravity.TOP));

        // lenses and zoom, over the bottom of the picture
        lensRow = new LinearLayout(this);
        lensRow.setGravity(Gravity.CENTER);
        lensRow.setBackground(plate(0x59000000, 22));
        lensRow.setPadding(dp(4), dp(4), dp(4), dp(4));
        wideChip = lensChip(v -> pickLens(true, 1));
        oneChip = lensChip(v -> pickLens(false, 1));
        twoChip = lensChip(v -> pickLens(false, 2));
        root.addView(lensRow, new FrameLayout.LayoutParams(-2, -2, Gravity.TOP | Gravity.CENTER_HORIZONTAL));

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
        thumb.setOutlineProvider(rounded(14));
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

        // the front camera's flash: the whole screen, white and at full brightness
        screenLight = new View(this);
        screenLight.setBackgroundColor(0xFFFFF8EE);
        screenLight.setVisibility(View.GONE);
        root.addView(screenLight, new FrameLayout.LayoutParams(-1, -1));

        // everything keeps clear of the status bar and the gesture bar
        root.setOnApplyWindowInsetsListener((v, insets) -> {
            android.graphics.Insets bars = insets.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
            place(bars.top, bars.bottom);
            return WindowInsets.CONSUMED;
        });
        setContentView(root);
        markTop();
        chooseDial(bright);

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
        margins(topBar, 0, top, 0, 0);
        margins(viewBox, 0, vt, 0, 0);
        margins(countdown, 0, vt, 0, 0);
        margins(panel, dp(12), vt + dp(12), dp(12), 0);
        margins(lensRow, 0, vt + vh - dp(60), 0, 0);
        margins(note, 0, vt + vh - dp(112), 0, 0);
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

    private ViewOutlineProvider rounded(float radius) {
        return new ViewOutlineProvider() {
            @Override
            public void getOutline(View v, Outline o) {
                o.setRoundRect(0, 0, v.getWidth(), v.getHeight(), dp(radius));
            }
        };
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

    private void paint(ImageView b, String glyph, boolean on) {
        b.setImageDrawable(new Glyph(glyph, on ? ON : 0xFFFFFFFF, dp(24)));
    }

    private TextView lensChip(View.OnClickListener on) {
        TextView t = new TextView(this);
        t.setTextColor(0xFFFFFFFF);
        t.setTextSize(12);
        t.setTypeface(Typeface.DEFAULT_BOLD);
        t.setGravity(Gravity.CENTER);
        t.setOnClickListener(on);
        LinearLayout.LayoutParams lp = new LinearLayout.LayoutParams(dp(40), dp(40));
        lp.setMargins(dp(2), 0, dp(2), 0);
        lensRow.addView(t, lp);
        return t;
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
        for (View v : new View[]{thumb, switchButton, flashButton, timerButton, gridButton, mirrorButton, sunButton,
                wideChip, oneChip, twoChip, countdown}) {
            v.animate().rotation(iconTurn).setDuration(280).setInterpolator(new DecelerateInterpolator(2f)).start();
        }
    }

    /** The top row as things are: what is on is yellow. */
    private void markTop() {
        boolean mirror = prefs.getBoolean("mirror", true);
        paint(flashButton, flashMode == 0 ? "flash-off" : flashMode == 1 ? "flash-auto" : "flash", flashMode == 2);
        paint(timerButton, timer == 0 ? "timer-off" : "timer-" + timer, timer != 0);
        paint(gridButton, "grid", grid.getVisibility() == View.VISIBLE);
        paint(mirrorButton, "mirror", mirror);
        mirrorButton.setVisibility(front ? View.VISIBLE : View.GONE);
        boolean tuned = bright.value != bright.home || warm.value != warm.home || focus.value != focus.home;
        paint(sunButton, "sun", panel.getVisibility() == View.VISIBLE || tuned);
        // the camera shows the front picture mirrored; unmirroring is ours to do
        viewBox.setScaleX(front && !mirror ? -1f : 1f);
    }

    private void markLens() {
        boolean back = !front;
        lensRow.setVisibility(back ? View.VISIBLE : View.GONE);
        wideChip.setVisibility(wideId != null ? View.VISIBLE : View.GONE);
        boolean twoOn = !wide && zoom >= 1.95f;
        lens(wideChip, wide, wide ? zoomText(zoom * Float.parseFloat(wideLabel)) : wideLabel);
        lens(oneChip, !wide && !twoOn, !wide && !twoOn ? zoomText(zoom) : "1");
        lens(twoChip, twoOn, twoOn ? zoomText(zoom) : "2");
    }

    private void lens(TextView t, boolean on, String text) {
        t.setText(text);
        t.setTextColor(on ? ON : 0xFFFFFFFF);
        t.setBackground(on ? plate(0x80000000, 20) : null);
        t.setScaleX(on ? 1f : 0.85f);
        t.setScaleY(on ? 1f : 0.85f);
    }

    private static String zoomText(float z) {
        float r = Math.round(z * 10) / 10f;
        return (r == Math.round(r) ? Integer.toString(Math.round(r)) : String.format(Locale.ROOT, "%.1f", r)) + "×";
    }

    // ---- the camera ----

    private void findCameras() {
        float mainView = 0, wideView = 0;
        try {
            String[] ids = cams.getCameraIdList();
            Log.i(TAG, "cameras the system shows: " + Arrays.toString(ids));
            for (String id : ids) {
                CameraCharacteristics c = cams.getCameraCharacteristics(id);
                Integer facing = c.get(CameraCharacteristics.LENS_FACING);
                if (facing == null) continue;
                if (facing == CameraMetadata.LENS_FACING_FRONT && frontId == null) frontId = id;
                if (facing != CameraMetadata.LENS_FACING_BACK) continue;
                if (backId == null) {
                    backId = id;
                    mainView = view(c);
                } else {
                    // a back camera that sees much more than the main one is the wide one (a macro or a depth camera does not)
                    float v = view(c);
                    int[] caps = c.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES);
                    boolean usable = caps != null && contains(caps, CameraMetadata.REQUEST_AVAILABLE_CAPABILITIES_BACKWARD_COMPATIBLE);
                    if (usable && mainView > 0 && v > mainView * 1.3f && v > wideView) {
                        wideId = id;
                        wideView = v;
                    }
                }
            }
        } catch (CameraAccessException e) {
            Log.w(TAG, "no cameras", e);
        }
        if (wideId != null) wideLabel = String.format(Locale.ROOT, "%.1f", mainView / wideView);
        if (frontId == null) front = false;
        if (backId == null && frontId != null) front = true;
        switchButton.setVisibility(backId != null && frontId != null ? View.VISIBLE : View.INVISIBLE);
    }

    /** How wide a camera sees: the sensor's width over the focal length. */
    private static float view(CameraCharacteristics c) {
        SizeF s = c.get(CameraCharacteristics.SENSOR_INFO_PHYSICAL_SIZE);
        float[] f = c.get(CameraCharacteristics.LENS_INFO_AVAILABLE_FOCAL_LENGTHS);
        if (s == null || f == null || f.length == 0 || f[0] <= 0) return 0;
        return s.getWidth() / f[0];
    }

    private String cameraId() {
        return front ? frontId : wide && wideId != null ? wideId : backId;
    }

    /** Picks the sizes of the camera chosen and readies the viewfinder for them; the camera opens once it is. */
    private void choose() {
        String id = cameraId();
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
        yuvSize = null;
        if (Merge.READY && !yuvFailed) {
            // the sensor's whole picture is among the "high resolution" sizes (slower than 20 frames a second)
            Size[] normal = map.getOutputSizes(ImageFormat.YUV_420_888);
            Size[] high = fullFailed ? null : map.getHighResolutionOutputSizes(ImageFormat.YUV_420_888);
            List<Size> both = new ArrayList<>();
            if (normal != null) both.addAll(Arrays.asList(normal));
            if (high != null) both.addAll(Arrays.asList(high));
            Size[] all = both.toArray(new Size[0]);
            if (all.length > 0) {
                Size y = fourThree(all, Integer.MAX_VALUE);
                if (y.getWidth() % 4 == 0 && y.getHeight() % 4 == 0) {
                    yuvSize = y;
                    yuvFrame = map.getOutputMinFrameDuration(ImageFormat.YUV_420_888, y);
                }
            }
        }
        Log.i(TAG, "camera " + id + " preview " + previewSize + (yuvSize != null ? " burst " + yuvSize + " (" + yuvFrame / 1000000 + " ms a frame)" : " still " + stillSize + (stillFormat == ImageFormat.HEIC ? " HEIC" : " JPEG")));

        Boolean flash = chars.get(CameraCharacteristics.FLASH_INFO_AVAILABLE);
        hasFlash = flash != null && flash;
        int[] caps = chars.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES);
        canWarm = caps != null && contains(caps, CameraMetadata.REQUEST_AVAILABLE_CAPABILITIES_MANUAL_POST_PROCESSING);
        Float near = chars.get(CameraCharacteristics.LENS_INFO_MINIMUM_FOCUS_DISTANCE);
        minFocus = near == null ? 0 : near;
        canFocus = caps != null && contains(caps, CameraMetadata.REQUEST_AVAILABLE_CAPABILITIES_MANUAL_SENSOR) && minFocus > 0;
        Range<Float> zr = chars.get(CameraCharacteristics.CONTROL_ZOOM_RATIO_RANGE);
        zoomLo = zr == null ? 1 : zr.getLower();
        zoomHi = zr == null ? 1 : Math.min(zr.getUpper(), 10f);
        zoom = Math.max(zoomLo, Math.min(zoomHi, startZoom));
        startZoom = 1;
        autoGains = null;
        autoTransform = null;
        lastAe = null;

        Range<Integer> ev = chars.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_RANGE);
        Rational step = chars.get(CameraCharacteristics.CONTROL_AE_COMPENSATION_STEP);
        if (ev != null) {
            bright.lo = ev.getLower();
            bright.hi = ev.getUpper();
        }
        bright.step = step == null ? 1 : step.floatValue();
        bright.value = 0;
        focus.value = 0;
        if (dial == focus && !canFocus || dial == warm && !canWarm) dial = bright;
        dialChips[1].setVisibility(canWarm ? View.VISIBLE : View.GONE);
        dialChips[2].setVisibility(canFocus ? View.VISIBLE : View.GONE);
        chooseDial(dial);
        markTop();
        markLens();
        regions = null;
        view.getHolder().setFixedSize(previewSize.getWidth(), previewSize.getHeight());
        if (surfaceReady && surfaceW == previewSize.getWidth() && surfaceH == previewSize.getHeight()) maybeOpen();
    }

    /** The largest 4:3 size (within 2 %: 4080 by 3072 is one), no more than `most` pixels; the largest of any shape when none is 4:3. */
    private static Size fourThree(Size[] sizes, int most) {
        Size best = null, any = null;
        for (Size s : sizes) {
            long px = (long) s.getWidth() * s.getHeight();
            if (px > most) continue;
            if (any == null || px > (long) any.getWidth() * any.getHeight()) any = s;
            if (Math.abs(s.getWidth() * 3 - s.getHeight() * 4) <= s.getWidth() * 3 / 50 && (best == null || px > (long) best.getWidth() * best.getHeight())) best = s;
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
        final String id = cameraId();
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
        List<OutputConfiguration> outs;
        final boolean merging = yuvSize != null;
        if (merging) {
            yuv = ImageReader.newInstance(yuvSize.getWidth(), yuvSize.getHeight(), ImageFormat.YUV_420_888, 3);
            yuv.setOnImageAvailableListener(this::onFrame, mh);
            outs = Arrays.asList(new OutputConfiguration(surface), new OutputConfiguration(yuv.getSurface()));
        } else {
            still = ImageReader.newInstance(stillSize.getWidth(), stillSize.getHeight(), stillFormat, 3);
            still.setOnImageAvailableListener(this::arrived, bg);
            outs = Arrays.asList(new OutputConfiguration(surface), new OutputConfiguration(still.getSurface()));
        }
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
                        if (merging) {
                            // the camera will not give such frames beside the viewfinder: smaller ones, else one frame
                            // a shot as before
                            Log.w(TAG, "burst session refused at " + yuvSize);
                            if (!fullFailed) fullFailed = true;
                            else yuvFailed = true;
                            ui.post(() -> {
                                closeCamera();
                                choose();
                                maybeOpen();
                            });
                        } else if (stillFormat == ImageFormat.HEIC) {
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

    /** The viewfinder's request: what the settings say, everything else automatic and nothing added to the colours. */
    private void repeat() {
        CameraCaptureSession s = session;
        if (s == null || device == null) return;
        try {
            CaptureRequest.Builder b = device.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
            b.addTarget(view.getHolder().getSurface());
            dress(b);
            s.setRepeatingRequest(b.build(), watch, bg);
        } catch (CameraAccessException | IllegalStateException e) {
            Log.w(TAG, "repeat", e);
        }
    }

    /** The viewfinder again with the settings changed, at most once per turn of the camera thread. */
    private void requestRepeat() {
        if (bg == null || repeatQueued) return;
        repeatQueued = true;
        bg.post(() -> {
            repeatQueued = false;
            repeat();
        });
    }

    private void dress(CaptureRequest.Builder b) {
        b.set(CaptureRequest.CONTROL_MODE, CameraMetadata.CONTROL_MODE_AUTO);
        int ae = CameraMetadata.CONTROL_AE_MODE_ON;
        if (!front && hasFlash && flashMode == 1) ae = CameraMetadata.CONTROL_AE_MODE_ON_AUTO_FLASH;
        if (!front && hasFlash && flashMode == 2) ae = CameraMetadata.CONTROL_AE_MODE_ON_ALWAYS_FLASH;
        b.set(CaptureRequest.CONTROL_AE_MODE, ae);
        b.set(CaptureRequest.CONTROL_AE_EXPOSURE_COMPENSATION, bright.value);
        b.set(CaptureRequest.CONTROL_ZOOM_RATIO, zoom);

        // warmth: the camera's own white balance of a moment ago, its red and blue leaned one way
        RggbChannelVector g = autoGains;
        ColorSpaceTransform tr = autoTransform;
        int w = warm.value;
        if (canWarm && w != 0 && g != null && tr != null) {
            float k = w * 0.035f;
            b.set(CaptureRequest.CONTROL_AWB_MODE, CameraMetadata.CONTROL_AWB_MODE_OFF);
            b.set(CaptureRequest.COLOR_CORRECTION_MODE, CameraMetadata.COLOR_CORRECTION_MODE_TRANSFORM_MATRIX);
            b.set(CaptureRequest.COLOR_CORRECTION_GAINS, new RggbChannelVector(g.getRed() * (1 + k), g.getGreenEven(), g.getGreenOdd(), g.getBlue() * (1 - k)));
            b.set(CaptureRequest.COLOR_CORRECTION_TRANSFORM, tr);
        } else {
            b.set(CaptureRequest.CONTROL_AWB_MODE, CameraMetadata.CONTROL_AWB_MODE_AUTO);
        }

        int[] af = chars.get(CameraCharacteristics.CONTROL_AF_AVAILABLE_MODES);
        MeteringRectangle[] at = regions;
        if (canFocus && focus.value > 0) {
            b.set(CaptureRequest.CONTROL_AF_MODE, CameraMetadata.CONTROL_AF_MODE_OFF);
            b.set(CaptureRequest.LENS_FOCUS_DISTANCE, diopters(focus.value));
        } else if (at != null && af != null && contains(af, CameraMetadata.CONTROL_AF_MODE_AUTO)) {
            b.set(CaptureRequest.CONTROL_AF_MODE, CameraMetadata.CONTROL_AF_MODE_AUTO);
        } else if (af != null && contains(af, CameraMetadata.CONTROL_AF_MODE_CONTINUOUS_PICTURE)) {
            b.set(CaptureRequest.CONTROL_AF_MODE, CameraMetadata.CONTROL_AF_MODE_CONTINUOUS_PICTURE);
        }
        if (at != null) {
            Integer af1 = chars.get(CameraCharacteristics.CONTROL_MAX_REGIONS_AF);
            Integer ae1 = chars.get(CameraCharacteristics.CONTROL_MAX_REGIONS_AE);
            if (af1 != null && af1 > 0) b.set(CaptureRequest.CONTROL_AF_REGIONS, at);
            if (ae1 != null && ae1 > 0) b.set(CaptureRequest.CONTROL_AE_REGIONS, at);
        }
    }

    /** The focus slider's place as the lens's distance: 1 the nearest it can, 100 as far as it goes. */
    private float diopters(int v) {
        float t = (v - 1) / 99f;
        // even steps in distance near the phone, where focus matters most
        return minFocus * (1 - t) * (1 - t);
    }

    private static boolean contains(int[] all, int one) {
        for (int a : all) if (a == one) return true;
        return false;
    }

    /** What every frame of the viewfinder says: the light, the white balance, and how a waiting shot is getting on. */
    private final CameraCaptureSession.CaptureCallback watch = new CameraCaptureSession.CaptureCallback() {
        @Override
        public void onCaptureCompleted(CameraCaptureSession s, CaptureRequest req, TotalCaptureResult r) {
            Integer ae = r.get(CaptureResult.CONTROL_AE_STATE);
            lastAe = ae;
            Integer iso = r.get(CaptureResult.SENSOR_SENSITIVITY);
            if (iso != null) lastIso = iso;
            Long exp = r.get(CaptureResult.SENSOR_EXPOSURE_TIME);
            if (exp != null && phase == 0) lastExposure = exp;
            Integer awb = r.get(CaptureResult.CONTROL_AWB_MODE);
            if (awb != null && awb == CameraMetadata.CONTROL_AWB_MODE_AUTO) {
                RggbChannelVector g = r.get(CaptureResult.COLOR_CORRECTION_GAINS);
                ColorSpaceTransform t = r.get(CaptureResult.COLOR_CORRECTION_TRANSFORM);
                if (g != null && t != null) {
                    boolean first = autoGains == null;
                    autoGains = g;
                    autoTransform = t;
                    // a warmth set before the camera had a white balance to lean takes hold now
                    if (first && warm.value != 0) requestRepeat();
                }
            }
            if (phase != 0) progress(ae);
        }
    };

    private void closeCamera() {
        ui.post(() -> shutter.setEnabled(false));
        Runnable close = () -> {
            phase = 0;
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
            if (yuv != null) {
                yuv.close();
                yuv = null;
            }
            // a burst cut short is developed from what came
            mh.post(() -> {
                for (Shot b : bursts) {
                    b.lost = b.expected - b.got;
                    check(b);
                }
            });
        };
        if (bg != null) bg.post(close);
        else close.run();
    }

    private void reopen() {
        viewBox.animate().cancel();
        viewBox.setAlpha(0.35f);
        viewBox.animate().alpha(1f).setStartDelay(220).setDuration(260).start();
        closeCamera();
        choose();
    }

    private void switchCamera() {
        if (backId == null || frontId == null) return;
        stopCount();
        front = !front;
        prefs.edit().putBoolean("front", front).apply();
        switchButton.animate().rotationBy(180).setDuration(320).setInterpolator(new DecelerateInterpolator(2f)).start();
        reopen();
    }

    /** A lens chip: the wide camera, or the main one at 1× or 2×. */
    private void pickLens(boolean wantWide, float z) {
        if (front) return;
        if (wantWide == wide) {
            setZoom(z);
            return;
        }
        wide = wantWide;
        startZoom = z;
        reopen();
    }

    private void setZoom(float z) {
        z = Math.max(zoomLo, Math.min(zoomHi, z));
        if (Math.abs(z - zoom) < 0.005f) return;
        zoom = z;
        markLens();
        requestRepeat();
    }

    private void toggleMirror() {
        boolean on = !prefs.getBoolean("mirror", true);
        prefs.edit().putBoolean("mirror", on).apply();
        say(on ? "Selfies saved as the viewfinder shows them" : "Selfies saved as others see you");
        // the format may change with it (a mirrored selfie is a JPEG)
        closeCamera();
        choose();
    }

    private void cycleFlash() {
        flashMode = (flashMode + 1) % 3;
        prefs.edit().putInt("flash", flashMode).apply();
        String what = flashMode == 0 ? "off" : flashMode == 1 ? "when it is dark" : "always";
        say(front ? "Screen light: " + what : "Flash: " + what);
        markTop();
        requestRepeat();
    }

    private void cycleTimer() {
        int i = 0;
        while (i < TIMERS.length && TIMERS[i] != timer) i++;
        timer = TIMERS[(i + 1) % TIMERS.length];
        prefs.edit().putInt("timer", timer).apply();
        say(timer == 0 ? "Timer off" : "Timer: " + timer + " seconds");
        markTop();
    }

    private void toggleGrid() {
        boolean on = grid.getVisibility() != View.VISIBLE;
        grid.setVisibility(on ? View.VISIBLE : View.GONE);
        prefs.edit().putBoolean("grid", on).apply();
        markTop();
    }

    // ---- touch, focus and the panel ----

    /** A tap focuses and meters there; two fingers zoom; an upward swipe shows the panel, a downward one hides it. */
    private final class Touch implements View.OnTouchListener {
        private float x0, y0;
        private boolean pinched;
        private final ScaleGestureDetector scale = new ScaleGestureDetector(BlinkActivity.this,
                new ScaleGestureDetector.SimpleOnScaleGestureListener() {
                    @Override
                    public boolean onScale(ScaleGestureDetector d) {
                        pinched = true;
                        setZoom(zoom * d.getScaleFactor());
                        return true;
                    }
                });

        @Override
        public boolean onTouch(View v, MotionEvent e) {
            scale.onTouchEvent(e);
            switch (e.getActionMasked()) {
                case MotionEvent.ACTION_DOWN:
                    x0 = e.getX();
                    y0 = e.getY();
                    pinched = false;
                    return true;
                case MotionEvent.ACTION_UP: {
                    if (pinched) return true;
                    float dx = e.getX() - x0, dy = e.getY() - y0;
                    int slop = ViewConfiguration.get(BlinkActivity.this).getScaledTouchSlop();
                    if (Math.abs(dy) > dp(48) && Math.abs(dy) > Math.abs(dx)) {
                        showPanel(dy < 0);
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
        if (chars == null || bg == null) return;
        // a touch hands focus back to the camera
        if (focus.value != 0) {
            focus.value = 0;
            slider.invalidate();
            markTop();
        }
        focusRing.setTranslationX(x - focusRing.getWidth() / 2f);
        focusRing.setTranslationY(y - focusRing.getHeight() / 2f);
        focusRing.animate().cancel();
        focusRing.setAlpha(1f);
        focusRing.setScaleX(1.5f);
        focusRing.setScaleY(1.5f);
        focusRing.animate().scaleX(1f).scaleY(1f).setDuration(260).setInterpolator(new OvershootInterpolator(2f))
                .withEndAction(() -> focusRing.animate().alpha(0f).setStartDelay(900).setDuration(300).start()).start();
        // from the screen to the sensor: undo the mirror of the front picture, then the turn of the sensor
        // (with a zoom ratio the regions are measured in the zoomed picture, so the zoom needs no undoing)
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
                s.capture(once.build(), watch, bg);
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
                s.capture(once.build(), watch, bg);
            } catch (CameraAccessException | IllegalStateException e) {
                Log.w(TAG, "refocus", e);
            }
            repeat();
        });
    };

    private void togglePanel() {
        showPanel(panel.getVisibility() != View.VISIBLE);
    }

    private void showPanel(boolean on) {
        panel.animate().cancel();
        if (on) {
            panel.setVisibility(View.VISIBLE);
            panel.setTranslationY(-dp(12));
            panel.animate().alpha(1f).translationY(0).setDuration(220).setInterpolator(new DecelerateInterpolator(2f)).start();
        } else if (panel.getVisibility() == View.VISIBLE) {
            panel.animate().alpha(0f).translationY(-dp(12)).setDuration(180).withEndAction(() -> {
                panel.setVisibility(View.GONE);
                markTop();
            }).start();
        }
        markTop();
    }

    private void chooseDial(Dial d) {
        dial = d;
        Dial[] all = {bright, warm, focus};
        for (int i = 0; i < all.length; i++) {
            Dial a = all[i];
            // the setting shown is yellow; one moved away from automatic keeps a dot of colour
            int c = a == d ? ON : a.value != a.home ? 0xFFFFE9A8 : 0x99FFFFFF;
            dialChips[i].setImageDrawable(new Glyph(a.glyph, c, dp(a == d ? 24 : 21)));
        }
        slider.invalidate();
    }

    private void setDial(Dial d, int v) {
        if (v == d.value) return;
        d.value = v;
        slider.invalidate();
        markTop();
        requestRepeat();
    }

    // ---- the shot ----

    private void shoot() {
        if (counting) {
            stopCount();
            say("Timer stopped");
            return;
        }
        if (session == null || device == null) return;
        if (timer > 0) {
            counting = true;
            left = timer;
            tick();
            return;
        }
        fire();
    }

    private final Runnable ticker = this::tick;

    private void tick() {
        if (!counting) return;
        if (left == 0) {
            counting = false;
            countdown.setVisibility(View.GONE);
            fire();
            return;
        }
        countdown.setText(Integer.toString(left));
        countdown.setVisibility(View.VISIBLE);
        countdown.setAlpha(1f);
        countdown.setScaleX(1.35f);
        countdown.setScaleY(1.35f);
        countdown.animate().scaleX(1f).scaleY(1f).alpha(0.75f).setDuration(600).setInterpolator(new DecelerateInterpolator(2f)).start();
        countdown.performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK);
        left--;
        ui.postDelayed(ticker, 1000);
    }

    private void stopCount() {
        counting = false;
        ui.removeCallbacks(ticker);
        countdown.setVisibility(View.GONE);
    }

    private void fire() {
        CameraCaptureSession s = session;
        if (s == null || device == null || (still == null && yuv == null) || bg == null) return;
        shutter.press();
        shutter.performHapticFeedback(HapticFeedbackConstants.KEYBOARD_TAP);
        AudioManager audio = getSystemService(AudioManager.class);
        boolean must = Build.VERSION.SDK_INT >= 33 && MediaActionSound.mustPlayShutterSound();
        if (must || audio.getRingerMode() == AudioManager.RINGER_MODE_NORMAL) {
            sound.play(MediaActionSound.SHUTTER_CLICK);
        }
        blank.animate().cancel();
        blank.setAlpha(0.7f);
        blank.animate().alpha(0f).setDuration(220).start();
        Shot shot = new Shot();
        shot.time = System.currentTimeMillis();
        shot.front = front;
        shot.mirror = front && prefs.getBoolean("mirror", true);
        shot.format = stillFormat;
        shot.turn = fileTurn();
        Integer ae = lastAe;
        boolean lamp = !front && hasFlash && (flashMode == 2 || flashMode == 1 && ae != null && ae == CameraMetadata.CONTROL_AE_STATE_FLASH_REQUIRED);
        // the front has no lamp: in the dark the screen itself lights the face
        shot.screenLit = front && (flashMode == 2 || flashMode == 1 && lastIso >= 1000);
        shot.lamp = lamp;
        shot.metered = lamp || shot.screenLit;
        if (shot.screenLit) screenLight(true);
        if (shot.metered) {
            // the light is measured again with the flash (or the screen) before the shot
            bg.postDelayed(() -> meter(shot), shot.screenLit ? 250 : 0);
        } else {
            bg.post(() -> capture(shot));
        }
    }

    /** Asks the camera to measure the light for a flash shot; `progress` takes the shot once it has. */
    private void meter(Shot shot) {
        CameraCaptureSession s = session;
        CameraDevice d = device;
        if (s == null || d == null) {
            failed(shot);
            return;
        }
        phase = 1;
        phaseFrames = 0;
        phaseShot = shot;
        try {
            CaptureRequest.Builder b = d.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
            b.addTarget(view.getHolder().getSurface());
            dress(b);
            b.set(CaptureRequest.CONTROL_AE_PRECAPTURE_TRIGGER, CameraMetadata.CONTROL_AE_PRECAPTURE_TRIGGER_START);
            s.capture(b.build(), watch, bg);
        } catch (CameraAccessException | IllegalStateException e) {
            phase = 0;
            failed(shot);
            return;
        }
        // whatever the camera says, the shot is taken within a second and a half
        bg.postDelayed(() -> {
            if (phase != 0 && phaseShot == shot) takeMetered();
        }, 1500);
    }

    /** On the camera thread, frame by frame: measuring started, then measuring done. */
    private void progress(Integer ae) {
        phaseFrames++;
        if (phase == 1) {
            if (ae == null || ae == CameraMetadata.CONTROL_AE_STATE_PRECAPTURE || ae == CameraMetadata.CONTROL_AE_STATE_FLASH_REQUIRED) {
                phase = 2;
            } else if (phaseFrames > 6 && ae == CameraMetadata.CONTROL_AE_STATE_CONVERGED) {
                // some cameras measure so fast they never say they are measuring
                takeMetered();
            }
        } else if (phase == 2 && (ae == null || ae != CameraMetadata.CONTROL_AE_STATE_PRECAPTURE)) {
            takeMetered();
        }
    }

    private void takeMetered() {
        Shot shot = phaseShot;
        phase = 0;
        phaseShot = null;
        if (shot != null) capture(shot);
    }

    private void capture(Shot shot) {
        if (yuv != null) {
            burst(shot);
            return;
        }
        CameraCaptureSession s = session;
        CameraDevice d = device;
        ImageReader r = still;
        if (s == null || d == null || r == null) {
            failed(shot);
            return;
        }
        try {
            CaptureRequest.Builder b = d.createCaptureRequest(CameraDevice.TEMPLATE_STILL_CAPTURE);
            b.addTarget(r.getSurface());
            dress(b);
            b.set(CaptureRequest.JPEG_ORIENTATION, shot.turn);
            b.set(CaptureRequest.JPEG_QUALITY, (byte) 92);
            pending.add(shot);
            s.capture(b.build(), new CameraCaptureSession.CaptureCallback() {
                @Override
                public void onCaptureCompleted(CameraCaptureSession cs, CaptureRequest req, TotalCaptureResult res) {
                    done(shot);
                }

                @Override
                public void onCaptureFailed(CameraCaptureSession cs, CaptureRequest req, CaptureFailure f) {
                    pending.remove(shot);
                    failed(shot);
                }
            }, bg);
        } catch (CameraAccessException | IllegalStateException e) {
            pending.remove(shot);
            failed(shot);
        }
    }

    // ---- the burst ----

    /** How many frames, how long each and how bright, from what the camera's own metering chose for the scene. */
    private void plan(Shot shot) {
        int[] caps = chars.get(CameraCharacteristics.REQUEST_AVAILABLE_CAPABILITIES);
        Range<Integer> isoRange = chars.get(CameraCharacteristics.SENSOR_INFO_SENSITIVITY_RANGE);
        Range<Long> timeRange = chars.get(CameraCharacteristics.SENSOR_INFO_EXPOSURE_TIME_RANGE);
        boolean manual = !shot.lamp && caps != null && contains(caps, CameraMetadata.REQUEST_AVAILABLE_CAPABILITIES_MANUAL_SENSOR)
                && isoRange != null && timeRange != null;
        if (!manual) {
            // the flash fires once: one frame, its light measured by the camera
            shot.expected = shot.lamp ? 1 : 4;
            shot.gain = 1;
            return;
        }
        long t = lastExposure;
        int s = Math.max(1, lastIso);
        int isoMin = isoRange.getLower(), isoMax = isoRange.getUpper();
        // the longest a frame may last held in the hand (the back camera is stabilised)
        long longest = Math.min(timeRange.getUpper(), front ? 50_000_000L : 66_666_666L);
        double light = (double) t * s;
        // half a stop under, given back after merging: what is bright keeps its detail
        final double under = 1.41;
        long et;
        double iso;
        int n;
        if (s <= 400 && t <= longest) {
            n = s <= 100 ? 3 : s <= 200 ? 4 : 6;
            et = t;
            iso = s / under;
        } else {
            // dim: the longest frames, the lowest sensitivity, more of them
            n = s <= 1600 ? 6 : s <= 3200 ? 8 : 10;
            // at night the camera's metering keeps it darker than the eye sees it
            if (s >= 3200) light *= 1.4;
            et = longest;
            iso = light / under / et;
        }
        if (iso < isoMin) {
            iso = isoMin;
            et = (long) (light / under / isoMin);
        }
        et = Math.max(timeRange.getLower(), Math.min(longest, et));
        int is = (int) Math.round(Math.max(isoMin, Math.min(isoMax, iso)));
        shot.manual = true;
        shot.expected = n;
        shot.exposure = et;
        shot.iso = is;
        shot.gain = (float) Math.max(1.0, Math.min(4.0, light / ((double) et * is)));
        Log.i(TAG, String.format(Locale.ROOT, "plan: metered 1/%.0f s ISO %d -> %d frames 1/%.0f s ISO %d, gain %.2f",
                1e9 / t, s, n, 1e9 / et, is, shot.gain));
    }

    private void burst(Shot shot) {
        CameraCaptureSession s = session;
        CameraDevice d = device;
        ImageReader r = yuv;
        if (s == null || d == null || r == null) {
            failed(shot);
            return;
        }
        plan(shot);
        shot.w = yuvSize.getWidth();
        shot.h = yuvSize.getHeight();
        shot.burst = Merge.begin(shot.w, shot.h);
        if (shot.burst == 0) {
            failed(shot);
            return;
        }
        int[] nr = chars.get(CameraCharacteristics.NOISE_REDUCTION_AVAILABLE_NOISE_REDUCTION_MODES);
        int[] edge = chars.get(CameraCharacteristics.EDGE_AVAILABLE_EDGE_MODES);
        try {
            List<CaptureRequest> list = new ArrayList<>();
            for (int i = 0; i < shot.expected; i++) {
                CaptureRequest.Builder b = d.createCaptureRequest(CameraDevice.TEMPLATE_STILL_CAPTURE);
                b.addTarget(r.getSurface());
                dress(b);
                // the camera's own smoothing and sharpening are what wash the corners out: the merge does both, better
                if (nr != null && contains(nr, CameraMetadata.NOISE_REDUCTION_MODE_MINIMAL)) {
                    b.set(CaptureRequest.NOISE_REDUCTION_MODE, CameraMetadata.NOISE_REDUCTION_MODE_MINIMAL);
                } else if (nr != null && contains(nr, CameraMetadata.NOISE_REDUCTION_MODE_OFF)) {
                    b.set(CaptureRequest.NOISE_REDUCTION_MODE, CameraMetadata.NOISE_REDUCTION_MODE_OFF);
                }
                if (edge != null && contains(edge, CameraMetadata.EDGE_MODE_OFF)) {
                    b.set(CaptureRequest.EDGE_MODE, CameraMetadata.EDGE_MODE_OFF);
                }
                b.set(CaptureRequest.CONTROL_AWB_LOCK, true);
                if (shot.manual) {
                    b.set(CaptureRequest.CONTROL_AE_MODE, CameraMetadata.CONTROL_AE_MODE_OFF);
                    b.set(CaptureRequest.SENSOR_EXPOSURE_TIME, shot.exposure);
                    b.set(CaptureRequest.SENSOR_SENSITIVITY, shot.iso);
                    b.set(CaptureRequest.SENSOR_FRAME_DURATION, Math.max(shot.exposure, yuvFrame));
                }
                list.add(b.build());
            }
            bursts.add(shot);
            s.captureBurst(list, new CameraCaptureSession.CaptureCallback() {
                @Override
                public void onCaptureFailed(CameraCaptureSession cs, CaptureRequest req, CaptureFailure f) {
                    mh.post(() -> {
                        shot.lost++;
                        check(shot);
                    });
                }

                @Override
                public void onCaptureSequenceCompleted(CameraCaptureSession cs, int id, long frame) {
                    done(shot);
                }

                @Override
                public void onCaptureSequenceAborted(CameraCaptureSession cs, int id) {
                    mh.post(() -> {
                        shot.lost = shot.expected - shot.got;
                        check(shot);
                    });
                    done(shot);
                }
            }, bg);
        } catch (CameraAccessException | IllegalStateException e) {
            bursts.remove(shot);
            Merge.free(shot.burst);
            failed(shot);
        }
    }

    /** A frame of a burst (on the merge thread): handed to the core, which copies it, and the image given back. */
    private void onFrame(ImageReader reader) {
        Image img;
        try {
            img = reader.acquireNextImage();
        } catch (IllegalStateException e) {
            return;
        }
        if (img == null) return;
        Shot s = bursts.peek();
        try {
            if (s != null) {
                Image.Plane[] p = img.getPlanes();
                if (Merge.add(s.burst, p[0].getBuffer(), p[0].getRowStride(), p[1].getBuffer(), p[2].getBuffer(), p[1].getRowStride(), p[1].getPixelStride())) {
                    s.got++;
                } else {
                    s.lost++;
                }
            }
        } finally {
            img.close();
        }
        if (s != null) check(s);
    }

    /** Once every frame of a burst came or was lost, it goes to be developed. */
    private void check(Shot s) {
        if (s.handed || s.got + s.lost < s.expected) return;
        s.handed = true;
        bursts.remove(s);
        dh.post(() -> develop(s));
    }

    /** On the develop thread: merged, developed, encoded and saved; the corner shows it. */
    private void develop(Shot s) {
        long t0 = SystemClock.uptimeMillis();
        int mirror = s.mirror ? (s.turn % 180 == 0 ? 1 : 2) : 0;
        try {
            if (s.got == 0 || !Merge.finish(s.burst, s.gain, 0.5f, 1.0f, mirror)) {
                ui.post(() -> say("The photo was not taken"));
                return;
            }
            long t1 = SystemClock.uptimeMillis();
            byte[] bytes = null;
            if (heicOk) {
                File tmp = new File(getCacheDir(), "shot-" + s.time + ".heic");
                try {
                    Heic.encode(s.burst, s.w, s.h, s.turn, 92, tmp);
                    bytes = Files.readAllBytes(tmp.toPath());
                    s.format = ImageFormat.HEIC;
                } catch (Exception e) {
                    Log.w(TAG, "HEIC failed, a JPEG instead", e);
                } finally {
                    tmp.delete();
                }
            }
            if (bytes == null) {
                bytes = jpeg(s);
                s.format = ImageFormat.JPEG;
            }
            long t2 = SystemClock.uptimeMillis();
            s.mirror = false;
            Uri uri = save(bytes, s);
            Bitmap small = getContentResolver().loadThumbnail(uri, new Size(dp(54) * 2, dp(54) * 2), null);
            String mime = s.format == ImageFormat.HEIC ? "image/heic" : "image/jpeg";
            ui.post(() -> showThumb(uri, mime, small));
            Log.i(TAG, Merge.report(s.burst) + "; finish " + (t1 - t0) + " ms, encode " + (t2 - t1) + " ms, "
                    + bytes.length / 1024 + " KB " + (s.format == ImageFormat.HEIC ? "HEIC" : "JPEG") + ", shutter to saved " + (System.currentTimeMillis() - s.time) + " ms");
        } catch (Exception e) {
            Log.w(TAG, "develop", e);
            ui.post(() -> say("The photo could not be saved"));
        } finally {
            Merge.free(s.burst);
            s.burst = 0;
        }
    }

    /** The developed picture as a JPEG (when the phone cannot make HEIC), turned upright by its EXIF. */
    private byte[] jpeg(Shot s) throws IOException {
        int w = s.w, h = s.h;
        ByteBuffer nv21 = ByteBuffer.allocateDirect(w * h * 3 / 2);
        ByteBuffer y = nv21.duplicate();
        nv21.position(w * h);
        ByteBuffer v = nv21.slice();
        nv21.position(w * h + 1);
        ByteBuffer u = nv21.slice();
        nv21.position(0);
        if (!Merge.write(s.burst, y, w, u, v, w, 2)) throw new IOException("no picture");
        byte[] raw = new byte[w * h * 3 / 2];
        nv21.get(raw);
        ByteArrayOutputStream out = new ByteArrayOutputStream(w * h / 3);
        new YuvImage(raw, ImageFormat.NV21, w, h, null).compressToJpeg(new Rect(0, 0, w, h), 94, out);
        File tmp = new File(getCacheDir(), "shot-" + s.time + ".jpg");
        try {
            try (OutputStream o = new FileOutputStream(tmp)) {
                out.writeTo(o);
            }
            ExifInterface exif = new ExifInterface(tmp);
            int o = s.turn == 90 ? ExifInterface.ORIENTATION_ROTATE_90 : s.turn == 180 ? ExifInterface.ORIENTATION_ROTATE_180
                    : s.turn == 270 ? ExifInterface.ORIENTATION_ROTATE_270 : ExifInterface.ORIENTATION_NORMAL;
            exif.setAttribute(ExifInterface.TAG_ORIENTATION, Integer.toString(o));
            exif.saveAttributes();
            return Files.readAllBytes(tmp.toPath());
        } finally {
            tmp.delete();
        }
    }

    private void done(Shot shot) {
        if (shot.screenLit) ui.post(() -> screenLight(false));
        // the measuring is let go, so the viewfinder follows the light again
        if (shot.metered) repeat();
    }

    private void failed(Shot shot) {
        ui.post(() -> {
            if (shot.screenLit) screenLight(false);
            say("The photo was not taken");
        });
    }

    private void screenLight(boolean on) {
        WindowManager.LayoutParams lp = getWindow().getAttributes();
        lp.screenBrightness = on ? 1f : WindowManager.LayoutParams.BRIGHTNESS_OVERRIDE_NONE;
        getWindow().setAttributes(lp);
        screenLight.animate().cancel();
        if (on) {
            screenLight.setAlpha(1f);
            screenLight.setVisibility(View.VISIBLE);
        } else {
            screenLight.animate().alpha(0f).setDuration(200).withEndAction(() -> screenLight.setVisibility(View.GONE)).start();
        }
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

    // ---- the volume keys are a shutter too ----

    private static boolean shutterKey(int code) {
        return code == KeyEvent.KEYCODE_VOLUME_UP || code == KeyEvent.KEYCODE_VOLUME_DOWN || code == KeyEvent.KEYCODE_CAMERA;
    }

    @Override
    public boolean onKeyDown(int code, KeyEvent e) {
        if (shutterKey(code)) {
            if (e.getRepeatCount() == 0) shoot();
            return true;
        }
        return super.onKeyDown(code, e);
    }

    @Override
    public boolean onKeyUp(int code, KeyEvent e) {
        return shutterKey(code) || super.onKeyUp(code, e);
    }

    // ---- life ----

    @Override
    protected void onResume() {
        super.onResume();
        thread = new HandlerThread("camera");
        thread.start();
        bg = new Handler(thread.getLooper());
        onBg = bg::post;
        repeatQueued = false;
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
        stopCount();
        if (screenLight.getVisibility() == View.VISIBLE) screenLight(false);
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
        // a photo still being developed is finished first
        mergeThread.quitSafely();
        developThread.quitSafely();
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
            paint.setColor(ON);
        }

        @Override
        protected void onDraw(Canvas c) {
            c.drawCircle(getWidth() / 2f, getHeight() / 2f, getWidth() / 2f - dp(2), paint);
        }
    }

    /** Thirds of the picture, thin and faint. */
    private final class Grid extends View {
        private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);

        Grid() {
            super(BlinkActivity.this);
            paint.setColor(0x59FFFFFF);
            paint.setStrokeWidth(Math.max(1, dp(0.8f)));
        }

        @Override
        protected void onDraw(Canvas c) {
            float w = getWidth(), h = getHeight();
            for (int i = 1; i < 3; i++) {
                c.drawLine(w * i / 3f, 0, w * i / 3f, h, paint);
                c.drawLine(0, h * i / 3f, w, h * i / 3f, paint);
            }
        }
    }

    /** The panel's slider: a line with a knob, a mark where the camera's own choice is; a tap on the number goes back to it. */
    private final class Slider extends View {
        private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);

        Slider() {
            super(BlinkActivity.this);
        }

        private float left() {
            return dp(72);
        }

        private float right() {
            return getWidth() - dp(24);
        }

        private String label(Dial d) {
            int v = d.value;
            if (d == bright) return v == 0 ? "0" : String.format(Locale.ROOT, "%+.1f", v * d.step);
            if (d == warm) return v == 0 ? "Auto" : (v > 0 ? "+" : "") + v;
            if (v == 0) return "Auto";
            float dio = diopters(v);
            if (dio < 0.05f) return "∞";
            float m = 1 / dio;
            return m < 1 ? Math.round(m * 100) + " cm" : String.format(Locale.ROOT, "%.1f m", m);
        }

        @Override
        public boolean onTouchEvent(MotionEvent e) {
            Dial d = dial;
            if (d.hi <= d.lo) return false;
            if (e.getX() < left() - dp(8)) {
                // the number: back to the camera's own choice
                if (e.getActionMasked() == MotionEvent.ACTION_UP) {
                    setDial(d, d.home);
                    chooseDial(d);
                }
                return true;
            }
            getParent().requestDisallowInterceptTouchEvent(true);
            float part = Math.max(0, Math.min(1, (e.getX() - left()) / (right() - left())));
            int v = Math.round(d.lo + part * (d.hi - d.lo));
            // focus starts at 1 under the finger: 0 is "automatic", reached by the number
            if (d == focus && v == 0) v = 1;
            if (v != d.value) {
                setDial(d, v);
                if (v == d.home) performHapticFeedback(HapticFeedbackConstants.CLOCK_TICK);
            }
            if (e.getActionMasked() == MotionEvent.ACTION_UP) chooseDial(d);
            return true;
        }

        @Override
        protected void onDraw(Canvas c) {
            Dial d = dial;
            float cy = getHeight() / 2f, l = left(), r = right();
            paint.setColor(0xFFFFFFFF);
            paint.setTextSize(dp(14));
            paint.setTextAlign(Paint.Align.CENTER);
            paint.setTypeface(Typeface.DEFAULT_BOLD);
            paint.setAlpha(d.value == d.home ? 200 : 255);
            if (d.value != d.home) paint.setColor(ON);
            c.drawText(label(d), dp(40), cy + dp(5), paint);
            paint.setColor(0xFFFFFFFF);
            paint.setStrokeWidth(dp(2));
            paint.setStrokeCap(Paint.Cap.ROUND);
            paint.setAlpha(110);
            c.drawLine(l, cy, r, cy, paint);
            if (d.hi <= d.lo) return;
            paint.setAlpha(255);
            if (d != focus) {
                float mid = l + (r - l) * (d.home - d.lo) / (float) (d.hi - d.lo);
                c.drawLine(mid, cy - dp(6), mid, cy + dp(6), paint);
            } else {
                // near on the left, far on the right
                paint.setTextSize(dp(10));
                paint.setAlpha(150);
                c.drawText("near", l, cy + dp(20), paint);
                c.drawText("far", r, cy + dp(20), paint);
                paint.setAlpha(255);
            }
            int v = d == focus && d.value == 0 ? -1 : d.value;
            if (v < d.lo) return;
            float kx = l + (r - l) * (v - d.lo) / (float) (d.hi - d.lo);
            c.drawCircle(kx, cy, dp(11), paint);
        }
    }
}
