package app.cassist.android;

import java.util.ArrayDeque;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.atomic.AtomicInteger;

public final class SelectionEventsTest {
    private SelectionEventsTest() {}

    private static final class Lane implements SelectionEvents.Dispatcher {
        final ArrayDeque<Runnable> queued = new ArrayDeque<>();
        boolean refuse;
        @Override public boolean post(Runnable work) {
            check(queued.isEmpty());
            if (refuse) return false;
            queued.add(work);
            return true;
        }
        void run() { queued.remove().run(); }
    }

    public static void main(String[] args) {
        var lane = new Lane();
        var failures = new AtomicInteger();
        var events = new SelectionEvents(lane, failures::incrementAndGet);
        var state = new AtomicInteger();
        List<Integer> first = new ArrayList<>(), second = new ArrayList<>();
        var old = events.attach(() -> first.add(state.get()));
        check(old != null && events.attach(() -> second.add(state.get())) == null);
        events.kick();
        for (int i = 1; i <= 10_000; i++) {
            state.set(i);
            events.changed();
            events.kick();
        }
        check(lane.queued.size() == 1 && first.isEmpty());
        lane.run();
        check(first.equals(List.of(10_000)) && lane.queued.isEmpty());
        state.set(10_001);
        events.changed();
        events.kick();
        events.detach(old);
        state.set(42);
        var next = events.attach(() -> second.add(state.get()));
        events.detach(old); // stale token cannot detach replacement
        events.kick();
        lane.run(); // stale task does not deliver to new consumer
        check(first.size() == 1 && second.isEmpty() && lane.queued.size() == 1);
        lane.run();
        check(second.equals(List.of(42)) && lane.queued.isEmpty());
        events.detach(next);
        var token = new SelectionEvents.Subscription[1];
        token[0] = events.attach(() -> {
            events.changed();
            events.kick();
            events.detach(token[0]);
        });
        events.kick();
        lane.run();
        check(lane.queued.isEmpty());
        events.attach(() -> second.add(state.get()));
        events.kick();
        events.close();
        lane.run();
        check(second.equals(List.of(42)) && events.attach(() -> second.add(state.get())) == null);
        check(failures.get() == 0);

        var refusedLane = new Lane();
        refusedLane.refuse = true;
        var refused = new SelectionEvents(refusedLane, failures::incrementAndGet);
        refused.attach(() -> first.add(state.get()));
        refused.kick(); refused.kick();
        check(failures.get() == 1 && refused.attach(() -> first.add(state.get())) == null);
        var thrown = new SelectionEvents(work -> { throw new IllegalStateException(); }, failures::incrementAndGet);
        thrown.attach(() -> first.add(state.get())); thrown.kick();
        check(failures.get() == 2);
        var badConsumer = new SelectionEvents(lane, failures::incrementAndGet);
        badConsumer.attach(() -> { throw new IllegalStateException(); });
        badConsumer.kick(); lane.run();
        check(failures.get() == 3 && badConsumer.attach(() -> first.add(state.get())) == null && lane.queued.isEmpty());
        var guard = new QueueCommand.Guard();
        var lease = new Object();
        var fresh = new Object();
        check(guard.writeState() == QueueCommand.WriteState.CLEAR && guard.claim(lease));
        check(guard.writeState() == QueueCommand.WriteState.PENDING);
        guard.settle(lease, false);
        check(guard.writeState() == QueueCommand.WriteState.CLEAR && guard.claim(lease));
        guard.settle(lease, true);
        check(guard.writeState() == QueueCommand.WriteState.UNCERTAIN && !guard.claim(fresh));
        guard.initial(fresh);
        check(!guard.acknowledge(lease) && guard.acknowledge(fresh));
        check(guard.writeState() == QueueCommand.WriteState.CLEAR);
        System.out.println("Selection observer coalescing, detachment, refusal and ambiguity state passed");
    }

    private static void check(boolean condition) {
        if (!condition) throw new AssertionError("Selection event invariant failed");
    }
}
