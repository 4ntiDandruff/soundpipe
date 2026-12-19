package id.web.megapass.soundpipe;

import android.Manifest;
import android.annotation.SuppressLint;
import android.app.Activity;
import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageManager;
import android.graphics.Color;
import android.graphics.ImageFormat;
import android.graphics.SurfaceTexture;
import android.hardware.camera2.CameraCaptureSession;
import android.hardware.camera2.CameraCharacteristics;
import android.hardware.camera2.CameraDevice;
import android.hardware.camera2.CameraManager;
import android.hardware.camera2.CaptureRequest;
import android.media.Image;
import android.media.ImageReader;
import android.os.Bundle;
import android.os.Handler;
import android.os.HandlerThread;
import android.util.Log;
import android.util.TypedValue;
import android.view.Gravity;
import android.view.Surface;
import android.view.TextureView;
import android.view.View;
import android.view.ViewGroup;
import android.widget.Button;
import android.widget.FrameLayout;
import android.widget.LinearLayout;
import android.widget.TextView;
import java.nio.ByteBuffer;
import java.util.Arrays;
import java.util.concurrent.atomic.AtomicBoolean;
import org.json.JSONObject;

public final class QrScannerActivity extends Activity {
    private static final String TAG = "SoundPipe.QrScan";
    public static final String EXTRA_ADDR = "qr_addr";
    public static final String EXTRA_PIN = "qr_pin";

    private static final int PREVIEW_W = 640;
    private static final int PREVIEW_H = 480;

    private TextureView textureView;
    private HandlerThread camThread;
    private Handler camHandler;
    private CameraDevice cameraDevice;
    private CameraCaptureSession captureSession;
    private ImageReader imageReader;
    private byte[] lumaScratch;
    private long lastDecodeMs = 0L;
    private final AtomicBoolean finished = new AtomicBoolean(false);

    @Override
    protected void onCreate(Bundle savedInstanceState) {
        super.onCreate(savedInstanceState);
        if (checkSelfPermission(Manifest.permission.CAMERA) != PackageManager.PERMISSION_GRANTED) {
            setResult(RESULT_CANCELED);
            finish();
            return;
        }
        setContentView(buildContentView());
    }

    private View buildContentView() {
        float dp = getResources().getDisplayMetrics().density;
        FrameLayout root = new FrameLayout(this);
        root.setBackgroundColor(Color.BLACK);

        textureView = new TextureView(this);
        textureView.setLayoutParams(
                new FrameLayout.LayoutParams(
                        ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT));
        root.addView(textureView);

        // Top calm header bar
        LinearLayout topBar = new LinearLayout(this);
        topBar.setOrientation(LinearLayout.HORIZONTAL);
        topBar.setGravity(Gravity.CENTER_VERTICAL);
        topBar.setBackgroundColor(0xCC0A0C10);
        int padH = Math.round(16 * dp);
        int padTop = Math.round(42 * dp);
        int padBot = Math.round(14 * dp);
        topBar.setPadding(padH, padTop, padH, padBot);
        FrameLayout.LayoutParams topLp =
                new FrameLayout.LayoutParams(
                        ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        topLp.gravity = Gravity.TOP;
        root.addView(topBar, topLp);

        TextView title = new TextView(this);
        title.setText("Scan SoundPipe QR");
        title.setTextColor(0xFFF5F5F7);
        title.setTextSize(TypedValue.COMPLEX_UNIT_SP, 16);
        LinearLayout.LayoutParams titleLp =
                new LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1.0f);
        topBar.addView(title, titleLp);

        Button cancelBtn = new Button(this);
        cancelBtn.setText("Cancel");
        cancelBtn.setAllCaps(false);
        cancelBtn.setTextColor(0xFFF5F5F7);
        cancelBtn.setBackgroundColor(0xFF1F232E);
        cancelBtn.setMinimumHeight(Math.round(48 * dp));
        cancelBtn.setMinimumWidth(Math.round(80 * dp));
        cancelBtn.setOnClickListener(new CancelClickListener(this));
        topBar.addView(cancelBtn);

        // Bottom hint pill
        TextView hint = new TextView(this);
        hint.setText("Point camera at Receiver QR code");
        hint.setTextColor(0xFFF5F5F7);
        hint.setBackgroundColor(0xCC14171F);
        hint.setTextSize(TypedValue.COMPLEX_UNIT_SP, 13);
        hint.setGravity(Gravity.CENTER);
        hint.setPadding(Math.round(18 * dp), Math.round(12 * dp), Math.round(18 * dp), Math.round(12 * dp));
        FrameLayout.LayoutParams hintLp =
                new FrameLayout.LayoutParams(
                        ViewGroup.LayoutParams.WRAP_CONTENT, ViewGroup.LayoutParams.WRAP_CONTENT);
        hintLp.gravity = Gravity.BOTTOM | Gravity.CENTER_HORIZONTAL;
        hintLp.bottomMargin = Math.round(48 * dp);
        root.addView(hint, hintLp);

        return root;
    }

    @Override
    protected void onResume() {
        super.onResume();
        startCamThread();
        if (textureView.isAvailable()) {
            openCamera();
        } else {
            textureView.setSurfaceTextureListener(new SurfaceListener(this));
        }
    }

    @Override
    protected void onPause() {
        closeCamera();
        stopCamThread();
        super.onPause();
    }

    private void startCamThread() {
        camThread = new HandlerThread("SoundPipeQrCam");
        camThread.start();
        camHandler = new Handler(camThread.getLooper());
    }

    private void stopCamThread() {
        if (camThread != null) {
            camThread.quitSafely();
            try {
                camThread.join(500);
            } catch (InterruptedException ignored) {
            }
            camThread = null;
            camHandler = null;
        }
    }

    @SuppressLint("MissingPermission")
    void openCamera() {
        try {
            CameraManager cm = (CameraManager) getSystemService(Context.CAMERA_SERVICE);
            if (cm == null) {
                finishCancelled();
                return;
            }
            String chosenId = null;
            for (String id : cm.getCameraIdList()) {
                CameraCharacteristics cc = cm.getCameraCharacteristics(id);
                Integer facing = cc.get(CameraCharacteristics.LENS_FACING);
                if (facing != null && facing == CameraCharacteristics.LENS_FACING_BACK) {
                    chosenId = id;
                    break;
                }
            }
            if (chosenId == null) {
                String[] ids = cm.getCameraIdList();
                if (ids.length > 0) chosenId = ids[0];
            }
            if (chosenId == null) {
                finishCancelled();
                return;
            }
            cm.openCamera(chosenId, new CameraStateCb(this), camHandler);
        } catch (Exception e) {
            Log.e(TAG, "Camera open failed", e);
            finishCancelled();
        }
    }

    void onCameraOpened(CameraDevice cam) {
        this.cameraDevice = cam;
        try {
            SurfaceTexture st = textureView.getSurfaceTexture();
            if (st == null) {
                finishCancelled();
                return;
            }
            st.setDefaultBufferSize(PREVIEW_W, PREVIEW_H);
            Surface previewSurface = new Surface(st);

            imageReader = ImageReader.newInstance(PREVIEW_W, PREVIEW_H, ImageFormat.YUV_420_888, 2);
            imageReader.setOnImageAvailableListener(new FrameListener(this), camHandler);
            Surface readerSurface = imageReader.getSurface();

            CaptureRequest.Builder req = cam.createCaptureRequest(CameraDevice.TEMPLATE_PREVIEW);
            req.addTarget(previewSurface);
            req.addTarget(readerSurface);
            req.set(
                    CaptureRequest.CONTROL_AF_MODE,
                    CaptureRequest.CONTROL_AF_MODE_CONTINUOUS_PICTURE);

            cam.createCaptureSession(
                    Arrays.asList(previewSurface, readerSurface),
                    new CaptureStateCb(this, req),
                    camHandler);
        } catch (Exception e) {
            Log.e(TAG, "Camera session setup failed", e);
            finishCancelled();
        }
    }

    void onSessionConfigured(CameraCaptureSession session, CaptureRequest.Builder req) {
        this.captureSession = session;
        try {
            session.setRepeatingRequest(req.build(), null, camHandler);
        } catch (Exception e) {
            Log.e(TAG, "Repeating preview request failed", e);
            finishCancelled();
        }
    }

    void onFrameAvailable(ImageReader reader) {
        Image img = null;
        try {
            img = reader.acquireLatestImage();
            if (img == null || finished.get()) return;

            long now = System.currentTimeMillis();
            if (now - lastDecodeMs < 120L) return;
            lastDecodeMs = now;

            Image.Plane yPlane = img.getPlanes()[0];
            ByteBuffer buf = yPlane.getBuffer();
            int len = buf.remaining();
            if (len <= 0) return;
            if (lumaScratch == null || lumaScratch.length < len) {
                lumaScratch = new byte[len];
            }
            buf.get(lumaScratch, 0, len);
            int width = img.getWidth();
            int height = img.getHeight();
            int rowStride = yPlane.getRowStride();

            String decoded = NativeBridge.nativeDecodeQrLuma(lumaScratch, width, height, rowStride);
            if (decoded != null && !decoded.isEmpty()) {
                JSONObject obj = new JSONObject(decoded);
                String addr = obj.optString("addr", "");
                String pin = obj.optString("pin", "");
                if (!addr.isEmpty() && pin.length() == 6 && finished.compareAndSet(false, true)) {
                    runOnUiThread(new DeliverResultTask(this, addr, pin));
                }
            }
        } catch (Exception e) {
            Log.w(TAG, "QR frame decode warning", e);
        } finally {
            if (img != null) {
                try {
                    img.close();
                } catch (Exception ignored) {
                }
            }
        }
    }

    void deliverSuccess(String addr, String pin) {
        Intent res = new Intent();
        res.putExtra(EXTRA_ADDR, addr);
        res.putExtra(EXTRA_PIN, pin);
        setResult(RESULT_OK, res);
        finish();
    }

    void finishCancelled() {
        if (finished.compareAndSet(false, true)) {
            runOnUiThread(new CancelFinishTask(this));
        }
    }

    private void closeCamera() {
        if (captureSession != null) {
            try {
                captureSession.close();
            } catch (Exception ignored) {
            }
            captureSession = null;
        }
        if (cameraDevice != null) {
            try {
                cameraDevice.close();
            } catch (Exception ignored) {
            }
            cameraDevice = null;
        }
        if (imageReader != null) {
            try {
                imageReader.close();
            } catch (Exception ignored) {
            }
            imageReader = null;
        }
    }

    private static final class CancelClickListener implements View.OnClickListener {
        private final QrScannerActivity host;

        CancelClickListener(QrScannerActivity host) {
            this.host = host;
        }

        @Override
        public void onClick(View v) {
            host.finishCancelled();
        }
    }

    private static final class DeliverResultTask implements Runnable {
        private final QrScannerActivity host;
        private final String addr;
        private final String pin;

        DeliverResultTask(QrScannerActivity host, String addr, String pin) {
            this.host = host;
            this.addr = addr;
            this.pin = pin;
        }

        @Override
        public void run() {
            host.deliverSuccess(addr, pin);
        }
    }

    private static final class CancelFinishTask implements Runnable {
        private final QrScannerActivity host;

        CancelFinishTask(QrScannerActivity host) {
            this.host = host;
        }

        @Override
        public void run() {
            host.setResult(RESULT_CANCELED);
            host.finish();
        }
    }

    private static final class SurfaceListener implements TextureView.SurfaceTextureListener {
        private final QrScannerActivity host;

        SurfaceListener(QrScannerActivity host) {
            this.host = host;
        }

        @Override
        public void onSurfaceTextureAvailable(SurfaceTexture surface, int width, int height) {
            host.openCamera();
        }

        @Override
        public void onSurfaceTextureSizeChanged(SurfaceTexture surface, int width, int height) {}

        @Override
        public boolean onSurfaceTextureDestroyed(SurfaceTexture surface) {
            return true;
        }

        @Override
        public void onSurfaceTextureUpdated(SurfaceTexture surface) {}
    }

    private static final class CameraStateCb extends CameraDevice.StateCallback {
        private final QrScannerActivity host;

        CameraStateCb(QrScannerActivity host) {
            this.host = host;
        }

        @Override
        public void onOpened(CameraDevice camera) {
            host.onCameraOpened(camera);
        }

        @Override
        public void onDisconnected(CameraDevice camera) {
            camera.close();
            host.finishCancelled();
        }

        @Override
        public void onError(CameraDevice camera, int error) {
            camera.close();
            host.finishCancelled();
        }
    }

    private static final class CaptureStateCb extends CameraCaptureSession.StateCallback {
        private final QrScannerActivity host;
        private final CaptureRequest.Builder req;

        CaptureStateCb(QrScannerActivity host, CaptureRequest.Builder req) {
            this.host = host;
            this.req = req;
        }

        @Override
        public void onConfigured(CameraCaptureSession session) {
            host.onSessionConfigured(session, req);
        }

        @Override
        public void onConfigureFailed(CameraCaptureSession session) {
            host.finishCancelled();
        }
    }

    private static final class FrameListener implements ImageReader.OnImageAvailableListener {
        private final QrScannerActivity host;

        FrameListener(QrScannerActivity host) {
            this.host = host;
        }

        @Override
        public void onImageAvailable(ImageReader reader) {
            host.onFrameAvailable(reader);
        }
    }
}
