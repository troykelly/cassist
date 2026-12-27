package app.cassist.android;

import android.view.LayoutInflater;
import android.view.View;
import android.view.ViewGroup;
import android.widget.Button;
import android.widget.TextView;

/** A heading, a text and buttons: for everything that is neither the player nor a form. */
final class MessageScreen {
    private final View root;
    private final ViewGroup actions;

    MessageScreen(View root, int title, CharSequence text) {
        this.root = root;
        actions = root.findViewById(R.id.actions);
        root.<TextView>findViewById(R.id.title).setText(title);
        root.<TextView>findViewById(R.id.text).setText(text);
    }

    MessageScreen primary(int label, Runnable action) { return add(R.layout.button_primary, label, action); }
    MessageScreen other(int label, Runnable action) { return add(R.layout.button_row, label, action); }

    private MessageScreen add(int layout, int label, Runnable action) {
        var button = (Button) LayoutInflater.from(root.getContext()).inflate(layout, actions, false);
        button.setText(label);
        button.setOnClickListener(v -> action.run());
        actions.addView(button);
        return this;
    }
}
