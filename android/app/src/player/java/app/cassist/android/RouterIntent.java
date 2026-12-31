package app.cassist.android;

import java.util.Collections;
import java.util.Map;
import java.util.Set;

/** Local-only scope of a router wish, captured at the tap, never reconstructed on reconnect. */
record RouterIntent(Scope scope, boolean silences, Scope makesSound) {
    record Scope(Set<String> players, Set<String> rooms) {
        static final Scope NONE = new Scope(Set.of(), Set.of());

        Scope {
            players = ids(players);
            rooms = ids(rooms);
        }

        private static Set<String> ids(Set<String> ids) {
            var copy = Set.copyOf(ids);
            for (String id : copy) if (!id(id)) throw new IllegalArgumentException("Missing router target");
            return copy;
        }

        boolean overlaps(Scope other) {
            return !Collections.disjoint(players, other.players) || !Collections.disjoint(rooms, other.rooms);
        }

        boolean covers(Scope other) { return players.containsAll(other.players) && rooms.containsAll(other.rooms); }
    }

    RouterIntent(Scope scope, boolean silences, Scope makesSound) {
        if (scope == null || makesSound == null) throw new IllegalArgumentException("Invalid router intent");
        if (!scope.covers(makesSound)) throw new IllegalArgumentException("Invalid router intent");
        if (silences && !makesSound.equals(Scope.NONE)) throw new IllegalArgumentException("Invalid router intent");
        this.scope = scope;
        this.silences = silences;
        this.makesSound = makesSound;
    }

    boolean overtakenBy(RouterIntent newer) {
        return scope.overlaps(silences ? newer.makesSound : newer.scope);
    }

    /** The caller supplies the full affected graph, including the directly named target and known group members. */
    static RouterIntent direct(String operation, Map<String, Object> body, Scope scope) {
        if (scope == null) throw new IllegalArgumentException("Missing router scope");
        if (body.containsKey("check") || body.containsKey("ask")) return null;
        if (operation.equals("transport")) {
            Object actionValue = body.get("action");
            if (!(actionValue instanceof String)) return null;
            String action = (String) actionValue;
            boolean input = body.containsKey("input"), output = body.containsKey("output");
            if (input == output) return null;
            Object selectedTarget = body.get(input ? "input" : "output");
            if (!(selectedTarget instanceof String)) return null;
            String target = (String) selectedTarget;
            if (!id(target)) return null;
            Set<String> allowedTargets = input ? scope.players : scope.rooms;
            boolean targetInScope = allowedTargets.contains(target);
            if (!targetInScope) throw new IllegalArgumentException("Target outside scope");
            return switch (action) {
                case "stop", "pause", "cancel_preparing" -> new RouterIntent(scope, true, Scope.NONE);
                case "play", "resume", "next", "previous", "seek", "start_now" -> new RouterIntent(scope, false, scope);
                case "repeat", "shuffle", "sleep" -> new RouterIntent(scope, false, Scope.NONE);
                default -> null;
            };
        }
        if (operation.equals("output")) {
            Object targetValue = body.get("id");
            if (!(targetValue instanceof String)) return null;
            String target = (String) targetValue;
            if (!id(target)) return null;
            if (!scope.rooms.contains(target)) throw new IllegalArgumentException("Output outside scope");
            if (body.containsKey("correctionMs")) {
                int correction = integer(body.get("correctionMs"));
                if (body.containsKey("percent") || correction < -10000 || correction > 10000)
                    throw new IllegalArgumentException("Invalid output correction");
                return new RouterIntent(scope, false, Scope.NONE);
            }
            int level = percent(body.get("percent"));
            if (level < 0) throw new IllegalArgumentException("Invalid volume");
            boolean onlyDown = body.containsKey("onlyDown");
            boolean up = !onlyDown && stepUp(body, target, scope, level);
            return new RouterIntent(scope, false, up ? scope : Scope.NONE);
        }
        return null;
    }

    private static boolean stepUp(Map<String, Object> body, String target, Scope scope, int level) {
        Object fromValue = body.get("from");
        if (!(fromValue instanceof Map<?, ?>)) return false;
        Map<?, ?> from = (Map<?, ?>) fromValue;
        boolean fromEmpty = from.isEmpty();
        if (fromEmpty) return false;
        Object expectValue = body.get("expect");
        if (!(expectValue instanceof Map<?, ?>)) return false;
        Map<?, ?> expect = (Map<?, ?>) expectValue;
        if (!expect.containsKey(target)) return false;
        for (var entry : expect.entrySet()) {
            if (!(entry.getKey() instanceof String)) return false;
            String key = (String) entry.getKey();
            if (!id(key)) return false;
            if (!(entry.getValue() instanceof String)) return false;
            String revision = (String) entry.getValue();
            if (!id(revision)) return false;
        }
        int loudest = -1;
        for (var entry : from.entrySet()) {
            int was = percent(entry.getValue());
            if (was < 0) return false;
            if (!scope.rooms.contains(entry.getKey())) return false;
            if (!expect.containsKey(entry.getKey())) return false;
            loudest = Math.max(loudest, was);
        }
        return level > loudest;
    }

    private static boolean id(String id) {
        if (id.isBlank()) return false;
        return !id.startsWith("ref:");
    }

    private static int percent(Object value) {
        int number = integer(value);
        return number >= 0 && number <= 100 ? number : -1;
    }

    private static int integer(Object value) {
        if (value instanceof Integer) return ((Integer) value).intValue();
        if (value instanceof Long) {
            Long number = (Long) value;
            if (number >= Integer.MIN_VALUE && number <= Integer.MAX_VALUE) return number.intValue();
            return Integer.MIN_VALUE;
        }
        if (value instanceof WatchJson.Num) {
            WatchJson.Num number = (WatchJson.Num) value;
            try { return Integer.parseInt(number.token()); }
            catch (NumberFormatException bad) { throw new IllegalArgumentException("Expected a router integer", bad); }
        }
        return Integer.MIN_VALUE;
    }
}
