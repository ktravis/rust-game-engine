use std::collections::HashMap;

use glam::{vec3, Mat4, Vec3};
use itertools::Itertools;

use crate::{
    app::Context,
    geom::Point,
    input::ControlSet,
    renderer::{
        bindings::BindGroup,
        cube_texture::EnvironmentMapGroup,
        forward::ForwardGeometryPass,
        geometry::GeometryPass,
        hdr::HdrPass,
        instance::{InstanceDataWithNormalMatrix, InstanceStorage, ObjectData},
        lighting::Light,
        shadow_mapping::ShadowMappingPass,
        ssao_from_depth::SSAOPass,
        state::BoundTexture,
        DisplayView, TextureBuilder, ViewProjectionUniforms,
    },
    transform::Transform,
};

#[derive(Copy, Clone, Debug)]
pub struct RenderOptions {
    pub render_scale: f32,
    pub skybox_color: Vec3,
    pub ssao_enabled: bool,
    // TODO: pub use_hdr: bool
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            render_scale: 1.0,
            skybox_color: Vec3::new(0.4, 0.4, 0.6),
            ssao_enabled: true,
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Scene<T: Transform> {
    pub objects: Vec<ObjectData<T>>,
    pub lights: Vec<Light>,
}

pub struct Renderer {
    fb_size: Point<u32>,
    opts: RenderOptions,
    // offscreen_framebuffer: OffscreenFramebuffer,
    pub shadow_mapping_pass: ShadowMappingPass,
    _geometry_pass: GeometryPass,
    occlusion_pass: SSAOPass,
    // deferred_lighting_pass: LightingPass,
    forward_pass: ForwardGeometryPass,
    hdr_pass: HdrPass,
    hdr_screen_buffer: BoundTexture,
    instance_storage: InstanceStorage,
    env_map: BindGroup<EnvironmentMapGroup>,

    egui_debug_textures: HashMap<String, (egui::TextureId, Point<u32>)>,
    debug_show_texture_name: String,
}

impl Renderer {
    pub fn new<T: ControlSet>(ctx: &mut Context<T>, opts: RenderOptions) -> Self {
        let display_size = ctx.display.size_pixels().as_vec2();
        let fb_size = {
            let v = display_size / opts.render_scale;
            (v.x as u32, v.y as u32).into()
        };
        let hdr_screen_buffer = ctx.render_state.bind_texture(
            &ctx.display,
            TextureBuilder::hdr_render_target()
                .with_label("hdr_color_target")
                .with_usage(
                    wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                )
                .build(ctx.display.device(), fb_size),
        );
        let hdr_pass = HdrPass::new(&ctx.display, hdr_screen_buffer.layout());
        let shadow_mapping_pass = ShadowMappingPass::new(&mut ctx.render_state, &ctx.display);
        let forward_pass = {
            let smt = shadow_mapping_pass.shadow_map_texture();
            ForwardGeometryPass::new(
                &mut ctx.render_state,
                &ctx.display,
                fb_size,
                hdr_screen_buffer.resource.format(),
                smt.view.clone(),
                smt.sampler.clone(),
            )
        };
        let geometry_pass = GeometryPass::new(&ctx.display, fb_size);
        let occlusion_pass = SSAOPass::new(
            &mut ctx.render_state,
            &ctx.display,
            fb_size,
            forward_pass.depth_buffer(),
        );

        let instance_storage = InstanceStorage::new(&ctx.display, 512);

        let env_map = {
            let t = ctx.render_state.hdr_loader.from_equirectangular_bytes(
                &ctx.display,
                include_bytes!("../../res/images/pure-sky.hdr"),
                1080,
                Some("environment map"),
            );
            BindGroup::new(
                ctx.display.device(),
                EnvironmentMapGroup {
                    view: t.view.into(),
                    sampler: t.sampler.into(),
                },
            )
        };

        ctx.render_state.upload_textures(&ctx.display);
        ctx.render_state.upload_meshes(&ctx.display);

        let mut egui_debug_textures = HashMap::new();
        egui_debug_textures.insert(
            "ssao".into(),
            (
                ctx.egui.register_native_texture(
                    &ctx.display,
                    &occlusion_pass.output_texture.resource.view,
                ),
                occlusion_pass.output_texture.resource.size_pixels(),
            ),
        );
        shadow_mapping_pass
            .shadow_map_debug_textures
            .iter()
            .enumerate()
            .for_each(|(i, t)| {
                egui_debug_textures.insert(
                    format!("shadow map {i}"),
                    (
                        ctx.egui
                            .register_native_texture(&ctx.display, &t.resource.view),
                        t.resource.size_pixels(),
                    ),
                );
            });

        Renderer {
            fb_size,
            opts,
            shadow_mapping_pass,
            _geometry_pass: geometry_pass,
            forward_pass,
            occlusion_pass,
            hdr_pass,
            hdr_screen_buffer,
            instance_storage,
            env_map,
            egui_debug_textures,
            debug_show_texture_name: "".into(),
        }
    }

    fn resize<T: ControlSet>(&mut self, ctx: &mut Context<T>, fb_size: Point<u32>) {
        self.fb_size = fb_size;
        self.hdr_screen_buffer.resource.texture.destroy();
        self.hdr_screen_buffer = ctx.render_state.bind_texture(
            &ctx.display,
            TextureBuilder::hdr_render_target()
                .with_label("hdr_color_target")
                .with_usage(
                    wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
                )
                .build(ctx.display.device(), fb_size),
        );
        self.forward_pass
            .resize(&mut ctx.render_state, &ctx.display, fb_size);
        self._geometry_pass
            .resize(&mut ctx.render_state, &ctx.display, fb_size);
        self.occlusion_pass.resize(
            &mut ctx.render_state,
            &ctx.display,
            fb_size,
            self.forward_pass.depth_buffer(),
        );
    }

    pub fn reload<T: ControlSet>(&mut self, ctx: &mut Context<T>) {
        self.forward_pass = {
            let smt = self.shadow_mapping_pass.shadow_map_texture();
            ForwardGeometryPass::new(
                &mut ctx.render_state,
                &ctx.display,
                self.fb_size,
                self.hdr_screen_buffer.resource.format(),
                smt.view.clone(),
                smt.sampler.clone(),
            )
        };
        self.occlusion_pass = SSAOPass::new(
            &mut ctx.render_state,
            &ctx.display,
            self.fb_size,
            self.forward_pass.depth_buffer(),
        );
    }

    pub fn render_scene<T: ControlSet>(
        &mut self,
        ctx: &mut Context<T>,
        display_view: &DisplayView,
        scene: &Scene<Mat4>,
        view_projection: ViewProjectionUniforms,
    ) {
        let display_size = ctx.display.size_pixels().as_vec2();
        let fb_size = {
            let v = display_size / self.opts.render_scale;
            (v.x as u32, v.y as u32).into()
        };
        if fb_size != self.fb_size {
            self.resize(ctx, fb_size);
        }

        self.instance_storage.clear();
        for o in &scene.objects {
            self.instance_storage
                .add(&InstanceDataWithNormalMatrix::from(o));
        }
        self.instance_storage.update_buffer(&ctx.display);

        // Populate G buffers
        // self.geometry_pass.run(
        //     &mut ctx.render_state,
        //     &ctx.display,
        //     &view_projection,
        //     &scene,
        // );
        self.forward_pass
            .lighting_group
            .skybox_color
            .update(ctx.display.queue(), self.opts.skybox_color);

        self.forward_pass.depth_prepass(
            &mut ctx.render_state,
            &ctx.display,
            &view_projection,
            &scene.objects,
            self.instance_storage.buffer(),
        );

        let occlusion_map = self.opts.ssao_enabled.then(|| {
            self.occlusion_pass
                .run(&mut ctx.render_state, &ctx.display, &view_projection)
                .bind_group()
                .clone()
        });

        self.forward_pass
            .lighting_group
            .lights
            .update_with(ctx.display.queue(), |u| {
                u.lights = scene.lights.clone();
                u.camera_view_frustum = view_projection.frustum();
            });

        self.shadow_mapping_pass.run(
            &mut ctx.render_state,
            &ctx.display,
            &self.forward_pass.lighting_group.lights,
            &scene.objects,
            self.instance_storage.buffer(),
        );

        self.forward_pass.run(
            &mut ctx.render_state,
            &ctx.display,
            &view_projection,
            &scene.objects,
            &self.hdr_screen_buffer.resource.view,
            occlusion_map.clone(),
            self.instance_storage.buffer(),
            Some(&self.env_map),
        );

        ctx.render_state
            .render_pass(
                &ctx.display,
                "Default Pass",
                &[display_view.view().into()],
                Some(ctx.display.depth_texture_view()),
                |r| {
                    self.hdr_pass
                        .process(r, self.hdr_screen_buffer.bind_group());
                },
            )
            .submit();
    }

    pub fn debug_ui(&mut self, ui: &mut egui::Ui) {
        ui.separator();
        {
            let skybox_color = self.opts.skybox_color;
            let mut c = egui::Rgba::from_rgb(skybox_color.x, skybox_color.y, skybox_color.z);
            ui.horizontal(|ui| {
                ui.label("Global light");
                egui::color_picker::color_edit_button_rgba(
                    ui,
                    &mut c,
                    egui::color_picker::Alpha::Opaque,
                );
            });
            let v = vec3(c.r(), c.g(), c.b());
            if skybox_color != v {
                self.opts.skybox_color = v;
            }
        }

        ui.separator();
        ui.label("SSAO");
        ui.add(egui::Checkbox::new(&mut self.opts.ssao_enabled, "enabled"));
        if self.opts.ssao_enabled {
            self.occlusion_pass.debug_ui(ui);
        }
        self.forward_pass.lighting_group.debug_ui(ui);
        ui.separator();
        ui.label("Depth Bias State");
        ui.label("Constant");
        ui.add(egui::Slider::new(
            &mut self.shadow_mapping_pass.depth_bias_state.constant,
            0..=25,
        ));
        ui.label("Slope Scale");
        ui.add(egui::Slider::new(
            &mut self.shadow_mapping_pass.depth_bias_state.slope_scale,
            0.0..=12.0,
        ));
        ui.label("Clamp");
        ui.add(egui::Slider::new(
            &mut self.shadow_mapping_pass.depth_bias_state.clamp,
            0.0..=2.0,
        ));
    }
    pub fn debug_texture_viewer(&mut self, ui: &mut egui::Ui) {
        egui::ComboBox::from_label("Texture")
            .selected_text(self.debug_show_texture_name.clone())
            .show_ui(ui, |ui| {
                self.egui_debug_textures.keys().sorted().for_each(|k| {
                    ui.selectable_value(&mut self.debug_show_texture_name, k.clone(), k);
                })
            });
        if let Some((t, size)) = self.egui_debug_textures.get(&self.debug_show_texture_name) {
            let w = ui.available_width();
            ui.add(egui::Image::new(egui::load::SizedTexture::new(*t, {
                let v = size.as_vec2();
                let r = v.x / w;
                let v = v / r;
                (v.x, v.y)
            })));
        }
    }
}
