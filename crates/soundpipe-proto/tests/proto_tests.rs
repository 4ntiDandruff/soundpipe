use std::net::{IpAddr, Ipv4Addr};
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;
use std::time::{Duration, Instant};

use soundpipe_proto::config::{
    backup_path, load_config, load_peers, save_config_atomic, save_peers_atomic, AppConfig,
    PeerRecord,
};
use soundpipe_proto::control::{read_frame, write_frame, ControlMsg, MAX_CONTROL_FRAME};
use soundpipe_proto::crypto::{derive_session_key, ReplayWindow, SessionCipher};
use soundpipe_proto::ipc::TransportMode;
use soundpipe_proto::packet::{
    decode_header, encode_header, MediaFlags, MediaHeader, HEADER_LEN, LAN_PCM_PAYLOAD_BYTES,
    PROTOCOL_VERSION, TAG_LEN,
};
use soundpipe_proto::pairing::{
    compute_key_confirmation, verify_key_confirmation, PinRateLimiter, Spake2Session,
};
use soundpipe_proto::ProtoError;
use tempfile::tempdir;

#[test]
fn test_lan_pcm_packet_fits_tailscale_mtu() {
    let key = [0x42u8; 32];
    let cipher = SessionCipher::new(key);
    let hdr = MediaHeader {
        version: PROTOCOL_VERSION,
        flags: MediaFlags(0),
        sender_id: 7,
        session_epoch: 1,
        seq: 100,
        timestamp_samples: 48_000,
    };
    let payload = vec![0x11u8; LAN_PCM_PAYLOAD_BYTES];
    let mut sealed = Vec::new();
    cipher.seal_media(&hdr, &payload, &mut sealed).unwrap();

    assert_eq!(sealed.len(), HEADER_LEN + LAN_PCM_PAYLOAD_BYTES + TAG_LEN);
    assert!(sealed.len() <= 1000);
    // 28 B IPv4+UDP header + sealed UDP payload must stay strictly inside 1280 B Tailscale MTU
    assert!(sealed.len() + 28 <= 1280);
}

#[test]
fn test_aead_roundtrip_and_tamper_rejection() {
    let key = derive_session_key(&[0x11; 32], &[0x22; 32], &[0x33; 32]);
    let cipher = SessionCipher::new(key);
    let hdr = MediaHeader {
        version: PROTOCOL_VERSION,
        flags: MediaFlags(MediaFlags::CODEC_OPUS | MediaFlags::FEC_ENABLED),
        sender_id: 42,
        session_epoch: 9,
        seq: 555,
        timestamp_samples: 960_000,
    };
    let raw_hdr = encode_header(&hdr);
    assert_eq!(decode_header(&raw_hdr).unwrap(), hdr);

    let plaintext = b"opus-frame-payload-test";
    let mut pkt = Vec::new();
    cipher.seal_media(&hdr, plaintext, &mut pkt).unwrap();

    let mut decrypted = Vec::new();
    let decoded_hdr = cipher.open_media(&pkt, &mut decrypted).unwrap();
    assert_eq!(decoded_hdr, hdr);
    assert_eq!(decrypted.as_slice(), plaintext);

    // Flip 1 bit in header (AAD)
    let mut bad_hdr = pkt.clone();
    bad_hdr[7] ^= 0x01;
    let err = cipher.open_media(&bad_hdr, &mut decrypted).unwrap_err();
    assert!(matches!(err, ProtoError::AuthFailed));

    // Flip 1 bit in ciphertext
    let mut bad_ct = pkt.clone();
    bad_ct[HEADER_LEN + 2] ^= 0x80;
    let err = cipher.open_media(&bad_ct, &mut decrypted).unwrap_err();
    assert!(matches!(err, ProtoError::AuthFailed));
}

#[test]
fn test_replay_window_64_packet_boundary() {
    let mut win = ReplayWindow::new();
    assert!(win.check_and_accept(100));
    // Duplicate rejected
    assert!(!win.check_and_accept(100));
    // Out-of-order within 64 accepted once, duplicate rejected
    assert!(win.check_and_accept(100 - 63));
    assert!(!win.check_and_accept(100 - 63));
    // Stale packet >= 64 behind max rejected
    assert!(!win.check_and_accept(100 - 64));
    // Advancing max shifts window
    assert!(win.check_and_accept(200));
    assert!(!win.check_and_accept(136));
    assert!(win.check_and_accept(137));
}

#[test]
fn test_spake2_pairing_valid_and_wrong_pin() {
    let (srv, srv_msg) = Spake2Session::start_server("482913");
    let (cli, cli_msg) = Spake2Session::start_client("482913");

    let srv_key = srv.finish(&cli_msg).unwrap();
    let cli_key = cli.finish(&srv_msg).unwrap();
    assert_eq!(srv_key, cli_key);

    let transcript = [cli_msg.as_slice(), srv_msg.as_slice()].concat();
    let srv_tag = compute_key_confirmation(&srv_key, b"server", &transcript);
    assert!(verify_key_confirmation(
        &cli_key,
        b"server",
        &transcript,
        &srv_tag
    ));

    // 1-digit mismatch must fail key confirmation
    let (srv2, srv_msg2) = Spake2Session::start_server("482913");
    let (cli2, cli_msg2) = Spake2Session::start_client("482914");
    let srv_key2 = srv2.finish(&cli_msg2).unwrap();
    let cli_key2 = cli2.finish(&srv_msg2).unwrap();
    assert_ne!(srv_key2, cli_key2);
    let transcript2 = [cli_msg2.as_slice(), srv_msg2.as_slice()].concat();
    let srv_tag2 = compute_key_confirmation(&srv_key2, b"server", &transcript2);
    assert!(!verify_key_confirmation(
        &cli_key2,
        b"server",
        &transcript2,
        &srv_tag2
    ));
}

#[test]
fn test_pin_rate_limiter_locks_after_5_failures() {
    let mut rl = PinRateLimiter::new();
    let ip = IpAddr::V4(Ipv4Addr::new(192, 168, 1, 50));
    let t0 = Instant::now();

    for i in 0..4 {
        assert!(rl
            .check_and_record(ip, t0 + Duration::from_secs(i), false)
            .is_ok());
    }
    // 5th failure triggers lockout; 6th attempt is rejected with <= 60s cooldown
    let fifth = rl.check_and_record(ip, t0 + Duration::from_secs(4), false);
    assert!(fifth.is_err());
    let sixth = rl.check_and_record(ip, t0 + Duration::from_secs(5), false);
    let wait = sixth.unwrap_err();
    assert!(wait > Duration::ZERO && wait <= Duration::from_secs(60));

    // After cooldown passes, IP is unblocked
    assert!(rl
        .check_and_record(ip, t0 + Duration::from_secs(65), true)
        .is_ok());
}

#[tokio::test]
async fn test_oversized_control_frame_rejected() {
    let oversized_len = (MAX_CONTROL_FRAME as u32) + 1;
    let mut raw = Vec::new();
    raw.extend_from_slice(&oversized_len.to_be_bytes());
    let mut cursor = std::io::Cursor::new(raw);
    let err = read_frame(&mut cursor).await.unwrap_err();
    assert!(matches!(err, ProtoError::FrameTooLarge(n) if n == MAX_CONTROL_FRAME + 1));

    // Normal frame round-trips cleanly
    let mut wire = Vec::new();
    let msg = ControlMsg::Ping { ts_ms: 12345 };
    write_frame(&mut wire, &msg).await.unwrap();
    let mut rd = std::io::Cursor::new(wire);
    assert_eq!(read_frame(&mut rd).await.unwrap(), msg);
}

#[test]
fn test_peers_atomic_save_sets_0600() {
    let dir = tempdir().unwrap();
    let path = dir.path().join("peers.json");
    let peers = vec![PeerRecord {
        peer_id: "peer-1".to_string(),
        name: "Living Room Speaker".to_string(),
        last_addr: "192.0.2.10".to_string(),
        control_port: 47100,
        peer_psk_hex: hex::encode([0xABu8; 32]),
        preferred_mode: TransportMode::LanPcm,
        trim_pct: 100,
        auto_connect: true,
    }];

    save_peers_atomic(&path, &peers).unwrap();
    #[cfg(unix)]
    {
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
    let loaded = load_peers(&path).unwrap();
    assert_eq!(loaded, peers);

    let bak = backup_path(&path);
    assert!(bak.exists(), "peers.json.bak must be written atomically");
    #[cfg(unix)]
    {
        let bak_mode = std::fs::metadata(&bak).unwrap().permissions().mode() & 0o777;
        assert_eq!(bak_mode, 0o600);
    }

    // Corrupt primary peers.json -> automatic fallback to .bak
    std::fs::write(&path, b"{broken json").unwrap();
    assert_eq!(load_peers(&path).unwrap(), peers);

    // If both primary and backup are corrupt -> surface error (never silently swallow)
    std::fs::write(&bak, b"{also broken").unwrap();
    assert!(load_peers(&path).is_err());

    // Verify config.toml backup & recovery on missing primary
    let cfg_path = dir.path().join("config.toml");
    let cfg = AppConfig {
        device_name: "bench-node".to_string(),
        lan_buffer_ms: 20,
        ..AppConfig::default()
    };
    save_config_atomic(&cfg_path, &cfg).unwrap();
    let cfg_bak = backup_path(&cfg_path);
    assert!(cfg_bak.exists());
    std::fs::remove_file(&cfg_path).unwrap();
    assert_eq!(load_config(&cfg_path).unwrap(), cfg);
}

#[test]
fn test_telemetry_default_is_silent_minus_120db() {
    let t = soundpipe_proto::ipc::TelemetryTick::default();
    assert!(
        t.mixer_rms_l_db <= -100.0,
        "idle rms_l must be silent, got {}",
        t.mixer_rms_l_db
    );
    assert!(
        t.mixer_rms_r_db <= -100.0,
        "idle rms_r must be silent, got {}",
        t.mixer_rms_r_db
    );
    assert!(
        t.mixer_peak_l_db <= -100.0,
        "idle peak_l must be silent, got {}",
        t.mixer_peak_l_db
    );
    assert!(
        t.mixer_peak_r_db <= -100.0,
        "idle peak_r must be silent, got {}",
        t.mixer_peak_r_db
    );
}

#[tokio::test]
async fn test_local_ipc_transport_async_and_sync_roundtrip() {
    use soundpipe_proto::ipc_transport::{connect_local_ipc, send_request_sync, LocalIpcListener};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    let dir = tempdir().unwrap();
    let sock = dir.path().join("transport-test.sock");
    let mut listener = LocalIpcListener::bind(&sock).unwrap();

    let srv = tokio::spawn(async move {
        for _ in 0..2 {
            let stream = listener.accept().await.unwrap();
            let (rd, mut wr) = tokio::io::split(stream);
            let mut br = BufReader::new(rd);
            let mut line = String::new();
            br.read_line(&mut line).await.unwrap();
            wr.write_all(format!("echo:{line}").as_bytes())
                .await
                .unwrap();
            wr.flush().await.unwrap();
        }
    });

    // 1. Async client roundtrip
    let client = connect_local_ipc(&sock).await.unwrap();
    let (rd, mut wr) = tokio::io::split(client);
    wr.write_all(b"ping-async\n").await.unwrap();
    wr.flush().await.unwrap();
    let mut br = BufReader::new(rd);
    let mut reply = String::new();
    br.read_line(&mut reply).await.unwrap();
    assert_eq!(reply, "echo:ping-async\n");

    // 2. Sync client roundtrip (on blocking thread)
    let sock_sync = sock.clone();
    let sync_reply = tokio::task::spawn_blocking(move || {
        send_request_sync(&sock_sync, "ping-sync\n", Duration::from_secs(2))
    })
    .await
    .unwrap()
    .unwrap();
    assert_eq!(sync_reply, "echo:ping-sync\n");

    srv.await.unwrap();
}


#[test]
fn test_pairing_uri_roundtrip_and_invalid_rejection() {
    use soundpipe_proto::qr::{encode_pairing_uri, parse_pairing_uri, render_qr_svg};

    let uri = encode_pairing_uri("192.0.2.10:47100", "482913");
    assert_eq!(
        parse_pairing_uri(&uri),
        Some(("192.0.2.10:47100".into(), "482913".into()))
    );
    assert_eq!(parse_pairing_uri("https://example.com"), None);
    assert_eq!(
        parse_pairing_uri("soundpipe://pair?addr=192.0.2.10:47100&pin=abc"),
        None
    );
    assert_eq!(
        parse_pairing_uri("soundpipe://pair?addr=&pin=482913"),
        None
    );
    let svg = render_qr_svg(&uri).unwrap();
    assert!(
        svg.starts_with("<svg ") && svg.contains("<path ") && !svg.contains("stroke="),
        "unexpected svg: {svg}"
    );
}

#[test]
fn test_v030_control_and_config_backward_compat_defaults() {
    let legacy_vol = r#"{"type":"output_volume_changed","volume_pct":75}"#;
    let msg: ControlMsg = serde_json::from_str(legacy_vol).unwrap();
    assert_eq!(
        msg,
        ControlMsg::OutputVolumeChanged {
            volume_pct: 75,
            muted: false
        }
    );

    let legacy_open = r#"{"type":"stream_open","direction":"playback","mode":"lan_pcm","sample_rate":48000,"channels":2,"frame_ms":5,"target_jitter_ms":25,"bitrate_kbps":160}"#;
    let open_msg: ControlMsg = serde_json::from_str(legacy_open).unwrap();
    match open_msg {
        ControlMsg::StreamOpen { is_mic, .. } => assert!(!is_mic),
        other => panic!("unexpected variant: {other:?}"),
    }

    let mute_wire = serde_json::to_string(&ControlMsg::SetOutputMute { muted: true }).unwrap();
    let mute_decoded: ControlMsg = serde_json::from_str(&mute_wire).unwrap();
    assert_eq!(mute_decoded, ControlMsg::SetOutputMute { muted: true });

    let legacy_cfg: AppConfig = toml::from_str(r#"device_name = "old-node""#).unwrap();
    assert!(legacy_cfg.auto_ducking_enabled);
    assert!(legacy_cfg.panic_mute_hotkey_enabled);

    let tick = soundpipe_proto::ipc::TelemetryTick::default();
    assert!(!tick.output_muted);
}
