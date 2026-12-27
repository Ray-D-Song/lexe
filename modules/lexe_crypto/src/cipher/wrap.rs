// SPDX-License-Identifier: Apache-2.0
//! The classic cipher API treats each update as one complete wrapped key.
use aes::cipher::KeyInit;
use aes_kw::{KwAes128, KwAes192, KwAes256, KwpAes128, KwpAes192, KwpAes256};
use zeroize::{Zeroize, Zeroizing};

pub(super) struct Wrapper {
    key: Zeroizing<Vec<u8>>,
    iv: Iv,
}

enum Iv {
    Kw([u8; 8]),
    Kwp([u8; 4]),
}

impl Wrapper {
    pub(super) fn new(key: &[u8], iv: &[u8], padded: bool) -> Result<Self, String> {
        let invalid = |_| "Invalid initialization vector".to_owned();
        let iv = if padded {
            Iv::Kwp(iv.try_into().map_err(invalid)?)
        } else {
            Iv::Kw(iv.try_into().map_err(invalid)?)
        };
        Ok(Self {
            key: Zeroizing::new(key.to_vec()),
            iv,
        })
    }

    pub(super) fn update(&self, data: &[u8], decrypt: bool) -> Result<Vec<u8>, String> {
        if data.is_empty() {
            return Ok(Vec::new());
        }
        let padded = matches!(self.iv, Iv::Kwp(_));
        let failed = "Trying to add data in unsupported state";
        let len = if decrypt {
            if data.len() % 8 != 0 || data.len() < if padded { 16 } else { 24 } {
                return Err(failed.into());
            }
            data.len() - 8
        } else {
            if !padded && (data.len() < 16 || data.len() % 8 != 0) {
                return Err(failed.into());
            }
            data.len().div_ceil(8) * 8 + 8
        };
        let mut buf = vec![0; len];
        macro_rules! apply {
            ($algo:ty,$iv:expr) => {{
                let cipher = <$algo>::new_from_slice(&self.key)
                    .map_err(|_| "Invalid key length")?
                    .with_iv($iv);
                if decrypt {
                    cipher.unwrap_key(data, &mut buf)
                } else {
                    cipher.wrap_key(data, &mut buf)
                }
            }};
        }
        let result = match (self.key.len(), &self.iv) {
            (16, Iv::Kw(iv)) => apply!(KwAes128, *iv),
            (24, Iv::Kw(iv)) => apply!(KwAes192, *iv),
            (32, Iv::Kw(iv)) => apply!(KwAes256, *iv),
            (16, Iv::Kwp(iv)) => apply!(KwpAes128, *iv),
            (24, Iv::Kwp(iv)) => apply!(KwpAes192, *iv),
            (32, Iv::Kwp(iv)) => apply!(KwpAes256, *iv),
            _ => return Err("Invalid key length".into()),
        };
        match result {
            Ok(out) => {
                let size = out.len();
                buf.truncate(size);
                Ok(buf)
            },
            Err(_) => {
                buf.zeroize();
                Err(failed.into())
            },
        }
    }
}
