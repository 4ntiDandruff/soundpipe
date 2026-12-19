use std::fmt::Write as _;

use qrcodegen::{QrCode, QrCodeEcc};

use crate::ProtoError;

const PAIR_URI_PREFIX: &str = "soundpipe://pair?";

pub fn encode_pairing_uri(addr: &str, pin: &str) -> String {
    format!("{PAIR_URI_PREFIX}addr={}&pin={}", addr.trim(), pin.trim())
}

pub fn parse_pairing_uri(raw: &str) -> Option<(String, String)> {
    let trimmed = raw.trim();
    let query = trimmed.strip_prefix(PAIR_URI_PREFIX)?;
    let mut addr: Option<String> = None;
    let mut pin: Option<String> = None;

    for pair in query.split('&') {
        let (k, v) = pair.split_once('=')?;
        match k {
            "addr" => addr = Some(v.trim().to_string()),
            "pin" => pin = Some(v.trim().to_string()),
            _ => {}
        }
    }

    let addr = addr?;
    let pin = pin?;
    if !is_valid_pin(&pin) || !is_valid_host_port(&addr) {
        return None;
    }
    Some((addr, pin))
}

fn is_valid_pin(pin: &str) -> bool {
    pin.len() == 6 && pin.bytes().all(|b| b.is_ascii_digit())
}

fn is_valid_host_port(addr: &str) -> bool {
    if addr.is_empty() || addr.len() > 255 || addr.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return false;
    }
    let Some((host, port_str)) = addr.rsplit_once(':') else {
        return false;
    };
    if host.is_empty() {
        return false;
    }
    matches!(port_str.parse::<u16>(), Ok(p) if p > 0)
}

pub fn render_qr_svg(payload: &str) -> Result<String, ProtoError> {
    if payload.trim().is_empty() {
        return Err(ProtoError::QrEncode("empty QR payload".into()));
    }
    let qr = QrCode::encode_text(payload, QrCodeEcc::Medium)
        .map_err(|e| ProtoError::QrEncode(format!("{e:?}")))?;
    let size = qr.size();
    let border: i32 = 2;
    let dim = size + border * 2;

    let mut path = String::with_capacity((size * size) as usize * 6);
    for y in 0..size {
        let mut x = 0;
        while x < size {
            if qr.get_module(x, y) {
                let start_x = x;
                while x < size && qr.get_module(x, y) {
                    x += 1;
                }
                let run_len = x - start_x;
                let _ = write!(
                    path,
                    "M{},{}h{}v1h-{}z",
                    start_x + border,
                    y + border,
                    run_len,
                    run_len
                );
            } else {
                x += 1;
            }
        }
    }

    Ok(format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 {dim} {dim}" shape-rendering="crispEdges"><rect width="100%" height="100%" fill="#FFFFFF"/><path d="{path}" fill="#000000"/></svg>"##
    ))
}
