use std::{io::Cursor, marker::PhantomData};

use image::codecs::hdr::HdrDecoder;

use crate::{
    create_shader_ex, define_bind_group,
    renderer::{
        bindings::{binding_annotations, Bindable, NonFilteringSampler},
        shader_type::{ShaderBuiltin, ShaderNamedType},
        Display, Texture, TextureBuilder,
    },
};

pub struct HdrLoader {
    texture_format: wgpu::TextureFormat,
    equirect_layout: wgpu::BindGroupLayout,
    equirect_to_cubemap: wgpu::ComputePipeline,
}

impl HdrLoader {
    pub fn new(display: &Display) -> Self {
        let texture_format = wgpu::TextureFormat::Rgba32Float;
        let equirect_layout =
            display
                .device()
                .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("HdrLoader::equirect_layout"),
                    entries: &[
                        wgpu::BindGroupLayoutEntry {
                            binding: 0,
                            visibility: wgpu::ShaderStages::COMPUTE,
                            ty: wgpu::BindingType::Texture {
                                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                                view_dimension: wgpu::TextureViewDimension::D2,
                                multisampled: false,
                            },
                            count: None,
                        },
                        wgpu::BindGroupLayoutEntry {
                            binding: 1,
                            visibility: wgpu::ShaderStages::COMPUTE,
                            ty: wgpu::BindingType::StorageTexture {
                                access: wgpu::StorageTextureAccess::WriteOnly,
                                format: texture_format,
                                view_dimension: wgpu::TextureViewDimension::D2Array,
                            },
                            count: None,
                        },
                    ],
                });
        // TODO: convert bind group to Bindable and pass in below
        let module = create_shader_ex!(display, {
            name => "compute_equirect_to_cubemap",
            src => /* wgsl */ r#"
                const PI: f32 = 3.1415926535897932384626433832795;

                struct Face {
                    forward: vec3<f32>,
                    up: vec3<f32>,
                    right: vec3<f32>,
                }

                @group(0)
                @binding(0)
                var src: texture_2d<f32>;

                @group(0)
                @binding(1)
                var dst: texture_storage_2d_array<rgba32float, write>;

                @compute
                @workgroup_size(16, 16, 1)
                fn compute_equirect_to_cubemap(
                    @builtin(global_invocation_id)
                    gid: vec3<u32>,
                ) {
                    // If texture size is not divisible by 32, we
                    // need to make sure we don't try to write to
                    // pixels that don't exist.
                    if gid.x >= u32(textureDimensions(dst).x) {
                        return;
                    }

                    var FACES: array<Face, 6> = array(
                        // FACES +X
                        Face(
                            vec3(1.0, 0.0, 0.0),  // forward
                            vec3(0.0, 1.0, 0.0),  // up
                            vec3(0.0, 0.0, -1.0), // right
                        ),
                        // FACES -X
                        Face (
                            vec3(-1.0, 0.0, 0.0),
                            vec3(0.0, 1.0, 0.0),
                            vec3(0.0, 0.0, 1.0),
                        ),
                        // FACES +Y
                        Face (
                            vec3(0.0, -1.0, 0.0),
                            vec3(0.0, 0.0, 1.0),
                            vec3(1.0, 0.0, 0.0),
                        ),
                        // FACES -Y
                        Face (
                            vec3(0.0, 1.0, 0.0),
                            vec3(0.0, 0.0, -1.0),
                            vec3(1.0, 0.0, 0.0),
                        ),
                        // FACES +Z
                        Face (
                            vec3(0.0, 0.0, 1.0),
                            vec3(0.0, 1.0, 0.0),
                            vec3(1.0, 0.0, 0.0),
                        ),
                        // FACES -Z
                        Face (
                            vec3(0.0, 0.0, -1.0),
                            vec3(0.0, 1.0, 0.0),
                            vec3(-1.0, 0.0, 0.0),
                        ),
                    );

                    // Get texture coords relative to cubemap face
                    let dst_dimensions = vec2<f32>(textureDimensions(dst));
                    let cube_uv = vec2<f32>(gid.xy) / dst_dimensions * 2.0 - 1.0;

                    // Get spherical coordinate from cube_uv
                    let face = FACES[gid.z];
                    let spherical = normalize(face.forward + face.right * cube_uv.x + face.up * cube_uv.y);

                    // Get coordinate on the equirectangular texture
                    let inv_atan = vec2(0.1591, 0.3183);
                    let eq_uv = vec2(atan2(spherical.z, spherical.x), asin(spherical.y)) * inv_atan + 0.5;
                    let eq_pixel = vec2<i32>(eq_uv * vec2<f32>(textureDimensions(src)));

                    // We use textureLoad() as textureSample() is not allowed in compute shaders
                    var sample = textureLoad(src, eq_pixel, 0);

                    textureStore(dst, gid.xy, gid.z, sample);
                }
            "#.to_string(),
            inputs => (),
            defs => [],
            bind_groups => {
            }
        });

        let pipeline_layout =
            display
                .device()
                .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                    label: Some("compute_equirect_to_cubemap pipeline layout"),
                    bind_group_layouts: &[Some(&equirect_layout)],
                    immediate_size: 0,
                });

        let equirect_to_cubemap =
            display
                .device()
                .create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                    label: Some("equirect_to_cubemap"),
                    layout: Some(&pipeline_layout),
                    module: &module,
                    entry_point: Some("compute_equirect_to_cubemap"),
                    compilation_options: Default::default(),
                    cache: None,
                });

        Self {
            equirect_to_cubemap,
            texture_format,
            equirect_layout,
        }
    }

    pub fn from_equirectangular_bytes(
        &self,
        display: &Display,
        data: &[u8],
        dst_size: u32,
        label: Option<&str>,
    ) -> Texture {
        let hdr_decoder = HdrDecoder::new(Cursor::new(data)).unwrap();
        let meta = hdr_decoder.metadata();

        let pixels = {
            let mut pixels = vec![[0.0, 0.0, 0.0, 0.0]; meta.width as usize * meta.height as usize];
            hdr_decoder
                .read_image_transform(
                    |pix| {
                        let rgb = pix.to_hdr();
                        [rgb.0[0], rgb.0[1], rgb.0[2], 1.0f32]
                    },
                    &mut pixels[..],
                )
                .unwrap();
            pixels
        };

        let size = (meta.width, meta.height).into();
        let src = TextureBuilder::labeled("hdr loader src")
            .with_usage(wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST)
            .with_filter_mode(wgpu::FilterMode::Linear)
            .with_format(self.texture_format)
            .from_raw_bytes(
                display.device(),
                display.queue(),
                bytemuck::cast_slice(&pixels),
                dbg!(size),
            );

        display.queue().write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &src.texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &bytemuck::cast_slice(&pixels),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(meta.width * std::mem::size_of::<[f32; 4]>() as u32),
                rows_per_image: Some(meta.height),
            },
            src.texture.size(),
        );

        let dst = TextureBuilder::labeled(&format!(
            "texture array ({})",
            label.unwrap_or("cube texture")
        ))
        .with_format(self.texture_format)
        .with_view_dimension(wgpu::TextureViewDimension::Cube)
        .with_layers(6)
        .with_usage(wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING)
        .with_filter_mode(wgpu::FilterMode::Nearest)
        .build(display.device(), (dst_size, dst_size).into());

        let dst_view = dst.texture.create_view(&wgpu::TextureViewDescriptor {
            label,
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });

        let bind_group = display
            .device()
            .create_bind_group(&wgpu::BindGroupDescriptor {
                label,
                layout: &self.equirect_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: wgpu::BindingResource::TextureView(&src.view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&dst_view),
                    },
                ],
            });

        let mut encoder = display.device().create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&wgpu::ComputePassDescriptor {
                label,
                timestamp_writes: None,
            });

            let num_workgroups = (dst_size + 15) / 16;
            pass.set_pipeline(&self.equirect_to_cubemap);
            pass.set_bind_group(0, &bind_group, &[]);
            pass.dispatch_workgroups(num_workgroups, num_workgroups, 6);
        }

        display.queue().submit([encoder.finish()]);

        dst
    }
}

pub struct CubeTextureView<S = f32, const F: bool = true> {
    inner: wgpu::TextureView,
    _marker: PhantomData<S>,
}

impl<S: ShaderNamedType, const F: bool> ShaderBuiltin for CubeTextureView<S, F> {}

impl<S: ShaderNamedType, const F: bool> ShaderNamedType for CubeTextureView<S, F> {
    fn wgsl_name() -> String {
        format!("texture_cube<{}>", S::wgsl_name(),)
    }
}

impl<S, const F: bool> CubeTextureView<S, F> {
    pub fn raw(&self) -> &wgpu::TextureView {
        &self.inner
    }
}

impl<S, const F: bool> From<wgpu::TextureView> for CubeTextureView<S, F> {
    fn from(inner: wgpu::TextureView) -> Self {
        Self {
            inner,
            _marker: PhantomData,
        }
    }
}

impl<const F: bool> Bindable for CubeTextureView<f32, F> {
    fn entries(&self) -> Vec<wgpu::BindGroupEntry<'_>> {
        vec![wgpu::BindGroupEntry {
            binding: 0,
            resource: wgpu::BindingResource::TextureView(&self.inner),
        }]
    }

    fn layout_entries() -> Vec<wgpu::BindGroupLayoutEntry> {
        vec![wgpu::BindGroupLayoutEntry {
            binding: 0,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                multisampled: false,
                view_dimension: wgpu::TextureViewDimension::Cube,
                sample_type: wgpu::TextureSampleType::Float { filterable: F },
            },
            count: None,
        }]
    }

    fn shader_bindings(name: &str, group_index: u32, binding_offset: &mut u32) -> String {
        format!(
            "{} var {}: {};",
            binding_annotations(group_index, binding_offset),
            name,
            <Self as ShaderNamedType>::wgsl_name()
        )
    }
}

define_bind_group! {
    pub EnvironmentMapGroup {
        pub view: CubeTextureView<f32, false>,
        pub sampler: NonFilteringSampler,
    }
}
