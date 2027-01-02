use std::{
    collections::HashMap,
    marker::PhantomData,
    num::NonZero,
    ops::{Deref, DerefMut, Range},
};

use bytemuck::Zeroable;
use glam::{Mat4, Quat, Vec2, Vec4};
use itertools::Itertools;
use shadertype_derive::shader_uniform_data;
use wgpu::{util::DeviceExt, wgt::DrawIndexedIndirectArgs};

use super::{
    display::Display,
    instance::InstanceStorage,
    shader_type::GlobalUniforms,
    text::{RenderableFont, TextDisplayOptions},
    texture::{Texture, TextureBuilder, DEBUG_TEXTURE_DATA},
    Pipeline, PipelineBuilder,
};
use crate::{
    aabb::Aabb,
    color::Color,
    geom::{cube, quad, ModelVertexData, Point, Rect},
    renderer::{
        bindings::{
            create_uniform_bind_group, texture_bgl_entries, BindGroup, Bindable, DepthTextureView,
            MaterialGroup, TextureBindingArray, UniformBindGroup, UniformBuffer,
        },
        cube_texture::HdrLoader,
        instance::{BasicInstanceData, ObjectData},
        shader_type::{VertexInput, VertexInputs},
        ViewProjectionUniforms,
    },
    transform::Transform,
};

#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct MeshRef {
    pub base_vertex: i32,
    pub index_start: u32,
    pub index_end: u32,
}

impl MeshRef {
    pub fn indices(&self) -> Range<u32> {
        self.index_start..self.index_end
    }
}

pub type BoundTexture = BindGroup<Texture>;

#[derive(Debug, Clone)]
pub enum ColorTarget<'a> {
    TextureView(&'a wgpu::TextureView),
    WithOps {
        view: &'a wgpu::TextureView,
        ops: wgpu::Operations<wgpu::Color>,
    },
}

impl<'a> ColorTarget<'a> {
    pub const DEFAULT_OPS: wgpu::Operations<wgpu::Color> = wgpu::Operations {
        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
        store: wgpu::StoreOp::Store,
    };

    pub fn into_attachment(&self) -> wgpu::RenderPassColorAttachment<'a> {
        match self {
            ColorTarget::TextureView(view) => wgpu::RenderPassColorAttachment {
                view,
                ops: Self::DEFAULT_OPS,
                resolve_target: None,
                depth_slice: None,
            },
            ColorTarget::WithOps { view, ops } => wgpu::RenderPassColorAttachment {
                view,
                ops: ops.clone(),
                resolve_target: None,
                depth_slice: None,
            },
        }
    }

    pub fn with_ops(self, ops: wgpu::Operations<wgpu::Color>) -> Self {
        match self {
            Self::TextureView(view) => Self::WithOps { view, ops },
            Self::WithOps { view, .. } => Self::WithOps { view, ops },
        }
    }
}

impl<'a> From<&'a wgpu::TextureView> for ColorTarget<'a> {
    fn from(value: &'a wgpu::TextureView) -> Self {
        Self::TextureView(value)
    }
}

#[shader_uniform_data]
#[derive(Copy, Clone, Debug, Default, bytemuck::Zeroable, bytemuck::Pod)]
pub struct ModelData {
    pub uv_scale: Vec2,
    pub uv_offset: Vec2,
    pub tint: Vec4,
    pub transform: Mat4,
    /// only a mat3
    pub normal_matrix: Mat4,
    pub material: u32,
    #[skip]
    pub _pad: [u32; 3u32 as usize],
}

const TEXT_SHADER: &str = /* wgsl */
    r#"
struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) tex_coords: vec2<f32>,
    @location(1) screen_pos: vec2<f32>,
    @location(2) tint_color: vec4<f32>,
}

@vertex
fn vs_main(
    vertex: ModelVertexData,
    instance: BasicInstanceData,
) -> VertexOutput {
    let model_transform = mat4x4<f32>(
        instance.transform_1,
        instance.transform_2,
        instance.transform_3,
        instance.transform_4,
    );
    var out: VertexOutput;
    out.tex_coords = instance.subtexture_offset + instance.subtexture_scale * vertex.tex_coords;
    let model = model_transform * vertex.position;
    out.clip_position = projection * model;
    out.screen_pos = model.xy;
    out.tint_color = instance.tint;
    return out;
}

fn median(r: f32, g: f32, b: f32) -> f32 {
    return max(min(r, g), min(max(r, g), b));
}

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let msd = textureSample(diffuse_view, diffuse_sampler, in.tex_coords);
    let sd = median(msd.r, msd.g, msd.b);
    let w = fwidth(sd) * 0.5;
    let opacity = smoothstep(0.5 - w, 0.5 + w, sd);
    // if (opacity == 0.0) {
    //     discard;
    // }
    return vec4(in.tint_color.x, in.tint_color.y, in.tint_color.z, opacity * in.tint_color.w);
}
"#;

pub struct PartialRenderPass<'a> {
    display: &'a Display,
    encoder: wgpu::CommandEncoder,
}

impl PartialRenderPass<'_> {
    pub fn encoder(self) -> wgpu::CommandEncoder {
        self.encoder
    }

    pub fn command_buffer(self) -> wgpu::CommandBuffer {
        self.encoder.finish()
    }

    pub fn submit(self) {
        self.display.queue().submit([self.command_buffer()]);
    }
}

pub fn write_scene_draw_calls<T: Transform>(
    display: &Display,
    buffer: &wgpu::Buffer,
    scene: &[ObjectData<T>],
    draw_non_shadow_casters: bool,
) -> u32 {
    let mut draw_offset = 0;
    let mut draw_calls = 0;
    let mut n = 0;
    {
        let mut buf = display
            .queue()
            .write_buffer_with(buffer, 0, NonZero::new(buffer.size()).unwrap())
            .unwrap();

        for (mesh, group) in &scene
            .iter()
            .filter(|i| draw_non_shadow_casters || i.casts_shadow)
            .group_by(|i| &i.mesh)
        {
            let draw_call = DrawIndexedIndirectArgs {
                base_vertex: mesh.base_vertex,
                first_index: mesh.index_start,
                index_count: mesh.index_end - mesh.index_start,
                first_instance: draw_offset,
                instance_count: group.count() as u32,
            };
            draw_offset += draw_call.instance_count as u32;
            let b = bytemuck::bytes_of(&draw_call);
            buf.slice(n..n + b.len()).copy_from_slice(b);
            n += b.len();
            draw_calls += 1;
        }
    }
    draw_calls
}

pub struct RenderState {
    pub global_uniforms: UniformBindGroup<GlobalUniforms>,
    quad_mesh: MeshRef,

    instance_storage: InstanceStorage,

    texture_bind_group_layouts: HashMap<wgpu::TextureFormat, wgpu::BindGroupLayout>,
    default_texture: BoundTexture,
    // debug_texture: BoundTexture,
    scene_verts: Vec<ModelVertexData>,
    scene_indices: Vec<u16>,
    scene_vertex_buffer: Option<wgpu::Buffer>,
    scene_index_buffer: Option<wgpu::Buffer>,

    default_pipeline: Pipeline<ModelVertexData>,
    text_pipeline: Pipeline<(ModelVertexData, BasicInstanceData)>,
    wireframe_pipeline: Pipeline<ModelVertexData>,
    wireframe_cube_vertex_buffer: wgpu::Buffer,
    wireframe_cube_index_buffer: wgpu::Buffer,

    textures: Vec<Texture>,
    texture_array: Option<wgpu::BindGroup>,

    pub hdr_loader: HdrLoader,
}

pub type TextureArray<'a> = TextureBindingArray<'a, 128>;

impl RenderState {
    const MAX_COLOR_ATTACHMENTS: usize = 8;

    pub fn new(display: &Display) -> Self {
        let device = display.device();

        let global_uniforms = create_uniform_bind_group(device, GlobalUniforms::zeroed());
        let instance_storage = InstanceStorage::new(display, 1024);

        let main_texture_bgl = MaterialGroup::create_layout(device, "main texture");
        let view_proj_uniform_bgl = UniformBuffer::<ViewProjectionUniforms>::create_layout(
            device,
            "view proj uniform bg layout",
        );
        let default_pipeline = PipelineBuilder::new("default pipeline")
            .with_bind_group_layouts(vec![&main_texture_bgl, &view_proj_uniform_bgl])
            .with_immediate_size(std::mem::size_of::<ModelData>() as u32)
            .build(
                display.device(),
                &create_shader_ex!(display, {
                    name => "default",
                    src => /* wgsl */ r#"
                        var<immediate> model_data: ModelData;

                        struct VertexOutput {
                            @builtin(position) clip_position: vec4<f32>,
                            @location(0) tex_coords: vec2<f32>,
                        }

                        @vertex
                        fn vs_main(
                            vertex: ModelVertexData,
                        ) -> VertexOutput {
                            let model = model_data.transform * vertex.position;
                            var out: VertexOutput;
                            out.tex_coords = model_data.uv_offset + model_data.uv_scale * vertex.tex_coords;
                            out.clip_position = projection * model;
                            return out;
                        }

                        @fragment
                        fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
                            return model_data.tint * textureSample(diffuse_view, diffuse_sampler, in.tex_coords);
                        }
                        "#.to_string(),
                    inputs => ModelVertexData,
                    defs => [ModelData],
                    bind_groups => {
                        diffuse => MaterialGroup,
                        projection => UniformBuffer<Mat4>,
                    }
                }),
            );
        let text_pipeline = PipelineBuilder::new("Text Render Pipeline")
            .with_bind_group_layouts(vec![&main_texture_bgl, &view_proj_uniform_bgl])
            .build(
                display.device(),
                &create_shader_ex!(display, {
                    name => "text",
                    src => TEXT_SHADER.to_string(),
                    inputs => (ModelVertexData, BasicInstanceData),
                    bind_groups => {
                        diffuse => MaterialGroup,
                        projection => UniformBuffer<Mat4>,
                    }
                }),
            );
        let wireframe_pipeline = create_wireframe_pipeline(display);
        let wireframe_cube_vertex_buffer =
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("wireframe cube vertices"),
                usage: wgpu::BufferUsages::VERTEX,
                contents: bytemuck::cast_slice(&cube::VERTICES[0..12]),
            });
        let wireframe_cube_index_buffer =
            device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("wireframe cube indices"),
                usage: wgpu::BufferUsages::INDEX,
                contents: bytemuck::cast_slice(cube::WIREFRAME_INDICES),
            });

        let mut scene_verts = vec![];
        let mut scene_indices = vec![];
        let quad_mesh = MeshRef {
            base_vertex: 0,
            index_start: 0,
            index_end: quad::INDICES.len() as u32,
        };
        scene_verts.extend_from_slice(&quad::verts(0., 0., 1., 1., (0., 0.), (1., 1.)));
        scene_indices.extend_from_slice(&quad::INDICES);

        let mut textures = vec![];

        /* let debug_texture = */
        {
            let t = TextureBuilder::default()
                .with_label("debug_texture")
                .with_address_mode(wgpu::AddressMode::Repeat)
                .from_raw_bytes(
                    display.device(),
                    display.queue(),
                    &DEBUG_TEXTURE_DATA,
                    Point::new(2, 2),
                );
            let bgl = display
                .device()
                .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some(&format!("texture({:?})", t.format())),
                    entries: &texture_bgl_entries(t.format()),
                });
            textures.push(t.clone());
            BoundTexture::for_texture(display.device(), &bgl, t)
        };
        let default_texture = {
            let t = TextureBuilder::default()
                .with_label("default_texture")
                .with_address_mode(wgpu::AddressMode::Repeat)
                .from_raw_bytes(
                    display.device(),
                    display.queue(),
                    &[255, 255, 255, 255],
                    Point::new(1, 1),
                );
            let bgl = display
                .device()
                .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some(&format!("texture({:?})", t.format())),
                    entries: &texture_bgl_entries(t.format()),
                });
            textures.push(t.clone());
            BoundTexture::for_texture(display.device(), &bgl, t)
        };

        let hdr_loader = HdrLoader::new(display);

        Self {
            global_uniforms,
            instance_storage,
            texture_bind_group_layouts: Default::default(),
            quad_mesh,
            scene_verts,
            scene_indices,
            scene_vertex_buffer: None,
            scene_index_buffer: None,
            default_pipeline,
            text_pipeline,
            wireframe_pipeline,
            wireframe_cube_vertex_buffer,
            wireframe_cube_index_buffer,
            default_texture,
            // debug_texture,
            textures,
            texture_array: None,
            hdr_loader,
        }
    }

    pub fn quad_mesh(&self) -> MeshRef {
        self.quad_mesh
    }

    pub fn per_frame_update(&mut self, display: &Display, time: f32) {
        self.global_uniforms.update(
            display.queue(),
            GlobalUniforms {
                time,
                // XXX: should this be divided by render scale?
                screen_size: display.size_pixels().as_vec2(), // / RENDER_SCALE,
                ..Zeroable::zeroed()
            },
        );
    }

    #[must_use]
    pub fn render_pass<'a>(
        &mut self,
        display: &'a Display,
        name: &str,
        // TODO: this could be a tuple of typed TextureView's instead, which would allow them to be
        // different formats with validation on pass outputs?
        color_targets: &[ColorTarget<'_>],
        depth_target: Option<&DepthTextureView>,
        pass: impl FnOnce(&mut RenderPass<'_, '_>),
    ) -> PartialRenderPass<'a> {
        self.instance_storage.clear();
        if color_targets.len() > Self::MAX_COLOR_ATTACHMENTS {
            panic!(
                "too many color targets ({} > {})",
                color_targets.len(),
                Self::MAX_COLOR_ATTACHMENTS
            );
        }

        let mut encoder =
            display
                .device()
                .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                    label: Some(&format!("Render Pass Encoder({name})")),
                });
        {
            let color_attachments = color_targets
                .into_iter()
                .map(|ct| Some(ct.into_attachment()))
                .collect::<Vec<_>>();
            let raw_pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some(name),
                color_attachments: &color_attachments[..],
                depth_stencil_attachment: depth_target.map(|target| {
                    wgpu::RenderPassDepthStencilAttachment {
                        view: target.raw(),
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(1.0),
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }
                }),
                ..Default::default()
            });
            let mut render_pass = RenderPass::new(self, display, raw_pass);
            pass(&mut render_pass);
        }
        PartialRenderPass { display, encoder }
    }

    pub fn default_texture_bind_group(&self) -> &wgpu::BindGroup {
        self.default_texture.bind_group()
    }

    pub fn add_texture(&mut self, t: Texture) -> u32 {
        if self.textures.len() > 0 {
            assert_eq!(self.textures[0].format(), t.format());
        }
        self.textures.push(t);
        (self.textures.len() - 1) as u32
    }

    // TODO: I think this could instead be recomputed whenever the array of textures changes?
    pub fn upload_textures(&mut self, display: &Display) {
        assert_eq!(self.texture_array, None, "texture array already bound");
        assert!(self.textures.len() > 0, "no added textures to commit");
        let ta = BindGroup::new(
            display.device(),
            TextureArray::<'_>::new(&self.textures, &self.default_texture.resource),
        );
        self.texture_array = Some(ta.bind_group().clone());
    }

    pub fn texture_array_bind_group(&self) -> &wgpu::BindGroup {
        self.texture_array
            .as_ref()
            .expect("texture array bindgroup not created")
    }

    pub fn bind_texture(&mut self, display: &Display, t: Texture) -> BoundTexture {
        let bgl = self
            .texture_bind_group_layouts
            .entry(t.format())
            .or_insert_with(|| {
                display
                    .device()
                    .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                        label: Some(&format!("texture({:?})", t.format())),
                        entries: &texture_bgl_entries(t.format()),
                    })
            });
        BoundTexture::for_texture(display.device(), bgl, t)
    }

    pub fn add_mesh_data(&mut self, vertices: &[ModelVertexData], indices: &[u16]) -> MeshRef {
        assert!(
            self.scene_vertex_buffer.is_none() && self.scene_index_buffer.is_none(),
            "scene mesh buffers already initialized"
        );
        let r = MeshRef {
            base_vertex: self.scene_verts.len() as i32,
            index_start: self.scene_indices.len() as u32,
            index_end: (self.scene_indices.len() + indices.len()) as u32,
        };
        self.scene_verts.extend_from_slice(&vertices);
        self.scene_indices.extend_from_slice(&indices);
        r
    }

    pub fn upload_meshes(&mut self, display: &Display) {
        assert!(
            self.scene_vertex_buffer.is_none(),
            "scene vertex buffer already initialized"
        );
        self.scene_vertex_buffer = Some(display.device().create_buffer_init(
            &wgpu::util::BufferInitDescriptor {
                label: Some("Vertex Buffer"),
                contents: bytemuck::cast_slice(&self.scene_verts),
                usage: wgpu::BufferUsages::VERTEX,
            },
        ));
        assert!(
            self.scene_index_buffer.is_none(),
            "scene index buffer already initialized"
        );
        self.scene_index_buffer = Some(display.device().create_buffer_init(
            &wgpu::util::BufferInitDescriptor {
                label: Some("Index Buffer"),
                contents: bytemuck::cast_slice(&self.scene_indices),
                usage: wgpu::BufferUsages::INDEX,
            },
        ));
    }
}

pub struct RenderPass<'a, 'p> {
    pub render_state: &'a mut RenderState,
    display: &'p Display,
    raw_pass: wgpu::RenderPass<'p>,
}

impl<'a, 'p> Deref for RenderPass<'a, 'p> {
    type Target = wgpu::RenderPass<'p>;

    fn deref(&self) -> &Self::Target {
        &self.raw_pass
    }
}

impl<'a, 'p> DerefMut for RenderPass<'a, 'p> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.raw_pass
    }
}

impl<'a, 'p> RenderPass<'a, 'p> {
    fn new(
        render_state: &'a mut RenderState,
        display: &'p Display,
        mut raw_pass: wgpu::RenderPass<'p>,
    ) -> Self {
        raw_pass.set_vertex_buffer(
            0,
            render_state.scene_vertex_buffer.as_ref().unwrap().slice(..),
        );
        raw_pass.set_index_buffer(
            render_state.scene_index_buffer.as_ref().unwrap().slice(..),
            wgpu::IndexFormat::Uint16,
        );
        Self {
            display,
            render_state,
            raw_pass,
        }
    }

    pub fn draw_scene_mesh(&mut self, mesh: MeshRef, instances: Range<u32>) {
        self.raw_pass
            .draw_indexed(mesh.indices(), mesh.base_vertex, instances);
    }

    pub fn set_pipeline<V: VertexInputs>(&mut self, pipeline: &Pipeline<V>) {
        self.raw_pass.set_pipeline(pipeline.raw());
    }

    #[inline]
    pub fn draw_quad<'b>(
        &mut self,
        texture: impl Into<Option<&'b wgpu::BindGroup>>,
        transform: impl Transform,
        c: Color,
        subtexture: Rect,
    ) {
        let texture = texture
            .into()
            .unwrap_or(self.render_state.default_texture_bind_group());
        let transform = transform.as_mat4();
        let mesh = self.render_state.quad_mesh;
        self.raw_pass
            .set_pipeline(self.render_state.default_pipeline.raw());
        self.raw_pass.set_bind_group(0, texture, &[]);
        self.raw_pass.set_immediates(
            0,
            bytemuck::bytes_of(&ModelData {
                uv_scale: subtexture.dim,
                uv_offset: subtexture.pos,
                tint: c.into(),
                transform,
                normal_matrix: Mat4::IDENTITY,
                material: 1, // default_texture
                ..Zeroable::zeroed()
            }),
        );
        self.draw_scene_mesh(mesh, 0..1);
    }

    #[inline]
    pub fn draw_text(
        &mut self,
        font: &RenderableFont,
        s: impl AsRef<str>,
        transform: impl Transform,
        opts: TextDisplayOptions,
    ) {
        self.raw_pass
            .set_bind_group(0, font.texture().bind_group(), &[]);
        let m = transform.as_mat4();
        let p = &self.render_state.text_pipeline.clone();
        let mut batch = self.draw_instanced_scene(self.render_state.quad_mesh, p);
        for glyph_data in font.layout_text(s.as_ref(), opts.layout) {
            let transform = m * Mat4::from_scale_rotation_translation(
                glyph_data.bounds.dim.extend(1.0),
                Quat::IDENTITY,
                glyph_data.bounds.pos.extend(0.0),
            );
            batch.add(&BasicInstanceData {
                subtexture: glyph_data.subtexture,
                tint: opts.color,
                transform,
                ..Default::default()
            });
        }
    }

    #[inline]
    pub fn draw_aabb(&mut self, aabb: Aabb, projection: &wgpu::BindGroup, color: Color) {
        self.draw_wireframe_cube(aabb.as_transform3d(), projection, color);
    }

    pub fn draw_wireframe_cube(
        &mut self,
        transform: impl Transform,
        projection: &wgpu::BindGroup,
        color: Color,
    ) {
        self.raw_pass
            .set_pipeline(self.render_state.wireframe_pipeline.raw());
        self.raw_pass.set_bind_group(0, projection, &[]);
        self.raw_pass.set_immediates(
            0,
            bytemuck::bytes_of(&ModelData {
                tint: color.into(),
                transform: transform.as_mat4(),
                normal_matrix: Mat4::IDENTITY,
                material: 1,
                ..Zeroable::zeroed()
            }),
        );
        self.raw_pass
            .set_vertex_buffer(0, self.render_state.wireframe_cube_vertex_buffer.slice(..));
        self.raw_pass.set_index_buffer(
            self.render_state.wireframe_cube_index_buffer.slice(..),
            wgpu::IndexFormat::Uint16,
        );
        self.raw_pass
            .draw_indexed(0..(cube::WIREFRAME_INDICES.len() as u32), 0, 0..1);
    }

    // TODO: we could require I: InstanceInput or something and have that set step mode?
    // TODO: this doesn't really *need* to set the pipeline, it's mostly enforcing that V and I are
    // all aligned. Could potentially build the pipeline into the render_pass creation, so that
    // it's typed from the start (and then only something with (V, I: InstanceInput) would even
    // implement the instanced drawing functions
    pub fn draw_instanced_scene<'r, V: VertexInput, I: VertexInput>(
        &'r mut self,
        mesh: MeshRef,
        // TODO: split the association of the pipeline out into another wrapper method on
        // RenderPass (maybe ::use_pipeline)?
        pipeline: &Pipeline<(V, I)>,
    ) -> Batcher<'r, 'p, I> {
        self.raw_pass.set_pipeline(pipeline.raw());
        Batcher {
            display: self.display,
            render_pass: &mut self.raw_pass,
            instance_storage: &mut self.render_state.instance_storage,
            base_vertex: mesh.base_vertex,
            mesh_indices: mesh.indices(),
            _marker: PhantomData,
        }
    }
}

pub struct Batcher<'r, 'y: 'r, I: VertexInput> {
    display: &'y Display,
    instance_storage: &'r mut InstanceStorage,
    render_pass: &'r mut wgpu::RenderPass<'y>,
    base_vertex: i32,
    mesh_indices: Range<u32>,
    _marker: PhantomData<I>,
}

impl<'r, 'y: 'r, I: VertexInput> Batcher<'r, 'y, I> {
    pub fn add(&mut self, instance: &I) {
        self.instance_storage.add(instance);
    }

    fn flush(&mut self) {
        let buf = self.instance_storage.update_buffer(self.display).clone();
        // NOTE: this has to be done once we know the size of the buffer
        self.render_pass.set_vertex_buffer(1, buf.slice(..));
        let draw_range = self.instance_storage.draw_range.clone();
        // move draw range cursor to the end
        self.instance_storage.draw_range.start = draw_range.end;
        self.render_pass
            .draw_indexed(self.mesh_indices.clone(), self.base_vertex, draw_range);
    }
}

impl<'r, 'y: 'r, I: VertexInput> Drop for Batcher<'r, 'y, I> {
    fn drop(&mut self) {
        self.flush();
    }
}

fn create_wireframe_pipeline(display: &Display) -> Pipeline<ModelVertexData> {
    let is_hdr = true;
    let render_format = if is_hdr {
        TextureBuilder::HDR_RENDER_FORMAT
    } else {
        TextureBuilder::DEFAULT_RENDER_FORMAT
    };
    let device = display.device();
    let bgl = UniformBuffer::<ViewProjectionUniforms>::create_layout(
        device,
        "view proj uniform bg layout",
    );
    let shader = create_shader_ex!(display, {
        name => "default",
        src => /* wgsl */ r#"
        var<immediate> model_data: ModelData;

        struct VertexOutput {
            @builtin(position) clip_position: vec4<f32>,
        }

        @vertex
        fn vs_main(
            vertex: ModelVertexData,
        ) -> VertexOutput {
            let model = model_data.transform * vertex.position;
            var out: VertexOutput;
            out.clip_position = view_proj_uniforms.projection * view_proj_uniforms.view * model;
            return out;
        }

        @fragment
        fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
            return model_data.tint;
        }
        "#.to_string(),
        inputs => ModelVertexData,
        defs => [ModelData],
        bind_groups => {
            view_proj_uniforms => UniformBuffer<ViewProjectionUniforms>,
        }
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("wireframe pipeline layout"),
        bind_group_layouts: &[Some(&bgl)],
        immediate_size: std::mem::size_of::<ModelData>() as u32,
    });
    let vertex_buffer_layouts = ModelVertexData::vertex_buffer_layouts();
    let raw = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("wireframe pipeline"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            buffers: &vertex_buffer_layouts
                .iter()
                .map(|b| Some(b.to_wgpu()))
                .collect::<Vec<_>>(),
            compilation_options: Default::default(),
        },
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            targets: &[Some(wgpu::ColorTargetState {
                format: render_format,
                blend: Some(PipelineBuilder::DEFAULT_BLEND),
                write_mask: wgpu::ColorWrites::ALL,
            })],
            compilation_options: Default::default(),
        }),
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::LineList,
            strip_index_format: None,
            front_face: wgpu::FrontFace::Cw,
            cull_mode: None,
            polygon_mode: wgpu::PolygonMode::Fill,
            // Requires Features::DEPTH_CLIP_CONTROL
            unclipped_depth: true,
            // Requires Features::CONSERVATIVE_RASTERIZATION
            conservative: false,
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: TextureBuilder::DEFAULT_DEPTH_FORMAT,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::LessEqual),
            stencil: Default::default(),
            bias: wgpu::DepthBiasState {
                ..Default::default()
            },
        }),
        multisample: wgpu::MultisampleState {
            count: 1,
            mask: !0,
            alpha_to_coverage_enabled: false,
        },
        multiview_mask: None,
        cache: None,
    });
    // self.state.add_pipeline(self.key, pipeline)
    Pipeline::from(raw)
}
