//! Draws a pob-core draw list with OpenGL through `glow`. The same code runs on
//! desktop GL 3.3 core and GLES 3.0; only the shader header differs.

use std::collections::HashMap;

use glow::HasContext;
use pob_core::dds::{Format, decode_rgba};
use pob_core::{DrawCmd, Rect, TexFlags, TexUpdate};

const FLOATS_PER_VERTEX: usize = 8;

pub enum ShaderVersion {
    /// Desktop OpenGL 3.3 core.
    Gl33,
    /// OpenGL ES 3.0.
    Gles30,
}

impl ShaderVersion {
    fn header(&self) -> &'static str {
        match self {
            ShaderVersion::Gl33 => "#version 330 core\n",
            ShaderVersion::Gles30 => "#version 300 es\nprecision mediump float;\n",
        }
    }
}

const VERTEX_SRC: &str = r#"
in vec2 a_pos;
in vec2 a_uv;
in vec4 a_color;
uniform vec2 u_screen;
out vec2 v_uv;
out vec4 v_color;
void main() {
    v_uv = a_uv;
    v_color = a_color;
    gl_Position = vec4(a_pos.x / u_screen.x * 2.0 - 1.0, 1.0 - a_pos.y / u_screen.y * 2.0, 0.0, 1.0);
}
"#;

const FRAGMENT_SRC: &str = r#"
in vec2 v_uv;
in vec4 v_color;
uniform sampler2D u_tex;
out vec4 o_color;
void main() {
    o_color = texture(u_tex, v_uv) * v_color;
}
"#;

pub struct Renderer {
    gl: glow::Context,
    program: glow::Program,
    vao: glow::VertexArray,
    vbo: glow::Buffer,
    u_screen: Option<glow::UniformLocation>,
    textures: HashMap<u32, glow::Texture>,
    verts: Vec<f32>,
}

unsafe fn compile(gl: &glow::Context, kind: u32, src: &str) -> Result<glow::Shader, String> {
    unsafe {
        let shader = gl.create_shader(kind)?;
        gl.shader_source(shader, src);
        gl.compile_shader(shader);
        if !gl.get_shader_compile_status(shader) {
            let log = gl.get_shader_info_log(shader);
            gl.delete_shader(shader);
            return Err(format!("shader compile failed: {log}"));
        }
        Ok(shader)
    }
}

impl Renderer {
    /// # Safety
    /// `gl` must be current on this thread for the renderer's whole lifetime.
    pub unsafe fn new(gl: glow::Context, version: ShaderVersion) -> Result<Self, String> {
        unsafe {
            let vs = compile(&gl, glow::VERTEX_SHADER, &format!("{}{VERTEX_SRC}", version.header()))?;
            let fs = compile(&gl, glow::FRAGMENT_SHADER, &format!("{}{FRAGMENT_SRC}", version.header()))?;
            let program = gl.create_program()?;
            gl.attach_shader(program, vs);
            gl.attach_shader(program, fs);
            gl.bind_attrib_location(program, 0, "a_pos");
            gl.bind_attrib_location(program, 1, "a_uv");
            gl.bind_attrib_location(program, 2, "a_color");
            gl.link_program(program);
            gl.delete_shader(vs);
            gl.delete_shader(fs);
            if !gl.get_program_link_status(program) {
                return Err(format!("shader link failed: {}", gl.get_program_info_log(program)));
            }
            let u_screen = gl.get_uniform_location(program, "u_screen");
            let u_tex = gl.get_uniform_location(program, "u_tex");
            gl.use_program(Some(program));
            gl.uniform_1_i32(u_tex.as_ref(), 0);

            let vao = gl.create_vertex_array()?;
            let vbo = gl.create_buffer()?;
            gl.bind_vertex_array(Some(vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(vbo));
            let stride = (FLOATS_PER_VERTEX * 4) as i32;
            gl.enable_vertex_attrib_array(0);
            gl.vertex_attrib_pointer_f32(0, 2, glow::FLOAT, false, stride, 0);
            gl.enable_vertex_attrib_array(1);
            gl.vertex_attrib_pointer_f32(1, 2, glow::FLOAT, false, stride, 8);
            gl.enable_vertex_attrib_array(2);
            gl.vertex_attrib_pointer_f32(2, 4, glow::FLOAT, false, stride, 16);
            gl.pixel_store_i32(glow::UNPACK_ALIGNMENT, 1);

            Ok(Self { gl, program, vao, vbo, u_screen, textures: HashMap::new(), verts: Vec::new() })
        }
    }

    pub fn gl(&self) -> &glow::Context {
        &self.gl
    }

    /// Apply texture creations, partial updates and deletions from the core.
    pub fn apply(&mut self, updates: Vec<TexUpdate>) {
        let gl = &self.gl;
        for u in updates {
            unsafe {
                match u {
                    TexUpdate::Create { id, width, height, rgba, flags } => {
                        if let Some(old) = self.textures.remove(&id) {
                            gl.delete_texture(old);
                        }
                        let Ok(tex) = gl.create_texture() else { continue };
                        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                        gl.tex_image_2d(
                            glow::TEXTURE_2D,
                            0,
                            glow::RGBA8 as i32,
                            width as i32,
                            height as i32,
                            0,
                            glow::RGBA,
                            glow::UNSIGNED_BYTE,
                            glow::PixelUnpackData::Slice(Some(&rgba)),
                        );
                        set_params(gl, flags);
                        if flags.mipmap {
                            gl.generate_mipmap(glow::TEXTURE_2D);
                        }
                        self.textures.insert(id, tex);
                    }
                    TexUpdate::CreateLevels { id, width, height, format, levels, flags } => {
                        if let Some(old) = self.textures.remove(&id) {
                            gl.delete_texture(old);
                        }
                        let Ok(tex) = gl.create_texture() else { continue };
                        gl.bind_texture(glow::TEXTURE_2D, Some(tex));
                        // The file's own mip chain stands in for generated mipmaps.
                        let flags = TexFlags { mipmap: levels.len() > 1, ..flags };
                        if let Some(internal) = self.compressed_format(format) {
                            for (m, data) in levels.iter().enumerate() {
                                gl.compressed_tex_image_2d(
                                    glow::TEXTURE_2D,
                                    m as i32,
                                    internal as i32,
                                    (width >> m).max(1) as i32,
                                    (height >> m).max(1) as i32,
                                    0,
                                    data.len() as i32,
                                    data,
                                );
                            }
                            gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAX_LEVEL, levels.len() as i32 - 1);
                        } else {
                            let rgba = match decode_rgba(format, width, height, &levels[0]) {
                                Ok(v) => v,
                                Err(e) => {
                                    log::warn!("texture {id}: {e}");
                                    gl.delete_texture(tex);
                                    continue;
                                }
                            };
                            gl.tex_image_2d(
                                glow::TEXTURE_2D,
                                0,
                                glow::RGBA8 as i32,
                                width as i32,
                                height as i32,
                                0,
                                glow::RGBA,
                                glow::UNSIGNED_BYTE,
                                glow::PixelUnpackData::Slice(Some(&rgba)),
                            );
                            if flags.mipmap {
                                gl.generate_mipmap(glow::TEXTURE_2D);
                            }
                        }
                        set_params(gl, flags);
                        self.textures.insert(id, tex);
                    }
                    TexUpdate::Sub { id, x, y, width, height, rgba } => {
                        let Some(tex) = self.textures.get(&id) else { continue };
                        gl.bind_texture(glow::TEXTURE_2D, Some(*tex));
                        gl.tex_sub_image_2d(
                            glow::TEXTURE_2D,
                            0,
                            x as i32,
                            y as i32,
                            width as i32,
                            height as i32,
                            glow::RGBA,
                            glow::UNSIGNED_BYTE,
                            glow::PixelUnpackData::Slice(Some(&rgba)),
                        );
                    }
                    TexUpdate::Delete { id } => {
                        if let Some(tex) = self.textures.remove(&id) {
                            gl.delete_texture(tex);
                        }
                    }
                }
            }
        }
    }

    /// The GL internal format to upload `format` as without decoding it, if the
    /// driver takes it.
    fn compressed_format(&self, format: Format) -> Option<u32> {
        const RGBA_S3TC_DXT1: u32 = 0x83F1;
        const RGBA_S3TC_DXT5: u32 = 0x83F3;
        const RGBA_BPTC_UNORM: u32 = 0x8E8C;
        let has = |names: &[&str]| names.iter().any(|n| self.gl.supported_extensions().contains(*n));
        let s3tc = || has(&["GL_EXT_texture_compression_s3tc"]);
        match format {
            Format::Rgba8 => None,
            Format::Bc1 if s3tc() => Some(RGBA_S3TC_DXT1),
            Format::Bc3 if s3tc() => Some(RGBA_S3TC_DXT5),
            Format::Bc7 if has(&["GL_ARB_texture_compression_bptc", "GL_EXT_texture_compression_bptc"]) => {
                Some(RGBA_BPTC_UNORM)
            }
            _ => None,
        }
    }

    /// Drop every texture, e.g. before a restart creates a new core.
    pub fn clear_textures(&mut self) {
        for (_, tex) in self.textures.drain() {
            unsafe { self.gl.delete_texture(tex) };
        }
    }

    pub fn render(&mut self, width: u32, height: u32, clear: [f32; 4], cmds: &[DrawCmd]) {
        let gl = &self.gl;
        self.verts.clear();
        self.verts.reserve(cmds.len() * 6 * FLOATS_PER_VERTEX);
        for c in cmds {
            for i in [0, 1, 2, 0, 2, 3] {
                let v = &c.verts[i];
                self.verts.extend_from_slice(&[v.pos[0], v.pos[1], v.uv[0], v.uv[1]]);
                self.verts.extend_from_slice(&v.color);
            }
        }
        unsafe {
            gl.viewport(0, 0, width as i32, height as i32);
            gl.disable(glow::SCISSOR_TEST);
            gl.clear_color(clear[0], clear[1], clear[2], clear[3]);
            gl.clear(glow::COLOR_BUFFER_BIT);
            if cmds.is_empty() {
                return;
            }
            gl.enable(glow::BLEND);
            gl.blend_func_separate(glow::SRC_ALPHA, glow::ONE_MINUS_SRC_ALPHA, glow::ONE, glow::ONE_MINUS_SRC_ALPHA);
            gl.enable(glow::SCISSOR_TEST);
            gl.use_program(Some(self.program));
            gl.uniform_2_f32(self.u_screen.as_ref(), width as f32, height as f32);
            gl.bind_vertex_array(Some(self.vao));
            gl.bind_buffer(glow::ARRAY_BUFFER, Some(self.vbo));
            let bytes = std::slice::from_raw_parts(self.verts.as_ptr() as *const u8, self.verts.len() * 4);
            gl.buffer_data_u8_slice(glow::ARRAY_BUFFER, bytes, glow::STREAM_DRAW);
            gl.active_texture(glow::TEXTURE0);

            // Batch runs of quads sharing a texture and clip rectangle.
            let mut start = 0;
            while start < cmds.len() {
                let (tex, clip) = (cmds[start].tex, cmds[start].clip);
                let mut end = start + 1;
                while end < cmds.len() && cmds[end].tex == tex && cmds[end].clip == clip {
                    end += 1;
                }
                if let Some(t) = self.textures.get(&tex) {
                    let Rect { x, y, w, h } = clip;
                    if w > 0 && h > 0 {
                        gl.scissor(x, height as i32 - (y + h), w, h);
                        gl.bind_texture(glow::TEXTURE_2D, Some(*t));
                        gl.draw_arrays(glow::TRIANGLES, (start * 6) as i32, ((end - start) * 6) as i32);
                    }
                }
                start = end;
            }
        }
    }
}

unsafe fn set_params(gl: &glow::Context, flags: TexFlags) {
    unsafe {
        let wrap = if flags.clamp { glow::CLAMP_TO_EDGE } else { glow::REPEAT } as i32;
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_S, wrap);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_WRAP_T, wrap);
        let (min, mag) = if flags.nearest {
            (glow::NEAREST, glow::NEAREST)
        } else if flags.mipmap {
            (glow::LINEAR_MIPMAP_LINEAR, glow::LINEAR)
        } else {
            (glow::LINEAR, glow::LINEAR)
        };
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MIN_FILTER, min as i32);
        gl.tex_parameter_i32(glow::TEXTURE_2D, glow::TEXTURE_MAG_FILTER, mag as i32);
    }
}
