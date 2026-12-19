package android.os;

public final class Looper {
    private static final ThreadLocal<Looper> CURRENT = new ThreadLocal<>();
    public static Looper myLooper() { return CURRENT.get(); }
    public void run(Runnable action) {
        Looper before = CURRENT.get();
        CURRENT.set(this);
        try { action.run(); }
        finally { if (before == null) CURRENT.remove(); else CURRENT.set(before); }
    }
}
