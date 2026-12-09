package ua.memrium.blink;

import android.graphics.Canvas;
import android.graphics.ColorFilter;
import android.graphics.Paint;
import android.graphics.Path;
import android.graphics.PixelFormat;
import android.graphics.Typeface;
import android.graphics.drawable.Drawable;

/** Blink's line icons, drawn on a 24 by 24 grid like the launcher's (android/.../Look.java). */
final class Glyph extends Drawable {
    private final String name;
    private final int size;
    private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Paint ink = new Paint(Paint.ANTI_ALIAS_FLAG);

    Glyph(String name, int color, int size) {
        this.name = name;
        this.size = size;
        paint.setColor(color);
        paint.setStrokeWidth(2f);
        paint.setStrokeCap(Paint.Cap.ROUND);
        paint.setStrokeJoin(Paint.Join.ROUND);
        paint.setStyle(Paint.Style.STROKE);
        ink.setColor(color);
        ink.setTypeface(Typeface.DEFAULT_BOLD);
        ink.setTextAlign(Paint.Align.CENTER);
        ink.setTextSize(9f);
    }

    private static Path bolt() {
        Path p = new Path();
        p.moveTo(13.5f, 2.5f);
        p.lineTo(5, 13.5f);
        p.lineTo(11.5f, 13.5f);
        p.lineTo(10.5f, 21.5f);
        p.lineTo(19, 10.5f);
        p.lineTo(12.5f, 10.5f);
        p.close();
        return p;
    }

    private void clock(float cx, float cy, float r) {
        c0.drawCircle(cx, cy, r, paint);
        c0.drawLine(cx, cy, cx, cy - r * 0.55f, paint);
        c0.drawLine(cx, cy, cx + r * 0.4f, cy + r * 0.3f, paint);
        c0.drawLine(cx - 2, cy - r - 2.2f, cx + 2, cy - r - 2.2f, paint);
    }

    private Canvas c0;

    @Override
    public int getIntrinsicWidth() {
        return size;
    }

    @Override
    public int getIntrinsicHeight() {
        return size;
    }

    @Override
    public void draw(Canvas c) {
        c.save();
        c.translate(getBounds().left, getBounds().top);
        c.scale(getBounds().width() / 24f, getBounds().height() / 24f);
        c0 = c;
        switch (name) {
            case "switch": {
                // two arrows chasing each other round: the other camera
                c.drawArc(4.5f, 4.5f, 19.5f, 19.5f, 200, 130, false, paint);
                c.drawArc(4.5f, 4.5f, 19.5f, 19.5f, 20, 130, false, paint);
                Path a = new Path();
                a.moveTo(17.2f, 3.6f);
                a.lineTo(18.6f, 7.7f);
                a.lineTo(14.5f, 8.3f);
                c.drawPath(a, paint);
                Path b = new Path();
                b.moveTo(6.8f, 20.4f);
                b.lineTo(5.4f, 16.3f);
                b.lineTo(9.5f, 15.7f);
                c.drawPath(b, paint);
                break;
            }
            case "mirror": {
                // a triangle and its reflection across a dashed line
                Path l = new Path();
                l.moveTo(9.5f, 6);
                l.lineTo(9.5f, 18);
                l.lineTo(3.5f, 18);
                l.close();
                c.drawPath(l, paint);
                Path r = new Path();
                r.moveTo(14.5f, 6);
                r.lineTo(14.5f, 18);
                r.lineTo(20.5f, 18);
                r.close();
                c.drawPath(r, paint);
                for (float y = 3; y < 21; y += 4) c.drawLine(12, y, 12, y + 2, paint);
                break;
            }
            case "sun": {
                c.drawCircle(12, 12, 4, paint);
                for (int i = 0; i < 8; i++) {
                    double a = i * Math.PI / 4;
                    float cx = (float) Math.cos(a), sy = (float) Math.sin(a);
                    c.drawLine(12 + cx * 7, 12 + sy * 7, 12 + cx * 9.5f, 12 + sy * 9.5f, paint);
                }
                break;
            }
            case "flash":
                c.drawPath(bolt(), paint);
                break;
            case "flash-off":
                c.drawPath(bolt(), paint);
                c.drawLine(3.5f, 3.5f, 20.5f, 20.5f, paint);
                break;
            case "flash-auto":
                c.save();
                c.translate(-3, 0);
                c.drawPath(bolt(), paint);
                c.restore();
                c.drawText("A", 19.5f, 22, ink);
                break;
            case "timer-off":
                clock(12, 13.5f, 7.5f);
                c.drawLine(3.5f, 3.5f, 20.5f, 20.5f, paint);
                break;
            case "timer-3":
            case "timer-10":
                clock(10, 13.5f, 7f);
                c.drawText(name.substring(6), 20f, 23, ink);
                break;
            case "grid":
                c.drawRoundRect(3.5f, 3.5f, 20.5f, 20.5f, 2.5f, 2.5f, paint);
                for (float t : new float[]{9.17f, 14.83f}) {
                    c.drawLine(t, 3.5f, t, 20.5f, paint);
                    c.drawLine(3.5f, t, 20.5f, t, paint);
                }
                break;
            case "warmth":
                c.drawRoundRect(9.5f, 2.5f, 14.5f, 15.5f, 2.5f, 2.5f, paint);
                c.drawCircle(12, 18, 3.5f, paint);
                c.drawLine(12, 8, 12, 15, paint);
                break;
            case "focus": {
                float[][] corners = {{4, 4, 1, 1}, {20, 4, -1, 1}, {4, 20, 1, -1}, {20, 20, -1, -1}};
                for (float[] k : corners) {
                    c.drawLine(k[0], k[1], k[0] + 4.5f * k[2], k[1], paint);
                    c.drawLine(k[0], k[1], k[0], k[1] + 4.5f * k[3], paint);
                }
                c.drawCircle(12, 12, 2.5f, paint);
                break;
            }
            default:
                break;
        }
        c.restore();
    }

    @Override
    public void setAlpha(int alpha) {
        paint.setAlpha(alpha);
        ink.setAlpha(alpha);
    }

    @Override
    public void setColorFilter(ColorFilter filter) {
        paint.setColorFilter(filter);
    }

    @Override
    public int getOpacity() {
        return PixelFormat.TRANSLUCENT;
    }
}
