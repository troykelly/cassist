package app.cassist.android;

import android.os.Bundle;
import android.view.LayoutInflater;
import android.view.View;
import android.view.ViewGroup;
import android.widget.TextView;

/**
 * The player screens around a {@link SimulatedPlayer}. A window of its own: it holds only made-up
 * data, so it can be photographed, and the label at its top is there on every screen.
 */
public final class SimulatedPlayerActivity extends MainActivity {
    private Home mine;

    private CassistApp app() { return (CassistApp) getApplication(); }
    @Override Home home() { return mine; }
    @Override boolean secret() { return false; }

    @Override protected void onCreate(Bundle state) {
        // Android has ended the app meanwhile, so the simulation is gone. Begin at the start again.
        boolean lost = state != null && !app().simulating();
        // An older window can end later than this one begins. So a new window never takes over.
        mine = state == null ? app().newSimulation() : app().simulation();
        super.onCreate(state);
        if (lost) finish();
    }

    @Override protected void onDestroy() {
        if (isFinishing()) app().endSimulation(mine);
        super.onDestroy();
    }

    @Override void place(int layout) {
        super.place(R.layout.simulated);
        LayoutInflater.from(this).inflate(layout, this.<ViewGroup>findViewById(R.id.simulated_content), true);
        header(findViewById(R.id.simulated_content));
    }

    /**
     * "LAN only" speaks about a connection, and here is none. The label above says what this is. A low
     * window needs its height for the buttons, so there the name of the app makes room for the label.
     */
    @Override void header(View root) {
        View reach = root.findViewById(R.id.reach), header = root.findViewById(R.id.header), options = root.findViewById(R.id.options);
        if (reach != null) reach.setVisibility(View.INVISIBLE);
        if (header != null && getResources().getConfiguration().screenHeightDp < 480) {
            header.setVisibility(View.GONE);
            // The heading keeps its distance from what is above it. Without the first line that is the label.
            var page = (ViewGroup) header.getParent();
            page.setPadding(page.getPaddingLeft(), 0, page.getPaddingRight(), page.getPaddingBottom());
        }
        if (options instanceof TextView button) button.setText(R.string.simulation_options);
    }

    @Override void options(PairingFile.Pairing pairing) {
        var screen = message("simulation", R.string.simulation_options, R.string.simulation_options_text);
        if (screen != null) screen.primary(R.string.back_to_player, home()::back)
                .other(R.string.simulation_reset, this::reset).other(R.string.simulation_exit, this::finish);
    }

    private void reset() {
        mine.hide(this, false); // Its connection and timers end now, and not with the new window.
        app().newSimulation(); // It is there at once, so onCreate() does not take it for lost.
        recreate();
    }
}
