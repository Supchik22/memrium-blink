package ua.memrium.blink;

import android.media.Image;
import android.media.MediaCodec;
import android.media.MediaCodecInfo;
import android.media.MediaFormat;
import android.media.MediaMuxer;
import java.io.File;
import java.io.IOException;
import android.util.Log;
import java.nio.ByteBuffer;

/** A merged picture into a HEIC file, by the phone's own HEIC encoder (no libraries: the codec and the muxer). */
final class Heic {
    private static final String MIME = MediaFormat.MIMETYPE_IMAGE_ANDROID_HEIC;
    private static final int TILE = 512;
    private static final long WAIT = 5_000_000;

    private Heic() {
    }

    /** True when the phone has an encoder for HEIC images. */
    static boolean possible() {
        try {
            MediaCodec c = MediaCodec.createEncoderByType(MIME);
            c.release();
            return true;
        } catch (IOException | IllegalArgumentException e) {
            return false;
        }
    }

    /** Encodes the burst's developed picture (`w` by `h`, shown turned by `rotation` degrees) into `out`. */
    static void encode(long burst, int w, int h, int rotation, int quality, File out) throws IOException {
        MediaCodec codec = MediaCodec.createEncoderByType(MIME);
        MediaMuxer muxer = null;
        boolean started = false;
        try {
            MediaFormat f = MediaFormat.createVideoFormat(MIME, w, h);
            // the picture is encoded in tiles, as HEIC keeps big pictures; the codec tiles it itself
            f.setInteger(MediaFormat.KEY_TILE_WIDTH, TILE);
            f.setInteger(MediaFormat.KEY_TILE_HEIGHT, TILE);
            f.setInteger(MediaFormat.KEY_GRID_COLUMNS, (w + TILE - 1) / TILE);
            f.setInteger(MediaFormat.KEY_GRID_ROWS, (h + TILE - 1) / TILE);
            f.setInteger(MediaFormat.KEY_COLOR_FORMAT, MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV420Flexible);
            f.setInteger(MediaFormat.KEY_BITRATE_MODE, MediaCodecInfo.EncoderCapabilities.BITRATE_MODE_CQ);
            f.setInteger(MediaFormat.KEY_QUALITY, quality);
            f.setInteger(MediaFormat.KEY_FRAME_RATE, 1);
            f.setInteger(MediaFormat.KEY_I_FRAME_INTERVAL, 0);
            codec.configure(f, null, null, MediaCodec.CONFIGURE_FLAG_ENCODE);
            codec.start();

            int in = codec.dequeueInputBuffer(WAIT);
            if (in < 0) throw new IOException("the encoder gave no input");
            Image img = codec.getInputImage(in);
            if (img == null) throw new IOException("the encoder's input is not an image");
            Image.Plane[] p = img.getPlanes();
            if (!Merge.write(burst, p[0].getBuffer(), p[0].getRowStride(), p[1].getBuffer(), p[2].getBuffer(), p[1].getRowStride(), p[1].getPixelStride())) {
                throw new IOException("the picture did not fit the encoder's input");
            }
            codec.queueInputBuffer(in, 0, w * h * 3 / 2, 0, 0);
            // no end-of-stream after it: this phone's encoder stops at once on one and leaves the tiles not yet done
            // unwritten; the picture is whole when every tile has come
            int tiles = ((w + TILE - 1) / TILE) * ((h + TILE - 1) / TILE);

            muxer = new MediaMuxer(out.getPath(), MediaMuxer.OutputFormat.MUXER_OUTPUT_HEIF);
            muxer.setOrientationHint(rotation);
            int track = -1, samples = 0;
            long bytes = 0;
            MediaCodec.BufferInfo info = new MediaCodec.BufferInfo();
            while (true) {
                int i = codec.dequeueOutputBuffer(info, WAIT);
                if (i == MediaCodec.INFO_OUTPUT_FORMAT_CHANGED) {
                    Log.i("Blink", "HEIC format " + codec.getOutputFormat());
                    track = muxer.addTrack(codec.getOutputFormat());
                    muxer.start();
                    started = true;
                } else if (i == MediaCodec.INFO_TRY_AGAIN_LATER) {
                    throw new IOException("the encoder stopped answering");
                } else if (i >= 0) {
                    ByteBuffer b = codec.getOutputBuffer(i);
                    if (started && b != null && info.size > 0 && (info.flags & MediaCodec.BUFFER_FLAG_CODEC_CONFIG) == 0) {
                        b.position(info.offset);
                        b.limit(info.offset + info.size);
                        muxer.writeSampleData(track, b, info);
                        samples++;
                        bytes += info.size;
                    }
                    codec.releaseOutputBuffer(i, false);
                    if (samples >= tiles || (info.flags & MediaCodec.BUFFER_FLAG_END_OF_STREAM) != 0) break;
                }
            }
            if (!started || samples < tiles) throw new IOException("the encoder gave " + samples + " of " + tiles + " tiles");
            Log.i("Blink", "HEIC " + w + "x" + h + ": " + samples + " samples, " + bytes / 1024 + " KB");
            muxer.stop();
        } finally {
            try {
                codec.stop();
            } catch (IllegalStateException ignored) {
            }
            codec.release();
            if (muxer != null) {
                try {
                    muxer.release();
                } catch (IllegalStateException ignored) {
                }
            }
        }
    }
}
