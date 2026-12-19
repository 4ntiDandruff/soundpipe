use soundpipe_proto::qr::parse_pairing_uri;

pub fn decode_pairing_qr_luma(
    y_plane: &[u8],
    width: usize,
    height: usize,
    row_stride: usize,
) -> Option<(String, String)> {
    if width < 21 || height < 21 || width > 4096 || height > 4096 || row_stride < width {
        return None;
    }
    let needed = (height - 1).checked_mul(row_stride)?.checked_add(width)?;
    if y_plane.len() < needed {
        return None;
    }
    let mut img = rqrr::PreparedImage::prepare_from_greyscale(width, height, |x, y| {
        y_plane[y * row_stride + x]
    });
    for grid in img.detect_grids() {
        if let Ok((_meta, content)) = grid.decode() {
            if let Some(parsed) = parse_pairing_uri(&content) {
                return Some(parsed);
            }
        }
    }
    None
}
