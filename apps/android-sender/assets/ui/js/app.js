function bridge() {
  return window.SoundPipeBridge || null;
}

function dbToPercent(db) {
  if (!Number.isFinite(db) || db <= -60) return 0;
  if (db >= 0) return 100;
  return Math.round(((db + 60) / 60) * 100);
}

function meterColor(db) {
  if (db >= -1.5) return "var(--meter-peak)";
  if (db >= -9.0) return "var(--meter-warm)";
  return "var(--meter-good)";
}

function fireHaptic(style) {
  const b = bridge();
  if (b && b.haptic) {
    try { b.haptic(style || "tap"); } catch (_) {}
  }
}

function spawnTouchWave(e) {
  const btn = e.target && e.target.closest ? e.target.closest(".sp-btn, .sp-power-btn, .sp-seg-btn") : null;
  if (!btn || btn.disabled) return;
  const isPower = btn.classList.contains("sp-power-btn");
  fireHaptic(isPower ? "heavy" : "tap");
  if (window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches) return;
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
  if (isPower && btn.parentElement) {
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
        new Promise((r) => setTimeout(r, 280))
      ]);
    }
    if (!dlg.hasAttribute("data-closing")) return;
    dlg.removeAttribute("data-closing");
  }
  if (dlg.open) dlg.close();
}


window.soundpipeApp = function soundpipeApp() {
  return {
    role: "sender",
    receiverRunning: false,
    rxPollHandle: null,
    rxVolumePct: 100,
    rxMuted: false,
    rxDuckingEnabled: true,
    rxLastVolTouchMs: 0,
    rxPairPin: "",
    rxPairUri: "",
    rxPairQrSvg: "",
    otaBusy: false,
    otaInstalling: false,
    otaStatus: "",
    otaLatest: "",
    otaApkUrl: "",
    otaSha256: "",
    rxTelemetry: { running: false, control_port: 47100, media_port: 47101, output_rms_l: -120, output_rms_r: -120, output_peak_l: -120, output_peak_r: -120, limiter_gr_db: 0, total_clipped: 0, sender_count: 0, senders: [] },
    theme: "dark",
    lang: "en",
    sourceMode: "media",
    transportMode: "lan_pcm",
    lanBufferMs: 35,
    wanBufferMs: 40,
    wanBitrateKbps: 160,
    volumePct: 100,
    outputMuted: false,
    lastVolTouchMs: 0,
    lastMuteTouchMs: 0,
    autoMutePhone: true,
    selectedPeerId: "",
    streaming: false,
    connected: false,
    batteryUnrestricted: false,
    peers: [],
    discovered: [],
    telemetry: {
      connected: false,
      rms_l_db: -120.0,
      rms_r_db: -120.0,
      peak_l_db: -120.0,
      peak_r_db: -120.0,
      clipped_samples: 0,
      frames_sent: 0,
      latency_ms: 0,
      last_error: null
    },
    pairAddr: "",
    pairPin: "",
    pairError: "",
    pairBusy: false,
    testing: false,
    testTimer: null,
    toastText: "",
    toastKind: "good",
    toastTimer: null,
    undoPeer: null,
    undoTimer: null,

    init() {
      if (!window.__spMobileMotionWired) {
        window.__spMobileMotionWired = true;
        document.addEventListener("pointerdown", spawnTouchWave, { passive: true });
        document.querySelectorAll("dialog").forEach((dlg) => {
          dlg.addEventListener("cancel", (ev) => {
            ev.preventDefault();
            closeTopLayer(dlg);
          });
          dlg.addEventListener("click", (ev) => {
            if (ev.target === dlg) {
              fireHaptic("tap");
              closeTopLayer(dlg);
            }
          });
        });
      }
      window.__soundpipeOnState = (raw) => {
        try {
          const data = typeof raw === "string" ? JSON.parse(raw) : raw;
          this.applyState(data);
        } catch (_) {}
      };
      window.__soundpipeOnTelemetry = (raw) => {
        try {
          const t = typeof raw === "string" ? JSON.parse(raw) : raw;
          this.telemetry = Object.assign({}, this.telemetry, t);
          this.connected = !!t.connected;
          if (typeof t.server_volume_pct === "number" && Date.now() - this.lastVolTouchMs > 500) {
            this.volumePct = t.server_volume_pct;
          }
          if (typeof t.server_muted === "boolean" && Date.now() - this.lastMuteTouchMs > 450) {
            this.outputMuted = t.server_muted;
          }
        } catch (_) {}
      };
      window.__soundpipeOnUpdateCheck = (raw) => {
        this.otaBusy = false;
        try {
          const res = typeof raw === "string" ? JSON.parse(raw) : raw;
          if (!res.ok) {
            this.otaStatus = res.error || "Check failed";
            this.otaApkUrl = "";
          } else if (res.has_update && res.apk_url) {
            this.otaLatest = res.latest || "";
            this.otaApkUrl = res.apk_url;
            this.otaSha256 = res.sha256 || "";
            this.otaStatus = "v" + this.otaLatest;
          } else {
            this.otaApkUrl = "";
            this.otaStatus = this.t("ota_up_to_date") + " (v" + (res.current || "") + ")";
          }
        } catch (_) { this.otaStatus = "Check failed"; }
      };
      window.__soundpipeOnUpdateInstall = (raw) => {
        this.otaInstalling = false;
        try {
          const res = typeof raw === "string" ? JSON.parse(raw) : raw;
          if (!res.ok) { this.showToast("bad", res.error || "Update failed"); }
        } catch (_) {}
      };
      window.__soundpipeOnPairResult = (raw) => {
        this.pairBusy = false;
        try {
          const res = typeof raw === "string" ? JSON.parse(raw) : raw;
          if (res.ok) {
            this.pairError = "";
            this.pairPin = "";
            this.closeDialog("pair-dialog");
            this.closeDialog("receiver-dialog");
            this.showToast("good", (res.peer && res.peer.name) ? res.peer.name : this.t("confirm_pair"));
          } else {
            this.pairError = res.error || "Pairing failed";
          }
        } catch (_) {
          this.pairError = "Pairing error";
        }
      };
      window.__soundpipeOnTestDone = (raw, wasLive) => {
        try {
          const res = typeof raw === "string" ? JSON.parse(raw) : raw;
          if (!res.ok && res.error) {
            this.testing = false;
            this.showToast("bad", res.error);
            return;
          }
        } catch (_) {}
        if (wasLive) {
          if (this.testTimer) clearTimeout(this.testTimer);
          this.testTimer = setTimeout(() => {
            this.testing = false;
          }, 2000);
        } else {
          this.testing = false;
        }
      };
      window.__soundpipeHandleBack = () => {
        const openDlg = document.querySelector("dialog[open]");
        if (openDlg) {
          closeTopLayer(openDlg);
          return "closed";
        }
        return "none";
      };
      window.__soundpipeOnToast = (kind, msg) => {
        this.showToast(kind || "good", msg || "");
      };
      window.__soundpipeOnQrScanned = (addr, pin) => {
        this.pairAddr = String(addr || "").trim();
        this.pairPin = String(pin || "").trim();
        this.pairError = "";
        this.openDialog("pair-dialog");
        if (this.pairAddr && this.pairPin.length === 6) {
          this.submitPair();
        }
      };

      const b = bridge();
      if (b && b.getStateJson) {
        try {
          this.applyState(JSON.parse(b.getStateJson()));
        } catch (_) {}
      }
      this.applyTheme();
    },

    applyState(st) {
      if (!st) return;
      if (st.theme === "dark" || st.theme === "light") this.theme = st.theme;
      if (st.lang === "en" || st.lang === "id") this.lang = st.lang;
      if (st.source_mode === "media" || st.source_mode === "mic") this.sourceMode = st.source_mode;
      if (st.transport_mode === "lan_pcm" || st.transport_mode === "wan_opus") this.transportMode = st.transport_mode;
      if (typeof st.lan_buffer_ms === "number") this.lanBufferMs = st.lan_buffer_ms;
      if (typeof st.wan_buffer_ms === "number") this.wanBufferMs = st.wan_buffer_ms;
      if (typeof st.wan_bitrate_kbps === "number") this.wanBitrateKbps = st.wan_bitrate_kbps;
      if (typeof st.volume_pct === "number") this.volumePct = st.volume_pct;
      if (typeof st.muted === "boolean" && Date.now() - this.lastMuteTouchMs > 450) this.outputMuted = st.muted;
      if (typeof st.auto_mute_phone === "boolean") this.autoMutePhone = st.auto_mute_phone;
      if (Array.isArray(st.peers)) this.peers = st.peers;
      if (Array.isArray(st.discovered)) this.discovered = st.discovered;
      this.streaming = !!st.streaming;
      if (typeof st.receiver_running === "boolean") {
        this.receiverRunning = st.receiver_running;
        if (this.receiverRunning) { this.startRxPoll(); }
      }
      if (st.receiver_telemetry && typeof st.receiver_telemetry === "string") {
        try { this.applyRxTelemetry(JSON.parse(st.receiver_telemetry)); } catch (_) {}
      }
      this.connected = !!st.connected;
      this.batteryUnrestricted = !!st.battery_unrestricted;
      if (st.selected_peer_id) {
        this.selectedPeerId = st.selected_peer_id;
      } else if (!this.peers.some((p) => p.peer_id === this.selectedPeerId)) {
        this.selectedPeerId = this.peers.length > 0 ? this.peers[0].peer_id : "";
      }
      if (!this.streaming) {
        this.telemetry.rms_l_db = -120.0;
        this.telemetry.rms_r_db = -120.0;
        this.telemetry.peak_l_db = -120.0;
        this.telemetry.peak_r_db = -120.0;
      }
      this.applyTheme();
    },

    t(key) {
      const dict = (window.SOUNDPIPE_I18N && window.SOUNDPIPE_I18N[this.lang]) || window.SOUNDPIPE_I18N.en;
      return dict[key] || window.SOUNDPIPE_I18N.en[key] || key;
    },

    applyTheme() {
      document.documentElement.setAttribute("data-theme", this.theme);
      document.documentElement.setAttribute("lang", this.lang);
    },

    selectedPeer() {
      return this.peers.find((p) => p.peer_id === this.selectedPeerId) || this.peers[0] || null;
    },

    unpairedDiscovered() {
      const pairedAddrs = new Set(this.peers.map((p) => `${p.last_addr}:${p.control_port}`));
      const pairedNames = new Set(this.peers.map((p) => (p.name || "").toLowerCase()));
      return this.discovered.filter((d) => {
        const key = `${d.addr}:${d.control_port}`;
        return !pairedAddrs.has(key) && !pairedNames.has((d.name || "").toLowerCase());
      });
    },

    heroSubtitle() {
      const peer = this.selectedPeer();
      if (this.streaming && peer) {
        if (!this.connected) return `${this.t("status_connecting")} ${peer.name}`;
        return this.sourceMode === "mic"
          ? `${this.t("status_streaming_mic")} ${peer.name}`
          : `${this.t("status_streaming_media")} ${peer.name}`;
      }
      if (peer) return `${this.t("status_ready_for")} ${peer.name}`;
      return this.t("status_need_pair");
    },

    isSignalActive() {
      return (this.streaming || this.testing) && (this.telemetry.peak_l_db > -55 || this.telemetry.peak_r_db > -55);
    },

    meterWidth(db) {
      return `${dbToPercent(db)}%`;
    },

    meterFill(db) {
      return meterColor(db);
    },

    fmtDb(db) {
      if (!Number.isFinite(db) || db <= -100) return "-inf";
      return `${db.toFixed(1)}`;
    },


    switchRole(nextRole) {
      if (nextRole !== "sender" && nextRole !== "receiver") return;
      this.role = nextRole;
      if (nextRole === "receiver" && this.receiverRunning) {
        this.startRxPoll();
      }
    },

    toggleReceiverPower() {
      const b = bridge();
      if (!b) return;
      if (this.receiverRunning) {
        if (b.stopReceiver) b.stopReceiver();
        this.receiverRunning = false;
        this.stopRxPoll();
        this.rxPairPin = "";
        this.rxPairQrSvg = "";
      } else {
        if (b.startReceiver) b.startReceiver();
        this.receiverRunning = true;
        this.startRxPoll();
      }
    },

    startRxPoll() {
      if (this.rxPollHandle) return;
      this.rxPollHandle = setInterval(() => {
        if (!this.receiverRunning) {
          this.stopRxPoll();
          return;
        }
        const b = bridge();
        if (b && b.getReceiverTelemetryJson) {
          try {
            const raw = b.getReceiverTelemetryJson();
            if (raw && raw.length > 2) {
              this.applyRxTelemetry(JSON.parse(raw));
            }
          } catch (_) {}
        }
      }, 150);
    },

    stopRxPoll() {
      if (this.rxPollHandle) {
        clearInterval(this.rxPollHandle);
        this.rxPollHandle = null;
      }
    },

    applyRxTelemetry(t) {
      if (!t || typeof t !== "object") return;
      this.rxTelemetry = Object.assign({}, this.rxTelemetry, t);
      if (typeof t.volume_pct === "number" && Date.now() - this.rxLastVolTouchMs > 500) {
        this.rxVolumePct = t.volume_pct;
      }
      if (typeof t.muted === "boolean") {
        this.rxMuted = t.muted;
      }
      if (typeof t.ducking_enabled === "boolean") {
        this.rxDuckingEnabled = t.ducking_enabled;
      }
    },

    rxBarPct(db) {
      return dbToPercent(db);
    },

    rxBarColor(db) {
      return meterColor(db);
    },

    openReceiverPairing() {
      if (!this.receiverRunning) {
        this.showToast("bad", this.t("rx_start_first"));
        return;
      }
      const b = bridge();
      if (!b || !b.startReceiverPairing) return;
      try {
        const res = JSON.parse(b.startReceiverPairing());
        if (res && res.ok) {
          this.rxPairPin = res.pin || "";
          this.rxPairUri = res.pair_uri || "";
          this.rxPairQrSvg = res.qr_svg || "";
          this.openDialog("rx-pair-dialog");
        } else {
          this.showToast("bad", (res && res.error) || this.t("rx_start_first"));
        }
      } catch (_) {
        this.showToast("bad", this.t("rx_start_first"));
      }
    },

    closeReceiverPairing() {
      const b = bridge();
      if (b && b.stopReceiverPairing) b.stopReceiverPairing();
      this.closeDialog("rx-pair-dialog");
    },

    onRxVolumeInput(val) {
      const pct = Math.max(0, Math.min(100, parseInt(val, 10) || 0));
      this.rxVolumePct = pct;
      this.rxLastVolTouchMs = Date.now();
      const b = bridge();
      if (b && b.setReceiverVolumePct) b.setReceiverVolumePct(pct);
    },

    toggleRxMute() {
      const next = !this.rxMuted;
      this.rxMuted = next;
      const b = bridge();
      if (b && b.setReceiverMuted) b.setReceiverMuted(next);
    },

    toggleRxDucking() {
      const next = !this.rxDuckingEnabled;
      this.rxDuckingEnabled = next;
      const b = bridge();
      if (b && b.setReceiverDuckingEnabled) b.setReceiverDuckingEnabled(next);
    },

    setRxSenderTrim(senderId, val) {
      const pct = Math.max(0, Math.min(150, parseInt(val, 10) || 0));
      const b = bridge();
      if (b && b.setReceiverSenderTrim) b.setReceiverSenderTrim(senderId, pct);
    },

    toggleRxSenderMute(s) {
      const next = !s.muted;
      s.muted = next;
      const b = bridge();
      if (b && b.setReceiverSenderMuted) b.setReceiverSenderMuted(s.sender_id, next);
    },

    togglePower() {
      const b = bridge();
      if (this.streaming) {
        if (b && b.stopStreaming) b.stopStreaming();
        return;
      }
      const peer = this.selectedPeer();
      if (!peer) {
        this.openReceiverSheet();
        return;
      }
      if (b && b.startStreaming) {
        b.startStreaming(peer.peer_id, this.sourceMode, this.transportMode);
      }
    },

    setSourceMode(mode) {
      if (this.sourceMode === mode) return;
      this.sourceMode = mode;
      const b = bridge();
      if (b && b.setSourceMode) b.setSourceMode(mode);
    },

    setVolume(pct) {
      const clamped = Math.max(0, Math.min(100, Number(pct)));
      if (Math.floor(clamped / 5) !== Math.floor(this.volumePct / 5)) {
        fireHaptic("tick");
      }
      this.lastVolTouchMs = Date.now();
      this.volumePct = clamped;
      if (clamped > 0 && this.outputMuted) {
        this.outputMuted = false;
        this.lastMuteTouchMs = Date.now();
      }
      const b = bridge();
      if (b && b.setVolumePct) b.setVolumePct(clamped);
    },

    toggleMute() {
      const next = !this.outputMuted;
      this.outputMuted = next;
      this.lastMuteTouchMs = Date.now();
      fireHaptic("heavy");
      const b = bridge();
      if (b && b.setMuted) b.setMuted(next);
    },

    startQrScan() {
      const b = bridge();
      if (b && b.startQrScan) {
        b.startQrScan();
      }
    },

    toggleAutoMutePhone() {
      this.autoMutePhone = !this.autoMutePhone;
      const b = bridge();
      if (b && b.setAutoMutePhone) b.setAutoMutePhone(this.autoMutePhone);
    },

    setTransportMode(mode) {
      if (this.transportMode === mode) return;
      this.transportMode = mode;
      const b = bridge();
      if (b && b.setTransportMode) b.setTransportMode(mode);
    },

    selectPeer(peerId) {
      this.selectedPeerId = peerId;
      const b = bridge();
      if (b && b.selectPeer) b.selectPeer(peerId);
      this.closeDialog("receiver-dialog");
    },

    toggleLang() {
      this.lang = this.lang === "en" ? "id" : "en";
      this.applyTheme();
      this.syncPrefs();
    },

    toggleTheme() {
      this.theme = this.theme === "dark" ? "light" : "dark";
      this.applyTheme();
      this.syncPrefs();
    },

    syncPrefs() {
      const b = bridge();
      if (b && b.setPreferences) {
        b.setPreferences(
          this.theme,
          this.lang,
          Number(this.lanBufferMs),
          Number(this.wanBufferMs),
          Number(this.wanBitrateKbps)
        );
      }
    },

    runTestSound() {
      if (this.testing) return;
      fireHaptic("heavy");
      const peer = this.selectedPeer();
      if (!peer) {
        this.showToast("bad", this.t("err_no_receiver"));
        return;
      }
      this.testing = true;
      const b = bridge();
      if (b && b.triggerTestTone) {
        b.triggerTestTone();
      } else {
        this.testing = false;
      }
    },

    openReceiverSheet() {
      const b = bridge();
      if (b && b.refreshDiscovery) b.refreshDiscovery();
      this.openDialog("receiver-dialog");
    },

    openPairSheet(prefill) {
      this.pairError = "";
      this.pairPin = "";
      this.pairAddr = prefill || "";
      this.openDialog("pair-dialog");
    },

    submitPair() {
      if (this.pairBusy) return;
      const host = this.pairAddr.trim();
      const pin = this.pairPin.trim();
      if (!host || pin.length !== 6) {
        this.pairError = this.t("dialog_pair_hint");
        return;
      }
      this.pairError = "";
      this.pairBusy = true;
      const b = bridge();
      if (b && b.pairReceiver) {
        b.pairReceiver(host, pin);
      } else {
        this.pairBusy = false;
      }
    },

    revokePeer(peer) {
      this.undoPeer = Object.assign({}, peer);
      if (this.undoTimer) clearTimeout(this.undoTimer);
      this.undoTimer = setTimeout(() => {
        this.undoPeer = null;
      }, 6000);
      const b = bridge();
      if (b && b.revokePeer) b.revokePeer(peer.peer_id);
    },

    restoreUndoPeer() {
      if (!this.undoPeer) return;
      const peerJson = JSON.stringify(this.undoPeer);
      this.undoPeer = null;
      if (this.undoTimer) clearTimeout(this.undoTimer);
      const b = bridge();
      if (b && b.restorePeer) b.restorePeer(peerJson);
    },

    requestBatteryExemption() {
      const b = bridge();
      if (b && b.openBatteryOptimization) b.openBatteryOptimization();
    },


    checkForUpdate() {
      const b = bridge();
      if (!b || !b.checkForUpdate) return;
      this.otaBusy = true;
      this.otaStatus = this.t("ota_checking");
      b.checkForUpdate();
    },

    installUpdate() {
      const b = bridge();
      if (!b || !b.installUpdate || !this.otaApkUrl) return;
      this.otaInstalling = true;
      this.otaStatus = this.t("ota_downloading");
      b.installUpdate(this.otaApkUrl, this.otaSha256 || "");
    },

    openDeveloperPage() {
      const b = bridge();
      this.showToast("good", this.t("dev_opening"));
      if (b && b.openDeveloperPage) b.openDeveloperPage();
    },

    openDialog(id) {
      const el = document.getElementById(id);
      if (el && !el.open) el.showModal();
    },

    closeDialog(id) {
      const el = document.getElementById(id);
      if (el && el.open) closeTopLayer(el);
    },

    showToast(kind, msg) {
      this.toastKind = kind;
      this.toastText = msg;
      if (this.toastTimer) clearTimeout(this.toastTimer);
      this.toastTimer = setTimeout(() => {
        this.toastText = "";
      }, 3200);
    }
  };
};
