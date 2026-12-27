//! Additional algorithms for the classic Node hash and HMAC APIs. Keep
//! them separate from the digest allowlists used by WebCrypto and signing.
use hmac::{Hmac, KeyInit, Mac};
use rsa::sha2::{Sha224, Sha512_224, Sha512_256};
use sha3::digest::{Digest, ExtendableOutput, Update};
use sha3::{Sha3_224, Sha3_256, Sha3_384, Sha3_512, Shake128, Shake256};

macro_rules! algorithms {
    ($($name:ident => $label:literal),+ $(,)?) => {
        #[allow(non_camel_case_types)]
        #[derive(Clone)]
        pub enum ExtraHash {
            $($name($name),)+
            Shake128(Shake128, u32),
            Shake256(Shake256, u32),
        }
        #[allow(non_camel_case_types)]
        pub enum ExtraHmac {
            $($name(Hmac<$name>),)+
        }
        impl ExtraHash {
            pub fn new(algorithm:&str, length:Option<u32>)->Option<Self>{
                Some(match algorithm {
                    $($label => Self::$name($name::new()),)+
                    "shake128" => Self::Shake128(Shake128::default(),length.unwrap_or(16)),
                    "shake256" => Self::Shake256(Shake256::default(),length.unwrap_or(32)),
                    _=>return None
                })
            }
            pub fn copy(&self,length:Option<u32>)->Self{
                match self {
                    Self::Shake128(d,_)=>Self::Shake128(d.clone(),length.unwrap_or(16)),
                    Self::Shake256(d,_)=>Self::Shake256(d.clone(),length.unwrap_or(32)),
                    _=>self.clone(),
                }
            }
            pub fn update(&mut self, bytes:&[u8]){
                match self {
                    $(Self::$name(d)=>Digest::update(d,bytes),)+
                    Self::Shake128(d,_)=>Update::update(d,bytes),
                    Self::Shake256(d,_)=>Update::update(d,bytes),
                }
            }
            pub fn finish(self)->Vec<u8>{
                match self {
                    $(Self::$name(d)=>Digest::finalize(d).to_vec(),)+
                    Self::Shake128(d,n)=>xof(d,n),
                    Self::Shake256(d,n)=>xof(d,n),
                }
            }
        }
        impl ExtraHmac {
            pub fn new(algorithm:&str,key:&[u8])->Option<Self>{
                Some(match algorithm {
                    $($label=>Self::$name(Hmac::<$name>::new_from_slice(key).ok()?),)+
                    _=>return None
                })
            }
            pub fn update(&mut self, bytes:&[u8]){
                match self { $(Self::$name(d)=>Mac::update(d,bytes),)+ }
            }
            pub fn finish(self)->Vec<u8>{
                match self { $(Self::$name(d)=>Mac::finalize(d).into_bytes().to_vec(),)+ }
            }
        }
    }
}

fn xof(d: impl ExtendableOutput, n: u32) -> Vec<u8> {
    let mut output = vec![0u8; n as usize];
    d.finalize_xof_into(&mut output);
    output
}

algorithms! {
    Sha224=>"sha224",
    Sha512_224=>"sha512-224",
    Sha512_256=>"sha512-256",
    Sha3_224=>"sha3-224",
    Sha3_256=>"sha3-256",
    Sha3_384=>"sha3-384",
    Sha3_512=>"sha3-512",
}
