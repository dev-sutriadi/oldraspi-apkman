//! Thin helpers over the X11 connection.

use crate::draw::{Canvas, Rect};
use x11rb::connection::Connection;
use x11rb::properties::WmSizeHints;
use x11rb::protocol::xproto::*;
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

pub type Res<T> = Result<T, Box<dyn std::error::Error>>;

x11rb::atom_manager! {
    pub Atoms: AtomsCookie {
        UTF8_STRING,
        WM_DELETE_WINDOW,
        WM_PROTOCOLS,
        _NET_WM_ICON,
        _NET_WM_NAME,
        _NET_WM_PID,
    }
}

pub struct X {
    pub conn: RustConnection,
    pub root: Window,
    pub a: Atoms,
    gc: Gcontext,
    pub depth: u8,
    bytes: usize,
    masks: [u32; 3],
}

impl X {
    pub fn open() -> Res<Self> {
        let (conn, n) = RustConnection::connect(None)?;
        let s = &conn.setup().roots[n];
        let (root, depth, visual) = (s.root, s.root_depth, s.root_visual);
        let masks = s
            .allowed_depths
            .iter()
            .flat_map(|d| &d.visuals)
            .find(|v| v.visual_id == visual && v.class == VisualClass::TRUE_COLOR)
            .map(|v| [v.red_mask, v.green_mask, v.blue_mask])
            .ok_or("a TrueColor display is required")?;
        let bytes = conn
            .setup()
            .pixmap_formats
            .iter()
            .find(|f| f.depth == depth)
            .map_or(4, |f| f.bits_per_pixel as usize / 8);
        if bytes != 2 && bytes != 4 {
            return Err(format!("unsupported display depth: {depth}").into());
        }
        let a = Atoms::new(&conn)?.reply()?;
        let gc = conn.generate_id()?;
        conn.create_gc(gc, root, &CreateGCAux::new().graphics_exposures(0))?;
        Ok(X { conn, root, a, gc, depth, bytes, masks })
    }

    pub fn screen_size(&self) -> Res<(i32, i32)> {
        let g = self.conn.get_geometry(self.root)?.reply()?;
        Ok((g.width as i32, g.height as i32))
    }

    /// Create and show a window that can be resized down to `min`.
    pub fn window(&self, w: i32, h: i32, title: &str, icon: &[u32], min: (i32, i32)) -> Res<Window> {
        let win = self.conn.generate_id()?;
        let hints = WmSizeHints { min_size: Some(min), ..Default::default() };
        self.conn.create_window(
            x11rb::COPY_DEPTH_FROM_PARENT,
            win,
            self.root,
            0,
            0,
            w as u16,
            h as u16,
            0,
            WindowClass::INPUT_OUTPUT,
            x11rb::COPY_FROM_PARENT,
            &CreateWindowAux::new().event_mask(
                EventMask::EXPOSURE
                    | EventMask::KEY_PRESS
                    | EventMask::BUTTON_PRESS
                    | EventMask::BUTTON_RELEASE
                    | EventMask::BUTTON1_MOTION
                    | EventMask::STRUCTURE_NOTIFY,
            ),
        )?;
        let (c, a) = (&self.conn, &self.a);
        let set8 = |p: Atom, t: Atom, v: &[u8]| c.change_property8(PropMode::REPLACE, win, p, t, v);
        set8(AtomEnum::WM_CLASS.into(), AtomEnum::STRING.into(), b"rapk\0Rapk\0")?;
        set8(a._NET_WM_NAME, a.UTF8_STRING, title.as_bytes())?;
        set8(AtomEnum::WM_NAME.into(), AtomEnum::STRING.into(), title.as_bytes())?;
        let set32 = |p: Atom, t: AtomEnum, v: &[u32]| c.change_property32(PropMode::REPLACE, win, p, t, v);
        set32(a.WM_PROTOCOLS, AtomEnum::ATOM, &[a.WM_DELETE_WINDOW])?;
        set32(a._NET_WM_PID, AtomEnum::CARDINAL, &[std::process::id()])?;
        set32(a._NET_WM_ICON, AtomEnum::CARDINAL, icon)?;
        hints.set_normal_hints(c, win)?;
        c.map_window(win)?;
        Ok(win)
    }

    /// Send part of a canvas to a window.
    pub fn put(&self, win: Window, c: &Canvas, r: Rect) -> Res<()> {
        let stride = (r.w as usize * self.bytes).div_ceil(4) * 4;
        // Stay below the 256 KiB core request limit.
        let max_rows = (65536 / stride).max(1) as i32;
        let mut y = r.y;
        while y < r.y + r.h {
            let rows = max_rows.min(r.y + r.h - y);
            let mut buf = Vec::with_capacity(stride * rows as usize);
            for j in y..y + rows {
                let i = (j * c.w + r.x) as usize;
                for &p in &c.px[i..i + r.w as usize] {
                    let v = self.pixel(p).to_le_bytes();
                    buf.extend_from_slice(&v[..self.bytes]);
                }
                buf.resize(buf.len().div_ceil(4) * 4, 0);
            }
            self.conn.put_image(
                ImageFormat::Z_PIXMAP,
                win,
                self.gc,
                r.w as u16,
                rows as u16,
                r.x as i16,
                y as i16,
                0,
                self.depth,
                &buf,
            )?;
            y += rows;
        }
        Ok(())
    }

    fn pixel(&self, p: u32) -> u32 {
        if self.masks == [0xff0000, 0xff00, 0xff] {
            return p;
        }
        let ch = |v: u32, m: u32| (v >> (8 - m.count_ones().min(8))) << m.trailing_zeros();
        ch(p >> 16 & 255, self.masks[0]) | ch(p >> 8 & 255, self.masks[1]) | ch(p & 255, self.masks[2])
    }
}
