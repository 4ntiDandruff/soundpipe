#![cfg(target_os = "linux")]

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use soundpipe_android::receiver_engine::ReceiverEngine;
use soundpipe_daemon::net_control::{KeepaliveConfig, SenderControlClient};
use soundpipe_dsp::codec::AudioEncoder;
use soundpipe_proto::crypto::SessionCipher;
use soundpipe_proto::ipc::TransportMode;
use soundpipe_proto::packet::{MediaFlags, MediaHeader, PROTOCOL_VERSION};
use tokio::net::UdpSocket;
use tokio::sync::watch;

#[test]
fn test_android_receiver_pair_lan_wan_stream_and_volume_sync() {
    let rt = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .expect("runtime");

    let rx = ReceiverEngine::start("android-rx".to_string(), Vec::new(), 0, 0)
        .expect("ReceiverEngine::start");
    let ctrl_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), rx.control_port());

    let (pin, pair_uri, qr_svg) = rx.start_pairing();
    assert_eq!(pin.len(), 6);
    assert!(pair_uri.starts_with("soundpipe://pair?addr="));
    assert!(qr_svg.contains("<svg"));

    // 1. Pair from real PC SenderControlClient via SPAKE2
    let peer = rt
        .block_on(async { SenderControlClient::pair(ctrl_addr, &pin, "hizam-pc").await })
        .expect("SPAKE2 pair must succeed");
    assert_eq!(peer.name, "android-rx");

    let newly_paired = rx.take_newly_paired_peers();
    assert_eq!(newly_paired.len(), 1);
    assert_eq!(newly_paired[0].name, "hizam-pc");

    // 2. Authenticate and open LAN PCM stream
    let (_cancel_tx, cancel_rx) = watch::channel(false);
    let active_lan = rt
        .block_on(async {
            SenderControlClient::connect(
                ctrl_addr,
                &peer,
                TransportMode::LanPcm,
                15,
                160,
                KeepaliveConfig::default(),
                cancel_rx,
            )
            .await
        })
        .expect("connect lan");

    // Remote volume + mute command from PC -> Android Receiver
    active_lan.set_remote_output_volume(73);
    active_lan.set_remote_output_mute(true);

    let sender_id_lan = active_lan.session.sender_id;
    let epoch_lan = active_lan.session.session_epoch;
    let udp_port_lan = active_lan.session.udp_port;
    let cipher_lan = SessionCipher::new(active_lan.session.session_key);
    let media_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), udp_port_lan);

    let mut enc_lan = AudioEncoder::new(TransportMode::LanPcm, 160).expect("enc lan");
    let frame_samples = 240usize;
    let mut pcm = vec![0f32; frame_samples * 2];
    for i in 0..frame_samples {
        let s = 0.4 * (2.0 * std::f32::consts::PI * 440.0 * (i as f32 / 48_000.0)).sin();
        pcm[i * 2] = s;
        pcm[i * 2 + 1] = s;
    }

    rt.block_on(async {
        let udp = UdpSocket::bind("127.0.0.1:0").await.expect("udp bind");
        let mut payload = Vec::new();
        let mut pkt = Vec::new();
        for seq in 0u32..16 {
            enc_lan.encode(&pcm, &mut payload).expect("encode lan");
            let hdr = MediaHeader {
                version: PROTOCOL_VERSION,
                flags: MediaFlags(0),
                sender_id: sender_id_lan,
                session_epoch: epoch_lan,
                seq,
                timestamp_samples: (seq as u64) * (frame_samples as u64),
            };
            cipher_lan
                .seal_media(&hdr, &payload, &mut pkt)
                .expect("seal");
            udp.send_to(&pkt, media_addr).await.expect("send lan");
        }
    });

    std::thread::sleep(Duration::from_millis(120));

    // Check remote volume/mute cmd queue
    let cmd = rx.take_pending_remote_volume_cmd();
    assert_eq!(cmd, Some((Some(73), Some(true))));

    // Clear mute via local Android state so pulled audio is audible
    rx.set_local_volume_state(73, false);

    // Pull mixed PCM16 blocks (zero-alloc path)
    let mut out = vec![0i16; 480];
    let mut peak = 0i16;
    for _ in 0..10 {
        let written = rx.pull_pcm16(&mut out);
        assert_eq!(written, out.len());
        for &s in &out {
            peak = peak.max(s.saturating_abs());
        }
    }
    assert!(peak > 1000, "expected audible LAN PCM output, got peak={peak}");

    let telem = rx.telemetry();
    assert_eq!(telem.total_clipped, 0);
    assert!(telem.sender_count >= 1);

    // Confirm 2-way state pushed back to PC Sender
    std::thread::sleep(Duration::from_millis(80));
    assert_eq!(active_lan.server_output_state(), Some((73, false)));

    active_lan.shutdown();

    // 3. Test WAN Opus stream on a second session
    let (_cancel_tx2, cancel_rx2) = watch::channel(false);
    let active_wan = rt
        .block_on(async {
            SenderControlClient::connect(
                ctrl_addr,
                &peer,
                TransportMode::WanOpus,
                40,
                160,
                KeepaliveConfig::default(),
                cancel_rx2,
            )
            .await
        })
        .expect("connect wan");

    let sender_id_wan = active_wan.session.sender_id;
    let epoch_wan = active_wan.session.session_epoch;
    let udp_port_wan = active_wan.session.udp_port;
    let cipher_wan = SessionCipher::new(active_wan.session.session_key);
    let wan_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), udp_port_wan);

    let mut enc_wan = AudioEncoder::new(TransportMode::WanOpus, 160).expect("enc wan");
    let wan_samples = 480usize; // 10ms @ 48kHz matching SenderControlClient frame_ms=10
    let mut wan_pcm = vec![0f32; wan_samples * 2];
    for i in 0..wan_samples {
        let s = 0.4 * (2.0 * std::f32::consts::PI * 660.0 * (i as f32 / 48_000.0)).sin();
        wan_pcm[i * 2] = s;
        wan_pcm[i * 2 + 1] = s;
    }

    rt.block_on(async {
        let udp = UdpSocket::bind("127.0.0.1:0").await.expect("udp bind");
        let mut payload = Vec::new();
        let mut pkt = Vec::new();
        for seq in 0u32..16 {
            enc_wan.encode(&wan_pcm, &mut payload).expect("encode wan");
            let hdr = MediaHeader {
                version: PROTOCOL_VERSION,
                flags: MediaFlags(MediaFlags::CODEC_OPUS),
                sender_id: sender_id_wan,
                session_epoch: epoch_wan,
                seq,
                timestamp_samples: (seq as u64) * (wan_samples as u64),
            };
            cipher_wan
                .seal_media(&hdr, &payload, &mut pkt)
                .expect("seal wan");
            udp.send_to(&pkt, wan_addr).await.expect("send wan");
        }
    });

    std::thread::sleep(Duration::from_millis(120));
    let mut wan_peak = 0i16;
    for _ in 0..24 {
        let _ = rx.pull_pcm16(&mut out);
        for &s in &out {
            wan_peak = wan_peak.max(s.saturating_abs());
        }
    }
    assert!(
        wan_peak > 500,
        "expected audible WAN Opus output, got peak={wan_peak}"
    );

    active_wan.shutdown();
    rx.stop_pairing();
    rx.stop();
}
