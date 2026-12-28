// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Node-compatible `pbkdf2`, `pbkdf2Sync`, `scrypt`, and `scryptSync`.

use lexe_buffer::Buffer;
use lexe_context::CtxExtension;
use lexe_utils::{error::ErrorExtensions, result::ResultExt};
use rquickjs::{Ctx, Exception, Function, IntoJs, Null, Result, Value};
use scrypt::{scrypt as scrypt_kdf, Params as ScryptParams};

use crate::{
    hash::HashAlgorithm,
    key_object::{throw_code_error, value_to_bytes_with_encoding},
    provider::CryptoProvider,
    CRYPTO_PROVIDER,
};

const MAX_KEYLEN: i64 = i32::MAX as i64;

fn parse_non_neg_keylen(ctx: &Ctx<'_>, keylen: i64) -> Result<usize> {
    if !(0..=MAX_KEYLEN).contains(&keylen) {
        return throw_code_error(
            ctx,
            "RangeError",
            "ERR_OUT_OF_RANGE",
            "The value of \"keylen\" is out of range. It must be >= 0 and <= 2147483647",
        );
    }
    Ok(keylen as usize)
}

pub(crate) fn kdf_digest(ctx: &Ctx<'_>, digest: &str) -> Result<HashAlgorithm> {
    match HashAlgorithm::try_from(digest) {
        Err(_) | Ok(HashAlgorithm::Md5) => throw_code_error(
            ctx,
            "TypeError",
            "ERR_CRYPTO_INVALID_DIGEST",
            &format!("Invalid digest: {digest}"),
        ),
        Ok(hash) => Ok(hash),
    }
}

type ParsedPbkdf2Args = (Vec<u8>, Vec<u8>, u32, usize, HashAlgorithm);

fn parse_pbkdf2_args<'js>(
    ctx: &Ctx<'js>,
    password: Value<'js>,
    salt: Value<'js>,
    iterations: i64,
    keylen: i64,
    digest: Value<'js>,
) -> Result<ParsedPbkdf2Args> {
    let pw = value_to_bytes_with_encoding(ctx, &password, Some("utf8"), "password")?;
    let salt_bytes = value_to_bytes_with_encoding(ctx, &salt, Some("utf8"), "salt")?;
    if !(1..=MAX_KEYLEN).contains(&iterations) {
        return throw_code_error(
            ctx,
            "RangeError",
            "ERR_OUT_OF_RANGE",
            "The value of \"iterations\" is out of range. It must be >= 1 and <= 2147483647",
        );
    }
    let out_len = parse_non_neg_keylen(ctx, keylen)?;
    let digest_str = digest
        .as_string()
        .ok_or_else(|| {
            Exception::throw_type(ctx, "The \"digest\" argument must be of type string")
        })?
        .to_string()?;
    let hash_alg = kdf_digest(ctx, &digest_str)?;
    Ok((pw, salt_bytes, iterations as u32, out_len, hash_alg))
}

pub fn pbkdf2_sync<'js>(
    ctx: Ctx<'js>,
    password: Value<'js>,
    salt: Value<'js>,
    iterations: i64,
    keylen: i64,
    digest: Value<'js>,
) -> Result<Buffer> {
    let (pw, salt_bytes, iters, out_len, hash_alg) =
        parse_pbkdf2_args(&ctx, password, salt, iterations, keylen, digest)?;
    if out_len == 0 {
        return Ok(Buffer(Vec::new()));
    }
    let derived = CRYPTO_PROVIDER
        .pbkdf2_derive_key(&pw, &salt_bytes, iters, out_len, hash_alg)
        .or_throw(&ctx)?;
    Ok(Buffer(derived))
}

pub fn pbkdf2<'js>(
    ctx: Ctx<'js>,
    password: Value<'js>,
    salt: Value<'js>,
    iterations: i64,
    keylen: i64,
    digest: Value<'js>,
    callback: Function<'js>,
) -> Result<()> {
    let (pw, salt_bytes, iters, out_len, hash_alg) =
        parse_pbkdf2_args(&ctx, password, salt, iterations, keylen, digest)?;
    let request = lexe_async_hooks::NativeRequest::new(&ctx, "PBKDF2REQUEST")?;
    ctx.clone().spawn_exit(async move {
        let res = lexe_utils::trace_events::spawn_blocking("crypto", move || {
            if out_len == 0 {
                Ok(Vec::new())
            } else {
                CRYPTO_PROVIDER
                    .pbkdf2_derive_key(&pw, &salt_bytes, iters, out_len, hash_alg)
                    .map_err(|e| format!("{e}"))
            }
        })
        .await
        .map_err(|e| format!("PBKDF2 task panicked: {e}"))
        .and_then(|r| r);

        let _scope = request.enter()?;
        let completion = match res {
            Ok(bytes) => callback.call::<_, ()>((Null, Buffer(bytes))),
            Err(msg) => callback.call::<_, ()>((Exception::from_message(ctx.clone(), &msg)?,)),
        };
        // Report while the native request's async context is still active.
        if let Err(error) = completion {
            lexe_context::report_callback_error(
                &ctx,
                rquickjs::CaughtError::from_error(&ctx, error),
            );
        }
        Ok::<_, rquickjs::Error>(())
    })?;
    Ok(())
}

struct ParsedScryptArgs {
    pw: Vec<u8>,
    salt: Vec<u8>,
    keylen: usize,
    log_n: u8,
    r: u32,
    p: u32,
}

fn parse_scrypt_args<'js>(
    ctx: &Ctx<'js>,
    password: Value<'js>,
    salt: Value<'js>,
    keylen: i64,
    options: rquickjs::Object<'js>,
) -> Result<ParsedScryptArgs> {
    let pw = value_to_bytes_with_encoding(ctx, &password, Some("utf8"), "password")?;
    let salt_bytes = value_to_bytes_with_encoding(ctx, &salt, Some("utf8"), "salt")?;
    let out_len = parse_non_neg_keylen(ctx, keylen)?;
    let cost_n: u32 = options.get("N")?;
    let r: u32 = options.get("r")?;
    let p: u32 = options.get("p")?;
    let maxmem: u64 = options.get("maxmem")?;
    if cost_n <= 1 || !cost_n.is_power_of_two() || r == 0 || p == 0 {
        return throw_code_error(
            ctx,
            "RangeError",
            "ERR_CRYPTO_INVALID_SCRYPT_PARAMS",
            "Invalid scrypt params",
        );
    }
    let log_n = cost_n.trailing_zeros() as u8;
    // V plus the input and the two scratch blocks, in bytes. Use
    // wide arithmetic so an overflowing request cannot bypass maxmem.
    let mem_needed = 128 * u128::from(r) * (u128::from(cost_n) + u128::from(p) + 2);
    if u64::from(log_n) >= u64::from(r) * 16
        || mem_needed > u128::from(maxmem)
        || ScryptParams::new(log_n, r, p).is_err()
    {
        return throw_code_error(
            ctx,
            "RangeError",
            "ERR_CRYPTO_INVALID_SCRYPT_PARAMS",
            "Invalid scrypt params: memory limit exceeded",
        );
    }

    Ok(ParsedScryptArgs {
        pw,
        salt: salt_bytes,
        keylen: out_len,
        log_n,
        r,
        p,
    })
}

fn run_scrypt(args: &ParsedScryptArgs) -> std::result::Result<Vec<u8>, String> {
    if args.keylen == 0 {
        return Ok(Vec::new());
    }
    let params = ScryptParams::new(args.log_n, args.r, args.p)
        .map_err(|_| "Invalid scrypt params".to_string())?;
    let mut out = vec![0u8; args.keylen];
    scrypt_kdf(&args.pw, &args.salt, &params, &mut out)
        .map_err(|e| format!("scrypt failed: {e}"))?;
    Ok(out)
}

pub fn scrypt_sync<'js>(
    ctx: Ctx<'js>,
    password: Value<'js>,
    salt: Value<'js>,
    keylen: i64,
    options: rquickjs::Object<'js>,
) -> Result<Buffer> {
    let args = parse_scrypt_args(&ctx, password, salt, keylen, options)?;
    let out = run_scrypt(&args).or_throw(&ctx)?;
    Ok(Buffer(out))
}

pub fn scrypt<'js>(
    ctx: Ctx<'js>,
    password: Value<'js>,
    salt: Value<'js>,
    keylen: i64,
    options: rquickjs::Object<'js>,
    callback: Function<'js>,
) -> Result<()> {
    let args = parse_scrypt_args(&ctx, password, salt, keylen, options)?;
    let request = lexe_async_hooks::NativeRequest::new(&ctx, "SCRYPTREQUEST")?;
    ctx.clone().spawn_exit(async move {
        let res = lexe_utils::trace_events::spawn_blocking("crypto", move || run_scrypt(&args))
            .await
            .map_err(|e| format!("scrypt task panicked: {e}"))
            .and_then(|r| r);

        let _scope = request.enter()?;
        match res {
            Ok(bytes) => {
                let _: () = callback.call((Null.into_js(&ctx), Buffer(bytes)))?;
            },
            Err(msg) => {
                let err = Exception::throw_message(&ctx, &msg).into_value(&ctx)?;
                let _: () = callback.call((err,))?;
            },
        }
        Ok::<_, rquickjs::Error>(())
    })?;
    Ok(())
}
