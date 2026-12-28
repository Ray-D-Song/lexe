// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use crate::errors::throw_fs_error;
use lexe_utils::{error::invalid_arg, result::ResultExt};
use rquickjs::{function::Opt, Ctx, Exception, Object, Promise, Result, Value};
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

type RemovalResult = std::result::Result<(), (&'static str, io::Error)>;

struct Removal {
    path: String,
    dir_only: bool,
    force: bool,
    recursive: bool,
    max_retries: u32,
    retry_delay: u32,
}

impl Removal {
    fn parse<'js>(
        ctx: &Ctx<'js>,
        path: String,
        options: Opt<Value<'js>>,
        dir_only: bool,
    ) -> Result<Self> {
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
        Ok(op)
    }

    fn options<'js>(&self, ctx: &Ctx<'js>) -> Result<Object<'js>> {
        let options = Object::new(ctx.clone())?;
        options.set("retryDelay", self.retry_delay)?;
        options.set("maxRetries", self.max_retries)?;
        options.set("recursive", self.recursive)?;
        if !self.dir_only {
            options.set("force", self.force)?;
        }
        Ok(options)
    }

    fn prepare<'js>(
        ctx: &Ctx<'js>,
        path: Value<'js>,
        options: Opt<Value<'js>>,
        dir_only: bool,
    ) -> Result<Self> {
        let path = crate::realpath::validated_path(ctx, path)?;
        let op = Self::parse(ctx, path, options, dir_only)?;
        if dir_only && op.recursive && ctx.userdata::<WarnedRecursive>().is_none() {
            let _ = ctx.store_userdata(WarnedRecursive);
            let process: rquickjs::Object = ctx.globals().get("process")?;
            let emit: rquickjs::Function = process.get("emitWarning")?;
            emit.call::<_, ()>((rquickjs::function::This(process), "In future versions of Node.js, fs.rmdir(path, { recursive: true }) will be removed. Use fs.rm(path, { recursive: true }) instead", "DeprecationWarning", "DEP0147"))?;
        }
        lexe_utils::permissions::ensure_fs_write(ctx, &op.path)?;
        Ok(op)
    }

    fn attempt(&self) -> RemovalResult {
        let stat = if self.dir_only { "rmdir" } else { "lstat" };
        let meta = std::fs::symlink_metadata(&self.path).map_err(|e| (stat, e))?;
        if !meta.is_dir() {
            if self.dir_only {
                return std::fs::remove_dir(&self.path).map_err(|e| ("rmdir", e));
            }
            return std::fs::remove_file(&self.path).map_err(|e| ("unlink", e));
        }
        if self.recursive {
            std::fs::remove_dir_all(&self.path).map_err(|e| ("rmdir", e))
        } else if self.dir_only {
            std::fs::remove_dir(&self.path).map_err(|e| ("rmdir", e))
        } else {
            Err(("rm", io::ErrorKind::IsADirectory.into()))
        }
    }

    fn run(&self) -> RemovalResult {
        let mut retries = 0u32;
        loop {
            match self.attempt() {
                Err((_, e)) if self.force && e.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err((_, e))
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

    fn result(&self, ctx: &Ctx<'_>, result: RemovalResult) -> Result<()> {
        match result {
            Err(("rm", e)) if e.kind() == io::ErrorKind::IsADirectory => {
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
                // Node's SystemError wraps the positive OS errno in .info,
                // unlike a direct negative libuv error from a failed syscall.
                let info = Object::new(ctx.clone())?;
                info.set("code", "EISDIR")?;
                info.set("message", "is a directory")?;
                for target in [obj, &info] {
                    target.set("syscall", "rm")?;
                    target.set("path", self.path.as_str())?;
                    #[cfg(any(unix, windows))]
                    target.set("errno", libc::EISDIR)?;
                }
                obj.set("info", info)?;
                Err(err.throw())
            },
            other => other.map_err(|(syscall, e)| throw_fs_error(ctx, e, syscall, &self.path)),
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

pub(crate) fn validate_rmdir_options<'js>(
    ctx: Ctx<'js>,
    options: Opt<Value<'js>>,
) -> Result<Object<'js>> {
    Removal::parse(&ctx, String::new(), options, true)?.options(&ctx)
}

pub(crate) fn validate_rm_options_sync<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    options: Opt<Value<'js>>,
    expect_dir: Opt<bool>,
) -> Result<Value<'js>> {
    let path = crate::realpath::validated_path(&ctx, path)?;
    let op = Removal::parse(&ctx, path, options, false)?;
    let expect_dir = expect_dir.0.unwrap_or(false);
    if !op.force || expect_dir || !op.recursive {
        lexe_utils::permissions::ensure_fs_read(&ctx, &op.path)?;
        let is_dir = match std::fs::symlink_metadata(&op.path) {
            Ok(meta) => meta.is_dir(),
            Err(e) if op.force && e.kind() == io::ErrorKind::NotFound => false,
            Err(e) => return Err(throw_fs_error(&ctx, e, "lstat", &op.path)),
        };
        if expect_dir && !is_dir {
            return Ok(Value::new_bool(ctx, false));
        }
        if is_dir && !op.recursive {
            op.result(&ctx, Err(("rm", io::ErrorKind::IsADirectory.into())))?;
        }
    }
    Ok(op.options(&ctx)?.into_value())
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
