package id.web.megapass.soundpipe;

import android.content.Context;
import android.net.nsd.NsdManager;
import android.net.nsd.NsdServiceInfo;
import android.net.wifi.WifiManager;
import android.util.Log;
import java.net.Inet4Address;
import java.net.InetAddress;
import java.util.LinkedHashMap;
import java.util.Map;
import java.util.concurrent.ConcurrentLinkedQueue;
import java.util.concurrent.atomic.AtomicBoolean;
import org.json.JSONArray;
import org.json.JSONObject;

public final class DiscoveryManager {
    private static final String TAG = "SoundPipe.Discovery";
    private static final String SERVICE_TYPE = "_soundpipe._tcp.";

    public interface Listener {
        void onDiscoveredChanged(JSONArray servers);
    }

    private final NsdManager nsdManager;
    private final WifiManager wifiManager;
    private final Listener listener;
    private final Map<String, JSONObject> found = new LinkedHashMap<>();
    private final ConcurrentLinkedQueue<NsdServiceInfo> resolveQueue = new ConcurrentLinkedQueue<>();
    private final AtomicBoolean resolving = new AtomicBoolean(false);

    private WifiManager.MulticastLock multicastLock;
    private NsdManager.DiscoveryListener discoveryListener;
    private boolean running = false;

    public DiscoveryManager(Context context, Listener listener) {
        Context app = context.getApplicationContext();
        this.nsdManager = (NsdManager) app.getSystemService(Context.NSD_SERVICE);
        this.wifiManager = (WifiManager) app.getSystemService(Context.WIFI_SERVICE);
        this.listener = listener;
    }

    public synchronized void start() {
        if (running || nsdManager == null) return;
        running = true;
        found.clear();
        resolveQueue.clear();
        resolving.set(false);

        if (wifiManager != null) {
            try {
                multicastLock = wifiManager.createMulticastLock("soundpipe-mdns");
                multicastLock.setReferenceCounted(false);
                multicastLock.acquire();
            } catch (Exception e) {
                Log.w(TAG, "Discovery operation warning", e);
            }
        }

        discoveryListener = new ServiceDiscoveryListener(this);
        try {
            nsdManager.discoverServices(SERVICE_TYPE, NsdManager.PROTOCOL_DNS_SD, discoveryListener);
        } catch (Exception e) {
            Log.w(TAG, "Discovery start failed", e);
            running = false;
        }
    }

    public synchronized void stop() {
        if (!running) return;
        running = false;
        if (nsdManager != null && discoveryListener != null) {
            try {
                nsdManager.stopServiceDiscovery(discoveryListener);
            } catch (Exception e) {
                Log.w(TAG, "Discovery operation warning", e);
            }
        }
        discoveryListener = null;
        if (multicastLock != null && multicastLock.isHeld()) {
            try {
                multicastLock.release();
            } catch (Exception e) {
                Log.w(TAG, "Discovery operation warning", e);
            }
        }
        multicastLock = null;
    }

    public void restart() {
        stop();
        start();
    }

    public JSONArray snapshot() {
        synchronized (found) {
            JSONArray arr = new JSONArray();
            for (JSONObject obj : found.values()) {
                arr.put(obj);
            }
            return arr;
        }
    }

    @SuppressWarnings("deprecation")
    void drainResolveQueue() {
        if (!running || !resolving.compareAndSet(false, true)) return;
        NsdServiceInfo next = resolveQueue.poll();
        if (next == null) {
            resolving.set(false);
            return;
        }
        try {
            nsdManager.resolveService(next, new ServiceResolveListener(this));
        } catch (Exception e) {
            Log.w(TAG, "Service resolve dispatch failed", e);
            resolving.set(false);
        }
    }

    void onResolved(NsdServiceInfo resolved) {
        try {
            InetAddress host = resolved.getHost();
            if (host != null && host.getHostAddress() != null) {
                String ip = host.getHostAddress();
                if (host instanceof Inet4Address || !ip.contains(":")) {
                    JSONObject item = new JSONObject();
                    item.put("name", resolved.getServiceName());
                    item.put("addr", ip);
                    item.put("control_port", resolved.getPort());
                    synchronized (found) {
                        found.put(resolved.getServiceName(), item);
                        notifyListener();
                    }
                }
            }
        } catch (Exception e) {
            Log.w(TAG, "Resolved service parse warning", e);
        } finally {
            resolving.set(false);
            drainResolveQueue();
        }
    }

    void onResolveFailed() {
        resolving.set(false);
        drainResolveQueue();
    }

    void onFound(NsdServiceInfo info) {
        if (info == null) return;
        resolveQueue.offer(info);
        drainResolveQueue();
    }

    void onLost(NsdServiceInfo info) {
        if (info == null) return;
        String name = info.getServiceName();
        synchronized (found) {
            if (found.remove(name) != null) {
                notifyListener();
            }
        }
    }

    private void notifyListener() {
        if (listener != null) {
            listener.onDiscoveredChanged(snapshot());
        }
    }

    private static final class ServiceDiscoveryListener implements NsdManager.DiscoveryListener {
        private final DiscoveryManager owner;

        ServiceDiscoveryListener(DiscoveryManager owner) {
            this.owner = owner;
        }

        @Override
        public void onStartDiscoveryFailed(String serviceType, int errorCode) {
            owner.stop();
        }

        @Override
        public void onStopDiscoveryFailed(String serviceType, int errorCode) {}

        @Override
        public void onDiscoveryStarted(String regType) {}

        @Override
        public void onDiscoveryStopped(String serviceType) {}

        @Override
        public void onServiceFound(NsdServiceInfo serviceInfo) {
            owner.onFound(serviceInfo);
        }

        @Override
        public void onServiceLost(NsdServiceInfo serviceInfo) {
            owner.onLost(serviceInfo);
        }
    }

    private static final class ServiceResolveListener implements NsdManager.ResolveListener {
        private final DiscoveryManager owner;

        ServiceResolveListener(DiscoveryManager owner) {
            this.owner = owner;
        }

        @Override
        public void onResolveFailed(NsdServiceInfo serviceInfo, int errorCode) {
            owner.onResolveFailed();
        }

        @Override
        public void onServiceResolved(NsdServiceInfo resolved) {
            owner.onResolved(resolved);
        }
    }
}
