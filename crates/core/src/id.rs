use std::sync::atomic::{AtomicU64, Ordering};
use uuid::Uuid;

pub trait IdSource: std::fmt::Debug + Send + Sync {
    fn next_uuid(&self) -> Uuid;
}

#[derive(Clone, Copy, Debug)]
pub struct SystemIds;

impl IdSource for SystemIds {
    fn next_uuid(&self) -> Uuid {
        Uuid::now_v7()
    }
}

/// Reproducible identifiers: 1, 2, 3, ...
#[derive(Debug, Default)]
pub struct SequentialIds(AtomicU64);

impl IdSource for SequentialIds {
    fn next_uuid(&self) -> Uuid {
        let previous = self.0.fetch_add(1, Ordering::SeqCst);
        Uuid::from_u128(u128::from(previous) + 1)
    }
}
