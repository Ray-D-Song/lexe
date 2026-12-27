//! A child stdio stream can be inherited by another child. During that
//! interval the JS reader must not prefetch bytes meant for the new process.
//! Keep the original nonblocking, restore its ownership when the child exits,
//! and invalidate the view before the OS can recycle the descriptor.
use rquickjs::{Class, Ctx, Object, Result};
use std::{
    io,
    os::fd::{AsRawFd, OwnedFd},
    pin::Pin,
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};

#[derive(Debug)]
struct State {
    fd: i32,
    users: usize,
    waiter: Option<Waker>,
}

#[derive(rquickjs::class::Trace, rquickjs::JsLifetime)]
#[rquickjs::class]
pub struct PipeHandle {
    #[qjs(skip_trace)]
    state: Arc<Mutex<State>>,
}

#[rquickjs::methods]
impl PipeHandle {
    #[qjs(get)]
    pub fn fd(&self) -> i32 {
        self.state.lock().unwrap().fd
    }
}

#[derive(Debug)]
pub struct Lease {
    state: Arc<Mutex<State>>,
    pub fd: OwnedFd,
}

impl PipeHandle {
    pub fn inherit(&self) -> io::Result<Arc<Lease>> {
        let mut state = self.state.lock().unwrap();
        let fd = lexe_utils::io::duplicate_fd(state.fd)?;
        if state.users == 0 {
            set_blocking(fd.as_raw_fd(), true)?;
        }
        state.users += 1;
        Ok(Arc::new(Lease {
            state: self.state.clone(),
            fd,
        }))
    }
}

fn set_blocking(fd: i32, blocking: bool) -> io::Result<()> {
    // SAFETY: fcntl checks the open descriptor. Preserve all status flags
    // other than O_NONBLOCK, which is shared across dup() copies.
    unsafe {
        let flags = libc::fcntl(fd, libc::F_GETFL);
        if flags < 0 {
            return Err(io::Error::last_os_error());
        }
        let flags = if blocking {
            flags & !libc::O_NONBLOCK
        } else {
            flags | libc::O_NONBLOCK
        };
        if libc::fcntl(fd, libc::F_SETFL, flags) < 0 {
            return Err(io::Error::last_os_error());
        }
    }
    Ok(())
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut state = self.state.lock().unwrap();
        state.users -= 1;
        if state.users == 0 {
            let _ = set_blocking(self.fd.as_raw_fd(), false);
            if let Some(waker) = state.waiter.take() {
                drop(state);
                waker.wake();
            }
        }
    }
}

pub struct Pipe<T> {
    state: Arc<Mutex<State>>,
    inner: T,
}

pub fn attach<'js, T: AsRawFd>(ctx: &Ctx<'js>, obj: &Object<'js>, inner: T) -> Result<Pipe<T>> {
    let state = Arc::new(Mutex::new(State {
        fd: inner.as_raw_fd(),
        users: 0,
        waiter: None,
    }));
    let handle = Class::instance(
        ctx.clone(),
        PipeHandle {
            state: state.clone(),
        },
    )?;
    obj.set("_handle", handle)?;
    Ok(Pipe { state, inner })
}

impl<T> Drop for Pipe<T> {
    fn drop(&mut self) {
        self.state.lock().unwrap().fd = -1;
    }
}

impl<T> Pipe<T> {
    fn inherited(&self, cx: &Context<'_>) -> bool {
        let mut state = self.state.lock().unwrap();
        if state.users == 0 {
            return false;
        }
        state.waiter = Some(cx.waker().clone());
        true
    }
}
impl<T: AsyncRead + Unpin> AsyncRead for Pipe<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.inherited(cx) {
            return Poll::Pending;
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for Pipe<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        if self.inherited(cx) {
            return Poll::Pending;
        }
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}
