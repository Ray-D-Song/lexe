// Copyright Amazon.com, Inc. or its affiliates. All Rights Reserved.
// SPDX-License-Identifier: Apache-2.0

//! Node-compatible `createCipheriv` and `createDecipheriv`.

mod packet;
mod wrap;

use aes::{
    cipher::{BlockCipherDecrypt, BlockCipherEncrypt, KeyInit, KeyIvInit, StreamCipher},
    Aes128, Aes192, Aes256,
};
use chacha20poly1305::{aead::AeadInOut, ChaCha20Poly1305};
use constant_time::ConstantTimeEq;
use ctr::Ctr128BE;
use ghash::{universal_hash::UniversalHash, GHash};
use lexe_utils::{bytes::ObjectBytes, object::ObjectExt};
use rquickjs::{
    atom::PredefinedAtom, class::Trace, function::Opt, prelude::This, Class, Ctx, Exception,
    FromJs, IntoJs, JsLifetime, Object, Result, Value,
};

use crate::key_object::{
    encode_bytes_to_output, optional_encoding, value_to_bytes_with_encoding, KeyMaterial, KeyObject,
};

#[derive(Clone, Copy, PartialEq, Eq)]
enum CipherMode {
    Gcm,
    Ccm,
    Ocb,
    Cbc,
    Ecb,
    Ctr,
    Kw,
    Kwp,
    ChaCha20Poly1305,
}

#[derive(Clone, Copy)]
struct CipherSpec {
    mode: CipherMode,
    bits: usize,
    nid: i32,
    name: &'static str,
    alias: &'static str,
}
impl CipherSpec {
    fn metadata(self) -> (&'static str, usize, usize) {
        match self.mode {
            CipherMode::Cbc => ("cbc", 16, 16),
            CipherMode::Ecb => ("ecb", 16, 0),
            CipherMode::Ctr => ("ctr", 1, 16),
            CipherMode::Kw => ("wrap", 8, 8),
            CipherMode::Kwp => ("wrap", 8, 4),
            CipherMode::Gcm => ("gcm", 1, 12),
            CipherMode::Ccm => ("ccm", 1, 12),
            CipherMode::Ocb => ("ocb", 16, 12),
            CipherMode::ChaCha20Poly1305 => ("stream", 0, 12),
        }
    }
}
macro_rules! cipher_specs {
    ($(($mode:ident,$bits:literal,$nid:literal,$name:literal,$alias:literal)),+ $(,)?) => {
        pub(crate) const CIPHERS: &[&str]=&[$($alias,$name),+];
        const SPECS: &[CipherSpec]=&[$(CipherSpec{mode:CipherMode::$mode,bits:$bits,nid:$nid,name:$name,alias:$alias}),+];
    }
}
cipher_specs! {
    (Cbc,128,419,"aes-128-cbc", "aes-128-cbc"),
    (Cbc,192,423,"aes-192-cbc", "aes-192-cbc"),
    (Cbc,256,427,"aes-256-cbc", "aes-256-cbc"),
    (Ctr,128,904,"aes-128-ctr", "aes-128-ctr"),
    (Ctr,192,905,"aes-192-ctr", "aes-192-ctr"),
    (Ctr,256,906,"aes-256-ctr", "aes-256-ctr"),
    (Gcm,128,895,"id-aes128-gcm", "aes-128-gcm"),
    (Gcm,192,898,"id-aes192-gcm", "aes-192-gcm"),
    (Gcm,256,901,"id-aes256-gcm", "aes-256-gcm"),
    (Ecb,128,418,"aes-128-ecb", "aes-128-ecb"),
    (Ecb,192,422,"aes-192-ecb", "aes-192-ecb"),
    (Ecb,256,426,"aes-256-ecb", "aes-256-ecb"),
    (Ccm,128,896,"id-aes128-ccm", "aes-128-ccm"),
    (Ccm,192,899,"id-aes192-ccm", "aes-192-ccm"),
    (Ccm,256,902,"id-aes256-ccm", "aes-256-ccm"),
    (Ocb,128,958,"aes-128-ocb", "aes-128-ocb"),
    (Ocb,192,959,"aes-192-ocb", "aes-192-ocb"),
    (Ocb,256,960,"aes-256-ocb", "aes-256-ocb"),
    (Kw,128,788,"id-aes128-wrap","aes128-wrap"),
    (Kw,192,789,"id-aes192-wrap","aes192-wrap"),
    (Kw,256,790,"id-aes256-wrap","aes256-wrap"),
    (Kwp,128,897,"id-aes128-wrap-pad","id-aes128-wrap-pad"),
    (Kwp,192,900,"id-aes192-wrap-pad","id-aes192-wrap-pad"),
    (Kwp,256,903,"id-aes256-wrap-pad","id-aes256-wrap-pad"),
    (ChaCha20Poly1305,256,1018,"chacha20-poly1305","chacha20-poly1305"),
}
fn cipher_spec(name: &str) -> Option<CipherSpec> {
    let lower = name.to_ascii_lowercase();
    let name = match lower.as_str() {
        "aes128" => "aes-128-cbc",
        "aes192" => "aes-192-cbc",
        "aes256" => "aes-256-cbc",
        name => name,
    };
    SPECS
        .iter()
        .find(|s| s.alias == name || s.name == name)
        .copied()
}

enum AesBlockCipher {
    Aes128(Aes128),
    Aes192(Aes192),
    Aes256(Aes256),
}

impl AesBlockCipher {
    fn new(key: &[u8]) -> std::result::Result<Self, String> {
        match key.len() {
            16 => Ok(Self::Aes128(
                Aes128::new_from_slice(key).map_err(|_| "Invalid key length".to_string())?,
            )),
            24 => Ok(Self::Aes192(
                Aes192::new_from_slice(key).map_err(|_| "Invalid key length".to_string())?,
            )),
            32 => Ok(Self::Aes256(
                Aes256::new_from_slice(key).map_err(|_| "Invalid key length".to_string())?,
            )),
            _ => Err("Invalid key length".to_string()),
        }
    }

    fn encrypt_block(&self, block: &mut [u8; 16]) {
        let mut arr = aes::cipher::Array(*block);
        match self {
            Self::Aes128(c) => c.encrypt_block(&mut arr),
            Self::Aes192(c) => c.encrypt_block(&mut arr),
            Self::Aes256(c) => c.encrypt_block(&mut arr),
        }
        *block = arr.into();
    }

    fn decrypt_block(&self, block: &mut [u8; 16]) {
        let mut arr = aes::cipher::Array(*block);
        match self {
            Self::Aes128(c) => c.decrypt_block(&mut arr),
            Self::Aes192(c) => c.decrypt_block(&mut arr),
            Self::Aes256(c) => c.decrypt_block(&mut arr),
        }
        *block = arr.into();
    }
}

enum AesCtrStream {
    Aes128(Ctr128BE<Aes128>),
    Aes192(Ctr128BE<Aes192>),
    Aes256(Ctr128BE<Aes256>),
}

impl AesCtrStream {
    fn new(key: &[u8], iv16: &[u8; 16]) -> std::result::Result<Self, String> {
        match key.len() {
            16 => Ok(Self::Aes128(
                Ctr128BE::new_from_slices(key, iv16)
                    .map_err(|_| "Invalid key or IV length".to_string())?,
            )),
            24 => Ok(Self::Aes192(
                Ctr128BE::new_from_slices(key, iv16)
                    .map_err(|_| "Invalid key or IV length".to_string())?,
            )),
            32 => Ok(Self::Aes256(
                Ctr128BE::new_from_slices(key, iv16)
                    .map_err(|_| "Invalid key or IV length".to_string())?,
            )),
            _ => Err("Invalid key length".to_string()),
        }
    }

    fn apply(&mut self, data: &mut [u8]) -> std::result::Result<(), String> {
        match self {
            Self::Aes128(c) => c.try_apply_keystream(data),
            Self::Aes192(c) => c.try_apply_keystream(data),
            Self::Aes256(c) => c.try_apply_keystream(data),
        }
        .map_err(|_| "CTR keystream exhausted".to_string())
    }
}

// GCM 32-bit counter stream (inc32 increments only the low 32 bits of the 128-bit counter block).
enum AesGcmCtr {
    Aes128(ctr::Ctr32BE<Aes128>),
    Aes192(ctr::Ctr32BE<Aes192>),
    Aes256(ctr::Ctr32BE<Aes256>),
}

impl AesGcmCtr {
    fn new(key: &[u8], counter_block: &[u8; 16]) -> std::result::Result<Self, String> {
        match key.len() {
            16 => Ok(Self::Aes128(
                ctr::Ctr32BE::new_from_slices(key, counter_block)
                    .map_err(|_| "Invalid key length".to_string())?,
            )),
            24 => Ok(Self::Aes192(
                ctr::Ctr32BE::new_from_slices(key, counter_block)
                    .map_err(|_| "Invalid key length".to_string())?,
            )),
            32 => Ok(Self::Aes256(
                ctr::Ctr32BE::new_from_slices(key, counter_block)
                    .map_err(|_| "Invalid key length".to_string())?,
            )),
            _ => Err("Invalid key length".to_string()),
        }
    }

    fn apply(&mut self, data: &mut [u8]) -> std::result::Result<(), String> {
        match self {
            Self::Aes128(c) => c.try_apply_keystream(data),
            Self::Aes192(c) => c.try_apply_keystream(data),
            Self::Aes256(c) => c.try_apply_keystream(data),
        }
        .map_err(|_| "GCM keystream exhausted".to_string())
    }
}

struct GHashAcc {
    hash: GHash,
    buf: [u8; 16],
    buf_len: usize,
    aad_len: u64,
    data_len: u64,
    in_data: bool,
}

impl GHashAcc {
    fn new(h: [u8; 16]) -> Self {
        Self {
            hash: GHash::new(&h.into()),
            buf: [0u8; 16],
            buf_len: 0,
            aad_len: 0,
            data_len: 0,
            in_data: false,
        }
    }

    fn ghash_block(&mut self, block: &[u8; 16]) {
        self.hash.update(&[(*block).into()]);
    }

    fn pad_zero_and_flush(&mut self) {
        if self.buf_len > 0 {
            self.buf[self.buf_len..].fill(0);
            let block = self.buf;
            self.ghash_block(&block);
            self.buf_len = 0;
        }
    }

    fn feed_bytes(&mut self, mut input: &[u8]) {
        if self.buf_len > 0 {
            let take = input.len().min(16 - self.buf_len);
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&input[..take]);
            self.buf_len += take;
            input = &input[take..];
            if self.buf_len == 16 {
                let block = self.buf;
                self.ghash_block(&block);
                self.buf_len = 0;
            }
        }
        while input.len() >= 16 {
            let block: [u8; 16] = input[..16].try_into().unwrap();
            self.ghash_block(&block);
            input = &input[16..];
        }
        if !input.is_empty() {
            self.buf[..input.len()].copy_from_slice(input);
            self.buf_len = input.len();
        }
    }

    fn update_aad(&mut self, aad: &[u8]) -> std::result::Result<(), String> {
        if self.in_data {
            return Err("Invalid state: cannot setAAD after update".to_string());
        }
        self.aad_len = self
            .aad_len
            .checked_add(aad.len() as u64)
            .ok_or_else(|| "AAD length overflow".to_string())?;
        self.feed_bytes(aad);
        Ok(())
    }

    fn update_ciphertext(&mut self, ct: &[u8]) {
        if !self.in_data {
            self.pad_zero_and_flush();
            self.in_data = true;
        }
        self.data_len += ct.len() as u64;
        self.feed_bytes(ct);
    }

    fn finalize_tag(mut self, tag_mask: &[u8; 16]) -> [u8; 16] {
        self.pad_zero_and_flush();
        let mut len_block = [0u8; 16];
        len_block[..8].copy_from_slice(&(self.aad_len * 8).to_be_bytes());
        len_block[8..].copy_from_slice(&(self.data_len * 8).to_be_bytes());
        self.ghash_block(&len_block);
        let mut tag: [u8; 16] = self.hash.finalize().into();
        for (t, &m) in tag.iter_mut().zip(tag_mask.iter()) {
            *t ^= m;
        }
        tag
    }
}

fn inc32(block: &mut [u8; 16]) {
    let ctr = u32::from_be_bytes(block[12..16].try_into().unwrap()).wrapping_add(1);
    block[12..16].copy_from_slice(&ctr.to_be_bytes());
}

struct GcmState {
    ctr: AesGcmCtr,
    ghash: Option<GHashAcc>,
    tag_mask: [u8; 16],
    explicit_tag_len: bool,
    tag_len: usize,
    computed_tag: Option<Vec<u8>>,
    expected_tag: Option<Vec<u8>>,
}

/// Reuse the streaming cipher for WebCrypto IV and tag sizes that the
/// fixed-size AEAD interface does not represent. Decryption only returns
/// plaintext after the entire tag has been verified.
pub(crate) fn gcm_with_iv(
    key: &[u8],
    iv: &[u8],
    aad: &[u8],
    data: &[u8],
    tag_bits: u8,
    decrypt: bool,
) -> std::result::Result<Vec<u8>, String> {
    if !matches!(tag_bits, 32 | 64 | 96 | 104 | 112 | 120 | 128) {
        return Err("Invalid authentication tag length".into());
    }
    let tag_len = usize::from(tag_bits / 8);
    let mut state = GcmState::new(key, iv, tag_len)?;
    state.ghash.as_mut().unwrap().update_aad(aad)?;
    if decrypt {
        let end = data
            .len()
            .checked_sub(tag_len)
            .ok_or("Missing authentication tag")?;
        state.expected_tag = Some(data[end..].to_vec());
        let mut engine = CipherEngine::Gcm(state);
        let bytes = engine.decrypt_update(&data[..end])?;
        engine.decrypt_final()?;
        Ok(bytes)
    } else {
        let mut engine = CipherEngine::Gcm(state);
        let mut bytes = engine.encrypt_update(data)?;
        engine.encrypt_final()?;
        let CipherEngine::Gcm(state) = engine else {
            unreachable!()
        };
        bytes.extend_from_slice(&state.computed_tag.ok_or("Missing authentication tag")?);
        Ok(bytes)
    }
}

impl GcmState {
    fn new(key: &[u8], iv: &[u8], tag_len: usize) -> std::result::Result<Self, String> {
        if iv.is_empty() {
            return Err("Invalid IV length".to_string());
        }
        let aes = AesBlockCipher::new(key)?;
        let mut h = [0u8; 16];
        aes.encrypt_block(&mut h);

        let j0 = if iv.len() == 12 {
            let mut b = [0u8; 16];
            b[..12].copy_from_slice(iv);
            b[15] = 1;
            b
        } else {
            let mut g = GHashAcc::new(h);
            g.update_ciphertext(iv);
            g.finalize_tag(&[0u8; 16])
        };

        let mut tag_mask = j0;
        aes.encrypt_block(&mut tag_mask);

        let mut icb = j0;
        inc32(&mut icb);
        let ctr = AesGcmCtr::new(key, &icb)?;

        Ok(Self {
            ctr,
            ghash: Some(GHashAcc::new(h)),
            tag_mask,
            explicit_tag_len: true,
            tag_len,
            computed_tag: None,
            expected_tag: None,
        })
    }
}

struct ChaCha20Stream {
    key: [u8; 32],
    nonce: [u8; 12],
    counter: u32,
    block: [u8; 64],
    pos: usize,
}

impl ChaCha20Stream {
    fn new(key: &[u8], nonce: &[u8]) -> std::result::Result<Self, String> {
        let key: [u8; 32] = key
            .try_into()
            .map_err(|_| "Invalid key length".to_string())?;
        let nonce: [u8; 12] = nonce
            .try_into()
            .map_err(|_| "Invalid initialization vector".to_string())?;
        Ok(Self {
            key,
            nonce,
            counter: 1,
            block: [0u8; 64],
            pos: 64,
        })
    }

    fn quarter_round(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
        state[a] = state[a].wrapping_add(state[b]);
        state[d] = (state[d] ^ state[a]).rotate_left(16);
        state[c] = state[c].wrapping_add(state[d]);
        state[b] = (state[b] ^ state[c]).rotate_left(12);
        state[a] = state[a].wrapping_add(state[b]);
        state[d] = (state[d] ^ state[a]).rotate_left(8);
        state[c] = state[c].wrapping_add(state[d]);
        state[b] = (state[b] ^ state[c]).rotate_left(7);
    }

    fn next_block(&mut self) -> std::result::Result<(), String> {
        if self.counter == 0 {
            return Err("ChaCha20 counter overflow".to_string());
        }
        let mut init = [0u32; 16];
        init[0] = 0x6170_7865;
        init[1] = 0x3320_646e;
        init[2] = 0x7962_2d32;
        init[3] = 0x6b20_6574;
        for (i, chunk) in self.key.as_chunks::<4>().0.iter().enumerate() {
            init[4 + i] = u32::from_le_bytes(*chunk);
        }
        init[12] = self.counter;
        for (i, chunk) in self.nonce.as_chunks::<4>().0.iter().enumerate() {
            init[13 + i] = u32::from_le_bytes(*chunk);
        }
        let mut working = init;
        for _ in 0..10 {
            Self::quarter_round(&mut working, 0, 4, 8, 12);
            Self::quarter_round(&mut working, 1, 5, 9, 13);
            Self::quarter_round(&mut working, 2, 6, 10, 14);
            Self::quarter_round(&mut working, 3, 7, 11, 15);
            Self::quarter_round(&mut working, 0, 5, 10, 15);
            Self::quarter_round(&mut working, 1, 6, 11, 12);
            Self::quarter_round(&mut working, 2, 7, 8, 13);
            Self::quarter_round(&mut working, 3, 4, 9, 14);
        }
        for (dst, (w, i)) in self
            .block
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(working.iter().zip(init.iter()))
        {
            dst.copy_from_slice(&w.wrapping_add(*i).to_le_bytes());
        }
        self.counter = self.counter.wrapping_add(1);
        self.pos = 0;
        Ok(())
    }

    fn apply(&mut self, buf: &mut [u8]) -> std::result::Result<(), String> {
        for b in buf.iter_mut() {
            if self.pos == 64 {
                self.next_block()?;
            }
            *b ^= self.block[self.pos];
            self.pos += 1;
        }
        Ok(())
    }
}

struct ChaCha20Poly1305State {
    stream: ChaCha20Stream,
    aad: Vec<u8>,
    buffer: Vec<u8>,
    tag_len: usize,
    computed_tag: Option<Vec<u8>>,
    expected_tag: Option<Vec<u8>>,
}

impl ChaCha20Poly1305State {
    fn new(key: &[u8], iv: &[u8], tag_len: usize) -> std::result::Result<Self, String> {
        Ok(Self {
            stream: ChaCha20Stream::new(key, iv)?,
            aad: Vec::new(),
            buffer: Vec::new(),
            tag_len,
            computed_tag: None,
            expected_tag: None,
        })
    }
}

enum CipherEngine {
    Gcm(GcmState),
    Packet(packet::Packet),
    Wrap(wrap::Wrapper),
    Block {
        aes: AesBlockCipher,
        prev: Option<[u8; 16]>,
        pending: Vec<u8>,
        auto_padding: bool,
    },
    Ctr(AesCtrStream),
    ChaCha20Poly1305(ChaCha20Poly1305State),
}

impl CipherEngine {
    fn new(
        spec: CipherSpec,
        key: &[u8],
        iv: &[u8],
        auth_tag_len: Option<usize>,
    ) -> std::result::Result<Self, String> {
        if key.len() * 8 != spec.bits {
            return Err("Invalid key length".to_string());
        }
        match spec.mode {
            CipherMode::Kw | CipherMode::Kwp => Ok(Self::Wrap(wrap::Wrapper::new(
                key,
                iv,
                spec.mode == CipherMode::Kwp,
            )?)),
            CipherMode::Gcm => {
                let tag_len = auth_tag_len.unwrap_or(16);
                if !matches!(tag_len, 4 | 8 | 12..=16) {
                    return Err(format!("Invalid authentication tag length: {tag_len}"));
                }
                let mut g = GcmState::new(key, iv, tag_len)?;
                g.explicit_tag_len = auth_tag_len.is_some();
                Ok(Self::Gcm(g))
            },
            CipherMode::Ccm | CipherMode::Ocb => Ok(Self::Packet(packet::Packet::new(
                spec.mode,
                key,
                iv,
                auth_tag_len,
            )?)),
            CipherMode::Ecb | CipherMode::Cbc => {
                let prev = match spec.mode {
                    CipherMode::Ecb if iv.is_empty() => None,
                    CipherMode::Cbc => {
                        Some(iv.try_into().map_err(|_| "Invalid initialization vector")?)
                    },
                    _ => return Err("Invalid initialization vector".into()),
                };
                Ok(Self::Block {
                    aes: AesBlockCipher::new(key)?,
                    prev,
                    pending: Vec::with_capacity(16),
                    auto_padding: true,
                })
            },
            CipherMode::Ctr => {
                let iv16: [u8; 16] = iv
                    .try_into()
                    .map_err(|_| "Invalid initialization vector".to_string())?;
                Ok(Self::Ctr(AesCtrStream::new(key, &iv16)?))
            },
            CipherMode::ChaCha20Poly1305 => {
                let tag_len = auth_tag_len.unwrap_or(16);
                if tag_len != 16 {
                    return Err(format!("Invalid authentication tag length: {tag_len}"));
                }
                Ok(Self::ChaCha20Poly1305(ChaCha20Poly1305State::new(
                    key, iv, tag_len,
                )?))
            },
        }
    }

    fn encrypt_update(&mut self, data: &[u8]) -> std::result::Result<Vec<u8>, String> {
        match self {
            Self::Wrap(w) => w.update(data, false),
            Self::Packet(p) => p.update(data),
            Self::Gcm(g) => {
                let mut out = data.to_vec();
                g.ctr.apply(&mut out)?;
                if let Some(ref mut ghash) = g.ghash {
                    ghash.update_ciphertext(&out);
                }
                Ok(out)
            },
            Self::ChaCha20Poly1305(c) => {
                c.buffer.extend_from_slice(data);
                let mut out = data.to_vec();
                c.stream.apply(&mut out)?;
                Ok(out)
            },
            Self::Ctr(c) => {
                let mut out = data.to_vec();
                c.apply(&mut out)?;
                Ok(out)
            },
            Self::Block {
                aes, prev, pending, ..
            } => {
                pending.extend_from_slice(data);
                let full_blocks = pending.len() / 16;
                let mut out = Vec::with_capacity(full_blocks * 16);
                for &chunk in pending[..full_blocks * 16].as_chunks::<16>().0 {
                    let mut blk: [u8; 16] = chunk;
                    if let Some(prev) = prev.as_ref() {
                        for (b, &p) in blk.iter_mut().zip(prev.iter()) {
                            *b ^= p;
                        }
                    }
                    aes.encrypt_block(&mut blk);
                    if let Some(last) = prev.as_mut() {
                        *last = blk;
                    }
                    out.extend_from_slice(&blk);
                }
                pending.drain(..full_blocks * 16);
                Ok(out)
            },
        }
    }

    fn encrypt_final(&mut self) -> std::result::Result<Vec<u8>, String> {
        match self {
            Self::Packet(p) => p.finish(false),
            Self::Gcm(g) => {
                let ghash = g
                    .ghash
                    .take()
                    .ok_or_else(|| "Cipher already finalized".to_string())?;
                let full_tag = ghash.finalize_tag(&g.tag_mask);
                g.computed_tag = Some(full_tag[..g.tag_len].to_vec());
                Ok(Vec::new())
            },
            Self::ChaCha20Poly1305(c) => {
                let cipher = ChaCha20Poly1305::new_from_slice(&c.stream.key)
                    .map_err(|_| "Invalid key length".to_string())?;
                let mut pt = std::mem::take(&mut c.buffer);
                let tag = cipher
                    .encrypt_inout_detached(
                        (&c.stream.nonce).into(),
                        &c.aad,
                        pt.as_mut_slice().into(),
                    )
                    .map_err(|_| "ChaCha20-Poly1305 encryption failed".to_string())?;
                c.computed_tag = Some(tag[..c.tag_len].to_vec());
                Ok(Vec::new())
            },
            Self::Ctr(_) | Self::Wrap(_) => Ok(Vec::new()),
            Self::Block {
                aes,
                prev,
                pending,
                auto_padding,
            } => {
                if !*auto_padding {
                    if !pending.is_empty() {
                        return Err("wrong final block length".to_string());
                    }
                    return Ok(Vec::new());
                }
                let pad_len = 16 - pending.len();
                let mut blk = [pad_len as u8; 16];
                blk[..pending.len()].copy_from_slice(pending);
                pending.clear();
                if let Some(prev) = prev.as_ref() {
                    for (b, &p) in blk.iter_mut().zip(prev.iter()) {
                        *b ^= p;
                    }
                }
                aes.encrypt_block(&mut blk);
                if let Some(last) = prev.as_mut() {
                    *last = blk;
                }
                Ok(blk.to_vec())
            },
        }
    }

    fn decrypt_update(&mut self, data: &[u8]) -> std::result::Result<Vec<u8>, String> {
        match self {
            Self::Wrap(w) => w.update(data, true),
            Self::Packet(p) => p.update(data),
            Self::Gcm(g) => {
                if let Some(ref mut ghash) = g.ghash {
                    ghash.update_ciphertext(data);
                }
                let mut out = data.to_vec();
                g.ctr.apply(&mut out)?;
                Ok(out)
            },
            Self::ChaCha20Poly1305(c) => {
                c.buffer.extend_from_slice(data);
                let mut out = data.to_vec();
                c.stream.apply(&mut out)?;
                Ok(out)
            },
            Self::Ctr(c) => {
                let mut out = data.to_vec();
                c.apply(&mut out)?;
                Ok(out)
            },
            Self::Block {
                aes,
                prev,
                pending,
                auto_padding,
            } => {
                pending.extend_from_slice(data);
                let hold_back = if *auto_padding { 1 } else { 0 };
                let process_bytes = ((pending.len().saturating_sub(hold_back)) / 16) * 16;
                let mut out = Vec::with_capacity(process_bytes);
                for &ct in pending[..process_bytes].as_chunks::<16>().0 {
                    let mut pt = ct;
                    aes.decrypt_block(&mut pt);
                    if let Some(prev) = prev.as_ref() {
                        for (p, &pv) in pt.iter_mut().zip(prev.iter()) {
                            *p ^= pv;
                        }
                    }
                    if let Some(last) = prev.as_mut() {
                        *last = ct;
                    }
                    out.extend_from_slice(&pt);
                }
                pending.drain(..process_bytes);
                Ok(out)
            },
        }
    }

    fn decrypt_final(&mut self) -> std::result::Result<Vec<u8>, String> {
        match self {
            Self::Packet(p) => p.finish(true),
            Self::Gcm(g) => {
                let expected = g.expected_tag.as_ref().ok_or_else(|| {
                    "Unsupported state or unable to authenticate data".to_string()
                })?;
                let ghash = g
                    .ghash
                    .take()
                    .ok_or_else(|| "Decipher already finalized".to_string())?;
                let full_tag = ghash.finalize_tag(&g.tag_mask);
                if expected.len() != g.tag_len {
                    return Err("Unsupported state or unable to authenticate data".to_string());
                }
                if !bool::from(expected.ct_eq(&full_tag[..expected.len()])) {
                    return Err("Unsupported state or unable to authenticate data".to_string());
                }
                Ok(Vec::new())
            },
            Self::ChaCha20Poly1305(c) => {
                let expected = c.expected_tag.as_ref().ok_or_else(|| {
                    "Unsupported state or unable to authenticate data".to_string()
                })?;
                if expected.len() != 16 {
                    return Err("Unsupported state or unable to authenticate data".to_string());
                }
                let cipher = ChaCha20Poly1305::new_from_slice(&c.stream.key)
                    .map_err(|_| "Invalid key length".to_string())?;
                let mut ct = std::mem::take(&mut c.buffer);
                let tag: [u8; 16] = expected.as_slice().try_into().unwrap();
                cipher
                    .decrypt_inout_detached(
                        (&c.stream.nonce).into(),
                        &c.aad,
                        ct.as_mut_slice().into(),
                        (&tag).into(),
                    )
                    .map_err(|_| "Unsupported state or unable to authenticate data".to_string())?;
                Ok(Vec::new())
            },
            Self::Ctr(_) | Self::Wrap(_) => Ok(Vec::new()),
            Self::Block {
                aes,
                prev,
                pending,
                auto_padding,
            } => {
                if !*auto_padding {
                    if !pending.is_empty() {
                        return Err("wrong final block length".to_string());
                    }
                    return Ok(Vec::new());
                }
                if pending.len() != 16 {
                    return Err("wrong final block length".to_string());
                }
                let ct: [u8; 16] = pending.as_slice().try_into().unwrap();
                pending.clear();
                let mut pt = ct;
                aes.decrypt_block(&mut pt);
                if let Some(prev) = prev.as_ref() {
                    for (p, &pv) in pt.iter_mut().zip(prev.iter()) {
                        *p ^= pv;
                    }
                }
                if let Some(last) = prev.as_mut() {
                    *last = ct;
                }
                let pad_len = pt[15] as usize;
                if pad_len == 0
                    || pad_len > 16
                    || !pt[16 - pad_len..].iter().all(|&b| b as usize == pad_len)
                {
                    return Err("bad decrypt".to_string());
                }
                Ok(pt[..16 - pad_len].to_vec())
            },
        }
    }
}

#[rquickjs::class]
#[derive(Trace, JsLifetime)]
pub struct Cipheriv {
    #[qjs(skip_trace)]
    engine: CipherEngine,
    finalized: bool,
}

#[rquickjs::methods]
impl Cipheriv {
    #[qjs(constructor)]
    pub fn constructor(ctx: Ctx<'_>) -> Result<Self> {
        Err(Exception::throw_type(&ctx, "Illegal constructor"))
    }

    #[qjs(get, rename = PredefinedAtom::SymbolToStringTag)]
    pub fn to_string_tag(&self) -> &'static str {
        "Cipheriv"
    }

    pub fn update<'js>(
        &mut self,
        ctx: Ctx<'js>,
        data: Value<'js>,
        input_encoding: Opt<Value<'js>>,
        output_encoding: Opt<Value<'js>>,
    ) -> Result<Value<'js>> {
        if self.finalized {
            return Err(Exception::throw_message(&ctx, "Cipher already finalized"));
        }
        let in_enc = optional_encoding(&ctx, input_encoding.0)?;
        let out_enc = optional_encoding(&ctx, output_encoding.0)?;
        let bytes = value_to_bytes_with_encoding(&ctx, &data, in_enc.as_deref(), "data")?;
        let out = self
            .engine
            .encrypt_update(&bytes)
            .map_err(|e| Exception::throw_message(&ctx, &e))?;
        encode_bytes_to_output(&ctx, out, out_enc.as_deref())
    }

    #[qjs(rename = "final")]
    pub fn r#final<'js>(
        &mut self,
        ctx: Ctx<'js>,
        output_encoding: Opt<Value<'js>>,
    ) -> Result<Value<'js>> {
        if self.finalized {
            return Err(Exception::throw_message(&ctx, "Cipher already finalized"));
        }
        self.finalized = true;
        let out_enc = optional_encoding(&ctx, output_encoding.0)?;
        let out = self
            .engine
            .encrypt_final()
            .map_err(|e| Exception::throw_message(&ctx, &e))?;
        encode_bytes_to_output(&ctx, out, out_enc.as_deref())
    }

    #[qjs(rename = "setAAD")]
    pub fn set_aad<'js>(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        buffer: ObjectBytes<'js>,
        _options: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let aad = buffer.as_bytes(&ctx)?;
        {
            let mut inner = this.0.borrow_mut();
            if inner.finalized {
                return Err(Exception::throw_message(&ctx, "Cipher already finalized"));
            }
            match &mut inner.engine {
                CipherEngine::Packet(p) => {
                    p.aad(aad).map_err(|e| Exception::throw_message(&ctx, &e))?
                },
                CipherEngine::Gcm(g) => {
                    if let Some(ref mut ghash) = g.ghash {
                        ghash
                            .update_aad(aad)
                            .map_err(|e| Exception::throw_message(&ctx, &e))?;
                    } else {
                        return Err(Exception::throw_message(&ctx, "Cipher already finalized"));
                    }
                },
                CipherEngine::ChaCha20Poly1305(c) => {
                    if !c.buffer.is_empty() {
                        return Err(Exception::throw_message(
                            &ctx,
                            "setAAD must be called before update()",
                        ));
                    }
                    c.aad.extend_from_slice(aad);
                },
                _ => {
                    return Err(Exception::throw_message(
                        &ctx,
                        "setAAD is only supported on authenticated ciphers",
                    ));
                },
            }
        }
        Ok(this.0)
    }

    #[qjs(rename = "getAuthTag")]
    pub fn get_auth_tag<'js>(&self, ctx: Ctx<'js>) -> Result<Value<'js>> {
        match &self.engine {
            CipherEngine::Packet(p) => encode_bytes_to_output(
                &ctx,
                p.tag.clone().ok_or_else(|| {
                    Exception::throw_message(
                        &ctx,
                        "Invalid state: call final() before getAuthTag()",
                    )
                })?,
                None,
            ),
            CipherEngine::Gcm(g) => match &g.computed_tag {
                Some(tag) => encode_bytes_to_output(&ctx, tag.clone(), None),
                None => Err(Exception::throw_message(
                    &ctx,
                    "Invalid state: call final() before getAuthTag()",
                )),
            },
            CipherEngine::ChaCha20Poly1305(c) => match &c.computed_tag {
                Some(tag) => encode_bytes_to_output(&ctx, tag.clone(), None),
                None => Err(Exception::throw_message(
                    &ctx,
                    "Invalid state: call final() before getAuthTag()",
                )),
            },
            _ => Err(Exception::throw_message(
                &ctx,
                "getAuthTag is only supported on authenticated ciphers",
            )),
        }
    }

    #[qjs(rename = "setAutoPadding")]
    pub fn set_auto_padding<'js>(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        auto_padding: Opt<bool>,
    ) -> Result<Class<'js, Self>> {
        {
            let mut inner = this.0.borrow_mut();
            if inner.finalized {
                return Err(Exception::throw_message(&ctx, "Cipher already finalized"));
            }
            if let CipherEngine::Block {
                auto_padding: ap, ..
            } = &mut inner.engine
            {
                *ap = auto_padding.0.unwrap_or(true);
            }
        }
        Ok(this.0)
    }
}

#[rquickjs::class]
#[derive(Trace, JsLifetime)]
pub struct Decipheriv {
    #[qjs(skip_trace)]
    engine: CipherEngine,
    finalized: bool,
}

#[rquickjs::methods]
impl Decipheriv {
    #[qjs(constructor)]
    pub fn constructor(ctx: Ctx<'_>) -> Result<Self> {
        Err(Exception::throw_type(&ctx, "Illegal constructor"))
    }

    #[qjs(get, rename = PredefinedAtom::SymbolToStringTag)]
    pub fn to_string_tag(&self) -> &'static str {
        "Decipheriv"
    }

    pub fn update<'js>(
        &mut self,
        ctx: Ctx<'js>,
        data: Value<'js>,
        input_encoding: Opt<Value<'js>>,
        output_encoding: Opt<Value<'js>>,
    ) -> Result<Value<'js>> {
        if self.finalized {
            return Err(Exception::throw_message(&ctx, "Decipher already finalized"));
        }
        let in_enc = optional_encoding(&ctx, input_encoding.0)?;
        let out_enc = optional_encoding(&ctx, output_encoding.0)?;
        let bytes = value_to_bytes_with_encoding(&ctx, &data, in_enc.as_deref(), "data")?;
        let out = self
            .engine
            .decrypt_update(&bytes)
            .map_err(|e| Exception::throw_message(&ctx, &e))?;
        encode_bytes_to_output(&ctx, out, out_enc.as_deref())
    }

    #[qjs(rename = "final")]
    pub fn r#final<'js>(
        &mut self,
        ctx: Ctx<'js>,
        output_encoding: Opt<Value<'js>>,
    ) -> Result<Value<'js>> {
        if self.finalized {
            return Err(Exception::throw_message(&ctx, "Decipher already finalized"));
        }
        self.finalized = true;
        let out_enc = optional_encoding(&ctx, output_encoding.0)?;
        let out = self
            .engine
            .decrypt_final()
            .map_err(|e| Exception::throw_message(&ctx, &e))?;
        encode_bytes_to_output(&ctx, out, out_enc.as_deref())
    }

    #[qjs(rename = "setAAD")]
    pub fn set_aad<'js>(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        buffer: ObjectBytes<'js>,
        _options: Opt<Value<'js>>,
    ) -> Result<Class<'js, Self>> {
        let aad = buffer.as_bytes(&ctx)?;
        {
            let mut inner = this.0.borrow_mut();
            if inner.finalized {
                return Err(Exception::throw_message(&ctx, "Decipher already finalized"));
            }
            match &mut inner.engine {
                CipherEngine::Packet(p) => {
                    p.aad(aad).map_err(|e| Exception::throw_message(&ctx, &e))?
                },
                CipherEngine::Gcm(g) => {
                    if let Some(ref mut ghash) = g.ghash {
                        ghash
                            .update_aad(aad)
                            .map_err(|e| Exception::throw_message(&ctx, &e))?;
                    } else {
                        return Err(Exception::throw_message(&ctx, "Decipher already finalized"));
                    }
                },
                CipherEngine::ChaCha20Poly1305(c) => {
                    if !c.buffer.is_empty() {
                        return Err(Exception::throw_message(
                            &ctx,
                            "setAAD must be called before update()",
                        ));
                    }
                    c.aad.extend_from_slice(aad);
                },
                _ => {
                    return Err(Exception::throw_message(
                        &ctx,
                        "setAAD is only supported on authenticated ciphers",
                    ));
                },
            }
        }
        Ok(this.0)
    }

    #[qjs(rename = "setAuthTag")]
    pub fn set_auth_tag<'js>(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        buffer: ObjectBytes<'js>,
    ) -> Result<Class<'js, Self>> {
        let tag = buffer.as_bytes(&ctx)?.to_vec();
        {
            let mut inner = this.0.borrow_mut();
            if inner.finalized {
                return Err(Exception::throw_message(&ctx, "Decipher already finalized"));
            }
            match &mut inner.engine {
                CipherEngine::Packet(p) => p
                    .set_tag(tag)
                    .map_err(|e| Exception::throw_message(&ctx, &e))?,
                CipherEngine::Gcm(g) => {
                    if g.expected_tag.is_some()
                        || !matches!(tag.len(), 4 | 8 | 12..=16)
                        || (g.explicit_tag_len && tag.len() != g.tag_len)
                    {
                        return Err(Exception::throw_message(
                            &ctx,
                            "Invalid authentication tag length",
                        ));
                    }
                    g.tag_len = tag.len();
                    g.expected_tag = Some(tag);
                },
                CipherEngine::ChaCha20Poly1305(c) => {
                    if tag.len() != 16 {
                        return Err(Exception::throw_message(
                            &ctx,
                            "Invalid authentication tag length",
                        ));
                    }
                    c.expected_tag = Some(tag);
                },
                _ => {
                    return Err(Exception::throw_message(
                        &ctx,
                        "setAuthTag is only supported on authenticated ciphers",
                    ));
                },
            }
        }
        Ok(this.0)
    }

    #[qjs(rename = "setAutoPadding")]
    pub fn set_auto_padding<'js>(
        this: This<Class<'js, Self>>,
        ctx: Ctx<'js>,
        auto_padding: Opt<bool>,
    ) -> Result<Class<'js, Self>> {
        {
            let mut inner = this.0.borrow_mut();
            if inner.finalized {
                return Err(Exception::throw_message(&ctx, "Decipher already finalized"));
            }
            if let CipherEngine::Block {
                auto_padding: ap, ..
            } = &mut inner.engine
            {
                *ap = auto_padding.0.unwrap_or(true);
            }
        }
        Ok(this.0)
    }
}

fn resolve_key_and_iv<'js>(
    ctx: &Ctx<'js>,
    algorithm: String,
    key: Value<'js>,
    iv: Value<'js>,
    options: Option<Value<'js>>,
) -> Result<CipherEngine> {
    let spec = cipher_spec(&algorithm)
        .ok_or_else(|| Exception::throw_message(ctx, &format!("Unknown cipher: {algorithm}")))?;
    let key_bytes = if let Ok(ko) = Class::<KeyObject>::from_js(ctx, key.clone()) {
        match &ko.borrow().material {
            KeyMaterial::Secret(b) => b.to_vec(),
            _ => {
                return Err(Exception::throw_type(
                    ctx,
                    "Only secret KeyObject values are valid for symmetric ciphers",
                ))
            },
        }
    } else {
        value_to_bytes_with_encoding(ctx, &key, Some("utf8"), "key")?
    };

    let iv_bytes = if iv.is_null() {
        Vec::new()
    } else {
        value_to_bytes_with_encoding(ctx, &iv, Some("utf8"), "iv")?
    };

    let mut auth_tag_len: Option<usize> = None;
    if let Some(opt_val) = options {
        if !opt_val.is_undefined() && !opt_val.is_null() {
            let obj = opt_val.into_object().ok_or_else(|| {
                Exception::throw_type(ctx, "The \"options\" argument must be of type object")
            })?;
            if let Some(len) = obj.get_optional::<_, i32>("authTagLength")? {
                if len < 0 {
                    return Err(Exception::throw_range(ctx, "Invalid authTagLength"));
                }
                auth_tag_len = Some(len as usize);
            }
        }
    }

    CipherEngine::new(spec, &key_bytes, &iv_bytes, auth_tag_len)
        .map_err(|e| Exception::throw_message(ctx, &e))
}

pub fn create_cipheriv<'js>(
    ctx: Ctx<'js>,
    algorithm: String,
    key: Value<'js>,
    iv: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<Class<'js, Cipheriv>> {
    let engine = resolve_key_and_iv(&ctx, algorithm, key, iv, options.0)?;
    Class::instance(
        ctx,
        Cipheriv {
            engine,
            finalized: false,
        },
    )
}

pub fn create_decipheriv<'js>(
    ctx: Ctx<'js>,
    algorithm: String,
    key: Value<'js>,
    iv: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<Class<'js, Decipheriv>> {
    let engine = resolve_key_and_iv(&ctx, algorithm, key, iv, options.0)?;
    Class::instance(
        ctx,
        Decipheriv {
            engine,
            finalized: false,
        },
    )
}

pub fn get_cipher_info<'js>(
    ctx: Ctx<'js>,
    name_or_nid: Value<'js>,
    options: Opt<Value<'js>>,
) -> Result<Value<'js>> {
    let found = if let Some(name) = name_or_nid.as_string() {
        cipher_spec(&name.to_string()?)
    } else {
        SPECS
            .iter()
            .find(|s| name_or_nid.as_number() == Some(s.nid as f64))
            .copied()
    };
    let Some(spec) = found else {
        return Ok(Value::new_undefined(ctx));
    };
    let (mode, block, mut iv_len) = spec.metadata();
    if let Some(o) = options.0.and_then(Value::into_object) {
        if o.get_optional::<_, i32>("keyLength")?
            .is_some_and(|n| n != (spec.bits / 8) as i32)
        {
            return Ok(Value::new_undefined(ctx));
        }
        if let Some(n) = o.get_optional::<_, i32>("ivLength")? {
            // Algorithm metadata follows the Node NID registry. The provider
            // enforces its own nonce restrictions when a key is initialized.
            let ok = match spec.mode {
                CipherMode::Ccm => (7..=13).contains(&n),
                CipherMode::Ocb => (1..=15).contains(&n),
                CipherMode::Gcm => n > 0,
                _ => n == iv_len as i32,
            };
            if !ok {
                return Ok(Value::new_undefined(ctx));
            }
            iv_len = n as usize;
        }
    }
    let obj = Object::new(ctx.clone())?;
    obj.set("mode", mode)?;
    obj.set("name", spec.name)?;
    obj.set("nid", spec.nid)?;
    if block > 0 {
        obj.set("blockSize", block)?;
    }
    if iv_len > 0 {
        obj.set("ivLength", iv_len)?;
    }
    obj.set("keyLength", spec.bits / 8)?;
    obj.into_js(&ctx)
}
