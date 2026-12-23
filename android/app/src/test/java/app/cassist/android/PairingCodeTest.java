package app.cassist.android;

import static org.junit.Assert.assertArrayEquals;
import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertNull;
import static org.junit.Assert.assertThrows;

import app.cassist.android.PairingCode.Problem;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.Base64;
import org.junit.Test;

/** All values are made up. */
public final class PairingCodeTest {
    private static final String ORIGIN = "https://192.168.1.20:8443";
    private static final String PIN = secret((byte) 'p');
    private static final String GRANT = secret((byte) 'g');

    private static String secret(byte value) {
        byte[] bytes = new byte[32];
        Arrays.fill(bytes, value);
        return Base64.getUrlEncoder().withoutPadding().encodeToString(bytes);
    }

    private static String envelope(String version, String origin, String pin, String grant) {
        return "{\"version\":" + version + ",\"origin\":\"" + origin + "\",\"spkiSha256\":\"" + pin
                + "\",\"grant\":\"" + grant + "\"}";
    }

    private static String encode(String json) {
        return Base64.getUrlEncoder().withoutPadding().encodeToString(json.getBytes(StandardCharsets.UTF_8));
    }

    private static String code() { return encode(envelope("1", ORIGIN, PIN, GRANT)); }

    private static void refused(Problem problem, String address, String code) {
        var error = assertThrows(PairingCode.Invalid.class, () -> PairingCode.read(address, code));
        assertEquals(problem, error.problem);
        assertNull("a cause can quote the input", error.getCause());
        assertEquals("Invalid pairing input: " + problem, error.getMessage());
    }

    @Test public void readsWhatThePlayerPrints() throws Exception {
        var read = PairingCode.read(ORIGIN, code());
        assertEquals("192.168.1.20", read.origin.host());
        assertEquals(8443, read.origin.port());
        assertEquals(PIN, read.pin);
        assertArrayEquals(envelope("1", ORIGIN, PIN, GRANT).getBytes(StandardCharsets.UTF_8), read.envelope);
    }

    @Test public void acceptsHowPeopleTypeAnAddress() throws Exception {
        for (String typed : new String[]{"192.168.1.20:8443", ORIGIN + "/", "  " + ORIGIN + "\n", "Https://192.168.1.20:8443"})
            assertEquals(ORIGIN, PairingCode.read(typed, code()).origin.uri().toString());
        assertEquals("https://music.example:8443", PairingCode.address("Music.example:8443").uri().toString());
    }

    @Test public void joinsACodeThatFillsSeveralLines() throws Exception {
        String code = code();
        String pasted = " " + code.substring(0, 80) + "\r\n" + code.substring(80, 160) + "\u00a0\n  " + code.substring(160) + "\n";
        assertEquals(PIN, PairingCode.read(ORIGIN, pasted).pin);
    }

    @Test public void refusesOtherAddresses() {
        for (String typed : new String[]{"", "http://192.168.1.20:8443", "ftp://192.168.1.20", ORIGIN + "/path", ORIGIN + "?a",
                "https://user@192.168.1.20:8443", "8.8.8.8:8443", "192.168.1.20:0", "192.168.1.20:70000", "192.168.1", "a b://c",
                "1".repeat(301), code()})
            refused(Problem.ADDRESS, typed, code());
    }

    @Test public void refusesACodeThatIsNotComplete() {
        String code = code();
        for (int length = 0; length < code.length(); length++) refused(Problem.CODE, ORIGIN, code.substring(0, length));
        for (String bad : new String[]{code + "=", code + "A", code.replace(code.charAt(5), '+'), ORIGIN, "x".repeat(6000)})
            refused(Problem.CODE, ORIGIN, bad);
    }

    @Test public void refusesStrayBitsAtTheEnd() {
        // One byte less gives a last letter with unused bits; they must be zero.
        String json = envelope("1", ORIGIN, PIN, GRANT);
        while (json.length() % 3 == 0) json += " ";
        String code = encode(json);
        String letters = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
        char last = code.charAt(code.length() - 1);
        refused(Problem.CODE, ORIGIN, code.substring(0, code.length() - 1) + letters.charAt(letters.indexOf(last) + 1));
    }

    @Test public void refusesAnotherContent() {
        for (String json : new String[]{
                envelope("2", ORIGIN, PIN, GRANT), envelope("\"1\"", ORIGIN, PIN, GRANT), envelope("1.0", ORIGIN, PIN, GRANT),
                envelope("1", "http://192.168.1.20:8443", PIN, GRANT), envelope("1", "https://8.8.8.8:8443", PIN, GRANT),
                envelope("1", ORIGIN, "short", GRANT), envelope("1", ORIGIN, PIN, "short"),
                envelope("1", ORIGIN, PIN, GRANT).replace("{", "{\"more\":1,"),
                envelope("1", ORIGIN, PIN, GRANT).replace("{", "{\"version\":1,"),
                "{\"version\":1}", "[]", "null", ""})
            refused(Problem.CODE, ORIGIN, encode(json));
        byte[] invalidUtf8 = {'{', (byte) 0xff, '}'};
        refused(Problem.CODE, ORIGIN, Base64.getUrlEncoder().withoutPadding().encodeToString(invalidUtf8));
    }

    @Test public void refusesTheAddressOfAnotherPlayer() {
        refused(Problem.MISMATCH, "https://192.168.1.21:8443", code());
        refused(Problem.MISMATCH, "https://192.168.1.20:8444", code());
        refused(Problem.MISMATCH, "https://192.168.1.20", code());
    }

    @Test public void showsNoSecretAsText() throws Exception {
        String text = PairingCode.read(ORIGIN, code()).toString();
        assertFalse(text.contains(GRANT) || text.contains(PIN) || text.contains("192.168"));
    }
}
