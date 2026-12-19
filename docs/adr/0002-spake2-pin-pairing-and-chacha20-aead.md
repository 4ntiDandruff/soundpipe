# ADR 0002 - Amankan Pairing dengan SPAKE2 PIN 6 Digit dan Media UDP ChaCha20-Poly1305

- **Status**: Accepted
- **Tanggal**: 2026-12-18
- **Bukti**: `crates/soundpipe-proto/src/{pairing.rs,crypto.rs,config.rs}`, `crates/soundpipe-daemon/src/net_control/pair_server.rs`, commit `21e52f3`, `bc7ce39`, `bb91764`

## Konteks

Daemon membuka port jaringan TCP (`47100`) dan UDP (`47101`) pada LAN maupun mesh Tailscale sehingga pengiriman audio polos rawan penyadapan atau injeksi paket dari host tidak sah.

## Keputusan

Pairing perangkat baru menggunakan PIN 6 digit sekali pakai via SPAKE2 (Ed25519, TTL 120 detik, batas 5 kegagalan/60 detik per IP, konsumsi atomik) untuk menukar PSK 256-bit yang disimpan di `~/.config/soundpipe/peers.json` (`0600`). Sesi media memakai autentikasi HMAC-SHA256 dan enkripsi ChaCha20-Poly1305 AEAD per paket dengan replay window 64 paket dan penjaga nonce wraparound.

## Alternatif yang Ditolak

- **UDP polos tanpa autentikasi**: ditolak karena rawan injeksi audio di jaringan bersama.
- **mTLS berbasis sertifikat X.509 manual**: ditolak karena menimbulkan friksi distribusi sertifikat untuk perangkat desktop dan ponsel.

## Konsekuensi

- Pairing lintas PC dan Android cukup satu kali dengan 6 digit PIN tanpa menukar file kunci manual.
- Jika `peers.json` terhapus, perangkat perlu di-pair ulang; rate-limiter PIN hidup di memori sehingga reset saat daemon restart.

## Syarat Tinjau Ulang

Jika aplikasi diekspos ke internet publik di luar LAN/Tailscale sehingga memerlukan rate-limiter persisten di disk atau rotasi kunci otomatis.
