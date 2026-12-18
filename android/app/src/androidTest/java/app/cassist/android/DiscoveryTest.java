package app.cassist.android;

import static org.junit.Assert.assertEquals;
import static org.junit.Assert.assertFalse;
import static org.junit.Assert.assertTrue;

import android.view.View;
import android.view.ViewGroup;
import android.widget.TextView;
import androidx.test.core.app.ActivityScenario;
import org.junit.Test;

public class DiscoveryTest {
    @Test public void discoveryFailureIsNotAnEmptySuccessfulSearch() {
        try (ActivityScenario<MainActivity> scenario = ActivityScenario.launch(MainActivity.class)) {
            scenario.onActivity(activity -> {
                activity.discoveryFailure(false);
                View root = activity.findViewById(android.R.id.content);
                assertEquals("Cassist", activity.getApplicationInfo().loadLabel(activity.getPackageManager()).toString());
                assertTrue(has(root, "Cassist"));
                assertTrue(has(root, "Nearby search unavailable"));
                assertFalse(has(root, "No engines found nearby"));
                assertTrue(has(root, "Enter engine address"));
            });
        }
    }

    private static boolean has(View view, String value) {
        if (view instanceof TextView && value.contentEquals(((TextView) view).getText())) return true;
        if (view instanceof ViewGroup group) {
            for (int index = 0; index < group.getChildCount(); index++) if (has(group.getChildAt(index), value)) return true;
        }
        return false;
    }
}
