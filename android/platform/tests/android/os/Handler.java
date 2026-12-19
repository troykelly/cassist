package android.os;

import java.util.concurrent.ConcurrentLinkedQueue;

public final class Handler {
    private final Looper looper;
    private final ConcurrentLinkedQueue<Runnable> queue = new ConcurrentLinkedQueue<>();
    public Handler(Looper looper) { this.looper = looper; }
    public Looper getLooper() { return looper; }
    public boolean post(Runnable work) { return queue.add(work); }
    public void drain() { for (Runnable work; (work = queue.poll()) != null;) looper.run(work); }
}
