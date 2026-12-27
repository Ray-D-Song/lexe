// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

use std::{
    collections::{hash_map::RandomState, VecDeque},
    hash::{BuildHasher, Hasher},
    sync::{Mutex, OnceLock},
};

use lexe_utils::{
    bytes::ObjectBytes,
    primordials::{BasePrimordials, Primordial},
};
use rquickjs::{Ctx, IntoJs, Result, TypedArray, Value};

use crate::errors::throw_invalid_arg_type;
use sha2::{Digest, Sha256};

const MAGIC: &[u8; 4] = b"LXVM";
const FORMAT_VERSION: u8 = 2;
const SIGNED_HEADER: usize = 4 + 1 + 1 + 8 + 8;
const HEADER_LEN: usize = SIGNED_HEADER + 32;

// The portable digest detects damaged envelopes and binds the source and
// options to an artifact. It never authorizes JS_ReadObject. Only a MAC made
// in this process (at emission or after a local compile) can do that.
fn digest(header: &[u8], meta: &[u8], payload: &[u8]) -> [u8; 32] {
    Sha256::new()
        .chain_update(header)
        .chain_update((meta.len() as u64).to_le_bytes())
        .chain_update(meta)
        .chain_update(payload)
        .finalize()
        .into()
}

type VerifiedEntry = ([u8; 32], (u64, u64));
static VERIFIED: Mutex<VecDeque<VerifiedEntry>> = Mutex::new(VecDeque::new());

#[derive(Clone, Copy)]
#[repr(u8)]
pub enum CacheKind {
    Script = 1,
    Function = 2,
    Module = 3,
}

fn cache_keys() -> &'static (RandomState, RandomState) {
    static KEYS: OnceLock<(RandomState, RandomState)> = OnceLock::new();
    KEYS.get_or_init(|| (RandomState::new(), RandomState::new()))
}

fn compute_mac(kind: CacheKind, meta_key: &[u8], payload: &[u8]) -> (u64, u64) {
    let (s1, s2) = cache_keys();
    let mut h1 = s1.build_hasher();
    h1.write_u8(FORMAT_VERSION);
    h1.write_u8(kind as u8);
    h1.write_usize(meta_key.len());
    h1.write(meta_key);
    h1.write_usize(payload.len());
    h1.write(payload);

    let mut h2 = s2.build_hasher();
    h2.write_u8(kind as u8);
    h2.write_u8(FORMAT_VERSION);
    h2.write_usize(payload.len());
    h2.write(payload);
    h2.write_usize(meta_key.len());
    h2.write(meta_key);

    (h1.finish(), h2.finish())
}

pub fn encode_cache(kind: CacheKind, meta_key: &[u8], bytecode: &[u8]) -> Vec<u8> {
    let (mac_lo, mac_hi) = compute_mac(kind, meta_key, bytecode);
    let mut out = Vec::with_capacity(HEADER_LEN + bytecode.len());
    out.extend_from_slice(MAGIC);
    out.push(FORMAT_VERSION);
    out.push(kind as u8);
    out.extend_from_slice(&mac_lo.to_le_bytes());
    out.extend_from_slice(&mac_hi.to_le_bytes());
    let fingerprint = digest(&out, meta_key, bytecode);
    out.extend_from_slice(&fingerprint);
    out.extend_from_slice(bytecode);
    out
}

fn fingerprint(kind: CacheKind, meta_key: &[u8], data: &[u8]) -> Option<[u8; 32]> {
    if data.len() < HEADER_LEN
        || &data[..4] != MAGIC
        || data[4] != FORMAT_VERSION
        || data[5] != kind as u8
    {
        return None;
    }
    let id = digest(&data[..SIGNED_HEADER], meta_key, &data[HEADER_LEN..]);
    (id == data[SIGNED_HEADER..HEADER_LEN]).then_some(id)
}

pub fn decode_cache<'a>(kind: CacheKind, meta_key: &[u8], data: &'a [u8]) -> Option<&'a [u8]> {
    let id = fingerprint(kind, meta_key, data)?;
    let payload = &data[HEADER_LEN..];
    let local_mac = compute_mac(kind, meta_key, payload);
    let signed = (
        u64::from_le_bytes(data[6..14].try_into().ok()?),
        u64::from_le_bytes(data[14..22].try_into().ok()?),
    );
    if signed == local_mac || VERIFIED.lock().ok()?.contains(&(id, local_mac)) {
        Some(payload)
    } else {
        None
    }
}

/// For a foreign script, compile the caller's source locally before reading
/// any external bytecode. Only identical compiler output may be authenticated
/// for later uses in this process. Retain no user source or bytecode here.
pub fn verify_portable_script(meta: &[u8], data: &[u8], local: &[u8]) -> bool {
    let kind = CacheKind::Script;
    if data.get(HEADER_LEN..) != Some(local) {
        return false;
    }
    let Some(id) = fingerprint(kind, meta, data) else {
        return false;
    };
    let signature = compute_mac(kind, meta, local);
    if let Ok(mut entries) = VERIFIED.lock() {
        if entries.len() == 64 {
            entries.pop_front();
        }
        entries.push_back((id, signature));
    }
    true
}

pub fn extract_cached_data_bytes<'js>(
    ctx: &Ctx<'js>,
    arg_name: &str,
    val: &Value<'js>,
) -> Result<Vec<u8>> {
    BasePrimordials::init(ctx)?;
    if let Some(obj) = val.as_object() {
        if let Some(bytes) = ObjectBytes::from_array_buffer_view(obj)? {
            return Ok(bytes
                .as_bytes(ctx)
                .map(|slice| slice.to_vec())
                .unwrap_or_default());
        }
    }
    Err(throw_invalid_arg_type(
        ctx,
        arg_name,
        "an instance of Buffer, TypedArray, or DataView",
        val,
    ))
}

pub fn to_buffer<'js>(ctx: &Ctx<'js>, bytes: Vec<u8>) -> Result<Value<'js>> {
    if ctx.globals().contains_key("Buffer").unwrap_or(false) {
        if let Ok(buf) = lexe_buffer::Buffer(bytes.clone()).into_js(ctx) {
            return Ok(buf);
        }
    }
    TypedArray::<u8>::new(ctx.clone(), bytes)?.into_js(ctx)
}
