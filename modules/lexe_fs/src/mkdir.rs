// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
use std::{fs::DirBuilder, io, path::Path};

use lexe_utils::{error::invalid_arg, permissions::ensure_fs_write};
use rand::RngExt;
use rquickjs::{
    function::{Opt, This},
    Ctx, Function, IntoJs, Object, Promise, Result, Undefined, Value,
};

use crate::{errors::throw_fs_error, realpath, validate};

fn builder(mode: u32) -> DirBuilder {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        let mut builder = DirBuilder::new();
        builder.mode(mode);
        builder
    }
    #[cfg(not(unix))]
    {
        let _ = mode;
        DirBuilder::new()
    }
}

struct Mkdir {
    path: String,
    mode: u32,
    recursive: bool,
}

impl Mkdir {
    fn parse<'js>(ctx: &Ctx<'js>, path: Value<'js>, options: Opt<Value<'js>>) -> Result<Self> {
        let mut recursive = false;
        let mut mode = 0o777;
        if let Some(value) = options.0 {
            if value.is_number() || value.is_string() {
                mode = validate::mode(ctx, &value)?;
            } else if let Some(obj) = value.as_object() {
                let flag: Value = obj.get("recursive")?;
                if !flag.is_undefined() {
                    recursive = flag.as_bool().ok_or_else(|| {
                        invalid_arg(ctx, "options.recursive", "boolean", Some(&flag))
                    })?;
                }
                let requested: Value = obj.get("mode")?;
                if !requested.is_undefined() {
                    mode = validate::mode(ctx, &requested)?;
                }
            }
        }
        let path = realpath::validated_path(ctx, path)?;
        ensure_fs_write(ctx, &path)?;
        Ok(Self {
            path,
            mode,
            recursive,
        })
    }

    // Apply mode atomically, subject to umask. Never chmod an existing
    // directory, including one another process created between attempts.
    fn create(&self) -> io::Result<Option<String>> {
        let dirs = builder(self.mode);
        if !self.recursive {
            dirs.create(&self.path)?;
            return Ok(None);
        }
        // Remove a trailing "/." before walking parents. Path components
        // keep ".." intact, including when preceded by a symlink.
        let target: std::path::PathBuf = Path::new(&self.path).components().collect();
        let mut pending = vec![target.as_path()];
        let mut descending = false;
        let mut first = None;
        while let Some(path) = pending.pop() {
            match dirs.create(path) {
                Ok(()) => {
                    first.get_or_insert_with(|| path.to_string_lossy().into_owned());
                },
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => {},
                Err(e) if !descending && e.kind() == io::ErrorKind::NotFound => {
                    // Keep symlink/.. intact so the OS selects the same parent
                    // as it would for a single mkdir of the supplied path.
                    let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) else {
                        return Err(e);
                    };
                    pending.push(path);
                    pending.push(parent);
                    continue;
                },
                Err(e) => return Err(e),
            }
            descending = true;
        }
        Ok(first)
    }

    fn finish<'js>(
        &self,
        ctx: &Ctx<'js>,
        result: io::Result<Option<String>>,
    ) -> Result<Value<'js>> {
        match result.map_err(|err| throw_fs_error(ctx, err, "mkdir", &self.path))? {
            Some(path) => path.into_js(ctx),
            None => Undefined.into_js(ctx),
        }
    }
}

async fn mkdir_async<'js>(ctx: Ctx<'js>, op: Mkdir) -> Result<Value<'js>> {
    let _event = crate::trace::request("mkdir");
    let (op, result) = tokio::task::spawn_blocking(move || {
        let result = op.create();
        (op, result)
    })
    .await
    .map_err(io::Error::other)?;
    op.finish(&ctx, result)
}

pub async fn mkdir<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    let op = Mkdir::parse(&ctx, path, options)?;
    mkdir_async(ctx, op).await
}

pub fn mkdir_callback<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<Promise<'js>> {
    let op = Mkdir::parse(&ctx, path, options)?;
    Promise::wrap_future(&ctx, mkdir_async(ctx.clone(), op))
}

pub fn mkdir_sync<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    let _event = crate::trace::sync("fs.sync.mkdir");
    let op = Mkdir::parse(&ctx, path, options)?;
    op.finish(&ctx, op.create())
}

fn create_temp(prefix: &str) -> io::Result<String> {
    let dirs = builder(0o700);
    let mut attempts = 128;
    loop {
        let suffix: String = rand::rng()
            .sample_iter(rand::distr::Alphanumeric)
            .take(6)
            .map(char::from)
            .collect();
        let path = format!("{prefix}{suffix}");
        if !lexe_utils::permissions::has("fs.write", Some(&path)) {
            return Err(io::ErrorKind::PermissionDenied.into());
        }
        attempts -= 1;
        match dirs.create(&path) {
            Ok(()) => return Ok(path),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists && attempts > 0 => continue,
            Err(e) => return Err(e),
        }
    }
}

#[derive(rquickjs::JsLifetime)]
struct TemplateWarning;

fn temp_prefix<'js>(ctx: &Ctx<'js>, prefix: Value<'js>) -> Result<String> {
    let prefix = realpath::validated_path(ctx, prefix)?;
    if prefix.ends_with('X') && ctx.userdata::<TemplateWarning>().is_none() {
        let _ = ctx.store_userdata(TemplateWarning);
        let process: Object = ctx.globals().get("process")?;
        let emit: Function = process.get("emitWarning")?;
        emit.call::<_, ()>((This(process), "mkdtemp() templates ending with X are not portable. For details see: https://nodejs.org/api/fs.html"))?;
    }
    Ok(prefix)
}

fn authorize_temp(ctx: &Ctx<'_>, prefix: &str) -> Result<()> {
    if lexe_utils::permissions::is_enabled() {
        ensure_fs_write(ctx, &format!("{prefix}XXXXXX"))?;
    }
    Ok(())
}

async fn temp_async<'js>(
    ctx: Ctx<'js>,
    prefix: String,
    opts: realpath::RealpathOptions,
) -> Result<Value<'js>> {
    authorize_temp(&ctx, &prefix)?;
    let _event = crate::trace::request("mkdtemp");
    let base = prefix.clone();
    let path = tokio::task::spawn_blocking(move || create_temp(&base))
        .await
        .map_err(io::Error::other)?
        .map_err(|e| throw_fs_error(&ctx, e, "mkdtemp", &prefix))?;
    realpath::encode_realpath_result(&ctx, path, &opts)
}

pub async fn mkdtemp<'js>(
    ctx: Ctx<'js>,
    prefix: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    let prefix = temp_prefix(&ctx, prefix)?;
    let opts = realpath::parse_options(&ctx, options.0)?;
    temp_async(ctx, prefix, opts).await
}

pub fn mkdtemp_callback<'js>(
    ctx: Ctx<'js>,
    prefix: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<Promise<'js>> {
    let prefix = temp_prefix(&ctx, prefix)?;
    let opts = realpath::parse_options(&ctx, options.0)?;
    Promise::wrap_future(&ctx, temp_async(ctx.clone(), prefix, opts))
}

pub fn mkdtemp_sync<'js>(
    ctx: Ctx<'js>,
    prefix: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    let _event = crate::trace::sync("fs.sync.mkdtemp");
    let prefix = temp_prefix(&ctx, prefix)?;
    let opts = realpath::parse_options(&ctx, options.0)?;
    authorize_temp(&ctx, &prefix)?;
    let path = create_temp(&prefix).map_err(|e| throw_fs_error(&ctx, e, "mkdtemp", &prefix))?;
    realpath::encode_realpath_result(&ctx, path, &opts)
}
