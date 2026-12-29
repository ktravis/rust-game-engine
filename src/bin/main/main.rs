use glam::{vec2, vec3, Mat3, Mat4, Vec3};
use itertools::Itertools;
use rust_game_engine::renderer::state::ColorTarget;
use rust_game_engine::renderer::{DisplayView, RenderOptions, Renderer, Scene};
use winit::dpi::PhysicalSize;
use winit::event_loop::EventLoop;

use controlset_derive::ControlSet;
use rust_game_engine::app::{App, AppState, Context};
use rust_game_engine::assets::AssetManager;
use rust_game_engine::camera::Camera;
use rust_game_engine::color::Color;
use rust_game_engine::geom::{cube, Rect};
use rust_game_engine::input::{Axis, Button, Key, Toggle};
use rust_game_engine::renderer::{
    bindings::{create_uniform_bind_group, UniformBindGroup},
    instance::{BasicInstanceData, ObjectData},
    lighting::{Light, LightKind},
    model::Model,
    sprite_renderer::SpriteRenderer,
    state::MeshRef,
    text::{RenderableFont, TextDisplayOptions},
    Display, DisplaySurfaceError, TextureBuilder, ViewProjectionUniforms,
};
use rust_game_engine::sprite_manager::SpriteManager;
use rust_game_engine::transform::{Transform, Transform2D, Transform3D};

const WINDOW_SIZE: PhysicalSize<u32> = PhysicalSize::new(1440, 920);
const RENDER_SCALE: f32 = 1.0;

#[derive(ControlSet)]
struct GameControls {
    #[bind((Key::A, Key::D))]
    x: Axis,
    #[bind((Key::W, Key::S))]
    y: Axis,
    #[bind((Key::F, Key::R))]
    scale: Axis,
    #[bind(Key::Escape)]
    quit: Button,
    #[bind(Key::P)]
    next: Button,
    #[bind(Key::O)]
    add: Button,
    #[bind(Key::Slash)] // aka question mark
    show_help: Toggle,
    #[bind(Key::GraveAccent)]
    debug: Toggle,
}

#[derive(Default)]
struct GameAssets {
    sprites: SpriteManager,
}

#[allow(dead_code)]
struct State {
    asset_manager: AssetManager<GameAssets>,

    // TODO: BitmapFontRenderer
    default_font: RenderableFont,
    sprite_renderer: SpriteRenderer,

    proj_matrix_bind_group: UniformBindGroup<Mat4>,
    lights: Vec<Light>,
    sprite_instances: Vec<BasicInstanceData>,
    crate_texture: u32,
    cat_texture: u32,

    cube_mesh: MeshRef,
    model_meshes: Vec<(MeshRef, Option<tobj::Material>)>,
    cubes: Vec<Transform3D>,
    sponza_meshes: Vec<(MeshRef, Option<tobj::Material>)>,

    camera: Camera,
    scene: SceneType,
    renderer: Renderer,
    debug_show_light_volumes: bool,
}

impl State {
    fn add_sprites(&mut self, display: &Display) {
        let size = display.size_pixels();
        let sprite_ref = self.asset_manager.sprites.get_sprite_ref("guy").unwrap();
        let sprite = self.asset_manager.sprites.get_sprite(sprite_ref);
        for _ in 0..100 {
            self.sprite_instances.push(BasicInstanceData {
                subtexture: sprite.frames[0].region,
                transform: Transform2D {
                    position: vec2(
                        (rand::random::<u32>() % size.x) as f32,
                        (rand::random::<u32>() % size.y) as f32,
                    ),
                    scale: 4.0 * sprite.size.as_vec2(),
                    ..Default::default()
                }
                .as_mat4(),
                ..Default::default()
            });
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum SceneType {
    Cubes,
    Model,
    Sponza,
}

impl AppState for State {
    type Controls = GameControls;

    fn new(ctx: &mut Context<Self::Controls>) -> Self {
        let mut asset_manager = AssetManager::new(GameAssets::default(), "./res/");

        let crate_texture = ctx.render_state.add_texture(
            ctx.display
                .load_texture_bytes(
                    include_bytes!("../../../res/images/crate.png"),
                    TextureBuilder::labeled("crate"),
                )
                .unwrap(),
        );
        let cat_texture = ctx.render_state.add_texture(
            ctx.display
                .load_texture_bytes(
                    include_bytes!("../../../res/images/sample.png"),
                    TextureBuilder::labeled("sample")
                        .with_border_color(wgpu::SamplerBorderColor::OpaqueWhite)
                        .with_filter_mode(wgpu::FilterMode::Linear)
                        .with_address_mode(wgpu::AddressMode::MirrorRepeat),
                )
                .unwrap(),
        );

        asset_manager.track_glob("./res/sprites/*.aseprite", |state, path, f| {
            state.sprites.add_sprite_file(path.to_path_buf(), f);
        });
        let sprite_atlas = TextureBuilder::labeled("sprite_atlas").from_image(
            ctx.display.device(),
            ctx.display.queue(),
            asset_manager.sprites.atlas_image(),
        );
        let sprite_renderer =
            SpriteRenderer::new(&mut ctx.render_state, &ctx.display, sprite_atlas);

        let model = Model::load(
            // "./res/models/jeep.obj",
            "./res/models/pillars.obj",
        )
        .unwrap();

        let model_meshes = model
            .meshes
            .into_iter()
            .map(|m| {
                (
                    ctx.render_state
                        .add_mesh_data(&m.mesh_data.vertices, &m.mesh_data.indices),
                    m.material,
                )
            })
            .collect();

        let sponza = Model::load("./res/models/sponza/sponza.obj").unwrap();

        println!("sponza_meshes count: {}", sponza.meshes.len());
        let sponza_meshes = sponza
            .meshes
            .into_iter()
            .map(|m| {
                (
                    ctx.render_state
                        .add_mesh_data(&m.mesh_data.vertices, &m.mesh_data.indices),
                    m.material,
                )
            })
            .collect();

        ctx.set_cursor_captured(true);

        let mut cubes = vec![];
        for x in 0..32 {
            for z in 0..32 {
                let dx = x as f32 - 16.0;
                let dz = z as f32 - 16.0;
                let dr = (dx * dx + dz * dz) / (24.0 * 24.0);
                cubes.push(Transform3D {
                    position: vec3(2.0 * dx, rand::random::<f32>() * 1.5, 2.0 * dz),
                    scale: vec3(1.0, 1.0 + 20.0 * dr, 1.0),
                    ..Default::default()
                });
            }
        }
        let proj_matrix_bind_group =
            create_uniform_bind_group(ctx.display.device(), Default::default());

        let display_size = ctx.display.size_pixels().as_vec2();
        let camera = Camera::new(vec3(0.0, 2.3, -12.0), display_size.x / display_size.y, None);

        let cube_mesh = ctx
            .render_state
            .add_mesh_data(&cube::VERTICES, &cube::INDICES);

        Self {
            asset_manager,
            cube_mesh,
            crate_texture,
            cat_texture,
            proj_matrix_bind_group,
            sprite_instances: vec![],
            default_font: RenderableFont::new(ctx),
            // lights: vec![],
            lights: vec![
                // LightKind::Directional {
                //     theta: -65.0,
                //     phi: -30.0,
                // }
                // .into(),
                LightKind::Spot {
                    position: vec3(0.0, 5.0, 0.0),
                    direction: vec3(0.0, -8.0, 30.0),
                    fov_degrees: 60.0,
                    reach: 40.0,
                }
                .into(),
                // Light {
                //     color: Color::RED,
                //     kind: LightKind::Spot {
                //         position: vec3(0.0, 5.0, 0.0),
                //         direction: vec3(0.0, -8.0, 30.0),
                //         fov_degrees: 60.0,
                //         reach: 40.0,
                //     },
                // },
                Light {
                    color: Color::GREEN,
                    kind: LightKind::Spot {
                        position: vec3(0.0, 5.0, 0.0),
                        direction: vec3(0.0, -8.0, 30.0),
                        fov_degrees: 60.0,
                        reach: 40.0,
                    },
                },
            ],
            sprite_renderer,
            model_meshes,
            sponza_meshes,
            cubes,
            camera,
            scene: SceneType::Model,
            debug_show_light_volumes: false,
            renderer: Renderer::new(
                ctx,
                RenderOptions {
                    render_scale: RENDER_SCALE,
                    ..Default::default()
                },
            ),
        }
    }

    fn update(&mut self, ctx: &mut Context<GameControls>) -> bool {
        if self.asset_manager.check_for_updates() {
            if self.asset_manager.sprites.maybe_rebuild() {
                self.sprite_renderer.update(
                    &mut ctx.render_state,
                    &ctx.display,
                    TextureBuilder::labeled("sprite_atlas").from_image(
                        ctx.display.device(),
                        ctx.display.queue(),
                        self.asset_manager.sprites.atlas_image(),
                    ),
                );
            }
        }
        if !ctx.input.debug.on {
            if let Some(delta) = ctx.input.mouse_delta {
                let delta = 0.8 * ctx.frame_timing.delta().as_secs_f32() * delta;
                self.camera.update_angle(delta.x, delta.y);
            }
        }
        self.camera.update_position(
            ctx.frame_timing.delta().as_secs_f32()
                * 10.0
                * vec3(
                    ctx.input.x.value(),
                    ctx.input.scale.value(),
                    ctx.input.y.value(),
                )
                .normalize_or_zero(),
        );
        if ctx.input.add.is_down() {
            self.add_sprites(&ctx.display);
            println!("{}", self.sprite_instances.len());
        }
        if ctx.input.quit.is_down() {
            return false;
        }
        if ctx.input.debug.just_pressed() {
            ctx.set_cursor_captured(!ctx.input.debug.on);
        }
        true
    }

    fn render(&mut self, ctx: &mut Context<GameControls>, display_view: &DisplayView) {
        let view_projection = ViewProjectionUniforms::for_camera(&self.camera);

        let mut objects = vec![
            ObjectData {
                texture: Some(self.crate_texture),
                mesh: self.cube_mesh.clone(),
                normal_matrix: Mat3::from_mat4(view_projection.view).inverse().transpose(),
                casts_shadow: true,
                ..Default::default()
            },
            {
                let transform = Transform3D {
                    position: vec3(0.0, -1.5, 0.0),
                    scale: vec3(20.0, 0.5, 20.0),
                    ..Default::default()
                }
                .as_mat4();
                ObjectData {
                    mesh: self.cube_mesh.clone(),
                    // texture: Some(self.cat_texture),
                    subtexture: Some(Rect::new(0.0, 0.0, 10.0, 10.0)),
                    transform,
                    normal_matrix: Mat3::from_mat4(view_projection.view * transform.as_mat4())
                        .inverse()
                        .transpose(),
                    casts_shadow: true,
                    ..Default::default()
                }
            },
        ];
        match self.scene {
            SceneType::Cubes => {
                objects.extend(self.cubes.iter().map(|t| {
                    ObjectData {
                        mesh: self.cube_mesh.clone(),
                        transform: t.as_mat4(),
                        normal_matrix: Mat3::from_mat4(view_projection.view * t.as_mat4())
                            .inverse()
                            .transpose(),
                        casts_shadow: true,
                        ..Default::default()
                    }
                }));
            }
            SceneType::Model => {
                let transform = Transform3D {
                    position: vec3(0.0, 0.0, 5.0),
                    ..Default::default()
                }
                .as_mat4();
                let normal_matrix = Mat3::from_mat4(view_projection.view * transform.as_mat4())
                    .inverse()
                    .transpose();
                for (mesh, mat) in &self.model_meshes {
                    objects.push(ObjectData {
                        mesh: mesh.clone(),
                        texture: Some(1),
                        transform,
                        normal_matrix,
                        tint: mat.as_ref().map(|m| m.diffuse.into()).unwrap_or_default(),
                        casts_shadow: true,
                        ..Default::default()
                    });
                }
                objects.extend(self.cubes.iter().map(|t| {
                    let mut t = t.clone();
                    t.position *= 10.0;
                    t.scale = Vec3::splat(1.0);
                    ObjectData {
                        mesh: self.cube_mesh.clone(),
                        // texture: Some(1),
                        transform: t.as_mat4(),
                        normal_matrix: Mat3::from_mat4(view_projection.view * t.as_mat4())
                            .inverse()
                            .transpose(),
                        casts_shadow: true,
                        ..Default::default()
                    }
                }));
            }
            SceneType::Sponza => {
                let transform = Transform3D {
                    // position: vec3(0.0, 0.0, 5.0),
                    scale: vec3(0.02, 0.02, 0.02),
                    ..Default::default()
                }
                .as_mat4();
                let normal_matrix = Mat3::from_mat4(view_projection.view * transform.as_mat4())
                    .inverse()
                    .transpose();
                for (mesh, mat) in &self.sponza_meshes {
                    objects.push(ObjectData {
                        mesh: mesh.clone(),
                        texture: Some(1),
                        tint: mat.as_ref().map(|m| m.diffuse.into()).unwrap_or_default(),
                        transform,
                        normal_matrix,
                        casts_shadow: true,
                        ..Default::default()
                    });
                }
            }
        }

        if ctx.input.debug.on && self.debug_show_light_volumes {
            for light in &self.lights {
                let transform = light.debug_transform(&view_projection.frustum());
                let normal_matrix = Mat3::from_mat4(view_projection.view * transform.as_mat4());
                objects.push(ObjectData {
                    mesh: self.cube_mesh.clone(),
                    material: 1,
                    transform,
                    normal_matrix,
                    tint: (light.color * Color::from((1.0, 1.0, 1.0, 0.5))).into(),
                    texture: Some(1),
                    casts_shadow: false,
                    ..Default::default()
                });
            }
        }
        // Rotate spotlights
        // self.lights
        //     .iter_mut()
        //     .enumerate()
        //     .for_each(|(i, light)| match &mut light.kind {
        //         LightKind::Directional { .. } => todo!(),
        //         LightKind::Spot { direction, .. } => {
        //             *direction = Mat3::from_rotation_y((i as f32 + 0.5) * 0.01) * *direction;
        //         }
        //     });

        self.renderer.render_scene(
            ctx,
            display_view,
            &Scene {
                objects,
                lights: self.lights.clone(),
            },
            view_projection,
        );

        // TODO: SSAO seems to have a fixed z distance it stops after?

        self.proj_matrix_bind_group
            .update(ctx.display.queue(), display_view.orthographic_projection());
        // Draw offscreen buffer, overlay with 2d elements
        let mut enc = ctx
            .render_state
            .render_pass(
                &ctx.display,
                "Default Pass",
                &[
                    ColorTarget::from(display_view.view()).with_ops(wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    }),
                ],
                Some(ctx.display.depth_texture_view()),
                |r| {
                    // TODO: shouldn't have to set this arbitrarily here
                    r.set_bind_group(1, self.proj_matrix_bind_group.bind_group(), &[]);
                    self.sprite_renderer
                        .render_batch(r, self.sprite_instances.iter());
                    let text = if ctx.input.show_help.on {
                        ctx.input
                            .status()
                            .map(|(c, bindings, state)| {
                                format!("{:?} : {} = {}", c, bindings.iter().join(", "), state)
                            })
                            .chain([format!("pos: {:.02}", self.camera.position())])
                            .join("\n")
                    } else {
                        format!("{:.2}", ctx.frame_timing.fps())
                    };
                    r.draw_text(
                        &self.default_font,
                        &text,
                        Transform2D {
                            position: vec2(20.0, 40.0),
                            ..Default::default()
                        },
                        TextDisplayOptions::default(),
                    );
                    // r.draw_text(
                    //     &self.default_font,
                    //     "hi there",
                    //     Transform2D {
                    //         position: vec2(20.0, ctx.display.size_pixels().y as f32 - 50.0),
                    //         ..Default::default()
                    //     },
                    //     TextDisplayOptions::default(),
                    // );

                    //// Draw AO texture
                    // r.draw_quad(
                    //     // self.shadow_mapping_pass.shadow_map_debug_textures[0].bind_group(),
                    //     occlusion_map.as_ref(),
                    //     Transform2D {
                    //         position: vec2(ctx.display.size_pixels().x as f32 - 266.0, 10.0),
                    //         scale: glam::Vec2::splat(256.0),
                    //         ..Default::default()
                    //     },
                    //     Color::WHITE,
                    //     Rect::new(0.0, 0.0, 1.0, 1.0),
                    // );
                },
            )
            .encoder();

        // Draw egui menu if debug is enabled
        if ctx.input.debug.on {
            ctx.egui.draw(
                &ctx.display,
                &mut enc,
                wgpu::RenderPassColorAttachment {
                    view: display_view.view(),
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                    resolve_target: None,
                    depth_slice: None,
                },
                Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &ctx.display.depth_texture_view().raw(),
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(0.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                |ui| {
                    egui::Window::new("Debug")
                        .vscroll(true)
                        .title_bar(false)
                        .default_open(true)
                        // .max_width(2000.0)
                        .max_height(ctx.display.size_pixels().y as f32)
                        // .default_width(1000.0)
                        .resizable(true)
                        .anchor(egui::Align2::LEFT_TOP, [0.0, 0.0])
                        .show(&ui, |ui| {
                            ui.spacing_mut().slider_width = 200.0;

                            egui::ComboBox::from_label("Scene")
                                .selected_text(format!("{:?}", self.scene))
                                .show_ui(ui, |ui| {
                                    ui.selectable_value(&mut self.scene, SceneType::Cubes, "cubes");
                                    ui.selectable_value(&mut self.scene, SceneType::Model, "model");
                                    ui.selectable_value(
                                        &mut self.scene,
                                        SceneType::Sponza,
                                        "sponza",
                                    );
                                });

                            self.renderer.debug_ui(ui);

                            ui.add(egui::Checkbox::new(
                                &mut self.debug_show_light_volumes,
                                "show light volumes",
                            ));
                            for mut i in 0..(self.lights.len() as usize) {
                                if i >= self.lights.len() {
                                    break;
                                }
                                if i > 0 {
                                    ui.separator();
                                }
                                let removed = ui
                                    .horizontal(|ui| {
                                        ui.label(&format!("Light {}", i));
                                        if ui.button("remove").clicked() {
                                            self.lights.remove(i);
                                            i = i.saturating_sub(1);
                                            true
                                        } else {
                                            false
                                        }
                                    })
                                    .inner;
                                if removed {
                                    continue;
                                }
                                let light = &mut self.lights[i];
                                light.debug_ui(ui);
                            }
                            // if self.lights.len() < lighting::MAX_LIGHTS {
                            //     if ui.add(egui::Button::new("Add Light")).clicked() {
                            //         self.lights.push(Light {
                            //             position: vec4(0.0, 5.0, 0.0, 1.0),
                            //             color: Color::WHITE.into(),
                            //             proj: Mat4::orthographic_rh(
                            //                 -20.0, 20.0, -20.0, 20.0, 0.01, 100.0,
                            //             ),
                            //             view: Mat4::look_at_rh(
                            //                 vec3(0.0, 5.0, 0.0),
                            //                 Vec3::ZERO,
                            //                 Vec3::X,
                            //             ),
                            //         });
                            //     }
                            // }
                        });
                },
            );
        }
        ctx.display.queue().submit([enc.finish()]);
    }
}

fn main() {
    env_logger::init();
    let event_loop = EventLoop::new().unwrap();
    let mut app = App::<State>::new(WINDOW_SIZE.into());
    event_loop.run_app(&mut app).unwrap();
}
