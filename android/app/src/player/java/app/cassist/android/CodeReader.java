package app.cassist.android;

import com.google.zxing.BinaryBitmap;
import com.google.zxing.DecodeHintType;
import com.google.zxing.PlanarYUVLuminanceSource;
import com.google.zxing.ReaderException;
import com.google.zxing.common.HybridBinarizer;
import com.google.zxing.qrcode.QRCodeReader;
import java.nio.ByteBuffer;
import java.util.Map;

/** Finds a QR code in one picture. The picture stays in this object, and the next one replaces it. */
final class CodeReader {
    private final QRCodeReader reader = new QRCodeReader();
    private byte[] grey = new byte[0];

    /**
     * @param light the brightness of each point, row by row
     * @param stride the bytes from one row to the next
     * @return what the code says, or null if none can be read
     */
    String read(ByteBuffer light, int stride, int width, int height) {
        if (grey.length != width * height) grey = new byte[width * height];
        for (int row = 0; row < height; row++) {
            light.position(row * stride); // The last row can end without its padding.
            light.get(grey, row * width, width);
        }
        var picture = new PlanarYUVLuminanceSource(grey, width, height, 0, 0, width, height, false);
        try { return reader.decode(new BinaryBitmap(new HybridBinarizer(picture)), Map.of(DecodeHintType.TRY_HARDER, true)).getText(); }
        catch (ReaderException none) { return null; }
        finally { reader.reset(); }
    }
}
