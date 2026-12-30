package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertTrue;

import com.google.zxing.BarcodeFormat;
import com.google.zxing.EncodeHintType;
import com.google.zxing.common.BitMatrix;
import com.google.zxing.qrcode.QRCodeWriter;
import com.google.zxing.qrcode.decoder.ErrorCorrectionLevel;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.Base64;
import java.util.Map;
import java.util.Random;
import org.junit.Test;

/** Codes as the web page draws them, in made-up pictures. No camera is tried here. */
public final class CodeReaderTest {
    private static final int WIDTH = 1280, HEIGHT = 720;
    private final CodeReader reader = new CodeReader();

    private static String secret(int seed) {
        var bytes = new byte[32];
        new Random(seed).nextBytes(bytes);
        return Base64.getUrlEncoder().withoutPadding().encodeToString(bytes);
    }

    private static String code(String origin) {
        return Base64.getUrlEncoder().withoutPadding().encodeToString(("{\"version\":1,\"origin\":\"" + origin + "\",\"spkiSha256\":\"" + secret(1)
                + "\",\"grant\":\"" + secret(2) + "\"}").getBytes(StandardCharsets.UTF_8));
    }

    private static BitMatrix draw(String text) throws Exception {
        return new QRCodeWriter().encode(text, BarcodeFormat.QR_CODE, 1, 1, Map.of(EncodeHintType.ERROR_CORRECTION, ErrorCorrectionLevel.M, EncodeHintType.MARGIN, 4));
    }

    /** @param points of the picture for one point of the code; @param lean how much narrower the far side is */
    private static byte[] picture(BitMatrix code, double points, double degrees, double lean, int dark, int bright, int noise, int stride) {
        var random = new Random(3);
        var result = new byte[stride * (HEIGHT - 1) + WIDTH]; // As Android gives it: the last row has no padding.
        double cos = Math.cos(Math.toRadians(degrees)), sin = Math.sin(Math.toRadians(degrees));
        for (int y = 0; y < HEIGHT; y++) for (int x = 0; x < WIDTH; x++) {
            double dx = x - WIDTH / 2.0, dy = y - HEIGHT / 2.0, far = 1 + lean * dy / HEIGHT;
            double u = (dx * cos + dy * sin) / points / far + code.getWidth() / 2.0, v = (dy * cos - dx * sin) / points / far + code.getHeight() / 2.0;
            boolean inside = u >= 0 && v >= 0 && u < code.getWidth() && v < code.getHeight();
            int light = !inside ? (dark + bright) / 2 : code.get((int) u, (int) v) ? dark : bright;
            light += noise == 0 ? 0 : random.nextInt(2 * noise + 1) - noise;
            result[y * stride + x] = (byte) Math.max(0, Math.min(255, light));
        }
        return result;
    }

    private String read(byte[] picture, int stride) { return reader.read(ByteBuffer.wrap(picture), stride, WIDTH, HEIGHT); }

    @Test public void theCodesOfThePageHoweverThePhoneIsHeld() throws Exception {
        for (String origin : new String[]{"https://192.168.0.10:8443", "https://[fd12:3456:789a:bcde:f012:3456:789a:bcde]:8443"}) {
            String text = code(origin);
            assertTrue(origin + " " + text.length(), text.length() >= 218 && text.length() <= 270);
            var code = draw(text);
            for (int degrees : new int[]{0, 90, 180, 270, 10, 45, 200})
                assertEquals(origin + " " + degrees, text, read(picture(code, 5, degrees, 0, 20, 230, 12, WIDTH), WIDTH));
            assertEquals("from the side", text, read(picture(code, 6, 0, 0.25, 20, 230, 12, WIDTH), WIDTH));
            assertEquals("a dim screen", text, read(picture(code, 5, 0, 0, 70, 130, 8, WIDTH), WIDTH));
            assertEquals("light on dark", null, read(picture(code, 5, 0, 0, 230, 20, 0, WIDTH), WIDTH)); // The page always draws it dark on light.
            assertEquals(origin, PairingCode.code(text).origin.uri().toString());
        }
    }

    @Test public void theLongestCodeThatTheEngineMakes() throws Exception {
        String text = "A".repeat(540);
        assertEquals(text, read(picture(draw(text), 5, 0, 0, 20, 230, 8, WIDTH), WIDTH));
    }

    @Test public void rowsWithPaddingAndAShortLastRow() throws Exception {
        String text = code("https://192.168.0.10:8443");
        assertEquals(text, read(picture(draw(text), 5, 0, 0, 20, 230, 0, 1344), 1344));
    }

    @Test public void nothingToRead() {
        assertNull(read(new byte[WIDTH * HEIGHT], WIDTH));
        var noise = new byte[WIDTH * HEIGHT];
        new Random(4).nextBytes(noise);
        assertNull(read(noise, WIDTH));
        Arrays.fill(noise, (byte) 200);
        assertNull(read(noise, WIDTH));
    }

    @Test public void oneAfterTheOther() throws Exception {
        String first = code("https://192.168.0.10:8443"), second = code("https://192.168.0.20:8443");
        assertEquals(first, read(picture(draw(first), 5, 0, 0, 20, 230, 0, WIDTH), WIDTH));
        assertNull(read(new byte[WIDTH * HEIGHT], WIDTH));
        assertEquals(second, read(picture(draw(second), 5, 0, 0, 20, 230, 0, WIDTH), WIDTH));
    }
}
