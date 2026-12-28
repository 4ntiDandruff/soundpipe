package id.web.megapass.soundpipe;

import android.content.BroadcastReceiver;
import android.content.Context;
import android.content.Intent;
import android.content.IntentFilter;
import android.media.AudioAttributes;
import android.media.AudioFocusRequest;
import android.media.AudioFormat;
import android.media.AudioManager;
import android.media.AudioTrack;
import android.os.Process;
import android.util.Log;

public final class ReceiverAudioTrackRunner {
    private static final String TAG = "SoundPipe.RxAudio";
    private static final int SAMPLE_RATE = 48_000;
    private static final int CHANNELS = 2;
    private static final int FRAME_SAMPLES = 240; // 5 ms @ 48 kHz
    private static final int BUFFER_SHORTS = FRAME_SAMPLES * CHANNELS;

    public interface Events {
        void onAudioBecomingNoisy();
        void onVolumeChangedFromHardware(int volumePct, boolean muted);
    }

    private final Context appContext;
    private final AudioManager audioManager;
    private final long receiverHandle;
    private final Events events;

    private volatile boolean running = false;
    private volatile boolean pausedByFocus = false;
    private volatile boolean duckedByFocus = false;
    private Thread audioThread;
    private AudioTrack audioTrack;
    private AudioFocusRequest focusRequest;
    private BroadcastReceiver noisyReceiver;
    private BroadcastReceiver volumeReceiver;
    private boolean receiversRegistered = false;

    public ReceiverAudioTrackRunner(Context context, long receiverHandle, Events events) {
        this.appContext = context.getApplicationContext();
        this.audioManager = (AudioManager) appContext.getSystemService(Context.AUDIO_SERVICE);
        this.receiverHandle = receiverHandle;
        this.events = events;
    }

    public synchronized void start() {
        if (running || receiverHandle <= 0) return;
        running = true;
        pausedByFocus = false;
        duckedByFocus = false;

        registerReceivers();
        requestAudioFocus();

        int minBytes =
                AudioTrack.getMinBufferSize(
                        SAMPLE_RATE,
                        AudioFormat.CHANNEL_OUT_STEREO,
                        AudioFormat.ENCODING_PCM_16BIT);
        int targetBytes = Math.max(minBytes, BUFFER_SHORTS * 2 * 4); // ~20 ms floor

        AudioAttributes attrs =
                new AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                        .build();
        AudioFormat fmt =
                new AudioFormat.Builder()
                        .setSampleRate(SAMPLE_RATE)
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                        .build();

        audioTrack =
                new AudioTrack.Builder()
                        .setAudioAttributes(attrs)
                        .setAudioFormat(fmt)
                        .setBufferSizeInBytes(targetBytes)
                        .setTransferMode(AudioTrack.MODE_STREAM)
                        .setPerformanceMode(AudioTrack.PERFORMANCE_MODE_LOW_LATENCY)
                        .build();
        audioTrack.play();

        audioThread = new Thread(this::runLoop, "soundpipe-rx-audio");
        audioThread.start();
    }

    public synchronized void stop() {
        if (!running) return;
        running = false;
        if (audioThread != null) {
            try {
                audioThread.join(600);
            } catch (InterruptedException ignored) {
                Thread.currentThread().interrupt();
            }
            audioThread = null;
        }
        if (audioTrack != null) {
            try {
                audioTrack.pause();
                audioTrack.flush();
                audioTrack.release();
            } catch (Exception e) {
                Log.w(TAG, "AudioTrack release warning", e);
            }
            audioTrack = null;
        }
        abandonAudioFocus();
        unregisterReceivers();
    }

    public int readMusicVolumePct() {
        if (audioManager == null) return 100;
        int cur = audioManager.getStreamVolume(AudioManager.STREAM_MUSIC);
        int max = Math.max(1, audioManager.getStreamMaxVolume(AudioManager.STREAM_MUSIC));
        return Math.round((cur * 100.0f) / max);
    }

    public boolean isMusicMuted() {
        if (audioManager == null) return false;
        return audioManager.isStreamMute(AudioManager.STREAM_MUSIC)
                || audioManager.getStreamVolume(AudioManager.STREAM_MUSIC) == 0;
    }

    public void applyMusicVolumePct(int pct) {
        if (audioManager == null) return;
        int clamped = Math.max(0, Math.min(100, pct));
        int max = Math.max(1, audioManager.getStreamMaxVolume(AudioManager.STREAM_MUSIC));
        int target = Math.round((clamped * max) / 100.0f);
        try {
            audioManager.setStreamVolume(AudioManager.STREAM_MUSIC, target, 0);
        } catch (Exception e) {
            Log.w(TAG, "setStreamVolume warning", e);
        }
    }

    private void runLoop() {
        Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO);
        short[] pcm = new short[BUFFER_SHORTS];
        while (running) {
            AudioTrack track = audioTrack;
            if (track == null) break;
            if (pausedByFocus) {
                try {
                    Thread.sleep(20);
                } catch (InterruptedException ignored) {
                    break;
                }
                continue;
            }
            int read = NativeBridge.nativePullReceiverPcm16(receiverHandle, pcm, BUFFER_SHORTS);
            if (read <= 0) {
                try {
                    Thread.sleep(5);
                } catch (InterruptedException ignored) {
                    break;
                }
                continue;
            }
            if (duckedByFocus) {
                for (int i = 0; i < read; i++) {
                    pcm[i] = (short) (pcm[i] >> 2);
                }
            }
            int written = track.write(pcm, 0, read, AudioTrack.WRITE_BLOCKING);
            if (written < 0) {
                Log.w(TAG, "AudioTrack write error: " + written);
                try {
                    Thread.sleep(10);
                } catch (InterruptedException ignored) {
                    break;
                }
            }
        }
    }

    private void requestAudioFocus() {
        if (audioManager == null) return;
        AudioAttributes attrs =
                new AudioAttributes.Builder()
                        .setUsage(AudioAttributes.USAGE_MEDIA)
                        .setContentType(AudioAttributes.CONTENT_TYPE_MUSIC)
                        .build();
        focusRequest =
                new AudioFocusRequest.Builder(AudioManager.AUDIOFOCUS_GAIN)
                        .setAudioAttributes(attrs)
                        .setOnAudioFocusChangeListener(
                                focusChange -> {
                                    if (focusChange == AudioManager.AUDIOFOCUS_GAIN) {
                                        pausedByFocus = false;
                                        duckedByFocus = false;
                                    } else if (focusChange
                                            == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT_CAN_DUCK) {
                                        duckedByFocus = true;
                                    } else if (focusChange
                                                    == AudioManager.AUDIOFOCUS_LOSS_TRANSIENT
                                            || focusChange == AudioManager.AUDIOFOCUS_LOSS) {
                                        pausedByFocus = true;
                                    }
                                })
                        .build();
        try {
            audioManager.requestAudioFocus(focusRequest);
        } catch (Exception e) {
            Log.w(TAG, "requestAudioFocus warning", e);
        }
    }

    private void abandonAudioFocus() {
        if (audioManager != null && focusRequest != null) {
            try {
                audioManager.abandonAudioFocusRequest(focusRequest);
            } catch (Exception ignored) {
            }
        }
        focusRequest = null;
    }

    private void registerReceivers() {
        if (receiversRegistered) return;
        noisyReceiver = new NoisyReceiver(events);
        volumeReceiver = new VolumeChangedReceiver(this, events);
        try {
            appContext.registerReceiver(
                    noisyReceiver, new IntentFilter(AudioManager.ACTION_AUDIO_BECOMING_NOISY));
            appContext.registerReceiver(
                    volumeReceiver, new IntentFilter("android.media.VOLUME_CHANGED_ACTION"));
            receiversRegistered = true;
        } catch (Exception e) {
            Log.w(TAG, "registerReceivers warning", e);
        }
    }

    private void unregisterReceivers() {
        if (!receiversRegistered) return;
        receiversRegistered = false;
        try {
            if (noisyReceiver != null) appContext.unregisterReceiver(noisyReceiver);
        } catch (Exception ignored) {
        }
        try {
            if (volumeReceiver != null) appContext.unregisterReceiver(volumeReceiver);
        } catch (Exception ignored) {
        }
        noisyReceiver = null;
        volumeReceiver = null;
    }

    private static final class NoisyReceiver extends BroadcastReceiver {
        private final Events events;

        NoisyReceiver(Events events) {
            this.events = events;
        }

        @Override
        public void onReceive(Context context, Intent intent) {
            if (AudioManager.ACTION_AUDIO_BECOMING_NOISY.equals(intent.getAction()) && events != null) {
                events.onAudioBecomingNoisy();
            }
        }
    }

    private static final class VolumeChangedReceiver extends BroadcastReceiver {
        private final ReceiverAudioTrackRunner owner;
        private final Events events;

        VolumeChangedReceiver(ReceiverAudioTrackRunner owner, Events events) {
            this.owner = owner;
            this.events = events;
        }

        @Override
        public void onReceive(Context context, Intent intent) {
            if ("android.media.VOLUME_CHANGED_ACTION".equals(intent.getAction())) {
                int stream = intent.getIntExtra("android.media.EXTRA_VOLUME_STREAM_TYPE", -1);
                if (stream == AudioManager.STREAM_MUSIC && events != null) {
                    events.onVolumeChangedFromHardware(owner.readMusicVolumePct(), owner.isMusicMuted());
                }
            }
        }
    }
}
