package app.cassist.android;

import android.app.Application;
import android.os.Handler;
import android.os.Looper;

/** Keeps the state of the app while its window is made again, for example after a rotation. */
public final class CassistApp extends Application {
    private Home home, simulation;

    Home home() {
        if (home == null) home = new Home(this);
        return home;
    }

    /** Knows nothing of {@link #home}, and the other way round. */
    Home simulation() {
        if (simulation == null) {
            var handler = new Handler(Looper.getMainLooper());
            simulation = SimulatedPlayer.home(Home.around(handler), handler::post);
        }
        return simulation;
    }

    boolean simulating() { return simulation != null; }
    void endSimulation() { simulation = null; }
}
