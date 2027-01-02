package app.cassist.android;

import java.util.ArrayDeque;
import java.util.function.Consumer;

/** One legacy NSD resolve at a time, on the discovery handler. */
final class NearbyResolves<T> {
    interface Ask<T> { void resolve(T service, Consumer<Runnable> answered); }

    private record Question<T>(String name, T service) { }

    private final ArrayDeque<Question<T>> waiting = new ArrayDeque<>();
    private final Ask<T> ask;
    private Question<T> active;
    private boolean lost;

    NearbyResolves(Ask<T> ask) { this.ask = ask; }

    void found(String name, T service) {
        if (waiting.size() >= Nearby.MOST) return;
        waiting.add(new Question<>(name, service));
        next();
    }

    void lost(String name) {
        waiting.removeIf(one -> name.equals(one.name()));
        if (active != null && name.equals(active.name())) lost = true;
    }

    void end() {
        active = null;
        waiting.clear();
    }

    private void next() {
        if (active != null || waiting.isEmpty()) return;
        var question = active = waiting.remove();
        lost = false;
        ask.resolve(question.service(), publish -> {
            if (active != question) return;
            active = null;
            if (!lost) publish.run();
            next();
        });
    }
}
