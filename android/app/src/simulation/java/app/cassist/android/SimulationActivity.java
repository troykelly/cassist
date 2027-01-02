package app.cassist.android;

import android.app.Activity;
import android.content.res.ColorStateList;
import android.content.res.Configuration;
import android.graphics.Canvas;
import android.graphics.ColorFilter;
import android.graphics.Insets;
import android.graphics.Paint;
import android.graphics.PixelFormat;
import android.graphics.Rect;
import android.graphics.Typeface;
import android.graphics.drawable.ColorDrawable;
import android.graphics.drawable.Drawable;
import android.graphics.drawable.GradientDrawable;
import android.graphics.drawable.RippleDrawable;
import android.graphics.drawable.StateListDrawable;
import android.os.Bundle;
import android.text.Layout;
import android.text.SpannableString;
import android.text.Spanned;
import android.text.style.ForegroundColorSpan;
import android.text.style.RelativeSizeSpan;
import android.text.style.StyleSpan;
import android.view.Gravity;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.view.WindowManager;
import android.widget.Button;
import android.widget.LinearLayout;
import android.widget.ScrollView;
import android.widget.Space;
import android.widget.TextView;
import android.window.OnBackInvokedCallback;
import android.window.OnBackInvokedDispatcher;
import java.text.BreakIterator;
import java.util.Objects;

/** Public offline simulation. Never receives or opens a live source. */
public final class SimulationActivity extends Activity {
    private enum Screen { CONNECTION, INTRO, SESSIONS, QUEUE, LIBRARY, MUSIC, ALBUM, DETAIL, OPTIONS, RESET, EXIT }
    private enum Treatment { ROW, SELECTED, PRIMARY, FLAT, MOVE, REMOVE }
    private enum Mark { UP, NEXT, PREVIOUS, EMPTY, CHECKED, MOVE_UP, MOVE_DOWN, REMOVE }

    // Only the current Activity's main thread uses this owner; it never holds Views,
    // Intent extras, Android services or live data. Not persisted to a Bundle.
    private static final class Owner {
        Screen screen = Screen.CONNECTION;
        Screen optionFrom = Screen.SESSIONS;
        SimulatedWorkspace workspace;
        SimulatedWorkspace.Snapshot snapshot;
        SimulatedWorkspace.QueueId queueSelection;
        SimulatedWorkspace.Item music, album;
        SimulatedWorkspace.Page page;
        SimulatedWorkspace.PageToken nextPage;
        SimulatedWorkspace.AudioDetail detail;
        int pageNumber = 1;
        String status;
        boolean announce;
        boolean rootExit;
        String focus;
        int scroll;
        int albumScroll;
        String albumFocus;
        int previousPageScroll;
        String previousPageFocus;
        int optionScroll;
        String optionFocus;

        void clear() {
            if (workspace != null) workspace.close();
            workspace = null;
            snapshot = null;
            queueSelection = null;
            music = null;
            album = null;
            page = null;
            nextPage = null;
            detail = null;
            pageNumber = 1;
            status = focus = albumFocus = previousPageFocus = optionFocus = null;
            announce = rootExit = false;
            scroll = albumScroll = previousPageScroll = optionScroll = 0;
            screen = Screen.CONNECTION;
            optionFrom = Screen.SESSIONS;
        }
    }

    private record Palette(int canvas, int panel, int ink, int muted, int edge, int tint,
                           int accent, int primary, int onPrimary) { }
    private static final Palette LIGHT = new Palette(0xfff6f8f4, 0xffffffff, 0xff172322,
            0xff425753, 0xff6a807a, 0xffe1f1ec, 0xff174e43, 0xff215e4d, 0xffffffff);
    private static final Palette DARK = new Palette(0xff101820, 0xff1a2731, 0xfff4f7f4,
            0xffaec2c8, 0xff8499a0, 0xff213a3a, 0xffa6e5d8, 0xffddf78a, 0xff172107);
    private Owner owner;
    private Palette colors;
    private LinearLayout body;
    private ScrollView scroll;
    private TextView heading;
    private View focusTarget;
    private Object renderToken;
    private OnBackInvokedCallback platformBack;
    private final View.AccessibilityDelegate selectionDelegate = new View.AccessibilityDelegate() {
        @Override public void onInitializeAccessibilityNodeInfo(
                View host, android.view.accessibility.AccessibilityNodeInfo info) {
            super.onInitializeAccessibilityNodeInfo(host, info);
            if (host instanceof Button && host.getTag() instanceof String key && key.startsWith("queue:")) {
                info.setClassName("android.widget.RadioButton");
                info.setSelected(false);
                info.setCheckable(true);
                info.setChecked(host.isSelected());
            }
        }
    };

    @Override protected void onCreate(Bundle state) {
        super.onCreate(state);
        Object retained = getLastNonConfigurationInstance();
        owner = retained instanceof Owner prior ? prior : new Owner();
        boolean dark = (getResources().getConfiguration().uiMode & Configuration.UI_MODE_NIGHT_MASK)
                == Configuration.UI_MODE_NIGHT_YES;
        colors = dark ? DARK : LIGHT;
        // The API 36 window draws edge-to-edge; the root paints under both bars.
        getWindow().setDecorFitsSystemWindows(false);
        getWindow().setBackgroundDrawable(new ColorDrawable(navigationBacking()));
        platformBack = this::back;
        getOnBackInvokedDispatcher().registerOnBackInvokedCallback(
                OnBackInvokedDispatcher.PRIORITY_DEFAULT, platformBack);
        render();
    }

    @Override public Object onRetainNonConfigurationInstance() {
        owner.scroll = scroll.getScrollY();
        View focused = getCurrentFocus();
        owner.focus = focused != null && focused.getTag() instanceof String key ? key : null;
        renderToken = null;
        return owner;
    }

    @Override protected void onDestroy() {
        if (platformBack != null) {
            getOnBackInvokedDispatcher().unregisterOnBackInvokedCallback(platformBack);
        }
        // An old Activity must not mutate a retained owner from a queued click.
        renderToken = null;
        scroll = null;
        if (owner != null && !isChangingConfigurations()) owner.clear();
        super.onDestroy();
    }

    @Override public void onBackPressed() { back(); }

    private void back() {
        if (renderToken == null) return;
        switch (owner.screen) {
            case CONNECTION -> finish();
            case INTRO -> go(Screen.CONNECTION, "try");
            case SESSIONS -> {
                owner.optionFrom = Screen.SESSIONS;
                owner.optionScroll = scroll.getScrollY();
                owner.optionFocus = "options";
                owner.rootExit = true;
                go(Screen.EXIT, "keep");
            }
            case QUEUE, LIBRARY -> go(Screen.SESSIONS, owner.screen == Screen.QUEUE ? selectedSessionFocus() : "library");
            case MUSIC -> go(Screen.LIBRARY, "music");
            case ALBUM -> go(Screen.MUSIC, "album");
            case DETAIL -> {
                int y = owner.albumScroll;
                String key = owner.albumFocus;
                show(Screen.ALBUM, key, y);
            }
            case OPTIONS -> returnFromOptions();
            case RESET -> go(Screen.OPTIONS, "reset");
            case EXIT -> {
                if (owner.rootExit) returnFromOptions();
                else go(Screen.OPTIONS, "exit");
            }
        }
    }

    private void go(Screen screen, String focus) { show(screen, focus, 0); }

    private void show(Screen screen, String focus, int position) {
        owner.screen = screen;
        owner.focus = focus;
        owner.scroll = position;
        owner.status = null;
        owner.announce = false;
        render();
    }

    private void start(boolean reset) {
        owner.clear();
        owner = new Owner();
        owner.workspace = new SimulatedWorkspace();
        owner.snapshot = owner.workspace.snapshot();
        owner.screen = Screen.SESSIONS;
        owner.status = reset ? "Simulation reset. The original sample content is back." : null;
        owner.announce = reset;
        render();
    }

    private void options() {
        owner.optionFrom = owner.screen;
        owner.optionScroll = scroll.getScrollY();
        owner.optionFocus = "options";
        go(Screen.OPTIONS, null);
    }

    private void returnFromOptions() {
        owner.rootExit = false;
        show(owner.optionFrom, owner.optionFocus, owner.optionScroll);
    }

    private static LinearLayout column(Activity activity) {
        var layout = new LinearLayout(activity);
        layout.setOrientation(LinearLayout.VERTICAL);
        return layout;
    }

    private int dp(int value) { return Math.round(value * getResources().getDisplayMetrics().density); }

    private LinearLayout.LayoutParams margin(int top, int bottom) {
        var p = new LinearLayout.LayoutParams(-1, -2);
        p.setMargins(0, dp(top), 0, dp(bottom));
        return p;
    }

    private GradientDrawable shape(int fill, int outline) {
        var shape = new GradientDrawable();
        shape.setColor(fill);
        shape.setCornerRadius(dp(13));
        if (outline != 0) shape.setStroke(dp(1), outline);
        return shape;
    }

    private TextView text(String label, int sp, int color, boolean bold) {
        var view = new TextView(this);
        view.setText(label);
        view.setTextSize(sp);
        view.setTextColor(color);
        if (bold) view.setTypeface(android.graphics.Typeface.DEFAULT_BOLD);
        return view;
    }

    private Button control(CharSequence label, String key, Treatment treatment, Runnable action) {
        boolean selected = treatment == Treatment.SELECTED;
        boolean primary = treatment == Treatment.PRIMARY;
        boolean flat = treatment == Treatment.FLAT || treatment == Treatment.REMOVE;
        boolean move = treatment == Treatment.MOVE;
        Button button = move ? new CenteredMoveButton() : new Button(this);
        button.setText(label);
        button.setAllCaps(false);
        button.setTextSize(16);
        int foreground = treatment == Treatment.REMOVE ? (colors == DARK ? 0xffffb5ad : 0xff902a24)
                : primary ? colors.onPrimary() : flat || move ? colors.accent() : colors.ink();
        button.setTextColor(foreground);
        button.setTypeface(label instanceof Spanned ? Typeface.DEFAULT : Typeface.DEFAULT_BOLD);
        button.setMinWidth(dp(48));
        button.setMinimumWidth(dp(48));
        button.setMinHeight(dp(flat || move ? 48 : 52));
        button.setMinimumHeight(dp(flat || move ? 48 : 52));
        button.setSingleLine(false);
        button.setMaxLines(Integer.MAX_VALUE);
        button.setEllipsize(null);
        button.setPadding(dp(14), dp(10), dp(14), dp(10));
        button.setGravity(primary ? Gravity.CENTER : Gravity.START | Gravity.CENTER_VERTICAL);
        if (move) button.setTextAlignment(View.TEXT_ALIGNMENT_VIEW_START);
        button.setStateListAnimator(null);
        int fill = primary ? colors.primary() : selected || move ? colors.tint() : flat ? 0 : colors.panel();
        var bg = new StateListDrawable();
        var focused = shape(fill, 0);
        focused.setStroke(dp(3), primary ? colors.onPrimary() : colors.accent());
        bg.addState(new int[]{android.R.attr.state_focused}, focused);
        var rest = shape(fill, primary || flat ? 0 : colors.edge());
        if (selected) rest.setStroke(dp(2), colors.accent());
        bg.addState(new int[0], rest);
        button.setBackground(new RippleDrawable(ColorStateList.valueOf(0x334e8178), bg,
                shape(0xffffffff, 0)));
        button.setTag(key);
        button.setSelected(selected);
        button.setAccessibilityDelegate(selectionDelegate);
        // Ignore a click from a detached render, including an old accessibility node.
        final Object rendered = renderToken;
        button.setOnClickListener(v -> {
            if (renderToken == rendered && v.isAttachedToWindow()) action.run();
        });
        if (key != null && key.equals(owner.focus)) focusTarget = button;
        return button;
    }

    private final class CenteredMoveButton extends Button {
        CenteredMoveButton() { super(SimulationActivity.this); }

        @Override protected void onDraw(Canvas canvas) {
            Layout label = getLayout();
            if (label == null) {
                super.onDraw(canvas);
                return;
            }
            float widest = 0;
            for (int i = 0; i < label.getLineCount(); i++) widest = Math.max(widest, label.getLineMax(i));
            float slack = Math.max(0, getWidth() - getCompoundPaddingLeft() - getCompoundPaddingRight() - widest);
            // Draw only icon + label at the offset. The native Button's
            // background, focus ring, ripple and hit bounds are unchanged.
            canvas.save();
            canvas.translate((getLayoutDirection() == View.LAYOUT_DIRECTION_RTL ? -slack : slack) / 2, 0);
            super.onDraw(canvas);
            canvas.restore();
        }
    }

    // Decorative compound drawable: part of the native Button, never a second
    // target or accessibility node. Scale independently of wrapping text.
    private Drawable mark(Button owner, Mark kind, int color) {
        var icon = new Drawable() {
            private final Paint paint = new Paint(Paint.ANTI_ALIAS_FLAG);
            @Override public void draw(Canvas canvas) {
                canvas.save();
                canvas.translate(getBounds().left, getBounds().top);
                canvas.scale(getBounds().width() / 24f, getBounds().height() / 24f);
                paint.setColor(color);
                paint.setStyle(Paint.Style.STROKE);
                paint.setStrokeWidth(1.8f);
                paint.setStrokeCap(Paint.Cap.ROUND);
                if (kind == Mark.EMPTY || kind == Mark.CHECKED || kind == Mark.REMOVE) {
                    canvas.drawCircle(12, 12, 8, paint);
                    if (kind == Mark.CHECKED) {
                        canvas.drawLine(8, 12, 11, 15, paint);
                        canvas.drawLine(11, 15, 16, 9, paint);
                    } else if (kind == Mark.REMOVE) canvas.drawLine(8, 12, 16, 12, paint);
                } else {
                    if (kind == Mark.MOVE_UP || kind == Mark.MOVE_DOWN) {
                        canvas.rotate(kind == Mark.MOVE_UP ? 90 : -90, 12, 12);
                    } else {
                        boolean rtl = owner.getLayoutDirection() == View.LAYOUT_DIRECTION_RTL;
                        if (kind == Mark.NEXT ? !rtl : rtl) canvas.scale(-1, 1, 12, 12);
                    }
                    canvas.drawLine(8, 12, 14, 6, paint);
                    canvas.drawLine(8, 12, 14, 18, paint);
                    if (kind != Mark.NEXT && kind != Mark.PREVIOUS) canvas.drawLine(8, 12, 19, 12, paint);
                }
                canvas.restore();
            }
            @Override public void setAlpha(int alpha) { /* Opaque application decoration. */ }
            @Override public void setColorFilter(ColorFilter filter) { paint.setColorFilter(filter); }
            @Override public int getOpacity() { return PixelFormat.TRANSLUCENT; }
        };
        icon.setBounds(0, 0, dp(24), dp(24));
        return icon;
    }

    private void indicator(Button button, Mark kind, int color, boolean trailing) {
        Drawable icon = mark(button, kind, color);
        button.setCompoundDrawablePadding(dp(8));
        button.setCompoundDrawablesRelative(trailing ? null : icon, null, trailing ? icon : null, null);
    }

    private void action(String label, String key, boolean primary, Runnable run) {
        body.addView(control(label, key, primary ? Treatment.PRIMARY : Treatment.ROW, run), margin(0, 10));
    }

    private CharSequence rowLabel(String label, String meta) {
        var value = new SpannableString(label + "\n" + meta);
        int start = label.length() + 1, end = value.length();
        value.setSpan(new StyleSpan(Typeface.BOLD), 0, label.length(), Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
        value.setSpan(new ForegroundColorSpan(colors.muted()), start, end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
        value.setSpan(new RelativeSizeSpan(0.875f), start, end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
        return value;
    }

    private void row(String label, String meta, String key, Runnable run) {
        var button = control(rowLabel(label, meta), key, Treatment.ROW, run);
        indicator(button, Mark.NEXT, colors.accent(), true);
        button.setContentDescription(label + "\n" + meta);
        body.addView(button, margin(0, 10));
    }

    private void quietAction(String label, String key, Runnable run) {
        Button button = control(label, key, Treatment.FLAT, run);
        indicator(button, "previous".equals(key) ? Mark.PREVIOUS : Mark.NEXT, colors.accent(), true);
        body.addView(button, margin(0, 6));
    }

    private void copy(String value) { body.addView(text(value, 16, colors.muted(), false), margin(0, 16)); }

    private void title(String label) {
        heading = text(label, 30, colors.ink(), true);
        heading.setAccessibilityHeading(true);
        heading.setFocusable(true);
        heading.setTag("heading");
        body.addView(heading, margin(0, 14));
    }

    private void notice(String value) {
        TextView note = text(value, 16, colors.accent(), false);
        note.setPadding(dp(14), dp(14), dp(14), dp(14));
        note.setBackground(shape(colors.tint(), 0));
        body.addView(note, margin(0, 14));
    }

    private void resultCaption(String value) {
        var group = new LinearLayout(this);
        group.setGravity(Gravity.CENTER_VERTICAL);
        var rule = new View(this);
        rule.setBackgroundColor(colors.edge());
        group.addView(rule, new LinearLayout.LayoutParams(dp(2), -1));
        var caption = text(value, 16, colors.muted(), false);
        int detail = value.lastIndexOf(" to position ");
        if (detail < 0) detail = value.indexOf(". ") + 1;
        if (detail <= 0) detail = value.length();
        var styled = new SpannableString(value);
        styled.setSpan(new StyleSpan(Typeface.BOLD), 0, detail, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
        styled.setSpan(new ForegroundColorSpan(colors.ink()), 0, detail, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE);
        caption.setText(styled);
        caption.setPaddingRelative(dp(10), dp(4), 0, dp(4));
        group.addView(caption, new LinearLayout.LayoutParams(0, -2, 1));
        body.addView(group, margin(0, 12));
    }

    private String upDestination() {
        return switch (owner.screen) {
            case CONNECTION, SESSIONS, RESET, EXIT -> null;
            case INTRO -> "Connection";
            case QUEUE, LIBRARY -> "Sessions";
            case MUSIC -> "Library";
            case ALBUM -> owner.music.title();
            case DETAIL -> owner.album.title();
            case OPTIONS -> switch (owner.optionFrom) {
                case QUEUE -> "Queue";
                case LIBRARY -> "Library";
                case MUSIC -> owner.music.title();
                case ALBUM -> owner.album.title();
                case DETAIL -> owner.detail.item().title();
                default -> "Sessions";
            };
        };
    }

    private Button toolbarButton(String label, String key, Runnable run) {
        Button button = control(label, key, Treatment.FLAT, run);
        button.setPaddingRelative(dp(10), dp(8), dp(10), dp(8));
        return button;
    }

    private int naturalWidth(View child) {
        int unspecified = View.MeasureSpec.makeMeasureSpec(0, View.MeasureSpec.UNSPECIFIED);
        child.measure(unspecified, unspecified);
        return child.getMeasuredWidth();
    }

    private int navigationBacking() {
        return colors == DARK ? DARK.canvas() : 0xff697873;
    }

    private final class SimulationRoot extends LinearLayout {
        private final Paint backing = new Paint();
        private Insets navigation = Insets.NONE;
        private SimulationHeader header;

        SimulationRoot() {
            super(SimulationActivity.this);
            setOrientation(VERTICAL);
            setBackgroundColor(colors.canvas());
            setWillNotDraw(false);
            backing.setColor(navigationBacking());
        }

        void setNavigationInsets(Insets visible) {
            if (!navigation.equals(visible)) {
                navigation = visible;
                invalidate();
            }
        }

        @Override protected void onMeasure(int widthSpec, int heightSpec) {
            if (header != null) header.safeHeight = Math.max(0,
                    MeasureSpec.getSize(heightSpec) - getPaddingTop() - getPaddingBottom());
            super.onMeasure(widthSpec, heightSpec);
        }

        @Override protected void onDraw(Canvas canvas) {
            super.onDraw(canvas);
            int width = getWidth(), height = getHeight();
            if (navigation.left > 0) canvas.drawRect(0, 0, navigation.left, height, backing);
            if (navigation.top > 0) canvas.drawRect(0, 0, width, navigation.top, backing);
            if (navigation.right > 0) canvas.drawRect(width - navigation.right, 0, width, height, backing);
            if (navigation.bottom > 0) canvas.drawRect(0, height - navigation.bottom, width, height, backing);
        }
    }

    private final class SimulationHeader extends LinearLayout {
        final LinearLayout toolbar = new LinearLayout(SimulationActivity.this);
        final Space gap = new Space(SimulationActivity.this);
        final Space modeGap = new Space(SimulationActivity.this);
        final View leading;
        final Button options;
        final TextView mode;
        final TextView inline;
        final String backLabel;
        int safeHeight;
        int measuredWidth = -1, measuredSafeHeight = -1;

        SimulationHeader(View leading, Button options, TextView mode, String backLabel, boolean landscape) {
            super(SimulationActivity.this);
            this.leading = leading;
            this.options = options;
            this.mode = mode;
            this.backLabel = backLabel;
            setOrientation(VERTICAL);
            toolbar.setGravity(Gravity.CENTER_VERTICAL);
            if (leading != null) toolbar.addView(leading, new LinearLayout.LayoutParams(-2, -2));
            inline = mode == null || !landscape ? null : modeLabel();
            if (inline != null) {
                toolbar.addView(modeGap, new LinearLayout.LayoutParams(leading == null ? 0 : dp(8), 1));
                toolbar.addView(inline, new LinearLayout.LayoutParams(-2, -2));
            }
            toolbar.addView(gap, new LinearLayout.LayoutParams(0, 1, 1));
            if (options != null) {
                var sizing = new LinearLayout.LayoutParams(-2, -2);
                toolbar.addView(options, sizing);
                options.setId(View.generateViewId());
                if (mode != null) mode.setAccessibilityTraversalAfter(options.getId());
                if (inline != null) inline.setAccessibilityTraversalAfter(options.getId());
            }
            addView(toolbar, margin(0, 0));
            if (mode != null) addView(mode, margin(4, 0));
        }

        private void place(int width, boolean inlineMode, boolean iconOnly, boolean stackControls) {
            if (backLabel != null) {
                Button up = (Button) leading;
                String label = iconOnly ? "" : backLabel;
                if (!label.contentEquals(up.getText())) up.setText(label);
                up.setGravity(iconOnly ? Gravity.CENTER : Gravity.START | Gravity.CENTER_VERTICAL);
                up.setCompoundDrawablePadding(iconOnly ? 0 : dp(8));
                if (iconOnly) up.setPaddingRelative(dp(12), dp(8), dp(12), dp(8));
                else up.setPaddingRelative(dp(10), dp(8), dp(10), dp(8));
            }
            int first = leading == null ? 0 : naturalWidth(leading);
            int last = options == null ? 0 : naturalWidth(options);
            int space = options != null && (leading != null || inlineMode) ? dp(8) : 0;
            int between = inlineMode && leading != null ? dp(8) : 0;
            if (inline != null) {
                inline.setVisibility(inlineMode ? VISIBLE : GONE);
                modeGap.setVisibility(inlineMode && leading != null ? VISIBLE : GONE);
                mode.setVisibility(inlineMode ? GONE : VISIBLE);
            }
            boolean stack = !inlineMode && leading != null && options != null
                    && (stackControls || width - last - space < dp(48));
            toolbar.setOrientation(stack ? VERTICAL : HORIZONTAL);
            toolbar.setGravity(stack ? Gravity.START : Gravity.CENTER_VERTICAL);
            var gapSize = (LinearLayout.LayoutParams) gap.getLayoutParams();
            gapSize.width = stack ? 0 : space;
            gapSize.height = stack ? dp(8) : 1;
            gapSize.weight = stack ? 0 : 1;
            gap.setVisibility(options == null ? GONE : VISIBLE);
            int available = Math.max(0, width - Math.min(last, width) - space - between);
            int firstWidth = Math.min(first, stack || options == null && !inlineMode ? width : available);
            if (inlineMode) {
                int modeWidth = naturalWidth(inline);
                if (leading != null && first + modeWidth > available) {
                    // Give both wrapping labels a bounded share; when one
                    // fits naturally, the other gets the remaining room.
                    firstWidth = Math.min(first, Math.max(dp(48), available / 2));
                    if (modeWidth < available - dp(48)) firstWidth = Math.min(first,
                            Math.max(firstWidth, available - modeWidth));
                }
                inline.getLayoutParams().width = Math.min(modeWidth, Math.max(0, available - firstWidth));
            }
            if (leading != null) {
                var p = (LinearLayout.LayoutParams) leading.getLayoutParams();
                p.width = firstWidth;
            }
            if (options != null) {
                var p = (LinearLayout.LayoutParams) options.getLayoutParams();
                p.width = Math.min(last, width);
                p.gravity = stack ? Gravity.END : Gravity.CENTER_VERTICAL;
            }
            toolbar.setVisibility(leading != null || options != null || inlineMode ? VISIBLE : GONE);
            if (mode != null) ((LinearLayout.LayoutParams) mode.getLayoutParams()).topMargin =
                    toolbar.getVisibility() == GONE ? 0 : dp(4);
        }

        private boolean canInline(int width) {
            if (inline == null) return false;
            int available = width - (options == null ? 0 : naturalWidth(options) + dp(8))
                    - (leading == null ? 0 : dp(48) + dp(8));
            // At least an interactive-target's width for the wrapping mode.
            return available >= dp(48);
        }

        private boolean intactBackLabel() {
            if (backLabel == null) return true;
            Button up = (Button) leading;
            Layout label = up.getLayout();
            if (label == null || label.getLineCount() == 0 || label.getLineCount() > 2) return false;
            int lineCount = label.getLineCount();
            if (label.getLineEnd(lineCount - 1) != backLabel.length()) return false;
            int innerWidth = up.getMeasuredWidth() - up.getCompoundPaddingLeft() - up.getCompoundPaddingRight();
            for (int i = 0; i < lineCount; i++) {
                if (label.getEllipsisCount(i) != 0 || label.getLineMax(i) > innerWidth) return false;
            }
            if (lineCount == 1) return true;
            BreakIterator breaks = BreakIterator.getLineInstance(up.getTextLocale());
            breaks.setText(backLabel);
            return breaks.isBoundary(label.getLineEnd(0));
        }

        @Override protected void onMeasure(int widthSpec, int heightSpec) {
            int width = Math.max(0, MeasureSpec.getSize(widthSpec) - getPaddingStart() - getPaddingEnd());
            // Labels, theme and text scale are immutable within this render.
            // Avoid cycling exploratory layout/text states on repeated measures.
            if (measuredWidth == width && measuredSafeHeight == safeHeight) {
                super.onMeasure(widthSpec, heightSpec);
                return;
            }
            measuredWidth = width;
            measuredSafeHeight = safeHeight;
            int unconstrained = MeasureSpec.makeMeasureSpec(0, MeasureSpec.UNSPECIFIED);
            place(width, false, false, false);
            super.onMeasure(widthSpec, unconstrained);
            int initial = getMeasuredHeight();
            int best = intactBackLabel() ? initial : Integer.MAX_VALUE;
            boolean useInline = false;
            boolean iconOnly = false;
            boolean stackControls = false;
            if (canInline(width)) {
                place(width, true, false, false);
                super.onMeasure(widthSpec, unconstrained);
                if (getMeasuredHeight() < best && intactBackLabel()) {
                    best = getMeasuredHeight();
                    useInline = true;
                }
            }
            // A preference, not a native qualification: preserve space for
            // three stacked action targets at the actual scaled line height,
            // their separation and divider. Only sacrifice redundant Up text
            // if the smaller header restores this usable space.
            if (backLabel != null) {
                int target = Math.max(dp(48), ((Button) leading).getLineHeight() + dp(20));
                int desired = 3 * target + dp(25);
                if (best == Integer.MAX_VALUE && options != null && safeHeight > 0) {
                    place(width, false, false, true);
                    super.onMeasure(widthSpec, unconstrained);
                    int stacked = getMeasuredHeight();
                    if (stacked <= initial && safeHeight - stacked >= desired && intactBackLabel()) {
                        best = stacked;
                        stackControls = true;
                    }
                }
                boolean unavailable = best == Integer.MAX_VALUE;
                boolean bodyShort = safeHeight > 0 && safeHeight - best < desired;
                if (unavailable || bodyShort) {
                    place(width, false, true, false);
                    super.onMeasure(widthSpec, unconstrained);
                    int compact = getMeasuredHeight();
                    boolean compactInline = false;
                    if (canInline(width)) {
                        place(width, true, true, false);
                        super.onMeasure(widthSpec, unconstrained);
                        if (getMeasuredHeight() < compact) {
                            compact = getMeasuredHeight();
                            compactInline = true;
                        }
                    }
                    if (unavailable || compact < best && safeHeight - compact >= desired) {
                        iconOnly = true;
                        useInline = compactInline;
                        stackControls = false;
                    }
                }
            }
            place(width, useInline, iconOnly, stackControls);
            super.onMeasure(widthSpec, heightSpec);
        }
    }

    private TextView modeLabel() {
        TextView mode = text("Simulated connection", 15, colors.accent(), true);
        mode.setBackground(shape(colors.tint(), 0));
        mode.setPadding(dp(12), dp(7), dp(12), dp(7));
        return mode;
    }

    private final class MovePair extends LinearLayout {
        private final Button up;
        private final Button down;
        private final Space gutter = new Space(SimulationActivity.this);

        MovePair(Button up, Button down) {
            super(SimulationActivity.this);
            this.up = up;
            this.down = down;
            addView(up, new LinearLayout.LayoutParams(-1, -2));
            gutter.setImportantForAccessibility(View.IMPORTANT_FOR_ACCESSIBILITY_NO);
            addView(gutter, new LinearLayout.LayoutParams(0, 0));
            addView(down, new LinearLayout.LayoutParams(-1, -2));
        }

        @Override protected void onMeasure(int widthSpec, int heightSpec) {
            int gap = dp(8);
            int half = (MeasureSpec.getSize(widthSpec) - gap) / 2;
            boolean inline = half >= Math.max(naturalWidth(up), naturalWidth(down));
            setOrientation(inline ? HORIZONTAL : VERTICAL);
            var first = (LinearLayout.LayoutParams) up.getLayoutParams();
            var second = (LinearLayout.LayoutParams) down.getLayoutParams();
            first.width = inline ? half : -1;
            second.width = inline ? MeasureSpec.getSize(widthSpec) - gap - half : -1;
            // Reserve space as a measured, non-interactive sibling in either
            // layout direction, never as a relative margin changed mid-measure.
            var spacer = gutter.getLayoutParams();
            spacer.width = inline ? gap : 0;
            spacer.height = inline ? 0 : gap;
            super.onMeasure(widthSpec, heightSpec);
        }
    }

    private void render() {
        final Object rendered = new Object();
        renderToken = rendered;
        focusTarget = null;
        heading = null;
        var outer = new SimulationRoot();
        outer.setSaveFromParentEnabled(false);
        // Register before installation: first launch attaches with the decor,
        // and replacing content in an existing window can attach synchronously.
        final boolean dark = colors == DARK;
        outer.addOnAttachStateChangeListener(new View.OnAttachStateChangeListener() {
            @Override public void onViewAttachedToWindow(View view) {
                var controller = Objects.requireNonNull(view.getWindowInsetsController(),
                        "Attached simulation root has no window insets controller");
                int lightStatus = WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS;
                int mask = lightStatus | WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
                // Apply after PhoneWindow has inflated the theme decor.
                getWindow().addFlags(WindowManager.LayoutParams.FLAG_DRAWS_SYSTEM_BAR_BACKGROUNDS);
                getWindow().clearFlags(WindowManager.LayoutParams.FLAG_TRANSLUCENT_NAVIGATION);
                getWindow().setNavigationBarContrastEnforced(false);
                controller.setSystemBarsAppearance(dark ? 0 : lightStatus, mask);
            }

            @Override public void onViewDetachedFromWindow(View view) { }
        });
        outer.setOnApplyWindowInsetsListener((v, insets) -> {
            Insets safe = insets.getInsets(WindowInsets.Type.systemBars() | WindowInsets.Type.displayCutout());
            v.setPadding(safe.left, safe.top, safe.right, safe.bottom);
            outer.setNavigationInsets(insets.getInsets(WindowInsets.Type.navigationBars()));
            return WindowInsets.CONSUMED;
        });
        scroll = new ScrollView(this);
        scroll.setFillViewport(true);
        scroll.setVerticalScrollBarEnabled(true);
        scroll.setSaveEnabled(false);
        boolean simulated = owner.workspace != null;
        Configuration configuration = getResources().getConfiguration();
        boolean landscape = configuration.orientation == Configuration.ORIENTATION_LANDSCAPE;
        boolean showOptions = simulated && owner.screen != Screen.OPTIONS
                && owner.screen != Screen.RESET && owner.screen != Screen.EXIT;
        String destination = upDestination();
        View leading = null;
        if (destination != null) {
            String label = "Back to " + destination;
            Button up = toolbarButton(label, "back", this::back);
            indicator(up, Mark.UP, colors.accent(), false);
            up.setContentDescription(label);
            leading = up;
        } else if (!landscape || !simulated) {
            leading = text("Cassist", 19, colors.ink(), true);
        }
        Button options = null;
        if (showOptions) {
            options = toolbarButton("Options", "options", this::options);
            options.setContentDescription("Simulation options");
        }
        var header = new SimulationHeader(leading, options, simulated ? modeLabel() : null,
                destination == null ? null : "Back to " + destination, landscape);
        header.setPaddingRelative(dp(18), dp(landscape ? 4 : 8), dp(18), dp(simulated ? 8 : 4));
        outer.header = header;
        outer.addView(header, new LinearLayout.LayoutParams(-1, -2));
        body = column(this);
        body.setPadding(dp(18), dp(simulated ? 0 : 12), dp(18), dp(16));
        scroll.addView(body, new ScrollView.LayoutParams(-1, -2));
        outer.addView(scroll, new LinearLayout.LayoutParams(-1, 0, 1));

        switch (owner.screen) {
            case CONNECTION -> connection();
            case INTRO -> intro();
            case SESSIONS -> sessions();
            case QUEUE -> queue();
            case LIBRARY -> library();
            case MUSIC -> music();
            case ALBUM -> album();
            case DETAIL -> detail();
            case OPTIONS -> simulationOptions();
            case RESET -> confirm(false);
            case EXIT -> confirm(true);
        }
        final ScrollView current = scroll;
        final View target = focusTarget;
        final TextView currentHeading = heading;
        final int y = owner.scroll;
        final String status = owner.status;
        outer.addOnLayoutChangeListener(new View.OnLayoutChangeListener() {
            @Override public void onLayoutChange(View view, int left, int top, int right, int bottom,
                                                  int oldLeft, int oldTop, int oldRight, int oldBottom) {
                outer.removeOnLayoutChangeListener(this);
                outer.post(() -> {
                    if (renderToken != rendered || !outer.isAttachedToWindow()) return;
                    View wanted = target == null ? currentHeading : target;
                    // Restore keyboard input focus only. TalkBack moves its own
                    // accessibility focus; never synthesize accessibility actions.
                    ComponentFocus.restore(current, wanted, y);
                    if (status != null && owner.announce) {
                        owner.announce = false;
                        outer.announceForAccessibility(status);
                    }
                });
            }
        });
        setContentView(outer);
        outer.requestApplyInsets();
    }

    private static final class ComponentFocus {
        static void restore(ScrollView content, View wanted, int scrollY) {
            boolean focused = wanted != null && !content.isInTouchMode() && wanted.requestFocus();
            // requestFocus may scroll; restore the saved offset afterwards, then
            // minimally reveal the focused control if reflow moved it offscreen.
            content.scrollTo(0, scrollY);
            if (focused) wanted.requestRectangleOnScreen(
                    new Rect(0, 0, wanted.getWidth(), wanted.getHeight()), true);
        }
    }

    private void connection() {
        title("Connection");
        copy("Try Cassist with sample sessions, library and queue. No engine or account needed.");
        action("Try simulated connection", "try", true, () -> go(Screen.INTRO, null));
        copy("Live engine connections aren’t available in this version.");
    }

    private void intro() {
        title("Before you start");
        copy("Explore sample sessions, browse a sample library, and edit a stopped queue.");
        var disclosure = column(this);
        disclosure.setPadding(dp(14), dp(12), dp(14), dp(12));
        disclosure.setBackground(shape(colors.tint(), 0));
        disclosure.addView(text("No engine or speakers", 16, colors.ink(), true), margin(0, 4));
        disclosure.addView(text("Works offline. No account or permissions needed. Changes stay in the simulation.",
                16, colors.muted(), false), margin(0, 0));
        body.addView(disclosure, margin(0, 14));
        action("Start simulation", "start", true, () -> start(false));
    }

    private void sessions() {
        title("Sessions");
        copy("Choose a session to view its queue.");
        if (owner.status != null) resultCaption(owner.status);
        int index = 0;
        for (var session : owner.snapshot.sessions()) {
            String key = "session:" + index++;
            row(session.title(), "Stopped", key, () -> {
                owner.snapshot = owner.workspace.select(owner.snapshot, session.id());
                owner.queueSelection = null;
                go(Screen.QUEUE, null);
            });
        }
        copy("Sample sessions only. No audio plays.");
        var library = text("Library", 18, colors.ink(), true);
        library.setAccessibilityHeading(true);
        body.addView(library, margin(4, 8));
        row("Browse library", "Sample music and audio details", "library", () -> go(Screen.LIBRARY, null));
    }

    private String selectedSessionFocus() {
        int i = 0;
        for (var session : owner.snapshot.sessions()) {
            if (session.id() == owner.snapshot.selected()) return "session:" + i;
            i++;
        }
        return "session:0";
    }

    private void queue() {
        title("Queue");
        for (var session : owner.snapshot.sessions()) {
            if (session.id() == owner.snapshot.selected())
                body.addView(text(session.title() + " · Stopped", 15, colors.accent(), true), margin(0, 12));
        }
        if (owner.status != null) resultCaption(owner.status);
        var entries = owner.snapshot.queue();
        if (entries.isEmpty()) {
            TextView empty = text("Nothing queued", 19, colors.accent(), true);
            empty.setAccessibilityHeading(true);
            empty.setFocusable(true);
            empty.setTag("empty-queue");
            body.addView(empty, margin(0, 14));
            if ("empty-queue".equals(owner.focus)) focusTarget = empty;
        } else {
            copy("Select a queue item to move or remove it.");
        }
        for (int i = 0; i < entries.size(); i++) {
            int index = i;
            var entry = entries.get(i);
            boolean marked = entry.id() == owner.queueSelection;
            String key = "queue:" + index;
            String position = "Position " + (index + 1) + " of " + entries.size();
            var button = control(rowLabel(entry.item().title(), position + (marked ? " · Selected" : "")), key,
                    marked ? Treatment.SELECTED : Treatment.ROW, () -> {
                owner.queueSelection = entry.id();
                show(Screen.QUEUE, key, scroll.getScrollY());
            });
            indicator(button, marked ? Mark.CHECKED : Mark.EMPTY, colors.accent(), true);
            // Checkable/checked node state speaks selection once; the text still
            // explicitly shows Selected for sighted users.
            button.setContentDescription(entry.item().title() + "\n" + position);
            body.addView(button, margin(0, 10));
        }
        for (int i = 0; i < entries.size(); i++) {
            var entry = entries.get(i);
            if (entry.id() != owner.queueSelection) continue;
            TextView edit = text("Edit " + entry.item().title(), 18, colors.ink(), true);
            edit.setAccessibilityHeading(true);
            body.addView(edit, margin(6, 8));
            Button up = i > 0 ? queueAction("Move up", entry, i, SimulatedWorkspace.Direction.UP) : null;
            Button down = i + 1 < entries.size()
                    ? queueAction("Move down", entry, i, SimulatedWorkspace.Direction.DOWN) : null;
            if (up != null && down != null) {
                body.addView(new MovePair(up, down), margin(0, 0));
            } else if (up != null || down != null) {
                var sizing = new LinearLayout.LayoutParams(-2, -2);
                sizing.gravity = Gravity.START;
                body.addView(up != null ? up : down, sizing);
            }
            var divider = new View(this);
            divider.setBackgroundColor(colors.edge());
            var separation = new LinearLayout.LayoutParams(-1, dp(1));
            separation.topMargin = separation.bottomMargin = dp(8);
            body.addView(divider, separation);
            body.addView(queueAction("Remove from queue", entry, i, null), margin(0, 12));
        }
        copy("Changes affect this simulation only.");
    }

    private Button queueAction(String label, SimulatedWorkspace.QueueEntry entry,
                               int index, SimulatedWorkspace.Direction direction) {
        String key = direction == null ? "queue-action:remove" : switch (direction) {
            case UP -> "queue-action:up";
            case DOWN -> "queue-action:down";
        };
        var button = control(label, key, direction == null ? Treatment.REMOVE : Treatment.MOVE, () -> {
            boolean remove = direction == null;
            int position;
            if (remove) {
                owner.snapshot = owner.workspace.remove(owner.snapshot, entry.id());
                position = Math.min(index, owner.snapshot.queue().size() - 1);
                owner.queueSelection = position < 0 ? null : owner.snapshot.queue().get(position).id();
                owner.status = "Removed " + entry.item().title() + "."
                        + (position < 0 ? " Nothing queued." : "");
            } else {
                owner.snapshot = owner.workspace.move(owner.snapshot, entry.id(), direction);
                position = index + (direction == SimulatedWorkspace.Direction.UP ? -1 : 1);
                owner.status = "Moved " + entry.item().title() + " to position " + (position + 1) + ".";
            }
            owner.focus = position < 0 ? "empty-queue" : "queue:" + position;
            owner.scroll = scroll.getScrollY();
            owner.announce = true;
            render();
        });
        indicator(button, direction == null ? Mark.REMOVE : direction == SimulatedWorkspace.Direction.UP
                ? Mark.MOVE_UP : Mark.MOVE_DOWN, button.getCurrentTextColor(), false);
        button.setContentDescription(label + ": " + entry.item().title());
        return button;
    }

    private void library() {
        title("Library");
        copy("Browse sample content. No provider account or live catalogue is used.");
        for (var item : owner.workspace.roots().items()) {
            row(item.title(), "Albums and audio tracks", "music", () -> {
                owner.music = item;
                go(Screen.MUSIC, null);
            });
        }
    }

    private void music() {
        title(owner.music.title());
        copy("Choose an album to see its tracks.");
        for (var item : owner.workspace.children(owner.music.id()).items()) {
            row(item.title(), "Album", "album", () -> {
                owner.album = item;
                firstPage();
                go(Screen.ALBUM, null);
            });
        }
    }

    private void firstPage() {
        owner.page = owner.workspace.children(owner.album.id());
        owner.nextPage = owner.page.next();
        owner.pageNumber = 1;
    }

    private void album() {
        title(owner.album.title());
        copy("Sample music · Album · Page " + owner.pageNumber + " of 2");
        copy(owner.pageNumber == 1 ? "2 tracks on this page · 3 in the album" : "1 track on this page · 3 in the album");
        int index = 0;
        for (var item : owner.page.items()) {
            String key = "track:" + index++;
            row(item.title(), "Audio · View details", key, () -> {
                owner.albumFocus = key;
                owner.albumScroll = scroll.getScrollY();
                owner.detail = owner.workspace.detail(item.id());
                go(Screen.DETAIL, null);
            });
        }
        if (owner.page.next() != null) {
            quietAction("Next page", "next", () -> {
                owner.previousPageScroll = scroll.getScrollY();
                owner.previousPageFocus = "next";
                owner.page = owner.workspace.more(owner.nextPage);
                owner.pageNumber = 2;
                go(Screen.ALBUM, null);
            });
        } else {
            quietAction("Previous page", "previous", () -> {
                firstPage();
                show(Screen.ALBUM, owner.previousPageFocus, owner.previousPageScroll);
            });
        }
    }

    private void detail() {
        var track = owner.detail;
        title(track.item().title());
        copy(owner.album.title() + " · Sample music");
        long seconds = track.durationSeconds();
        notice("Track " + track.trackNumber() + " · " + seconds / 60 + " min " + seconds % 60 + " sec");
        copy("Read-only sample details. No audio plays.");
    }

    private void simulationOptions() {
        title("Simulation options");
        copy("Changes affect this simulation only.");
        if (getResources().getConfiguration().orientation == Configuration.ORIENTATION_LANDSCAPE)
            copy("Scroll for all simulation options.");
        action("Reset simulation", "reset", false, () -> go(Screen.RESET, "keep"));
        action("Exit simulation", "exit", false, () -> go(Screen.EXIT, "keep"));
    }

    private void confirm(boolean exit) {
        title(exit ? "Exit simulation?" : "Reset simulation?");
        copy(exit ? "Your changes will be discarded. You’ll return to Connection."
                : "Your changes will be discarded. The original sample content returns.");
        action("Keep exploring", "keep", true, this::back);
        action(exit ? "Exit to Connection" : "Reset sample content", "confirm", false, () -> {
            if (exit) {
                owner.clear();
                go(Screen.CONNECTION, "try");
            } else start(true);
        });
    }
}
