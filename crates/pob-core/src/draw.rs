//! Draw list: everything the Lua side draws in one frame, as textured quads.

/// Texture id of the built-in 1x1 white texture (solid-colour drawing).
pub const TEX_WHITE: u32 = 0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Vertex {
    pub pos: [f32; 2],
    pub uv: [f32; 2],
    pub color: [f32; 4],
}

/// One quad. Vertices go round the quad in order (0-1-2, 0-2-3 triangles).
#[derive(Clone, Debug)]
pub struct DrawCmd {
    pub layer: i32,
    pub sub: i32,
    pub tex: u32,
    /// Scissor rectangle in screen pixels.
    pub clip: Rect,
    pub verts: [Vertex; 4],
}

/// Lua draws in virtual units (physical pixels / `scale`, see Launch.lua's
/// GetVirtualScreenSize); commands are stored in physical pixels.
pub struct DrawState {
    pub layer: i32,
    pub sub: i32,
    pub color: [f32; 4],
    /// Current viewport, in virtual units.
    pub viewport: Rect,
    /// Framebuffer size in physical pixels.
    pub screen: (u32, u32),
    /// Physical pixels per virtual unit.
    pub scale: f32,
    pub cmds: Vec<DrawCmd>,
}

impl Default for DrawState {
    fn default() -> Self {
        Self {
            layer: 0,
            sub: 0,
            color: [1.0; 4],
            viewport: Rect { x: 0, y: 0, w: 0, h: 0 },
            screen: (0, 0),
            scale: 1.0,
            cmds: Vec::new(),
        }
    }
}

impl DrawState {
    pub fn begin_frame(&mut self, w: u32, h: u32, scale: f32) {
        self.cmds.clear();
        self.layer = 0;
        self.sub = 0;
        self.color = [1.0; 4];
        self.screen = (w, h);
        self.scale = scale;
        self.reset_viewport();
    }

    /// Virtual screen size, matching Launch.lua's GetVirtualScreenSize.
    pub fn virtual_size(&self) -> (i32, i32) {
        ((self.screen.0 as f32 / self.scale).floor() as i32, (self.screen.1 as f32 / self.scale).floor() as i32)
    }

    pub fn reset_viewport(&mut self) {
        let (w, h) = self.virtual_size();
        self.viewport = Rect { x: 0, y: 0, w, h };
    }

    /// The viewport's clip rectangle in physical pixels.
    fn clip_px(&self) -> Rect {
        let s = self.scale;
        let v = self.viewport;
        let x0 = (v.x as f32 * s).round() as i32;
        let y0 = (v.y as f32 * s).round() as i32;
        let x1 = ((v.x + v.w) as f32 * s).round() as i32;
        let y1 = ((v.y + v.h) as f32 * s).round() as i32;
        Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 }
    }

    /// Push a quad in viewport-relative virtual units.
    pub fn quad(&mut self, tex: u32, pts: [[f32; 2]; 4], uvs: [[f32; 2]; 4], color: [f32; 4]) {
        let s = self.scale;
        self.quad_px(tex, pts.map(|[x, y]| [x * s, y * s]), uvs, color);
    }

    /// Push a quad in physical pixels relative to the viewport origin.
    pub fn quad_px(&mut self, tex: u32, pts: [[f32; 2]; 4], uvs: [[f32; 2]; 4], color: [f32; 4]) {
        let clip = self.clip_px();
        let (ox, oy) = (self.viewport.x as f32 * self.scale, self.viewport.y as f32 * self.scale);
        let mut verts = [Vertex::default(); 4];
        for i in 0..4 {
            verts[i] = Vertex { pos: [pts[i][0] + ox, pts[i][1] + oy], uv: uvs[i], color };
        }
        self.cmds.push(DrawCmd { layer: self.layer, sub: self.sub, tex, clip, verts });
    }

    /// Axis-aligned rectangle in physical pixels relative to the viewport origin.
    pub fn rect_px(&mut self, tex: u32, x: f32, y: f32, w: f32, h: f32, tc: [f32; 4], color: [f32; 4]) {
        let [l, t, r, b] = tc;
        self.quad_px(
            tex,
            [[x, y], [x + w, y], [x + w, y + h], [x, y + h]],
            [[l, t], [r, t], [r, b], [l, b]],
            color,
        );
    }

    /// Axis-aligned rectangle; `tc` is (left, top, right, bottom) in texture space.
    pub fn rect(&mut self, tex: u32, x: f32, y: f32, w: f32, h: f32, tc: [f32; 4], color: [f32; 4]) {
        let [l, t, r, b] = tc;
        self.quad(
            tex,
            [[x, y], [x + w, y], [x + w, y + h], [x, y + h]],
            [[l, t], [r, t], [r, b], [l, b]],
            color,
        );
    }

    /// Stable-sort the commands by layer so draw order within a layer is preserved.
    pub fn finish(&mut self) {
        self.cmds.sort_by_key(|c| (c.layer, c.sub));
    }
}
