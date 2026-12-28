package id.web.megapass.soundpipe;

public final class NativeBridge {
    static {
        System.loadLibrary("soundpipe_android");
    }

    private NativeBridge() {}

    public static native String nativePair(String hostPort, String pin, String deviceName);

    public static native long nativeStartSession(
            String peerJson, String modeStr, int jitterMs, int bitrateKbps, boolean isMic);

    public static native void nativeStopSession(long handle);

    public static native void nativeSetRemoteOutputVolume(long handle, int volumePct);

    public static native void nativeSetRemoteMute(long handle, boolean muted);

    public static native String nativeSetRemoteMuteStandalone(String peerJson, boolean muted);

    public static native String nativeDecodeQrLuma(
            byte[] yPlane, int width, int height, int rowStride);

    public static native String nativeSetRemoteOutputVolumeStandalone(
            String peerJson, int volumePct);

    public static native String nativeGetRemoteOutputVolumeStandalone(String peerJson);

    public static native void nativeSetGain(long handle, float gain);

    public static native int nativePushPcm16(
            long handle, short[] samples, int count, int channels);

    public static native String nativeTriggerTestTone(long handle);

    public static native String nativePlayStandaloneTestTone(
            String peerJson, String modeStr, int jitterMs, int bitrateKbps);

    public static native String nativeGetTelemetryJson(long handle);

    public static native long nativeStartReceiver(
            String deviceName, String peersJson, int ctrlPort, int mediaPort);

    public static native void nativeStopReceiver(long handle);

    public static native int nativePullReceiverPcm16(
            long handle, short[] outSamples, int count);

    public static native String nativeReceiverStartPairing(long handle);

    public static native void nativeReceiverStopPairing(long handle);

    public static native void nativeReceiverSetVolumeState(
            long handle, int volumePct, boolean muted);

    public static native String nativeReceiverTakePendingVolumeCmd(long handle);

    public static native String nativeReceiverTakeNewPeers(long handle);

    public static native void nativeReceiverSetSenderTrim(
            long handle, int senderId, int trimPct);

    public static native void nativeReceiverSetSenderMuted(
            long handle, int senderId, boolean muted);

    public static native void nativeReceiverSetDuckingEnabled(
            long handle, boolean enabled);

    public static native String nativeReceiverTelemetry(long handle);
}
