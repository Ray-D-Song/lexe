// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;
#[cfg(unix)]
use std::os::unix::fs::FileTypeExt;
use std::{fs::FileType, path::PathBuf};

use crate::realpath::RealpathOptions;
use lexe_context::CtxExtension;
use lexe_path::join_path;
use lexe_utils::fs::DirectoryWalker;
use rquickjs::{
    atom::PredefinedAtom, function::Rest, prelude::Opt, Array, Class, Ctx, Exception, FromJs,
    Function, IntoJs, Result, Value,
};

use crate::errors::{create_fs_error, throw_fs_error, FsCallback};

#[derive(rquickjs::class::Trace, rquickjs::JsLifetime)]
#[rquickjs::class]
pub struct Dirent {
    #[qjs(skip_trace)]
    file_type: FileType,
}

impl Dirent {
    #[allow(dead_code)]
    pub(crate) fn new(file_type: FileType) -> Self {
        Self { file_type }
    }
}

#[rquickjs::methods(rename_all = "camelCase")]
impl Dirent {
    pub fn is_file(&self) -> bool {
        self.file_type.is_file()
    }
    pub fn is_directory(&self) -> bool {
        self.file_type.is_dir()
    }

    pub fn is_symbolic_link(&self) -> bool {
        self.file_type.is_symlink()
    }

    #[qjs(rename = "isFIFO")]
    pub fn is_fifo(&self) -> bool {
        #[cfg(unix)]
        {
            self.file_type.is_fifo()
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    pub fn is_block_device(&self) -> bool {
        #[cfg(unix)]
        {
            self.file_type.is_block_device()
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    pub fn is_character_device(&self) -> bool {
        #[cfg(unix)]
        {
            self.file_type.is_char_device()
        }
        #[cfg(not(unix))]
        {
            false
        }
    }

    pub fn is_socket(&self) -> bool {
        #[cfg(unix)]
        {
            self.file_type.is_socket()
        }
        #[cfg(not(unix))]
        {
            false
        }
    }
}

struct ReadDirItem {
    path: PathBuf,
    file_type: Option<FileType>,
}

pub struct ReadDir {
    items: Vec<ReadDirItem>,
    root: String,
    encoding: RealpathOptions,
}

impl<'js> IntoJs<'js> for ReadDir {
    fn into_js(self, ctx: &Ctx<'js>) -> Result<Value<'js>> {
        let arr = Array::new(ctx.clone())?;
        let mut items = self.items;
        items.sort_by(|a, b| a.path.as_os_str().cmp(b.path.as_os_str()));
        for (index, item) in items.into_iter().enumerate() {
            // A directory entry always comes from the walker rooted at `root`.
            // Strip components, never a byte count (e.g. "./" vs "." or "/").
            let relative = item
                .path
                .strip_prefix(&self.root)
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
                let dirent = Dirent { file_type };

                let dirent = Class::instance(ctx.clone(), dirent)?;
                dirent.set(PredefinedAtom::Name, name_val)?;
                // Preserve the caller's spelling for direct children. Node
                // joins (and normalizes) each nested directory as it recurses.
                if let Some(parent) = relative.parent().filter(|p| !p.as_os_str().is_empty()) {
                    dirent.set(
                        "parentPath",
                        join_path([self.root.as_str(), &parent.to_string_lossy()]),
                    )?;
                } else {
                    dirent.set("parentPath", &self.root)?;
                }
                arr.set(index, dirent)?;
            } else {
                arr.set(index, name_val)?;
            }
        }
        arr.into_js(ctx)
    }
}

pub async fn read_dir<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<ReadDir> {
    let path = crate::realpath::validated_path(&ctx, path)?;
    let opts = process_options_and_create_directory_walker(&ctx, &path, options)?;
    read_entries(&path, opts)
        .await
        .map_err(|err| throw_fs_error(&ctx, err, "scandir", &path))
}

async fn read_entries(
    root: &str,
    (with_file_types, encoding, mut walker): OptionsAndDirectoryWalker,
) -> std::io::Result<ReadDir> {
    let mut items = Vec::with_capacity(64);
    while let Some((path, file_type)) = walker.walk().await? {
        items.push(ReadDirItem {
            path,
            file_type: with_file_types.then_some(file_type),
        });
    }
    Ok(ReadDir {
        items,
        root: root.into(),
        encoding,
    })
}

/// Callback-style `fs.readdir(path[, options], callback)`.
pub fn readdir_callback<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    args: Rest<Value<'js>>,
) -> Result<()> {
    let path = crate::realpath::validated_path(&ctx, path)?;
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

    let opts = process_options_and_create_directory_walker(&ctx, &path, Opt(options))?;
    let callback = FsCallback::new(&ctx, callback)?;
    ctx.clone().spawn_exit_simple(async move {
        match read_entries(&path, opts).await {
            Ok(entries) => {
                let value = entries.into_js(&ctx)?;
                callback.finish(&ctx, Ok(value))?;
            },
            Err(err) => {
                let exception = create_fs_error(&ctx, err, "scandir", &path)?;
                callback.finish(&ctx, Err(exception))?;
            },
        }
        Ok(())
    });

    Ok(())
}

pub fn read_dir_sync<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<ReadDir> {
    let path = crate::realpath::validated_path(&ctx, path)?;
    let (with_file_types, encoding, mut walker) =
        process_options_and_create_directory_walker(&ctx, &path, options)?;
    let mut items = Vec::with_capacity(64);
    while let Some((path, file_type)) = walker
        .walk_sync()
        .map_err(|err| throw_fs_error(&ctx, err, "scandir", &path))?
    {
        items.push(ReadDirItem {
            path,
            file_type: with_file_types.then_some(file_type),
        });
    }
    Ok(ReadDir {
        items,
        root: path,
        encoding,
    })
}

type OptionsAndDirectoryWalker = (bool, RealpathOptions, DirectoryWalker<fn(&str) -> bool>);

fn process_options_and_create_directory_walker<'js>(
    ctx: &Ctx<'js>,
    path: &str,
    options: Opt<Value<'js>>,
) -> Result<OptionsAndDirectoryWalker> {
    let mut with_file_types = false;
    let mut is_recursive = false;
    if let Some(obj) = options.0.as_ref().and_then(Value::as_object) {
        with_file_types = obj
            .get::<_, Value>("withFileTypes")?
            .as_bool()
            .unwrap_or_default();
        is_recursive = obj
            .get::<_, Value>("recursive")?
            .as_bool()
            .unwrap_or_default();
    }
    let encoding = crate::realpath::parse_options(ctx, options.0)?;
    let mut directory_walker: DirectoryWalker<fn(&str) -> bool> =
        DirectoryWalker::new(PathBuf::from(path), |_| true);

    if is_recursive {
        directory_walker.set_recursive(true);
    }
    Ok((with_file_types, encoding, directory_walker))
}
