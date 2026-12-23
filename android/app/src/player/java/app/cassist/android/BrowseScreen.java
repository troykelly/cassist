package app.cassist.android;

import android.view.LayoutInflater;
import android.view.View;
import android.view.ViewGroup;
import android.widget.BaseAdapter;
import android.widget.Button;
import android.widget.ListView;
import android.widget.TextView;
import java.util.List;

/** One folder of the player's library. A track plays when it is chosen; a folder opens. */
final class BrowseScreen {
    private final Home home;
    private final TextView title, status, answer;
    private final Button play, more, again;
    private List<Player.Item> items = List.of();
    private boolean canPlay;

    private final BaseAdapter adapter = new BaseAdapter() {
        @Override public int getCount() { return items.size(); }
        @Override public Object getItem(int position) { return items.get(position); }
        @Override public long getItemId(int position) { return position; }
        @Override public boolean areAllItemsEnabled() { return false; }
        @Override public boolean isEnabled(int position) { return items.get(position).folder() || canPlay; }
        @Override public View getView(int position, View old, ViewGroup parent) {
            var row = (TextView) (old != null ? old : LayoutInflater.from(parent.getContext()).inflate(R.layout.row, parent, false));
            var item = items.get(position);
            row.setText(item.title());
            row.setContentDescription(parent.getContext().getString(item.folder() ? R.string.folder_named : R.string.track_named, item.title()));
            row.setCompoundDrawablesRelativeWithIntrinsicBounds(item.folder() ? R.drawable.ic_folder : R.drawable.ic_note, 0, item.folder() ? R.drawable.ic_open : 0, 0);
            return row;
        }
    };

    BrowseScreen(View root, Home home) {
        this.home = home;
        ListView list = root.findViewById(R.id.list);
        var inflater = LayoutInflater.from(root.getContext());
        var top = inflater.inflate(R.layout.browse_top, list, false);
        var end = inflater.inflate(R.layout.browse_end, list, false);
        list.addHeaderView(top, null, false);
        list.addFooterView(end, null, false);
        list.setItemsCanFocus(true);
        title = top.findViewById(R.id.title);
        answer = top.findViewById(R.id.answer);
        play = top.findViewById(R.id.play_folder);
        status = end.findViewById(R.id.status);
        more = end.findViewById(R.id.more);
        again = end.findViewById(R.id.again);
        list.setAdapter(adapter);
        list.setOnItemClickListener((parent, view, position, id) -> {
            if (!(parent.getItemAtPosition(position) instanceof Player.Item item)) return;
            if (item.folder()) home.open(item.id(), true);
            else home.command(Player.Command.play(item.id()));
        });
        play.setOnClickListener(v -> {
            var folder = home.view() == null ? null : home.view().folder();
            if (folder != null) home.command(Player.Command.play(folder.id()));
        });
        top.findViewById(R.id.to_player).setOnClickListener(v -> home.go(Home.Page.PLAYER));
        more.setOnClickListener(v -> home.more());
        again.setOnClickListener(v -> home.open("", false));
    }

    void show(PlayerView view) {
        var folder = view.stale() ? null : view.folder();
        canPlay = view.commandsAllowed() && !view.commandRunning() && !view.viewOnly();
        items = folder == null ? List.of() : folder.items();
        adapter.notifyDataSetChanged();
        var context = title.getContext();
        title.setText(folder == null || folder.title() == null ? context.getString(R.string.library) : folder.title());
        shown(play, folder != null && !view.viewOnly() && items.stream().anyMatch(item -> !item.folder()));
        play.setEnabled(canPlay);
        play.setAlpha(canPlay ? 1f : 0.55f);
        boolean failed = view.snapshot() != null && view.snapshot().state() == Player.State.FAILED;
        int said = home.answer == null ? 0 : home.answer != CommandResult.ACCEPTED ? Texts.command(home.answer)
                : failed ? Texts.failure(view.snapshot().error()) : R.string.answer_started;
        text(answer, said);
        // Keeps its line, so that the rows do not move under a finger.
        if (said == 0) { answer.setText(null); answer.setVisibility(View.INVISIBLE); }
        int now = view.stale() ? R.string.waiting_title : view.folderLoading() ? R.string.browse_loading
                : home.listProblem != null ? Texts.browse(home.listProblem) : folder == null ? 0
                : items.isEmpty() ? R.string.browse_empty : folder.truncated() && !folder.more() ? R.string.browse_cut : 0;
        text(status, now);
        shown(more, folder != null && folder.more() && !view.folderLoading());
        shown(again, !view.stale() && !view.folderLoading() && (folder == null || home.listProblem != null));
    }

    private static void shown(View view, boolean now) { view.setVisibility(now ? View.VISIBLE : View.GONE); }
    private static void text(TextView view, int text) {
        shown(view, text != 0);
        if (text != 0 && !view.getContext().getString(text).contentEquals(view.getText())) view.setText(text);
    }
}
