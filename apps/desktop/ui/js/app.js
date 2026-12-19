function spawnTouchWave(e) {
  if (window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
  const btn = e.target && e.target.closest ? e.target.closest(".sp-btn, .sp-power-btn, .sp-menu-item, .sp-seg-btn") : null;
  if (!btn || btn.disabled) return;
  const rect = btn.getBoundingClientRect();
  if (!rect.width || !rect.height) return;
  const wave = document.createElement("span");
  wave.className = "sp-ink";
  const size = Math.max(rect.width, rect.height);
  const x = typeof e.clientX === "number" && e.clientX > 0 ? e.clientX - rect.left : rect.width / 2;
  const y = typeof e.clientY === "number" && e.clientY > 0 ? e.clientY - rect.top : rect.height / 2;
  wave.style.width = size + "px";
  wave.style.height = size + "px";
  wave.style.left = x + "px";
  wave.style.top = y + "px";
  btn.appendChild(wave);
  const cleanup = () => wave.remove();
  wave.addEventListener("animationend", cleanup, { once: true });
  setTimeout(cleanup, 540);
  if (btn.classList.contains("sp-power-btn") && btn.parentElement) {
    const burst = document.createElement("span");
    burst.className = "sp-power-burst";
    btn.parentElement.appendChild(burst);
    const cleanBurst = () => burst.remove();
    burst.addEventListener("animationend", cleanBurst, { once: true });
    setTimeout(cleanBurst, 580);
  }
}

let _spSupportsDispTrans;
function supportsTopLayerExit() {
  if (!window.CSS || !window.CSS.supports || !window.CSS.supports("overlay", "auto")) return false;
  if (_spSupportsDispTrans !== undefined) return _spSupportsDispTrans;
  if (!window.CSS.supports("transition-behavior", "allow-discrete") || !document.body) return false;
  const probe = document.createElement("div");
  probe.style.cssText = "transition: display 1s allow-discrete !important; display: block;";
  document.body.appendChild(probe);
  getComputedStyle(probe).display;
  probe.style.display = "none";
  _spSupportsDispTrans = getComputedStyle(probe).display === "block";
  probe.remove();
  return _spSupportsDispTrans;
}

async function closeTopLayer(dlg) {
  if (!dlg || !dlg.open || dlg.hasAttribute("data-closing")) return;
  if (!supportsTopLayerExit()) {
    dlg.setAttribute("data-closing", "");
    const anims = dlg.getAnimations ? dlg.getAnimations({ subtree: true }) : [];
    if (anims.length > 0) {
      await Promise.race([
        Promise.allSettled(anims.map((a) => a.finished)),
        new Promise((r) => setTimeout(r, 260))
      ]);
    }
    if (!dlg.hasAttribute("data-closing")) return;
    dlg.removeAttribute("data-closing");
  }
  if (dlg.open) dlg.close();
}

function soundpipeApp() {
  const hasTauri = Boolean(window.__TAURI__ && window.__TAURI__.core);

  return {
    daemonStatus: "connected",
    role: "sender",
    tabInitialized: false,
    theme: "dark",
    lang: "en",
    openDropdown: null,
    selectedPeerId: null,
    testPlaying: false,
    testTimer: null,
    outputVolumePct: 100,
    outputMuted: false,
    lastVolTouchMs: 0,
    lastMuteTouchMs: 0,
    volSendTimer: null,
    lanBufferOptions: [15, 20, 25, 35],
    wanBufferOptions: [20, 30, 40, 60],
    bitrateOptions: [128, 160, 192],
    config: {
      device_name: "linux-host",
      role: "sender",
      control_port: 47100,
      media_port: 47101,
      output_sink: null,
      lock_output_unity: false,
      receiver_autostart: false,
      auto_set_default_sink: true,
      default_mode: "lan_pcm",
      lan_buffer_ms: 25,
      wan_buffer_ms: 40,
      wan_bitrate_kbps: 160,
      ui_theme: "dark",
      ui_lang: "en",
      auto_ducking_enabled: true,
      panic_mute_hotkey_enabled: true
    },
    peers: [],
    discovered: [],
    sinks: [],
    connectedPeerId: null,
    receiverRunning: false,
    pairing: { active: false, pin: null, expires_in_secs: 0, qr_svg: null, pair_uri: null },
    telemetry: {
      role: "sender",
      connected: false,
      receiver_running: false,
      active_peer_name: null,
      mode: "lan_pcm",
      mixer_rms_l_db: -120,
      mixer_rms_r_db: -120,
      mixer_peak_l_db: -120,
      mixer_peak_r_db: -120,
      limiter_gr_db: 0,
      clipped_samples: 0,
      latency_ms: 0,
      jitter_ms: 0,
      packet_loss_pct: 0,
      active_bt_codec: null,
      output_volume_pct: 100,
      output_muted: false,
      senders: [],
      alerts: []
    },
    selectedMode: "lan_pcm",
    pairAddr: "",
    pairPin: "",
    pairError: "",
    busy: false,
    notice: "",
    undoPeer: null,
    undoTimer: null,
    pinTimer: null,

    t(key) {
      const dict = window.SOUNDPIPE_I18N[this.lang] || window.SOUNDPIPE_I18N.en;
      return dict[key] || window.SOUNDPIPE_I18N.en[key] || key;
    },

    isActive() {
      return this.role === "sender"
        ? Boolean(this.connectedPeerId)
        : Boolean(this.receiverRunning);
    },

    heroTitle() {
      return this.role === "sender"
        ? this.t("you_are_sender")
        : this.t("you_are_receiver");
    },

    heroSubtitle() {
      if (this.role === "sender") {
        const peer = this.activeOrSelectedPeer();
        if (this.connectedPeerId && peer) {
          const modeTxt = this.selectedMode === "lan_pcm" ? this.t("mode_lan") : this.t("mode_wan");
          return this.t("sender_streaming_to") + " " + peer.name + " · " + modeTxt;
        }
        if (this.receiverRunning) {
          return this.t("bg_receiver_running") + " " + this.selectedSinkShortLabel();
        }
        if (peer) {
          return this.t("sender_ready_for") + " " + peer.name;
        }
        return this.t("sender_need_pair");
      }
      if (this.receiverRunning) {
        const count = (this.telemetry.senders || []).length;
        const sinkName = this.selectedSinkShortLabel();
        if (count > 0) {
          return this.t("receiver_listening_on") + " " + sinkName + " · " + count + " " + this.t("senders_connected_suffix");
        }
        return this.t("receiver_listening_on") + " " + sinkName;
      }
      if (this.connectedPeerId) {
        const peer = this.activeOrSelectedPeer();
        const target = peer ? peer.name : this.t("role_receiver");
        return this.t("bg_sender_running") + " " + target;
      }
      return this.t("receiver_stopped");
    },

    activeOrSelectedPeer() {
      const id = this.connectedPeerId || this.selectedPeerId;
      if (id) {
        const found = this.peers.find((p) => p.peer_id === id);
        if (found) return found;
      }
      return this.peers.length > 0 ? this.peers[0] : null;
    },

    unpairedDiscovered() {
      const pairedAddrs = new Set(this.peers.map((p) => (p.last_addr || "").trim()));
      const pairedNames = new Set(this.peers.map((p) => (p.name || "").trim().toLowerCase()));
      return this.discovered.filter((srv) => {
        const addr = (srv.addr || "").trim();
        const name = (srv.name || "").trim().toLowerCase();
        return !pairedAddrs.has(addr) && !pairedNames.has(name);
      });
    },

    selectedPeerLabel() {
      const p = this.activeOrSelectedPeer();
      return p ? p.name : this.t("select_receiver");
    },

    selectedSinkShortLabel() {
      const target = this.config.output_sink || "";
      if (!target) {
        const def = this.sinks.find((s) => s.is_default);
        return def ? def.description : this.t("default_system_sink");
      }
      const match = this.sinks.find((s) => s.name === target);
      return match ? match.description : target;
    },

    sinkMetaTag(sink) {
      const parts = [];
      if (sink.is_bluetooth) {
        parts.push(sink.bt_codec ? "BT · " + sink.bt_codec.toUpperCase() : "BT");
      } else if (sink.is_virtual) {
        parts.push(this.t("sink_tag_virtual"));
      }
      if (sink.is_default) {
        parts.push(this.t("sink_tag_default"));
      }
      return parts.join(" · ");
    },

    audioSignalActive() {
      if (!this.isActive()) return false;
      const peak = Math.max(
        Number(this.telemetry.mixer_peak_l_db || -120),
        Number(this.telemetry.mixer_peak_r_db || -120)
      );
      return peak > -55;
    },

    audioRingScale() {
      if (!this.isActive()) return 1.0;
      const peak = Math.max(
        Number(this.telemetry.mixer_peak_l_db || -120),
        Number(this.telemetry.mixer_peak_r_db || -120)
      );
      if (!Number.isFinite(peak) || peak <= -55) return 1.0;
      const norm = Math.min(1, Math.max(0, (peak + 55) / 55));
      return (1.0 + norm * 0.14).toFixed(3);
    },

    toggleDropdown(name) {
      this.openDropdown = this.openDropdown === name ? null : name;
      if (this.openDropdown === "sink") {
        this.loadSinks();
      }
    },

    closeDropdowns() {
      this.openDropdown = null;
    },

    async onPowerButtonClick() {
      if (this.busy) return;
      this.closeDropdowns();
      if (this.role === "receiver") {
        await this.toggleReceiver();
        return;
      }
      if (this.connectedPeerId) {
        await this.disconnect();
        return;
      }
      const target = this.activeOrSelectedPeer();
      if (target) {
        await this.connectPeer(target.peer_id);
      } else if (this.discovered.length > 0) {
        const srv = this.discovered[0];
        this.openPairDialog(srv.addr + ":" + srv.control_port);
      } else {
        this.openPairDialog("");
      }
    },

    async selectPeer(peerId) {
      this.selectedPeerId = peerId;
      this.closeDropdowns();
      if (this.connectedPeerId && this.connectedPeerId !== peerId) {
        await this.connectPeer(peerId);
      }
    },

    async selectOutputSink(sinkName) {
      this.config.output_sink = sinkName || null;
      this.closeDropdowns();
      await this.onOutputSinkChange();
    },

    async selectLanBuffer(ms) {
      this.config.lan_buffer_ms = Number(ms);
      this.closeDropdowns();
      await this.saveConfig();
    },

    async selectWanBuffer(ms) {
      this.config.wan_buffer_ms = Number(ms);
      this.closeDropdowns();
      await this.saveConfig();
    },

    async selectBitrate(kbps) {
      this.config.wan_bitrate_kbps = Number(kbps);
      this.closeDropdowns();
      await this.saveConfig();
    },

    async toggleAutoDefaultSink() {
      this.config.auto_set_default_sink = !this.config.auto_set_default_sink;
      await this.saveConfig();
    },

    async toggleLockUnity() {
      this.config.lock_output_unity = !this.config.lock_output_unity;
      await this.saveConfig();
    },

    async toggleAutoDucking() {
      this.config.auto_ducking_enabled = !this.config.auto_ducking_enabled;
      await this.saveConfig();
    },

    async togglePanicMuteHotkey() {
      this.config.panic_mute_hotkey_enabled = !this.config.panic_mute_hotkey_enabled;
      await this.saveConfig();
    },

    openSettingsDialog() {
      this.closeDropdowns();
      const dlg = document.getElementById("settings-dialog");
      if (dlg) dlg.showModal();
    },

    closeSettingsDialog() {
      this.closeDropdowns();
      const dlg = document.getElementById("settings-dialog");
      if (dlg && dlg.open) closeTopLayer(dlg);
    },

    openAboutDialog() {
      this.closeDropdowns();
      const dlg = document.getElementById("about-dialog");
      if (dlg && !dlg.open) dlg.showModal();
    },

    closeAboutDialog() {
      const dlg = document.getElementById("about-dialog");
      if (dlg && dlg.open) closeTopLayer(dlg);
    },

    async openDeveloperPage() {
      this.showNotice(this.t("dev_opening"));
      if (hasTauri) {
        try {
          await window.__TAURI__.core.invoke("open_developer_url");
        } catch (err) {
          this.showNotice(String(err));
        }
      }
    },

    async init() {
      this.applyTheme();
      if (!window.__spUiMotionWired) {
        window.__spUiMotionWired = true;
        document.addEventListener("pointerdown", spawnTouchWave, { passive: true });
        document.querySelectorAll("dialog").forEach((dlg) => {
          dlg.addEventListener("cancel", (ev) => {
            ev.preventDefault();
            closeTopLayer(dlg);
          });
          dlg.addEventListener("click", (ev) => {
            if (ev.target === dlg) closeTopLayer(dlg);
          });
        });
      }
      if (hasTauri) {
        await window.__TAURI__.event.listen("telemetry-tick", (ev) => {
          if (ev && ev.payload) {
            this.telemetry = ev.payload;
            this.receiverRunning = Boolean(ev.payload.receiver_running);
            if (
              typeof ev.payload.output_volume_pct === "number" &&
              Date.now() - this.lastVolTouchMs > 450
            ) {
              this.outputVolumePct = Math.max(
                0,
                Math.min(100, Math.round(ev.payload.output_volume_pct))
              );
            }
            if (
              typeof ev.payload.output_muted === "boolean" &&
              Date.now() - this.lastMuteTouchMs > 350
            ) {
              this.outputMuted = ev.payload.output_muted;
            }
          }
        });
        await window.__TAURI__.event.listen("output-mute-toggled", () => {
          this.refreshState();
        });
        await window.__TAURI__.event.listen("daemon-status", (ev) => {
          this.daemonStatus = ev.payload || "reconnecting";
          if (this.daemonStatus === "connected") {
            this.refreshState();
          }
        });
      }
      await this.refreshState();
      await this.loadSinks();
    },

    async invokeIpc(req) {
      if (!hasTauri) {
        return { type: "ok", message: "preview" };
      }
      return await window.__TAURI__.core.invoke("ipc_call", { req });
    },

    applyState(st) {
      if (!st) return;
      if (!this.tabInitialized) {
        this.role = st.receiver_running
          ? "receiver"
          : st.connected_peer_id
            ? "sender"
            : (st.role || "sender");
        this.tabInitialized = true;
      }
      this.config = st.config || this.config;
      if (this.config.output_sink === "") {
        this.config.output_sink = null;
      }
      this.theme = this.config.ui_theme || "dark";
      this.lang = this.config.ui_lang || "en";
      this.selectedMode = this.config.default_mode || "lan_pcm";
      this.peers = st.peers || [];
      this.discovered = st.discovered || [];
      this.pairing = st.pairing || { active: false, pin: null, expires_in_secs: 0, qr_svg: null, pair_uri: null };
      this.connectedPeerId = st.connected_peer_id || null;
      if (this.connectedPeerId) {
        this.selectedPeerId = this.connectedPeerId;
      } else if (!this.selectedPeerId && this.peers.length > 0) {
        this.selectedPeerId = this.peers[0].peer_id;
      }
      this.receiverRunning = Boolean(st.receiver_running);
      if (st.telemetry) {
        this.telemetry = st.telemetry;
        if (
          typeof st.telemetry.output_volume_pct === "number" &&
          Date.now() - this.lastVolTouchMs > 450
        ) {
          this.outputVolumePct = Math.max(
            0,
            Math.min(100, Math.round(st.telemetry.output_volume_pct))
          );
        }
        if (
          typeof st.telemetry.output_muted === "boolean" &&
          Date.now() - this.lastMuteTouchMs > 350
        ) {
          this.outputMuted = st.telemetry.output_muted;
        }
      }
      this.applyTheme();
    },

    applyTheme() {
      document.documentElement.setAttribute("data-theme", this.theme);
      document.documentElement.lang = this.lang;
    },

    async refreshState() {
      try {
        const resp = await this.invokeIpc({ cmd: "get_state" });
        if (resp && resp.type === "state") {
          this.applyState(resp);
          this.daemonStatus = "connected";
        }
      } catch (_) {
        this.daemonStatus = "reconnecting";
      }
    },

    async loadSinks() {
      try {
        const resp = await this.invokeIpc({ cmd: "list_sinks" });
        if (resp && resp.type === "sinks") {
          this.sinks = resp.sinks || [];
        }
      } catch (_) {}
    },

    async setRole(nextRole) {
      if (this.role === nextRole) return;
      this.closeDropdowns();
      this.role = nextRole;
      if (nextRole === "receiver") {
        await this.loadSinks();
      }
      // Only persist preferred idle role when neither Sender nor Receiver is running
      if (!this.connectedPeerId && !this.receiverRunning) {
        const resp = await this.invokeIpc({ cmd: "set_mode", role: nextRole });
        if (resp && resp.type === "state") {
          this.applyState(resp);
        }
      }
    },

    async toggleTheme() {
      this.theme = this.theme === "dark" ? "light" : "dark";
      this.config.ui_theme = this.theme;
      this.applyTheme();
      await this.saveConfig();
    },

    async toggleLang() {
      this.lang = this.lang === "en" ? "id" : "en";
      this.config.ui_lang = this.lang;
      this.applyTheme();
      await this.saveConfig();
    },

    async saveConfig() {
      const resp = await this.invokeIpc({ cmd: "update_config", config: this.config });
      if (resp && resp.type === "state") {
        this.applyState(resp);
      }
    },

    async onOutputSinkChange() {
      await this.saveConfig();
      if (this.receiverRunning) {
        const resp = await this.invokeIpc({
          cmd: "start_receiver",
          target_sink: this.config.output_sink || null
        });
        if (resp && resp.type === "state") {
          this.applyState(resp);
        }
      }
    },

    async selectTransportMode(mode) {
      if (this.selectedMode === mode) return;
      this.selectedMode = mode;
      this.config.default_mode = mode;
      await this.saveConfig();
      if (this.connectedPeerId) {
        await this.connectPeer(this.connectedPeerId);
      }
    },

    async connectPeer(peerId) {
      this.busy = true;
      try {
        const bufMs =
          this.selectedMode === "lan_pcm"
            ? Number(this.config.lan_buffer_ms)
            : Number(this.config.wan_buffer_ms);
        const resp = await this.invokeIpc({
          cmd: "connect",
          peer_id: peerId,
          mode: this.selectedMode,
          jitter_ms: bufMs
        });
        if (resp && resp.type === "state") {
          this.applyState(resp);
        } else if (resp && resp.type === "error") {
          this.showNotice(resp.message);
        }
      } catch (err) {
        this.showNotice(String(err));
      } finally {
        this.busy = false;
      }
    },

    async playTestTone() {
      try {
        const resp = await this.invokeIpc({ cmd: "play_test_tone" });
        if (resp && resp.type === "ok") {
          this.testPlaying = true;
          if (this.testTimer) clearTimeout(this.testTimer);
          this.testTimer = setTimeout(() => {
            this.testPlaying = false;
          }, 2000);
        } else if (resp && resp.type === "error") {
          this.showNotice(resp.message);
        }
      } catch (err) {
        this.showNotice(String(err));
      }
    },

    async disconnect() {
      try {
        await this.invokeIpc({ cmd: "disconnect" });
      } catch (err) {
        this.showNotice(String(err));
      } finally {
        await this.refreshState();
      }
    },

    async toggleReceiver() {
      this.busy = true;
      try {
        if (this.receiverRunning) {
          await this.invokeIpc({ cmd: "stop_receiver" });
          await this.refreshState();
        } else {
          const resp = await this.invokeIpc({
            cmd: "start_receiver",
            target_sink: this.config.output_sink || null
          });
          if (resp && resp.type === "state") {
            this.applyState(resp);
          } else if (resp && resp.type === "error") {
            this.showNotice(resp.message);
          }
        }
      } catch (err) {
        this.showNotice(String(err));
      } finally {
        this.busy = false;
      }
    },

    setOutputVolume(volumePct) {
      const pct = Math.max(0, Math.min(100, Math.round(Number(volumePct))));
      this.outputVolumePct = pct;
      this.telemetry.output_volume_pct = pct;
      if (pct > 0 && this.outputMuted) {
        this.outputMuted = false;
        this.telemetry.output_muted = false;
        this.lastMuteTouchMs = Date.now();
      }
      this.lastVolTouchMs = Date.now();
      if (this.volSendTimer) clearTimeout(this.volSendTimer);
      this.volSendTimer = setTimeout(() => {
        this.volSendTimer = null;
        this.invokeIpc({
          cmd: "set_output_volume",
          volume_pct: pct
        }).catch(() => {});
      }, 35);
    },

    stepOutputVolume(delta) {
      const current = Number(this.outputVolumePct ?? this.telemetry.output_volume_pct ?? 100);
      const pct = Math.max(0, Math.min(100, Math.round(current + Number(delta))));
      this.outputVolumePct = pct;
      this.telemetry.output_volume_pct = pct;
      if (pct > 0 && this.outputMuted) {
        this.outputMuted = false;
        this.telemetry.output_muted = false;
        this.lastMuteTouchMs = Date.now();
      }
      this.lastVolTouchMs = Date.now();
      if (this.volSendTimer) {
        clearTimeout(this.volSendTimer);
        this.volSendTimer = null;
      }
      this.invokeIpc({
        cmd: "set_output_volume",
        volume_pct: pct
      }).catch(() => {});
    },

    async toggleOutputMute() {
      const next = !this.outputMuted;
      this.outputMuted = next;
      this.telemetry.output_muted = next;
      this.lastMuteTouchMs = Date.now();
      try {
        const resp = await this.invokeIpc({
          cmd: "set_output_mute",
          muted: next
        });
        if (resp && resp.type === "error") {
          this.outputMuted = !next;
          this.telemetry.output_muted = !next;
          this.showNotice(resp.message);
        }
      } catch (err) {
        this.outputMuted = !next;
        this.telemetry.output_muted = !next;
        this.showNotice(String(err));
      }
    },

    async setSenderTrim(senderId, trimPct) {
      await this.invokeIpc({
        cmd: "set_sender_trim",
        sender_id: Number(senderId),
        trim_pct: Number(trimPct)
      });
    },

    async toggleSenderMute(sender) {
      await this.invokeIpc({
        cmd: "set_sender_mute",
        sender_id: Number(sender.sender_id),
        muted: !sender.muted
      });
    },

    openPairDialog(prefillAddr) {
      this.closeDropdowns();
      this.closeSettingsDialog();
      this.pairAddr = prefillAddr || "";
      this.pairPin = "";
      this.pairError = "";
      const dlg = document.getElementById("pair-dialog");
      if (dlg) dlg.showModal();
    },

    closePairDialog() {
      const dlg = document.getElementById("pair-dialog");
      if (dlg && dlg.open) closeTopLayer(dlg);
    },

    async submitPair() {
      if (!this.pairAddr.trim() || this.pairPin.trim().length !== 6) {
        this.pairError = this.t("dialog_pair_hint");
        return;
      }
      this.busy = true;
      this.pairError = "";
      try {
        const resp = await this.invokeIpc({
          cmd: "pair_with_server",
          addr: this.pairAddr.trim(),
          pin: this.pairPin.trim()
        });
        if (resp && resp.type === "paired") {
          this.selectedPeerId = resp.peer.peer_id;
          this.closePairDialog();
          await this.refreshState();
          this.showNotice(resp.peer.name);
        } else if (resp && resp.type === "error") {
          this.pairError = resp.message;
        }
      } catch (err) {
        this.pairError = String(err);
      } finally {
        this.busy = false;
      }
    },

    async startPinModal() {
      this.closeDropdowns();
      const resp = await this.invokeIpc({ cmd: "start_pairing" });
      if (resp && resp.type === "pairing_started") {
        this.pairing = {
          active: true,
          pin: resp.pin,
          expires_in_secs: resp.expires_in_secs,
          qr_svg: resp.qr_svg || null,
          pair_uri: resp.pair_uri || null
        };
        const dlg = document.getElementById("pin-dialog");
        if (dlg) dlg.showModal();
        this.startPinCountdown();
      }
    },

    startPinCountdown() {
      if (this.pinTimer) clearInterval(this.pinTimer);
      this.pinTimer = setInterval(() => {
        if (!this.pairing.active) {
          clearInterval(this.pinTimer);
          return;
        }
        if (this.pairing.expires_in_secs > 1) {
          this.pairing.expires_in_secs -= 1;
        } else {
          this.stopPinModal();
        }
      }, 1000);
    },

    async stopPinModal() {
      if (this.pinTimer) {
        clearInterval(this.pinTimer);
        this.pinTimer = null;
      }
      await this.invokeIpc({ cmd: "stop_pairing" });
      this.pairing = { active: false, pin: null, expires_in_secs: 0, qr_svg: null, pair_uri: null };
      const dlg = document.getElementById("pin-dialog");
      if (dlg && dlg.open) closeTopLayer(dlg);
      await this.refreshState();
    },

    async revokePeer(peer) {
      const resp = await this.invokeIpc({ cmd: "revoke_peer", peer_id: peer.peer_id });
      if (resp && resp.type === "ok") {
        if (this.selectedPeerId === peer.peer_id) {
          this.selectedPeerId = null;
        }
        this.undoPeer = peer;
        if (this.undoTimer) clearTimeout(this.undoTimer);
        this.undoTimer = setTimeout(() => {
          this.undoPeer = null;
        }, 5000);
        await this.refreshState();
      }
    },

    async restoreRevokedPeer() {
      if (!this.undoPeer) return;
      const pid = this.undoPeer.peer_id;
      this.undoPeer = null;
      if (this.undoTimer) clearTimeout(this.undoTimer);
      await this.invokeIpc({ cmd: "undo_revoke_peer", peer_id: pid });
      await this.refreshState();
    },

    visibleAlerts() {
      return (this.telemetry.alerts || []).filter(
        (a) => a.kind !== "double_dsp_detected"
      );
    },

    async runGainGuardFix(alert) {
      if (this.busy) return;
      this.busy = true;
      try {
        if (alert.kind === "double_dsp_detected") {
          const resp = await this.invokeIpc({ cmd: "run_gain_guard_fix", action: "bypass_easyeffects" });
          if (resp && resp.message) this.showNotice(resp.message);
        } else if (alert.kind === "output_volume_low") {
          const resp = await this.invokeIpc({ cmd: "run_gain_guard_fix", action: "lock_unity" });
          if (resp && resp.message) this.showNotice(resp.message);
        } else if (alert.kind === "client_volume_low_or_muted") {
          const resp = await this.invokeIpc({ cmd: "run_gain_guard_fix", action: "unmute_sender" });
          if (resp && resp.message) this.showNotice(resp.message);
        } else if (alert.kind === "bluetooth_suboptimal_codec") {
          const resp = await this.invokeIpc({ cmd: "switch_bt_sbc_xq", device_name: alert.device_name });
          if (resp && resp.message) this.showNotice(resp.message);
        }
        await this.refreshState();
      } catch (err) {
        this.showNotice(String(err));
      } finally {
        this.busy = false;
      }
    },

    async switchSbcXq() {
      const sink = this.sinks.find(
        (s) => s.name === this.config.output_sink || (s.is_default && s.is_bluetooth)
      );
      const dev = (sink && sink.bt_device_name) || "";
      if (!dev) return;
      const resp = await this.invokeIpc({ cmd: "switch_bt_sbc_xq", device_name: dev });
      if (resp && resp.message) this.showNotice(resp.message);
      await this.refreshState();
    },

    showNotice(msg) {
      this.notice = msg;
      setTimeout(() => {
        if (this.notice === msg) this.notice = "";
      }, 3600);
    },

    meterPct(db) {
      if (!this.isActive()) return 0;
      const v = Number(db);
      if (!Number.isFinite(v) || v <= -60) return 0;
      if (v >= 0) return 100;
      return Math.round(((v + 60) / 60) * 100);
    },

    meterColor(db) {
      const v = Number(db);
      if (v >= -1.5) return "var(--meter-peak)";
      if (v >= -9.0) return "var(--meter-warm)";
      return "var(--meter-good)";
    },

    fmtDb(db) {
      const v = Number(db);
      if (!Number.isFinite(v) || v <= -99) return "-inf";
      return v.toFixed(1) + " dB";
    },

    alertTitle(alert) {
      if (alert.kind === "double_dsp_detected") return this.t("guard_double_dsp_title");
      if (alert.kind === "output_volume_low") return this.t("guard_low_output_title");
      if (alert.kind === "client_volume_low_or_muted") return this.t("guard_sender_muted_title");
      if (alert.kind === "bluetooth_suboptimal_codec") return this.t("guard_bt_codec_title");
      return alert.kind;
    },

    alertActionLabel(alert) {
      if (alert.kind === "double_dsp_detected") return this.t("guard_double_dsp_fix");
      if (alert.kind === "output_volume_low") return this.t("guard_low_output_fix");
      if (alert.kind === "client_volume_low_or_muted") return this.t("guard_sender_muted_fix");
      if (alert.kind === "bluetooth_suboptimal_codec") return this.t("upgrade_sbc_xq");
      return "Fix";
    }
  };
}
