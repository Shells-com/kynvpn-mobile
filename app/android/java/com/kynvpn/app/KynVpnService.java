package com.kynvpn.app;

import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.content.pm.ResolveInfo;
import android.content.pm.ServiceInfo;
import android.net.ConnectivityManager;
import android.net.Network;
import android.net.NetworkCapabilities;
import android.net.NetworkRequest;
import android.net.VpnService;
import android.os.Build;
import android.os.Handler;
import android.os.LocaleList;
import android.os.Looper;
import android.os.ParcelFileDescriptor;
import android.provider.Settings;
import android.util.Log;

import java.util.HashSet;
import java.util.List;
import java.util.Set;

import org.json.JSONArray;
import org.json.JSONObject;

/**
 * The VPN service: what Android starts for the tunnel, with or without the
 * app's activity (always-on VPN starts it at boot), and keeps alive while the
 * tunnel is up.
 *
 * It holds no logic of its own. The tunnel and everything that decides what
 * it does are in the app's native library (app/src/android.rs); this class
 * does what only a VpnService can: build the interface, keep the tunnel's
 * socket out of it, and show the notification.
 */
public final class KynVpnService extends VpnService {
    static {
        // The library the NativeActivity runs: one copy for the process.
        System.loadLibrary("kynvpn");
    }

    private static final String TAG = "kynvpn";
    /** Start (or restart, with the settings as they are now) the tunnel. */
    static final String ACTION_CONNECT = "com.kynvpn.app.CONNECT";
    /** Stop the tunnel: the notification's button. */
    static final String ACTION_DISCONNECT = "com.kynvpn.app.DISCONNECT";
    private static final String CHANNEL = "vpn";
    private static final int NOTIFICATION = 1;

    // The states, as native code numbers them.
    private static final int STATE_DISCONNECTED = 0;
    private static final int STATE_FAILED = 4;

    /** Whether the service is started, for {@link #stop}. */
    private static volatile boolean running;
    /** The service, while there is one. */
    private static volatile KynVpnService instance;

    /** What the notification last said, to show it again. */
    private volatile String lastText;

    /** The networks that could carry the tunnel right now. */
    private final Set<Network> networks = new HashSet<>();
    private ConnectivityManager.NetworkCallback networkCallback;

    // ---- Into the native library ---------------------------------------------

    /**
     * Before anything else, in a process that may have no activity: where
     * the app's files are, and the user's languages (BCP 47 tags, best first).
     */
    private native void nativeInit(String filesDir, String languages);

    /** Bring the tunnel up from the stored settings. Returns at once. */
    private native void nativeConnect();

    /** Take the tunnel down. It is down when this returns. */
    private native void nativeDisconnect();

    /** The networks that could carry the tunnel changed. */
    private native void nativeNetwork(boolean online);

    /** A string of the app's, in the user's language. */
    private static native String nativeText(String key);

    // ---- From the activity (app/src/vpn/android.rs) ---------------------------

    /** The consent dialog's intent, or null once the user has agreed. */
    static Intent prepareIntent(Context context) {
        return VpnService.prepare(context);
    }

    static void start(Context context) {
        Intent intent = new Intent(context, KynVpnService.class).setAction(ACTION_CONNECT);
        if (Build.VERSION.SDK_INT >= 26) {
            context.startForegroundService(intent);
        } else {
            context.startService(intent);
        }
    }

    static void stop(Context context) {
        // Not started: nothing to stop, and no reason to start it for that.
        if (running) {
            context.startService(
                    new Intent(context, KynVpnService.class).setAction(ACTION_DISCONNECT));
        }
    }

    /**
     * Ask to show notifications (Android 13 and later), unless that is
     * allowed already: the service's notification is how the VPN is seen,
     * and stopped, from outside the app. Android stops showing the question
     * by itself once it was refused twice. On the main thread.
     */
    static void askNotifications(Activity activity) {
        final String permission = "android.permission.POST_NOTIFICATIONS";
        if (Build.VERSION.SDK_INT < 33
                || activity.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED) {
            return;
        }
        activity.requestPermissions(new String[] {permission}, 1);
        // A NativeActivity doesn't pass the answer on, and a notification
        // posted before it was allowed stays hidden: look for the answer
        // for a couple of minutes, and show the notification when it is yes.
        final Context context = activity.getApplicationContext();
        final Handler handler = new Handler(Looper.getMainLooper());
        handler.postDelayed(new Runnable() {
            private int tries = 120;

            @Override
            public void run() {
                if (context.checkSelfPermission(permission) == PackageManager.PERMISSION_GRANTED) {
                    KynVpnService service = instance;
                    if (service != null) {
                        service.repost();
                    }
                } else if (--tries > 0) {
                    handler.postDelayed(this, 1000);
                }
            }
        }, 1000);
    }

    /** The system's VPN settings: always-on, and blocking without VPN. */
    static boolean openVpnSettings(Context context) {
        try {
            context.startActivity(new Intent(Settings.ACTION_VPN_SETTINGS)
                    .addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
            return true;
        } catch (RuntimeException e) {
            Log.w(TAG, "no VPN settings", e);
            return false;
        }
    }

    /**
     * The apps with a launcher icon, other than this one, as a JSON array of
     * {"package", "label"} sorted by label: what the user can keep out of the
     * tunnel.
     */
    static String installedApps(Context context) {
        JSONArray out = new JSONArray();
        try {
            PackageManager pm = context.getPackageManager();
            Intent launcher = new Intent(Intent.ACTION_MAIN).addCategory(Intent.CATEGORY_LAUNCHER);
            List<ResolveInfo> found = pm.queryIntentActivities(launcher, 0);
            java.util.TreeMap<String, String> byLabel = new java.util.TreeMap<>();
            Set<String> seen = new HashSet<>();
            for (ResolveInfo info : found) {
                String name = info.activityInfo.packageName;
                if (name.equals(context.getPackageName()) || !seen.add(name)) {
                    continue;
                }
                String label = String.valueOf(info.activityInfo.applicationInfo.loadLabel(pm));
                // Two apps may share a label: keep both.
                byLabel.put(label.toLowerCase(java.util.Locale.ROOT) + "\0" + name,
                        label + "\0" + name);
            }
            for (String entry : byLabel.values()) {
                int cut = entry.indexOf('\0');
                out.put(new JSONObject()
                        .put("label", entry.substring(0, cut))
                        .put("package", entry.substring(cut + 1)));
            }
        } catch (Exception e) {
            Log.w(TAG, "listing apps", e);
        }
        return out.toString();
    }

    // ---- The service -----------------------------------------------------------

    /** Set once this instance has stopped itself. */
    private volatile boolean finished;

    @Override
    public void onCreate() {
        super.onCreate();
        instance = this;
        nativeInit(getFilesDir().getAbsolutePath(), LocaleList.getDefault().toLanguageTags());
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        String action = intent != null ? intent.getAction() : null;
        if (ACTION_DISCONNECT.equals(action)) {
            nativeDisconnect();
            // The status that follows stops the service; if it was already
            // down (no status to follow), stop here.
            shutDown(false);
            return START_NOT_STICKY;
        }
        // ACTION_CONNECT from the app; android.net.VpnService from the system
        // (always-on VPN, at boot or when the app was updated); or null, when
        // Android restarts the service after killing the process.
        running = true;
        // Within five seconds of startForegroundService, or the app is killed.
        showNotification(nativeText("notification.connecting"), true);
        watchNetworks();
        nativeConnect();
        return START_STICKY;
    }

    /** Another VPN took over, or the user turned this one off in Settings. */
    @Override
    public void onRevoke() {
        nativeDisconnect();
        shutDown(false);
    }

    @Override
    public void onDestroy() {
        if (!finished) {
            // Destroyed by the system rather than stopped by us.
            nativeDisconnect();
        }
        unwatchNetworks();
        running = false;
        if (instance == this) {
            instance = null;
        }
        super.onDestroy();
    }

    // ---- From the native library (any thread) ----------------------------------

    /**
     * Configure the tunnel interface from what {@code json} describes (see
     * Interface::to_json in kynvpn-tunnel) and return its file descriptor,
     * which the caller owns; or -1 with the reason logged.
     */
    int establish(String json) {
        try {
            JSONObject cfg = new JSONObject(json);
            Builder b = new Builder();
            b.setSession(cfg.getString("name"));
            b.setMtu(cfg.getInt("mtu"));
            JSONArray addresses = cfg.getJSONArray("addresses");
            for (int i = 0; i < addresses.length(); i++) {
                JSONObject a = addresses.getJSONObject(i);
                b.addAddress(a.getString("addr"), a.getInt("bits"));
            }
            JSONArray routes = cfg.getJSONArray("routes");
            for (int i = 0; i < routes.length(); i++) {
                JSONObject r = routes.getJSONObject(i);
                b.addRoute(r.getString("addr"), r.getInt("bits"));
            }
            JSONArray dns = cfg.getJSONArray("dns");
            for (int i = 0; i < dns.length(); i++) {
                b.addDnsServer(dns.getString(i));
            }
            JSONArray excluded = cfg.getJSONArray("excluded_apps");
            for (int i = 0; i < excluded.length(); i++) {
                try {
                    b.addDisallowedApplication(excluded.getString(i));
                } catch (PackageManager.NameNotFoundException e) {
                    // Uninstalled since it was ticked.
                }
            }
            // The engine waits with poll(2) and reads without blocking.
            b.setBlocking(false);
            if (Build.VERSION.SDK_INT >= 29) {
                // As metered as the network under it, not always metered.
                b.setMetered(false);
            }
            PendingIntent open = openApp();
            if (open != null) {
                b.setConfigureIntent(open);
            }
            ParcelFileDescriptor pfd = b.establish();
            if (pfd == null) {
                // The user's consent is gone (or was never given).
                Log.w(TAG, "establish: not prepared");
                return -1;
            }
            return pfd.detachFd();
        } catch (Exception e) {
            Log.e(TAG, "establish", e);
            return -1;
        }
    }

    /** The state changed: the notification, and stopping when it is over. */
    void onStatus(int state, String text) {
        if (state == STATE_DISCONNECTED) {
            shutDown(false);
        } else if (state == STATE_FAILED) {
            // Say so, also to someone who hasn't the app open (always-on).
            showNotification(text, false);
            shutDown(true);
        } else if (running) {
            showNotification(text, true);
        }
    }

    // ---- The notification --------------------------------------------------------

    private PendingIntent openApp() {
        Intent launch = getPackageManager().getLaunchIntentForPackage(getPackageName());
        if (launch == null) {
            return null;
        }
        return PendingIntent.getActivity(this, 0, launch,
                PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
    }

    private Notification notification(String text, boolean ongoing) {
        Notification.Builder b;
        if (Build.VERSION.SDK_INT >= 26) {
            NotificationManager nm = getSystemService(NotificationManager.class);
            // Low importance: shown, without a sound. Making it again only
            // updates its name (the user's language may have changed).
            nm.createNotificationChannel(new NotificationChannel(
                    CHANNEL, nativeText("notification.channel"),
                    NotificationManager.IMPORTANCE_LOW));
            b = new Notification.Builder(this, CHANNEL);
        } else {
            b = new Notification.Builder(this).setPriority(Notification.PRIORITY_LOW);
        }
        b.setSmallIcon(android.R.drawable.ic_lock_lock)
                .setContentTitle(nativeText("app.name"))
                .setContentText(text)
                .setOngoing(ongoing)
                .setOnlyAlertOnce(true)
                .setShowWhen(false)
                .setCategory(Notification.CATEGORY_SERVICE)
                .setContentIntent(openApp());
        if (ongoing) {
            PendingIntent stop = PendingIntent.getService(this, 0,
                    new Intent(this, KynVpnService.class).setAction(ACTION_DISCONNECT),
                    PendingIntent.FLAG_UPDATE_CURRENT | PendingIntent.FLAG_IMMUTABLE);
            b.addAction(new Notification.Action.Builder(
                    null, nativeText("notification.disconnect"), stop).build());
        } else {
            b.setAutoCancel(true);
        }
        if (Build.VERSION.SDK_INT >= 31) {
            b.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE);
        }
        return b.build();
    }

    /** Show the ongoing notification again: it may be allowed now. */
    private void repost() {
        String text = lastText;
        if (running && text != null) {
            showNotification(text, true);
        }
    }

    private void showNotification(String text, boolean ongoing) {
        lastText = ongoing ? text : null;
        try {
            Notification n = notification(text, ongoing);
            if (!ongoing) {
                getSystemService(NotificationManager.class).notify(NOTIFICATION, n);
            } else if (Build.VERSION.SDK_INT >= 34) {
                startForeground(NOTIFICATION, n, ServiceInfo.FOREGROUND_SERVICE_TYPE_SYSTEM_EXEMPTED);
            } else {
                startForeground(NOTIFICATION, n);
            }
        } catch (RuntimeException e) {
            // Refused (started from the background on a strict version): the
            // tunnel is what matters.
            Log.w(TAG, "notification", e);
        }
    }

    /** Leave the foreground and stop; {@code keep} leaves the notification. */
    private void shutDown(boolean keep) {
        finished = true;
        running = false;
        unwatchNetworks();
        if (Build.VERSION.SDK_INT >= 24) {
            stopForeground(keep ? STOP_FOREGROUND_DETACH : STOP_FOREGROUND_REMOVE);
        } else {
            stopForeground(!keep);
        }
        stopSelf();
    }

    // ---- The network under the tunnel --------------------------------------------

    /**
     * Watch the networks that aren't VPNs: the app's own default network is
     * the tunnel itself while it is up, which says nothing about what
     * carries it.
     */
    private synchronized void watchNetworks() {
        if (networkCallback != null) {
            return;
        }
        ConnectivityManager cm = getSystemService(ConnectivityManager.class);
        // The networks there are now: registering reports each of them as
        // "available", which is no news and no reason to disturb the tunnel.
        try {
            for (Network network : cm.getAllNetworks()) {
                NetworkCapabilities caps = cm.getNetworkCapabilities(network);
                if (caps != null
                        && caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                        && caps.hasCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)) {
                    networks.add(network);
                }
            }
        } catch (RuntimeException e) {
            Log.w(TAG, "listing networks", e);
        }
        NetworkRequest request = new NetworkRequest.Builder()
                .addCapability(NetworkCapabilities.NET_CAPABILITY_INTERNET)
                .addCapability(NetworkCapabilities.NET_CAPABILITY_NOT_VPN)
                .build();
        networkCallback = new ConnectivityManager.NetworkCallback() {
            @Override
            public void onAvailable(Network network) {
                changed(network, true);
            }

            @Override
            public void onLost(Network network) {
                changed(network, false);
            }
        };
        try {
            cm.registerNetworkCallback(request, networkCallback);
        } catch (RuntimeException e) {
            // Without it the tunnel still roams (its socket follows the
            // default network); it only reacts later.
            Log.w(TAG, "network callback", e);
            networkCallback = null;
        }
    }

    private synchronized void unwatchNetworks() {
        if (networkCallback == null) {
            return;
        }
        try {
            getSystemService(ConnectivityManager.class).unregisterNetworkCallback(networkCallback);
        } catch (RuntimeException e) {
            Log.w(TAG, "network callback", e);
        }
        networkCallback = null;
        networks.clear();
    }

    private void changed(Network network, boolean available) {
        boolean online;
        synchronized (this) {
            if (networkCallback == null) {
                return;
            }
            boolean news = available ? networks.add(network) : networks.remove(network);
            if (!news) {
                return;
            }
            online = !networks.isEmpty();
        }
        nativeNetwork(online);
    }
}
