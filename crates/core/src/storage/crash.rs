use std::sync::{
    LazyLock,
    atomic::{AtomicU32, Ordering},
};

static PLAN: LazyLock<Option<(u32, bool)>> = LazyLock::new(|| {
    let plan = std::env::var("REN_CRASH_AT").ok()?;
    let (at, moment) = plan.split_once(':')?;
    Some((at.parse().ok()?, moment == "after"))
});
static WRITES: AtomicU32 = AtomicU32::new(0);

pub(super) fn point(written: bool, after: bool, step: &str) {
    let Some((at, wanted)) = *PLAN else {
        return;
    };
    if !written {
        return;
    }
    let count = WRITES.fetch_add(u32::from(!after), Ordering::SeqCst) + u32::from(!after);
    if after == wanted {
        eprintln!("write {count} {step}");
        if count == at {
            std::process::abort();
        }
    }
}
