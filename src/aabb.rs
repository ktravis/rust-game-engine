use glam::Vec3;

use crate::transform::Transform3D;

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Aabb {
    min: Vec3,
    max: Vec3,
}

trait Vec3Ext {
    fn lte(&self, other: Vec3) -> bool;
    fn gte(&self, other: Vec3) -> bool;
}

impl Vec3Ext for Vec3 {
    fn lte(&self, other: Vec3) -> bool {
        self.x <= other.x && self.y <= other.y && self.z <= other.z
    }

    fn gte(&self, other: Vec3) -> bool {
        self.x >= other.x && self.y >= other.y && self.z >= other.z
    }
}

impl Aabb {
    pub fn new(min: Vec3, max: Vec3) -> Self {
        assert!(min.lte(max));
        assert_ne!(min, max);
        Self { min, max }
    }

    pub fn for_points(mut points: impl Iterator<Item = Vec3>) -> Self {
        let first = points.next().expect("points is not empty");
        let mut min = first;
        let mut max = first;
        for p in points {
            min = Vec3::new(min.x.min(p.x), min.y.min(p.y), min.z.min(p.z));
            max = Vec3::new(max.x.max(p.x), max.y.max(p.y), max.z.max(p.z));
        }
        Self::new(min, max)
    }

    pub fn contains_point(&self, p: Vec3) -> bool {
        p.gte(self.min) && p.lte(self.max)
    }

    pub fn union(&self, other: Self) -> Self {
        Self::new(self.min.min(other.min), self.max.max(other.max))
    }

    pub fn as_transform3d(&self) -> Transform3D {
        Transform3D {
            position: self.min,
            scale: self.max - self.min,
            ..Default::default()
        }
    }
}

impl From<(Vec3, Vec3)> for Aabb {
    fn from((min, max): (Vec3, Vec3)) -> Self {
        Self::new(min, max)
    }
}

impl Default for Aabb {
    fn default() -> Self {
        Self {
            min: Vec3::splat(-1.0),
            max: Vec3::splat(1.0),
        }
    }
}
