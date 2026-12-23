package app.cassist.android;

import android.content.Context;
import android.util.AttributeSet;
import android.view.View;
import android.view.ViewGroup;

/**
 * Three buttons: previous, play or pause, next. They stand side by side if each word fits on one
 * line. Otherwise the middle one gets a row of its own, and at last each of them.
 */
public final class TransportLayout extends ViewGroup {
    private final int gap = Math.round(8 * getResources().getDisplayMetrics().density);
    private int rows;

    public TransportLayout(Context context, AttributeSet attributes) { super(context, attributes); }

    private int wanted(int child) {
        getChildAt(child).measure(0, 0);
        return getChildAt(child).getMeasuredWidth();
    }

    @Override protected void onMeasure(int widthSpec, int heightSpec) {
        int width = MeasureSpec.getSize(widthSpec), side = Math.max(wanted(0), wanted(2));
        rows = Math.max(side, wanted(1)) <= (width - 2 * gap) / 3 ? 1 : side <= (width - gap) / 2 ? 2 : 3;
        int height = 0;
        for (int row = 0; row < rows; row++) height += (row == 0 ? 0 : gap) + row(row, width);
        setMeasuredDimension(width, height);
    }

    private int[] children(int row) {
        return rows == 1 ? new int[]{0, 1, 2} : rows == 2 ? row == 0 ? new int[]{1} : new int[]{0, 2} : new int[]{row == 0 ? 1 : row == 1 ? 0 : 2};
    }

    /** Gives all buttons of a row the size of the largest. */
    private int row(int row, int width) {
        int[] members = children(row);
        int each = (width - gap * (members.length - 1)) / members.length, height = 0;
        for (int child : members) {
            getChildAt(child).measure(MeasureSpec.makeMeasureSpec(each, MeasureSpec.EXACTLY), 0);
            height = Math.max(height, getChildAt(child).getMeasuredHeight());
        }
        for (int child : members) getChildAt(child).measure(MeasureSpec.makeMeasureSpec(each, MeasureSpec.EXACTLY),
                MeasureSpec.makeMeasureSpec(height, MeasureSpec.EXACTLY));
        return height;
    }

    @Override protected void onLayout(boolean changed, int left, int top, int right, int bottom) {
        int y = 0;
        for (int row = 0; row < rows; row++) {
            int[] members = children(row);
            int x = 0;
            boolean mirrored = getLayoutDirection() == View.LAYOUT_DIRECTION_RTL;
            View child = null;
            for (int member : members) {
                child = getChildAt(member);
                int at = mirrored ? right - left - x - child.getMeasuredWidth() : x;
                child.layout(at, y, at + child.getMeasuredWidth(), y + child.getMeasuredHeight());
                x += child.getMeasuredWidth() + gap;
            }
            y += child.getMeasuredHeight() + gap;
        }
    }
}
