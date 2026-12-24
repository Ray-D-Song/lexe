//! ClientRequest is synchronous. Keep writes until Hyper polls for them,
//! accounting in bytes (including writes made after write() returns false).
//! Only the JS thread may emit drain. The transport can run on another thread.
use std::{
    collections::VecDeque,
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
};

use bytes::Bytes;
use hyper::body::{Body, Frame};
use tokio::sync::Notify;

use crate::HyperBodyError;

#[derive(Default)]
struct Pending {
    chunks: VecDeque<Bytes>,
    bytes: usize,
    need_drain: bool,
    ended: bool,
    corked: usize,
    reader: Option<Waker>,
}

#[derive(Default)]
pub(super) struct Upload {
    pending: Mutex<Pending>,
    pub drain: Notify,
}

impl Upload {
    pub fn cork(&self) {
        let mut pending = self.pending.lock().unwrap();
        if !pending.ended {
            pending.corked += 1;
        }
    }

    pub fn uncork(&self) {
        let mut pending = self.pending.lock().unwrap();
        pending.corked = pending.corked.saturating_sub(1);
        if pending.corked == 0 {
            let reader = pending.reader.take();
            drop(pending);
            if let Some(w) = reader {
                w.wake();
            }
        }
    }

    pub fn corked(&self) -> usize {
        self.pending.lock().unwrap().corked
    }

    pub fn write(&self, data: Vec<u8>, high_water_mark: usize) -> bool {
        let mut pending = self.pending.lock().unwrap();
        if pending.ended {
            return false;
        }
        if !data.is_empty() {
            pending.bytes += data.len();
            pending.chunks.push_back(Bytes::from(data));
        }
        let writable = pending.bytes < high_water_mark || pending.bytes == 0;
        pending.need_drain |= !writable;
        let reader = pending.reader.take();
        drop(pending);
        if let Some(w) = reader {
            w.wake();
        }
        writable
    }

    pub fn finish(&self, discard: bool) {
        let mut pending = self.pending.lock().unwrap();
        pending.ended = true;
        pending.corked = 0;
        pending.need_drain = false;
        if discard {
            pending.chunks.clear();
            pending.bytes = 0;
        }
        let reader = pending.reader.take();
        drop(pending);
        if let Some(w) = reader {
            w.wake();
        }
    }

    pub fn len(&self) -> usize {
        self.pending.lock().unwrap().bytes
    }

    pub fn need_drain(&self) -> bool {
        self.pending.lock().unwrap().need_drain
    }

    pub fn take_drain(&self) -> bool {
        let mut pending = self.pending.lock().unwrap();
        pending.bytes == 0 && std::mem::take(&mut pending.need_drain)
    }
}

pub(super) struct UploadBody(pub Arc<Upload>);

impl Body for UploadBody {
    type Data = Bytes;
    type Error = HyperBodyError;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let mut pending = self.0.pending.lock().unwrap();
        if pending.corked > 0 {
            pending.reader = Some(cx.waker().clone());
            return Poll::Pending;
        }
        if let Some(chunk) = pending.chunks.pop_front() {
            pending.bytes -= chunk.len();
            if pending.bytes == 0 && pending.need_drain {
                self.0.drain.notify_one();
            }
            Poll::Ready(Some(Ok(Frame::data(chunk))))
        } else if pending.ended {
            Poll::Ready(None)
        } else {
            pending.reader = Some(cx.waker().clone());
            Poll::Pending
        }
    }
}
