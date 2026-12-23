package com.kynvpn.app;

import android.app.PendingIntent;
import android.content.ComponentName;
import android.content.Context;
import android.content.Intent;
import android.net.VpnService;
import android.os.Build;
import android.os.Handler;
import android.os.Looper;
import android.service.quicksettings.Tile;
import android.service.quicksettings.TileService;
import android.util.Log;

/**
 * The Quick Settings tile: the VPN on and off without opening the app.
 *
 * It shows what {@link KynVpnService} last said (the two run in the same
 * process) and starts or stops it, as the app's own button does. What only
 * the app can do, it opens the app for: the system's VPN consent dialog
 * needs an activity.
 */
public final class KynTileService extends TileService {
    private static final String TAG = "kynvpn";

    /** The tile the system is listening to right now, if it is. */
    private static volatile KynTileService listening;

    /**
     * The VPN's state changed: show it. The tile is an "active" one (the
     * system doesn't start the app each time the shade opens, it keeps
     * what it was last told), so it is for us to say when there is news.
     */
    static void refresh(Context context) {
        final KynTileService tile = listening;
        if (tile != null) {
            // Shown at this moment: it won't be asked again while it is.
            new Handler(Looper.getMainLooper()).post(new Runnable() {
                @Override
                public void run() {
                    if (listening == tile) {
                        tile.show();
                    }
                }
            });
            return;
        }
        try {
            requestListeningState(context, new ComponentName(context, KynTileService.class));
        } catch (RuntimeException e) {
            // The tile isn't added, or the system won't say: nothing to show.
        }
    }

    @Override
    public void onStartListening() {
        listening = this;
        show();
    }

    @Override
    public void onStopListening() {
        if (listening == this) {
            listening = null;
        }
    }

    private void show() {
        Tile tile = getQsTile();
        if (tile == null) {
            return;
        }
        boolean on = KynVpnService.isOn();
        tile.setState(on ? Tile.STATE_ACTIVE : Tile.STATE_INACTIVE);
        if (Build.VERSION.SDK_INT >= 29) {
            // "Connecting…", "Connected to Tokyo"; nothing when it is off.
            tile.setSubtitle(on ? KynVpnService.statusText() : null);
        }
        tile.updateTile();
    }

    @Override
    public void onClick() {
        if (KynVpnService.isOn()) {
            KynVpnService.stop(this);
            return;
        }
        Intent consent = null;
        try {
            consent = VpnService.prepare(this);
        } catch (RuntimeException e) {
            Log.w(TAG, "tile: prepare", e);
        }
        if (consent != null) {
            // Not agreed to yet: the app asks when its button is pressed.
            openApp();
            return;
        }
        try {
            KynVpnService.start(this);
        } catch (RuntimeException e) {
            // Android wouldn't let the service start from here.
            Log.w(TAG, "tile: start", e);
            openApp();
        }
    }

    @SuppressWarnings("deprecation")
    private void openApp() {
        Intent launch = getPackageManager().getLaunchIntentForPackage(getPackageName());
        if (launch == null) {
            return;
        }
        launch.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
        try {
            if (Build.VERSION.SDK_INT >= 34) {
                startActivityAndCollapse(PendingIntent.getActivity(this, 0, launch,
                        PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE));
            } else {
                startActivityAndCollapse(launch);
            }
        } catch (RuntimeException e) {
            Log.w(TAG, "tile: opening the app", e);
        }
    }
}
