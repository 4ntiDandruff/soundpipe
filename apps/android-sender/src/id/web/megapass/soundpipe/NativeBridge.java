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
}
