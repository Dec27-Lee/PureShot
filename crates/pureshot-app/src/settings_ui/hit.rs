//! 设置中心命中测试。

use pureshot_core::PhysicalPoint;

use super::{ControlId, HitItem};

pub(super) fn hit_control(hits: &[HitItem], pt: PhysicalPoint) -> Option<ControlId> {
    hits.iter()
        .rev()
        .find(|h| h.rect.contains(pt))
        .map(|h| h.id)
}
