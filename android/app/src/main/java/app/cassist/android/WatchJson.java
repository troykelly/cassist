package app.cassist.android;

import java.io.IOException;
import java.nio.charset.StandardCharsets;
import java.util.ArrayList;
import java.util.LinkedHashMap;
import java.util.List;
import java.util.Map;

/** Closed envelope parser with strict JSON grammar, duplicate keys and bounded depth/nodes. */
final class WatchJson {
    record Num(String token) {}
    /** A home with 200 outputs, sent whole, has about 2,300 values. The size of the message bounds the memory. */
    private static final int MAX_NODES = 8192;
    private final String text;
    private int at, nodes;
    private WatchJson(String text) { this.text = text; }

    static Map<String, Object> parse(String text) throws IOException {
        if (text == null || text.length() > WatchSocket.MAX_INPUT) throw bad();
        WatchJson parser = new WatchJson(text);
        Object value = parser.value(1);
        parser.space();
        if (parser.at != text.length()) throw bad();
        Map<String, Object> envelope = obj(value);
        return envelope;
    }

    private Object value(int depth) throws IOException {
        if (depth > 32 || ++nodes > MAX_NODES) throw bad();
        space();
        if (at == text.length()) throw bad();
        char c = text.charAt(at);
        if (c == '{') {
            at++; Map<String, Object> result = new LinkedHashMap<>();
            if (take('}')) return result;
            do {
                space(); String key = string();
                if (!take(':') || result.containsKey(key)) throw bad();
                space(); int start = at;
                Object value = value(depth + 1);
                if (depth == 1 && key.equals("body") && text.substring(start, at).getBytes(StandardCharsets.UTF_8).length > 65536)
                    throw bad();
                result.put(key, value);
            } while (take(','));
            if (!take('}')) throw bad();
            return result;
        }
        if (c == '[') {
            at++; List<Object> result = new ArrayList<>();
            if (take(']')) return result;
            do { result.add(value(depth + 1)); } while (take(','));
            if (!take(']')) throw bad();
            return result;
        }
        if (c == '"') return string();
        for (String literal : new String[]{"true", "false", "null"}) {
            if (text.startsWith(literal, at)) { at += literal.length(); return literal.equals("null") ? null : Boolean.valueOf(literal); }
        }
        int start = at;
        if (c == '-') at++;
        if (at < text.length() && text.charAt(at) == '0') at++;
        else digits();
        if (at < text.length() && text.charAt(at) == '.') { at++; digits(); }
        if (at < text.length() && (text.charAt(at) == 'e' || text.charAt(at) == 'E')) {
            at++;
            if (at < text.length() && (text.charAt(at) == '+' || text.charAt(at) == '-')) at++;
            digits();
        }
        if (at - start > 64) throw bad();
        return new Num(text.substring(start, at));
    }

    private void digits() throws IOException {
        int start = at;
        while (at < text.length() && text.charAt(at) >= '0' && text.charAt(at) <= '9') at++;
        if (at == start) throw bad();
    }

    private String string() throws IOException {
        if (at >= text.length() || text.charAt(at++) != '"') throw bad();
        StringBuilder out = new StringBuilder();
        while (at < text.length()) {
            char c = text.charAt(at++);
            if (c == '"') {
                for (int i = 0; i < out.length(); i++) {
                    char item = out.charAt(i);
                    if (Character.isHighSurrogate(item)) {
                        if (++i >= out.length() || !Character.isLowSurrogate(out.charAt(i))) throw bad();
                    } else if (Character.isLowSurrogate(item)) throw bad();
                }
                return out.toString();
            }
            if (c < 32) throw bad();
            if (c == '\\') {
                if (at >= text.length()) throw bad();
                c = text.charAt(at++);
                switch (c) {
                    case '"', '\\', '/' -> { }
                    case 'b' -> c = '\b'; case 'f' -> c = '\f'; case 'n' -> c = '\n'; case 'r' -> c = '\r'; case 't' -> c = '\t';
                    case 'u' -> {
                        if (at + 4 > text.length()) throw bad();
                        String raw = text.substring(at, at + 4);
                        if (!raw.matches("[0-9A-Fa-f]{4}")) throw bad();
                        c = (char) Integer.parseInt(raw, 16); at += 4;
                    }
                    default -> throw bad();
                }
            }
            out.append(c);
        }
        throw bad();
    }

    private boolean take(char c) { space(); if (at >= text.length() || text.charAt(at) != c) return false; at++; return true; }
    private void space() { while (at < text.length() && " \t\r\n".indexOf(text.charAt(at)) >= 0) at++; }
    static IOException bad() { return new java.net.ProtocolException("Invalid watch message"); }
    @SuppressWarnings("unchecked") static Map<String, Object> obj(Object value) throws IOException {
        if (!(value instanceof Map<?, ?>)) throw bad(); return (Map<String, Object>) value;
    }
    static List<?> list(Object value, int max) throws IOException {
        if (!(value instanceof List<?> values) || values.size() > max) throw bad(); return values;
    }
    static String string(Object value, String pattern) throws IOException {
        if (!(value instanceof String s) || !s.matches(pattern)) throw bad(); return s;
    }
    static long number(Object value, long min, long max) throws IOException {
        if (!(value instanceof Num n) || !n.token.matches("0|[1-9][0-9]{0,18}")) throw bad();
        try { long v = Long.parseLong(n.token); if (v < min || v > max) throw bad(); return v; }
        catch (NumberFormatException bad) { throw bad(); }
    }
    static void fields(Map<String, Object> value, String... keys) throws IOException {
        if (value.size() != keys.length) throw bad();
        for (String key : keys) if (!value.containsKey(key)) throw bad();
    }
}
