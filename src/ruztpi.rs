//! Ruztpi application icon (see DESIGN.md in oldraspi-desktop). Embedded, so no image library is needed.

/// The 16x16 and 32x32 icon in the layout of `_NET_WM_ICON`: width, height, ARGB pixels.
pub fn net_wm_icon() -> Vec<u32> {
    let images: [(u32, &[u8]); 2] =
        [(16, include_bytes!("../assets/icon-16.argb")), (32, include_bytes!("../assets/icon-32.argb"))];
    let mut out = Vec::with_capacity(2 + 16 * 16 + 2 + 32 * 32);
    for (size, bytes) in images {
        out.extend([size, size]);
        out.extend(bytes.chunks_exact(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]])));
    }
    out
}
