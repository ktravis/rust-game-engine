use glam::Vec3;

use crate::{
    create_shader_ex, define_bind_group,
    geom::{ModelVertexData, Point},
    renderer::{
        bindings::{
            create_uniform_bind_group, BindGroup, Bindable, ComparisonSampler, DepthBuffer,
            DepthTextureArrayView, DepthTextureView, MaterialGroup, TextureBindingArray,
            TextureSampler, UniformBindGroup, UniformBuffer,
        },
        cube_texture::EnvironmentMapGroup,
        instance::{InstanceDataWithNormalMatrix, ObjectData},
        shader_type::GlobalUniforms,
        state::{write_scene_draw_calls, ColorTarget, TextureArray},
    },
    transform::Transform,
};

use super::{
    bindings::ViewProjectionUniforms, lighting::LightsUniform, Display, Pipeline, PipelineBuilder,
    RenderState, TextureBuilder,
};

const DEPTH_ONLY_SHADER: &'static str = /* wgsl */
    r#"
struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
}

@vertex
fn vs_main(
    vertex: ModelVertexData,
    instance: InstanceDataWithNormalMatrix,
) -> VertexOutput {
    let model_transform = mat4x4<f32>(
        instance.transform_1,
        instance.transform_2,
        instance.transform_3,
        instance.transform_4,
    );
    let model_view = (view_proj_uniforms.view * model_transform);
    let model_view_pos = model_view * vertex.position;
    var out: VertexOutput;
    out.clip_position = view_proj_uniforms.projection * model_view_pos;
    return out;
}

@fragment
fn fs_main(in: VertexOutput) { }"#;

const FORWARD_LIGHTING_SHADER: &'static str = /* wgsl */
    r#"
struct VertexOutput {
    @builtin(position) clip_position: vec4<f32>,
    @location(0) tex_coords: vec2<f32>,
    @location(1) view_pos: vec4<f32>,
    @location(2) world_space_normal: vec3<f32>,
    @location(3) tint_color: vec4<f32>,
    @location(4) world_pos: vec4<f32>,
    @location(5) @interpolate(flat) material: u32,
    @location(6) @interpolate(flat) texture: u32,
}

@vertex
fn vs_main(
    vertex: ModelVertexData,
    instance: InstanceDataWithNormalMatrix,
) -> VertexOutput {
    let model_transform = mat4x4<f32>(
        instance.transform_1,
        instance.transform_2,
        instance.transform_3,
        instance.transform_4,
    );
    let normal_matrix = mat3x3<f32>(
        instance.normal_matrix_1,
        instance.normal_matrix_2,
        instance.normal_matrix_3,
    );
    var out: VertexOutput;
    out.tex_coords = instance.subtexture_offset + instance.subtexture_scale * vertex.tex_coords;
    let model_view = (view_proj_uniforms.view * model_transform);
    let model_view_pos = model_view * vertex.position;
    out.clip_position = view_proj_uniforms.projection * model_view_pos;
    out.world_space_normal = normalize(normal_matrix * vertex.normal);
    out.view_pos = model_view_pos;
    out.tint_color = instance.tint * vertex.color;
    out.world_pos = model_transform * vertex.position;
    out.material = instance.material;
    out.texture = instance.texture;
    return out;
}

struct ShadeInfo {
    surface_color: vec3<f32>,
    tex_color: vec4<f32>,
    shinyness: f32,
    specular_strength: f32,
    normal: vec3<f32>,
    view_dir: vec3<f32>,
    light_dir: vec3<f32>,
};


fn attenuate(lightDistance: f32, range: f32) -> f32 {
    let inverseSquare = 1.0 / max(pow(lightDistance, 2), 0.0001);
    let window = pow(1.0 - pow(clamp(lightDistance / range, 0.0, 1.0), 4), 2);
    let attenuation = inverseSquare * window;
    return attenuation;
}

fn specular(shadeInfo: ShadeInfo) -> f32 {
    let halfwayDir = normalize(shadeInfo.light_dir + shadeInfo.view_dir);
    let NdotH = max(dot(shadeInfo.normal, halfwayDir), 0);
    let m = mix(2.0, 128.0, shadeInfo.shinyness);
    let spec = pow(NdotH, m);
    return spec;
}

fn lightFragment(light: vec4<f32>, shadeInfo: ShadeInfo, attenuation: f32) -> vec3<f32> {
    let d = max(dot(shadeInfo.normal, shadeInfo.light_dir), 0);
    // let intensity = light.intensity * light.intensityFactor / 683.0; // convert from physical units
    let intensity = light.a * 100.0;
    let radiance = light.rgb * attenuation * intensity;
    let diffuse = shadeInfo.surface_color * radiance * d;
    let specularFactor = specular(shadeInfo);
    let specularColor = specularFactor * radiance * shadeInfo.specular_strength;
    return diffuse + specularColor;
}

const PI: f32 = 3.14159265359;

@fragment
fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
    let shadowTexelSize = 1.0 / f32(textureDimensions(lighting_group_shadow_maps_view).x);

    var shadeInfo = ShadeInfo();
    // TODO: material color
    shadeInfo.tex_color = textureSample(texture_array_views[in.texture], texture_array_samplers[in.texture], in.tex_coords);
    shadeInfo.surface_color = (in.tint_color * shadeInfo.tex_color).rgb;
    // TODO: pull from material texture
    let roughness = 0.2;
    shadeInfo.shinyness = 1.0 - roughness;
    shadeInfo.specular_strength = pow(shadeInfo.shinyness, 2.0) * 2.0;
    shadeInfo.normal = normalize(in.world_space_normal);
    shadeInfo.view_dir = normalize(view_proj_uniforms.camera_pos - in.world_pos.xyz);

    // unlit
    if (in.material == 1) {
        return in.tint_color * shadeInfo.tex_color;
    }

    let world_space_normal = normalize(in.world_space_normal);

    let ao = textureSample(occlusion_map_view, occlusion_map_sampler, in.clip_position.xy / global_uniforms.screen_size).r;
    let ambient_light = ao * lighting_group_lights.ambient_color.rgb;
    let ambient_color = ambient_light * shadeInfo.tex_color.rgb;

    var radiance = ambient_color;

    // TODO: sort lights and add counts of each type to uniform, loop without branching

    for (var i = 0u; i < lighting_group_lights.count; i++) {
        var visibility = 1.0;
        var attenuation = 1.0;
        var occlusion = 0.0;

        let light = lighting_group_lights.items[i];

        if light.kind == 0 { // directional
            shadeInfo.light_dir = -light.direction;
        } else if light.kind == 1 { // spot light
            // Direction of the light (from the fragment to the light)
            let light_dir = light.position - in.world_pos.xyz;
            let light_distance = length(light_dir);
            let L = light_dir / light_distance;
            shadeInfo.light_dir = L;

            let light_to_fragment = -light_dir / light_distance;
            let spot_factor = dot(light_to_fragment, light.direction);
            if spot_factor > light.radius && light_distance < light.reach {
                visibility = (1.0 - (1.0 - spot_factor) * 1.0 / (1.0 - light.radius));
            } else {
                visibility = 0.0;
                continue;
            }

            // spot + point
            attenuation = attenuate(light_distance, light.reach);
        } else if light.kind == 2 {
            // Direction of the light (from the fragment to the light)
            let light_dir = light.position - in.world_pos.xyz;
            let light_distance = length(light_dir);
            let L = light_dir / light_distance;
            shadeInfo.light_dir = L;

            // spot + point
            attenuation = attenuate(light_distance, light.reach);
        }

        if light.kind != 2 {
            // Cosine of the angle between the normal and the light direction,
            // clamped above 0
            //  - light is at the vertical of the triangle -> 1
            //  - light is perpendicular to the triangle -> 0
            //  - light is behind the triangle -> 0
            let cos_theta = clamp(dot(world_space_normal, shadeInfo.light_dir), 0.0, 1.0);
            var bias = lighting_group_lights.shadow_bias_factor * tan(acos(cos_theta));
            bias = clamp(bias, lighting_group_lights.shadow_bias_minimum, 1.0);

            // The fragment position in coordinates relative to the light's perspective
            let shadow_pos = light.view_proj * in.world_pos;

            let flip_correction = vec2<f32>(0.5, -0.5);
            let proj_correction = 1.0 / shadow_pos.w;

            let shadow_map_coord = shadow_pos.xy * flip_correction * proj_correction + vec2<f32>(0.5, 0.5);

            var weight = 0.0;
            let half_n = lighting_group_lights.shadow_blur_half_kernel_size;
            for (var x = -half_n; x <= half_n; x++) {
                for (var y = -half_n; y <= half_n; y++) {
                    let blur_offset = vec2(f32(x), f32(y)) * shadowTexelSize;
                    let s = textureSampleCompare(
                        lighting_group_shadow_maps_view,
                        lighting_group_shadow_maps_sampler,
                        shadow_map_coord.xy + blur_offset,
                        i,
                        shadow_pos.z / shadow_pos.w - bias,
                    );
                    occlusion += 1.0 - s;
                    weight += 1.0;
                }
            }
            occlusion /= weight;
        }

        visibility = clamp(visibility - occlusion, 0.0, 1.0);

        radiance += lightFragment(light.color, shadeInfo, visibility * attenuation * (1.0 - occlusion));
    }

    let eyeCoords = in.view_pos.xyz;
    let fog_amount = clamp(1.0 - exp2(-pow(eyeCoords.z * lighting_group_lights.fog_density, 2.0) * 1.442695), 0.0, 1.0);
    let final_color = mix(radiance.xyz, lighting_group_lights.fog_color, fog_amount);
    return vec4(final_color, shadeInfo.tex_color.a * in.tint_color.a);
}"#;

define_bind_group! {
    pub LightingGroup {
        pub lights: UniformBuffer<LightsUniform>,
        pub shadow_maps_view: DepthTextureArrayView,
        pub shadow_maps_sampler: ComparisonSampler,
        pub skybox_color: UniformBuffer<Vec3>,
    }
}

impl LightingGroup {
    pub fn debug_ui(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        ui.label("Shadows");
        let lights_uniform = &mut self.lights;
        ui.label("Bias min");
        ui.add(egui::Slider::new(
            &mut lights_uniform.shadow_bias_minimum,
            -5.0..=5.0,
        ));
        ui.label("Bias factor");
        ui.add(egui::Slider::new(
            &mut lights_uniform.shadow_bias_factor,
            -0.1..=0.1,
        ));
        ui.label("Blur factor");
        ui.add(egui::Slider::new(
            &mut lights_uniform.shadow_blur_half_kernel_size,
            0..=10,
        ));

        ui.separator();
        ui.label("Fog");
        {
            let mut c = egui::Rgba::from_rgb(
                lights_uniform.fog_color.r,
                lights_uniform.fog_color.g,
                lights_uniform.fog_color.b,
            );
            ui.horizontal(|ui| {
                ui.label("Fog color");
                egui::color_picker::color_edit_button_rgba(
                    ui,
                    &mut c,
                    egui::color_picker::Alpha::OnlyBlend,
                );
                ui.label("Fog density");
                ui.add(
                    egui::Slider::new(&mut lights_uniform.fog_density, 0.0..=1.0)
                        .logarithmic(true)
                        .smallest_positive(0.0005),
                );
            });
            lights_uniform.fog_color = c.into();
        }

        ui.separator();
        ui.label("Lights");
        {
            let mut c = egui::Rgba::from_rgba_premultiplied(
                lights_uniform.ambient_color.r,
                lights_uniform.ambient_color.g,
                lights_uniform.ambient_color.b,
                lights_uniform.ambient_color.a,
            );
            ui.horizontal(|ui| {
                ui.label("Ambient Light");
                egui::color_picker::color_edit_button_rgba(
                    ui,
                    &mut c,
                    egui::color_picker::Alpha::OnlyBlend,
                );
            });
            lights_uniform.ambient_color = c.into();
        }
    }
}

// TODO: factor out lighting_group?
pub struct ForwardGeometryPass {
    pipeline: Pipeline<(ModelVertexData, InstanceDataWithNormalMatrix)>,
    depth_only_pipeline: Pipeline<(ModelVertexData, InstanceDataWithNormalMatrix)>,
    skybox_pipeline: Pipeline<ModelVertexData>,
    // pub color_target: BoundTexture,
    depth_target_texture: wgpu::Texture,
    pub depth_target_view: DepthTextureView,
    pub depth_target_sampler: TextureSampler,
    pub lighting_group: BindGroup<LightingGroup>,
    view_proj_bind_group: UniformBindGroup<ViewProjectionUniforms>,
    indirect_command_buffer: wgpu::Buffer,
}

const CMD_BUFFER_SIZE: u64 =
    64000 * std::mem::size_of::<wgpu::util::DrawIndexedIndirectArgs>() as u64;

impl ForwardGeometryPass {
    pub fn new(
        state: &mut RenderState,
        display: &Display,
        size: Point<u32>,
        color_target_format: wgpu::TextureFormat,
        shadow_maps_view: wgpu::TextureView,
        shadow_maps_sampler: wgpu::Sampler,
    ) -> Self {
        // let color_target = TextureBuilder::hdr_render_target()
        //     .with_label("color_target")
        //     .with_usage(TextureUsages::RENDER_ATTACHMENT | TextureUsages::TEXTURE_BINDING)
        //     .build(display.device(), size);
        let depth_target = TextureBuilder::depth()
            .with_address_mode(wgpu::AddressMode::ClampToBorder)
            .with_border_color(wgpu::SamplerBorderColor::OpaqueWhite)
            .with_compare_func(None)
            .with_usage(
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            )
            .build(display.device(), size);
        let depth_stencil_state = Some(wgpu::DepthStencilState {
            format: depth_target.format(),
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::LessEqual),
            stencil: Default::default(),
            bias: Default::default(),
        });
        let global_uniform_bgl =
            UniformBuffer::<GlobalUniforms>::create_layout(display.device(), "global uniforms");
        let view_proj_uniform_bgl = UniformBuffer::<ViewProjectionUniforms>::create_layout(
            display.device(),
            "view proj uniform bg layout",
        );
        let depth_only_pipeline = PipelineBuilder::new("Forward Rendering (Depth Prepass)")
            .with_color_target_states(vec![])
            .with_depth_stencil_state(depth_stencil_state.clone())
            .with_bind_group_layouts(vec![&view_proj_uniform_bgl])
            .build(
                display.device(),
                &create_shader_ex!(display, {
                    name => "depth_only",
                    src => DEPTH_ONLY_SHADER.to_string(),
                    inputs => (ModelVertexData, InstanceDataWithNormalMatrix),
                    bind_groups => {
                        view_proj_uniforms => UniformBuffer<ViewProjectionUniforms>,
                    }
                }),
            );
        let occlusion_map_layout = MaterialGroup::create_layout(display.device(), "occlusion map");
        let lighting_group = BindGroup::new(
            display.device(),
            LightingGroup {
                lights: UniformBuffer::new(display.device(), LightsUniform::default()),
                shadow_maps_view: shadow_maps_view.into(),
                shadow_maps_sampler: shadow_maps_sampler.into(),
                skybox_color: UniformBuffer::new(display.device(), Vec3::new(0.4, 0.4, 0.6)),
            },
        );
        let skybox_pipeline = PipelineBuilder::new("Skybox")
            .with_color_target_states(vec![Some(wgpu::ColorTargetState {
                format: color_target_format,
                blend: Some(PipelineBuilder::DEFAULT_BLEND),
                write_mask: wgpu::ColorWrites::ALL,
            })])
                .with_cull_mode(None)
            .with_depth_stencil_state(None)
            .with_bind_group_layouts(vec![&view_proj_uniform_bgl, &EnvironmentMapGroup::create_layout(display.device(), "env map group layout")])
            .build(
                display.device(),
                &create_shader_ex!(display, {
                    name => "skybox",
                    src => /* wgsl */ r#"
                        struct VertexOutput {
                            @builtin(position) frag_position: vec4<f32>,
                            @location(0) clip_position: vec4<f32>,
                        }

                        @vertex
                        fn vs_main(
                            @builtin(vertex_index) id: u32,
                        ) -> VertexOutput {
                            let uv = vec2<f32>(vec2<u32>(
                                id & 1u,
                                (id >> 1u) & 1u,
                            ));
                            var out: VertexOutput;
                            out.clip_position = vec4(uv * 4.0 - 1.0, 1.0, 1.0);
                            out.frag_position = vec4(uv * 4.0 - 1.0, 1.0, 1.0);
                            return out;
                        }

                        @fragment
                        fn fs_main(in: VertexOutput) -> @location(0) vec4<f32> {
                            let view_pos_homogeneous = view_proj_uniforms.inverse_projection * in.clip_position;
                            let view_ray_direction = view_pos_homogeneous.xyz / view_pos_homogeneous.w;
                            var ray_direction = normalize((view_proj_uniforms.inverse_view * vec4(view_ray_direction, 0.0)).xyz);

                            let sample = textureSample(env_map_view, env_map_sampler, ray_direction);
                            return sample;
                        }
                    "#.to_string(),
                    inputs => (),
                    bind_groups => {
                        view_proj_uniforms => UniformBuffer<ViewProjectionUniforms>,
                        env_map => EnvironmentMapGroup,
                    }
                }),
            );
        let view_proj_bind_group =
            create_uniform_bind_group(display.device(), ViewProjectionUniforms::default());
        let pipeline = PipelineBuilder::new("Forward Rendering")
            .with_color_target_states(vec![Some(wgpu::ColorTargetState {
                format: color_target_format,
                blend: Some(PipelineBuilder::DEFAULT_BLEND),
                write_mask: wgpu::ColorWrites::ALL,
            })])
            .with_depth_stencil_state(depth_stencil_state)
            .with_bind_group_layouts(vec![
                &TextureArray::<'_>::create_layout(display.device(), "texture array"),
                &global_uniform_bgl,
                &view_proj_uniform_bgl,
                lighting_group.layout(),
                &occlusion_map_layout,
            ])
            .build(
                display.device(),
                &create_shader_ex!(display, {
                    name => "forward",
                    src => FORWARD_LIGHTING_SHADER.to_string(),
                    inputs => (ModelVertexData, InstanceDataWithNormalMatrix),
                    bind_groups => {
                        texture_array => TextureBindingArray<128>,
                        global_uniforms => UniformBuffer<GlobalUniforms>,
                        view_proj_uniforms => UniformBuffer<ViewProjectionUniforms>,
                        lighting_group => LightingGroup,
                        occlusion_map => MaterialGroup,
                    }
                }),
            );
        // let color_target = state.bind_texture(display, color_target);

        let indirect_command_buffer = display.device().create_buffer(&wgpu::BufferDescriptor {
            label: Some("forward pass command buffer"),
            size: CMD_BUFFER_SIZE,
            usage: wgpu::BufferUsages::INDIRECT | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            pipeline,
            depth_only_pipeline,
            skybox_pipeline,
            // color_target,
            depth_target_texture: depth_target.texture,
            depth_target_view: depth_target.view.into(),
            depth_target_sampler: depth_target.sampler.into(),
            lighting_group,
            view_proj_bind_group,
            indirect_command_buffer,
        }
    }

    pub(super) fn resize(
        &mut self,
        _state: &mut RenderState,
        display: &Display,
        fb_size: Point<u32>,
    ) {
        self.depth_target_texture.destroy();
        let depth_target = TextureBuilder::depth()
            .with_address_mode(wgpu::AddressMode::ClampToBorder)
            .with_border_color(wgpu::SamplerBorderColor::OpaqueWhite)
            .with_compare_func(None)
            .with_usage(
                wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            )
            .build(display.device(), fb_size);
        self.depth_target_texture = depth_target.texture;
        self.depth_target_view = depth_target.view.into();
        self.depth_target_sampler = depth_target.sampler.into();
    }

    pub(super) fn depth_buffer(&self) -> DepthBuffer {
        DepthBuffer {
            view: self.depth_target_view.clone(),
            sampler: self.depth_target_sampler.clone(),
        }
    }

    pub fn depth_prepass<T: Transform>(
        &mut self,
        state: &mut RenderState,
        display: &Display,
        view_projection: &ViewProjectionUniforms,
        scene: &[ObjectData<T>],
        instance_buffer: &wgpu::Buffer,
    ) {
        self.view_proj_bind_group
            .update(display.queue(), *view_projection);
        let count = write_scene_draw_calls(display, &self.indirect_command_buffer, scene, false);
        state
            .render_pass(
                &display,
                "Depth Pre-Pass",
                &[],
                Some(&self.depth_target_view),
                |r| {
                    r.set_pipeline(&self.depth_only_pipeline);
                    r.set_bind_group(0, self.view_proj_bind_group.bind_group(), &[]);
                    r.set_vertex_buffer(1, instance_buffer.slice(..));
                    r.multi_draw_indexed_indirect(&self.indirect_command_buffer, 0, count);
                },
            )
            .submit();
    }

    pub fn run<T: Transform>(
        &mut self,
        state: &mut RenderState,
        display: &Display,
        view_projection: &ViewProjectionUniforms,
        scene: &[ObjectData<T>],
        color_target_view: &wgpu::TextureView,
        occlusion_map: Option<wgpu::BindGroup>,
        instance_buffer: &wgpu::Buffer,
        environment_map: Option<&BindGroup<EnvironmentMapGroup>>,
    ) {
        if scene.len() == 0 {
            return;
        }
        let occlusion_map =
            occlusion_map.unwrap_or_else(|| state.default_texture_bind_group().clone());
        self.view_proj_bind_group
            .update(display.queue(), *view_projection);
        // TODO: this should instead be done after drawing the scene
        if let Some(env_map) = environment_map {
            state
                .render_pass(
                    &display,
                    "Skybox pass",
                    &[ColorTarget::from(color_target_view)],
                    None,
                    |r| {
                        r.set_pipeline(&self.skybox_pipeline);
                        r.set_bind_group(0, self.view_proj_bind_group.bind_group(), &[]);
                        r.set_bind_group(1, env_map.bind_group(), &[]);
                        r.draw(0..3, 0..1);
                    },
                )
                .submit();
        }
        let count = write_scene_draw_calls(display, &self.indirect_command_buffer, scene, true);
        state
            .render_pass(
                &display,
                "Forward Rendering Pass",
                &[ColorTarget::WithOps {
                    view: color_target_view,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                }],
                Some(&self.depth_target_view),
                |r| {
                    r.set_pipeline(&self.pipeline);
                    r.set_vertex_buffer(1, instance_buffer.slice(..));
                    let global_uniforms = r.render_state.global_uniforms.bind_group().clone();
                    let ta = r.render_state.texture_array_bind_group().clone();
                    r.set_bind_group(0, &ta, &[]);
                    r.set_bind_group(1, &global_uniforms, &[]);
                    r.set_bind_group(2, self.view_proj_bind_group.bind_group(), &[]);
                    r.set_bind_group(3, self.lighting_group.bind_group(), &[]);
                    r.set_bind_group(4, &occlusion_map, &[]);
                    r.multi_draw_indexed_indirect(&self.indirect_command_buffer, 0, count);

                    for object in scene {
                        if object.casts_shadow {
                            continue;
                        }
                        r.draw_wireframe_cube(
                            object.transform,
                            self.view_proj_bind_group.bind_group(),
                            object.tint,
                        );
                    }
                },
            )
            .submit();
    }
}
