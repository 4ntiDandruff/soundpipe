package id.web.megapass.soundpipe;

import android.content.Context;
import android.content.SharedPreferences;
import java.io.File;
import java.io.FileInputStream;
import java.io.FileOutputStream;
import java.nio.charset.StandardCharsets;
import org.json.JSONArray;
import org.json.JSONObject;

public final class PeerStore {
    private static final String PREFS_NAME = "soundpipe_prefs";
    private static final String PEERS_FILE = "peers.json";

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
        try (FileInputStream in = new FileInputStream(peersFile)) {
            byte[] data = new byte[(int) Math.min(peersFile.length(), 1024 * 1024)];
            int read = in.read(data);
            if (read <= 0) {
                return new JSONArray();
            }
            return new JSONArray(new String(data, 0, read, StandardCharsets.UTF_8));
        } catch (Exception ignored) {
            return new JSONArray();
        }
    }

    public synchronized void savePeers(JSONArray peers) {
        File tmp = new File(peersFile.getParentFile(), PEERS_FILE + ".tmp");
        try (FileOutputStream out = new FileOutputStream(tmp)) {
            out.write(peers.toString().getBytes(StandardCharsets.UTF_8));
            out.getFD().sync();
        } catch (Exception ignored) {
            return;
        }
        if (!tmp.renameTo(peersFile)) {
            // Fallback direct overwrite if rename fails across storage boundaries
            try (FileOutputStream out = new FileOutputStream(peersFile)) {
                out.write(peers.toString().getBytes(StandardCharsets.UTF_8));
            } catch (Exception ignored) {
            }
            tmp.delete();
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
            String first = next.length() > 0 ? next.optJSONObject(0).optString("peer_id", "") : "";
            setSelectedPeerId(first);
        }
    }

    public synchronized JSONObject findPeer(String peerId) {
        JSONArray peers = loadPeers();
        for (int i = 0; i < peers.length(); i++) {
            JSONObject item = peers.optJSONObject(i);
            if (item != null && peerId.equals(item.optString("peer_id", ""))) {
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
        return prefs.getInt("lan_buffer_ms", 15);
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
                .putInt("lan_buffer_ms", Math.max(10, Math.min(40, lanBufMs)))
                .putInt("wan_buffer_ms", Math.max(20, Math.min(80, wanBufMs)))
                .putInt("wan_bitrate_kbps", Math.max(96, Math.min(256, wanBitrateKbps)))
                .apply();
    }
}
