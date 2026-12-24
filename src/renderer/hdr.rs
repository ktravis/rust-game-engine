use crate::{
    create_shader_ex,
    renderer::{
        bindings::MaterialGroup, state::BoundTexture, Display, Pipeline, PipelineBuilder,
        RenderPass,
    },
};

pub struct HdrPass {
    pipeline: Pipeline<()>,
}

impl HdrPass {
    pub fn new(display: &Display, input_layout: &wgpu::BindGroupLayout) -> Self {
        let pipeline = PipelineBuilder::new("HDR")
            .with_cull_mode(None)
            .with_color_target_states(vec![Some(wgpu::ColorTargetState {
                format: display.format(),
                blend: Some(PipelineBuilder::DEFAULT_BLEND),
                write_mask: wgpu::ColorWrites::ALL,
            })])
            .with_bind_group_layouts(vec![input_layout])
            .build(
                display.device(),
                &create_shader_ex!(display, {
                    name => "hdr",
                    src => /* wgsl */ r#"
                        // Maps HDR values to linear values
                        // Based on http://www.oscars.org/science-technology/sci-tech-projects/aces
                        fn aces_tone_map(hdr: vec3<f32>) -> vec3<f32> {
                            let m1 = mat3x3(
                                0.59719, 0.07600, 0.02840,
                                0.35458, 0.90834, 0.13383,
                                0.04823, 0.01566, 0.83777,
                            );
                            let m2 = mat3x3(
                                1.60475, -0.10208, -0.00327,
                                -0.53108,  1.10813, -0.07276,
                                -0.07367, -0.00605,  1.07602,
                            );
                            let v = m1 * hdr;
                            let a = v * (v + 0.0245786) - 0.000090537;
                            let b = v * (0.983729 * v + 0.4329510) + 0.238081;
                            return clamp(m2 * (a / b), vec3(0.0), vec3(1.0));
                        }

                        struct VertexOutput {
                            @location(0) uv: vec2<f32>,
                            @builtin(position) clip_position: vec4<f32>,
                        };

                        @vertex
                        fn vs_main(
                            @builtin(vertex_index) vi: u32,
                        ) -> VertexOutput {
                            var out: VertexOutput;
                            // Generate a triangle that covers the whole screen
                            out.uv = vec2<f32>(
                                f32((vi << 1u) & 2u),
                                f32(vi & 2u),
                            );
                            out.clip_position = vec4<f32>(out.uv * 2.0 - 1.0, 0.0, 1.0);
                            // We need to invert the y coordinate so the image
                            // is not upside down
                            out.uv.y = 1.0 - out.uv.y;
                            return out;
                        }

                        @fragment
                        fn fs_main(vs: VertexOutput) -> @location(0) vec4<f32> {
                            let hdr = textureSample(hdr_texture_view, hdr_texture_sampler, vs.uv);
                            let sdr = aces_tone_map(hdr.rgb);
                            return vec4(sdr, hdr.a);
                        }
                    "#.to_string(),
                    inputs => (),
                    bind_groups => {
                        hdr_texture => MaterialGroup,
                    }
                }),
            );

        Self { pipeline }
    }

    pub fn process(&self, r: &mut RenderPass<'_, '_>, input: &wgpu::BindGroup) {
        r.set_pipeline(&self.pipeline);
        r.set_bind_group(0, input, &[]);
        r.draw(0..3, 0..1);
    }
}
