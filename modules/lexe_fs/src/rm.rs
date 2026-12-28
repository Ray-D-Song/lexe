// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use crate::errors::throw_fs_error;
use lexe_utils::{error::invalid_arg, result::ResultExt};
use rquickjs::{function::Opt, Ctx, Exception, Promise, Result, Value};
use std::{io, time::Duration};
use tokio::fs;

/// `fs.promises.unlink(path)`.
pub async fn unlink<'js>(ctx: Ctx<'js>, path: Value<'js>) -> Result<()> {
    let _event = crate::trace::request("unlink");
    let path = crate::realpath::file_path(&ctx, path)?;
    crate::realpath::authorize(&ctx, &path, true)?;
    fs::remove_file(&path)
        .await
        .map_err(|err| throw_fs_error(&ctx, err, "unlink", &path.to_string_lossy()))?;
    Ok(())
}

/// `fs.unlinkSync(path)`.
pub fn unlink_sync<'js>(ctx: Ctx<'js>, path: Value<'js>) -> Result<()> {
    let _event = crate::trace::sync("fs.sync.unlink");
    let path = crate::realpath::file_path(&ctx, path)?;
    crate::realpath::authorize(&ctx, &path, true)?;
    std::fs::remove_file(&path)
        .map_err(|err| throw_fs_error(&ctx, err, "unlink", &path.to_string_lossy()))?;
    Ok(())
}

// Never follow a symlink when choosing between unlink and recursive removal.
// In particular force only suppresses ENOENT, not EISDIR or access failures.
#[derive(rquickjs::JsLifetime)]
struct WarnedRecursive;

struct Removal {
    path: String,
    dir_only: bool,
    force: bool,
    recursive: bool,
    max_retries: u32,
    retry_delay: u32,
}

impl Removal {
    fn prepare<'js>(
        ctx: &Ctx<'js>,
        path: Value<'js>,
        options: Opt<Value<'js>>,
        dir_only: bool,
    ) -> Result<Self> {
        let path = crate::realpath::validated_path(ctx, path)?;
        let mut op = Self {
            path,
            dir_only,
            recursive: false,
            force: false,
            max_retries: 0,
            retry_delay: 100,
        };
        if let Some(value) = options.0.filter(|v| !v.is_undefined()) {
            let obj = crate::validate::options_object(&value)?
                .ok_or_else(|| invalid_arg(ctx, "options", "object", Some(&value)))?;
            for entry in obj.props::<String, Value>() {
                let (name, value) = entry?;
                let boolean = || {
                    value.as_bool().ok_or_else(|| {
                        invalid_arg(ctx, &format!("options.{name}"), "boolean", Some(&value))
                    })
                };
                match name.as_str() {
                    "recursive" => op.recursive = boolean()?,
                    "force" if !dir_only => op.force = boolean()?,
                    "maxRetries" => {
                        op.max_retries = crate::validate::integer(
                            ctx,
                            &value,
                            "options.maxRetries",
                            0.,
                            u32::MAX as f64,
                        )? as u32
                    },
                    "retryDelay" => {
                        op.retry_delay = crate::validate::integer(
                            ctx,
                            &value,
                            "options.retryDelay",
                            0.,
                            i32::MAX as f64,
                        )? as u32
                    },
                    _ => {},
                }
            }
        }
        if dir_only && op.recursive && ctx.userdata::<WarnedRecursive>().is_none() {
            let _ = ctx.store_userdata(WarnedRecursive);
            let process: rquickjs::Object = ctx.globals().get("process")?;
            let emit: rquickjs::Function = process.get("emitWarning")?;
            emit.call::<_, ()>((rquickjs::function::This(process), "In future versions of Node.js, fs.rmdir(path, { recursive: true }) will be removed. Use fs.rm(path, { recursive: true }) instead", "DeprecationWarning", "DEP0147"))?;
        }
        lexe_utils::permissions::ensure_fs_write(ctx, &op.path)?;
        Ok(op)
    }

    fn attempt(&self) -> io::Result<()> {
        let meta = std::fs::symlink_metadata(&self.path)?;
        if !meta.is_dir() {
            if self.dir_only {
                return std::fs::remove_dir(&self.path);
            }
            return std::fs::remove_file(&self.path);
        }
        if self.recursive {
            std::fs::remove_dir_all(&self.path)
        } else if self.dir_only {
            std::fs::remove_dir(&self.path)
        } else {
            Err(io::ErrorKind::IsADirectory.into())
        }
    }

    fn run(&self) -> io::Result<()> {
        let mut retries = 0u32;
        loop {
            match self.attempt() {
                Err(e) if self.force && e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e)
                    if self.recursive
                        && retries < self.max_retries
                        && matches!(
                            crate::errors::io_error_code(&e),
                            "EBUSY" | "EMFILE" | "ENFILE" | "ENOTEMPTY" | "EPERM"
                        ) =>
                {
                    retries += 1;
                    std::thread::sleep(Duration::from_millis(
                        u64::from(self.retry_delay) * u64::from(retries),
                    ));
                },
                result => return result,
            }
        }
    }

    fn result(&self, ctx: &Ctx<'_>, result: io::Result<()>) -> Result<()> {
        match result {
            Err(e) if !self.dir_only && e.kind() == io::ErrorKind::IsADirectory => {
                let err = Exception::from_message(
                    ctx.clone(),
                    &format!(
                        "Path is a directory: rm returned EISDIR (is a directory) {}",
                        self.path
                    ),
                )?;
                let obj = err.as_object();
                obj.set("name", "SystemError")?;
                obj.set("code", "ERR_FS_EISDIR")?;
                obj.set("syscall", "rm")?;
                obj.set("path", self.path.as_str())?;
                Err(err.throw())
            },
            other => other.map_err(|e| {
                throw_fs_error(
                    ctx,
                    e,
                    if self.dir_only { "rmdir" } else { "rm" },
                    &self.path,
                )
            }),
        }
    }

    async fn execute(self, ctx: Ctx<'_>) -> Result<()> {
        let _event = crate::trace::request(if self.dir_only { "rmdir" } else { "rm" });
        let (op, result) = tokio::task::spawn_blocking(move || {
            let result = self.run();
            (self, result)
        })
        .await
        .or_throw(&ctx)?;
        op.result(&ctx, result)
    }
}

pub fn remove_sync<'js, const DIR: bool>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<()> {
    let _event = crate::trace::sync(if DIR { "fs.sync.rmdir" } else { "fs.sync.rm" });
    let op = Removal::prepare(&ctx, path, options, DIR)?;
    op.result(&ctx, op.run())
}

pub async fn remove<'js, const DIR: bool>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<()> {
    Removal::prepare(&ctx, path, options, DIR)?
        .execute(ctx)
        .await
}

pub fn remove_callback<'js>(
    ctx: Ctx<'js>,
    dir_only: bool,
    path: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<Promise<'js>> {
    let op = Removal::prepare(&ctx, path, options, dir_only)?;
    Promise::wrap_future(&ctx, op.execute(ctx.clone()))
}
