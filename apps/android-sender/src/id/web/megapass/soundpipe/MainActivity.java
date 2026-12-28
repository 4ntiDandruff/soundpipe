package id.web.megapass.soundpipe;

import android.Manifest;
import android.annotation.SuppressLint;
import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.graphics.Insets;
import android.media.projection.MediaProjectionConfig;
import android.media.projection.MediaProjectionManager;
import android.net.Uri;
import android.os.Build;
import android.os.Bundle;
import android.os.Handler;
import android.os.Looper;
import android.os.PowerManager;
import android.os.VibrationAttributes;
import android.os.VibrationEffect;
import android.os.Vibrator;
import android.os.VibratorManager;
import android.view.KeyEvent;
import android.provider.Settings;
import android.util.Log;
import android.view.View;
import android.view.WindowInsets;
import android.view.WindowInsetsController;
import android.webkit.JavascriptInterface;
import android.webkit.WebSettings;
import android.webkit.WebView;
import android.webkit.WebViewClient;
import java.util.ArrayList;
import java.util.List;
import java.util.concurrent.ExecutorService;
import java.util.concurrent.Executors;
import org.json.JSONArray;
import org.json.JSONObject;

public final class MainActivity extends Activity implements SoundPipeService.Callback {
    private static final String TAG = "SoundPipe.Activity";
    private static final String DEVELOPER_URL = "https://megapass.web.id/teknisi/";
    private static final int REQ_PERMISSIONS = 1001;
    private static final int REQ_MEDIA_PROJECTION = 1002;
    private static final int REQ_CAMERA_PERMISSION = 1003;
    private static final int REQ_QR_SCAN = 1004;

    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private final ExecutorService bgPool = Executors.newCachedThreadPool();
    private final ExecutorService volExec = Executors.newSingleThreadExecutor();
    private WebView webView;
    private PeerStore peerStore;
    private DiscoveryManager discoveryManager;
    private Vibrator vibrator;
    private volatile int pendingStandaloneVol = -1;
    private volatile boolean cachedServerMuted = false;
    private final Runnable sendStandaloneVolTask =
            () -> {
                if (volExec.isShutdown() || peerStore == null) return;
                JSONObject peer = peerStore.findPeer(peerStore.getSelectedPeerId());
                if (peer == null) return;
                volExec.execute(
                        () -> {
                            int target = pendingStandaloneVol;
                            if (target < 0) return;
                            String raw =
                                    NativeBridge.nativeSetRemoteOutputVolumeStandalone(
                                            peer.toString(), target);
                            try {
                                JSONObject resp = new JSONObject(raw);
                                if (resp.optBoolean("ok", false)
                                        && !resp.isNull("volume_pct")
                                        && pendingStandaloneVol == target) {
                                    int confirmed =
                                            Math.max(
                                                    0,
                                                    Math.min(100, resp.optInt("volume_pct", target)));
                                    peerStore.setVolumePct(confirmed);
                                }
                            } catch (Exception ignored) {
                            }
                        });
            };

    private void syncServerVolumeFromPeerAsync() {
        if (volExec.isShutdown() || peerStore == null || SoundPipeService.isRunningStreaming()) {
            return;
        }
        JSONObject peer = peerStore.findPeer(peerStore.getSelectedPeerId());
        if (peer == null) return;
        volExec.execute(
                () -> {
                    String raw = NativeBridge.nativeGetRemoteOutputVolumeStandalone(peer.toString());
                    try {
                        JSONObject resp = new JSONObject(raw);
                        if (resp.optBoolean("ok", false) && !resp.isNull("volume_pct")) {
                            int v = Math.max(0, Math.min(100, resp.optInt("volume_pct", 100)));
                            boolean m = resp.optBoolean("muted", false);
                            boolean changed = v != peerStore.getVolumePct() || m != cachedServerMuted;
                            peerStore.setVolumePct(v);
                            cachedServerMuted = m;
                            if (changed) {
                                runOnUiThread(this::pushStateToWebView);
                            }
                        }
                    } catch (Exception ignored) {
                    }
                });
    }

    @SuppressWarnings("deprecation")
    private void initVibrator() {
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                VibratorManager vm = (VibratorManager) getSystemService(VIBRATOR_MANAGER_SERVICE);
                if (vm != null) {
                    vibrator = vm.getDefaultVibrator();
                }
            } else {
                vibrator = (Vibrator) getSystemService(VIBRATOR_SERVICE);
            }
        } catch (Exception e) {
            Log.w(TAG, "Vibrator init warning", e);
        }
    }

    @SuppressWarnings("deprecation")
    private void triggerHaptic(String style) {
        Vibrator vib = this.vibrator;
        if (vib == null || !vib.hasVibrator()) return;
        try {
            int effectId;
            if ("tick".equals(style)) {
                effectId = VibrationEffect.EFFECT_TICK;
            } else if ("heavy".equals(style)) {
                effectId = VibrationEffect.EFFECT_HEAVY_CLICK;
            } else {
                effectId = VibrationEffect.EFFECT_CLICK;
            }
            VibrationEffect effect = VibrationEffect.createPredefined(effectId);
            if (Build.VERSION.SDK_INT >= 33) {
                VibrationAttributes attrs =
                        new VibrationAttributes.Builder()
                                .setUsage(VibrationAttributes.USAGE_TOUCH)
                                .build();
                vib.vibrate(effect, attrs);
            } else {
                vib.vibrate(effect);
            }
        } catch (Exception e) {
            Log.w(TAG, "Haptic feedback warning", e);
        }
    }

    private void dispatchVolumeChange(int pct) {
        int clamped = Math.max(0, Math.min(100, pct));
        peerStore.setVolumePct(clamped);
        if (clamped > 0 && cachedServerMuted) {
            cachedServerMuted = false;
        }
        SoundPipeService svc = SoundPipeService.getInstance();
        if (svc != null && SoundPipeService.isRunningStreaming()) {
            svc.applyVolumePct(clamped, true);
        } else {
            pendingStandaloneVol = clamped;
            mainHandler.removeCallbacks(sendStandaloneVolTask);
            mainHandler.postDelayed(sendStandaloneVolTask, 70L);
            pushStateToWebView();
        }
    }

    private void dispatchMuteChange(boolean muted) {
        cachedServerMuted = muted;
        SoundPipeService svc = SoundPipeService.getInstance();
        if (svc != null && SoundPipeService.isRunningStreaming()) {
            svc.applyMuted(muted);
            return;
        }
        pushStateToWebView();
        if (volExec.isShutdown() || peerStore == null) return;
        JSONObject peer = peerStore.findPeer(peerStore.getSelectedPeerId());
        if (peer == null) return;
        volExec.execute(
                () -> {
                    String raw = NativeBridge.nativeSetRemoteMuteStandalone(peer.toString(), muted);
                    try {
                        JSONObject resp = new JSONObject(raw);
                        if (resp.optBoolean("ok", false)) {
                            if (!resp.isNull("volume_pct")) {
                                peerStore.setVolumePct(
                                        Math.max(0, Math.min(100, resp.optInt("volume_pct", 100))));
                            }
                            cachedServerMuted = resp.optBoolean("muted", muted);
                            runOnUiThread(this::pushStateToWebView);
                        }
                    } catch (Exception ignored) {
                    }
                });
    }

    private void launchQrScanner() {
        if (checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            requestPermissions(new String[] {Manifest.permission.CAMERA}, REQ_CAMERA_PERMISSION);
            return;
        }
        startActivityForResult(new Intent(this, QrScannerActivity.class), REQ_QR_SCAN);
    }

    private String pendingStartPeerId = "";
    private String pendingStartSource = "media";
    private String pendingStartTransport = "lan_pcm";

    @SuppressLint("SetJavaScriptEnabled")
    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        peerStore = new PeerStore(this);
        discoveryManager =
                new DiscoveryManager(
                        this, servers -> runOnUiThread(this::pushStateToWebView));

        webView = new WebView(this);
        webView.setBackgroundColor(Color.BLACK);
        WebSettings ws = webView.getSettings();
        ws.setJavaScriptEnabled(true);
        ws.setDomStorageEnabled(true);
        ws.setAllowFileAccess(true);
        ws.setAllowContentAccess(false);
        ws.setBuiltInZoomControls(false);
        ws.setDisplayZoomControls(false);
        ws.setTextZoom(100);
        ws.setCacheMode(WebSettings.LOAD_NO_CACHE);
        initVibrator();
        webView.setOverScrollMode(View.OVER_SCROLL_NEVER);
        webView.addJavascriptInterface(new JsBridge(this), "SoundPipeBridge");
        webView.setWebViewClient(new LocalWebViewClient(this));

        // Apply exact system bar + display cutout + soft keyboard insets across Android 10-17
        webView.setOnApplyWindowInsetsListener(
                (v, insets) -> {
                    if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
                        Insets bars =
                                insets.getInsets(
                                        WindowInsets.Type.systemBars()
                                                | WindowInsets.Type.displayCutout()
                                                | WindowInsets.Type.ime());
                        v.setPadding(bars.left, bars.top, bars.right, bars.bottom);
                        return WindowInsets.CONSUMED;
                    }
                    return insets;
                });

        setContentView(webView);
        applySystemBarTheme(peerStore.getTheme());
        webView.loadUrl("file:///android_asset/ui/index.html");
    }

    @Override
    protected void onResume() {
        super.onResume();
        SoundPipeService.setCallback(this);
        discoveryManager.start();
        pushStateToWebView();
        syncServerVolumeFromPeerAsync();
    }

    @Override
    protected void onPause() {
        SoundPipeService.setCallback(null);
        discoveryManager.stop();
        super.onPause();
    }

    @Override
    public boolean onKeyDown(int keyCode, KeyEvent event) {
        boolean hasTarget =
                SoundPipeService.isRunningStreaming()
                        || peerStore.findPeer(peerStore.getSelectedPeerId()) != null;
        if (hasTarget) {
            if (keyCode == KeyEvent.KEYCODE_VOLUME_UP) {
                SoundPipeService svc = SoundPipeService.getInstance();
                int base =
                        (svc != null && SoundPipeService.isRunningStreaming())
                                ? svc.getActiveVolumePct()
                                : peerStore.getVolumePct();
                dispatchVolumeChange(base + 5);
                triggerHaptic("tick");
                return true;
            }
            if (keyCode == KeyEvent.KEYCODE_VOLUME_DOWN) {
                SoundPipeService svc = SoundPipeService.getInstance();
                int base =
                        (svc != null && SoundPipeService.isRunningStreaming())
                                ? svc.getActiveVolumePct()
                                : peerStore.getVolumePct();
                dispatchVolumeChange(base - 5);
                triggerHaptic("tick");
                return true;
            }
        }
        return super.onKeyDown(keyCode, event);
    }

    @Override
    @SuppressWarnings("deprecation")
    public void onBackPressed() {
        if (webView != null) {
            webView.evaluateJavascript(
                    "window.__soundpipeHandleBack ? window.__soundpipeHandleBack() : 'none'",
                    val -> {
                        if (!"\"closed\"".equals(val)) {
                            moveTaskToBack(true);
                        }
                    });
            return;
        }
        moveTaskToBack(true);
    }

    @Override
    protected void onDestroy() {
        mainHandler.removeCallbacks(sendStandaloneVolTask);
        discoveryManager.stop();
        volExec.shutdownNow();
        bgPool.shutdownNow();
        if (webView != null) {
            webView.destroy();
        }
        super.onDestroy();
    }

    @SuppressWarnings("deprecation")
    private void applySystemBarTheme(String theme) {
        boolean light = "light".equals(theme);
        int bgColor = light ? 0xFFF8FAFC : 0xFF000000;
        getWindow().setStatusBarColor(bgColor);
        getWindow().setNavigationBarColor(bgColor);
        if (webView != null) {
            webView.setBackgroundColor(bgColor);
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            WindowInsetsController ctrl = getWindow().getInsetsController();
            if (ctrl != null) {
                int mask =
                        WindowInsetsController.APPEARANCE_LIGHT_STATUS_BARS
                                | WindowInsetsController.APPEARANCE_LIGHT_NAVIGATION_BARS;
                ctrl.setSystemBarsAppearance(light ? mask : 0, mask);
            }
        }
    }

    private boolean isBatteryUnrestricted() {
        PowerManager pm = (PowerManager) getSystemService(Context.POWER_SERVICE);
        return pm != null && pm.isIgnoringBatteryOptimizations(getPackageName());
    }

    private String buildStateJson() {
        try {
            JSONObject obj = new JSONObject();
            obj.put("theme", peerStore.getTheme());
            obj.put("lang", peerStore.getLang());
            SoundPipeService svc = SoundPipeService.getInstance();
            boolean active = svc != null && SoundPipeService.isRunningStreaming();
            obj.put("source_mode", active ? svc.getActiveSourceMode() : peerStore.getSourceMode());
            obj.put(
                    "transport_mode",
                    active ? svc.getActiveTransportMode() : peerStore.getTransportMode());
            obj.put("lan_buffer_ms", peerStore.getLanBufferMs());
            obj.put("wan_buffer_ms", peerStore.getWanBufferMs());
            obj.put("wan_bitrate_kbps", peerStore.getWanBitrateKbps());
            obj.put("volume_pct", active ? svc.getActiveVolumePct() : peerStore.getVolumePct());
            obj.put("muted", active ? svc.isActiveMuted() : cachedServerMuted);
            obj.put("auto_mute_phone", peerStore.getAutoMutePhone());
            obj.put(
                    "selected_peer_id",
                    active && !svc.getActivePeerId().isEmpty()
                            ? svc.getActivePeerId()
                            : peerStore.getSelectedPeerId());
            obj.put("peers", peerStore.loadPeers());
            obj.put("discovered", discoveryManager != null ? discoveryManager.snapshot() : new JSONArray());
            obj.put("battery_unrestricted", isBatteryUnrestricted());
            obj.put("streaming", active);
            obj.put("connected", active && svc.isConnected());
            boolean rxActive = svc != null && SoundPipeService.isRunningReceiver();
            obj.put("receiver_running", rxActive);
            obj.put("receiver_telemetry", rxActive ? svc.latestReceiverTelemetryJson() : "{}");
            return obj.toString();
        } catch (Exception e) {
            return "{}";
        }
    }

    private void evalJs(String script) {
        runOnUiThread(
                () -> {
                    if (webView != null) {
                        webView.evaluateJavascript(script, null);
                    }
                });
    }

    private void pushStateToWebView() {
        String quoted = JSONObject.quote(buildStateJson());
        evalJs("window.__soundpipeOnState && window.__soundpipeOnState(" + quoted + ");");
    }

    private void pushToast(String kind, String msg) {
        evalJs(
                "window.__soundpipeOnToast && window.__soundpipeOnToast("
                        + JSONObject.quote(kind)
                        + ","
                        + JSONObject.quote(msg)
                        + ");");
    }

    @Override
    public void onServiceStateChanged() {
        pushStateToWebView();
    }

    @Override
    public void onTelemetry(String telemetryJson) {
        String quoted = JSONObject.quote(telemetryJson);
        evalJs("window.__soundpipeOnTelemetry && window.__soundpipeOnTelemetry(" + quoted + ");");
    }

    @Override
    public void onServiceError(String message) {
        pushToast("bad", message);
        pushStateToWebView();
    }

    private void beginStartFlow(String peerId, String sourceMode, String transportMode) {
        pendingStartPeerId = peerId;
        pendingStartSource = sourceMode;
        pendingStartTransport = transportMode;

        List<String> needed = new ArrayList<>();
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO)
                != PackageManager.PERMISSION_GRANTED) {
            needed.add(Manifest.permission.RECORD_AUDIO);
        }
        if (Build.VERSION.SDK_INT >= 33
                && checkSelfPermission(Manifest.permission.POST_NOTIFICATIONS)
                        != PackageManager.PERMISSION_GRANTED) {
            needed.add(Manifest.permission.POST_NOTIFICATIONS);
        }

        if (!needed.isEmpty()) {
            requestPermissions(needed.toArray(new String[0]), REQ_PERMISSIONS);
            return;
        }
        continueStartAfterPermissions();
    }

    private void continueStartAfterPermissions() {
        if ("mic".equals(pendingStartSource)) {
            Intent svc = new Intent(this, SoundPipeService.class);
            svc.setAction(SoundPipeService.ACTION_START);
            svc.putExtra(SoundPipeService.EXTRA_PEER_ID, pendingStartPeerId);
            svc.putExtra(SoundPipeService.EXTRA_SOURCE_MODE, "mic");
            svc.putExtra(SoundPipeService.EXTRA_TRANSPORT_MODE, pendingStartTransport);
            startForegroundService(svc);
            return;
        }

        MediaProjectionManager mpm =
                (MediaProjectionManager) getSystemService(Context.MEDIA_PROJECTION_SERVICE);
        if (mpm == null) {
            pushToast("bad", "MediaProjection unavailable on this device");
            return;
        }
        Intent captureIntent =
                Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE
                        ? mpm.createScreenCaptureIntent(
                                MediaProjectionConfig.createConfigForDefaultDisplay())
                        : mpm.createScreenCaptureIntent();
        startActivityForResult(captureIntent, REQ_MEDIA_PROJECTION);
    }

    @Override
    public void onRequestPermissionsResult(
            int requestCode, String[] permissions, int[] grantResults) {
        super.onRequestPermissionsResult(requestCode, permissions, grantResults);
        if (requestCode == REQ_CAMERA_PERMISSION) {
            if (checkSelfPermission(Manifest.permission.CAMERA) == PackageManager.PERMISSION_GRANTED) {
                startActivityForResult(new Intent(this, QrScannerActivity.class), REQ_QR_SCAN);
            } else {
                pushToast("bad", "Camera permission is required to scan QR");
            }
            return;
        }
        if (requestCode != REQ_PERMISSIONS) return;
        if (checkSelfPermission(Manifest.permission.RECORD_AUDIO)
                != PackageManager.PERMISSION_GRANTED) {
            pushToast("bad", "Audio permission is required to stream");
            pushStateToWebView();
            return;
        }
        continueStartAfterPermissions();
    }

    @Override
    protected void onActivityResult(int requestCode, int resultCode, Intent data) {
        super.onActivityResult(requestCode, resultCode, data);
        if (requestCode == REQ_QR_SCAN) {
            if (resultCode == RESULT_OK && data != null) {
                String addr = data.getStringExtra(QrScannerActivity.EXTRA_ADDR);
                String pin = data.getStringExtra(QrScannerActivity.EXTRA_PIN);
                if (addr != null && pin != null && !addr.isEmpty() && pin.length() == 6) {
                    evalJs(
                            "window.__soundpipeOnQrScanned && window.__soundpipeOnQrScanned("
                                    + JSONObject.quote(addr)
                                    + ","
                                    + JSONObject.quote(pin)
                                    + ");");
                }
            }
            return;
        }
        if (requestCode != REQ_MEDIA_PROJECTION) return;
        if (resultCode != RESULT_OK || data == null) {
            pushToast("bad", "Media audio permission cancelled");
            pushStateToWebView();
            return;
        }
        Intent svc = new Intent(this, SoundPipeService.class);
        svc.setAction(SoundPipeService.ACTION_START);
        svc.putExtra(SoundPipeService.EXTRA_PEER_ID, pendingStartPeerId);
        svc.putExtra(SoundPipeService.EXTRA_SOURCE_MODE, "media");
        svc.putExtra(SoundPipeService.EXTRA_TRANSPORT_MODE, pendingStartTransport);
        svc.putExtra(SoundPipeService.EXTRA_RESULT_CODE, resultCode);
        svc.putExtra(SoundPipeService.EXTRA_RESULT_DATA, data);
        startForegroundService(svc);
    }

    private static final class LocalWebViewClient extends WebViewClient {
        private final MainActivity host;

        LocalWebViewClient(MainActivity host) {
            this.host = host;
        }

        @Override
        public void onPageFinished(WebView view, String url) {
            host.applySystemBarTheme(host.peerStore.getTheme());
            host.pushStateToWebView();
        }
    }

    private static final class TestMeterPoller implements Runnable {
        private final MainActivity host;
        private volatile boolean active = true;

        TestMeterPoller(MainActivity host) {
            this.host = host;
        }

        void stop() {
            active = false;
            host.mainHandler.removeCallbacks(this);
        }

        @Override
        public void run() {
            if (!active) return;
            host.onTelemetry(NativeBridge.nativeGetTelemetryJson(0));
            host.mainHandler.postDelayed(this, 50L);
        }
    }

    private static final class JsBridge {
        private final MainActivity host;

        JsBridge(MainActivity host) {
            this.host = host;
        }

        @JavascriptInterface
        public String getStateJson() {
            return host.buildStateJson();
        }

        @JavascriptInterface
        public void startStreaming(String peerId, String sourceMode, String transportMode) {
            host.peerStore.setSelectedPeerId(peerId);
            host.peerStore.setSourceMode(sourceMode);
            host.peerStore.setTransportMode(transportMode);
            host.runOnUiThread(() -> host.beginStartFlow(peerId, sourceMode, transportMode));
        }

        @JavascriptInterface
        public void stopStreaming() {
            host.runOnUiThread(
                    () -> {
                        Intent svc = new Intent(host, SoundPipeService.class);
                        svc.setAction(SoundPipeService.ACTION_STOP);
                        host.startService(svc);
                    });
        }

        @JavascriptInterface
        public void setSourceMode(String sourceMode) {
            host.runOnUiThread(
                    () -> {
                        if (!SoundPipeService.isRunningStreaming()) {
                            host.peerStore.setSourceMode(sourceMode);
                            host.pushStateToWebView();
                            return;
                        }
                        if ("mic".equals(sourceMode)) {
                            Intent svc = new Intent(host, SoundPipeService.class);
                            svc.setAction(SoundPipeService.ACTION_SWITCH_MIC);
                            host.startService(svc);
                        } else {
                            // Do not persist "media" until MediaProjection consent succeeds
                            host.beginStartFlow(
                                    host.peerStore.getSelectedPeerId(),
                                    "media",
                                    host.peerStore.getTransportMode());
                        }
                    });
        }

        @JavascriptInterface
        public void setTransportMode(String transportMode) {
            host.peerStore.setTransportMode(transportMode);
            host.runOnUiThread(
                    () -> {
                        if (SoundPipeService.isRunningStreaming()) {
                            Intent svc = new Intent(host, SoundPipeService.class);
                            svc.setAction(SoundPipeService.ACTION_SWITCH_TRANSPORT);
                            svc.putExtra(SoundPipeService.EXTRA_TRANSPORT_MODE, transportMode);
                            host.startService(svc);
                        } else {
                            host.pushStateToWebView();
                        }
                    });
        }

        @JavascriptInterface
        public void selectPeer(String peerId) {
            host.peerStore.setSelectedPeerId(peerId);
            host.runOnUiThread(
                    () -> {
                        if (SoundPipeService.isRunningStreaming()) {
                            Intent svc = new Intent(host, SoundPipeService.class);
                            svc.setAction(SoundPipeService.ACTION_SWITCH_PEER);
                            svc.putExtra(SoundPipeService.EXTRA_PEER_ID, peerId);
                            host.startService(svc);
                        } else {
                            host.pushStateToWebView();
                            host.syncServerVolumeFromPeerAsync();
                        }
                    });
        }

        @JavascriptInterface
        public void pairReceiver(String hostPort, String pin) {
            if (host.bgPool.isShutdown()) return;
            host.bgPool.execute(
                    () -> {
                        String deviceName = Build.MODEL != null ? Build.MODEL : "Android";
                        String raw = NativeBridge.nativePair(hostPort, pin, deviceName);
                        try {
                            JSONObject res = new JSONObject(raw);
                            if (res.optBoolean("ok", false)) {
                                JSONObject peer = res.optJSONObject("peer");
                                if (peer != null) {
                                    host.peerStore.upsertPeer(peer);
                                }
                            }
                        } catch (Exception e) {
                            Log.w(TAG, "Pair response parse warning", e);
                        }
                        host.evalJs(
                                "window.__soundpipeOnPairResult && window.__soundpipeOnPairResult("
                                        + JSONObject.quote(raw)
                                        + ");");
                        host.runOnUiThread(host::pushStateToWebView);
                    });
        }

        @JavascriptInterface
        public void revokePeer(String peerId) {
            host.peerStore.removePeer(peerId);
            host.runOnUiThread(
                    () -> {
                        SoundPipeService svcInst = SoundPipeService.getInstance();
                        if (svcInst != null
                                && SoundPipeService.isRunningStreaming()
                                && peerId != null
                                && peerId.equals(svcInst.getActivePeerId())) {
                            Intent svc = new Intent(host, SoundPipeService.class);
                            svc.setAction(SoundPipeService.ACTION_STOP);
                            host.startService(svc);
                        } else {
                            host.pushStateToWebView();
                        }
                    });
        }

        @JavascriptInterface
        public void restorePeer(String peerJson) {
            try {
                host.peerStore.upsertPeer(new JSONObject(peerJson));
            } catch (Exception e) {
                Log.w(TAG, "Peer restore JSON warning", e);
            }
            host.runOnUiThread(host::pushStateToWebView);
        }

        @JavascriptInterface
        public void triggerTestTone() {
            if (host.bgPool.isShutdown()) return;
            host.bgPool.execute(
                    () -> {
                        String raw;
                        boolean wasLive = false;
                        SoundPipeService svc = SoundPipeService.getInstance();
                        if (svc != null && SoundPipeService.isRunningStreaming()) {
                            wasLive = true;
                            raw = svc.triggerLiveTestTone();
                        } else {
                            JSONObject peer = host.peerStore.findPeer(host.peerStore.getSelectedPeerId());
                            if (peer == null) {
                                raw = "{\"ok\":false,\"error\":\"Select or pair a receiver first\"}";
                            } else {
                                String mode = host.peerStore.getTransportMode();
                                int jitter =
                                        "wan_opus".equals(mode)
                                                ? host.peerStore.getWanBufferMs()
                                                : host.peerStore.getLanBufferMs();
                                final TestMeterPoller poller = new TestMeterPoller(host);
                                host.mainHandler.post(poller);
                                try {
                                    raw =
                                            NativeBridge.nativePlayStandaloneTestTone(
                                                    peer.toString(),
                                                    mode,
                                                    jitter,
                                                    host.peerStore.getWanBitrateKbps());
                                } finally {
                                    poller.stop();
                                    host.onTelemetry(NativeBridge.nativeGetTelemetryJson(0));
                                }
                            }
                        }
                        host.evalJs(
                                "window.__soundpipeOnTestDone && window.__soundpipeOnTestDone("
                                        + JSONObject.quote(raw)
                                        + ","
                                        + (wasLive ? "true" : "false")
                                        + ");");
                    });
        }

        @JavascriptInterface
        public void setVolumePct(int pct) {
            host.runOnUiThread(() -> host.dispatchVolumeChange(pct));
        }

        @JavascriptInterface
        public void setMuted(boolean muted) {
            host.runOnUiThread(() -> host.dispatchMuteChange(muted));
        }

        @JavascriptInterface
        public void startQrScan() {
            host.runOnUiThread(host::launchQrScanner);
        }

        @JavascriptInterface
        public void setAutoMutePhone(boolean enabled) {
            host.peerStore.setAutoMutePhone(enabled);
            host.runOnUiThread(
                    () -> {
                        SoundPipeService svc = SoundPipeService.getInstance();
                        if (svc != null && SoundPipeService.isRunningStreaming()) {
                            svc.syncAutoMutePhoneSetting();
                        } else {
                            host.pushStateToWebView();
                        }
                    });
        }

        @JavascriptInterface
        public void setPreferences(
                String theme, String lang, int lanBufMs, int wanBufMs, int wanBitrateKbps) {
            host.peerStore.savePreferences(theme, lang, lanBufMs, wanBufMs, wanBitrateKbps);
            host.runOnUiThread(
                    () -> {
                        host.applySystemBarTheme(theme);
                        host.pushStateToWebView();
                    });
        }

        @JavascriptInterface
        public void refreshDiscovery() {
            host.runOnUiThread(
                    () -> {
                        if (host.discoveryManager != null) {
                            host.discoveryManager.restart();
                        }
                    });
        }

        @JavascriptInterface
        @SuppressLint("BatteryLife")
        public void openBatteryOptimization() {
            host.runOnUiThread(
                    () -> {
                        try {
                            Intent i =
                                    new Intent(
                                            Settings.ACTION_REQUEST_IGNORE_BATTERY_OPTIMIZATIONS);
                            i.setData(Uri.parse("package:" + host.getPackageName()));
                            host.startActivity(i);
                        } catch (Exception e) {
                            try {
                                host.startActivity(
                                        new Intent(Settings.ACTION_IGNORE_BATTERY_OPTIMIZATION_SETTINGS));
                            } catch (Exception e2) {
                                Log.w(TAG, "Battery settings fallback unavailable", e2);
                                host.pushToast("bad", "Battery settings unavailable");
                            }
                        }
                    });
        }

        @JavascriptInterface
        public void haptic(String style) {
            host.triggerHaptic(style);
        }


        @JavascriptInterface
        public void startReceiver() {
            host.runOnUiThread(() -> {
                Intent intent = new Intent(host, SoundPipeService.class);
                intent.setAction(SoundPipeService.ACTION_START_RECEIVER);
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    host.startForegroundService(intent);
                } else {
                    host.startService(intent);
                }
            });
        }

        @JavascriptInterface
        public void stopReceiver() {
            host.runOnUiThread(() -> {
                SoundPipeService svc = SoundPipeService.getInstance();
                if (svc != null) {
                    svc.stopReceiverMode();
                } else {
                    Intent intent = new Intent(host, SoundPipeService.class);
                    intent.setAction(SoundPipeService.ACTION_STOP_RECEIVER);
                    host.startService(intent);
                }
            });
        }

        @JavascriptInterface
        public String startReceiverPairing() {
            SoundPipeService svc = SoundPipeService.getInstance();
            if (svc == null) {
                return "{\"ok\":false,\"error\":\"Service not ready\"}";
            }
            return svc.startReceiverPairing();
        }

        @JavascriptInterface
        public void stopReceiverPairing() {
            SoundPipeService svc = SoundPipeService.getInstance();
            if (svc != null) {
                svc.stopReceiverPairing();
            }
        }

        @JavascriptInterface
        public void setReceiverSenderTrim(int senderId, int trimPct) {
            SoundPipeService svc = SoundPipeService.getInstance();
            if (svc != null) {
                svc.setReceiverSenderTrim(senderId, trimPct);
            }
        }

        @JavascriptInterface
        public void setReceiverSenderMuted(int senderId, boolean muted) {
            SoundPipeService svc = SoundPipeService.getInstance();
            if (svc != null) {
                svc.setReceiverSenderMuted(senderId, muted);
            }
        }

        @JavascriptInterface
        public void setReceiverDuckingEnabled(boolean enabled) {
            SoundPipeService svc = SoundPipeService.getInstance();
            if (svc != null) {
                svc.setReceiverDuckingEnabled(enabled);
            }
        }

        @JavascriptInterface
        public void setReceiverVolumePct(int pct) {
            SoundPipeService svc = SoundPipeService.getInstance();
            if (svc != null) {
                svc.setReceiverLocalVolumePct(pct);
            }
        }

        @JavascriptInterface
        public void setReceiverMuted(boolean muted) {
            SoundPipeService svc = SoundPipeService.getInstance();
            if (svc != null) {
                svc.setReceiverLocalMuted(muted);
            }
        }

        @JavascriptInterface
        public String getReceiverTelemetryJson() {
            SoundPipeService svc = SoundPipeService.getInstance();
            return svc != null ? svc.latestReceiverTelemetryJson() : "{}";
        }


        @JavascriptInterface
        public void checkForUpdate() {
            new Thread(() -> {
                String json = UpdateChecker.checkLatestJson(host);
                host.evalJs("window.__soundpipeOnUpdateCheck && window.__soundpipeOnUpdateCheck("
                        + JSONObject.quote(json) + ");");
            }, "sp-ota-check").start();
        }

        @JavascriptInterface
        public void installUpdate(String apkUrl, String sha256) {
            new Thread(() -> {
                String json = UpdateChecker.downloadAndLaunchInstaller(host, apkUrl, sha256);
                host.evalJs("window.__soundpipeOnUpdateInstall && window.__soundpipeOnUpdateInstall("
                        + JSONObject.quote(json) + ");");
            }, "sp-ota-install").start();
        }

        @JavascriptInterface
        public void openDeveloperPage() {
            host.runOnUiThread(
                    () -> {
                        try {
                            Intent i = new Intent(Intent.ACTION_VIEW, Uri.parse(DEVELOPER_URL));
                            host.startActivity(i);
                        } catch (Exception e) {
                            host.pushToast("bad", "No browser available");
                        }
                    });
        }
    }
}
