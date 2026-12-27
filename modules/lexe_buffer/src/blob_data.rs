//! Immutable Blob parts. File slices share the original descriptor and its
//! expected metadata. Positional reads never advance another reader's cursor.
use lexe_exceptions::{DOMException, DOMExceptionName};
use rquickjs::{Ctx, Error, Result};
use std::{fs::File, io, sync::Arc, time::SystemTime};

#[derive(Clone, rquickjs::JsLifetime)]
enum Source {
    Memory(Arc<Vec<u8>>),
    File(Arc<FileSource>),
}

#[derive(rquickjs::JsLifetime)]
struct FileSource {
    file: File,
    size: u64,
    modified: SystemTime,
}

impl FileSource {
    fn check(&self) -> io::Result<()> {
        let metadata = self.file.metadata()?;
        if metadata.len() != self.size || metadata.modified()? != self.modified {
            return Err(io::Error::other("The source file has changed"));
        }
        Ok(())
    }

    fn read(&self, mut offset: u64, mut output: &mut [u8]) -> io::Result<()> {
        self.check()?;
        while !output.is_empty() {
            #[cfg(unix)]
            let result = std::os::unix::fs::FileExt::read_at(&self.file, output, offset);
            #[cfg(windows)]
            let result = std::os::windows::fs::FileExt::seek_read(&self.file, output, offset);
            match result {
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
                Ok(n) => {
                    offset += n as u64;
                    output = &mut output[n..];
                },
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err),
            }
        }
        self.check()
    }
}

#[derive(Clone, rquickjs::JsLifetime)]
struct Part {
    source: Source,
    offset: usize,
    len: usize,
}

#[derive(Clone, Default, rquickjs::JsLifetime)]
pub(super) struct BlobData {
    parts: Vec<Part>,
    pub len: usize,
    pub file_backed: bool,
}

// This type owns only plain Rust data. Keep JS lifetimes out of Source.
impl BlobData {
    pub fn memory(data: Vec<u8>) -> Self {
        let mut storage = Self::default();
        storage.push_memory(data);
        storage
    }

    pub fn file(file: File) -> io::Result<Self> {
        let metadata = file.metadata()?;
        let size = metadata.len();
        let len = usize::try_from(size).map_err(io::Error::other)?;
        let source = FileSource {
            file,
            size,
            modified: metadata.modified()?,
        };
        Ok(Self {
            parts: vec![Part {
                source: Source::File(Arc::new(source)),
                offset: 0,
                len,
            }],
            len,
            file_backed: true,
        })
    }

    pub fn push_memory(&mut self, data: Vec<u8>) {
        if data.is_empty() {
            return;
        }
        self.len += data.len();
        self.parts.push(Part {
            len: data.len(),
            source: Source::Memory(Arc::new(data)),
            offset: 0,
        });
    }

    pub fn append(&mut self, ctx: &Ctx<'_>, other: &Self) -> Result<()> {
        self.len = self
            .len
            .checked_add(other.len)
            .filter(|len| *len <= i64::MAX as usize)
            .ok_or_else(|| rquickjs::Exception::throw_range(ctx, "Blob is too large"))?;
        self.parts.extend(other.parts.iter().cloned());
        self.file_backed |= other.file_backed;
        Ok(())
    }

    pub fn slice(&self, mut start: usize, mut len: usize) -> Self {
        let mut data = Self::default();
        for part in &self.parts {
            if start >= part.len {
                start -= part.len;
                continue;
            }
            if len == 0 {
                break;
            }
            let n = len.min(part.len - start);
            data.parts.push(Part {
                source: part.source.clone(),
                offset: part.offset + start,
                len: n,
            });
            data.len += n;
            data.file_backed |= matches!(part.source, Source::File(_));
            len -= n;
            start = 0;
        }
        data
    }

    fn read(&self) -> io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        bytes
            .try_reserve_exact(self.len)
            .map_err(io::Error::other)?;
        for part in &self.parts {
            match &part.source {
                Source::Memory(chunk) => {
                    bytes.extend_from_slice(&chunk[part.offset..part.offset + part.len])
                },
                Source::File(source) => {
                    let pos = bytes.len();
                    bytes.resize(pos + part.len, 0);
                    source.read(part.offset as u64, &mut bytes[pos..])?;
                },
            }
        }
        Ok(bytes)
    }

    pub fn read_sync(&self, ctx: &Ctx<'_>) -> Result<Vec<u8>> {
        self.read().map_err(|_| not_readable(ctx))
    }

    pub async fn read_async(&self, ctx: &Ctx<'_>) -> Result<Vec<u8>> {
        if !self.file_backed {
            return self.read_sync(ctx);
        }
        let data = self.clone();
        tokio::task::spawn_blocking(move || data.read())
            .await
            .map_err(|_| not_readable(ctx))?
            .map_err(|_| not_readable(ctx))
    }
}

fn not_readable(ctx: &Ctx<'_>) -> Error {
    match DOMException::new_with_name(
        ctx,
        DOMExceptionName::NotReadableError,
        "The blob could not be read".into(),
    ) {
        Ok(exception) => ctx.throw(exception),
        Err(err) => err,
    }
}
