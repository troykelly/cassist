package app.cassist.android;

import android.app.Dialog;
import android.content.Context;
import android.view.Gravity;
import android.view.LayoutInflater;
import android.view.View;
import android.view.ViewGroup;
import android.view.Window;
import android.view.WindowManager;
import android.widget.Button;
import android.widget.TextView;

/** What rises from below: a heading, a text and buttons. Back, or a tap beside it, is the way out that changes nothing. */
final class Sheet {
    private final Dialog dialog;
    private final View root;
    private final ViewGroup actions;
    /** What opened it. The focus goes back there. */
    private final View from;

    /** @param out what closing it without a choice does */
    Sheet(Context context, View from, CharSequence title, CharSequence text, Runnable out) {
        this.from = from;
        dialog = new Dialog(context, R.style.Theme_Cassist_Sheet);
        root = LayoutInflater.from(context).inflate(R.layout.sheet, new android.widget.FrameLayout(context), false);
        actions = root.findViewById(R.id.sheet_actions);
        root.<TextView>findViewById(R.id.sheet_title).setText(title);
        root.<TextView>findViewById(R.id.sheet_text).setText(text);
        dialog.setContentView(root);
        dialog.setTitle(title);
        dialog.setOnCancelListener(any -> out.run());
        var window = dialog.getWindow();
        window.setGravity(Gravity.BOTTOM);
        float dp = context.getResources().getDisplayMetrics().density;
        int width = context.getResources().getDisplayMetrics().widthPixels;
        window.setLayout(Math.min(width, (int) (560 * dp)), WindowManager.LayoutParams.WRAP_CONTENT);
    }

    Sheet primary(CharSequence label, Runnable action) { return add(R.layout.pill_primary, label, action); }
    Sheet other(CharSequence label, Runnable action) { return add(R.layout.pill_outline, label, action); }
    /** Nothing changes. */
    Sheet out(CharSequence label) { return add(R.layout.pill_quiet, label, dialog::cancel); }

    private Sheet add(int layout, CharSequence label, Runnable action) {
        var button = (Button) LayoutInflater.from(root.getContext()).inflate(layout, actions, false);
        button.setText(label);
        button.setOnClickListener(v -> action.run());
        actions.addView(button);
        return this;
    }

    /** @param secret nobody may take a picture of it either */
    Sheet show(boolean secret) {
        Window window = dialog.getWindow();
        if (secret) window.addFlags(WindowManager.LayoutParams.FLAG_SECURE);
        dialog.show();
        return this;
    }

    View view() { return root; }

    void close() {
        dialog.setOnCancelListener(null);
        dialog.dismiss();
        if (from != null && from.isShown()) from.requestFocus();
    }
}
