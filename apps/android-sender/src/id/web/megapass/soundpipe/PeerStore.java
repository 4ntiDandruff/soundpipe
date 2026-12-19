package id.web.megapass.soundpipe;

import android.content.Context;
import android.content.SharedPreferences;
import android.util.Log;
import java.io.ByteArrayOutputStream;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.nio.charset.StandardCharsets;
import org.json.JSONArray;
import org.json.JSONObject;

public final class PeerStore {
    private static final String TAG = "SoundPipe.PeerStore";
    private static final String PREFS_NAME = "soundpipe_prefs";
    private static final String PEERS_FILE = "peers.json";
    private static final int MAX_PEERS_BYTES = 1024 * 1024;

    private final File peersFile;
    private final SharedPreferences prefs;

    public PeerStore(Context context) {
        Context app = context.getApplicationContext();
        this.peersFile = new File(app.getFilesDir(), PEERS_FILE);
        this.prefs = app.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE);
    }

    public synchronized JSONArray loadPeers() {
        if (!peersFile.exists()) {
            return new JSONArray();
        }
        try (FileInputStream in = new FileInputStream(peersFile);
                ByteArrayOutputStream out = new ByteArrayOutputStream()) {
            byte[] buf = new byte[4096];
            int total = 0;
            int n;
            while ((n = in.read(buf)) > 0) {
                total += n;
                if (total > MAX_PEERS_BYTES) {
                    Log.w(TAG, "peers.json exceeds maximum size limit");
                    return new JSONArray();
                }
                out.write(buf, 0, n);
            }
            if (total == 0) {
                return new JSONArray();
            }
            return new JSONArray(new String(out.toByteArray(), StandardCharsets.UTF_8));
        } catch (Exception e) {
            Log.w(TAG, "Failed to load peers.json", e);
            return new JSONArray();
        }
    }

    public synchronized void savePeers(JSONArray peers) {
        File tmp = new File(peersFile.getParentFile(), PEERS_FILE + ".tmp");
        byte[] bytes = peers.toString().getBytes(StandardCharsets.UTF_8);
        try (FileOutputStream out = new FileOutputStream(tmp)) {
            out.write(bytes);
            out.getFD().sync();
        } catch (Exception e) {
            Log.w(TAG, "Failed to write peers.json.tmp", e);
            return;
        }
        if (!tmp.renameTo(peersFile)) {
            try (FileOutputStream out = new FileOutputStream(peersFile)) {
                out.write(bytes);
                out.getFD().sync();
            } catch (Exception e) {
                Log.w(TAG, "Failed to fallback-write peers.json", e);
            }
            if (!tmp.delete()) {
                Log.w(TAG, "Failed to clean up peers.json.tmp");
            }
        }
    }

    public synchronized void upsertPeer(JSONObject peer) {
        String id = peer.optString("peer_id", "");
        if (id.isEmpty()) return;
        JSONArray existing = loadPeers();
        JSONArray next = new JSONArray();
        boolean replaced = false;
        for (int i = 0; i < existing.length(); i++) {
            JSONObject item = existing.optJSONObject(i);
            if (item == null) continue;
            if (id.equals(item.optString("peer_id", ""))) {
                next.put(peer);
                replaced = true;
            } else {
                next.put(item);
            }
        }
        if (!replaced) {
            next.put(peer);
        }
        savePeers(next);
        setSelectedPeerId(id);
    }

    public synchronized void removePeer(String peerId) {
        JSONArray existing = loadPeers();
        JSONArray next = new JSONArray();
        for (int i = 0; i < existing.length(); i++) {
            JSONObject item = existing.optJSONObject(i);
            if (item != null && !peerId.equals(item.optString("peer_id", ""))) {
                next.put(item);
            }
        }
        savePeers(next);
        if (peerId.equals(getSelectedPeerId())) {
            String first =
                    next.length() > 0 && next.optJSONObject(0) != null
                            ? next.optJSONObject(0).optString("peer_id", "")
                            : "";
            setSelectedPeerId(first);
        }
    }

    public synchronized JSONObject findPeer(String peerId) {
        JSONArray peers = loadPeers();
        for (int i = 0; i < peers.length(); i++) {
            JSONObject item = peers.optJSONObject(i);
            if (item != null && peerId != null && peerId.equals(item.optString("peer_id", ""))) {
                return item;
            }
        }
        return peers.length() > 0 ? peers.optJSONObject(0) : null;
    }

    public String getSelectedPeerId() {
        return prefs.getString("selected_peer_id", "");
    }

    public void setSelectedPeerId(String peerId) {
        prefs.edit().putString("selected_peer_id", peerId == null ? "" : peerId).apply();
    }

    public String getSourceMode() {
        return prefs.getString("source_mode", "media");
    }

    public void setSourceMode(String mode) {
        String clean = "mic".equals(mode) ? "mic" : "media";
        prefs.edit().putString("source_mode", clean).apply();
    }

    public String getTransportMode() {
        return prefs.getString("transport_mode", "lan_pcm");
    }

    public void setTransportMode(String mode) {
        String clean = "wan_opus".equals(mode) ? "wan_opus" : "lan_pcm";
        prefs.edit().putString("transport_mode", clean).apply();
    }

    public String getTheme() {
        return prefs.getString("theme", "dark");
    }

    public String getLang() {
        return prefs.getString("lang", "en");
    }

    public int getLanBufferMs() {
        return Math.max(20, Math.min(60, prefs.getInt("lan_buffer_ms", 35)));
    }

    public int getVolumePct() {
        return Math.max(0, Math.min(100, prefs.getInt("volume_pct", 100)));
    }

    public void setVolumePct(int pct) {
        prefs.edit().putInt("volume_pct", Math.max(0, Math.min(100, pct))).apply();
    }

    public boolean getAutoMutePhone() {
        return prefs.getBoolean("auto_mute_phone", true);
    }

    public void setAutoMutePhone(boolean enabled) {
        prefs.edit().putBoolean("auto_mute_phone", enabled).apply();
    }

    public int getWanBufferMs() {
        return prefs.getInt("wan_buffer_ms", 40);
    }

    public int getWanBitrateKbps() {
        return prefs.getInt("wan_bitrate_kbps", 160);
    }

    public void savePreferences(
            String theme, String lang, int lanBufMs, int wanBufMs, int wanBitrateKbps) {
        prefs.edit()
                .putString("theme", "light".equals(theme) ? "light" : "dark")
                .putString("lang", "id".equals(lang) ? "id" : "en")
                .putInt("lan_buffer_ms", Math.max(20, Math.min(60, lanBufMs)))
                .putInt("wan_buffer_ms", Math.max(20, Math.min(80, wanBufMs)))
                .putInt("wan_bitrate_kbps", Math.max(96, Math.min(256, wanBitrateKbps)))
                .apply();
    }
}
