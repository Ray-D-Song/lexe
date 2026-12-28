// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
#[cfg(windows)]
use std::os::windows::fs::MetadataExt;
use std::{fs::Metadata, time::SystemTime};

use lexe_context::CtxExtension;
#[cfg(not(unix))]
use lexe_utils::result::ResultExt;
use rquickjs::{
    function::Rest, object::Property, prelude::Opt, BigInt, Ctx, FromJs, Function, IntoJs, Object,
    Result, Value,
};
use tokio::fs;

use crate::errors::{create_fs_error, throw_fs_error, FsCallback};

// The Stats implementation is very much based on Unix. The Windows implementation
// tries its best to mimic the implementation of libuv since it is the standard.
// See: https://github.com/libuv/libuv/blob/90648ea3e55125a5a819b32106da6462da310da6/src/win/fs.c
//
// By comparison, the Deno implementation is very basic and doesn't even try much.
// See: https://github.com/denoland/deno/blob/c9da27e147d0681724dd647593abbaa46417feb7/ext/io/fs.rs#L114-L182
//
// This implementation doesn't handle files created before UNIX_EPOCH in all non-Unix cases.

#[derive(Clone, Copy, Default)]
pub(crate) struct StatOptions {
    pub bigint: bool,
    pub throw_if_no_entry: bool,
}

pub(crate) fn parse_stat_options(options: Option<Value<'_>>) -> StatOptions {
    let mut parsed = StatOptions {
        bigint: false,
        throw_if_no_entry: true,
    };
    let Some(options) = options else {
        return parsed;
    };
    if options.is_undefined() || options.is_null() {
        return parsed;
    }
    let Some(obj) = options.as_object() else {
        return parsed;
    };
    if let Ok(Some(bigint)) = obj.get::<_, Option<bool>>("bigint") {
        parsed.bigint = bigint;
    }
    if let Ok(Some(throw_if_no_entry)) = obj.get::<_, Option<bool>>("throwIfNoEntry") {
        parsed.throw_if_no_entry = throw_if_no_entry;
    }
    parsed
}

pub(crate) fn metadata_to_stats<'js>(
    ctx: &Ctx<'js>,
    metadata: Metadata,
    bigint: bool,
) -> Result<Value<'js>> {
    stats_object(ctx, Some(&metadata), bigint)
}

pub(crate) fn zeroed_stats<'js>(ctx: &Ctx<'js>, bigint: bool) -> Result<Value<'js>> {
    stats_object(ctx, None, bigint)
}

#[derive(rquickjs::JsLifetime, Clone)]
pub(super) struct StatsClasses<'js> {
    pub stats: Function<'js>,
    pub bigints: Function<'js>,
    number_proto: Object<'js>,
    bigint_proto: Object<'js>,
}

pub(super) fn classes<'js>(ctx: &Ctx<'js>) -> Result<StatsClasses<'js>> {
    if let Some(classes) = ctx.userdata::<StatsClasses>() {
        return Ok(classes.clone());
    }
    let exports: Object = ctx.eval(include_str!("stats.js"))?;
    let stats: Function = exports.get("Stats")?;
    let bigints: Function = exports.get("BigIntStats")?;
    let classes = StatsClasses {
        number_proto: stats.get("prototype")?,
        bigint_proto: bigints.get("prototype")?,
        stats,
        bigints,
    };
    let _ = ctx.store_userdata(classes.clone());
    Ok(classes)
}

// The numeric fields are own data properties, including when the metadata
// is missing in a watchFile notification. Only the four Dates are lazy.
fn stats_object<'js>(ctx: &Ctx<'js>, meta: Option<&Metadata>, bigint: bool) -> Result<Value<'js>> {
    let classes = classes(ctx)?;
    let proto = if bigint {
        &classes.bigint_proto
    } else {
        &classes.number_proto
    };
    let stats = Object::new_proto(ctx.clone(), Some(proto))?;
    let field = |key: &str, value: Value<'js>| {
        stats.prop(
            key,
            Property::from(value).enumerable().writable().configurable(),
        )
    };
    for (name, value) in [
        ("dev", meta_dev(meta)),
        ("mode", u64::from(meta_mode(meta))),
        ("nlink", meta_nlink(meta)),
        ("uid", u64::from(meta_uid(meta))),
        ("gid", u64::from(meta_gid(meta))),
        ("rdev", meta_rdev(meta)),
        ("blksize", meta_blksize(meta)),
        ("ino", meta_ino(meta)),
        ("size", meta_size(meta)),
        ("blocks", meta_blocks(meta)),
    ] {
        field(
            name,
            if bigint {
                BigInt::from_u64(ctx.clone(), value)?.into_value()
            } else {
                value.into_js(ctx)?
            },
        )?;
    }
    if bigint {
        let times = [
            ("atimeMs", "atimeNs", meta_atime_ns(meta, ctx)?),
            ("mtimeMs", "mtimeNs", meta_mtime_ns(meta, ctx)?),
            ("ctimeMs", "ctimeNs", meta_ctime_ns(meta, ctx)?),
            ("birthtimeMs", "birthtimeNs", meta_birthtime_ns(meta)),
        ];
        for (key, _, ns) in times {
            field(
                key,
                BigInt::from_i64(ctx.clone(), ns / 1_000_000)?.into_value(),
            )?;
        }
        for (_, key, ns) in times {
            field(key, BigInt::from_i64(ctx.clone(), ns)?.into_value())?;
        }
    } else {
        let times = times_ms(meta, ctx)?;
        for (name, value) in ["atimeMs", "mtimeMs", "ctimeMs", "birthtimeMs"]
            .into_iter()
            .zip(times)
        {
            field(name, value.into_js(ctx)?)?;
        }
    }
    Ok(stats.into_value())
}

fn meta_dev(meta: Option<&Metadata>) -> u64 {
    let Some(m) = meta else { return 0 };
    #[cfg(unix)]
    {
        m.dev()
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        0
    }
}

fn meta_ino(meta: Option<&Metadata>) -> u64 {
    let Some(m) = meta else { return 0 };
    #[cfg(unix)]
    {
        m.ino()
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        0
    }
}

fn meta_mode(meta: Option<&Metadata>) -> u32 {
    let Some(m) = meta else { return 0 };
    #[cfg(unix)]
    {
        m.mode()
    }
    #[cfg(not(unix))]
    {
        let kind = if m.is_symlink() {
            0o120000
        } else if m.is_dir() {
            0o040000
        } else {
            0o100000
        };
        kind | if m.permissions().readonly() {
            0o444
        } else {
            0o666
        }
    }
}

fn meta_nlink(meta: Option<&Metadata>) -> u64 {
    let Some(m) = meta else { return 0 };
    #[cfg(unix)]
    {
        m.nlink()
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        1
    }
}

fn meta_uid(meta: Option<&Metadata>) -> u32 {
    let Some(m) = meta else { return 0 };
    #[cfg(unix)]
    {
        m.uid()
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        0
    }
}

fn meta_gid(meta: Option<&Metadata>) -> u32 {
    let Some(m) = meta else { return 0 };
    #[cfg(unix)]
    {
        m.gid()
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        0
    }
}

fn meta_rdev(meta: Option<&Metadata>) -> u64 {
    let Some(m) = meta else { return 0 };
    #[cfg(unix)]
    {
        m.rdev()
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        0
    }
}

fn meta_size(meta: Option<&Metadata>) -> u64 {
    let Some(m) = meta else { return 0 };
    #[cfg(unix)]
    {
        m.size()
    }
    #[cfg(windows)]
    {
        if m.is_dir() {
            0
        } else {
            m.file_size()
        }
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = m;
        0
    }
}

fn meta_blksize(meta: Option<&Metadata>) -> u64 {
    let Some(m) = meta else { return 0 };
    #[cfg(unix)]
    {
        m.blksize()
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        4096
    }
}

fn meta_blocks(meta: Option<&Metadata>) -> u64 {
    let Some(m) = meta else { return 0 };
    #[cfg(unix)]
    {
        m.blocks()
    }
    #[cfg(not(unix))]
    {
        let _ = m;
        0
    }
}

fn system_time_to_nanos(time: SystemTime) -> i64 {
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => (d.as_secs() as i64)
            .saturating_mul(1_000_000_000)
            .saturating_add(d.subsec_nanos() as i64),
        Err(e) => {
            let d = e.duration();
            (d.as_secs() as i64)
                .saturating_mul(1_000_000_000)
                .saturating_add(d.subsec_nanos() as i64)
                .saturating_neg()
        },
    }
}

fn meta_atime_ns(meta: Option<&Metadata>, ctx: &Ctx<'_>) -> Result<i64> {
    let Some(m) = meta else { return Ok(0) };
    #[cfg(unix)]
    {
        let _ = ctx;
        Ok(m.atime()
            .saturating_mul(1_000_000_000)
            .saturating_add(m.atime_nsec()))
    }
    #[cfg(not(unix))]
    {
        m.accessed().map(system_time_to_nanos).or_throw(ctx)
    }
}

fn meta_mtime_ns(meta: Option<&Metadata>, ctx: &Ctx<'_>) -> Result<i64> {
    let Some(m) = meta else { return Ok(0) };
    #[cfg(unix)]
    {
        let _ = ctx;
        Ok(m.mtime()
            .saturating_mul(1_000_000_000)
            .saturating_add(m.mtime_nsec()))
    }
    #[cfg(not(unix))]
    {
        m.modified().map(system_time_to_nanos).or_throw(ctx)
    }
}

fn meta_ctime_ns(meta: Option<&Metadata>, ctx: &Ctx<'_>) -> Result<i64> {
    let Some(m) = meta else { return Ok(0) };
    #[cfg(unix)]
    {
        let _ = ctx;
        Ok(m.ctime()
            .saturating_mul(1_000_000_000)
            .saturating_add(m.ctime_nsec()))
    }
    #[cfg(not(unix))]
    {
        m.modified().map(system_time_to_nanos).or_throw(ctx)
    }
}

fn meta_birthtime_ns(meta: Option<&Metadata>) -> i64 {
    let Some(m) = meta else { return 0 };
    match m.created() {
        Ok(created) => system_time_to_nanos(created),
        Err(_) => 0,
    }
}

fn times_ms(meta: Option<&Metadata>, ctx: &Ctx<'_>) -> Result<[f64; 4]> {
    let Some(m) = meta else { return Ok([0.0; 4]) };
    // Use the epoch when the filesystem does not report creation time.
    let birthtime = m.created().map(to_msec_f64).unwrap_or(0.0);
    #[cfg(unix)]
    {
        let _ = ctx;
        Ok([
            ms_from_parts(m.atime(), m.atime_nsec()),
            ms_from_parts(m.mtime(), m.mtime_nsec()),
            ms_from_parts(m.ctime(), m.ctime_nsec()),
            birthtime,
        ])
    }
    #[cfg(not(unix))]
    {
        let atime = m.accessed().map(to_msec_f64).or_throw(ctx)?;
        let mtime = m.modified().map(to_msec_f64).or_throw(ctx)?;
        Ok([atime, mtime, mtime, birthtime])
    }
}

async fn metadata_impl(path: &str, follow_symlinks: bool) -> std::io::Result<Metadata> {
    if follow_symlinks {
        fs::metadata(path).await
    } else {
        fs::symlink_metadata(path).await
    }
}

fn metadata_impl_sync(path: &str, follow_symlinks: bool) -> std::io::Result<Metadata> {
    if follow_symlinks {
        std::fs::metadata(path)
    } else {
        std::fs::symlink_metadata(path)
    }
}

pub async fn stat_fn<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    let _event = crate::trace::request("stat");
    let path = crate::realpath::validated_path(&ctx, path)?;
    let opts = parse_stat_options(options.0);
    lexe_utils::permissions::ensure_fs_read(&ctx, &path)?;
    match metadata_impl(&path, true).await {
        Ok(metadata) => metadata_to_stats(&ctx, metadata, opts.bigint),
        Err(err) => Err(throw_fs_error(&ctx, err, "stat", &path)),
    }
}

pub fn stat_fn_sync<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    let _event = crate::trace::sync("fs.sync.stat");
    let path = crate::realpath::validated_path(&ctx, path)?;
    let opts = parse_stat_options(options.0);
    lexe_utils::permissions::ensure_fs_read(&ctx, &path)?;
    match metadata_impl_sync(&path, true) {
        Ok(metadata) => metadata_to_stats(&ctx, metadata, opts.bigint),
        Err(err) => {
            if !opts.throw_if_no_entry
                && matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                )
            {
                return Ok(Value::new_undefined(ctx));
            }
            Err(crate::errors::sync_error(
                &ctx, err, "stat", &path, "statSync",
            ))
        },
    }
}

pub async fn lstat_fn<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    let _event = crate::trace::request("lstat");
    let path = crate::realpath::validated_path(&ctx, path)?;
    let opts = parse_stat_options(options.0);
    lexe_utils::permissions::ensure_fs_read(&ctx, &path)?;
    match metadata_impl(&path, false).await {
        Ok(metadata) => metadata_to_stats(&ctx, metadata, opts.bigint),
        Err(err) => Err(throw_fs_error(&ctx, err, "lstat", &path)),
    }
}

pub fn lstat_fn_sync<'js>(
    ctx: Ctx<'js>,
    path: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    let _event = crate::trace::sync("fs.sync.lstat");
    let path = crate::realpath::validated_path(&ctx, path)?;
    let opts = parse_stat_options(options.0);
    lexe_utils::permissions::ensure_fs_read(&ctx, &path)?;
    match metadata_impl_sync(&path, false) {
        Ok(metadata) => metadata_to_stats(&ctx, metadata, opts.bigint),
        Err(err) => {
            if !opts.throw_if_no_entry
                && matches!(
                    err.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                )
            {
                return Ok(Value::new_undefined(ctx));
            }
            Err(crate::errors::sync_error(
                &ctx,
                err,
                "lstat",
                &path,
                "lstatSync",
            ))
        },
    }
}

fn parse_stat_callback_args<'js>(
    ctx: &Ctx<'js>,
    args: Rest<Value<'js>>,
) -> Result<(Option<Value<'js>>, Function<'js>)> {
    let mut args = args.0;
    match args.len() {
        0 => Err(crate::fd_sync::throw_invalid_arg_type(
            ctx,
            "The \"cb\" argument must be of type function",
        )),
        1 => {
            let only = args.remove(0);
            if only.as_function().is_some() {
                Ok((None, Function::from_js(ctx, only)?))
            } else {
                Err(crate::fd_sync::throw_invalid_arg_type(
                    ctx,
                    "The \"cb\" argument must be of type function",
                ))
            }
        },
        _ => {
            let options_or_cb = args.remove(0);
            if options_or_cb.as_function().is_some() {
                Ok((None, Function::from_js(ctx, options_or_cb)?))
            } else {
                let callback = Function::from_js(ctx, args.remove(0)).map_err(|_| {
                    crate::fd_sync::throw_invalid_arg_type(
                        ctx,
                        "The \"cb\" argument must be of type function",
                    )
                })?;
                Ok((Some(options_or_cb), callback))
            }
        },
    }
}

/// Callback-style `fs.stat(path[, options], callback)`.
pub fn stat_callback<'js>(ctx: Ctx<'js>, path: Value<'js>, args: Rest<Value<'js>>) -> Result<()> {
    let path = crate::realpath::validated_path(&ctx, path)?;
    let (options, callback) = parse_stat_callback_args(&ctx, args)?;
    let opts = parse_stat_options(options);

    let callback = FsCallback::new(&ctx, callback)?;
    ctx.clone().spawn_exit_simple(async move {
        if let Some(error) = lexe_utils::permissions::read_denial(&ctx, &path)? {
            return callback.finish(&ctx, Err(error));
        }
        let _event = crate::trace::request("stat");
        match metadata_impl(&path, true).await {
            Ok(metadata) => {
                let stats = metadata_to_stats(&ctx, metadata, opts.bigint)?;
                callback.finish(&ctx, Ok(stats))?;
            },
            Err(err) => {
                let exception = create_fs_error(&ctx, err, "stat", &path)?;
                callback.finish(&ctx, Err(exception))?;
            },
        }
        Ok(())
    });

    Ok(())
}

/// Callback-style `fs.lstat(path[, options], callback)`.
pub fn lstat_callback<'js>(ctx: Ctx<'js>, path: Value<'js>, args: Rest<Value<'js>>) -> Result<()> {
    let path = crate::realpath::validated_path(&ctx, path)?;
    let (options, callback) = parse_stat_callback_args(&ctx, args)?;
    let opts = parse_stat_options(options);

    let callback = FsCallback::new(&ctx, callback)?;
    ctx.clone().spawn_exit_simple(async move {
        if let Some(error) = lexe_utils::permissions::read_denial(&ctx, &path)? {
            return callback.finish(&ctx, Err(error));
        }
        let _event = crate::trace::request("lstat");
        match metadata_impl(&path, false).await {
            Ok(metadata) => {
                let stats = metadata_to_stats(&ctx, metadata, opts.bigint)?;
                callback.finish(&ctx, Ok(stats))?;
            },
            Err(err) => {
                let exception = create_fs_error(&ctx, err, "lstat", &path)?;
                callback.finish(&ctx, Err(exception))?;
            },
        }
        Ok(())
    });

    Ok(())
}

/// Milliseconds since the epoch as a float, keeping sub-millisecond precision.
///
/// Node's `*Ms` fields are floats, not integers: setting a timestamp of
/// `1234567890.123456` gives `1234567890123.456`, while the matching `Date`'s
/// `getTime()` rounds to `1234567890123`. The two are deliberately not equal.
fn to_msec_f64(time: SystemTime) -> f64 {
    match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(d) => d.as_secs_f64() * 1000.0,
        Err(e) => -(e.duration().as_secs_f64() * 1000.0),
    }
}

/// Build epoch milliseconds from a `time_t` seconds part and a nanoseconds part.
///
/// `MetadataExt::*_nsec` gives only the sub-second remainder, so the seconds must
/// be added separately — dropping them put every timestamp in 1970.
#[cfg(unix)]
fn ms_from_parts(secs: i64, nsec: i64) -> f64 {
    secs as f64 * 1000.0 + nsec as f64 / 1_000_000.0
}
