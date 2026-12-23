package app.cassist.android;

import android.app.Activity;
import android.os.Bundle;

/** The app's only window. It opens no connection yet. */
public final class MainActivity extends Activity {
    @Override protected void onCreate(Bundle state) {
        super.onCreate(state);
        setContentView(R.layout.start);
    }
}
