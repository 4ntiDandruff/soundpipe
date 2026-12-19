/// Best-effort OS socket tuning for real-time audio UDP transport:
/// - 512 KiB receive/send kernel buffers to eliminate UDP buffer drop bursts
/// - DSCP EF (0xB8) QoS marking so Wi-Fi APs (WMM AC_VO) prioritize audio packets
#[cfg(any(target_os = "linux", target_os = "android"))]
pub fn tune_media_udp_socket(socket: &tokio::net::UdpSocket, is_ipv6: bool) {
    use std::ffi::{c_int, c_void};
    use std::os::fd::AsRawFd;

    // Linux/Android asm-generic socket option constants (x86_64 & aarch64)
    const SOL_SOCKET: c_int = 1;
    const SO_SNDBUF: c_int = 7;
    const SO_RCVBUF: c_int = 8;
    const IPPROTO_IP: c_int = 0;
    const IP_TOS: c_int = 1;
    const IPPROTO_IPV6: c_int = 41;
    const IPV6_TCLASS: c_int = 67;

    extern "C" {
        fn setsockopt(
            socket: c_int,
            level: c_int,
            name: c_int,
            value: *const c_void,
            option_len: u32,
        ) -> c_int;
    }

    let fd = socket.as_raw_fd();
    let buf_bytes: c_int = 512 * 1024;
    let dscp_ef: c_int = 0xB8; // DSCP 46 (Expedited Forwarding) << 2
    let opt_len = std::mem::size_of::<c_int>() as u32;

    // SAFETY: fd is a live UdpSocket owned by caller; pointers reference valid stack c_int values.
    unsafe {
        let _ = setsockopt(
            fd,
            SOL_SOCKET,
            SO_RCVBUF,
            (&buf_bytes as *const c_int).cast(),
            opt_len,
        );
        let _ = setsockopt(
            fd,
            SOL_SOCKET,
            SO_SNDBUF,
            (&buf_bytes as *const c_int).cast(),
            opt_len,
        );
        if is_ipv6 {
            let _ = setsockopt(
                fd,
                IPPROTO_IPV6,
                IPV6_TCLASS,
                (&dscp_ef as *const c_int).cast(),
                opt_len,
            );
        } else {
            let _ = setsockopt(
                fd,
                IPPROTO_IP,
                IP_TOS,
                (&dscp_ef as *const c_int).cast(),
                opt_len,
            );
        }
    }
}

#[cfg(target_os = "windows")]
pub fn tune_media_udp_socket(socket: &tokio::net::UdpSocket, is_ipv6: bool) {
    use std::ffi::{c_char, c_int};
    use std::os::windows::io::AsRawSocket;

    // WinSock2 socket option constants
    const SOL_SOCKET: c_int = 0xffff;
    const SO_SNDBUF: c_int = 0x1001;
    const SO_RCVBUF: c_int = 0x1002;
    const IPPROTO_IP: c_int = 0;
    const IP_TOS: c_int = 3;
    const IPPROTO_IPV6: c_int = 41;
    const IPV6_TCLASS: c_int = 39;

    #[link(name = "ws2_32")]
    extern "system" {
        fn setsockopt(
            s: usize,
            level: c_int,
            optname: c_int,
            optval: *const c_char,
            optlen: c_int,
        ) -> c_int;
    }

    let raw = socket.as_raw_socket() as usize;
    let buf_bytes: c_int = 512 * 1024;
    let dscp_ef: c_int = 0xB8;
    let opt_len = std::mem::size_of::<c_int>() as c_int;

    // SAFETY: raw is a live WinSock2 SOCKET owned by caller; pointers reference valid stack c_int values.
    unsafe {
        let _ = setsockopt(
            raw,
            SOL_SOCKET,
            SO_RCVBUF,
            (&buf_bytes as *const c_int).cast(),
            opt_len,
        );
        let _ = setsockopt(
            raw,
            SOL_SOCKET,
            SO_SNDBUF,
            (&buf_bytes as *const c_int).cast(),
            opt_len,
        );
        if is_ipv6 {
            let _ = setsockopt(
                raw,
                IPPROTO_IPV6,
                IPV6_TCLASS,
                (&dscp_ef as *const c_int).cast(),
                opt_len,
            );
        } else {
            let _ = setsockopt(
                raw,
                IPPROTO_IP,
                IP_TOS,
                (&dscp_ef as *const c_int).cast(),
                opt_len,
            );
        }
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android", target_os = "windows")))]
pub fn tune_media_udp_socket(_socket: &tokio::net::UdpSocket, _is_ipv6: bool) {}
