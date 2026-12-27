//! Idle timers are shared with a session's streams so reads and writes
//! refresh the connection deadline without creating a new task per frame.
use std::{cell::RefCell, rc::Rc, time::Duration};

use lexe_context::CtxExtension;
use rquickjs::{Ctx, Result};
use tokio::{sync::watch, time::Instant};

#[derive(Clone, Default)]
pub struct IdleTimeout(Rc<RefCell<Option<watch::Sender<Instant>>>>);

impl IdleTimeout {
    pub fn touch(&self) {
        if let Some(tx) = self.0.borrow().as_ref() {
            tx.send_replace(Instant::now());
        }
    }

    pub fn cancel(&self) {
        self.0.borrow_mut().take();
    }

    pub fn arm<'js>(&self, ctx: &Ctx<'js>, ms: u64, fire: impl FnOnce() -> Result<()> + 'js) {
        self.arm_with_progress(ctx, ms, || false, fire);
    }

    // For transports that queue a large write, a busy socket may make
    // progress for many intervals without another JS write or read.
    pub fn arm_with_progress<'js>(
        &self,
        ctx: &Ctx<'js>,
        ms: u64,
        mut progressed: impl FnMut() -> bool + 'js,
        fire: impl FnOnce() -> Result<()> + 'js,
    ) {
        self.cancel();
        if ms == 0 {
            return;
        }
        let duration = Duration::from_millis(ms.min(i32::MAX as u64));
        let (tx, mut activity) = watch::channel(Instant::now());
        *self.0.borrow_mut() = Some(tx);
        ctx.spawn_exit_simple(async move {
            let mut deadline = *activity.borrow_and_update() + duration;
            loop {
                tokio::select! {
                    biased;
                    changed = activity.changed() => {
                        if changed.is_err() { return Ok(()); }
                        deadline = *activity.borrow_and_update() + duration;
                    }
                    _ = tokio::time::sleep_until(deadline) => {
                        if !progressed() { return fire(); }
                        deadline = Instant::now() + duration;
                    },
                }
            }
        });
    }
}
