//! Cooperative foreground service for a reference controller binding.

use crate::classic::inbox::{DrainError, Inbox, PACKETS};
use crate::module::Module;
use core::num::NonZeroU32;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Progress {
    pub worker_steps: u32,
    pub inbound_packets: u32,
    pub last_worker_status: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Inbox(DrainError),
    Worker,
}

/// Deliver at most one inbox capacity after an operation that may have
/// enqueued controller callbacks. Return true if a packet was delivered.
pub fn drain(
    inbox: &Inbox,
    module: &mut Module,
    now: u64,
    progress: &mut Progress,
) -> Result<bool, DrainError> {
    let mut delivered = false;
    for _ in 0..PACKETS {
        if !inbox.drain_one(module, now)? {
            break;
        }
        delivered = true;
        progress.inbound_packets = progress.inbound_packets.saturating_add(1);
    }
    Ok(delivered)
}

/// Call a verified, nonblocking controller worker. Its return of one
/// requests another step and zero reports an empty work queue. Service at
/// most one inbox capacity before each worker call and after the last one.
/// Yield when a drain fills the L2CAP input queue. On a later pass with
/// deferred input, a verified single-callback worker can use a free slot.
/// The board keeps the controller live and serializes foreground calls.
/// The returned work hint can change if an IRQ arrives.
pub fn poll(
    inbox: &Inbox,
    module: &mut Module,
    now: u64,
    budget: NonZeroU32,
    mut worker: impl FnMut() -> i32,
    progress: &mut Progress,
) -> Result<bool, Error> {
    *progress = Progress::default();
    let mut worker_pending = true;
    loop {
        let delivered = drain(inbox, module, now, progress).map_err(Error::Inbox)?;
        let inbox_pending = inbox.needs_service();
        if delivered && worker_pending && (inbox_pending || module.radio().input_full()) {
            return Ok(true);
        }
        let can_step = !inbox_pending || inbox.can_step_blocked_worker();
        if progress.worker_steps == budget.get() || !worker_pending || !can_step {
            return Ok((worker_pending && can_step) || inbox.runnable(module));
        }
        progress.last_worker_status = worker();
        progress.worker_steps += 1;
        worker_pending = match progress.last_worker_status {
            0 => false,
            1 => true,
            _ => {
                module.lose_controller_transport();
                return Err(Error::Worker);
            }
        };
    }
}
