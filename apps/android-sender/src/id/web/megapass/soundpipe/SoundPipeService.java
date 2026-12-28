package id.web.megapass.soundpipe;

import android.app.Activity;
import android.app.Notification;
import android.app.NotificationChannel;
import android.app.NotificationManager;
import android.app.PendingIntent;
import android.app.Service;
import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.content.pm.ServiceInfo;
import android.media.AudioManager;
import android.media.AudioPlaybackConfiguration;
import android.media.MediaMetadata;
import android.media.VolumeProvider;
import android.media.projection.MediaProjection;
import android.media.session.MediaSession;
import android.media.session.PlaybackState;
import android.media.projection.MediaProjectionManager;
import android.net.wifi.WifiManager;
import android.os.Build;
import android.os.Handler;
import android.os.IBinder;
import android.os.Looper;
import android.os.PowerManager;
import android.os.VibrationAttributes;
import android.os.VibrationEffect;
import android.os.Vibrator;
import android.os.VibratorManager;
import android.util.Log;
import java.util.List;
import java.util.concurrent.Executors;
import java.util.concurrent.ScheduledExecutorService;
import java.util.concurrent.ScheduledFuture;
import java.util.concurrent.TimeUnit;
import org.json.JSONObject;

public final class SoundPipeService extends Service {
    private static final String TAG = "SoundPipe.Service";

    public static final String ACTION_START = "id.web.megapass.soundpipe.ACTION_START";
    public static final String ACTION_STOP = "id.web.megapass.soundpipe.ACTION_STOP";
    public static final String ACTION_SWITCH_MIC = "id.web.megapass.soundpipe.ACTION_SWITCH_MIC";
    public static final String ACTION_SWITCH_TRANSPORT =
            "id.web.megapass.soundpipe.ACTION_SWITCH_TRANSPORT";
    public static final String ACTION_SWITCH_PEER = "id.web.megapass.soundpipe.ACTION_SWITCH_PEER";
    public static final String ACTION_SET_VOLUME = "id.web.megapass.soundpipe.ACTION_SET_VOLUME";
    public static final String ACTION_VOL_UP = "id.web.megapass.soundpipe.ACTION_VOL_UP";
    public static final String ACTION_VOL_DOWN = "id.web.megapass.soundpipe.ACTION_VOL_DOWN";
    public static final String ACTION_TOGGLE_MUTE = "id.web.megapass.soundpipe.ACTION_TOGGLE_MUTE";
    public static final String ACTION_SET_MUTE = "id.web.megapass.soundpipe.ACTION_SET_MUTE";
    public static final String ACTION_START_RECEIVER = "id.web.megapass.soundpipe.ACTION_START_RECEIVER";
    public static final String ACTION_STOP_RECEIVER = "id.web.megapass.soundpipe.ACTION_STOP_RECEIVER";
    private static final int DEFAULT_CTRL_PORT = 47100;
    private static final int DEFAULT_MEDIA_PORT = 47101;

    public static final String EXTRA_PEER_ID = "peer_id";
    public static final String EXTRA_VOLUME_PCT = "volume_pct";
    public static final String EXTRA_MUTED = "muted";
    public static final String EXTRA_SOURCE_MODE = "source_mode";
    public static final String EXTRA_TRANSPORT_MODE = "transport_mode";
    public static final String EXTRA_RESULT_CODE = "result_code";
    public static final String EXTRA_RESULT_DATA = "result_data";

    private static final String CHANNEL_ID = "soundpipe_sender_live";
    private static final int NOTIF_ID = 47101;

    public interface Callback {
        void onServiceStateChanged();

        void onTelemetry(String telemetryJson);

        void onServiceError(String message);
    }

    private static volatile SoundPipeService activeInstance;
    private static volatile Callback uiCallback;

    private final Object lock = new Object();
    private final AudioCaptureEngine captureEngine = new AudioCaptureEngine();
    private final Handler mainHandler = new Handler(Looper.getMainLooper());
    private ScheduledExecutorService scheduler;
    private ScheduledFuture<?> telemetryTask;

    private PeerStore peerStore;
    private PowerManager.WakeLock wakeLock;
    private WifiManager.WifiLock wifiLock;
    private MediaProjection mediaProjection;
    private MediaProjection.Callback projectionCallback;
    private MediaSession mediaSession;
    private RemoteVolumeProvider remoteVolumeProvider;
    private PlaybackPriorityCallback playbackPriorityCallback;
    private Vibrator vibrator;
    private VolumeGuardReceiver volumeGuardReceiver;
    private boolean volumeGuardRegistered = false;
    private volatile long lastMuteEnforceMs = 0L;
    private volatile long lastLocalVolEditMs = 0L;
    private volatile long lastLocalMuteEditMs = 0L;
    private int savedPhoneMediaVolume = -1;
    private boolean phoneSpeakerMutedByUs = false;

    private volatile long nativeHandle = 0;
    private volatile boolean streaming = false;
    private volatile boolean receiverRunning = false;
    private volatile long receiverHandle = 0;
    private volatile String latestReceiverTelemetry = "{}";
    private volatile boolean receiverDuckingEnabled = true;
    private ReceiverAudioTrackRunner receiverRunner;
    private DiscoveryManager receiverDiscovery;
    private ScheduledFuture<?> receiverPollTask;
    private volatile String activePeerId = "";
    private volatile String activePeerName = "";
    private volatile String activeSourceMode = "media";
    private volatile String activeTransportMode = "lan_pcm";
    private volatile int activeVolumePct = 100;
    private volatile boolean activeMuted = false;

    public static void setCallback(Callback cb) {
        uiCallback = cb;
    }

    public static SoundPipeService getInstance() {
        return activeInstance;
    }

    public static boolean isRunningStreaming() {
        SoundPipeService s = activeInstance;
        return s != null && s.streaming;
    }

    public static boolean isRunningReceiver() {
        SoundPipeService s = activeInstance;
        return s != null && s.receiverRunning;
    }

    public String getActivePeerId() {
        return activePeerId;
    }

    public String getActiveSourceMode() {
        return activeSourceMode;
    }

    public String getActiveTransportMode() {
        return activeTransportMode;
    }

    public int getActiveVolumePct() {
        return activeVolumePct;
    }

    public boolean isActiveMuted() {
        return activeMuted;
    }

    public void applyMuted(boolean muted) {
        this.lastLocalMuteEditMs = System.currentTimeMillis();
        this.activeMuted = muted;
        long h = this.nativeHandle;
        if (h != 0) {
            NativeBridge.nativeSetRemoteMute(h, muted);
        }
        syncVolumeWidgets(this.activeVolumePct);
        notifyStateChanged();
    }

    public static float cubicGainFromPct(int pct) {
        int c = Math.max(0, Math.min(100, pct));
        float v = c / 100.0f;
        return v * v * v;
    }

    public void applyVolumePct(int pct, boolean persist) {
        int clamped = Math.max(0, Math.min(100, pct));
        this.lastLocalVolEditMs = System.currentTimeMillis();
        this.activeVolumePct = clamped;
        if (clamped > 0 && this.activeMuted) {
            this.lastLocalMuteEditMs = System.currentTimeMillis();
            this.activeMuted = false;
        }
        if (persist && peerStore != null) {
            peerStore.setVolumePct(clamped);
        }
        long h = this.nativeHandle;
        if (h != 0) {
            NativeBridge.nativeSetRemoteOutputVolume(h, clamped);
        }
        syncVolumeWidgets(clamped);
        notifyStateChanged();
    }

    private void syncVolumeWidgets(int clamped) {
        RemoteVolumeProvider vp = this.remoteVolumeProvider;
        if (vp != null) {
            try {
                vp.setCurrentVolume(Math.round(clamped / 5.0f));
            } catch (Exception e) {
                Log.w(TAG, "RemoteVolumeProvider update warning", e);
            }
        }
        if (streaming) {
            try {
                NotificationManager nm = getSystemService(NotificationManager.class);
                if (nm != null) {
                    nm.notify(NOTIF_ID, buildNotification(activePeerName, activeSourceMode));
                }
            } catch (Exception e) {
                Log.w(TAG, "Notification volume update warning", e);
            }
        }
    }

    private void syncServerVolumeFromTelemetryJson(String rawJson) {
        if (rawJson == null || rawJson.isEmpty()) return;
        long now = System.currentTimeMillis();
        try {
            JSONObject obj = new JSONObject(rawJson);
            boolean updated = false;
            if (now - lastLocalVolEditMs >= 500L && !obj.isNull("server_volume_pct")) {
                int srvVol = Math.max(0, Math.min(100, obj.optInt("server_volume_pct", activeVolumePct)));
                if (srvVol != activeVolumePct) {
                    activeVolumePct = srvVol;
                    if (peerStore != null) {
                        peerStore.setVolumePct(srvVol);
                    }
                    updated = true;
                }
            }
            if (now - lastLocalMuteEditMs >= 450L && !obj.isNull("server_muted")) {
                boolean srvMuted = obj.optBoolean("server_muted", activeMuted);
                if (srvMuted != activeMuted) {
                    activeMuted = srvMuted;
                    updated = true;
                }
            }
            if (updated) {
                syncVolumeWidgets(activeVolumePct);
                notifyStateChanged();
            }
        } catch (Exception ignored) {
        }
    }

    public void adjustVolumeByStep(int delta) {
        applyVolumePct(this.activeVolumePct + delta, true);
    }

    public void adjustVolumeFromGlobalKey(int delta) {
        applyVolumePct(this.activeVolumePct + delta, true);
        triggerTickHaptic();
        MediaSession session = this.mediaSession;
        if (session != null) {
            try {
                // Show Android's native remote volume bar cleanly without shifting local STREAM_MUSIC
                session.getController().adjustVolume(0, AudioManager.FLAG_SHOW_UI);
            } catch (Exception e) {
                Log.w(TAG, "Remote volume UI overlay warning", e);
            }
        }
    }

    @SuppressWarnings("deprecation")
    private void initServiceVibrator() {
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                VibratorManager vm = (VibratorManager) getSystemService(VIBRATOR_MANAGER_SERVICE);
                if (vm != null) vibrator = vm.getDefaultVibrator();
            } else {
                vibrator = (Vibrator) getSystemService(VIBRATOR_SERVICE);
            }
        } catch (Exception ignored) {
        }
    }

    @SuppressWarnings("deprecation")
    private void triggerTickHaptic() {
        Vibrator vib = this.vibrator;
        if (vib == null || !vib.hasVibrator()) return;
        try {
            VibrationEffect fx = VibrationEffect.createPredefined(VibrationEffect.EFFECT_TICK);
            if (Build.VERSION.SDK_INT >= 33) {
                VibrationAttributes attrs =
                        new VibrationAttributes.Builder()
                                .setUsage(VibrationAttributes.USAGE_TOUCH)
                                .build();
                vib.vibrate(fx, attrs);
            } else {
                vib.vibrate(fx);
            }
        } catch (Exception ignored) {
        }
    }

    public int readPhoneMediaVolumePct() {
        AudioManager am = (AudioManager) getSystemService(Context.AUDIO_SERVICE);
        if (am == null) return activeVolumePct;
        if (am.isStreamMute(AudioManager.STREAM_MUSIC)) return 0;
        int max = am.getStreamMaxVolume(AudioManager.STREAM_MUSIC);
        if (max <= 0) return 100;
        int cur = am.getStreamVolume(AudioManager.STREAM_MUSIC);
        return Math.max(0, Math.min(100, Math.round((cur * 100.0f) / max)));
    }

    public void syncAutoMutePhoneSetting() {
        synchronized (lock) {
            if (!streaming) return;
            if ("media".equals(activeSourceMode) && peerStore != null && peerStore.getAutoMutePhone()) {
                mutePhoneSpeakerForMediaLocked();
            } else {
                restorePhoneSpeakerLocked();
            }
        }
        notifyStateChanged();
    }

    private void mutePhoneSpeakerForMediaLocked() {
        if (peerStore == null || !peerStore.getAutoMutePhone()) return;
        AudioManager am = (AudioManager) getSystemService(Context.AUDIO_SERVICE);
        if (am == null) return;
        try {
            if (!phoneSpeakerMutedByUs) {
                savedPhoneMediaVolume = am.getStreamVolume(AudioManager.STREAM_MUSIC);
                phoneSpeakerMutedByUs = true;
            }
            // Set STREAM_MUSIC index to 0 (silences phone speaker while AudioPlaybackCapture
            // continues receiving full-scale pre-volume PCM).
            lastMuteEnforceMs = System.currentTimeMillis();
            am.setStreamVolume(AudioManager.STREAM_MUSIC, 0, 0);
        } catch (Exception e) {
            Log.w(TAG, "Auto-mute phone speaker warning", e);
        }
    }

    private void restorePhoneSpeakerLocked() {
        if (!phoneSpeakerMutedByUs) return;
        phoneSpeakerMutedByUs = false;
        int prevVol = savedPhoneMediaVolume;
        savedPhoneMediaVolume = -1;
        if (prevVol < 0) return;
        AudioManager am = (AudioManager) getSystemService(Context.AUDIO_SERVICE);
        if (am == null) return;
        try {
            int max = am.getStreamMaxVolume(AudioManager.STREAM_MUSIC);
            int target = Math.max(0, Math.min(max, prevVol));
            am.setStreamVolume(AudioManager.STREAM_MUSIC, target, 0);
        } catch (Exception e) {
            Log.w(TAG, "Restore phone speaker volume warning", e);
        }
    }

    private void startRemoteMediaSessionLocked() {
        stopRemoteMediaSessionLocked();
        try {
            MediaSession session = new MediaSession(this, "SoundPipeCast");
            // Mandatory in AOSP MediaSession: without setCallback(), mCallback stays null
            // and VolumeProvider.onAdjustVolume()/onSetVolumeTo() are silently dropped!
            session.setCallback(new RemoteSessionCallback(this), mainHandler);
            int step20 = Math.round(activeVolumePct / 5.0f);
            RemoteVolumeProvider vp = new RemoteVolumeProvider(this, step20);
            session.setPlaybackToRemote(vp);
            String label =
                    (activePeerName != null && !activePeerName.isEmpty())
                            ? "SoundPipe · " + activePeerName
                            : "SoundPipe Speaker";
            MediaMetadata meta =
                    new MediaMetadata.Builder()
                            .putString(MediaMetadata.METADATA_KEY_TITLE, label)
                            .putString(MediaMetadata.METADATA_KEY_ARTIST, "Remote Speaker")
                            .build();
            session.setMetadata(meta);
            PlaybackState state =
                    new PlaybackState.Builder()
                            .setState(PlaybackState.STATE_PLAYING, 0L, 1.0f)
                            .setActions(PlaybackState.ACTION_PLAY | PlaybackState.ACTION_STOP)
                            .build();
            session.setPlaybackState(state);
            session.setActive(true);
            this.remoteVolumeProvider = vp;
            this.mediaSession = session;
            registerPlaybackPriorityCallbackLocked();
        } catch (Exception e) {
            Log.w(TAG, "MediaSession remote volume setup warning", e);
        }
    }

    private void registerPlaybackPriorityCallbackLocked() {
        AudioManager am = (AudioManager) getSystemService(Context.AUDIO_SERVICE);
        if (am == null || playbackPriorityCallback != null) return;
        playbackPriorityCallback = new PlaybackPriorityCallback(this);
        try {
            am.registerAudioPlaybackCallback(playbackPriorityCallback, mainHandler);
        } catch (Exception e) {
            Log.w(TAG, "AudioPlaybackCallback register warning", e);
            playbackPriorityCallback = null;
        }
    }

    private void unregisterPlaybackPriorityCallbackLocked() {
        PlaybackPriorityCallback cb = this.playbackPriorityCallback;
        this.playbackPriorityCallback = null;
        if (cb == null) return;
        AudioManager am = (AudioManager) getSystemService(Context.AUDIO_SERVICE);
        if (am != null) {
            try {
                am.unregisterAudioPlaybackCallback(cb);
            } catch (Exception ignored) {
            }
        }
    }

    void reinforceMediaSessionPriority() {
        MediaSession session = this.mediaSession;
        if (!streaming || session == null) return;
        try {
            PlaybackState state =
                    new PlaybackState.Builder()
                            .setState(PlaybackState.STATE_PLAYING, 0L, 1.0f)
                            .setActions(PlaybackState.ACTION_PLAY | PlaybackState.ACTION_STOP)
                            .build();
            session.setPlaybackState(state);
            session.setActive(true);
        } catch (Exception ignored) {
        }
    }

    private void stopRemoteMediaSessionLocked() {
        unregisterPlaybackPriorityCallbackLocked();
        MediaSession session = this.mediaSession;
        this.mediaSession = null;
        this.remoteVolumeProvider = null;
        if (session != null) {
            try {
                session.setActive(false);
                session.release();
            } catch (Exception e) {
                Log.w(TAG, "MediaSession release warning", e);
            }
        }
    }

    @Override
    public void onCreate() {
        super.onCreate();
        activeInstance = this;
        peerStore = new PeerStore(this);
        activeVolumePct = peerStore.getVolumePct();
        scheduler = Executors.newSingleThreadScheduledExecutor();
        initServiceVibrator();
        ensureChannel();
        registerVolumeGuard();
    }

    @Override
    public void onTaskRemoved(Intent rootIntent) {
        // Keep active foreground streaming alive when user swipes SoundPipe from Recents.
        if (streaming) {
            try {
                NotificationManager nm = getSystemService(NotificationManager.class);
                if (nm != null) {
                    nm.notify(NOTIF_ID, buildNotification(activePeerName, activeSourceMode));
                }
            } catch (Exception ignored) {
            }
        }
        super.onTaskRemoved(rootIntent);
    }

    private void registerVolumeGuard() {
        if (volumeGuardRegistered) return;
        volumeGuardReceiver = new VolumeGuardReceiver(this);
        IntentFilter filter = new IntentFilter();
        filter.addAction("android.media.VOLUME_CHANGED_ACTION");
        filter.addAction("android.media.STREAM_MUTE_CHANGED_ACTION");
        try {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                registerReceiver(volumeGuardReceiver, filter, Context.RECEIVER_EXPORTED);
            } else {
                registerReceiver(volumeGuardReceiver, filter);
            }
            volumeGuardRegistered = true;
        } catch (Exception e) {
            Log.w(TAG, "Volume guard register warning", e);
        }
    }

    private void unregisterVolumeGuard() {
        if (!volumeGuardRegistered || volumeGuardReceiver == null) return;
        try {
            unregisterReceiver(volumeGuardReceiver);
        } catch (Exception e) {
            Log.w(TAG, "Volume guard unregister warning", e);
        }
        volumeGuardRegistered = false;
        volumeGuardReceiver = null;
    }

    void handleSystemVolumeBroadcast() {
        if (!streaming || !"media".equals(activeSourceMode) || peerStore == null) {
            return;
        }
        if (peerStore.getAutoMutePhone()) {
            // Anti-leak guard: if YouTube or a hardware volume tap raises STREAM_MUSIC above 0,
            // immediately re-silence the phone speaker so audio never leaks double.
            long now = System.currentTimeMillis();
            if (now - lastMuteEnforceMs < 120L) {
                return;
            }
            AudioManager am = (AudioManager) getSystemService(Context.AUDIO_SERVICE);
            if (am != null && am.getStreamVolume(AudioManager.STREAM_MUSIC) > 0) {
                lastMuteEnforceMs = now;
                try {
                    am.setStreamVolume(AudioManager.STREAM_MUSIC, 0, 0);
                } catch (Exception e) {
                    Log.w(TAG, "Anti-leak mute warning", e);
                }
            }
        } else {
            // Manual/dummy-jack mode: phone hardware volume buttons drive SoundPipe gain dynamically
            applyVolumePct(readPhoneMediaVolumePct(), false);
        }
    }

    @Override
    public IBinder onBind(Intent intent) {
        return null;
    }

    @Override
    public int onStartCommand(Intent intent, int flags, int startId) {
        if (intent == null) {
            stopEverythingAndSelf();
            return START_NOT_STICKY;
        }
        String action = intent.getAction();
        if (ACTION_STOP.equals(action)) {
            stopEverythingAndSelf();
            return START_NOT_STICKY;
        }
        if (ACTION_START_RECEIVER.equals(action)) {
            startReceiverMode();
            return START_STICKY;
        }
        if (ACTION_STOP_RECEIVER.equals(action)) {
            stopReceiverMode();
            if (!streaming) {
                stopEverythingAndSelf();
                return START_NOT_STICKY;
            }
            return START_STICKY;
        }
        if (ACTION_SWITCH_MIC.equals(action)) {
            switchToMicWhileStreaming();
            return START_STICKY;
        }
        if (ACTION_SWITCH_TRANSPORT.equals(action)) {
            String nextMode = intent.getStringExtra(EXTRA_TRANSPORT_MODE);
            switchTransportWhileStreaming(nextMode);
            return START_STICKY;
        }
        if (ACTION_SWITCH_PEER.equals(action)) {
            String nextPeerId = intent.getStringExtra(EXTRA_PEER_ID);
            switchPeerWhileStreaming(nextPeerId);
            return START_STICKY;
        }
        if (ACTION_SET_VOLUME.equals(action)) {
            int pct = intent.getIntExtra(EXTRA_VOLUME_PCT, activeVolumePct);
            applyVolumePct(pct, true);
            return START_STICKY;
        }
        if (ACTION_VOL_UP.equals(action)) {
            adjustVolumeByStep(10);
            return START_STICKY;
        }
        if (ACTION_VOL_DOWN.equals(action)) {
            adjustVolumeByStep(-10);
            return START_STICKY;
        }
        if (ACTION_TOGGLE_MUTE.equals(action)) {
            applyMuted(!activeMuted);
            triggerTickHaptic();
            return START_STICKY;
        }
        if (ACTION_SET_MUTE.equals(action)) {
            boolean muted = intent.getBooleanExtra(EXTRA_MUTED, false);
            applyMuted(muted);
            return START_STICKY;
        }
        if (ACTION_START.equals(action)) {
            handleStart(intent);
            return START_STICKY;
        }
        return START_NOT_STICKY;
    }

    @SuppressWarnings("deprecation")
    private void handleStart(Intent intent) {
        String peerId = intent.getStringExtra(EXTRA_PEER_ID);
        String sourceMode = intent.getStringExtra(EXTRA_SOURCE_MODE);
        String transportMode = intent.getStringExtra(EXTRA_TRANSPORT_MODE);
        if (sourceMode == null) sourceMode = "media";
        if (transportMode == null) transportMode = "lan_pcm";

        if (receiverRunning) {
            stopReceiverMode();
        }
        JSONObject peer = peerStore.findPeer(peerId);
        if (peer == null) {
            notifyError("Select or pair a receiver first");
            stopEverythingAndSelf();
            return;
        }

        String peerName = peer.optString("name", "Receiver");
        int fgsType =
                "mic".equals(sourceMode)
                        ? ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE
                        : ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PROJECTION;

        // Android 14+ requires startForeground with matching FGS type BEFORE getMediaProjection().
        try {
            startForeground(NOTIF_ID, buildNotification(peerName, sourceMode), fgsType);
        } catch (Exception e) {
            Log.e(TAG, "Foreground service start denied", e);
            notifyError("Audio service permission denied");
            stopEverythingAndSelf();
            return;
        }

        synchronized (lock) {
            stopCaptureAndSessionLocked(true);
            acquireLocks();

            int jitterMs =
                    "wan_opus".equals(transportMode)
                            ? peerStore.getWanBufferMs()
                            : peerStore.getLanBufferMs();
            int bitrateKbps = peerStore.getWanBitrateKbps();
            long handle =
                    NativeBridge.nativeStartSession(
                            peer.toString(),
                            transportMode,
                            jitterMs,
                            bitrateKbps,
                            "mic".equals(sourceMode));
            if (handle == 0) {
                Log.e(TAG, "Native sender session returned handle 0");
                releaseLocks();
                stopForeground(STOP_FOREGROUND_REMOVE);
                stopSelf();
                notifyError("Failed to start audio stream session");
                notifyStateChanged();
                return;
            }
            this.nativeHandle = handle;
            this.activePeerId = peer.optString("peer_id", "");
            this.activePeerName = peerName;
            this.activeSourceMode = sourceMode;
            this.activeTransportMode = transportMode;
            // Keep captured phone audio at 100% unity SNR; server output volume syncs 2-way over TCP
            int initPct = peerStore.getVolumePct();
            this.activeVolumePct = initPct;
            NativeBridge.nativeSetGain(handle, 1.0f);
            startRemoteMediaSessionLocked();
            try {
                NotificationManager nm = getSystemService(NotificationManager.class);
                if (nm != null) {
                    nm.notify(NOTIF_ID, buildNotification(peerName, sourceMode));
                }
            } catch (Exception ignored) {
            }
            if ("media".equals(sourceMode)) {
                mutePhoneSpeakerForMediaLocked();
            } else {
                restorePhoneSpeakerLocked();
            }

            try {
                if ("mic".equals(sourceMode)) {
                    captureEngine.startMic(
                            this::onCapturedPcm16,
                            msg -> {
                                notifyError(msg);
                                mainHandler.post(this::stopEverythingAndSelf);
                            });
                } else {
                    int resultCode =
                            intent.getIntExtra(EXTRA_RESULT_CODE, Activity.RESULT_CANCELED);
                    Intent resultData = intent.getParcelableExtra(EXTRA_RESULT_DATA);
                    if (resultCode != Activity.RESULT_OK || resultData == null) {
                        throw new IllegalStateException("Media capture permission missing");
                    }
                    MediaProjectionManager mpm =
                            (MediaProjectionManager)
                                    getSystemService(Context.MEDIA_PROJECTION_SERVICE);
                    MediaProjection proj = mpm.getMediaProjection(resultCode, resultData);
                    if (proj == null) {
                        throw new IllegalStateException("MediaProjection token unavailable");
                    }
                    projectionCallback = new ProjectionStopCallback(this);
                    // Android 14+ requires registering callback before starting capture.
                    proj.registerCallback(projectionCallback, mainHandler);
                    this.mediaProjection = proj;

                    captureEngine.startMedia(
                            proj,
                            this::onCapturedPcm16,
                            msg -> {
                                notifyError(msg);
                                mainHandler.post(this::stopEverythingAndSelf);
                            });
                }
            } catch (Exception e) {
                Log.e(TAG, "Audio capture startup failed", e);
                stopCaptureAndSessionLocked(true);
                releaseLocks();
                stopForeground(STOP_FOREGROUND_REMOVE);
                stopSelf();
                notifyError("Unable to start audio capture");
                notifyStateChanged();
                return;
            }

            peerStore.setSourceMode(sourceMode);
            peerStore.setTransportMode(transportMode);
            this.streaming = true;
            startTelemetryLoop();
        }
        notifyStateChanged();
    }

    private void switchToMicWhileStreaming() {
        synchronized (lock) {
            if (!streaming || nativeHandle == 0) return;
            try {
                startForeground(
                        NOTIF_ID,
                        buildNotification(activePeerName, "mic"),
                        ServiceInfo.FOREGROUND_SERVICE_TYPE_MICROPHONE);
                captureEngine.stop();
                releaseProjectionLocked();
                captureEngine.startMic(
                        this::onCapturedPcm16,
                        msg -> {
                            notifyError(msg);
                            mainHandler.post(this::stopEverythingAndSelf);
                        });
                // Reopen control session with is_mic=true so server activates Auto-Ducking
                JSONObject peer = peerStore.findPeer(activePeerId);
                if (peer != null) {
                    int jitterMs =
                            "wan_opus".equals(activeTransportMode)
                                    ? peerStore.getWanBufferMs()
                                    : peerStore.getLanBufferMs();
                    long micHandle =
                            NativeBridge.nativeStartSession(
                                    peer.toString(),
                                    activeTransportMode,
                                    jitterMs,
                                    peerStore.getWanBitrateKbps(),
                                    true);
                    if (micHandle != 0) {
                        long oldHandle = nativeHandle;
                        nativeHandle = micHandle;
                        NativeBridge.nativeSetGain(micHandle, 1.0f);
                        if (oldHandle != 0) {
                            NativeBridge.nativeStopSession(oldHandle);
                        }
                    }
                }
                activeSourceMode = "mic";
                restorePhoneSpeakerLocked();
                peerStore.setSourceMode("mic");
            } catch (Exception e) {
                Log.e(TAG, "Switch to microphone failed", e);
                notifyError("Unable to switch to microphone");
                stopEverythingAndSelf();
                return;
            }
        }
        notifyStateChanged();
    }

    private void switchTransportWhileStreaming(String nextMode) {
        if (nextMode == null) return;
        synchronized (lock) {
            if (!streaming || nextMode.equals(activeTransportMode)) return;
            JSONObject peer = peerStore.findPeer(activePeerId);
            if (peer == null) return;

            int jitterMs =
                    "wan_opus".equals(nextMode)
                            ? peerStore.getWanBufferMs()
                            : peerStore.getLanBufferMs();
            long nextHandle =
                    NativeBridge.nativeStartSession(
                            peer.toString(),
                            nextMode,
                            jitterMs,
                            peerStore.getWanBitrateKbps(),
                            "mic".equals(activeSourceMode));
            if (nextHandle == 0) {
                notifyError("Failed to switch transport mode");
                stopEverythingAndSelf();
                return;
            }
            long oldHandle = nativeHandle;
            nativeHandle = nextHandle;
            NativeBridge.nativeSetGain(nextHandle, 1.0f);
            activeTransportMode = nextMode;
            peerStore.setTransportMode(nextMode);
            if (oldHandle != 0) {
                NativeBridge.nativeStopSession(oldHandle);
            }
        }
        notifyStateChanged();
    }

    private void switchPeerWhileStreaming(String nextPeerId) {
        if (nextPeerId == null || nextPeerId.isEmpty()) return;
        synchronized (lock) {
            if (!streaming || nextPeerId.equals(activePeerId)) return;
            JSONObject peer = peerStore.findPeer(nextPeerId);
            if (peer == null) return;

            int jitterMs =
                    "wan_opus".equals(activeTransportMode)
                            ? peerStore.getWanBufferMs()
                            : peerStore.getLanBufferMs();
            long nextHandle =
                    NativeBridge.nativeStartSession(
                            peer.toString(),
                            activeTransportMode,
                            jitterMs,
                            peerStore.getWanBitrateKbps(),
                            "mic".equals(activeSourceMode));
            if (nextHandle == 0) {
                notifyError("Failed to switch receiver");
                return;
            }
            long oldHandle = nativeHandle;
            nativeHandle = nextHandle;
            NativeBridge.nativeSetGain(nextHandle, 1.0f);
            activePeerId = peer.optString("peer_id", "");
            activePeerName = peer.optString("name", "Receiver");
            if (oldHandle != 0) {
                NativeBridge.nativeStopSession(oldHandle);
            }
            try {
                NotificationManager nm = getSystemService(NotificationManager.class);
                if (nm != null) {
                    nm.notify(NOTIF_ID, buildNotification(activePeerName, activeSourceMode));
                }
            } catch (Exception e) {
                Log.w(TAG, "Notification update warning", e);
            }
        }
        notifyStateChanged();
    }

    private void onCapturedPcm16(short[] samples, int count, int channels) {
        long h = this.nativeHandle;
        if (h != 0) {
            NativeBridge.nativePushPcm16(h, samples, count, channels);
        }
    }

    public String triggerLiveTestTone() {
        long h = this.nativeHandle;
        if (h == 0) {
            return "{\"ok\":false,\"error\":\"Not connected\"}";
        }
        return NativeBridge.nativeTriggerTestTone(h);
    }


    public void startReceiverMode() {
        synchronized (lock) {
            if (receiverRunning) return;
            // Prevent local audio self-loop: stop Sender before starting Receiver
            if (streaming) {
                stopCaptureAndSessionLocked(true);
            }
            ensureChannel();
            String deviceName = Build.MODEL != null && !Build.MODEL.trim().isEmpty()
                    ? Build.MODEL.trim()
                    : "SoundPipe-Android";
            String peersJson = peerStore != null ? peerStore.loadPeers().toString() : "[]";
            long handle = NativeBridge.nativeStartReceiver(
                    deviceName, peersJson, DEFAULT_CTRL_PORT, DEFAULT_MEDIA_PORT);
            if (handle <= 0) {
                notifyError("Failed to start Android Receiver engine");
                return;
            }
            receiverHandle = handle;
            receiverRunning = true;
            NativeBridge.nativeReceiverSetDuckingEnabled(handle, receiverDuckingEnabled);

            acquireLocks();
            int fgsType = Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q
                    ? android.content.pm.ServiceInfo.FOREGROUND_SERVICE_TYPE_MEDIA_PLAYBACK
                    : 0;
            try {
                Notification notif = buildReceiverNotification(deviceName);
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
                    startForeground(NOTIF_ID, notif, fgsType);
                } else {
                    startForeground(NOTIF_ID, notif);
                }
            } catch (Exception e) {
                Log.w(TAG, "Receiver startForeground warning", e);
            }

            receiverRunner = new ReceiverAudioTrackRunner(this, handle, new ReceiverEvents(this));
            receiverRunner.start();
            NativeBridge.nativeReceiverSetVolumeState(
                    handle, receiverRunner.readMusicVolumePct(), receiverRunner.isMusicMuted());

            receiverDiscovery = new DiscoveryManager(this, null);
            receiverDiscovery.advertiseReceiver(deviceName, DEFAULT_CTRL_PORT, DEFAULT_MEDIA_PORT);

            startReceiverPollLoop();
        }
        notifyStateChanged();
    }

    public void stopReceiverMode() {
        synchronized (lock) {
            stopReceiverModeLocked();
            if (!streaming) {
                releaseLocks();
            }
        }
        notifyStateChanged();
    }

    private void stopReceiverModeLocked() {
        receiverRunning = false;
        if (receiverPollTask != null) {
            receiverPollTask.cancel(true);
            receiverPollTask = null;
        }
        if (receiverDiscovery != null) {
            receiverDiscovery.stopAdvertising();
            receiverDiscovery = null;
        }
        if (receiverRunner != null) {
            receiverRunner.stop();
            receiverRunner = null;
        }
        long handle = receiverHandle;
        receiverHandle = 0;
        if (handle > 0) {
            NativeBridge.nativeStopReceiver(handle);
        }
        latestReceiverTelemetry = "{}";
    }

    private void startReceiverPollLoop() {
        if (scheduler == null || scheduler.isShutdown()) return;
        if (receiverPollTask != null) {
            receiverPollTask.cancel(true);
        }
        receiverPollTask = scheduler.scheduleAtFixedRate(() -> {
            long h = receiverHandle;
            if (!receiverRunning || h <= 0) return;
            try {
                // 1. Apply remote volume/mute commands from PC Senders to Android STREAM_MUSIC
                String volCmdJson = NativeBridge.nativeReceiverTakePendingVolumeCmd(h);
                if (volCmdJson != null && !volCmdJson.isEmpty()) {
                    JSONObject cmd = new JSONObject(volCmdJson);
                    if (cmd.optBoolean("has_update", false) && receiverRunner != null) {
                        if (!cmd.isNull("volume_pct")) {
                            int targetVol = cmd.optInt("volume_pct", receiverRunner.readMusicVolumePct());
                            receiverRunner.applyMusicVolumePct(targetVol);
                        }
                        int curVol = receiverRunner.readMusicVolumePct();
                        boolean muted = !cmd.isNull("muted")
                                ? cmd.optBoolean("muted", false)
                                : receiverRunner.isMusicMuted();
                        NativeBridge.nativeReceiverSetVolumeState(h, curVol, muted);
                    }
                }
                // 2. Persist newly paired PC/phone peers into PeerStore
                String newPeersJson = NativeBridge.nativeReceiverTakeNewPeers(h);
                if (newPeersJson != null && newPeersJson.length() > 2 && peerStore != null) {
                    org.json.JSONArray arr = new org.json.JSONArray(newPeersJson);
                    for (int i = 0; i < arr.length(); i++) {
                        JSONObject peer = arr.optJSONObject(i);
                        if (peer != null) {
                            peerStore.upsertPeer(peer);
                        }
                    }
                    if (arr.length() > 0) {
                        notifyStateChanged();
                    }
                }
                // 3. Refresh telemetry snapshot
                latestReceiverTelemetry = NativeBridge.nativeReceiverTelemetry(h);
            } catch (Exception e) {
                Log.w(TAG, "Receiver poll warning", e);
            }
        }, 50, 80, TimeUnit.MILLISECONDS);
    }

    public String startReceiverPairing() {
        long h = receiverHandle;
        if (!receiverRunning || h <= 0) {
            return "{\"ok\":false,\"error\":\"Receiver is not running\"}";
        }
        return NativeBridge.nativeReceiverStartPairing(h);
    }

    public void stopReceiverPairing() {
        long h = receiverHandle;
        if (h > 0) {
            NativeBridge.nativeReceiverStopPairing(h);
        }
    }

    public void setReceiverSenderTrim(int senderId, int trimPct) {
        long h = receiverHandle;
        if (h > 0) {
            NativeBridge.nativeReceiverSetSenderTrim(h, senderId, trimPct);
        }
    }

    public void setReceiverSenderMuted(int senderId, boolean muted) {
        long h = receiverHandle;
        if (h > 0) {
            NativeBridge.nativeReceiverSetSenderMuted(h, senderId, muted);
        }
    }

    public void setReceiverDuckingEnabled(boolean enabled) {
        receiverDuckingEnabled = enabled;
        long h = receiverHandle;
        if (h > 0) {
            NativeBridge.nativeReceiverSetDuckingEnabled(h, enabled);
        }
    }

    public void setReceiverLocalVolumePct(int pct) {
        int clamped = Math.max(0, Math.min(100, pct));
        if (receiverRunner != null) {
            receiverRunner.applyMusicVolumePct(clamped);
        }
        long h = receiverHandle;
        if (h > 0) {
            boolean muted = clamped == 0;
            NativeBridge.nativeReceiverSetVolumeState(h, clamped, muted);
        }
    }

    public void setReceiverLocalMuted(boolean muted) {
        long h = receiverHandle;
        if (h > 0) {
            int vol = receiverRunner != null ? receiverRunner.readMusicVolumePct() : 100;
            NativeBridge.nativeReceiverSetVolumeState(h, vol, muted);
        }
    }

    public String latestReceiverTelemetryJson() {
        return latestReceiverTelemetry;
    }

    private Notification buildReceiverNotification(String deviceName) {
        Intent openIntent = new Intent(this, MainActivity.class);
        openIntent.setFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_CLEAR_TOP);
        PendingIntent openPi = PendingIntent.getActivity(
                this, 0, openIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);

        Intent stopIntent = new Intent(this, SoundPipeService.class);
        stopIntent.setAction(ACTION_STOP_RECEIVER);
        PendingIntent stopPi = PendingIntent.getService(
                this, 5, stopIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);

        Notification.Builder nb = new Notification.Builder(this, CHANNEL_ID)
                .setSmallIcon(R.drawable.ic_stat_soundpipe)
                .setContentTitle("SoundPipe Receiver")
                .setContentText("Listening on " + deviceName + " :" + DEFAULT_CTRL_PORT)
                .setCategory(Notification.CATEGORY_TRANSPORT)
                .setVisibility(Notification.VISIBILITY_PUBLIC)
                .setOngoing(true)
                .setAutoCancel(false)
                .setOnlyAlertOnce(true)
                .setContentIntent(openPi)
                .addAction(new Notification.Action.Builder(null, "Stop", stopPi).build());
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            nb.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE);
        }
        return nb.build();
    }

    public String latestTelemetryJson() {
        long h = this.nativeHandle;
        if (h == 0) {
            return "{\"connected\":false,\"rms_l_db\":-120.0,\"rms_r_db\":-120.0,\"peak_l_db\":-120.0,\"peak_r_db\":-120.0,\"clipped_samples\":0,\"frames_sent\":0,\"latency_ms\":0.0}";
        }
        return NativeBridge.nativeGetTelemetryJson(h);
    }

    public boolean isConnected() {
        try {
            return new JSONObject(latestTelemetryJson()).optBoolean("connected", false);
        } catch (Exception e) {
            Log.w(TAG, "Telemetry parse warning", e);
            return false;
        }
    }

    private void startTelemetryLoop() {
        if (telemetryTask != null) {
            telemetryTask.cancel(false);
        }
        telemetryTask =
                scheduler.scheduleAtFixedRate(
                        () -> {
                            long h = this.nativeHandle;
                            if (h != 0) {
                                String raw = NativeBridge.nativeGetTelemetryJson(h);
                                syncServerVolumeFromTelemetryJson(raw);
                                Callback cb = uiCallback;
                                if (cb != null) {
                                    cb.onTelemetry(raw);
                                }
                            }
                        },
                        50,
                        50,
                        TimeUnit.MILLISECONDS);
    }

    private void stopTelemetryLoop() {
        if (telemetryTask != null) {
            telemetryTask.cancel(false);
            telemetryTask = null;
        }
    }

    private void stopCaptureAndSessionLocked(boolean releaseProjection) {
        stopTelemetryLoop();
        captureEngine.stop();
        if (releaseProjection) {
            releaseProjectionLocked();
            restorePhoneSpeakerLocked();
            stopRemoteMediaSessionLocked();
        }
        long h = this.nativeHandle;
        this.nativeHandle = 0;
        if (h != 0) {
            NativeBridge.nativeStopSession(h);
        }
        this.streaming = false;
    }

    private void releaseProjectionLocked() {
        MediaProjection proj = this.mediaProjection;
        this.mediaProjection = null;
        if (proj != null) {
            if (projectionCallback != null) {
                try {
                    proj.unregisterCallback(projectionCallback);
                } catch (Exception e) {
                    Log.w(TAG, "MediaProjection callback unregister warning", e);
                }
            }
            try {
                proj.stop();
            } catch (Exception e) {
                Log.w(TAG, "MediaProjection stop warning", e);
            }
        }
        projectionCallback = null;
    }

    private void stopEverythingAndSelf() {
        synchronized (lock) {
            stopReceiverModeLocked();
            stopCaptureAndSessionLocked(true);
            releaseLocks();
        }
        try {
            stopForeground(STOP_FOREGROUND_REMOVE);
        } catch (Exception e) {
            Log.w(TAG, "stopForeground warning", e);
        }
        stopSelf();
        notifyStateChanged();
    }

    @SuppressWarnings("deprecation")
    private void acquireLocks() {
        PowerManager pm = (PowerManager) getSystemService(Context.POWER_SERVICE);
        if (pm != null && wakeLock == null) {
            wakeLock = pm.newWakeLock(PowerManager.PARTIAL_WAKE_LOCK, "SoundPipe:AudioStream");
            wakeLock.setReferenceCounted(false);
            wakeLock.acquire();
        }
        WifiManager wm = (WifiManager) getApplicationContext().getSystemService(Context.WIFI_SERVICE);
        if (wm != null && wifiLock == null) {
            int mode =
                    Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q
                            ? WifiManager.WIFI_MODE_FULL_LOW_LATENCY
                            : WifiManager.WIFI_MODE_FULL_HIGH_PERF;
            wifiLock = wm.createWifiLock(mode, "SoundPipe:LowLatencyAudio");
            wifiLock.setReferenceCounted(false);
            wifiLock.acquire();
        }
    }

    private void releaseLocks() {
        if (wakeLock != null && wakeLock.isHeld()) {
            try {
                wakeLock.release();
            } catch (Exception e) {
                Log.w(TAG, "WakeLock release warning", e);
            }
        }
        wakeLock = null;
        if (wifiLock != null && wifiLock.isHeld()) {
            try {
                wifiLock.release();
            } catch (Exception e) {
                Log.w(TAG, "WifiLock release warning", e);
            }
        }
        wifiLock = null;
    }

    private void ensureChannel() {
        NotificationManager nm = getSystemService(NotificationManager.class);
        if (nm == null) return;
        NotificationChannel ch =
                new NotificationChannel(
                        CHANNEL_ID, "SoundPipe Live Audio", NotificationManager.IMPORTANCE_LOW);
        ch.setDescription("Active low-latency audio streaming to Linux receiver");
        ch.setShowBadge(false);
        ch.setLockscreenVisibility(Notification.VISIBILITY_PUBLIC);
        nm.createNotificationChannel(ch);
    }

    private Notification buildNotification(String peerName, String sourceMode) {
        Intent openIntent = new Intent(this, MainActivity.class);
        openIntent.setFlags(Intent.FLAG_ACTIVITY_SINGLE_TOP | Intent.FLAG_ACTIVITY_CLEAR_TOP);
        PendingIntent openPi =
                PendingIntent.getActivity(
                        this, 0, openIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);

        Intent stopIntent = new Intent(this, SoundPipeService.class);
        stopIntent.setAction(ACTION_STOP);
        PendingIntent stopPi =
                PendingIntent.getService(
                        this, 1, stopIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);

        Intent volDownIntent = new Intent(this, SoundPipeService.class);
        volDownIntent.setAction(ACTION_VOL_DOWN);
        PendingIntent volDownPi =
                PendingIntent.getService(
                        this, 2, volDownIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);

        Intent volUpIntent = new Intent(this, SoundPipeService.class);
        volUpIntent.setAction(ACTION_VOL_UP);
        PendingIntent volUpPi =
                PendingIntent.getService(
                        this, 3, volUpIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);

        Intent muteIntent = new Intent(this, SoundPipeService.class);
        muteIntent.setAction(ACTION_TOGGLE_MUTE);
        PendingIntent mutePi =
                PendingIntent.getService(
                        this, 4, muteIntent, PendingIntent.FLAG_IMMUTABLE | PendingIntent.FLAG_UPDATE_CURRENT);

        String srcLabel = "mic".equals(sourceMode) ? "Mic" : "Media";
        String titleVol = activeMuted ? "Muted" : ("Vol " + activeVolumePct + "%");
        String muteActionLabel = activeMuted ? "Unmute" : "Mute";
        Notification.Builder nb =
                new Notification.Builder(this, CHANNEL_ID)
                        .setSmallIcon(R.drawable.ic_stat_soundpipe)
                        .setContentTitle("SoundPipe · " + titleVol)
                        .setContentText("Streaming " + srcLabel + " to " + peerName)
                        .setCategory(Notification.CATEGORY_TRANSPORT)
                        .setVisibility(Notification.VISIBILITY_PUBLIC)
                        .setOngoing(true)
                        .setAutoCancel(false)
                        .setOnlyAlertOnce(true)
                        .setContentIntent(openPi)
                        .addAction(new Notification.Action.Builder(null, "Vol -", volDownPi).build())
                        .addAction(new Notification.Action.Builder(null, "Vol +", volUpPi).build())
                        .addAction(new Notification.Action.Builder(null, muteActionLabel, mutePi).build())
                        .addAction(new Notification.Action.Builder(null, "Stop", stopPi).build());
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            nb.setForegroundServiceBehavior(Notification.FOREGROUND_SERVICE_IMMEDIATE);
        }
        MediaSession session = this.mediaSession;
        if (session != null) {
            nb.setStyle(
                    new Notification.MediaStyle()
                            .setMediaSession(session.getSessionToken())
                            .setShowActionsInCompactView(0, 1, 2));
        }
        return nb.build();
    }

    private void notifyStateChanged() {
        Callback cb = uiCallback;
        if (cb != null) {
            mainHandler.post(cb::onServiceStateChanged);
        }
    }

    private void notifyError(String message) {
        Callback cb = uiCallback;
        if (cb != null) {
            mainHandler.post(() -> cb.onServiceError(message));
        }
    }

    @Override
    public void onDestroy() {
        unregisterVolumeGuard();
        synchronized (lock) {
            stopReceiverModeLocked();
            stopCaptureAndSessionLocked(true);
            releaseLocks();
        }
        if (scheduler != null) {
            scheduler.shutdownNow();
        }
        if (activeInstance == this) {
            activeInstance = null;
        }
        super.onDestroy();
    }

    private static final class VolumeGuardReceiver extends BroadcastReceiver {
        private final SoundPipeService service;

        VolumeGuardReceiver(SoundPipeService service) {
            this.service = service;
        }

        @Override
        public void onReceive(Context context, Intent intent) {
            service.handleSystemVolumeBroadcast();
        }
    }

    private static final class RemoteSessionCallback extends MediaSession.Callback {
        private final SoundPipeService service;

        RemoteSessionCallback(SoundPipeService service) {
            this.service = service;
        }

        @Override
        public void onStop() {
            service.stopEverythingAndSelf();
        }
    }

    private static final class PlaybackPriorityCallback extends AudioManager.AudioPlaybackCallback {
        private final SoundPipeService service;

        PlaybackPriorityCallback(SoundPipeService service) {
            this.service = service;
        }

        @Override
        public void onPlaybackConfigChanged(List<AudioPlaybackConfiguration> configs) {
            service.reinforceMediaSessionPriority();
        }
    }

    private static final class RemoteVolumeProvider extends VolumeProvider {
        private final SoundPipeService service;

        RemoteVolumeProvider(SoundPipeService service, int initialStep20) {
            super(VOLUME_CONTROL_ABSOLUTE, 20, Math.max(0, Math.min(20, initialStep20)));
            this.service = service;
        }

        @Override
        public void onSetVolumeTo(int volume) {
            int pct = Math.max(0, Math.min(100, volume * 5));
            service.applyVolumePct(pct, true);
            service.triggerTickHaptic();
        }

        @Override
        public void onAdjustVolume(int direction) {
            int delta = direction > 0 ? 5 : (direction < 0 ? -5 : 0);
            if (delta != 0) {
                service.adjustVolumeByStep(delta);
                service.triggerTickHaptic();
            }
        }
    }

    private static final class ProjectionStopCallback extends MediaProjection.Callback {
        private final SoundPipeService service;

        ProjectionStopCallback(SoundPipeService service) {
            this.service = service;
        }

        @Override
        public void onStop() {
            service.mainHandler.post(service::stopEverythingAndSelf);
        }
    }

    private static final class ReceiverEvents implements ReceiverAudioTrackRunner.Events {
        private final SoundPipeService owner;

        ReceiverEvents(SoundPipeService owner) {
            this.owner = owner;
        }

        @Override
        public void onAudioBecomingNoisy() {
            long h = owner.receiverHandle;
            if (h > 0 && owner.receiverRunner != null) {
                NativeBridge.nativeReceiverSetVolumeState(
                        h, owner.receiverRunner.readMusicVolumePct(), true);
            }
            owner.notifyStateChanged();
        }

        @Override
        public void onVolumeChangedFromHardware(int volumePct, boolean muted) {
            long h = owner.receiverHandle;
            if (h > 0) {
                NativeBridge.nativeReceiverSetVolumeState(h, volumePct, muted);
            }
        }
    }
}
