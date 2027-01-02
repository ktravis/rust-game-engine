use crate::{
    geom::{ModelVertexData, Point},
    renderer::{
        bindings::{
            create_uniform_bind_group, Bindable, DepthTextureView, UniformBindGroup, UniformBuffer,
            ViewProjectionUniforms,
        },
        instance::{InstanceDataWithNormalMatrix, ObjectData},
        shader_type::GlobalUniforms,
        state::{write_scene_draw_calls, BoundTexture, ColorTarget},
        PipelineBuilder,
    },
    transform::Transform,
};

use super::{lighting::LightsUniform, Display, Pipeline, RenderState, Texture, TextureBuilder};

pub const MAX_LIGHTS: usize = 8;

const SHADOW_MAPPING_SHADER: &'static str = /* wgsl */
    r#"
@vertex
fn vs_main(
    vertex: ModelVertexData,
    instance: InstanceDataWithNormalMatrix,
) -> @builtin(position) vec4<f32> {
    let model_transform = mat4x4<f32>(
        instance.transform_1,
        instance.transform_2,
        instance.transform_3,
        instance.transform_4,
    );
    let model = model_transform * vertex.position;
    let model_view = view_proj_uniforms.view * model;
    return view_proj_uniforms.projection * model_view;
}

@fragment
fn fs_main(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    return vec4(position.z, position.z, position.z, 1.0);
}"#;

pub struct ShadowMappingPass {
    shadow_map_pipeline: Pipeline<(ModelVertexData, InstanceDataWithNormalMatrix)>,
    shadow_map: Texture,
    shadow_map_target_views: [DepthTextureView; MAX_LIGHTS],
    pub shadow_map_debug_textures: [BoundTexture; MAX_LIGHTS],
    pub depth_bias_state: wgpu::DepthBiasState,
    last_depth_bias_state: wgpu::DepthBiasState,
    view_proj_bind_groups: [UniformBindGroup<ViewProjectionUniforms>; MAX_LIGHTS],
    indirect_command_buffer: wgpu::Buffer,
}

const CMD_BUFFER_SIZE: u64 =
    64000 * std::mem::size_of::<wgpu::util::DrawIndexedIndirectArgs>() as u64;

impl ShadowMappingPass {
    pub fn new(state: &mut RenderState, display: &Display) -> Self {
        let usage = wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING;
        let shadow_map = TextureBuilder::depth()
            .with_layers(MAX_LIGHTS as u32)
            .with_address_mode(wgpu::AddressMode::ClampToBorder)
            .with_border_color(wgpu::SamplerBorderColor::OpaqueWhite)
            .with_filter_mode(wgpu::FilterMode::Nearest)
            .with_usage(usage)
            .build(display.device(), Point::new(2048, 2048));
        let shadow_map_target_views = std::array::from_fn(|i| {
            shadow_map
                .texture
                .create_view(&wgpu::TextureViewDescriptor {
                    label: Some("shadow"),
                    format: None,
                    dimension: Some(wgpu::TextureViewDimension::D2),
                    aspect: wgpu::TextureAspect::All,
                    base_mip_level: 0,
                    mip_level_count: None,
                    base_array_layer: i as u32,
                    array_layer_count: Some(1),
                    usage: Some(usage),
                    // swizzle: wgpu::TextureComponentSwizzle::default(),
                })
                .into()
        });
        let shadow_map_debug_textures = std::array::from_fn(|i| {
            state.bind_texture(
                display,
                TextureBuilder::render_target()
                    .with_label(&format!("shadow map debug {}", i))
                    .build(display.device(), Point::new(2048, 2048)),
            )
        });
        let view_proj_bind_groups = std::array::from_fn(|_| {
            create_uniform_bind_group(display.device(), ViewProjectionUniforms::default())
        });
        let depth_bias_state = wgpu::DepthBiasState {
            constant: 1,
            slope_scale: 5.0,
            clamp: 0.0,
        };
        let indirect_command_buffer = display.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("forward pass command buffer"),
            size: CMD_BUFFER_SIZE,
            usage: wgpu::BufferUsages::INDIRECT | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            shadow_map_pipeline: Self::build_shadow_map_pipeline(display, depth_bias_state),
            shadow_map,
            shadow_map_target_views,
            depth_bias_state,
            last_depth_bias_state: Default::default(),
            shadow_map_debug_textures,
            view_proj_bind_groups,
            indirect_command_buffer,
        }
    }

    fn build_shadow_map_pipeline(
        display: &Display,
        depth_bias_state: wgpu::DepthBiasState,
    ) -> Pipeline<(ModelVertexData, InstanceDataWithNormalMatrix)> {
        let global_uniform_bgl = UniformBuffer::<GlobalUniforms>::create_layout(
            display.device(),
            "global uniform bg layout",
        );
        let view_proj_uniform_bgl = UniformBuffer::<ViewProjectionUniforms>::create_layout(
            display.device(),
            "view proj uniform bg layout",
        );
        PipelineBuilder::new("Shadow Map Render Pipeline")
            .with_cull_mode(Some(wgpu::Face::Back))
            .with_color_target_states(vec![Some(wgpu::ColorTargetState {
                format: TextureBuilder::DEFAULT_RENDER_FORMAT,
                blend: None,
                write_mask: wgpu::ColorWrites::all(),
            })])
            .with_depth_stencil_state(Some(wgpu::DepthStencilState {
                format: TextureBuilder::DEFAULT_DEPTH_FORMAT,
                depth_write_enabled: Some(true),
                depth_compare: Some(wgpu::CompareFunction::LessEqual),
                stencil: Default::default(),
                bias: depth_bias_state,
            }))
            .with_bind_group_layouts(vec![&global_uniform_bgl, &view_proj_uniform_bgl])
            .build(
                display.device(),
                &create_shader_ex!(display, {
                    name => "shadow_map",
                    src => SHADOW_MAPPING_SHADER.to_string(),
                    inputs => (ModelVertexData, InstanceDataWithNormalMatrix),
                    bind_groups => {
                        global_uniforms => UniformBuffer<GlobalUniforms>,
                        view_proj_uniforms => UniformBuffer<ViewProjectionUniforms>,
                    }
                }),
            )
    }

    pub fn shadow_map_texture(&self) -> &Texture {
        &self.shadow_map
    }

    pub fn run<T: Transform>(
        &mut self,
        state: &mut RenderState,
        display: &Display,
        lights_uniform: &LightsUniform,
        scene: &[ObjectData<T>],
        instance_buffer: &wgpu::Buffer,
    ) {
        if self.depth_bias_state != self.last_depth_bias_state {
            self.shadow_map_pipeline =
                Self::build_shadow_map_pipeline(display, self.depth_bias_state);
            self.last_depth_bias_state = self.depth_bias_state;
        }

        let count = write_scene_draw_calls(display, &self.indirect_command_buffer, scene, false);
        let command_buffers = lights_uniform.lights.iter().enumerate().map(|(i, light)| {
            self.view_proj_bind_groups[i].update(
                display.queue(),
                light.view_proj_uniforms(&lights_uniform.camera_view_frustum),
            );
            state
                .render_pass(
                    &display,
                    "Shadow Mapping Pass",
                    &[ColorTarget::from(
                        &self.shadow_map_debug_textures[i].resource.view,
                    )],
                    Some(&self.shadow_map_target_views[i]),
                    |r| {
                        r.set_pipeline(&self.shadow_map_pipeline);
                        let global_uniforms = r.render_state.global_uniforms.bind_group().clone();
                        r.set_bind_group(0, &global_uniforms, &[]);
                        r.set_bind_group(1, self.view_proj_bind_groups[i].bind_group(), &[]);
                        r.set_vertex_buffer(1, instance_buffer.slice(..));

                        r.multi_draw_indexed_indirect(&self.indirect_command_buffer, 0, count);
                    },
                )
                .command_buffer()
        });
        display.queue().submit(command_buffers);
    }
}
