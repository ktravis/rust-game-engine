use glam::{Vec4, Vec4Swizzles};

use crate::{aabb::Aabb, geom::ModelVertexData};

#[derive(Clone, Debug, Default)]
pub struct MeshData {
    pub vertices: Vec<ModelVertexData>,
    pub indices: Vec<u16>,
}

impl MeshData {
    pub fn aabb(&self) -> Aabb {
        Aabb::for_points(self.vertices.iter().map(|v| v.position.xyz()))
    }
}

#[derive(Clone, Debug, Default)]
pub struct ModelMesh {
    pub mesh_data: MeshData,
    pub material: Option<tobj::Material>,
}

#[derive(Debug)]
pub struct Model {
    pub meshes: Vec<ModelMesh>,
}

// TODO: we should have a VertexLoader trait that gets used here

impl Model {
    pub fn load(path: impl AsRef<str>) -> Result<Self, tobj::LoadError> {
        let (models, mtls) = tobj::load_obj(path.as_ref(), &tobj::GPU_LOAD_OPTIONS)?;
        let mtls = mtls?;
        let mut meshes = vec![];
        for m in models {
            let raw_mesh = m.mesh;
            let mut model_mesh = ModelMesh::default();
            model_mesh.material = raw_mesh.material_id.map(|id| mtls[id].clone());
            model_mesh.mesh_data.vertices = raw_mesh
                .positions
                .iter()
                .enumerate()
                .step_by(3)
                .map(|(i, _)| {
                    glam::vec4(
                        raw_mesh.positions[i],
                        raw_mesh.positions[i + 1],
                        raw_mesh.positions[i + 2],
                        1.,
                    )
                })
                .zip(
                    raw_mesh
                        .texcoords
                        .iter()
                        .enumerate()
                        .step_by(2)
                        .map(|(i, _)| glam::vec2(raw_mesh.texcoords[i], raw_mesh.texcoords[i + 1])),
                )
                .zip(
                    raw_mesh
                        .normals
                        .iter()
                        .enumerate()
                        .step_by(3)
                        .map(|(i, _)| {
                            glam::vec3(
                                raw_mesh.normals[i],
                                raw_mesh.normals[i + 1],
                                raw_mesh.normals[i + 2],
                            )
                        }),
                )
                // .zip(
                //     raw_mesh
                //         .vertex_color
                //         .iter()
                //         .enumerate()
                //         .step_by(3)
                //         .map(|(i, _)| {
                //             glam::vec3(
                //                 raw_mesh.vertex_color[i],
                //                 raw_mesh.vertex_color[i + 1],
                //                 raw_mesh.vertex_color[i + 2],
                //             )
                //         }),
                // )
                .map(|(((pos, uv), normal)/*, vertex_color*/)| ModelVertexData {
                    position: pos.into(),
                    tex_coords: uv.into(),
                    normal: normal.into(),
                    // color: vertex_color.extend(1.0).into(),
                    ..Default::default()
                })
                .collect::<Vec<_>>();
            model_mesh.mesh_data.indices = raw_mesh
                .indices
                // rewind faces to Ccw
                .chunks_exact(3)
                .map(|x| [x[0] as u16, x[2] as u16, x[1] as u16])
                .flatten()
                .collect::<Vec<_>>();
            meshes.push(model_mesh);
        }

        Ok(Model { meshes })
    }

    pub fn aabb(&self) -> Aabb {
        self.meshes
            .iter()
            .fold(self.meshes[0].mesh_data.aabb(), |a, b| {
                a.union(b.mesh_data.aabb())
            })
    }
}
