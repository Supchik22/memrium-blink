package ua.memrium.blink;

import java.nio.ByteBuffer;

/** Blink's photo core (blink/core, Rust): a burst of frames aligned and merged into one, then developed. */
final class Merge {
    static final boolean READY;

    static {
        boolean ok;
        try {
            System.loadLibrary("blink_core");
            ok = true;
        } catch (UnsatisfiedLinkError e) {
            ok = false;
        }
        READY = ok;
    }

    private Merge() {
    }

    /** A new burst of `w` by `h` frames (multiples of 4); 0 when it cannot be made. */
    static native long begin(int w, int h);

    /** One frame from an Image's planes; copied before it returns, so the image can be closed at once. */
    static native boolean add(long burst, ByteBuffer y, int yStride, ByteBuffer u, ByteBuffer v, int uvStride, int uvPixel);

    /**
     * Waits for the merge and develops the picture: `gain` gives back brightness the frames were taken without,
     * `sharpen` and `corners` the sharpness in the middle and the extra towards the corners, `mirror` 0, 1 (columns)
     * or 2 (rows).
     */
    static native boolean finish(long burst, float gain, float sharpen, float corners, int mirror);

    /** The developed picture into planes (an encoder's input image, an NV21 buffer). */
    static native boolean write(long burst, ByteBuffer y, int yStride, ByteBuffer u, ByteBuffer v, int uvStride, int uvPixel);

    static native String report(long burst);

    static native void free(long burst);
}
