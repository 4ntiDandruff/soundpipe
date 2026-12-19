package id.web.megapass.soundpipe;

import android.media.AudioAttributes;
import android.media.AudioFormat;
import android.media.AudioPlaybackCaptureConfiguration;
import android.media.AudioRecord;
import android.media.MediaRecorder;
import android.media.projection.MediaProjection;
import android.os.Process;
import android.util.Log;
import java.util.concurrent.atomic.AtomicBoolean;

public final class AudioCaptureEngine {
    private static final String TAG = "SoundPipe.AudioCap";
    public static final int SAMPLE_RATE = 48000;

    public interface FrameConsumer {
        void onPcm16(short[] samples, int count, int channels);
    }

    public interface ErrorHandler {
        void onCaptureError(String message);
    }

    private final AtomicBoolean running = new AtomicBoolean(false);
    private AudioRecord audioRecord;
    private Thread captureThread;
    private int channels = 2;

    public synchronized void startMedia(
            MediaProjection projection, FrameConsumer consumer, ErrorHandler onError)
            throws Exception {
        stop();
        AudioPlaybackCaptureConfiguration config =
                new AudioPlaybackCaptureConfiguration.Builder(projection)
                        .addMatchingUsage(AudioAttributes.USAGE_MEDIA)
                        .addMatchingUsage(AudioAttributes.USAGE_GAME)
                        .addMatchingUsage(AudioAttributes.USAGE_UNKNOWN)
                        .build();

        AudioFormat format =
                new AudioFormat.Builder()
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setSampleRate(SAMPLE_RATE)
                        .setChannelMask(AudioFormat.CHANNEL_IN_STEREO)
                        .build();

        int minBuf =
                AudioRecord.getMinBufferSize(
                        SAMPLE_RATE, AudioFormat.CHANNEL_IN_STEREO, AudioFormat.ENCODING_PCM_16BIT);
        int bufBytes = Math.max(minBuf * 2, 480 * 4 * 4);

        AudioRecord rec =
                new AudioRecord.Builder()
                        .setAudioFormat(format)
                        .setBufferSizeInBytes(bufBytes)
                        .setAudioPlaybackCaptureConfig(config)
                        .build();

        if (rec.getState() != AudioRecord.STATE_INITIALIZED) {
            rec.release();
            throw new IllegalStateException("AudioPlaybackCapture AudioRecord init failed");
        }
        this.channels = 2;
        startReaderLoop(rec, 2, consumer, onError);
    }

    public synchronized void startMic(FrameConsumer consumer, ErrorHandler onError)
            throws Exception {
        stop();
        AudioFormat format =
                new AudioFormat.Builder()
                        .setEncoding(AudioFormat.ENCODING_PCM_16BIT)
                        .setSampleRate(SAMPLE_RATE)
                        .setChannelMask(AudioFormat.CHANNEL_IN_MONO)
                        .build();

        int minBuf =
                AudioRecord.getMinBufferSize(
                        SAMPLE_RATE, AudioFormat.CHANNEL_IN_MONO, AudioFormat.ENCODING_PCM_16BIT);
        int bufBytes = Math.max(minBuf * 2, 480 * 2 * 4);

        AudioRecord rec =
                new AudioRecord.Builder()
                        .setAudioSource(MediaRecorder.AudioSource.MIC)
                        .setAudioFormat(format)
                        .setBufferSizeInBytes(bufBytes)
                        .build();

        if (rec.getState() != AudioRecord.STATE_INITIALIZED) {
            rec.release();
            throw new IllegalStateException("Microphone AudioRecord init failed");
        }
        this.channels = 1;
        startReaderLoop(rec, 1, consumer, onError);
    }

    private void startReaderLoop(
            AudioRecord rec, int ch, FrameConsumer consumer, ErrorHandler onError) {
        this.audioRecord = rec;
        running.set(true);
        rec.startRecording();

        // 5 ms chunk size = 240 frames * channels
        final int readShorts = 240 * ch;
        captureThread =
                new Thread(
                        () -> {
                            Process.setThreadPriority(Process.THREAD_PRIORITY_URGENT_AUDIO);
                            short[] buf = new short[readShorts];
                            while (running.get()) {
                                int n = rec.read(buf, 0, buf.length, AudioRecord.READ_BLOCKING);
                                if (n > 0) {
                                    consumer.onPcm16(buf, n, ch);
                                } else if (n == AudioRecord.ERROR_INVALID_OPERATION
                                        || n == AudioRecord.ERROR_DEAD_OBJECT) {
                                    if (running.get() && onError != null) {
                                        onError.onCaptureError("Audio capture interrupted");
                                    }
                                    break;
                                }
                            }
                        },
                        "soundpipe-audio-cap");
        captureThread.start();
    }

    public synchronized void stop() {
        running.set(false);
        AudioRecord rec = this.audioRecord;
        this.audioRecord = null;
        if (rec != null) {
            try {
                if (rec.getRecordingState() == AudioRecord.RECORDSTATE_RECORDING) {
                    rec.stop();
                }
            } catch (Exception e) {
                Log.w(TAG, "AudioRecord cleanup warning", e);
            }
            try {
                rec.release();
            } catch (Exception e) {
                Log.w(TAG, "AudioRecord cleanup warning", e);
            }
        }
        Thread t = this.captureThread;
        this.captureThread = null;
        if (t != null && t != Thread.currentThread()) {
            try {
                t.join(500);
            } catch (InterruptedException ignored) {
                Thread.currentThread().interrupt();
            }
        }
    }

    public int getChannels() {
        return channels;
    }
}
