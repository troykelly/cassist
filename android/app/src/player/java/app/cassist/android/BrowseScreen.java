package app.cassist.android;

import android.view.LayoutInflater;
import android.view.View;
import android.view.ViewGroup;
import android.widget.AbsListView;
import android.widget.BaseAdapter;
import android.widget.Button;
import android.widget.ListView;
import android.widget.TextView;
import java.util.List;
import java.util.function.Consumer;

/** One folder of the player's library. A track plays when it is chosen; a folder opens. */
final class BrowseScreen {
    private final Home home;
    private final TextView title, message;
    private final Button play, more, again;
    private List<Player.Item> items = List.of();
    private boolean stale, viewOnly;
    private Shown.Press press = Shown.Press.HIDDEN;
    private int opened, newRow = -1;
    private final ListView list;
    /** Other rows are under the finger now. */
    private final Runnable moved;
    private final View top, stop, reconnect;

    private final BaseAdapter adapter = new BaseAdapter() {
        @Override public int getCount() { return items.size(); }
        @Override public Object getItem(int position) { return items.get(position); }
        @Override public long getItemId(int position) { return position; }
        @Override public boolean areAllItemsEnabled() { return false; }
        @Override public boolean isEnabled(int position) { return !stale && (items.get(position).folder() || !viewOnly); }
        @Override public View getView(int position, View old, ViewGroup parent) {
            var row = (TextView) (old != null ? old : LayoutInflater.from(parent.getContext()).inflate(R.layout.row, parent, false));
            var item = items.get(position);
            row.setText(item.title());
            row.setContentDescription(parent.getContext().getString(item.folder() ? R.string.folder_named : R.string.track_named, item.title()));
            row.setCompoundDrawablesRelativeWithIntrinsicBounds(item.folder() ? R.drawable.ic_folder : R.drawable.ic_note, 0, item.folder() ? R.drawable.ic_open : 0, 0);
            row.setAlpha(isEnabled(position) ? 1f : 0.55f);
            return row;
        }
    };

    BrowseScreen(View root, Home home, Consumer<View> header, Runnable moved) {
        this.home = home;
        this.moved = moved;
        list = root.findViewById(R.id.list);
        opened = home.opened - 1;
        message = root.findViewById(R.id.message);
        stop = root.findViewById(R.id.cancel_play);
        reconnect = root.findViewById(R.id.reconnect);
        var inflater = LayoutInflater.from(root.getContext());
        top = inflater.inflate(R.layout.browse_top, list, false);
        var end = inflater.inflate(R.layout.browse_end, list, false);
        list.addHeaderView(top, null, false);
        list.addFooterView(end, null, false);
        list.setItemsCanFocus(true);
        header.accept(top);
        title = top.findViewById(R.id.title);
        play = top.findViewById(R.id.play_folder);
        more = end.findViewById(R.id.more);
        again = end.findViewById(R.id.again);
        list.setAdapter(adapter);
        list.setOnItemClickListener((parent, view, position, id) -> {
            if (!(parent.getItemAtPosition(position) instanceof Player.Item item)) return;
            if (item.folder()) home.openFolder(item.id());
            else play(item.id());
        });
        play.setOnClickListener(v -> {
            var folder = home.view() == null ? null : home.view().folder();
            if (folder != null) play(folder.id());
        });
        root.findViewById(R.id.to_player).setOnClickListener(v -> home.go(Home.Page.PLAYER));
        stop.setOnClickListener(v -> home.command(Player.Command.of(Player.Kind.STOP)));
        reconnect.setOnClickListener(v -> home.retry());
        more.setOnClickListener(v -> {
            newRow = items.size();
            home.more();
        });
        again.setOnClickListener(v -> { if (reopen()) home.openAgain(); else home.openLibrary(); });
        list.setOnScrollListener(new AbsListView.OnScrollListener() {
            @Override public void onScrollStateChanged(AbsListView view, int state) { }
            @Override public void onScroll(AbsListView view, int first, int visible, int total) {
                // Not before the list has gone to the place that belongs to this folder.
                if (opened != home.opened || items.isEmpty() || view.getChildAt(0) == null) return;
                home.row = first;
                home.offset = view.getChildAt(0).getTop();
            }
        });
    }

    private void play(String id) { if (press == Shown.Press.READY) home.command(Player.Command.play(id)); }
    private boolean reopen() { return Shown.canReopen(home.listProblem); }

    void show(PlayerView view, Shown now) {
        var folder = view.folder();
        var latest = folder == null ? List.<Player.Item>of() : folder.items();
        boolean same = stale == view.stale() && viewOnly == view.viewOnly() && items.equals(latest);
        stale = view.stale();
        viewOnly = view.viewOnly();
        press = Shown.play(view);
        if (!items.equals(latest)) moved.run();
        items = latest;
        // Without need, this would drop a tap that is just being made.
        if (!same) adapter.notifyDataSetChanged();
        if (opened != home.opened) {
            opened = home.opened;
            // Without touch, a list goes to its first row that can be chosen: keep the heading above it.
            if (home.row > 0 || list.isInTouchMode()) list.setSelectionFromTop(home.row, home.offset);
            else if (top.getHeight() > 0) list.setSelectionFromTop(list.getHeaderViewsCount(), top.getHeight() + home.offset);
        } else if (newRow >= 0 && items.size() > newRow) {
            // "Show more" is gone, so a keyboard goes on with the first new row.
            if (!list.isInTouchMode()) list.setSelection(newRow + list.getHeaderViewsCount());
            newRow = -1;
        }
        var context = title.getContext();
        title.setText(folder == null || folder.title() == null ? context.getString(R.string.library) : folder.title());
        PlayingScreen.press(play, folder != null && (folder.more() || Shown.tracks(items)) ? press : Shown.Press.HIDDEN);
        int text = now.folderText(view, home.answer, home.failureBefore, home.listProblem);
        top.<TextView>findViewById(R.id.reach).setText(now.offline() ? R.string.offline : R.string.local_only);
        PlayingScreen.text(message, text == 0 ? null : context.getString(text));
        PlayingScreen.shown(stop, now.cancel());
        PlayingScreen.shown(reconnect, now.reconnect());
        PlayingScreen.shown(more, folder != null && folder.more() && !stale && !view.folderLoading());
        PlayingScreen.shown(again, folder == null && !stale && !view.folderLoading());
        again.setText(reopen() ? R.string.browse_reopen : R.string.browse_again);
    }
}
