// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::FileTypeExt;
use std::{
    collections::VecDeque,
    fs::FileType,
    path::{Path, PathBuf},
};

use crate::realpath::RealpathOptions;
use lexe_context::CtxExtension;
use lexe_path::join_path;
use rquickjs::{
    atom::PredefinedAtom, function::Rest, prelude::Opt, Array, CatchResultExt, Class, Coerced, Ctx,
    Exception, FromJs, Function, IntoJs, Result, ThrowResultExt, Value,
};

use crate::errors::{throw_fs_error, FsCallback};

use crate::constants::{
    UV_DIRENT_BLOCK, UV_DIRENT_CHAR, UV_DIRENT_DIR, UV_DIRENT_FIFO, UV_DIRENT_FILE, UV_DIRENT_LINK,
    UV_DIRENT_SOCKET, UV_DIRENT_UNKNOWN,
};

#[derive(rquickjs::class::Trace, rquickjs::JsLifetime)]
#[rquickjs::class]
pub struct Dirent {
    kind: i32,
}

impl Dirent {
    pub(crate) fn new(file: FileType) -> Self {
        let kind = if file.is_file() {
            UV_DIRENT_FILE
        } else if file.is_dir() {
            UV_DIRENT_DIR
        } else if file.is_symlink() {
            UV_DIRENT_LINK
        } else {
            #[cfg(unix)]
            {
                if file.is_fifo() {
                    UV_DIRENT_FIFO
                } else if file.is_socket() {
                    UV_DIRENT_SOCKET
                } else if file.is_char_device() {
                    UV_DIRENT_CHAR
                } else if file.is_block_device() {
                    UV_DIRENT_BLOCK
                } else {
                    UV_DIRENT_UNKNOWN
                }
            }
            #[cfg(not(unix))]
            {
                UV_DIRENT_UNKNOWN
            }
        };
        Self { kind }
    }
}

#[rquickjs::methods(rename_all = "camelCase")]
impl Dirent {
    #[qjs(constructor)]
    pub fn construct<'js>(
        ctx: Ctx<'js>,
        name: Opt<Value<'js>>,
        kind: Opt<Value<'js>>,
        parent: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let kind = kind
            .0
            .and_then(|v| v.as_number())
            .filter(|n| n.fract() == 0.0)
            .map(|n| n as i32)
            .unwrap_or(UV_DIRENT_UNKNOWN);
        let entry = Class::instance(ctx, Self { kind })?;
        entry.set(PredefinedAtom::Name, name.0)?;
        entry.set("parentPath", parent.0)?;
        Ok(entry)
    }

    pub fn is_file(&self) -> bool {
        self.kind == UV_DIRENT_FILE
    }
    pub fn is_directory(&self) -> bool {
        self.kind == UV_DIRENT_DIR
    }
    pub fn is_symbolic_link(&self) -> bool {
        self.kind == UV_DIRENT_LINK
    }
    #[qjs(rename = "isFIFO")]
    pub fn is_fifo(&self) -> bool {
        self.kind == UV_DIRENT_FIFO
    }
    pub fn is_block_device(&self) -> bool {
        self.kind == UV_DIRENT_BLOCK
    }
    pub fn is_character_device(&self) -> bool {
        self.kind == UV_DIRENT_CHAR
    }
    pub fn is_socket(&self) -> bool {
        self.kind == UV_DIRENT_SOCKET
    }
}

struct ReadDirItem {
    path: PathBuf,
    file_type: Option<FileType>,
}

// Preserve the view supplied by the caller as the public parent. The OS
// gets a private copy of the path bytes, never a lossy UTF-8 conversion.
pub(crate) struct DirectoryPath<'js> {
    native: PathBuf,
    parent: Value<'js>,
}

impl<'js> FromJs<'js> for DirectoryPath<'js> {
    fn from_js(ctx: &Ctx<'js>, value: Value<'js>) -> Result<Self> {
        let native = crate::realpath::file_path(ctx, value.clone())?;
        let parent = if Class::<lexe_url::url_class::URL>::from_value(&value).is_ok() {
            native.to_string_lossy().as_ref().into_js(ctx)?
        } else {
            value
        };
        Ok(Self { native, parent })
    }
}

pub(crate) struct ReadDir<'js> {
    items: Vec<ReadDirItem>,
    root: DirectoryPath<'js>,
    encoding: RealpathOptions,
    needs_string_path: bool,
}

impl<'js> ReadDir<'js> {
    fn join_error(&self, ctx: &Ctx<'js>) -> Result<Option<&'static str>> {
        if !self.needs_string_path {
            return Ok(None);
        }
        let path = &self.root.parent;
        let message = if path.is_string() || lexe_buffer::is_buffer(ctx.clone(), path.clone())? {
            r#"The "path" argument must be of type string. Received an instance of Buffer"#
        } else {
            r#"The "path" argument must be of type string. Received an instance of Uint8Array"#
        };
        Ok(Some(message))
    }

    // An open Dir only joins names when read() reaches a subdirectory.
    pub(crate) fn for_handle(
        mut self,
        ctx: &Ctx<'js>,
    ) -> Result<(Value<'js>, Self, Option<&'static str>)> {
        let join_error = self.join_error(ctx)?;
        self.needs_string_path = false;
        Ok((self.root.parent.clone(), self, join_error))
    }
}

impl<'js> IntoJs<'js> for ReadDir<'js> {
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        if let Some(message) = self.join_error(ctx)? {
            return Err(crate::fd_sync::throw_invalid_arg_type(ctx, message));
        }
        let arr = Array::new(ctx.clone())?;
        for (index, item) in self.items.into_iter().enumerate() {
            // A directory entry always comes from the directory tree under `root`.
            // Strip components, never a byte count (e.g. "./" vs "." or "/").
            let relative = item
                .path
                .strip_prefix(&self.root.native)
                .map_err(|_| Exception::throw_message(ctx, "Invalid directory entry path"))?;
            let name = if item.file_type.is_some() {
                relative
                    .file_name()
                    .ok_or_else(|| Exception::throw_message(ctx, "Invalid directory entry name"))?
            } else {
                relative.as_os_str()
            };
            #[cfg(unix)]
            let bytes = name.as_bytes().to_vec();
            #[cfg(not(unix))]
            let bytes = name.to_string_lossy().as_bytes().to_vec();
            let name_val = self.encoding.encode(ctx, bytes)?;
            if let Some(file_type) = item.file_type {
                let dirent = Dirent::new(file_type);

                let dirent = Class::instance(ctx.clone(), dirent)?;
                dirent.set(PredefinedAtom::Name, name_val)?;
                // Preserve the caller's spelling for direct children. Node
                // joins (and normalizes) each nested directory as it recurses.
                if let Some(parent) = relative.parent().filter(|p| !p.as_os_str().is_empty()) {
                    dirent.set(
                        "parentPath",
                        join_path([
                            self.root.native.to_string_lossy().as_ref(),
                            &parent.to_string_lossy(),
                        ]),
                    )?;
                } else {
                    dirent.set("parentPath", self.root.parent.clone())?;
                }
                arr.set(index, dirent)?;
            } else {
                arr.set(index, name_val)?;
            }
        }
        arr.into_js(ctx)
    }
}

// Async native functions normally start on the first poll. Read the caller's
// options now, including getters, but deliver any exception through the promise.
pub(crate) fn readdir_promise<'js>(
    ctx: Ctx<'js>,
    path: Opt<Value<'js>>,
    options: Opt<Value<'js>>,
) -> impl std::future::Future<Output = Result<ReadDir<'js>>> {
    let request = (|| {
        let path = DirectoryPath::from_js(
            &ctx,
            path.0.unwrap_or_else(|| Value::new_undefined(ctx.clone())),
        )?;
        let options = directory_options(&ctx, &path, options, Api::Promise)?;
        Ok((path, options))
    })()
    .catch(&ctx);
    async move {
        let (path, options) = request.throw(&ctx)?;
        read_entries(&ctx, path, options, Api::Promise).await
    }
}

pub(crate) async fn read_dir<'js>(
    ctx: Ctx<'js>,
    path: DirectoryPath<'js>,
    options: Opt<Value<'js>>,
) -> Result<ReadDir<'js>> {
    let opts = directory_options(&ctx, &path, options, Api::Promise)?;
    read_entries(&ctx, path, opts, Api::Promise).await
}

#[derive(Clone, Copy, PartialEq)]
enum Api {
    Sync,
    Callback,
    Promise,
}

impl DirectoryOptions {
    fn scan(&self, root: &Path, api: Api) -> std::io::Result<Vec<ReadDirItem>> {
        // Sort one listing at a time. Sorting the flattened paths would
        // insert descendants between siblings. Queue indices, not paths.
        let mut items: Vec<ReadDirItem> = Vec::with_capacity(64);
        let mut pending: VecDeque<usize> = VecDeque::new();
        let mut directory = root;
        loop {
            let start = items.len();
            for entry in std::fs::read_dir(directory)? {
                let entry = entry?;
                // Preserve the file type from enumeration. A second lookup
                // by name could observe a different file after a rename.
                let file_type = (self.with_file_types || self.descend)
                    .then(|| entry.file_type())
                    .transpose()?;
                items.push(ReadDirItem {
                    path: entry.path(),
                    file_type,
                });
            }
            items[start..].sort_unstable_by(|a, b| a.path.as_os_str().cmp(b.path.as_os_str()));
            if !self.descend {
                break;
            }
            for (index, entry) in items.iter_mut().enumerate().skip(start) {
                if entry.file_type.is_some_and(|kind| kind.is_dir()) {
                    pending.push_back(index);
                }
                if !self.with_file_types {
                    entry.file_type = None;
                }
            }
            // Node's promises API visits the last discovered directory
            // first. Sync and callback traversal use a FIFO queue.
            let next = if api == Api::Promise {
                pending.pop_back()
            } else {
                pending.pop_front()
            };
            let Some(next) = next else { break };
            directory = &items[next].path;
        }
        Ok(items)
    }

    fn finish<'js>(
        self,
        root: DirectoryPath<'js>,
        items: Vec<ReadDirItem>,
        api: Api,
    ) -> ReadDir<'js> {
        // With Dirents, the promise implementation only joins directories.
        // The other forms join every entry, including files.
        let needs_string_path = self.recursive_buffer
            && items
                .iter()
                .any(|item| api != Api::Promise || item.file_type.is_none_or(|kind| kind.is_dir()));
        ReadDir {
            items,
            root,
            encoding: self.encoding,
            needs_string_path,
        }
    }
}

async fn read_entries<'js>(
    ctx: &Ctx<'js>,
    root: DirectoryPath<'js>,
    options: DirectoryOptions,
    api: Api,
) -> Result<ReadDir<'js>> {
    let _event = crate::trace::request("scandir");
    crate::realpath::authorize(ctx, &root.native, false)?;
    let path = root.native.clone();
    let result =
        tokio::task::spawn_blocking(move || options.scan(&path, api).map(|items| (options, items)))
            .await
            .map_err(std::io::Error::other)
            .and_then(|result| result);
    let (options, entries) = result
        .map_err(|err| throw_fs_error(ctx, err, "scandir", &root.native.to_string_lossy()))?;
    Ok(options.finish(root, entries, api))
}

/// Callback-style `fs.readdir(path[, options], callback)`.
pub(crate) fn readdir_callback<'js>(
    ctx: Ctx<'js>,
    path: DirectoryPath<'js>,
    args: Rest<Value<'js>>,
) -> Result<()> {
    let mut args = args.0;
    let (options, callback) = match args.len() {
        0 => {
            return Err(Exception::throw_type(
                &ctx,
                "The \"cb\" argument must be of type function",
            ));
        },
        1 => {
            let only = args.remove(0);
            if only.as_function().is_some() {
                (None, Function::from_js(&ctx, only)?)
            } else {
                return Err(Exception::throw_type(
                    &ctx,
                    "The \"cb\" argument must be of type function",
                ));
            }
        },
        _ => {
            let maybe_opts = args.remove(0);
            if maybe_opts.as_function().is_some() {
                (None, Function::from_js(&ctx, maybe_opts)?)
            } else {
                let opts = if maybe_opts.is_null() || maybe_opts.is_undefined() {
                    None
                } else {
                    Some(maybe_opts)
                };
                let callback = Function::from_js(&ctx, args.remove(0)).map_err(|_| {
                    Exception::throw_type(&ctx, "The \"cb\" argument must be of type function")
                })?;
                (opts, callback)
            }
        },
    };

    let opts = directory_options(&ctx, &path, Opt(options), Api::Callback)?;
    let callback = FsCallback::new(&ctx, callback)?;
    ctx.clone().spawn_exit_simple(async move {
        let result = read_entries(&ctx, path, opts, Api::Callback)
            .await
            .and_then(|entries| entries.into_js(&ctx));
        let outcome = match result {
            Ok(value) => Ok(value),
            Err(err) if err.is_exception() => Err(Exception::from_js(&ctx, ctx.catch())?),
            Err(err) => return Err(err),
        };
        callback.finish(&ctx, outcome)
    });

    Ok(())
}

pub(crate) fn read_dir_sync<'js>(
    ctx: Ctx<'js>,
    path: DirectoryPath<'js>,
    options: Opt<Value<'js>>,
) -> Result<ReadDir<'js>> {
    let _event = crate::trace::sync("fs.sync.readdir");
    let opts = directory_options(&ctx, &path, options, Api::Sync)?;
    crate::realpath::authorize(&ctx, &path.native, false)?;
    let items = opts.scan(&path.native, Api::Sync).map_err(|err| {
        crate::errors::sync_error(
            &ctx,
            err,
            "scandir",
            &path.native.to_string_lossy(),
            "readdirSync",
        )
    })?;
    Ok(opts.finish(path, items, Api::Sync))
}

struct DirectoryOptions {
    with_file_types: bool,
    encoding: RealpathOptions,
    descend: bool,
    recursive_buffer: bool,
}

fn directory_options<'js>(
    ctx: &Ctx<'js>,
    path: &DirectoryPath<'js>,
    options: Opt<Value<'js>>,
    api: Api,
) -> Result<DirectoryOptions> {
    let options = options.0.filter(|v| !v.is_function());
    let encoding = crate::realpath::parse_options(ctx, options.clone())?;
    let (with_file_types, is_recursive) =
        if let Some(object) = options.as_ref().and_then(Value::as_object) {
            crate::read_file::signal_from_options(ctx, object.as_value())?;
            // Only the promise form tests recursive for truthiness. The
            // synchronous and callback APIs require a boolean when supplied.
            let recursive: Value = object.get("recursive")?;
            if api != Api::Promise
                && !recursive.is_null()
                && !recursive.is_undefined()
                && !recursive.is_bool()
            {
                return Err(lexe_utils::error::invalid_arg(
                    ctx,
                    "options.recursive",
                    "boolean",
                    Some(&recursive),
                ));
            }
            (
                object.get::<_, Coerced<bool>>("withFileTypes")?.0,
                Coerced::<bool>::from_js(ctx, recursive)?.0,
            )
        } else {
            (false, false)
        };

    // Check the directory itself first, so ENOENT and an empty listing
    // take precedence over the string-only path.join used for recursion.
    let recursive_buffer = is_recursive && (!path.parent.is_string() || encoding.is_buffer());
    Ok(DirectoryOptions {
        with_file_types,
        encoding,
        descend: is_recursive && !recursive_buffer,
        recursive_buffer,
    })
}
