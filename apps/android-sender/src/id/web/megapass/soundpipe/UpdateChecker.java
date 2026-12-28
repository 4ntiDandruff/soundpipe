package id.web.megapass.soundpipe;

import android.content.Context;
import android.content.Intent;
import android.content.pm.PackageInfo;
import android.net.Uri;
import android.os.Build;
import android.provider.Settings;
import java.io.BufferedInputStream;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.io.InputStream;
import java.net.HttpURLConnection;
import java.net.URL;
import java.nio.charset.StandardCharsets;
import java.security.MessageDigest;
import org.json.JSONArray;
import org.json.JSONObject;

public final class UpdateChecker {
    private static final String LATEST_RELEASE_URL =
            "https://api.github.com/repos/4ntiDandruff/soundpipe/releases/latest";

    private UpdateChecker() {}

    public static String getCurrentVersion(Context context) {
        try {
            PackageInfo pi = context.getPackageManager().getPackageInfo(context.getPackageName(), 0);
            return pi.versionName != null ? pi.versionName : "0.0.0";
        } catch (Exception e) {
            return "0.0.0";
        }
    }

    public static String checkLatestJson(Context context) {
        JSONObject out = new JSONObject();
        String current = getCurrentVersion(context);
        try {
            out.put("current", current);
            String body = httpGetString(LATEST_RELEASE_URL, 8000);
            JSONObject rel = new JSONObject(body);
            String tag = rel.optString("tag_name", "").trim();
            String latest = tag.startsWith("v") || tag.startsWith("V") ? tag.substring(1) : tag;
            String htmlUrl = rel.optString("html_url", "");
            String apkUrl = "";
            String apkName = "";
            String sumsUrl = "";

            JSONArray assets = rel.optJSONArray("assets");
            if (assets != null) {
                for (int i = 0; i < assets.length(); i++) {
                    JSONObject a = assets.optJSONObject(i);
                    if (a == null) continue;
                    String name = a.optString("name", "");
                    String dl = a.optString("browser_download_url", "");
                    if (name.endsWith(".apk") && apkUrl.isEmpty()) {
                        apkName = name;
                        apkUrl = dl;
                    } else if (name.equalsIgnoreCase("SHA256SUMS.txt")
                            || name.equalsIgnoreCase("SHA256SUMS")) {
                        sumsUrl = dl;
                    }
                }
            }

            String expectedSha256 = "";
            if (!sumsUrl.isEmpty() && !apkName.isEmpty()) {
                try {
                    String sums = httpGetString(sumsUrl, 6000);
                    for (String line : sums.split("\\r?\\n")) {
                        if (line.contains(apkName)) {
                            String[] parts = line.trim().split("\\s+");
                            if (parts.length > 0 && parts[0].length() == 64) {
                                expectedSha256 = parts[0].toLowerCase();
                                break;
                            }
                        }
                    }
                } catch (Exception ignored) {
                }
            }

            boolean hasUpdate = !latest.isEmpty() && compareVersions(latest, current) > 0;
            out.put("ok", true);
            out.put("latest", latest);
            out.put("has_update", hasUpdate);
            out.put("apk_url", apkUrl);
            out.put("apk_name", apkName);
            out.put("sha256", expectedSha256);
            out.put("release_url", htmlUrl);
        } catch (Exception e) {
            try {
                out.put("ok", false);
                out.put("error", e.getMessage() != null ? e.getMessage() : "Network error");
            } catch (Exception ignored) {
            }
        }
        return out.toString();
    }

    public static String downloadAndLaunchInstaller(
            Context context, String apkUrl, String expectedSha256) {
        JSONObject out = new JSONObject();
        try {
            if (apkUrl == null || !apkUrl.startsWith("https://")) {
                throw new IllegalArgumentException("Invalid APK URL");
            }
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O
                    && !context.getPackageManager().canRequestPackageInstalls()) {
                Intent perm = new Intent(
                        Settings.ACTION_MANAGE_UNKNOWN_APP_SOURCES,
                        Uri.parse("package:" + context.getPackageName()));
                perm.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK);
                context.startActivity(perm);
                out.put("ok", false);
                out.put("needs_permission", true);
                out.put("error", "Allow install from this source, then tap Install again.");
                return out.toString();
            }

            File dest = ApkFileProvider.getUpdateFile(context);
            File tmp = new File(dest.getParentFile(), dest.getName() + ".part");
            httpDownloadFile(apkUrl, tmp, 30000);

            if (expectedSha256 != null && expectedSha256.length() == 64) {
                String actual = sha256Hex(tmp);
                if (!actual.equalsIgnoreCase(expectedSha256)) {
                    //noinspection ResultOfMethodCallIgnored
                    tmp.delete();
                    throw new SecurityException("SHA-256 mismatch");
                }
            }

            if (dest.exists()) {
                //noinspection ResultOfMethodCallIgnored
                dest.delete();
            }
            if (!tmp.renameTo(dest)) {
                throw new IllegalStateException("Failed to finalize update file");
            }

            Intent install = new Intent(Intent.ACTION_VIEW);
            install.setDataAndType(
                    ApkFileProvider.getUpdateUri(),
                    "application/vnd.android.package-archive");
            install.addFlags(Intent.FLAG_GRANT_READ_URI_PERMISSION | Intent.FLAG_ACTIVITY_NEW_TASK);
            context.startActivity(install);

            out.put("ok", true);
        } catch (Exception e) {
            try {
                out.put("ok", false);
                out.put("error", e.getMessage() != null ? e.getMessage() : "Update failed");
            } catch (Exception ignored) {
            }
        }
        return out.toString();
    }

    static int compareVersions(String a, String b) {
        String[] pa = a.split("[^0-9]+");
        String[] pb = b.split("[^0-9]+");
        int n = Math.max(pa.length, pb.length);
        for (int i = 0; i < n; i++) {
            int va = (i < pa.length && !pa[i].isEmpty()) ? parseIntSafe(pa[i]) : 0;
            int vb = (i < pb.length && !pb[i].isEmpty()) ? parseIntSafe(pb[i]) : 0;
            if (va != vb) return Integer.compare(va, vb);
        }
        return 0;
    }

    private static int parseIntSafe(String s) {
        try {
            return Integer.parseInt(s);
        } catch (Exception e) {
            return 0;
        }
    }

    private static String httpGetString(String urlStr, int timeoutMs) throws Exception {
        HttpURLConnection conn = (HttpURLConnection) new URL(urlStr).openConnection();
        conn.setConnectTimeout(timeoutMs);
        conn.setReadTimeout(timeoutMs);
        conn.setRequestProperty("Accept", "application/vnd.github+json");
        conn.setRequestProperty("User-Agent", "SoundPipe-Android-OTA");
        int code = conn.getResponseCode();
        if (code < 200 || code >= 300) {
            throw new IllegalStateException("HTTP " + code);
        }
        try (InputStream is = new BufferedInputStream(conn.getInputStream());
                ByteArrayOutputStream bos = new ByteArrayOutputStream()) {
            byte[] buf = new byte[4096];
            int n;
            while ((n = is.read(buf)) >= 0) {
                bos.write(buf, 0, n);
            }
            return bos.toString(StandardCharsets.UTF_8.name());
        } finally {
            conn.disconnect();
        }
    }

    private static void httpDownloadFile(String urlStr, File dest, int timeoutMs) throws Exception {
        HttpURLConnection conn = (HttpURLConnection) new URL(urlStr).openConnection();
        conn.setInstanceFollowRedirects(true);
        conn.setConnectTimeout(timeoutMs);
        conn.setReadTimeout(timeoutMs);
        conn.setRequestProperty("User-Agent", "SoundPipe-Android-OTA");
        int code = conn.getResponseCode();
        if (code < 200 || code >= 300) {
            throw new IllegalStateException("HTTP " + code);
        }
        try (InputStream is = new BufferedInputStream(conn.getInputStream());
                FileOutputStream fos = new FileOutputStream(dest)) {
            byte[] buf = new byte[8192];
            int n;
            while ((n = is.read(buf)) >= 0) {
                fos.write(buf, 0, n);
            }
            fos.flush();
        } finally {
            conn.disconnect();
        }
    }

    private static String sha256Hex(File file) throws Exception {
        MessageDigest md = MessageDigest.getInstance("SHA-256");
        try (InputStream is = new BufferedInputStream(new FileInputStream(file))) {
            byte[] buf = new byte[8192];
            int n;
            while ((n = is.read(buf)) >= 0) {
                md.update(buf, 0, n);
            }
        }
        StringBuilder sb = new StringBuilder(64);
        for (byte b : md.digest()) {
            sb.append(String.format("%02x", b));
        }
        return sb.toString();
    }
}
