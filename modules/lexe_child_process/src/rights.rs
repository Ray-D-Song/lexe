//! Pass socket descriptors on the existing Unix IPC stream. Ancillary data
//! can arrive together with bytes from adjacent packets. Keep both in FIFO
//! order and consume a descriptor only for a frame carrying a handle tag.
use std::{
    collections::VecDeque,
    io, mem,
    os::fd::{AsRawFd, FromRawFd, OwnedFd},
    pin::Pin,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, Interest, ReadBuf},
    net::unix::{OwnedReadHalf, OwnedWriteHalf},
};

pub const SOCKET: u8 = 6;
pub const SERVER: u8 = 7;
pub const UDP4: u8 = 8;
pub const UDP6: u8 = 9;
pub const TRANSFER: u8 = 10;
pub const LEASE: u8 = 11;
pub const JSON_MARKER: u8 = 0x1e;

#[derive(Debug)]
pub struct Handle {
    pub kind: u8,
    pub fd: OwnedFd,
}

// cmsghdr alignment differs between Darwin and Linux. The array is large
// enough for one header plus its payload on both, with padding.
#[repr(C)]
union Control {
    _align: mem::ManuallyDrop<libc::cmsghdr>,
    bytes: [u8; 64],
}

pub struct Reader {
    stream: OwnedReadHalf,
    descriptors: VecDeque<OwnedFd>,
}

impl Reader {
    pub fn new(stream: OwnedReadHalf) -> Self {
        Self {
            stream,
            descriptors: VecDeque::new(),
        }
    }

    pub fn take_handle(&mut self, kind: u8) -> io::Result<Handle> {
        let fd = self
            .descriptors
            .pop_front()
            .ok_or(io::ErrorKind::InvalidData)?;
        Ok(Handle { kind, fd })
    }
}

impl AsyncRead for Reader {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if buf.remaining() == 0 {
            return Poll::Ready(Ok(()));
        }
        let this = self.get_mut();
        let stream = this.stream.as_ref();
        loop {
            std::task::ready!(stream.poll_read_ready(cx))?;
            let result = stream.try_io(Interest::READABLE, || {
                // SAFETY: recvmsg writes at most the length in iov_len. The
                // buffers and aligned control storage outlive this syscall.
                unsafe {
                    let data = buf.unfilled_mut();
                    let mut iov = libc::iovec {
                        iov_base: data.as_mut_ptr().cast(),
                        iov_len: data.len(),
                    };
                    let mut ctrl = Control { bytes: [0; 64] };
                    let mut header: libc::msghdr = mem::zeroed();
                    header.msg_iov = &mut iov;
                    header.msg_iovlen = 1;
                    header.msg_control = ctrl.bytes.as_mut_ptr().cast();
                    header.msg_controllen = mem::size_of::<Control>() as _;
                    #[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
                    let flags = libc::MSG_CMSG_CLOEXEC;
                    #[cfg(not(any(
                        target_os = "linux",
                        target_os = "android",
                        target_os = "freebsd"
                    )))]
                    let flags = 0;
                    let n = libc::recvmsg(stream.as_raw_fd(), &mut header, flags);
                    if n < 0 {
                        return Err(io::Error::last_os_error());
                    }
                    let mut cmsg = libc::CMSG_FIRSTHDR(&header);
                    while !cmsg.is_null() {
                        if (*cmsg).cmsg_level == libc::SOL_SOCKET
                            && (*cmsg).cmsg_type == libc::SCM_RIGHTS
                        {
                            let len = ((*cmsg).cmsg_len as usize)
                                .saturating_sub(libc::CMSG_LEN(0) as usize);
                            for i in 0..len / mem::size_of::<i32>() {
                                let raw =
                                    libc::CMSG_DATA(cmsg).cast::<i32>().add(i).read_unaligned();
                                let fd = OwnedFd::from_raw_fd(raw);
                                if flags == 0
                                    && libc::fcntl(raw, libc::F_SETFD, libc::FD_CLOEXEC) < 0
                                {
                                    return Err(io::Error::last_os_error());
                                }
                                this.descriptors.push_back(fd);
                            }
                        }
                        cmsg = libc::CMSG_NXTHDR(&header, cmsg);
                    }
                    if header.msg_flags & libc::MSG_CTRUNC != 0 || this.descriptors.len() > 256 {
                        return Err(io::ErrorKind::InvalidData.into());
                    }
                    Ok(n as usize)
                }
            });
            match result {
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                    ) =>
                {
                    continue
                },
                Err(e) => return Poll::Ready(Err(e)),
                Ok(n) => {
                    // SAFETY: recvmsg initialized n bytes of the unfilled tail.
                    unsafe {
                        buf.assume_init(n);
                    }
                    buf.advance(n);
                    return Poll::Ready(Ok(()));
                },
            }
        }
    }
}

// A cluster lease is closed as soon as bind/listen duplicates it. Dropping a
// message or a cancelled request also closes its descriptor.
#[derive(rquickjs::class::Trace, rquickjs::JsLifetime)]
#[rquickjs::class]
pub struct Lease {
    #[qjs(skip_trace)]
    pub fd: Option<OwnedFd>,
}
#[rquickjs::methods]
impl Lease {
    #[qjs(get)]
    fn fd(&self) -> i32 {
        self.fd.as_ref().map_or(-1, AsRawFd::as_raw_fd)
    }
    fn close(
        &mut self,
        cb: rquickjs::prelude::Opt<rquickjs::Function<'_>>,
    ) -> rquickjs::Result<()> {
        self.fd.take();
        if let Some(cb) = cb.0 {
            cb.defer(())?;
        }
        Ok(())
    }
}

pub fn try_write(
    writer: &OwnedWriteHalf,
    bytes: &[u8],
    handle: Option<&Handle>,
) -> io::Result<usize> {
    let stream = writer.as_ref();
    let Some(handle) = handle else {
        // SAFETY: the nonblocking stream remains open for the entire write.
        let n = unsafe { libc::send(stream.as_raw_fd(), bytes.as_ptr().cast(), bytes.len(), 0) };
        return if n < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(n as usize)
        };
    };
    // SAFETY: sendmsg only reads bytes. All pointer fields reference
    // local allocations valid until it returns. A partial send still
    // transfers the descriptor, so write the remaining bytes normally.
    unsafe {
        let mut ctrl = Control { bytes: [0; 64] };
        let mut iov = libc::iovec {
            iov_base: bytes.as_ptr().cast_mut().cast(),
            iov_len: bytes.len(),
        };
        let mut header: libc::msghdr = mem::zeroed();
        header.msg_iov = &mut iov;
        header.msg_iovlen = 1;
        header.msg_control = ctrl.bytes.as_mut_ptr().cast();
        let len = mem::size_of::<i32>() as u32;
        header.msg_controllen = libc::CMSG_SPACE(len) as _;
        let cmsg = libc::CMSG_FIRSTHDR(&header);
        (*cmsg).cmsg_level = libc::SOL_SOCKET;
        (*cmsg).cmsg_type = libc::SCM_RIGHTS;
        (*cmsg).cmsg_len = libc::CMSG_LEN(len) as _;
        libc::CMSG_DATA(cmsg)
            .cast::<i32>()
            .write_unaligned(handle.fd.as_raw_fd());
        let n = libc::sendmsg(stream.as_raw_fd(), &header, 0);
        if n < 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(n as usize)
        }
    }
}

pub async fn write(
    writer: &OwnedWriteHalf,
    mut bytes: &[u8],
    mut handle: Option<Handle>,
) -> io::Result<()> {
    let stream = writer.as_ref();
    while !bytes.is_empty() {
        stream.writable().await?;
        match stream.try_io(Interest::WRITABLE, || {
            try_write(writer, bytes, handle.as_ref())
        }) {
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) =>
            {
                continue
            },
            Err(e) => return Err(e),
            Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
            Ok(n) => {
                handle = None;
                bytes = &bytes[n..];
            },
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::UnixStream,
    };

    #[tokio::test]
    async fn descriptor_is_delivered_once_across_partial_reads_and_writes() {
        let (a, b) = UnixStream::pair().unwrap();
        let (_, tx) = a.into_split();
        let (rx, _keep_alive) = b.into_split();
        let mut reader = Reader::new(rx);
        let (mut peer, fd) = UnixStream::pair().unwrap();
        let handle = Handle {
            kind: SOCKET,
            fd: fd.into_std().unwrap().into(),
        };
        let frame = vec![7u8; 1024 * 1024];
        let send = write(&tx, &frame, Some(handle));
        let receive = async {
            assert_eq!(reader.read_u8().await.unwrap(), 7);
            let handle = reader.take_handle(SOCKET).unwrap();
            let mut stream = UnixStream::from_std(handle.fd.into()).unwrap();
            peer.write_all(b"a").await.unwrap();
            assert_eq!(stream.read_u8().await.unwrap(), b'a');
            let mut rest = vec![0; frame.len() - 1];
            reader.read_exact(&mut rest).await.unwrap();
            assert_eq!(rest, frame[1..]);
            assert!(reader.take_handle(SOCKET).is_err());
        };
        let (sent, ()) = tokio::join!(send, receive);
        sent.unwrap();
    }
}
