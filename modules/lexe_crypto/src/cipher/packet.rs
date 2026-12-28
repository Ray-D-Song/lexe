//! CCM and OCB3 use the RustCrypto one-shot authenticated API. Hold the
//! message until finalization and do not release unauthenticated plaintext.
use super::CipherMode;
use aes::{Aes128, Aes192, Aes256};
use ccm::{
    aead::{Nonce, Tag},
    consts::*,
    AeadInOut, Ccm, KeyInit,
};
use ocb3::Ocb3;
use zeroize::Zeroizing;

const AUTH: &str = "Unsupported state or unable to authenticate data";

pub(super) struct Packet {
    mode: CipherMode,
    key: Zeroizing<Vec<u8>>,
    nonce: Vec<u8>,
    tag_len: usize,
    aad: Vec<u8>,
    data: Zeroizing<Vec<u8>>,
    pub(super) tag: Option<Vec<u8>>,
}
impl Packet {
    pub(super) fn new(
        mode: CipherMode,
        key: &[u8],
        nonce: &[u8],
        tag_len: Option<usize>,
    ) -> Result<Self, String> {
        match mode {
            CipherMode::Ccm if !(7..=13).contains(&nonce.len()) => {
                return Err("Invalid initialization vector".into())
            },
            CipherMode::Ocb if !(6..=15).contains(&nonce.len()) => {
                return Err("Invalid initialization vector".into())
            },
            _ => (),
        }
        let tag_len = tag_len.ok_or_else(|| {
            let mode = if mode == CipherMode::Ccm {
                "ccm"
            } else {
                "ocb"
            };
            format!("authTagLength required for aes-{}-{mode}", key.len() * 8)
        })?;
        match mode {
            CipherMode::Ccm if matches!(tag_len, 4 | 6 | 8 | 10 | 12 | 14 | 16) => (),
            CipherMode::Ocb if matches!(tag_len, 8 | 12 | 16) => (),
            _ => return Err(format!("Invalid authentication tag length: {tag_len}")),
        }
        Ok(Self {
            mode,
            key: Zeroizing::new(key.to_vec()),
            nonce: nonce.to_vec(),
            tag_len,
            aad: Vec::new(),
            data: Zeroizing::new(Vec::new()),
            tag: None,
        })
    }
    pub(super) fn set_tag(&mut self, tag: Vec<u8>) -> Result<(), String> {
        if self.tag.is_some() || tag.len() != self.tag_len {
            return Err("Invalid authentication tag length".into());
        }
        self.tag = Some(tag);
        Ok(())
    }
    pub(super) fn aad(&mut self, bytes: &[u8]) -> Result<(), String> {
        if !self.data.is_empty() {
            return Err("setAAD must be called before update()".into());
        }
        self.aad.extend_from_slice(bytes);
        Ok(())
    }
    pub(super) fn update(&mut self, bytes: &[u8]) -> Result<Vec<u8>, String> {
        let len = self
            .data
            .len()
            .checked_add(bytes.len())
            .ok_or("Message too long")?;
        if self.mode == CipherMode::Ccm && (len as u128) >= (1u128 << (8 * (15 - self.nonce.len())))
        {
            return Err("Message too long for CCM".into());
        }
        self.data
            .try_reserve(bytes.len())
            .map_err(|_| "Message too long")?;
        self.data.extend_from_slice(bytes);
        Ok(Vec::new())
    }
    fn apply<A: KeyInit + AeadInOut>(&mut self, decrypt: bool) -> Result<Vec<u8>, String> {
        let engine = A::new_from_slice(&self.key).map_err(|_| "Invalid key length")?;
        let nonce = <&Nonce<A>>::try_from(self.nonce.as_slice())
            .map_err(|_| "Invalid initialization vector")?;
        let mut data = std::mem::take(&mut self.data);
        if decrypt {
            let tag = <&Tag<A>>::try_from(self.tag.as_deref().ok_or(AUTH)?).map_err(|_| AUTH)?;
            engine
                .decrypt_inout_detached(nonce, &self.aad, data.as_mut_slice().into(), tag)
                .map_err(|_| AUTH)?;
        } else {
            let tag = engine
                .encrypt_inout_detached(nonce, &self.aad, data.as_mut_slice().into())
                .map_err(|_| AUTH)?;
            self.tag = Some(tag.to_vec());
        }
        Ok(std::mem::take(&mut *data))
    }
    pub(super) fn finish(&mut self, decrypt: bool) -> Result<Vec<u8>, String> {
        // Dispatch runtime sizes to the provider's compile-time size types.
        macro_rules! ccm {
            ($aes:ty,$n:ty) => {
                match self.tag_len {
                    4 => self.apply::<Ccm<$aes, U4, $n>>(decrypt),
                    6 => self.apply::<Ccm<$aes, U6, $n>>(decrypt),
                    8 => self.apply::<Ccm<$aes, U8, $n>>(decrypt),
                    10 => self.apply::<Ccm<$aes, U10, $n>>(decrypt),
                    12 => self.apply::<Ccm<$aes, U12, $n>>(decrypt),
                    14 => self.apply::<Ccm<$aes, U14, $n>>(decrypt),
                    16 => self.apply::<Ccm<$aes, U16, $n>>(decrypt),
                    _ => Err(AUTH.into()),
                }
            };
        }
        // OCB binds the selected tag size to the nonce processing.
        // Let the provider instantiate and authenticate the selected format.
        macro_rules! ocb {
            ($aes:ty,$n:ty) => {
                match self.tag_len {
                    8 => self.apply::<Ocb3<$aes, $n, U8>>(decrypt),
                    12 => self.apply::<Ocb3<$aes, $n, U12>>(decrypt),
                    16 => self.apply::<Ocb3<$aes, $n, U16>>(decrypt),
                    _ => Err(AUTH.into()),
                }
            };
        }
        macro_rules! dispatch {
            ($aes:ty) => {
                match (self.mode, self.nonce.len()) {
                    (CipherMode::Ccm, 7) => ccm!($aes, U7),
                    (CipherMode::Ccm, 8) => ccm!($aes, U8),
                    (CipherMode::Ccm, 9) => ccm!($aes, U9),
                    (CipherMode::Ccm, 10) => ccm!($aes, U10),
                    (CipherMode::Ccm, 11) => ccm!($aes, U11),
                    (CipherMode::Ccm, 12) => ccm!($aes, U12),
                    (CipherMode::Ccm, 13) => ccm!($aes, U13),
                    (CipherMode::Ocb, 6) => ocb!($aes, U6),
                    (CipherMode::Ocb, 7) => ocb!($aes, U7),
                    (CipherMode::Ocb, 8) => ocb!($aes, U8),
                    (CipherMode::Ocb, 9) => ocb!($aes, U9),
                    (CipherMode::Ocb, 10) => ocb!($aes, U10),
                    (CipherMode::Ocb, 11) => ocb!($aes, U11),
                    (CipherMode::Ocb, 12) => ocb!($aes, U12),
                    (CipherMode::Ocb, 13) => ocb!($aes, U13),
                    (CipherMode::Ocb, 14) => ocb!($aes, U14),
                    (CipherMode::Ocb, 15) => ocb!($aes, U15),
                    _ => Err(AUTH.into()),
                }
            };
        }
        match self.key.len() {
            16 => dispatch!(Aes128),
            24 => dispatch!(Aes192),
            32 => dispatch!(Aes256),
            _ => Err("Invalid key length".into()),
        }
    }
}
