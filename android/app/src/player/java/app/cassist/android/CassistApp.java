package app.cassist.android;

import android.app.Application;

/** Keeps the state of the app while its window is made again, for example after a rotation. */
public final class CassistApp extends Application {
    private Home home;

    Home home() {
        if (home == null) home = new Home(this);
        return home;
    }
}
