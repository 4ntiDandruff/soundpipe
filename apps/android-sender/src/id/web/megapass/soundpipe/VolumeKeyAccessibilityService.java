package id.web.megapass.soundpipe;

import android.accessibilityservice.AccessibilityService;
import android.accessibilityservice.AccessibilityServiceInfo;
import android.view.KeyEvent;
import android.view.accessibility.AccessibilityEvent;

/**
 * Lightweight hardware Volume Up/Down priority interceptor.
 * Strictly passive when SoundPipe is idle (returns false immediately).
 * Only intercepts VOLUME_UP / VOLUME_DOWN while SoundPipeService is actively streaming,
 * routing them directly to the remote Linux speaker even inside YouTube, TikTok, or Home.
 */
public final class VolumeKeyAccessibilityService extends AccessibilityService {
    private static volatile boolean connected = false;

    public static boolean isEnabled() {
        return connected;
    }

    @Override
    protected void onServiceConnected() {
        super.onServiceConnected();
        connected = true;
        AccessibilityServiceInfo info = getServiceInfo();
        if (info != null) {
            info.flags |= AccessibilityServiceInfo.FLAG_REQUEST_FILTER_KEY_EVENTS;
            setServiceInfo(info);
        }
    }

    @Override
    public void onAccessibilityEvent(AccessibilityEvent event) {
        // Zero-bloat: no screen inspection needed; only key events are filtered.
    }

    @Override
    public void onInterrupt() {}

    @Override
    public boolean onUnbind(android.content.Intent intent) {
        connected = false;
        return super.onUnbind(intent);
    }

    @Override
    public void onDestroy() {
        connected = false;
        super.onDestroy();
    }

    @Override
    protected boolean onKeyEvent(KeyEvent event) {
        if (event == null || !SoundPipeService.isRunningStreaming()) {
            return false;
        }
        int code = event.getKeyCode();
        if (code != KeyEvent.KEYCODE_VOLUME_UP && code != KeyEvent.KEYCODE_VOLUME_DOWN) {
            return false;
        }
        SoundPipeService svc = SoundPipeService.getInstance();
        if (svc == null) {
            return false;
        }
        if (event.getAction() == KeyEvent.ACTION_DOWN) {
            int delta = (code == KeyEvent.KEYCODE_VOLUME_UP) ? 5 : -5;
            svc.adjustVolumeFromGlobalKey(delta);
        }
        return true;
    }
}
