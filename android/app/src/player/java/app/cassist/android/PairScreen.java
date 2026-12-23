package app.cassist.android;

import android.graphics.Rect;
import android.text.Editable;
import android.text.TextWatcher;
import android.view.View;
import android.view.WindowInsets;
import android.widget.Button;
import android.widget.EditText;
import android.widget.TextView;
import java.util.function.Consumer;

/** The two fields that prove which player is meant. */
final class PairScreen {
    private final Home home;
    private final View root;
    private final EditText address, code;
    private final TextView addressError, codeError, problem, progress;
    private final Button submit, cancel;
    private PairingFlow.Outcome shown;
    private int keyboard, tries;

    PairScreen(View root, Home home) {
        this.home = home;
        this.root = root;
        address = root.findViewById(R.id.address);
        code = root.findViewById(R.id.code);
        addressError = root.findViewById(R.id.address_error);
        codeError = root.findViewById(R.id.code_error);
        problem = root.findViewById(R.id.problem);
        progress = root.findViewById(R.id.progress);
        submit = root.findViewById(R.id.submit);
        cancel = root.findViewById(R.id.cancel);
        address.setText(home.address);
        code.setText(home.code);
        watch(address, text -> home.address = text);
        watch(code, text -> home.code = text);
        submit.setOnClickListener(v -> home.pair());
        cancel.setOnClickListener(v -> home.back());
        // The keyboard comes a moment after the focus, as padding of the scrolling form.
        var form = root.findViewById(R.id.form);
        form.addOnLayoutChangeListener((v, l, t, r, b, ol, ot, or, ob) -> {
            if (v.getPaddingBottom() == keyboard) return;
            keyboard = v.getPaddingBottom();
            reveal(code.hasFocus() ? code : address);
        });
        // While the keyboard stays open, only the focus moves.
        View.OnFocusChangeListener moved = (field, has) -> {
            var insets = field.getRootWindowInsets();
            if (has && insets != null && insets.isVisible(WindowInsets.Type.ime())) reveal(field);
        };
        address.setOnFocusChangeListener(moved);
        code.setOnFocusChangeListener(moved);
        code.setOnEditorActionListener((v, action, event) -> { if (submit.isEnabled()) home.pair(); return true; });
    }

    private static void watch(EditText field, Consumer<String> changed) {
        field.addTextChangedListener(new TextWatcher() {
            @Override public void beforeTextChanged(CharSequence s, int start, int count, int after) { }
            @Override public void onTextChanged(CharSequence s, int start, int before, int count) { }
            @Override public void afterTextChanged(Editable text) { changed.accept(text.toString()); }
        });
    }

    /** Above the keyboard, the field and the button must be visible together. */
    private void reveal(View field) {
        root.post(() -> {
            if (!field.hasFocus()) return;
            var area = new Rect(0, 0, submit.getWidth(), submit.getHeight());
            submit.requestRectangleOnScreen(area, true);
            field.requestRectangleOnScreen(new Rect(0, 0, field.getWidth(), field.getHeight()), true);
        });
    }

    void show() {
        boolean busy = home.pairing();
        for (var view : new View[]{address, code, submit}) view.setEnabled(!busy);
        submit.setAlpha(busy ? 0.55f : 1f);
        progress.setVisibility(busy ? View.VISIBLE : View.GONE);
        // A code that can still work stays; any other is gone.
        if (!home.code.contentEquals(code.getText())) code.setText(home.code);
        var now = busy ? null : home.problem;
        int where = now == null ? 0 : Texts.pairing(now);
        boolean inAddress = now == PairingFlow.Outcome.INVALID_ADDRESS || now == PairingFlow.Outcome.ADDRESS_MISMATCH;
        boolean inCode = now == PairingFlow.Outcome.INVALID_CODE || now == PairingFlow.Outcome.CODE_REFUSED;
        // The same words again count only as a change, and are spoken, if they were gone.
        if (tries != home.tries) for (var view : new TextView[]{addressError, codeError, problem}) view.setText(null);
        text(addressError, inAddress ? where : 0);
        text(codeError, inCode ? where : 0);
        text(problem, inAddress || inCode ? 0 : where);
        if (now != shown || tries != home.tries) {
            tries = home.tries;
            shown = now;
            if (inAddress) address.requestFocus();
            if (inCode) code.requestFocus();
        }
    }

    private static void text(TextView view, int text) {
        view.setVisibility(text == 0 ? View.GONE : View.VISIBLE);
        if (text != 0) view.setText(text);
    }
}
