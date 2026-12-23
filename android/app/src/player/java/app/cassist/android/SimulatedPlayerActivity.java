package app.cassist.android;

import android.os.Bundle;
import android.view.LayoutInflater;
import android.view.View;
import android.view.ViewGroup;

/**
 * The player screens around a {@link SimulatedPlayer}. A window of its own: it holds only made-up
 * data, so it can be photographed, and the label at its top is there on every screen.
 */
public final class SimulatedPlayerActivity extends MainActivity {
    @Override Home home() { return ((CassistApp) getApplication()).simulation(); }
    @Override boolean secret() { return false; }

    @Override protected void onCreate(Bundle state) {
        boolean lost = state != null && !((CassistApp) getApplication()).simulating();
        super.onCreate(state);
        // Android has ended the app meanwhile, so the simulation is gone. Begin at the start again.
        if (lost) finish();
    }

    @Override protected void onDestroy() {
        if (isFinishing()) ((CassistApp) getApplication()).endSimulation();
        super.onDestroy();
    }

    @Override void place(int layout) {
        super.place(R.layout.simulated);
        LayoutInflater.from(this).inflate(layout, this.<ViewGroup>findViewById(R.id.simulated_content), true);
        // It speaks about a connection, and here is none. The label above says what this is.
        View reach = findViewById(R.id.reach);
        if (reach != null) reach.setVisibility(View.INVISIBLE);
    }

    @Override void options(PairingFile.Pairing pairing) {
        var screen = message("simulation", R.string.simulation_options, R.string.simulation_options_text);
        if (screen != null) screen.primary(R.string.back_to_player, home()::back)
                .other(R.string.simulation_reset, this::reset).other(R.string.simulation_exit, this::finish);
    }

    private void reset() {
        var app = (CassistApp) getApplication();
        app.endSimulation();
        app.simulation(); // A new one is there at once, so onCreate() does not take it for lost.
        recreate();
    }
}
