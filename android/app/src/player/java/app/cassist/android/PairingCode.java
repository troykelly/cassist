package app.cassist.android;

import java.io.IOException;
import java.net.URI;
import java.nio.ByteBuffer;
import java.nio.charset.StandardCharsets;
import java.util.Base64;
import java.util.Locale;

/**
 * The address and the code that <code>cassist-engine player pair</code> prints.
 *
 * <p>Both are checked in full before anything is sent. No error holds a part of
 * the input, because the code is a secret for as long as it works.
 */
final class PairingCode {
    enum Problem { ADDRESS, CODE, MISMATCH }

    static final class Invalid extends Exception {
        private static final long serialVersionUID = 1L;
        final Problem problem;
        private Invalid(Problem problem) { super("Invalid pairing input: " + problem); this.problem = problem; }
    }

    // PairingClient accepts at most this many bytes.
    private static final int ENVELOPE_LIMIT = 1024;
    private static final int CODE_LIMIT = (ENVELOPE_LIMIT * 8 + 5) / 6;
    // Room for line breaks from a terminal, but not for an unbounded paste.
    private static final int PASTE_LIMIT = 4 * CODE_LIMIT;
    private static final int ADDRESS_LIMIT = 300;

    /** For {@link PairingClient#redeemTrustedEnvelope}. */
    final byte[] envelope;
    final LocalOrigin origin;
    final String pin;
    /** For {@link PairingFile#beginAttempt}. */
    final String mark;

    private PairingCode(byte[] envelope, LocalOrigin origin, String pin, String mark) {
        this.envelope = envelope;
        this.origin = origin;
        this.pin = pin;
        this.mark = mark;
    }

    /** The address must be the one in the code, so that a mistake in either is found here. */
    static PairingCode read(String address, String code) throws Invalid {
        LocalOrigin typed = address(address);
        PairingCode result = code(code);
        if (!typed.uri().equals(result.origin.uri())) throw new Invalid(Problem.MISMATCH);
        return result;
    }

    /** Accepts what the player prints, also without the scheme or with a capital letter. */
    static LocalOrigin address(String typed) throws Invalid {
        if (typed.length() > ADDRESS_LIMIT) throw new Invalid(Problem.ADDRESS);
        String text = withoutSpaces(typed).toLowerCase(Locale.ROOT);
        if (text.endsWith("/")) text = text.substring(0, text.length() - 1);
        if (!text.contains("://")) text = "https://" + text;
        try {
            return LocalOrigin.parse(URI.create(text));
        } catch (IllegalArgumentException invalid) {
            throw new Invalid(Problem.ADDRESS); // Without the cause, which quotes the input.
        }
    }

    static PairingCode code(String pasted) throws Invalid {
        if (pasted.length() > PASTE_LIMIT) throw new Invalid(Problem.CODE);
        String text = withoutSpaces(pasted);
        if (text.isEmpty() || text.length() > CODE_LIMIT) throw new Invalid(Problem.CODE);
        try {
            byte[] envelope = Base64.getUrlDecoder().decode(text);
            // The decoder also takes padding and stray bits in the last letter.
            if (!Base64.getUrlEncoder().withoutPadding().encodeToString(envelope).equals(text))
                throw new Invalid(Problem.CODE);
            var body = WatchJson.parse(StandardCharsets.UTF_8.newDecoder().decode(ByteBuffer.wrap(envelope)).toString());
            WatchJson.fields(body, "version", "origin", "spkiSha256", "grant");
            WatchJson.number(body.get("version"), 1, 1);
            String grant = WatchJson.string(body.get("grant"), PairingClient.SECRET);
            return new PairingCode(envelope,
                    LocalOrigin.parse(URI.create(WatchJson.string(body.get("origin"), "https://[a-z0-9.\\[\\]:-]+"))),
                    WatchJson.string(body.get("spkiSha256"), PairingClient.SECRET), PairingFile.grantHash(grant));
        } catch (IOException | IllegalArgumentException invalid) {
            throw new Invalid(Problem.CODE);
        }
    }

    private static String withoutSpaces(String text) {
        var result = new StringBuilder(text.length());
        for (int i = 0; i < text.length(); i++) {
            char c = text.charAt(i);
            if (!Character.isWhitespace(c) && !Character.isSpaceChar(c)) result.append(c);
        }
        return result.toString();
    }
}
