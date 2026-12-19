package app.cassist.android;

import java.lang.ref.WeakReference;
import java.util.Objects;

/** Latest-state mailbox. Attach, detach, drain and explicit close share one serial lane. */
final class SelectionEvents {
    interface Dispatcher {
        /** Enqueue, never run inline. False or a runtime exception means refusal. */
        boolean post(Runnable work);
    }

    static final class Subscription { private Subscription() {} }
    private record Delivery(WeakReference<SelectionEvents> mailbox, Subscription ticket)
            implements Runnable {
        @Override public void run() {
            var target = mailbox.get();
            if (target != null) target.drain(ticket);
        }
    }

    private final WeakReference<SelectionEvents> self = new WeakReference<>(this);
    private Dispatcher dispatcher;
    private Runnable failed;
    private Subscription subscription;
    private Runnable consumer;
    private boolean dirty;
    private boolean scheduled;

    SelectionEvents(Dispatcher dispatcher, Runnable failed) {
        this.dispatcher = Objects.requireNonNull(dispatcher);
        this.failed = Objects.requireNonNull(failed);
    }

    synchronized Subscription attach(Runnable listener) {
        Objects.requireNonNull(listener);
        if (dispatcher == null || subscription != null) return null;
        subscription = new Subscription();
        consumer = listener;
        dirty = true;
        return subscription;
    }

    synchronized void detach(Subscription expected) {
        if (expected != null && expected == subscription) {
            subscription = null;
            consumer = null;
            dirty = false;
        }
    }

    /** Signal under the producer lock if needed. Kick only after releasing it. */
    synchronized void changed() {
        dirty = subscription != null;
    }

    void kick() {
        final Subscription ticket;
        final Dispatcher target;
        synchronized (this) {
            if (!dirty || scheduled) return;
            ticket = subscription;
            target = dispatcher;
            scheduled = true;
        }
        try {
            if (target.post(new Delivery(self, ticket))) return;
        } catch (RuntimeException ignored) {
            // Do not leak platform or consumer failure text into the socket owner.
        }
        fail();
    }

    private void drain(Subscription ticket) {
        Runnable listener = null;
        synchronized (this) {
            if (dirty && subscription == ticket) {
                listener = consumer;
                dirty = false;
            }
        }
        try {
            if (listener != null) listener.run();
        } catch (RuntimeException ignored) {
            fail();
        } finally {
            synchronized (this) { scheduled = false; }
            kick();
        }
    }

    synchronized void close() {
        dispatcher = null;
        failed = null;
        subscription = null;
        consumer = null;
        dirty = false;
    }

    private void fail() {
        final Runnable onFailure;
        synchronized (this) {
            onFailure = failed;
            close();
        }
        if (onFailure != null) onFailure.run();
    }
}
